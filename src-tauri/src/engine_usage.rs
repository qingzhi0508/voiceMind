use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tracing::info;

/// Shared usage-tracking for the two heavy local ASR engines. Wrapped in a single
/// `Arc` and shared across AppState, ConnectionManager, the reaper task, and commands.
/// `last_used` is refreshed on engine load, session begin, and transcribe.
/// `active_sessions` counts in-flight recording sessions using the engine; the reaper
/// will not unload while it is non-zero.
pub struct EngineUsageState {
    pub sensevoice_last_used: Mutex<Option<Instant>>,
    pub sensevoice_active_sessions: AtomicUsize,
    pub qwen3_onnx_last_used: Mutex<Option<Instant>>,
    pub qwen3_onnx_active_sessions: AtomicUsize,
}

impl EngineUsageState {
    pub fn new() -> Self {
        Self {
            sensevoice_last_used: Mutex::new(None),
            sensevoice_active_sessions: AtomicUsize::new(0),
            qwen3_onnx_last_used: Mutex::new(None),
            qwen3_onnx_active_sessions: AtomicUsize::new(0),
        }
    }

    fn last_used_field(&self, engine: &str) -> &Mutex<Option<Instant>> {
        match engine {
            "qwen3_onnx" => &self.qwen3_onnx_last_used,
            _ => &self.sensevoice_last_used,
        }
    }

    fn active_field(&self, engine: &str) -> &AtomicUsize {
        match engine {
            "qwen3_onnx" => &self.qwen3_onnx_active_sessions,
            _ => &self.sensevoice_active_sessions,
        }
    }

    fn is_tracked(engine: &str) -> bool {
        engine == "sensevoice" || engine == "qwen3_onnx"
    }

    /// Mark the engine as just-used (transcribe or load). No-op for non-tracked engines.
    pub fn mark_used(&self, engine: &str) {
        if Self::is_tracked(engine) {
            *self.last_used_field(engine).lock().unwrap() = Some(Instant::now());
        }
    }

    /// A recording session using this engine has started: increment + timestamp.
    pub fn begin_session(&self, engine: &str) {
        if Self::is_tracked(engine) {
            self.active_field(engine).fetch_add(1, Ordering::SeqCst);
            self.mark_used(engine);
        }
    }

    /// A recording session using this engine has ended: saturating decrement.
    /// Underflow (unbalanced end) is logged and clamped to 0.
    pub fn end_session(&self, engine: &str) {
        if Self::is_tracked(engine) {
            let cur = self.active_field(engine).load(Ordering::SeqCst);
            if cur == 0 {
                tracing::warn!("{} end_session underflow (active_sessions already 0)", engine);
                return;
            }
            self.active_field(engine).fetch_sub(1, Ordering::SeqCst);
        }
    }

    pub fn active_sessions(&self, engine: &str) -> usize {
        if Self::is_tracked(engine) {
            self.active_field(engine).load(Ordering::SeqCst)
        } else {
            0
        }
    }
}

/// Idle threshold for reaping loaded-but-unused engines (60s).
pub const IDLE_THRESHOLD: Duration = Duration::from_secs(60);

/// If the engine is loaded, idle (no active session, last_used older than `threshold`),
/// drop it by setting the Mutex to `None`. Generic over engine type so it can be
/// unit-tested with a `String` stand-in (no real model required).
pub fn reap_engine<E>(
    engine: &Arc<Mutex<Option<E>>>,
    last_used: &Mutex<Option<Instant>>,
    active_sessions: &AtomicUsize,
    threshold: Duration,
    name: &str,
) {
    if active_sessions.load(Ordering::SeqCst) > 0 {
        return;
    }
    let idle = match *last_used.lock().unwrap() {
        None => true, // defensive: loaded but never tracked
        Some(t) => Instant::now().duration_since(t) >= threshold,
    };
    if idle {
        let mut guard = engine.lock().unwrap();
        if guard.is_some() {
            *guard = None;
            info!("{} engine unloaded after idle >= {:?}", name, threshold);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reap_unloads_idle_engine_with_no_active_sessions() {
        let engine: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some("model".into())));
        let last_used = Mutex::new(Some(Instant::now() - Duration::from_secs(120)));
        let active = AtomicUsize::new(0);
        reap_engine(&engine, &last_used, &active, Duration::from_secs(60), "Test");
        assert!(engine.lock().unwrap().is_none(), "idle engine should be unloaded");
    }

    #[test]
    fn reap_keeps_engine_when_active_session_exists() {
        let engine: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some("model".into())));
        let last_used = Mutex::new(Some(Instant::now() - Duration::from_secs(120)));
        let active = AtomicUsize::new(1);
        reap_engine(&engine, &last_used, &active, Duration::from_secs(60), "Test");
        assert!(engine.lock().unwrap().is_some(), "active-session engine must stay");
    }

    #[test]
    fn reap_keeps_recently_used_engine() {
        let engine: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some("model".into())));
        let last_used = Mutex::new(Some(Instant::now()));
        let active = AtomicUsize::new(0);
        reap_engine(&engine, &last_used, &active, Duration::from_secs(60), "Test");
        assert!(engine.lock().unwrap().is_some(), "recently used engine must stay");
    }

    #[test]
    fn reap_unloads_when_last_used_none_defensive() {
        let engine: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(Some("model".into())));
        let last_used = Mutex::new(None);
        let active = AtomicUsize::new(0);
        reap_engine(&engine, &last_used, &active, Duration::from_secs(60), "Test");
        assert!(engine.lock().unwrap().is_none(), "defensive: untracked loaded engine is eligible");
    }

    #[test]
    fn reap_noop_when_engine_already_none() {
        let engine: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let last_used = Mutex::new(Some(Instant::now() - Duration::from_secs(120)));
        let active = AtomicUsize::new(0);
        reap_engine(&engine, &last_used, &active, Duration::from_secs(60), "Test");
        assert!(engine.lock().unwrap().is_none());
    }

    #[test]
    fn end_session_saturates_at_zero() {
        let usage = EngineUsageState::new();
        usage.end_session("sensevoice");
        assert_eq!(usage.active_sessions("sensevoice"), 0);
        usage.begin_session("sensevoice");
        usage.begin_session("sensevoice");
        usage.end_session("sensevoice");
        assert_eq!(usage.active_sessions("sensevoice"), 1);
    }

    #[test]
    fn begin_session_marks_used() {
        let usage = EngineUsageState::new();
        usage.begin_session("qwen3_onnx");
        assert!(usage.qwen3_onnx_last_used.lock().unwrap().is_some());
    }
}
