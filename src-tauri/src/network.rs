use crate::commands::ConnectionStatus;
use crate::events::EventEmitter;
use crate::pairing::PairingManager;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, RwLock};
use tracing::{error, info, warn};
use uuid::Uuid;

/// Poll an Arc<Mutex<Option<E>>> until it is Some or `timeout_secs` elapse.
async fn wait_for_engine_loaded<E>(
    engine: &Arc<std::sync::Mutex<Option<E>>>,
    timeout_secs: u64,
) -> bool {
    let mut waited = 0u64;
    loop {
        if engine.lock().unwrap().is_some() {
            return true;
        }
        if waited >= timeout_secs {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        waited += 1;
    }
}

/// Global virtual microphone reference — updated from commands when starting/stopping.
static VIRTUAL_MIC: std::sync::RwLock<Option<Arc<crate::virtual_mic::PcmQueue>>> =
    std::sync::RwLock::new(None);

#[cfg(target_os = "macos")]
type ThirdPartyDefaultInputGuard = crate::platform::DefaultInputDeviceGuard;
#[cfg(not(target_os = "macos"))]
type ThirdPartyDefaultInputGuard = ();

/// Set the global virtual mic reference. Called from start_virtual_mic command.
pub fn set_global_virtual_mic(vm: Arc<crate::virtual_mic::PcmQueue>) {
    if let Ok(mut guard) = VIRTUAL_MIC.write() {
        *guard = Some(vm);
    }
}

/// Clear the global virtual mic reference. Called from stop_virtual_mic command.
pub fn clear_global_virtual_mic() {
    if let Ok(mut guard) = VIRTUAL_MIC.write() {
        *guard = None;
    }
}

pub const VIRTUAL_MIC_SAMPLE_RATE: u32 = 48_000;

/// Push PCM16 audio data to the virtual mic if active.
/// Returns the number of bytes accepted by the virtual mic queue.
pub fn push_to_virtual_mic(pcm: &[u8]) -> usize {
    if let Ok(guard) = VIRTUAL_MIC.read() {
        if let Some(ref queue) = *guard {
            return queue.push(pcm);
        }
    }
    0
}

pub fn convert_pcm16_to_virtual_mic_format(pcm: &[u8], sample_rate: u32, channels: u32) -> Vec<u8> {
    let channels = channels.max(1) as usize;
    let source_rate = sample_rate.max(1);

    let samples: Vec<i16> = pcm
        .chunks_exact(2)
        .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
        .collect();

    if samples.is_empty() {
        return Vec::new();
    }

    let frame_count = samples.len() / channels;
    if frame_count == 0 {
        return Vec::new();
    }

    let mut mono = Vec::with_capacity(frame_count);
    for frame in 0..frame_count {
        let start = frame * channels;
        let sum: i32 = samples[start..start + channels]
            .iter()
            .map(|sample| *sample as i32)
            .sum();
        mono.push((sum / channels as i32) as i16);
    }

    if source_rate == VIRTUAL_MIC_SAMPLE_RATE {
        return pcm16_to_bytes(&mono);
    }

    let output_frames = ((mono.len() as u64 * VIRTUAL_MIC_SAMPLE_RATE as u64 + source_rate as u64
        - 1)
        / source_rate as u64) as usize;
    let mut resampled = Vec::with_capacity(output_frames);

    for output_index in 0..output_frames {
        let numerator = output_index as u64 * source_rate as u64;
        let base = (numerator / VIRTUAL_MIC_SAMPLE_RATE as u64) as usize;
        let frac =
            (numerator % VIRTUAL_MIC_SAMPLE_RATE as u64) as f32 / VIRTUAL_MIC_SAMPLE_RATE as f32;

        let a = mono.get(base).copied().unwrap_or(0) as f32;
        let b = mono
            .get(base + 1)
            .copied()
            .unwrap_or_else(|| mono[mono.len() - 1]) as f32;
        let sample = a + (b - a) * frac;
        resampled.push(sample.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16);
    }

    pcm16_to_bytes(&resampled)
}

fn pcm16_to_bytes(samples: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    bytes
}

/// Get current virtual mic status (active, device_name).
pub fn get_virtual_mic_info() -> (bool, String) {
    if let Ok(guard) = VIRTUAL_MIC.read() {
        if let Some(ref queue) = *guard {
            return (queue.is_running(), queue.device_name());
        }
    }
    (false, String::new())
}

/// 连接建立时预热虚拟麦克风（仅 third_party 引擎）。audioStart 到达时即可跳过启动。
async fn prewarm_virtual_mic_if_third_party(
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
) {
    let is_third_party = {
        let settings = settings_store.lock().await;
        settings.get().asr_engine == "third_party"
    };
    if !is_third_party {
        return;
    }
    let (vmic_active, _) = get_virtual_mic_info();
    if vmic_active {
        return;
    }
    match crate::virtual_mic::VirtualMicHandle::start("CABLE") {
        Ok(queue) => {
            set_global_virtual_mic(queue);
            info!("Virtual mic pre-warmed on connection (third_party)");
        }
        Err(e) => warn!("Failed to pre-warm virtual mic on connection: {}", e),
    }
}

fn prepare_third_party_default_input_guard() -> Result<Option<ThirdPartyDefaultInputGuard>, String> {
    #[cfg(target_os = "macos")]
    {
        crate::platform::switch_default_input_to_virtual_mic()
    }

    #[cfg(not(target_os = "macos"))]
    {
        Ok(None)
    }
}

fn release_third_party_default_input_guard(guard: Option<ThirdPartyDefaultInputGuard>) {
    if guard.is_some() {
        info!("Third-party ASR: default input guard released");
    }
    drop(guard);
}

fn release_third_party_shortcut(
    keys: Option<&Vec<u16>>,
    mode: Option<&str>,
    reason: &str,
) {
    if let Some(keys) = keys {
        if mode == Some("toggle") {
            crate::injection::shortcut_key_down(keys);
            crate::injection::shortcut_key_up(keys);
            info!("Third-party ASR: shortcut tapped again to stop {:?} ({})", keys, reason);
        } else {
            crate::injection::shortcut_key_up(keys);
            info!("Third-party ASR: shortcut key_up {:?} ({})", keys, reason);
        }
    }
}

fn cleanup_third_party_session(conn: &mut Connection, reason: &str) {
    let mode = conn.third_party_shortcut_mode.as_deref();
    release_third_party_shortcut(conn.third_party_shortcut_keys.as_ref(), mode, reason);
    conn.third_party_shortcut_keys = None;
    conn.third_party_shortcut_mode = None;
    release_third_party_default_input_guard(conn.third_party_default_input_guard.take());
}

/// Release all per-connection resources: the third-party shortcut hold (which
/// would otherwise leave a modifier key stuck system-wide), ASR background
/// tasks, and the engine-usage active-session counter.
///
/// Called on every path that tears a connection down — the normal socket-close
/// path in `handle_connection` AND the reconnection path in
/// `promote_authenticated_connection` (which evicts a stale connection for the
/// same device). Skipping this on the reconnection path leaks the third-party
/// shortcut hold (stuck modifier → every subsequent keystroke arrives
/// combined with that ghost modifier), leaks ASR background tasks, and leaks
/// the active-sessions counter (blocking idle engine reaping).
fn release_connection_resources(
    conn: &mut Connection,
    engine_usage: &crate::engine_usage::EngineUsageState,
) {
    cleanup_third_party_session(conn, "connection replaced");
    if let Some(handle) = conn.qwen3_vad_poll_task.take() {
        handle.abort();
    }
    if let Some(onnx_state) = conn.qwen3_onnx_state.take() {
        onnx_state.cancel_token.cancel();
        if let Some(h) = onnx_state.interval_handle {
            h.abort();
        }
    }
    if let Some(old_vad) = conn.qwen3_vad.take() {
        for task in old_vad.pending_tasks {
            task.abort();
        }
    }
    if let Some(old_cloud) = conn.streaming_cloud_asr.take() {
        drop(old_cloud);
    }
    // Balance begin_session from handle_audio_start so the active-sessions
    // counter can't leak and block idle-reaping.
    if let Some(eng) = conn.session_asr_engine.take() {
        engine_usage.end_session(&eng);
    }
}

const HEARTBEAT_INTERVAL_SECS: u64 = 30;
const AUDIO_STREAM_IDLE_TIMEOUT_SECS: u64 = 3;

/// Offset in seconds between Unix epoch (1970-01-01) and Apple reference date (2001-01-01).
/// iOS/macOS JSONEncoder encodes Date as timeIntervalSinceReferenceDate by default,
/// but HMAC is computed with timeIntervalSince1970. We add this offset when verifying
/// incoming messages and subtract when serializing outgoing messages.
const APPLE_EPOCH_OFFSET: f64 = 978307200.0;

pub(crate) struct StreamingCloudAsrState {
    pub(crate) session: Arc<Mutex<crate::asr::AsrSession>>,
    final_rx: tokio::sync::oneshot::Receiver<String>,
    latest_text: Arc<std::sync::Mutex<String>>,
}

/// State for VAD-based segmented Qwen3 recognition.
pub(crate) struct Qwen3VadState {
    pub(crate) vad: crate::vad::VadSession,
    /// Current speech segment audio buffer (accumulated during speech).
    pub(crate) current_chunk: Vec<u8>,
    /// Accumulated text from all completed segment recognitions (shared with background tasks).
    accumulated_text: Arc<std::sync::Mutex<String>>,
    /// Pending recognition task handles.
    pending_tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Model size for qwen_asr.
    model_size: String,
    /// Audio sample rate.
    sample_rate: u32,
    /// Audio channels.
    channels: u32,
}

/// State for ONNX-based streaming Qwen3 recognition.
#[allow(dead_code)]
pub(crate) struct Qwen3OnnxState {
    engine: Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>,
    pub(crate) audio_buffer: Arc<tokio::sync::Mutex<Vec<f32>>>,
    interval_handle: Option<tokio::task::JoinHandle<()>>,
    last_partial: Arc<std::sync::Mutex<String>>,
    cancel_token: tokio_util::sync::CancellationToken,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConnectionState {
    Pending,
    #[allow(dead_code)]
    Pairing,
    Paired,
    Listening,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MessageType {
    PairConfirm,
    PairSuccess,
    StartListen,
    StopListen,
    Result,
    TextMessage,
    PartialResult,
    Ping,
    Pong,
    Error,
    AudioStart,
    AudioData,
    AudioEnd,
    Keyword,
}

impl MessageType {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PairConfirm => "pairConfirm",
            Self::PairSuccess => "pairSuccess",
            Self::StartListen => "startListen",
            Self::StopListen => "stopListen",
            Self::Result => "result",
            Self::TextMessage => "textMessage",
            Self::PartialResult => "partialResult",
            Self::Ping => "ping",
            Self::Pong => "pong",
            Self::Error => "error",
            Self::AudioStart => "audioStart",
            Self::AudioData => "audioData",
            Self::AudioEnd => "audioEnd",
            Self::Keyword => "keyword",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        match value {
            "pairConfirm" => Some(Self::PairConfirm),
            "pairSuccess" => Some(Self::PairSuccess),
            "startListen" => Some(Self::StartListen),
            "stopListen" => Some(Self::StopListen),
            "result" => Some(Self::Result),
            "textMessage" => Some(Self::TextMessage),
            "partialResult" => Some(Self::PartialResult),
            "ping" => Some(Self::Ping),
            "pong" => Some(Self::Pong),
            "error" => Some(Self::Error),
            "audioStart" => Some(Self::AudioStart),
            "audioData" => Some(Self::AudioData),
            "audioEnd" => Some(Self::AudioEnd),
            "keyword" => Some(Self::Keyword),
            _ => None,
        }
    }
}

mod payload_base64 {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S>(bytes: &Vec<u8>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        STANDARD.decode(value).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(with = "payload_base64")]
    pub payload: Vec<u8>,
    pub timestamp: f64,
    #[serde(rename = "deviceId")]
    pub device_id: String,
    pub hmac: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairConfirmPayload {
    pub short_code: String,
    pub ios_name: String,
    pub ios_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairSuccessPayload {
    pub shared_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartListenPayload {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopListenPayload {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultPayload {
    pub session_id: String,
    pub text: String,
    pub language: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextMessagePayload {
    pub session_id: String,
    pub text: String,
    pub language: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialResultPayload {
    pub session_id: String,
    pub text: String,
    pub language: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PingPayload {
    pub nonce: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PongPayload {
    pub nonce: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorPayload {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioStartPayload {
    pub session_id: String,
    pub language: String,
    pub sample_rate: u32,
    pub channels: u32,
    pub format: String,
    /// 是否延迟注入：true 时识别完成后不自动注入到光标，只存记录并回传。
    /// 旧版 iOS 不发此字段时默认 false（向后兼容）。
    #[serde(default)]
    pub defer_injection: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioDataPayload {
    pub session_id: String,
    #[serde(with = "payload_base64")]
    pub audio_data: Vec<u8>,
    pub sequence_number: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioEndPayload {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeywordPayload {
    pub action: KeywordAction,
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum KeywordAction {
    #[serde(rename = "confirm")]
    Confirm,
    #[serde(rename = "undo")]
    Undo,
}

/// Writer abstraction — TCP connections write to a socket, BLE connections
/// send via an mpsc channel that the BLE event loop drains to VM_STATUS.
#[derive(Clone)]
pub enum ConnectionWriter {
    Tcp(Arc<Mutex<OwnedWriteHalf>>),
    Ble(tokio::sync::mpsc::UnboundedSender<Vec<u8>>),
}

pub struct Connection {
    pub id: String,
    pub device_id: Option<String>,
    pub device_name: Option<String>,
    pub state: ConnectionState,
    pub writer: ConnectionWriter,
    pub last_pong: Instant,
    pub secret_key: Option<String>,
    pub current_session_id: Option<String>,
    pub last_audio_activity: Option<Instant>,
    virtual_mic_bytes_sent: usize,
    pub(crate) streaming_cloud_asr: Option<StreamingCloudAsrState>,
    pub(crate) qwen3_vad: Option<Qwen3VadState>,
    /// Background task that polls VAD recognition results for partial display
    qwen3_vad_poll_task: Option<tokio::task::JoinHandle<()>>,
    pub(crate) qwen3_onnx_state: Option<Qwen3OnnxState>,
    pub(crate) third_party_shortcut_keys: Option<Vec<u16>>,
    pub(crate) third_party_shortcut_mode: Option<String>,
    third_party_default_input_guard: Option<ThirdPartyDefaultInputGuard>,
    pub audio_buffer: Vec<u8>,
    pub audio_sample_rate: u32,
    pub audio_channels: u32,
    /// Snapshot of the ASR engine used by the current recording session (only set
    /// for the two heavy local engines: "sensevoice" / "qwen3_onnx"). Drives
    /// balanced begin/end session-counting for idle-reaping. None for other engines.
    pub session_asr_engine: Option<String>,
    /// 是否延迟注入（来自 audioStart payload）。true 时识别完不自动注入光标。
    /// BLE 隐式 audioStart 走 process_ble_audio_start 时默认 false。
    pub defer_injection: bool,
}

pub struct ConnectionManager {
    server_port: u16,
    connections: Arc<RwLock<HashMap<String, Connection>>>,
    running: bool,
    event_emitter: Arc<Mutex<EventEmitter>>,
    shutdown_tx: Option<tokio::sync::mpsc::Sender<()>>,
    pairing_manager: Option<Arc<Mutex<PairingManager>>>,
    history_store: Option<Arc<Mutex<crate::speech::HistoryStore>>>,
    asr_provider: Option<Arc<Mutex<Option<crate::asr::VolcengineProvider>>>>,
    settings_store: Option<Arc<Mutex<crate::settings::SettingsStore>>>,
    qwen3_onnx_engine:
        Option<Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>>,
    onnx_loading: Option<Arc<std::sync::atomic::AtomicBool>>,
    sensevoice_engine:
        Option<Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>>,
    engine_usage: Option<Arc<crate::engine_usage::EngineUsageState>>,
}

impl ConnectionManager {
    pub fn new() -> Self {
        Self {
            server_port: 8765,
            connections: Arc::new(RwLock::new(HashMap::new())),
            running: false,
            event_emitter: Arc::new(Mutex::new(EventEmitter::new())),
            shutdown_tx: None,
            pairing_manager: None,
            history_store: None,
            asr_provider: None,
            settings_store: None,
            qwen3_onnx_engine: None,
            onnx_loading: None,
            sensevoice_engine: None,
            engine_usage: None,
        }
    }

    /// Get a clone of the connections map Arc for direct audio buffer access.
    pub fn connections(&self) -> Arc<RwLock<HashMap<String, Connection>>> {
        self.connections.clone()
    }

    pub fn set_app_handle(&self, handle: tauri::AppHandle) {
        if let Ok(mut emitter_guard) = self.event_emitter.try_lock() {
            emitter_guard.set_app_handle(handle);
        } else {
            let emitter = self.event_emitter.clone();
            tokio::spawn(async move {
                emitter.lock().await.set_app_handle(handle);
            });
        }
    }

    pub fn set_onnx_engine(
        &mut self,
        engine: Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>,
    ) {
        self.qwen3_onnx_engine = Some(engine);
    }

    pub fn set_onnx_loading(&mut self, flag: Arc<std::sync::atomic::AtomicBool>) {
        self.onnx_loading = Some(flag);
    }

    pub fn set_sensevoice_engine(
        &mut self,
        engine: Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>,
    ) {
        self.sensevoice_engine = Some(engine);
    }

    pub fn set_engine_usage(&mut self, usage: Arc<crate::engine_usage::EngineUsageState>) {
        self.engine_usage = Some(usage);
    }

    pub async fn start_server(
        &mut self,
        port: u16,
        pairing_manager: Arc<Mutex<PairingManager>>,
        history_store: Arc<Mutex<crate::speech::HistoryStore>>,
        asr_provider: Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
        settings_store: Arc<Mutex<crate::settings::SettingsStore>>,
    ) -> Result<(), String> {
        if self.running {
            return Ok(());
        }
        self.server_port = port;
        self.pairing_manager = Some(pairing_manager.clone());
        self.history_store = Some(history_store.clone());
        self.asr_provider = Some(asr_provider.clone());
        self.settings_store = Some(settings_store.clone());
        let onnx_engine = self.qwen3_onnx_engine.clone();
        let onnx_loading = self.onnx_loading.clone();
        let sensevoice_engine = self.sensevoice_engine.clone();
        let engine_usage = self
            .engine_usage
            .clone()
            .expect("engine_usage set in setup");
        let addr = format!("0.0.0.0:{port}");
        let socket = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )
        .map_err(|e| format!("Failed to create socket: {e}"))?;
        socket
            .set_reuse_address(true)
            .map_err(|e| format!("Failed to set SO_REUSEADDR: {e}"))?;
        socket
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to set nonblocking: {e}"))?;
        let addr: std::net::SocketAddr =
            addr.parse().map_err(|e| format!("Invalid address: {e}"))?;
        socket
            .bind(&addr.into())
            .map_err(|e| format!("Failed to bind to {}: {e}", addr))?;
        socket
            .listen(128)
            .map_err(|e| format!("Failed to listen on {}: {e}", addr))?;
        let listener = TcpListener::from_std(socket.into())
            .map_err(|e| format!("Failed to convert to TcpListener: {e}"))?;

        let (shutdown_tx, mut shutdown_rx) = tokio::sync::mpsc::channel::<()>(1);
        self.shutdown_tx = Some(shutdown_tx);
        self.running = true;
        info!("VoiceMind TCP server listening on {}", addr);

        let connections = self.connections.clone();
        let emitter = self.event_emitter.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    result = listener.accept() => {
                        match result {
                            Ok((stream, peer_addr)) => {
                                info!("Accepted TCP connection from {}", peer_addr);
                                let conn_id = Uuid::new_v4().to_string();
                                let connections = connections.clone();
                                let pairing_manager = pairing_manager.clone();
                                let emitter = emitter.clone();
                                let history_store = history_store.clone();
                                let asr_provider = asr_provider.clone();
                                let settings_store = settings_store.clone();
                                let onnx_engine_clone = onnx_engine.as_ref().map(|e| e.clone());
                                let onnx_loading_clone = onnx_loading.clone();
                                let sensevoice_engine_clone =
                                    sensevoice_engine.as_ref().map(|e| e.clone());
                                let engine_usage_clone = engine_usage.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = handle_connection(
                                        conn_id,
                                        stream,
                                        connections,
                                        pairing_manager,
                                        emitter,
                                        history_store,
                                        asr_provider,
                                        settings_store,
                                        onnx_engine_clone,
                                        onnx_loading_clone,
                                        sensevoice_engine_clone,
                                        &engine_usage_clone,
                                    )
                                    .await
                                    {
                                        error!("Connection handling failed: {}", err);
                                    }
                                });
                            }
                            Err(err) => {
                                error!("Accept failed: {}", err);
                            }
                        }
                    }
                    _ = shutdown_rx.recv() => {
                        info!("Server shutdown signal received");
                        break;
                    }
                }
            }
        });

        Ok(())
    }

    pub async fn stop_server(&mut self) -> Result<(), String> {
        if !self.running {
            return Ok(());
        }
        // Send shutdown signal
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(()).await;
        }
        // Close all connections
        let mut connections = self.connections.write().await;
        connections.clear();
        self.running = false;
        // Emit disconnected event
        let emitter = self.event_emitter.lock().await;
        emitter.emit_connection_changed(false, None, None, Some("wifi".into()));
        info!("Server stopped");
        Ok(())
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    pub async fn get_connected_device(&self) -> Option<ConnectionStatus> {
        let connections = self.connections.read().await;
        info!(
            "get_connected_device: checking {} connections",
            connections.len()
        );
        for (id, conn) in connections.iter() {
            info!(
                "  conn {}: state={:?}, device_id={:?}, device_name={:?}",
                id, conn.state, conn.device_id, conn.device_name
            );
        }
        let result = connections.values().find_map(|conn| {
            if matches!(
                conn.state,
                ConnectionState::Paired | ConnectionState::Listening
            ) {
                Some(ConnectionStatus {
                    connected: true,
                    name: conn.device_name.clone(),
                    device_id: conn.device_id.clone(),
                    transport: Some("wifi".into()),
                    listening: Some(matches!(conn.state, ConnectionState::Listening)),
                })
            } else {
                None
            }
        });
        info!("get_connected_device result: {:?}", result);
        result
    }

    /// Returns whether any pseudo-connection for the given transport is
    /// currently in the `Listening` state. Used by `get_connection_status`
    /// to surface a `listening` field for polling-based self-heal on the
    /// frontend. `transport = "ble"` matches connection ids starting with
    /// `ble-`; anything else matches non-`ble-` (TCP) connections.
    pub async fn get_listening_for_transport(&self, transport: &str) -> Option<bool> {
        let connections = self.connections.read().await;
        let listening = connections.values().any(|conn| {
            let matches_transport = if transport == "ble" {
                conn.id.starts_with("ble-")
            } else {
                !conn.id.starts_with("ble-")
            };
            matches_transport && matches!(conn.state, ConnectionState::Listening)
        });
        Some(listening)
    }

    pub async fn start_listening(&self) -> Result<String, String> {
        let target = {
            let connections = self.connections.read().await;
            connections.iter().find_map(|(id, conn)| {
                if matches!(
                    conn.state,
                    ConnectionState::Paired | ConnectionState::Listening
                ) {
                    Some((id.clone(), conn.secret_key.clone()))
                } else {
                    None
                }
            })
        };

        let (conn_id, secret_key) =
            target.ok_or_else(|| "No paired iPhone connected".to_string())?;
        let secret_key =
            secret_key.ok_or_else(|| "Missing shared secret for paired device".to_string())?;
        let session_id = Uuid::new_v4().to_string();
        let payload = StartListenPayload {
            session_id: session_id.clone(),
        };

        send_envelope_to_connection(
            &conn_id,
            MessageType::StartListen,
            &payload,
            &windows_device_id(),
            Some(&secret_key),
            &self.connections,
        )
        .await?;

        let mut connections = self.connections.write().await;
        if let Some(conn) = connections.get_mut(&conn_id) {
            conn.state = ConnectionState::Listening;
            conn.current_session_id = Some(session_id.clone());
            conn.last_audio_activity = Some(Instant::now());
            conn.streaming_cloud_asr = None;
        }

        Ok(session_id)
    }

    pub async fn stop_listening(&self) -> Result<String, String> {
        let target = {
            let connections = self.connections.read().await;
            connections.iter().find_map(|(id, conn)| {
                if matches!(conn.state, ConnectionState::Listening) {
                    Some((
                        id.clone(),
                        conn.secret_key.clone(),
                        conn.current_session_id.clone(),
                    ))
                } else {
                    None
                }
            })
        };

        let (conn_id, secret_key, session_id) =
            target.ok_or_else(|| "No active listening session".to_string())?;
        let secret_key =
            secret_key.ok_or_else(|| "Missing shared secret for paired device".to_string())?;
        let session_id = session_id.unwrap_or_else(|| Uuid::new_v4().to_string());
        let payload = StopListenPayload {
            session_id: session_id.clone(),
        };

        send_envelope_to_connection(
            &conn_id,
            MessageType::StopListen,
            &payload,
            &windows_device_id(),
            Some(&secret_key),
            &self.connections,
        )
        .await?;

        let mut connections = self.connections.write().await;
        if let Some(conn) = connections.get_mut(&conn_id) {
            conn.state = ConnectionState::Paired;
            conn.current_session_id = None;
            conn.last_audio_activity = None;
            conn.streaming_cloud_asr = None;
            cleanup_third_party_session(conn, "manual stop");
        }

        Ok(session_id)
    }

    // ── BLE pseudo-connection management ──────────────────────────────

    /// Create a BLE pseudo-connection in the ConnectionManager.
    /// Called by the BLE module when pairing succeeds.
    /// `ble_sender` is a channel that the BLE event loop monitors to
    /// send outgoing data via VM_STATUS notifications.
    pub async fn create_ble_connection(
        &self,
        conn_id: String,
        device_id: String,
        device_name: String,
        secret_key: String,
        ble_sender: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    ) -> Result<(), String> {
        info!("[BLE] Creating BLE pseudo-connection: {}", conn_id);
        let mut conns = self.connections.write().await;
        conns.insert(
            conn_id.clone(),
            Connection {
                id: conn_id.clone(),
                device_id: Some(device_id),
                device_name: Some(device_name),
                state: ConnectionState::Paired,
                writer: ConnectionWriter::Ble(ble_sender),
                last_pong: Instant::now(),
                secret_key: Some(secret_key),
                current_session_id: None,
                last_audio_activity: None,
                virtual_mic_bytes_sent: 0,
                streaming_cloud_asr: None,
                qwen3_vad: None,
                qwen3_vad_poll_task: None,
                qwen3_onnx_state: None,
                third_party_shortcut_keys: None,
                third_party_shortcut_mode: None,
                third_party_default_input_guard: None,
                audio_buffer: Vec::new(),
                audio_sample_rate: 16000,
                audio_channels: 1,
                session_asr_engine: None,
                defer_injection: false,
            },
        );
        drop(conns); // 先释放 connections 写锁，预热只锁 settings
        if let Some(ss) = self.settings_store.as_ref() {
            prewarm_virtual_mic_if_third_party(ss).await;
        }

        // Spawn an audio-stream watchdog for the BLE pseudo-connection, mirroring
        // the TCP path in `handle_connection`. Without this, a lost/late audioEnd
        // frame on the BLE transport leaves the session stuck in `Listening`
        // forever — the frontend keeps showing "正在发送语音" because no
        // `listening-stopped` event is ever emitted. The watchdog forces the
        // session to end after AUDIO_STREAM_IDLE_TIMEOUT_SECS of audio silence.
        let watchdog_connections = self.connections.clone();
        let watchdog_conn_id = conn_id.clone();
        let watchdog_emitter = self.event_emitter.clone();
        tokio::spawn(async move {
            audio_stream_watchdog_loop(watchdog_conn_id, watchdog_connections, watchdog_emitter)
                .await;
        });
        Ok(())
    }

    /// Remove a BLE pseudo-connection.
    /// Called when the BLE peripheral disconnects.
    pub async fn remove_ble_connection(&self, conn_id: &str) {
        info!("[BLE] Removing BLE pseudo-connection: {}", conn_id);
        let mut conns = self.connections.write().await;
        if let Some(mut conn) = conns.remove(conn_id) {
            cleanup_third_party_session(&mut conn, "BLE disconnected");
            if let Some(handle) = conn.qwen3_vad_poll_task {
                handle.abort();
            }
            if let Some(onnx_state) = conn.qwen3_onnx_state {
                onnx_state.cancel_token.cancel();
                if let Some(handle) = onnx_state.interval_handle {
                    handle.abort();
                }
            }
            // If a listening session was active, tell the frontend to clear
            // "正在发送语音". Without this the UI stays stuck after a BLE drop.
            if matches!(conn.state, ConnectionState::Listening) {
                let session_id = conn
                    .current_session_id
                    .clone()
                    .unwrap_or_else(|| format!("{}-disconnected", conn.id));
                let emitter = self.event_emitter.lock().await;
                emitter.emit_listening_stopped(session_id);
            }
        }
    }

    /// Create a synthetic connection for local-microphone capture. This lets
    /// the local mic hotkey drive the *same* ASR pipeline as a phone session
    /// (process_ble_audio_start/data/end), without any real TCP/BLE transport.
    /// Outgoing writes (e.g. sending `result` back to the phone) are dropped
    /// silently via a closed channel.
    pub async fn create_local_mic_connection(&self, conn_id: &str) -> Result<(), String> {
        info!("[LocalMic] Creating synthetic connection: {}", conn_id);
        let (ble_sender, _ble_receiver) =
            tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let mut conns = self.connections.write().await;
        conns.insert(
            conn_id.to_string(),
            Connection {
                id: conn_id.to_string(),
                device_id: Some("local-mic".to_string()),
                device_name: Some("Local Microphone".to_string()),
                state: ConnectionState::Paired,
                writer: ConnectionWriter::Ble(ble_sender),
                last_pong: Instant::now(),
                secret_key: None,
                current_session_id: None,
                last_audio_activity: None,
                virtual_mic_bytes_sent: 0,
                streaming_cloud_asr: None,
                qwen3_vad: None,
                qwen3_vad_poll_task: None,
                qwen3_onnx_state: None,
                third_party_shortcut_keys: None,
                third_party_shortcut_mode: None,
                third_party_default_input_guard: None,
                audio_buffer: Vec::new(),
                audio_sample_rate: 16000,
                audio_channels: 1,
                session_asr_engine: None,
                defer_injection: false,
            },
        );
        Ok(())
    }

    /// Remove the synthetic local-mic connection, aborting any in-flight ASR
    /// session state (mirrors remove_ble_connection's cleanup).
    pub async fn remove_local_mic_connection(&self, conn_id: &str) {
        info!("[LocalMic] Removing synthetic connection: {}", conn_id);
        let mut conns = self.connections.write().await;
        if let Some(mut conn) = conns.remove(conn_id) {
            cleanup_third_party_session(&mut conn, "local-mic stopped");
            if let Some(handle) = conn.qwen3_vad_poll_task {
                handle.abort();
            }
            if let Some(onnx_state) = conn.qwen3_onnx_state {
                onnx_state.cancel_token.cancel();
                if let Some(handle) = onnx_state.interval_handle {
                    handle.abort();
                }
            }
            if matches!(conn.state, ConnectionState::Listening) {
                let session_id = conn
                    .current_session_id
                    .clone()
                    .unwrap_or_else(|| format!("{}-stopped", conn.id));
                let emitter = self.event_emitter.lock().await;
                emitter.emit_listening_stopped(session_id);
            }
        }
    }

    /// Whether a local-mic recognition session is currently in progress for the
    /// given synthetic connection id.
    pub async fn is_local_mic_listening(&self, conn_id: &str) -> bool {
        let conns = self.connections.read().await;
        conns
            .get(conn_id)
            .map(|c| matches!(c.state, ConnectionState::Listening))
            .unwrap_or(false)
    }

    /// Return the current session id of a connection, if any (used to finalize
    /// a local-mic session via process_ble_audio_end).
    pub async fn current_session_id_for(&self, conn_id: &str) -> Option<String> {
        let conns = self.connections.read().await;
        conns.get(conn_id).and_then(|c| c.current_session_id.clone())
    }

    /// Process a BLE control message (audioStart/audioData/audioEnd)
    /// through the same ASR pipeline as TCP connections.
    pub async fn process_ble_message(
        &self,
        conn_id: &str,
        envelope: Envelope,
    ) -> Result<(), String> {
        let message_type = MessageType::from_str(&envelope.type_)
            .ok_or_else(|| format!("Unknown message type: {}", envelope.type_))?;
        let engine_usage = self
            .engine_usage
            .clone()
            .expect("engine_usage set in setup");

        match message_type {
            MessageType::AudioStart => {
                handle_audio_start(
                    conn_id,
                    envelope,
                    &self.connections,
                    &self.event_emitter,
                    self.asr_provider.as_ref()
                        .ok_or("ASR provider not initialized")?,
                    self.settings_store.as_ref()
                        .ok_or("Settings store not initialized")?,
                    self.qwen3_onnx_engine.as_ref(),
                    self.onnx_loading.as_ref(),
                    self.sensevoice_engine.as_ref(),
                    &engine_usage,
                )
                .await
            }
            MessageType::AudioData => {
                handle_audio_data(
                    conn_id,
                    envelope,
                    &self.connections,
                    &self.event_emitter,
                )
                .await
            }
            MessageType::AudioEnd => {
                handle_audio_end(
                    conn_id,
                    envelope,
                    &self.connections,
                    &self.event_emitter,
                    self.history_store.as_ref()
                        .ok_or("History store not initialized")?,
                    self.asr_provider.as_ref()
                        .ok_or("ASR provider not initialized")?,
                    self.settings_store.as_ref()
                        .ok_or("Settings store not initialized")?,
                    self.qwen3_onnx_engine.as_ref(),
                    self.sensevoice_engine.as_ref(),
                    &engine_usage,
                )
                .await
            }
            other => {
                info!("[BLE] Ignoring message type via BLE pipeline: {:?}", other);
                Ok(())
            }
        }
    }

    /// Start an ASR session for raw PCM carried over the BLE VM_AUDIO characteristic.
    /// This keeps BLE's compact binary audio transport on the wire while reusing the
    /// same session setup as the TCP audioStart path.
    pub async fn process_ble_audio_start(
        &self,
        conn_id: &str,
        session_id: String,
        sample_rate: u32,
        channels: u32,
    ) -> Result<(), String> {
        let payload = AudioStartPayload {
            session_id,
            language: "auto".to_string(),
            sample_rate,
            channels,
            format: "pcm16".to_string(),
            defer_injection: false,
        };
        let envelope = local_envelope(MessageType::AudioStart, payload)?;
        self.process_ble_message(conn_id, envelope).await
    }

    /// Feed decoded BLE PCM into the standard audioData path.
    pub async fn process_ble_audio_data(
        &self,
        conn_id: &str,
        session_id: String,
        audio_data: Vec<u8>,
        sequence_number: u32,
    ) -> Result<(), String> {
        let payload = AudioDataPayload {
            session_id,
            audio_data,
            sequence_number,
        };
        let envelope = local_envelope(MessageType::AudioData, payload)?;
        self.process_ble_message(conn_id, envelope).await
    }

    /// End an ASR session for raw PCM carried over BLE VM_AUDIO.
    pub async fn process_ble_audio_end(
        &self,
        conn_id: &str,
        session_id: String,
    ) -> Result<(), String> {
        let payload = AudioEndPayload { session_id };
        let envelope = local_envelope(MessageType::AudioEnd, payload)?;
        self.process_ble_message(conn_id, envelope).await
    }
}

impl Default for ConnectionManager {
    fn default() -> Self {
        Self::new()
    }
}

fn local_envelope<T: Serialize>(message_type: MessageType, payload: T) -> Result<Envelope, String> {
    let payload_bytes =
        serde_json::to_vec(&payload).map_err(|e| format!("Failed to encode payload: {}", e))?;
    Ok(Envelope {
        type_: message_type.as_str().to_string(),
        payload: payload_bytes,
        timestamp: unix_seconds_now() - APPLE_EPOCH_OFFSET,
        device_id: windows_device_id(),
        hmac: None,
    })
}

async fn handle_connection(
    conn_id: String,
    stream: TcpStream,
    connections: Arc<RwLock<HashMap<String, Connection>>>,
    pairing_manager: Arc<Mutex<PairingManager>>,
    event_emitter: Arc<Mutex<EventEmitter>>,
    history_store: Arc<Mutex<crate::speech::HistoryStore>>,
    asr_provider: Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
    settings_store: Arc<Mutex<crate::settings::SettingsStore>>,
    onnx_engine: Option<Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>>,
    onnx_loading: Option<Arc<std::sync::atomic::AtomicBool>>,
    sensevoice_engine: Option<Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>>,
    engine_usage: &Arc<crate::engine_usage::EngineUsageState>,
) -> Result<(), String> {
    info!("handle_connection START: conn_id={}", conn_id);
    let (reader, writer) = stream.into_split();
    let writer = Arc::new(Mutex::new(writer));

    {
        let mut conns = connections.write().await;
        conns.insert(
            conn_id.clone(),
            Connection {
                id: conn_id.clone(),
                device_id: None,
                device_name: None,
                state: ConnectionState::Pending,
                writer: ConnectionWriter::Tcp(writer.clone()),
                last_pong: Instant::now(),
                secret_key: None,
                current_session_id: None,
                last_audio_activity: None,
                virtual_mic_bytes_sent: 0,
                streaming_cloud_asr: None,
                qwen3_vad: None,
                qwen3_vad_poll_task: None,
                qwen3_onnx_state: None,
                third_party_shortcut_keys: None,
                third_party_shortcut_mode: None,
                third_party_default_input_guard: None,
                audio_buffer: Vec::new(),
                audio_sample_rate: 16000,
                audio_channels: 1,
                session_asr_engine: None,
                defer_injection: false,
            },
        );
    }

    let heartbeat_connections = connections.clone();
    let heartbeat_conn_id = conn_id.clone();
    let heartbeat_emitter = event_emitter.clone();
    tokio::spawn(async move {
        heartbeat_loop(heartbeat_conn_id, heartbeat_connections, heartbeat_emitter).await;
    });

    let stream_watchdog_connections = connections.clone();
    let stream_watchdog_conn_id = conn_id.clone();
    let stream_watchdog_emitter = event_emitter.clone();
    tokio::spawn(async move {
        audio_stream_watchdog_loop(
            stream_watchdog_conn_id,
            stream_watchdog_connections,
            stream_watchdog_emitter,
        )
        .await;
    });

    let result = read_loop(
        &conn_id,
        reader,
        &connections,
        &pairing_manager,
        &event_emitter,
        &history_store,
        &asr_provider,
        &settings_store,
        onnx_engine.as_ref(),
        onnx_loading.as_ref(),
        sensevoice_engine.as_ref(),
        engine_usage,
    )
    .await;

    let disconnected = {
        let mut conns = connections.write().await;
        conns.remove(&conn_id)
    };

    if let Some(conn) = disconnected {
        info!("Connection {} closed", conn.id);
        let mut conn = conn;
        release_connection_resources(&mut conn, engine_usage);
        if matches!(conn.state, ConnectionState::Listening) {
            if let Some(session_id) = conn.current_session_id.clone() {
                let emitter = event_emitter.lock().await;
                emitter.emit_listening_stopped(session_id);
                drop(emitter);
            }
        }
        if matches!(
            conn.state,
            ConnectionState::Paired | ConnectionState::Listening
        ) {
            let emitter = event_emitter.lock().await;
            emitter.emit_connection_changed(false, conn.device_name, conn.device_id, Some("wifi".into()));
        }
    }

    result
}

async fn read_loop(
    conn_id: &str,
    mut reader: OwnedReadHalf,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    pairing_manager: &Arc<Mutex<PairingManager>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    history_store: &Arc<Mutex<crate::speech::HistoryStore>>,
    asr_provider: &Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
    onnx_engine: Option<&Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>>,
    onnx_loading: Option<&Arc<std::sync::atomic::AtomicBool>>,
    sensevoice_engine: Option<
        &Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>,
    >,
    engine_usage: &Arc<crate::engine_usage::EngineUsageState>,
) -> Result<(), String> {
    loop {
        let mut length_buf = [0_u8; 4];
        if let Err(err) = reader.read_exact(&mut length_buf).await {
            warn!(
                "read_loop {}: Failed reading frame length: {}",
                conn_id, err
            );
            return Err(format!("Failed reading frame length: {}", err));
        }
        let length = u32::from_be_bytes(length_buf) as usize;
        if length == 0 || length > 10_000_000 {
            warn!("read_loop {}: Invalid frame length: {}", conn_id, length);
            return Err(format!("Invalid frame length: {}", length));
        }

        let mut payload = vec![0_u8; length];
        reader
            .read_exact(&mut payload)
            .await
            .map_err(|e| format!("Failed reading frame body: {}", e))?;

        let envelope: Envelope = serde_json::from_slice(&payload).map_err(|e| {
            // Log raw payload for debugging
            let raw_str = String::from_utf8_lossy(&payload);
            warn!(
                "read_loop {}: Invalid envelope JSON: {}. Raw payload: {}",
                conn_id, e, raw_str
            );
            format!("Invalid envelope JSON: {}", e)
        })?;
        process_message(
            conn_id,
            envelope,
            connections,
            pairing_manager,
            event_emitter,
            history_store,
            asr_provider,
            settings_store,
            onnx_engine,
            onnx_loading,
            sensevoice_engine,
            engine_usage,
        )
        .await?;
    }
}

async fn process_message(
    conn_id: &str,
    envelope: Envelope,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    pairing_manager: &Arc<Mutex<PairingManager>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    history_store: &Arc<Mutex<crate::speech::HistoryStore>>,
    asr_provider: &Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
    onnx_engine: Option<&Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>>,
    onnx_loading: Option<&Arc<std::sync::atomic::AtomicBool>>,
    sensevoice_engine: Option<
        &Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>,
    >,
    engine_usage: &Arc<crate::engine_usage::EngineUsageState>,
) -> Result<(), String> {
    let message_type = MessageType::from_str(&envelope.type_)
        .ok_or_else(|| format!("Unknown message type: {}", envelope.type_))?;

    // Skip INFO logging for high-frequency audio data frames
    if message_type != MessageType::AudioData {
        info!(
            "process_message: conn_id={}, type={}, device_id={:?}",
            conn_id, envelope.type_, envelope.device_id
        );
    }

    // Any message from iOS proves the connection is alive.
    // Update last_pong for non-audio messages (audio is too frequent to lock on every frame).
    if message_type != MessageType::AudioData {
        let mut conns = connections.write().await;
        if let Some(conn) = conns.get_mut(conn_id) {
            conn.last_pong = Instant::now();
        }
    }

    if message_type != MessageType::PairConfirm {
        hydrate_existing_paired_connection(
            conn_id,
            &envelope,
            connections,
            pairing_manager,
            event_emitter,
            asr_provider,
            settings_store,
            engine_usage,
        )
        .await?;
    }

    match message_type {
        MessageType::PairConfirm => {
            handle_pair_confirm(
                conn_id,
                envelope,
                connections,
                pairing_manager,
                event_emitter,
                asr_provider,
                settings_store,
            )
            .await
        }
        MessageType::Ping => handle_ping(conn_id, envelope, connections).await,
        MessageType::Pong => handle_pong(conn_id, connections).await,
        MessageType::Result => {
            handle_result(conn_id, envelope, connections, event_emitter, history_store).await
        }
        MessageType::TextMessage => {
            handle_text_message(conn_id, envelope, connections, event_emitter, history_store).await
        }
        MessageType::PartialResult => handle_partial_result(conn_id, envelope, event_emitter).await,
        MessageType::AudioStart => {
            handle_audio_start(
                conn_id,
                envelope,
                connections,
                event_emitter,
                asr_provider,
                settings_store,
                onnx_engine,
                onnx_loading,
                sensevoice_engine,
                engine_usage,
            )
            .await
        }
        MessageType::AudioData => {
            handle_audio_data(conn_id, envelope, connections, event_emitter).await
        }
        MessageType::AudioEnd => {
            handle_audio_end(
                conn_id,
                envelope,
                connections,
                event_emitter,
                history_store,
                asr_provider,
                settings_store,
                onnx_engine,
                sensevoice_engine,
                engine_usage,
            )
            .await
        }
        MessageType::Keyword => handle_keyword(envelope, settings_store).await,
        MessageType::Error => handle_error(envelope).await,
        MessageType::PairSuccess => {
            info!(
                "Received PairSuccess from conn_id={} - pairing completed on iOS side",
                conn_id
            );
            Ok(())
        }
        MessageType::StartListen | MessageType::StopListen => {
            info!("Received {} from conn_id={}", envelope.type_, conn_id);
            Ok(())
        }
    }
}

async fn prewarm_cloud_asr_if_needed(
    asr_provider: &Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
    reason: &str,
) {
    let asr_engine = {
        let settings = settings_store.lock().await;
        settings.get().asr_engine.clone()
    };

    if asr_engine != "cloud" {
        return;
    }

    let provider_guard = asr_provider.lock().await;
    let Some(provider) = provider_guard.as_ref() else {
        warn!(
            "Skipping cloud ASR prewarm ({}): provider not configured",
            reason
        );
        return;
    };

    info!("Prewarming cloud ASR session ({})", reason);
    let callback: crate::asr::AsrResultCallback = Arc::new(|_| {});
    let mut session = provider.create_session(callback);

    match tokio::time::timeout(
        Duration::from_secs(8),
        provider.connect_session(&mut session),
    )
    .await
    {
        Ok(Ok(())) => {
            let _ = tokio::time::timeout(Duration::from_secs(3), session.finish()).await;
            info!("Cloud ASR prewarm completed ({})", reason);
        }
        Ok(Err(e)) => warn!("Cloud ASR prewarm failed ({}): {}", reason, e),
        Err(_) => warn!("Cloud ASR prewarm timed out ({})", reason),
    }
}

async fn hydrate_existing_paired_connection(
    conn_id: &str,
    envelope: &Envelope,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    pairing_manager: &Arc<Mutex<PairingManager>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    asr_provider: &Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
    engine_usage: &Arc<crate::engine_usage::EngineUsageState>,
) -> Result<(), String> {
    let device_id = envelope.device_id.clone();
    info!(
        "hydrate_existing_paired_connection: conn_id={}, device_id={}, type={}",
        conn_id, device_id, envelope.type_
    );

    let message_type = MessageType::from_str(&envelope.type_)
        .ok_or_else(|| format!("Unknown message type: {}", envelope.type_))?;
    let provided_hmac = envelope
        .hmac
        .as_deref()
        .ok_or_else(|| format!("Missing HMAC for device {}", envelope.device_id))?;

    let existing_connection = {
        let conns = connections.read().await;
        conns
            .get(conn_id)
            .map(|conn| (conn.secret_key.clone(), conn.device_name.clone()))
    };

    if let Some((Some(secret), device_name)) = existing_connection {
        info!(
            "hydrate: found existing connection with secret_key for conn_id={}",
            conn_id
        );
        let expected_hmac = generate_hmac_for_envelope(
            message_type,
            &envelope.payload,
            envelope.timestamp + APPLE_EPOCH_OFFSET,
            &envelope.device_id,
            &secret,
        );

        if provided_hmac != expected_hmac {
            warn!(
                "Invalid HMAC for already-authenticated connection {}",
                conn_id
            );
            return Err(format!("Invalid HMAC for device {}", envelope.device_id));
        }

        let just_promoted = promote_authenticated_connection(
            conn_id,
            device_id.clone(),
            device_name.clone(),
            secret,
            connections,
            engine_usage,
        )
        .await;

        if just_promoted {
            let emitter = event_emitter.lock().await;
            emitter.emit_connection_changed(true, device_name, Some(device_id), Some("wifi".into()));
            drop(emitter);
            let asr_provider = asr_provider.clone();
            let settings_store = settings_store.clone();
            tokio::spawn(async move {
                prewarm_cloud_asr_if_needed(&asr_provider, &settings_store, "rehydrate-existing")
                    .await;
            });
        }

        return Ok(());
    }

    info!("hydrate: no existing connection secret, checking pairing_manager");
    let (secret, device_name, migrated_from_device_id) = {
        let mut manager = pairing_manager.lock().await;

        if let Some(secret) = manager.get_device_secret(&device_id) {
            info!(
                "hydrate: found device_secret in manager for device_id={}",
                device_id
            );
            let expected_hmac = generate_hmac_for_envelope(
                message_type,
                &envelope.payload,
                envelope.timestamp + APPLE_EPOCH_OFFSET,
                &envelope.device_id,
                &secret,
            );

            info!("HMAC verified for device_id={}", device_id);

            if provided_hmac != expected_hmac {
                warn!(
                    "Invalid HMAC for paired device {} message {}",
                    envelope.device_id, envelope.type_
                );
                return Err(format!("Invalid HMAC for device {}", envelope.device_id));
            }

            manager.update_last_seen(&device_id);
            (secret, manager.get_device_name(&device_id), None)
        } else {
            info!(
                "hydrate: device_id={} not in paired_devices, searching by HMAC",
                device_id
            );
            let paired_devices = manager.get_paired_device_records();
            info!("hydrate: total paired devices: {}", paired_devices.len());

            let matching_device = paired_devices.into_iter().find(|device| {
                generate_hmac_for_envelope(
                    message_type,
                    &envelope.payload,
                    envelope.timestamp + APPLE_EPOCH_OFFSET,
                    &envelope.device_id,
                    &device.secret_key,
                ) == provided_hmac
            });

            let Some(previous_device) = matching_device else {
                warn!(
                    "No paired device found for incoming device id {}. This may be a new device trying to connect before pairing completes.",
                    device_id
                );
                return Err(format!(
                    "Unknown paired device {}. Device may need to pair first.",
                    envelope.device_id
                ));
            };

            let migrated_device = manager
                .migrate_device_id(&previous_device.id, &device_id)
                .unwrap_or_else(|| previous_device.clone());

            (
                migrated_device.secret_key,
                Some(migrated_device.name),
                Some(previous_device.id),
            )
        }
    };

    let just_promoted = promote_authenticated_connection(
        conn_id,
        device_id.clone(),
        device_name.clone(),
        secret,
        connections,
        engine_usage,
    )
    .await;

    if let Some(previous_device_id) = migrated_from_device_id {
        warn!(
            "Recovered paired device {} as {} on connection {}",
            previous_device_id, device_id, conn_id
        );
    }

    if just_promoted {
        let emitter = event_emitter.lock().await;
        emitter.emit_connection_changed(true, device_name, Some(device_id), Some("wifi".into()));
        drop(emitter);
        let asr_provider = asr_provider.clone();
        let settings_store = settings_store.clone();
        tokio::spawn(async move {
            prewarm_cloud_asr_if_needed(&asr_provider, &settings_store, "rehydrate-paired").await;
        });
    }

    Ok(())
}

async fn promote_authenticated_connection(
    conn_id: &str,
    device_id: String,
    device_name: Option<String>,
    secret: String,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    engine_usage: &Arc<crate::engine_usage::EngineUsageState>,
) -> bool {
    let mut just_promoted = false;

    let mut conns = connections.write().await;

    // Clean up any stale connection from the same device_id
    let stale_ids: Vec<String> = conns
        .iter()
        .filter(|(id, conn)| {
            *id != conn_id && conn.device_id.as_deref() == Some(device_id.as_str())
        })
        .map(|(id, _)| id.clone())
        .collect();
    for stale_id in &stale_ids {
        info!(
            "Removing stale connection {} for reconnected device {}",
            stale_id, device_id
        );
        // The stale connection's read_loop will eventually error out, but by
        // then `conns.remove` returns None (we already removed it here) and its
        // teardown is skipped. Release resources now so the third-party
        // shortcut hold, ASR background tasks, and engine-usage counter don't
        // leak across the reconnection.
        if let Some(mut stale) = conns.remove(stale_id) {
            release_connection_resources(&mut stale, engine_usage);
        }
    }

    if let Some(conn) = conns.get_mut(conn_id) {
        let was_connected = matches!(
            conn.state,
            ConnectionState::Paired | ConnectionState::Listening
        );
        conn.device_id = Some(device_id);
        conn.device_name = device_name;
        conn.secret_key = Some(secret);
        conn.last_pong = Instant::now();
        if !matches!(conn.state, ConnectionState::Listening) {
            conn.state = ConnectionState::Paired;
        }
        conn.last_audio_activity = None;
        just_promoted = !was_connected;
    }

    just_promoted
}

async fn handle_pair_confirm(
    conn_id: &str,
    envelope: Envelope,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    pairing_manager: &Arc<Mutex<PairingManager>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    asr_provider: &Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
) -> Result<(), String> {
    info!("Handling pairConfirm message from connection {}", conn_id);
    let payload: PairConfirmPayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid pairConfirm payload: {}", e))?;

    info!(
        "PairConfirm payload: ios_id={}, ios_name={}, short_code={}",
        payload.ios_id, payload.ios_name, payload.short_code
    );

    let mut manager = pairing_manager.lock().await;

    // Debug: log pairing mode state
    info!(
        "Pairing mode active: {}, current code: {}",
        manager.is_pairing_mode(),
        manager.get_current_code()
    );

    if manager.is_locked() {
        warn!("Pairing locked due to too many failed attempts");
        return send_error_to_connection(
            conn_id,
            "locked",
            "Too many failed attempts. Please try again later.",
            connections,
        )
        .await;
    }

    if !manager.is_valid_code(&payload.short_code) {
        warn!(
            "Invalid pairing code: {} (expected: {})",
            payload.short_code,
            manager.get_current_code()
        );
        manager.record_failed_attempt();
        return send_error_to_connection(
            conn_id,
            "invalid_code",
            "Invalid pairing code.",
            connections,
        )
        .await;
    }

    let secret_key = manager.confirm_pairing(&payload.ios_id, &payload.ios_name, "wifi");
    info!(
        "Pairing CONFIRMED! secret_key generated for device {} ({})",
        payload.ios_name, payload.ios_id
    );
    drop(manager);

    {
        let mut conns = connections.write().await;
        if let Some(conn) = conns.get_mut(conn_id) {
            conn.device_id = Some(payload.ios_id.clone());
            conn.device_name = Some(payload.ios_name.clone());
            conn.secret_key = Some(secret_key.clone());
            conn.state = ConnectionState::Paired;
            info!(
                "Connection {} updated: device_id={:?}, device_name={:?}, state=Paired",
                conn_id, conn.device_id, conn.device_name
            );
        } else {
            warn!(
                "Connection {} not found when updating pairing state",
                conn_id
            );
        }
    }

    let response = PairSuccessPayload {
        shared_secret: secret_key.clone(),
    };
    info!(
        "Sending PairSuccess response with shared_secret to conn_id={}",
        conn_id
    );
    send_envelope_to_connection(
        conn_id,
        MessageType::PairSuccess,
        &response,
        &windows_device_id(),
        None,
        connections,
    )
    .await?;

    info!("PairSuccess sent successfully, emitting connection-changed event");
    let emitter = event_emitter.lock().await;
    emitter.emit_connection_changed(true, Some(payload.ios_name.clone()), Some(payload.ios_id), Some("wifi".into()));
    drop(emitter);
    let asr_provider = asr_provider.clone();
    let settings_store = settings_store.clone();
    tokio::spawn(async move {
        prewarm_cloud_asr_if_needed(&asr_provider, &settings_store, "pair-confirm").await;
    });
    info!("Pairing flow completed for device {}", payload.ios_name);
    Ok(())
}

async fn handle_ping(
    conn_id: &str,
    envelope: Envelope,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
) -> Result<(), String> {
    let payload: PingPayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid ping payload: {}", e))?;
    let secret = {
        let conns = connections.read().await;
        conns.get(conn_id).and_then(|conn| conn.secret_key.clone())
    };

    // Update last_pong: receiving a Ping from iOS proves the connection is alive.
    // iOS does not respond to our Pings (only handles Pongs), so we rely on
    // iOS's own heartbeat Pings (every 30s) to keep the connection alive.
    {
        let mut conns = connections.write().await;
        if let Some(conn) = conns.get_mut(conn_id) {
            conn.last_pong = Instant::now();
        }
    }

    let response = PongPayload {
        nonce: payload.nonce,
    };
    send_envelope_to_connection(
        conn_id,
        MessageType::Pong,
        &response,
        &windows_device_id(),
        secret.as_deref(),
        connections,
    )
    .await
}

async fn handle_pong(
    conn_id: &str,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
) -> Result<(), String> {
    let mut conns = connections.write().await;
    if let Some(conn) = conns.get_mut(conn_id) {
        conn.last_pong = Instant::now();
    }
    Ok(())
}

async fn handle_result(
    conn_id: &str,
    envelope: Envelope,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    history_store: &Arc<Mutex<crate::speech::HistoryStore>>,
) -> Result<(), String> {
    let payload: ResultPayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid result payload: {}", e))?;
    info!(
        "Received result from {} session {}: {}",
        envelope.device_id, payload.session_id, payload.text
    );
    let device_name = {
        let conns = connections.read().await;
        conns.get(conn_id).and_then(|conn| conn.device_name.clone())
    };

    // Save to history
    {
        let mut store = history_store.lock().await;
        store.add(
            payload.text.clone(),
            device_name.clone().unwrap_or_else(|| "iOS".to_string()),
            Some(payload.session_id.clone()),
            None,
        );
    }

    inject_text(&payload.text);
    let emitter = event_emitter.lock().await;
    emitter.emit_recognition_result(
        payload.text,
        payload.language,
        payload.session_id,
        device_name,
    );
    Ok(())
}

async fn handle_text_message(
    conn_id: &str,
    envelope: Envelope,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    history_store: &Arc<Mutex<crate::speech::HistoryStore>>,
) -> Result<(), String> {
    let payload: TextMessagePayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid textMessage payload: {}", e))?;
    info!(
        "Received text message from {} session {}: {}",
        envelope.device_id, payload.session_id, payload.text
    );

    let device_name = {
        let conns = connections.read().await;
        if let Some(conn) = conns.get(conn_id) {
            info!(
                "Connection {} state: {:?}, device_name: {:?}",
                conn_id, conn.state, conn.device_name
            );
            conn.device_name.clone()
        } else {
            warn!(
                "Connection {} not found when handling text message",
                conn_id
            );
            None
        }
    };

    // Save to history
    {
        let mut store = history_store.lock().await;
        store.add(
            payload.text.clone(),
            device_name.clone().unwrap_or_else(|| "iOS".to_string()),
            Some(payload.session_id.clone()),
            None,
        );
    }

    info!("Injecting text: {}", payload.text);
    inject_text(&payload.text);
    info!("Text injection completed");

    let emitter = event_emitter.lock().await;
    emitter.emit_recognition_result(
        payload.text,
        payload.language,
        payload.session_id,
        device_name,
    );
    info!("Recognition result event emitted");
    Ok(())
}

async fn handle_partial_result(
    _conn_id: &str,
    envelope: Envelope,
    event_emitter: &Arc<Mutex<EventEmitter>>,
) -> Result<(), String> {
    let payload: PartialResultPayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid partialResult payload: {}", e))?;
    let emitter = event_emitter.lock().await;
    emitter.emit_partial_result(payload.text, payload.language, payload.session_id);
    Ok(())
}

async fn handle_audio_start(
    conn_id: &str,
    envelope: Envelope,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    asr_provider: &Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
    onnx_engine: Option<&Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>>,
    onnx_loading: Option<&Arc<std::sync::atomic::AtomicBool>>,
    sensevoice_engine: Option<
        &Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>,
    >,
    engine_usage: &Arc<crate::engine_usage::EngineUsageState>,
) -> Result<(), String> {
    let payload: AudioStartPayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid audioStart payload: {}", e))?;

    let device_name = {
        let conns = connections.read().await;
        conns.get(conn_id).and_then(|conn| conn.device_name.clone())
    };

    // 立即反馈 listening-started：不挡在引擎 setup 之后（setup 仍同步进行以保证
    // audioData 到达时引擎就绪，但前端/悬浮窗现在即时响应）。
    {
        let asr_engine_preview = {
            let settings = settings_store.lock().await;
            settings.get().asr_engine.clone()
        };
        let emitter = event_emitter.lock().await;
        if asr_engine_preview == "third_party" {
            emitter.emit_listening_started_without_overlay(
                payload.session_id.clone(),
                device_name.clone(),
            );
        } else {
            emitter.emit_listening_started(payload.session_id.clone(), device_name.clone());
        }
    }

    let asr_engine = {
        let settings = settings_store.lock().await;
        let engine = settings.get().asr_engine.clone();
        info!(
            "handle_audio_start: asr_engine from settings = {:?}",
            engine
        );
        engine
    };

    let streaming_cloud_asr = if asr_engine == "cloud" {
        let provider_guard = asr_provider.lock().await;
        if let Some(provider) = provider_guard.as_ref() {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let final_tx = Arc::new(std::sync::Mutex::new(Some(tx)));
            let latest_text = Arc::new(std::sync::Mutex::new(String::new()));
            let latest_text_clone = latest_text.clone();
            let session_id = payload.session_id.clone();
            let emitter_arc = event_emitter.clone();

            let callback: crate::asr::AsrResultCallback = Arc::new(move |result| {
                if result.text.trim().is_empty() {
                    return;
                }

                if let Ok(mut latest) = latest_text_clone.lock() {
                    *latest = result.text.clone();
                }

                if let Ok(emitter) = emitter_arc.try_lock() {
                    emitter.emit_partial_result(
                        result.text.clone(),
                        "zh-CN".to_string(),
                        session_id.clone(),
                    );
                }

                if result.is_final {
                    if let Ok(mut sender) = final_tx.lock() {
                        if let Some(tx) = sender.take() {
                            let _ = tx.send(result.text.clone());
                        }
                    }
                }
            });

            let mut session = provider.create_session(callback);
            provider.connect_session(&mut session).await?;
            Some(StreamingCloudAsrState {
                session: Arc::new(Mutex::new(session)),
                final_rx: rx,
                latest_text,
            })
        } else {
            None
        }
    } else {
        None
    };

    // Start Qwen3 VAD segmented recognition when using qwen3_local engine
    let (qwen3_vad, qwen3_vad_poll_task) = if asr_engine == "qwen3_local" {
        let (model_size, _language) = {
            let settings = settings_store.lock().await;
            let s = settings.get();
            (s.qwen3_asr.model_size.clone(), s.qwen3_asr.language.clone())
        };

        // Verify binary exists upfront
        if let Err(e) = crate::qwen_asr::check_binary_available() {
            warn!("Qwen3-ASR binary not found: {}", e);
            (None, None)
        } else {
            let vad_config = crate::vad::VadConfig::default();

            let vad_state = Qwen3VadState {
                vad: crate::vad::VadSession::new(vad_config),
                current_chunk: Vec::new(),
                accumulated_text: Arc::new(std::sync::Mutex::new(String::new())),
                pending_tasks: Vec::new(),
                model_size: model_size.clone(),
                sample_rate: payload.sample_rate,
                channels: payload.channels,
            };

            // No separate poll task needed — recognition results are emitted
            // directly from spawned per-segment tasks via event_emitter.
            info!(
                "Qwen3 VAD segmented recognition initialized for model {}",
                model_size
            );
            (Some(vad_state), None)
        }
    } else {
        (None, None)
    };

    // Auto-load SenseVoice engine in background if selected and not yet loaded.
    if asr_engine == "sensevoice" {
        if let Some(sv_engine) = sensevoice_engine {
            let needs_load = sv_engine.lock().unwrap().is_none();
            if needs_load && crate::sensevoice::model::is_model_downloaded() {
                let model_dir = crate::sensevoice::model::get_model_dir();
                let sv_bg = sv_engine.clone();
                tokio::spawn(async move {
                    let res = tokio::task::spawn_blocking(move || {
                        crate::sensevoice::SenseVoiceEngine::new(&model_dir)
                    })
                    .await;
                    match res {
                        Ok(Ok(engine)) => {
                            *sv_bg.lock().unwrap() = Some(engine);
                            info!("SenseVoice engine auto-loaded (background)");
                        }
                        Ok(Err(e)) => warn!("SenseVoice auto-load failed: {}", e),
                        Err(e) => warn!("SenseVoice auto-load task error: {}", e),
                    }
                });
            } else if needs_load {
                let emitter = event_emitter.lock().await;
                emitter.emit_error(
                    "asr_sensevoice_not_loaded".to_string(),
                    "SenseVoice model not downloaded. Please download in settings first."
                        .to_string(),
                    true,
                );
            }
        }
    }

    // Start ONNX streaming recognition when using qwen3_onnx engine
    let qwen3_onnx_state = if asr_engine == "qwen3_onnx" {
        if let Some(engine_arc) = onnx_engine {
            // Auto-load engine in background if not loaded but model is downloaded.
            // Must NOT block handle_audio_start (which blocks read_loop), otherwise
            // heartbeat processing stalls and the connection times out.
            let needs_load = {
                let engine_guard = engine_arc.lock().unwrap();
                engine_guard.is_none()
            };

            if needs_load {
                // Check if loading is already in progress (from startup pre-load or another connection)
                let already_loading = onnx_loading
                    .map_or(false, |flag| flag.load(std::sync::atomic::Ordering::SeqCst));

                if already_loading {
                    info!("ONNX engine already loading in background (started elsewhere), waiting for it...");
                } else if crate::qwen3_onnx::model::is_onnx_model_downloaded("0.6b") {
                    // Set loading flag before spawning
                    if let Some(flag) = onnx_loading {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    let model_dir = crate::qwen3_onnx::model::get_onnx_model_dir("0.6b");
                    info!(
                        "ONNX engine not loaded, auto-loading in background from {}...",
                        model_dir.display()
                    );
                    let engine_arc_bg = engine_arc.clone();
                    let emitter_bg = event_emitter.clone();
                    let loading_flag = onnx_loading.cloned();
                    tokio::spawn(async move {
                        let result = tokio::task::spawn_blocking(move || {
                            crate::qwen3_onnx::engine::Qwen3AsrEngine::new(&model_dir)
                        })
                        .await;

                        // Clear loading flag
                        if let Some(ref flag) = loading_flag {
                            flag.store(false, std::sync::atomic::Ordering::SeqCst);
                        }

                        match result {
                            Ok(Ok(engine)) => {
                                let mut guard = engine_arc_bg.lock().unwrap();
                                *guard = Some(engine);
                                info!("ONNX engine auto-loaded successfully (background)");
                            }
                            Ok(Err(e)) => {
                                warn!("Auto-load ONNX engine failed: {}", e);
                                let emitter = emitter_bg.lock().await;
                                emitter.emit_error(
                                    "asr_onnx_load_failed".to_string(),
                                    format!("Failed to load ONNX engine: {}", e),
                                    true,
                                );
                            }
                            Err(e) => {
                                warn!("Auto-load ONNX engine task error: {}", e);
                                let emitter = emitter_bg.lock().await;
                                emitter.emit_error(
                                    "asr_onnx_load_failed".to_string(),
                                    format!("Task error: {}", e),
                                    true,
                                );
                            }
                        }
                    });
                    // Continue immediately — streaming interval won't start until engine is loaded,
                    // but audio data will be buffered. Final transcription in handle_audio_end
                    // will use the engine once background load completes.
                } else {
                    let emitter = event_emitter.lock().await;
                    emitter.emit_error(
                        "asr_onnx_not_loaded".to_string(),
                        "ONNX model not downloaded. Please download in settings first.".to_string(),
                        true,
                    );
                }
            }

            // Check if engine is already loaded (was loaded previously, not just now)
            let is_loaded = {
                let engine_guard = engine_arc.lock().unwrap();
                engine_guard.is_some()
            };

            if !is_loaded {
                // Engine not loaded yet (auto-loading in background).
                // Set up a minimal state that buffers audio but skips streaming interval.
                // The interval will be effectively a no-op since engine is None inside spawn_blocking.
                let audio_buffer = Arc::new(tokio::sync::Mutex::new(Vec::new()));
                let cancel_token = tokio_util::sync::CancellationToken::new();
                let last_partial = Arc::new(std::sync::Mutex::new(String::new()));
                let engine_ref = engine_arc.clone();
                let session_id = payload.session_id.clone();

                let buf = audio_buffer.clone();
                let last_p = last_partial.clone();
                let cancel = cancel_token.clone();
                let emitter_arc = event_emitter.clone();

                let handle = tokio::spawn(async move {
                    // Wait a bit for engine to load, then start polling
                    let mut wait_count = 0u32;
                    loop {
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = tokio::time::sleep(std::time::Duration::from_millis(500)) => {
                                let buf_guard = buf.lock().await;
                                let len = buf_guard.len();
                                if len < 4800 { continue; }
                                let pcm = buf_guard.clone();
                                drop(buf_guard);

                                let engine_clone = engine_ref.clone();
                                let result = tokio::task::spawn_blocking(move || {
                                    let guard = engine_clone.lock().unwrap();
                                    if let Some(ref engine) = *guard {
                                        engine.transcribe(&pcm, 16000).ok()
                                    } else {
                                        wait_count += 1;
                                        if wait_count <= 3 {
                                            info!("ONNX engine still loading, waiting... (attempt {})", wait_count);
                                        }
                                        None
                                    }
                                }).await;

                                if let Ok(Some(text)) = result {
                                    if !text.is_empty() {
                                        let should_emit = {
                                            let mut last = last_p.lock().unwrap();
                                            if *last != text {
                                                *last = text.clone();
                                                true
                                            } else {
                                                false
                                            }
                                        };
                                        if should_emit {
                                            let emitter = emitter_arc.lock().await;
                                            emitter.emit_partial_result(text, "auto".to_string(), session_id.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                });

                info!("Qwen3 ONNX streaming initialized (engine loading in background)");
                Some(Qwen3OnnxState {
                    engine: engine_arc.clone(),
                    audio_buffer,
                    interval_handle: Some(handle),
                    last_partial,
                    cancel_token,
                })
            } else {
                let audio_buffer = Arc::new(tokio::sync::Mutex::new(Vec::new()));
                let cancel_token = tokio_util::sync::CancellationToken::new();
                let last_partial = Arc::new(std::sync::Mutex::new(String::new()));
                let engine_ref = engine_arc.clone();
                let session_id = payload.session_id.clone();

                let buf = audio_buffer.clone();
                let last_p = last_partial.clone();
                let cancel = cancel_token.clone();
                let emitter_arc = event_emitter.clone();

                let handle = tokio::spawn(async move {
                    let mut interval = tokio::time::interval(std::time::Duration::from_millis(500));
                    loop {
                        tokio::select! {
                            _ = cancel.cancelled() => break,
                            _ = interval.tick() => {
                                let buf_guard = buf.lock().await;
                                let len = buf_guard.len();
                                if len < 4800 { continue; }
                                let pcm = buf_guard.clone();
                                drop(buf_guard);

                                let engine_clone = engine_ref.clone();
                                let result = tokio::task::spawn_blocking(move || {
                                    let guard = engine_clone.lock().unwrap();
                                    if let Some(ref engine) = *guard {
                                        engine.transcribe(&pcm, 16000).ok()
                                    } else {
                                        None
                                    }
                                }).await;

                                if let Ok(Some(text)) = result {
                                    if !text.is_empty() {
                                        let should_emit = {
                                            let mut last = last_p.lock().unwrap();
                                            if *last != text {
                                                *last = text.clone();
                                                true
                                            } else {
                                                false
                                            }
                                        };
                                        if should_emit {
                                            let emitter = emitter_arc.lock().await;
                                            emitter.emit_partial_result(text, "auto".to_string(), session_id.clone());
                                        }
                                    }
                                }
                            }
                        }
                    }
                });

                info!("Qwen3 ONNX streaming recognition initialized");
                Some(Qwen3OnnxState {
                    engine: engine_arc.clone(),
                    audio_buffer,
                    interval_handle: Some(handle),
                    last_partial,
                    cancel_token,
                })
            }
        } else {
            let emitter = event_emitter.lock().await;
            emitter.emit_error(
                "asr_onnx_not_loaded".to_string(),
                "ONNX engine not loaded. Please load it in settings first.".to_string(),
                true,
            );
            None
        }
    } else {
        None
    };

    // Third-party ASR: prepare virtual mic first, then trigger the external app shortcut.
    let mut third_party_shortcut_mode = None;
    let mut third_party_default_input_guard = None;
    let third_party_keys = if asr_engine == "third_party" {
        let tp_settings = {
            let settings = settings_store.lock().await;
            settings.get_active_third_party_profile().unwrap_or_else(|| {
                crate::settings::ThirdPartyProfile {
                    id: String::new(),
                    name: "Third-party ASR".into(),
                    shortcut: "右 Alt".into(),
                    shortcut_mode: "hold".into(),
                    pre_delay_ms: 100,
                    use_virtual_mic: true,
                    builtin: false,
                }
            })
        };

        let mut virtual_mic_ready = true;
        if tp_settings.use_virtual_mic {
            let (vmic_active, _) = get_virtual_mic_info();
            if !vmic_active {
                match crate::virtual_mic::VirtualMicHandle::start("CABLE") {
                    Ok(queue) => {
                        set_global_virtual_mic(queue);
                        info!("Third-party ASR: auto-started virtual mic before shortcut");
                    }
                    Err(e) => {
                        warn!(
                            "Third-party ASR: failed to auto-start virtual mic before shortcut: {}",
                            e
                        );
                        let emitter = event_emitter.lock().await;
                        emitter.emit_error(
                            "third_party_virtual_mic_failed".to_string(),
                            format!("Failed to start virtual microphone: {}", e),
                            true,
                        );
                        virtual_mic_ready = false;
                    }
                }
            }
        }

        let mut input_ready = virtual_mic_ready;
        if input_ready && tp_settings.use_virtual_mic {
            match prepare_third_party_default_input_guard() {
                Ok(guard) => {
                    if let Some(ref guard) = guard {
                        #[cfg(target_os = "macos")]
                        info!(
                            "Third-party ASR: default input guard active, previous={}",
                            guard.previous_device_name()
                        );
                    }
                    third_party_default_input_guard = guard;
                }
                Err(e) => {
                    warn!(
                        "Third-party ASR: failed to route default input to virtual mic: {}",
                        e
                    );
                    let emitter = event_emitter.lock().await;
                    emitter.emit_error(
                        "third_party_default_input_failed".to_string(),
                        format!("Failed to route default microphone to virtual microphone: {}", e),
                        true,
                    );
                    input_ready = false;
                }
            }
        }

        if !input_ready {
            None
        } else if {
            #[cfg(windows)]
            { crate::shortcut_recorder::is_recording() }
            #[cfg(not(windows))]
            { crate::shortcut_recorder_macos::is_recording() }
        } {
            // Shortcut recorder is active — skip third-party ASR to avoid interference
            info!("Third-party ASR: skipping shortcut — shortcut recorder is active");
            None
        } else if tp_settings.shortcut.is_empty() {
            let emitter = event_emitter.lock().await;
            emitter.emit_error("third_party_no_shortcut".to_string(),
                "Third-party ASR shortcut is not configured. Please configure it in Settings first.".to_string(), true);
            None
        } else {
            match crate::injection::parse_shortcut(&tp_settings.shortcut) {
                Ok(keys) => {
                    let delay = tp_settings.pre_delay_ms;
                    if delay > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                    }
                    let mode = if tp_settings.shortcut_mode.eq_ignore_ascii_case("toggle") {
                        "toggle"
                    } else {
                        "hold"
                    };
                    third_party_shortcut_mode = Some(mode.to_string());
                    crate::injection::shortcut_key_down(&keys);
                    info!(
                        "Third-party ASR: shortcut key_down {:?}, mode={}",
                        keys, mode
                    );
                    if mode == "toggle" {
                        crate::injection::shortcut_key_up(&keys);
                        info!("Third-party ASR: shortcut tap released {:?}", keys);
                    }
                    Some(keys)
                }
                Err(e) => {
                    let emitter = event_emitter.lock().await;
                    emitter.emit_error(
                        "third_party_bad_shortcut".to_string(),
                        format!("Failed to parse shortcut: {}", e),
                        true,
                    );
                    None
                }
            }
        }
    } else {
        None
    };

    if asr_engine == "third_party" && third_party_keys.is_none() {
        release_third_party_default_input_guard(third_party_default_input_guard.take());
    }

    let mut conns = connections.write().await;
    if let Some(conn) = conns.get_mut(conn_id) {
        // Cancel old ASR states from previous session to prevent leaked background tasks
        if let Some(old_onnx) = conn.qwen3_onnx_state.take() {
            old_onnx.cancel_token.cancel();
            if let Some(h) = old_onnx.interval_handle {
                h.abort();
            }
        }
        if let Some(old_poll) = conn.qwen3_vad_poll_task.take() {
            old_poll.abort();
        }
        if let Some(old_cloud) = conn.streaming_cloud_asr.take() {
            // Drop the old cloud ASR session — the WebSocket is cleaned up on drop
            drop(old_cloud);
        }
        // Abort any pending VAD recognition tasks
        if let Some(old_vad) = conn.qwen3_vad.take() {
            for task in old_vad.pending_tasks {
                task.abort();
            }
        }

        conn.state = ConnectionState::Listening;
        conn.current_session_id = Some(payload.session_id.clone());
        conn.defer_injection = payload.defer_injection;
        if payload.defer_injection {
            info!(
                "defer_injection enabled for session {} (识别完不自动注入)",
                payload.session_id
            );
        }
        // Track usage for idle-reaping of heavy local engines: begin session +
        // snapshot the engine so handle_audio_end / disconnect can balance it.
        if asr_engine == "sensevoice" || asr_engine == "qwen3_onnx" {
            engine_usage.begin_session(&asr_engine);
            conn.session_asr_engine = Some(asr_engine.clone());
        } else {
            conn.session_asr_engine = None;
        }
        conn.last_audio_activity = Some(Instant::now());
        conn.virtual_mic_bytes_sent = 0;
        conn.streaming_cloud_asr = streaming_cloud_asr;
        conn.qwen3_vad = qwen3_vad;
        conn.qwen3_vad_poll_task = qwen3_vad_poll_task;
        conn.qwen3_onnx_state = qwen3_onnx_state;
        cleanup_third_party_session(conn, "new audio start");
        conn.third_party_shortcut_keys = third_party_keys;
        conn.third_party_shortcut_mode = third_party_shortcut_mode;
        conn.third_party_default_input_guard = third_party_default_input_guard;
        conn.audio_buffer.clear();
        conn.audio_sample_rate = payload.sample_rate;
        conn.audio_channels = payload.channels;

        // Flush virtual mic queue to prevent stale audio from previous session
        if let Ok(guard) = VIRTUAL_MIC.read() {
            if let Some(ref queue) = *guard {
                queue.clear();
            }
        }

        // ALSO drain the cross-process SHM ring (the driver reads from this, not
        // the PcmQueue). When the driver falls behind burst delivery, the prior
        // session's audio piles up here (observed up to ~1.2s) and gets delivered
        // into the next capture — causing cross-session contamination AND clipping
        // the new session's tail (driver never catches up). Draining resets the
        // driver to the new session's start.
        #[cfg(target_os = "macos")]
        {
            if let Ok(consumer) = crate::shm_ring::ShmConsumer::open() {
                let drained = consumer.drain();
                if drained > 0 {
                    info!(
                        "[VMIC] audioStart session={}: drained {} stale samples (~{} ms) from SHM ring",
                        payload.session_id,
                        drained,
                        drained / 48
                    );
                }
            }
        }
    }

    Ok(())
}

async fn handle_audio_data(
    conn_id: &str,
    envelope: Envelope,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
) -> Result<(), String> {
    let payload: AudioDataPayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid audioData payload: {}", e))?;

    let (streaming_session, vad_events, onnx_audio_data) = {
        let mut conns = connections.write().await;
        if let Some(conn) = conns.get_mut(conn_id) {
            // Reject stale audio data from a previous session
            if let Some(ref current_sid) = conn.current_session_id {
                if payload.session_id != *current_sid {
                    warn!(
                        "Ignoring stale audioData for session {} (current: {})",
                        payload.session_id, current_sid
                    );
                    return Ok(());
                }
            } else {
                // No active session — discard late audio
                return Ok(());
            }

            conn.audio_buffer.extend_from_slice(&payload.audio_data);
            conn.last_audio_activity = Some(Instant::now());

            // Push to virtual microphone (VB-Cable) if active
            let converted_vmic_audio = convert_pcm16_to_virtual_mic_format(
                &payload.audio_data,
                conn.audio_sample_rate,
                conn.audio_channels,
            );
            if !converted_vmic_audio.is_empty() {
                push_to_virtual_mic(&converted_vmic_audio);
                conn.virtual_mic_bytes_sent += converted_vmic_audio.len();
                if conn.virtual_mic_bytes_sent == converted_vmic_audio.len() {
                    info!(
                        "Third-party ASR: first audio chunk sent to virtual mic, input={} bytes @{}Hz/{}ch, output={} bytes @{}Hz/1ch",
                        payload.audio_data.len(),
                        conn.audio_sample_rate,
                        conn.audio_channels,
                        converted_vmic_audio.len(),
                        VIRTUAL_MIC_SAMPLE_RATE
                    );
                }
            }
            let cloud = conn
                .streaming_cloud_asr
                .as_ref()
                .map(|state| state.session.clone());

            // Run VAD on incoming audio for Qwen3 segmented recognition
            let vad_evts = if let Some(ref mut vad_state) = conn.qwen3_vad {
                let events = vad_state.vad.feed(&payload.audio_data);
                // Always accumulate audio in current_chunk regardless of VAD state
                vad_state
                    .current_chunk
                    .extend_from_slice(&payload.audio_data);
                events
            } else {
                Vec::new()
            };

            // Feed audio to ONNX streaming buffer
            let onnx_buf = if let Some(ref onnx_state) = conn.qwen3_onnx_state {
                Some(onnx_state.audio_buffer.clone())
            } else {
                None
            };

            (cloud, vad_evts, onnx_buf)
        } else {
            (None, Vec::new(), None)
        }
    };

    // Feed audio data to ONNX buffer
    if let Some(onnx_buf) = onnx_audio_data {
        let f32_samples: Vec<f32> = payload
            .audio_data
            .chunks(2)
            .filter_map(|c| {
                if c.len() == 2 {
                    Some(i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                } else {
                    None
                }
            })
            .collect();
        onnx_buf.lock().await.extend(f32_samples);
    }

    if let Some(session) = streaming_session {
        let mut guard = session.lock().await;
        guard.send_audio(&payload.audio_data).await?;
    }

    // Process VAD events: on SpeechEnd, spawn recognition for the completed segment
    for event in vad_events {
        match event {
            crate::vad::VadEvent::SpeechStart => {
                info!("VAD detected speech start");
            }
            crate::vad::VadEvent::SpeechEnd { audio } => {
                info!(
                    "VAD detected speech end, segment size: {} bytes",
                    audio.len()
                );

                // Extract segment data and reset current_chunk
                let (segment_audio, model_size, sample_rate, channels, accumulated, session_id) = {
                    let mut conns = connections.write().await;
                    if let Some(conn) = conns.get_mut(conn_id) {
                        if let Some(ref mut vad_state) = conn.qwen3_vad {
                            let audio = std::mem::take(&mut vad_state.current_chunk);
                            let ms = vad_state.model_size.clone();
                            let sr = vad_state.sample_rate;
                            let ch = vad_state.channels;
                            let acc = vad_state.accumulated_text.clone();
                            let sid = conn.current_session_id.clone().unwrap_or_default();
                            (audio, ms, sr, ch, acc, sid)
                        } else {
                            continue;
                        }
                    } else {
                        continue;
                    }
                };

                // Use the VAD-detected segment audio (not current_chunk which is all audio)
                let audio_to_recognize = if audio.is_empty() {
                    segment_audio
                } else {
                    audio
                };

                let emitter_arc = event_emitter.clone();
                let handle = tokio::spawn(async move {
                    match recognize_chunk(&audio_to_recognize, sample_rate, channels, &model_size)
                        .await
                    {
                        Ok(text) if !text.trim().is_empty() => {
                            info!("VAD segment recognized: {}", text);

                            // Append to accumulated text
                            let new_accumulated = {
                                let mut acc = accumulated.lock().unwrap();
                                if !acc.is_empty() {
                                    acc.push_str(&text);
                                } else {
                                    *acc = text.clone();
                                }
                                acc.clone()
                            };

                            // Emit partial result with accumulated text
                            let emitter = emitter_arc.lock().await;
                            emitter.emit_partial_result(
                                new_accumulated,
                                "zh-CN".to_string(),
                                session_id,
                            );
                        }
                        Ok(_) => {
                            info!("VAD segment: empty recognition result");
                        }
                        Err(e) => {
                            warn!("VAD segment recognition failed: {}", e);
                        }
                    }
                });

                // Store the task handle
                {
                    let mut conns = connections.write().await;
                    if let Some(conn) = conns.get_mut(conn_id) {
                        if let Some(ref mut vad_state) = conn.qwen3_vad {
                            vad_state.pending_tasks.push(handle);
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

#[derive(Debug, Clone)]
struct SavedHistoryAudio {
    path: String,
    bytes: usize,
}

fn save_history_audio_file(
    audio_data: &[u8],
    sample_rate: u32,
    channels: u32,
    session_id: &str,
    data_dir: &std::path::Path,
) -> Option<SavedHistoryAudio> {
    if audio_data.is_empty() {
        return None;
    }

    let base_dir = data_dir.join("audio_records");

    if let Err(error) = std::fs::create_dir_all(&base_dir) {
        warn!("Failed to create audio history directory: {}", error);
        return None;
    }

    let safe_session_id: String = session_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let path = base_dir.join(format!("{}.wav", safe_session_id));

    match crate::qwen_asr::write_wav_file(&path, audio_data, sample_rate, channels) {
        Ok(()) => {
            let bytes = std::fs::metadata(&path)
                .map(|metadata| metadata.len() as usize)
                .unwrap_or(audio_data.len());
            Some(SavedHistoryAudio {
                path: path.to_string_lossy().to_string(),
                bytes,
            })
        }
        Err(error) => {
            warn!("Failed to save history audio: {}", error);
            None
        }
    }
}

/// Spawn a fire-and-forget background task that re-recognizes a just-saved
/// history record with a built-in engine (sensevoice → qwen3_onnx →
/// qwen3_local → cloud). Used after a third-party record is stored with a
/// placeholder text, so the saved audio gets a real transcription without
/// blocking the live capture path.
///
/// The engine Arcs are passed as `Option` because `ConnectionManager`'s
/// setters wire them lazily; if a heavy engine was never configured the slot
/// is `None` and the background task simply has no access to it (the resolver
/// will then skip that engine).
fn spawn_background_recognize(
    history_store: Arc<Mutex<crate::speech::HistoryStore>>,
    asr_provider: Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
    settings_store: Arc<Mutex<crate::settings::SettingsStore>>,
    onnx_engine: Option<Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>>,
    sensevoice_engine: Option<Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>>,
    engine_usage: Arc<crate::engine_usage::EngineUsageState>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    record_id: String,
) {
    // Pull the app handle (if set) so the background task can emit a
    // history-text-updated event when recognition completes. This must happen
    // on the async runtime because the emitter lock is a tokio Mutex.
    let event_emitter = event_emitter.clone();
    tokio::spawn(async move {
        let app_handle = {
            let emitter = event_emitter.lock().await;
            emitter.app_handle()
        };

        // If neither a heavy local engine nor cloud is available, the resolver
        // inside the impl will return Err quickly — no point spawning the full
        // machinery when there's genuinely nothing to transcribe with. But
        // determining that requires locking the engines anyway, so we just call
        // through and let it no-op on its own; the cost is one settings read.
        crate::commands::background_recognize_history_audio(
            history_store,
            settings_store,
            asr_provider,
            onnx_engine.unwrap_or_else(|| {
                // No ONNX engine configured — synthesize an empty slot so the
                // impl's ensure_*_loaded path returns Err gracefully.
                Arc::new(std::sync::Mutex::new(None))
            }),
            sensevoice_engine.unwrap_or_else(|| {
                Arc::new(std::sync::Mutex::new(None))
            }),
            engine_usage,
            app_handle,
            record_id,
        )
        .await;
    });
}

async fn handle_audio_end(
    conn_id: &str,
    envelope: Envelope,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    history_store: &Arc<Mutex<crate::speech::HistoryStore>>,
    asr_provider: &Arc<Mutex<Option<crate::asr::VolcengineProvider>>>,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
    onnx_engine: Option<&Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>>,
    sensevoice_engine: Option<
        &Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>,
    >,
    engine_usage: &Arc<crate::engine_usage::EngineUsageState>,
) -> Result<(), String> {
    let payload: AudioEndPayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid audioEnd payload: {}", e))?;

    // Extract audio buffer and device info
    let (
        audio_data,
        sample_rate,
        channels,
        device_name,
        session_id,
        secret_key,
        ios_device_id,
        streaming_cloud_asr,
        qwen3_vad_state,
        qwen3_vad_poll_task,
        qwen3_onnx_state,
        third_party_keys,
        third_party_shortcut_mode,
        mut third_party_default_input_guard,
        session_asr_engine,
        defer_injection,
    ) = {
        let mut conns = connections.write().await;
        // If the connection has already been removed (e.g. BLE disconnect ran
        // `remove_ble_connection` concurrently), we still must emit
        // `listening-stopped` so the frontend doesn't stay stuck on
        // "正在发送语音". Fall back to the session_id carried in the payload.
        let Some(conn) = conns.get_mut(conn_id) else {
            warn!(
                "handle_audio_end: connection {} not found; emitting fallback listening-stopped for session {}",
                conn_id, payload.session_id
            );
            let emitter = event_emitter.lock().await;
            emitter.emit_listening_stopped(payload.session_id.clone());
            return Ok(());
        };
        conn.state = ConnectionState::Paired;
        let sid = conn
            .current_session_id
            .clone()
            .unwrap_or(payload.session_id.clone());
        conn.current_session_id = None;
        conn.last_audio_activity = None;
        let streaming = conn.streaming_cloud_asr.take();
        let vad = conn.qwen3_vad.take();
        let poll_task = conn.qwen3_vad_poll_task.take();
        let onnx = conn.qwen3_onnx_state.take();
        let tp_keys = conn.third_party_shortcut_keys.take();
        let tp_mode = conn.third_party_shortcut_mode.take();
        let tp_default_input_guard = conn.third_party_default_input_guard.take();
        let session_asr_engine = conn.session_asr_engine.take();
        let defer_injection = conn.defer_injection;
        let buf = std::mem::take(&mut conn.audio_buffer);
        let sr = conn.audio_sample_rate;
        let ch = conn.audio_channels;
        let dn = conn.device_name.clone();
        let sk = conn.secret_key.clone();
        let did = conn.device_id.clone();
        (
            buf, sr, ch, dn, sid, sk, did, streaming, vad, poll_task, onnx, tp_keys, tp_mode,
            tp_default_input_guard, session_asr_engine, defer_injection,
        )
    };

    // Stop the VAD poll task if running
    if let Some(handle) = qwen3_vad_poll_task {
        handle.abort();
    }

    // Emit listening-stopped event
    let emitter = event_emitter.lock().await;
    emitter.emit_listening_stopped(session_id.clone());
    drop(emitter);

    if audio_data.is_empty() {
        release_third_party_shortcut(
            third_party_keys.as_ref(),
            third_party_shortcut_mode.as_deref(),
            "empty audio end",
        );
        release_third_party_default_input_guard(third_party_default_input_guard.take());
        // Balance begin_session even when the captured audio is empty, so the
        // active-sessions counter can't leak and block idle-reaping.
        if let Some(eng) = &session_asr_engine {
            engine_usage.end_session(eng);
        }
        return Ok(());
    }

    let data_dir = {
        let store = settings_store.lock().await;
        store.get_data_dir()
    };

    let history_audio = save_history_audio_file(&audio_data, sample_rate, channels, &session_id, &data_dir);
    let history_audio_path = history_audio.as_ref().map(|audio| audio.path.clone());
    let history_audio_bytes = history_audio.as_ref().map(|audio| audio.bytes);
    let audio_duration_ms = if sample_rate > 0 && channels > 0 {
        Some(((audio_data.len() as u64) * 1000) / (sample_rate as u64 * channels as u64 * 2))
    } else {
        None
    };

    // Determine which ASR engine to use
    let asr_engine = {
        let settings = settings_store.lock().await;
        settings.get().asr_engine.clone()
    };

    // Third-party ASR: release shortcut keys, save the original audio, and skip built-in recognition/injection.
    if asr_engine == "third_party" {
        let stop_delay_ms = {
            let settings = settings_store.lock().await;
            settings.get_active_third_party_profile()
                .map(|p| p.pre_delay_ms)
                .unwrap_or(100)
                .max(300)
                .min(1500)
        };
        tokio::time::sleep(Duration::from_millis(stop_delay_ms)).await;
        release_third_party_shortcut(
            third_party_keys.as_ref(),
            third_party_shortcut_mode.as_deref(),
            "audio end",
        );
        release_third_party_default_input_guard(third_party_default_input_guard.take());

        let app_name = {
            let settings = settings_store.lock().await;
            let app_name = settings.get_active_third_party_profile()
                .map(|p| p.name)
                .unwrap_or_default();
            if app_name.trim().is_empty() {
                "Third-party ASR".to_string()
            } else {
                app_name
            }
        };
        let mut store = history_store.lock().await;
        let new_record_id = store.add_with_audio(
            format!("{} original audio", app_name),
            device_name.clone().unwrap_or_else(|| "iOS".to_string()),
            Some(session_id.clone()),
            history_audio_path.clone(),
            Some(sample_rate),
            Some(channels),
            history_audio_bytes,
            audio_duration_ms,
            Some(asr_engine.clone()),
        );
        drop(store);

        info!(
            "Third-party ASR: audio end processed, original audio saved: {:?}",
            history_audio_path
        );
        if let Some(eng) = &session_asr_engine {
            engine_usage.end_session(eng);
        }

        // Spawn a background local re-recognition so the saved audio gets a
        // real transcription from a built-in engine (sensevoice → qwen3_onnx
        // → qwen3_local → cloud). Fire-and-forget: failures are logged but
        // never block the live capture path. If no local engine is available
        // (e.g. no model downloaded) the spawn resolves quickly and no-ops.
        spawn_background_recognize(
            history_store.clone(),
            asr_provider.clone(),
            settings_store.clone(),
            onnx_engine.cloned(),
            sensevoice_engine.cloned(),
            engine_usage.clone(),
            event_emitter,
            new_record_id,
        );

        return Ok(());
    }

    let text_result = if let Some(mut streaming_state) = streaming_cloud_asr {
        {
            let mut session = streaming_state.session.lock().await;
            session.finish().await?;
        }

        match tokio::time::timeout(Duration::from_secs(10), &mut streaming_state.final_rx).await {
            Ok(Ok(text)) if !text.trim().is_empty() => Ok(text),
            Ok(Ok(_)) | Ok(Err(_)) | Err(_) => {
                let latest = streaming_state
                    .latest_text
                    .lock()
                    .map(|value| value.clone())
                    .unwrap_or_default();
                if latest.trim().is_empty() {
                    Err("Cloud ASR streaming finished without final result".to_string())
                } else {
                    Ok(latest)
                }
            }
        }
    } else if asr_engine == "cloud" {
        // Cloud ASR via Volcengine
        let provider_guard = asr_provider.lock().await;
        match provider_guard.as_ref() {
            Some(provider) => {
                info!(
                    "Cloud ASR: sending {} bytes ({}Hz, {}ch) to Volcengine",
                    audio_data.len(),
                    sample_rate,
                    channels
                );
                let result = provider.recognize(&audio_data, sample_rate, channels).await;
                if let Err(ref e) = result {
                    let emitter2 = event_emitter.lock().await;
                    emitter2.emit_error(
                        "asr_cloud_failed".to_string(),
                        format!("火山引擎识别失败: {}", e),
                        true,
                    );
                }
                result
            }
            None => {
                let msg =
                    "火山引擎 ASR 未配置，请先在「语音」页面填写 App ID、Access Key 和 Resource ID";
                warn!("{}", msg);
                let emitter2 = event_emitter.lock().await;
                emitter2.emit_error("asr_not_configured".to_string(), msg.to_string(), true);
                Err(msg.to_string())
            }
        }
    } else if asr_engine == "qwen3_local" {
        // Qwen3 local ASR — VAD segmented recognition
        if let Some(mut vad_state) = qwen3_vad_state {
            // Flush any remaining audio in the VAD
            if let Some(crate::vad::VadEvent::SpeechEnd { audio }) = vad_state.vad.flush() {
                if !audio.is_empty() {
                    info!("VAD flush: final segment {} bytes", audio.len());
                    // Take any remaining current_chunk too
                    let remaining = std::mem::take(&mut vad_state.current_chunk);
                    let audio_to_use = if audio.len() > remaining.len() {
                        audio
                    } else {
                        remaining
                    };

                    let model_size = vad_state.model_size.clone();
                    let sr = vad_state.sample_rate;
                    let ch = vad_state.channels;
                    let acc = vad_state.accumulated_text.clone();

                    match recognize_chunk(&audio_to_use, sr, ch, &model_size).await {
                        Ok(text) if !text.trim().is_empty() => {
                            let mut acc_guard = acc.lock().unwrap();
                            if !acc_guard.is_empty() {
                                acc_guard.push_str(&text);
                            } else {
                                *acc_guard = text;
                            }
                        }
                        Ok(_) => {}
                        Err(e) => warn!("VAD flush segment recognition failed: {}", e),
                    }
                }
            }

            // Wait for all pending recognition tasks to complete (30s timeout)
            let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
            for task in vad_state.pending_tasks.drain(..) {
                if tokio::time::timeout_at(deadline, task).await.is_err() {
                    warn!("Timeout waiting for VAD recognition task");
                }
            }

            // Collect accumulated text from all segments
            let accumulated = vad_state.accumulated_text.lock().unwrap().clone();
            if !accumulated.trim().is_empty() {
                info!("Qwen3 VAD segmented recognition completed: {}", accumulated);
                Ok(accumulated)
            } else {
                // Fallback to full cold-start recognition
                warn!("VAD segmented recognition empty, falling back to cold start");
                recognize_qwen3_local(
                    &audio_data,
                    sample_rate,
                    channels,
                    settings_store,
                    event_emitter,
                    &session_id,
                )
                .await
            }
        } else {
            // No VAD state — fallback to cold start
            warn!("Qwen3 VAD state not available, using cold start");
            recognize_qwen3_local(
                &audio_data,
                sample_rate,
                channels,
                settings_store,
                event_emitter,
                &session_id,
            )
            .await
        }
    } else if asr_engine == "qwen3_onnx" {
        // Qwen3 ONNX streaming recognition — finalize
        let mut onnx_text = String::new();
        if let Some(onnx_state) = qwen3_onnx_state {
            onnx_state.cancel_token.cancel();
            if let Some(h) = onnx_state.interval_handle {
                let _ = h.await;
            }
            let buf = onnx_state.audio_buffer.lock().await;
            if !buf.is_empty() {
                let pcm = buf.clone();
                drop(buf);
                let transcription: Result<String, String> = {
                    let engine_guard = onnx_state.engine.lock().unwrap();
                    if let Some(ref engine) = *engine_guard {
                        engine.transcribe(&pcm, 16000)
                    } else {
                        Err("ONNX engine not loaded".into())
                    }
                }; // guard dropped here

                match transcription {
                    Ok(text) if !text.is_empty() => {
                        onnx_text = text;
                    }
                    Err(e) => {
                        let emitter2 = event_emitter.lock().await;
                        emitter2.emit_error(
                            "asr_onnx_failed".to_string(),
                            format!("ONNX final inference error: {}", e),
                            true,
                        );
                    }
                    _ => {}
                }
            }
        }
        if !onnx_text.trim().is_empty() {
            Ok(onnx_text)
        } else if let Some(engine_arc) = onnx_engine {
            // Wait for engine to finish loading (up to 90s for large models)
            let engine_loaded = {
                let mut waited = 0u64;
                loop {
                    {
                        let guard = engine_arc.lock().unwrap();
                        if guard.is_some() {
                            break true;
                        }
                    }
                    if waited >= 90 {
                        break false;
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    waited += 1;
                    if waited <= 3 || waited % 10 == 0 {
                        info!("Waiting for ONNX engine to load... ({waited}s)");
                    }
                }
            };

            if !engine_loaded {
                let msg = "ONNX engine failed to load within 90 seconds";
                warn!("{}", msg);
                let emitter2 = event_emitter.lock().await;
                emitter2.emit_error("asr_onnx_failed".to_string(), msg.to_string(), true);
                Err(msg.to_string())
            } else {
                // Fallback: transcribe raw PCM from audio_buffer
                let f32_samples: Vec<f32> = audio_data
                    .chunks(2)
                    .filter_map(|c| {
                        if c.len() == 2 {
                            Some(i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                        } else {
                            None
                        }
                    })
                    .collect();
                let engine_guard = engine_arc.lock().unwrap();
                if let Some(ref engine) = *engine_guard {
                    match engine.transcribe(&f32_samples, 16000) {
                        Ok(text) if !text.trim().is_empty() => Ok(text),
                        Ok(_) => Err("ONNX recognition returned empty".to_string()),
                        Err(e) => Err(format!("ONNX recognition failed: {}", e)),
                    }
                } else {
                    Err("ONNX engine not loaded".to_string())
                }
            }
        } else {
            Err("ONNX engine not available".to_string())
        }
    } else if asr_engine == "sensevoice" {
        // SenseVoice is offline: transcribe the full recorded buffer.
        if let Some(sv_engine) = sensevoice_engine {
            let loaded = wait_for_engine_loaded(sv_engine, 90).await;
            if !loaded {
                let emitter2 = event_emitter.lock().await;
                emitter2.emit_error(
                    "asr_sensevoice_failed".to_string(),
                    "SenseVoice engine failed to load within 90 seconds".to_string(),
                    true,
                );
                if let Some(eng) = &session_asr_engine {
                    engine_usage.end_session(eng);
                }
                return Err("SenseVoice engine failed to load".to_string());
            }
            let f32_samples: Vec<f32> = audio_data
                .chunks(2)
                .filter_map(|c| {
                    if c.len() == 2 {
                        Some(i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                    } else {
                        None
                    }
                })
                .collect();
            let engine_guard = sv_engine.lock().unwrap();
            match engine_guard.as_ref() {
                Some(engine) => match engine.transcribe(&f32_samples, 16000) {
                    Ok(t) if !t.trim().is_empty() => Ok(t),
                    Ok(_) => Err("SenseVoice recognition returned empty".to_string()),
                    Err(e) => Err(format!("SenseVoice recognition failed: {}", e)),
                },
                None => Err("SenseVoice engine not loaded".to_string()),
            }
        } else {
            Err("SenseVoice engine not available".to_string())
        }
    } else {
        // Local ASR via SAPI
        let result = recognize_local(&audio_data, sample_rate, channels);
        if let Err(ref e) = result {
            let emitter2 = event_emitter.lock().await;
            emitter2.emit_error(
                "asr_local_failed".to_string(),
                format!("本地语音识别失败: {}", e),
                true,
            );
        }
        result
    };

    match text_result {
        Ok(ref t) if !t.trim().is_empty() => {
            info!("ASR result: {}", t);
            // 延迟注入模式（从"记录"发送的场景）：识别完不自动注入光标，
            // 只存记录 + emit + 回传结果。用户之后可通过手表手势主动触发。
            if !defer_injection {
                // Run injection in spawn_blocking to avoid blocking read_loop
                // (which must stay responsive to ping/pong heartbeats from iOS)
                let inject_text = t.clone();
                let injection_emitter = event_emitter.clone();
                tokio::task::spawn_blocking(move || {
                    if let Err(error) = crate::injection::inject_text_with_fallback(&inject_text) {
                        error!("Text injection failed after ASR result: {}", error);
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            handle.block_on(async move {
                                let emitter = injection_emitter.lock().await;
                                emitter.emit_error(
                                    "text_injection_failed".to_string(),
                                    format!("文字注入失败: {}", error),
                                    true,
                                );
                            });
                        }
                    }
                });
            } else {
                info!(
                    "defer_injection: 跳过自动注入，仅存记录并回传结果 (session={})",
                    session_id
                );
            }
            let mut store = history_store.lock().await;
            store.add_with_audio(
                t.clone(),
                device_name.clone().unwrap_or_else(|| "iOS".to_string()),
                Some(session_id.clone()),
                history_audio_path.clone(),
                Some(sample_rate),
                Some(channels),
                history_audio_bytes,
                audio_duration_ms,
                Some(asr_engine.clone()),
            );
            let emitter = event_emitter.lock().await;
            emitter.emit_recognition_result(
                t.clone(),
                "zh-CN".to_string(),
                session_id.clone(),
                device_name.clone(),
            );
            drop(emitter);

            // Send result back to iPhone so it shows confirm/undo buttons
            let result_payload = ResultPayload {
                session_id: session_id.clone(),
                text: t.clone(),
                language: "zh-CN".to_string(),
            };
            let sender_device_id = ios_device_id.unwrap_or_else(|| envelope.device_id.clone());
            if let Err(e) = send_envelope_to_connection(
                conn_id,
                MessageType::Result,
                &result_payload,
                &sender_device_id,
                secret_key.as_deref(),
                connections,
            )
            .await
            {
                warn!("Failed to send result back to iPhone: {}", e);
            }
        }
        Ok(_) => {
            info!("ASR: empty result");
            // Save audio to history even when recognition returns empty
            if let Some(audio_path) = history_audio_path.as_ref() {
                let mut store = history_store.lock().await;
                store.add_with_audio(
                    "[原始语音]".to_string(),
                    device_name.clone().unwrap_or_else(|| "iOS".to_string()),
                    Some(session_id.clone()),
                    Some(audio_path.clone()),
                    Some(sample_rate),
                    Some(channels),
                    history_audio_bytes,
                    audio_duration_ms,
                    Some(asr_engine.clone()),
                );
            }
        }
        Err(e) => {
            warn!("ASR failed: {}", e);
            // Still save audio to history so user can retry recognition
            if let Some(audio_path) = history_audio_path.as_ref() {
                let mut store = history_store.lock().await;
                store.add_with_audio(
                    "[原始语音]".to_string(),
                    device_name.clone().unwrap_or_else(|| "iOS".to_string()),
                    Some(session_id.clone()),
                    Some(audio_path.clone()),
                    Some(sample_rate),
                    Some(channels),
                    history_audio_bytes,
                    audio_duration_ms,
                    Some(asr_engine.clone()),
                );
            }
        }
    }

    // Single tail: end the in-flight session-count regardless of outcome so the
    // counter can't leak and block idle-reaping. Refresh last_used too, since real
    // transcription work happened (success or failure) and the engine is still hot.
    if let Some(eng) = &session_asr_engine {
        engine_usage.mark_used(eng);
        engine_usage.end_session(eng);
    }

    Ok(())
}

fn recognize_local(audio_data: &[u8], sample_rate: u32, channels: u32) -> Result<String, String> {
    info!(
        "Local ASR: processing {} bytes ({}Hz, {}ch)",
        audio_data.len(),
        sample_rate,
        channels
    );

    let wav_path = std::env::temp_dir().join("voicemind_local_asr.wav");
    write_wav_file(&wav_path, audio_data, sample_rate, channels)?;
    let text = recognize_with_sapi(&wav_path);
    let _ = std::fs::remove_file(&wav_path);
    text
}

#[cfg(target_os = "macos")]
fn recognize_with_sapi(wav_path: &std::path::Path) -> Result<String, String> {
    let audio_path = wav_path.to_string_lossy().to_string();
    crate::platform::recognize_with_apple_speech(&audio_path, "auto")
}

#[cfg(not(any(windows, target_os = "macos")))]
fn recognize_with_sapi(_wav_path: &std::path::Path) -> Result<String, String> {
    Err("Local ASR not supported on this platform".to_string())
}

fn write_wav_file(
    path: &std::path::Path,
    pcm_data: &[u8],
    sample_rate: u32,
    channels: u32,
) -> Result<(), String> {
    use std::io::Write;
    let data_len = pcm_data.len() as u32;
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut writer = std::io::BufWriter::new(file);
    let bits_per_sample: u16 = 16;
    let byte_rate = sample_rate * channels * (bits_per_sample as u32 / 8);
    let block_align = (channels * (bits_per_sample as u32 / 8)) as u16;
    // RIFF header
    writer.write_all(b"RIFF").map_err(|e| e.to_string())?;
    writer
        .write_all(&(36 + data_len).to_le_bytes())
        .map_err(|e| e.to_string())?;
    writer.write_all(b"WAVE").map_err(|e| e.to_string())?;
    // fmt chunk
    writer.write_all(b"fmt ").map_err(|e| e.to_string())?;
    writer
        .write_all(&16u32.to_le_bytes())
        .map_err(|e| e.to_string())?;
    writer
        .write_all(&1u16.to_le_bytes())
        .map_err(|e| e.to_string())?; // PCM
    writer
        .write_all(&(channels as u16).to_le_bytes())
        .map_err(|e| e.to_string())?;
    writer
        .write_all(&sample_rate.to_le_bytes())
        .map_err(|e| e.to_string())?;
    writer
        .write_all(&byte_rate.to_le_bytes())
        .map_err(|e| e.to_string())?;
    writer
        .write_all(&block_align.to_le_bytes())
        .map_err(|e| e.to_string())?;
    writer
        .write_all(&bits_per_sample.to_le_bytes())
        .map_err(|e| e.to_string())?;
    // data chunk
    writer.write_all(b"data").map_err(|e| e.to_string())?;
    writer
        .write_all(&data_len.to_le_bytes())
        .map_err(|e| e.to_string())?;
    writer.write_all(pcm_data).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(windows)]
fn recognize_with_sapi(_wav_path: &std::path::Path) -> Result<String, String> {
    // System.Speech desktop dictation is unreliable on modern Windows — it
    // returns null for real microphone audio (verified: works on clean TTS,
    // fails on real OPUS-decoded speech regardless of level/format). The local
    // engine is removed on Windows; users select a working engine (SenseVoice,
    // cloud, Qwen3). macOS keeps its Apple Speech path (separate cfg variant).
    Err("系统语音识别在 Windows 上已停用，请在设置中选择其他引擎。".to_string())
}

/// Recognize a single audio segment from VAD using qwen_asr.exe.
/// Writes a temp WAV, runs the binary with --stream --silent, and returns the text.
async fn recognize_chunk(
    audio: &[u8],
    sample_rate: u32,
    channels: u32,
    model_size: &str,
) -> Result<String, String> {
    use tokio::io::AsyncBufReadExt;

    let binary_path = crate::qwen_asr::check_binary_available()?;
    let model_dir = crate::qwen_asr::get_model_dir(model_size);

    if !crate::qwen_asr::get_model_info(model_size).downloaded {
        return Err(format!("Qwen3 model {} not downloaded", model_size));
    }

    // Write temp WAV file
    let wav_path = std::env::temp_dir().join(format!("qwen3_vad_{}.wav", uuid::Uuid::new_v4()));
    crate::qwen_asr::write_wav_file(&wav_path, audio, sample_rate, channels)?;

    let model_dir_str = model_dir.to_string_lossy().to_string();
    let wav_str = wav_path.to_string_lossy().to_string();

    let mut cmd = crate::qwen_asr::prepare_command(&binary_path);
    cmd.arg("-d")
        .arg(&model_dir_str)
        .arg("-i")
        .arg(&wav_str)
        .arg("--stream")
        .arg("--silent")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn qwen_asr: {}", e))?;

    let stdout = child.stdout.take().ok_or("Failed to capture stdout")?;
    let reader = tokio::io::BufReader::new(stdout);
    let mut lines = reader.lines();

    let mut final_text = String::new();

    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("Read error: {}", e))?
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Try JSON output
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(text) = json.get("text").and_then(|t| t.as_str()) {
                if !text.is_empty() {
                    final_text = text.to_string();
                }
            }
        } else {
            // Plain text
            if !trimmed.is_empty() {
                final_text = trimmed.to_string();
            }
        }
    }

    let _ = child.wait().await;
    let _ = std::fs::remove_file(&wav_path);

    if final_text.trim().is_empty() {
        Err("No recognition result for VAD segment".to_string())
    } else {
        Ok(final_text)
    }
}

async fn recognize_qwen3_local(
    audio_data: &[u8],
    sample_rate: u32,
    channels: u32,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
    event_emitter: &Arc<Mutex<EventEmitter>>,
    session_id: &str,
) -> Result<String, String> {
    info!(
        "Qwen3 local ASR: processing {} bytes ({}Hz, {}ch)",
        audio_data.len(),
        sample_rate,
        channels
    );

    let (model_size, language) = {
        let settings = settings_store.lock().await;
        let s = settings.get();
        (s.qwen3_asr.model_size.clone(), s.qwen3_asr.language.clone())
    };

    let config = crate::qwen_asr::QwenAsrConfig {
        model_size: model_size.clone(),
        model_dir: crate::qwen_asr::get_model_dir(&model_size),
        language,
    };

    // Verify binary exists
    if let Err(e) = crate::qwen_asr::check_binary_available() {
        let msg = format!("Qwen3-ASR 二进制文件未找到: {}", e);
        warn!("{}", msg);
        let emitter2 = event_emitter.lock().await;
        emitter2.emit_error("qwen3_binary_missing".to_string(), msg.clone(), true);
        return Err(msg);
    }

    let emitter = event_emitter.lock().await;
    let result = crate::qwen_asr::recognize_streaming(
        audio_data,
        sample_rate,
        channels,
        &config,
        &emitter,
        session_id,
    )
    .await;

    drop(emitter);

    if let Err(ref e) = result {
        let emitter2 = event_emitter.lock().await;
        emitter2.emit_error(
            "asr_qwen3_failed".to_string(),
            format!("Qwen3 识别失败: {}", e),
            true,
        );
    }

    result
}

async fn handle_error(envelope: Envelope) -> Result<(), String> {
    let payload: ErrorPayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid error payload: {}", e))?;
    warn!("iOS error: {} - {}", payload.code, payload.message);
    Ok(())
}

/// Standalone keyword handler callable from BLE (no async needed).
///
/// `asr_engine` is the currently active engine (caller reads it from settings
/// before invoking, since this function cannot await on the settings mutex).
pub fn handle_keyword_standalone(envelope: &Envelope, asr_engine: &str) {
    let payload: Result<KeywordPayload, _> = serde_json::from_slice(&envelope.payload);
    match payload {
        Ok(p) => {
            match p.action {
                KeywordAction::Confirm => {
                    info!("Keyword confirm (session={}, src=BLE)", p.session_id);
                    crate::injection::simulate_return_key();
                }
                KeywordAction::Undo => {
                    info!("Keyword undo (session={}, src=BLE)", p.session_id);
                    // See handle_keyword(): third-party text is injected by an
                    // external input method, so the regular undo is a no-op.
                    if asr_engine == "third_party" {
                        crate::injection::simulate_third_party_undo();
                    } else {
                        crate::injection::simulate_undo();
                    }
                }
            }
        }
        Err(e) => {
            warn!("Invalid keyword payload from BLE: {}", e);
        }
    }
}

async fn handle_keyword(
    envelope: Envelope,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
) -> Result<(), String> {
    let payload: KeywordPayload = serde_json::from_slice(&envelope.payload)
        .map_err(|e| format!("Invalid keyword payload: {}", e))?;

    match payload.action {
        KeywordAction::Confirm => {
            info!("Keyword confirm (session={})", payload.session_id);
            crate::injection::simulate_return_key();
        }
        KeywordAction::Undo => {
            info!("Keyword undo (session={})", payload.session_id);
            // The third-party engine's text is injected by an external input
            // method, so LAST_INJECTED_CHAR_COUNT is always 0 and the regular
            // simulate_undo() is a no-op. Use the dedicated undo path instead.
            let asr_engine = {
                let settings = settings_store.lock().await;
                settings.get().asr_engine.clone()
            };
            if asr_engine == "third_party" {
                crate::injection::simulate_third_party_undo();
            } else {
                crate::injection::simulate_undo();
            }
        }
    }
    Ok(())
}

async fn heartbeat_loop(
    conn_id: String,
    connections: Arc<RwLock<HashMap<String, Connection>>>,
    _event_emitter: Arc<Mutex<EventEmitter>>,
) {
    loop {
        tokio::time::sleep(Duration::from_secs(HEARTBEAT_INTERVAL_SECS)).await;

        let snapshot = {
            let conns = connections.read().await;
            conns
                .get(&conn_id)
                .map(|conn| (conn.state.clone(), conn.secret_key.clone()))
        };

        let Some((state, secret_key)) = snapshot else {
            return;
        };

        if !matches!(state, ConnectionState::Paired | ConnectionState::Listening) {
            continue;
        }

        // NOTE: We do NOT disconnect on heartbeat timeout here.
        // read_loop is the authoritative detector of TCP disconnection —
        // it will return an error when the connection breaks. iOS does not
        // send periodic heartbeats in all scenarios (e.g. rehydrate), so
        // a last_pong timeout would cause false disconnections.

        let Some(secret_key) = secret_key else {
            continue;
        };

        let payload = PingPayload {
            nonce: Uuid::new_v4().to_string(),
        };
        if let Err(err) = send_envelope_to_connection(
            &conn_id,
            MessageType::Ping,
            &payload,
            &windows_device_id(),
            Some(&secret_key),
            &connections,
        )
        .await
        {
            warn!("Heartbeat ping failed for {}: {}", conn_id, err);
        }
    }
}

async fn audio_stream_watchdog_loop(
    conn_id: String,
    connections: Arc<RwLock<HashMap<String, Connection>>>,
    event_emitter: Arc<Mutex<EventEmitter>>,
) {
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;

        let stale_session_id = {
            let mut conns = connections.write().await;
            let Some(conn) = conns.get_mut(&conn_id) else {
                return;
            };

            if !matches!(conn.state, ConnectionState::Listening) {
                continue;
            }

            let Some(last_audio_activity) = conn.last_audio_activity else {
                continue;
            };

            if last_audio_activity.elapsed() <= Duration::from_secs(AUDIO_STREAM_IDLE_TIMEOUT_SECS)
            {
                continue;
            }

            warn!(
                "Connection {} audio stream idle timeout; ending session {:?}",
                conn_id, conn.current_session_id
            );
            cleanup_third_party_session(conn, "audio idle timeout");
            conn.state = ConnectionState::Paired;
            conn.last_audio_activity = None;
            conn.audio_buffer.clear();
            // Full ASR state cleanup
            if let Some(handle) = conn.qwen3_vad_poll_task.take() {
                handle.abort();
            }
            if let Some(old_onnx) = conn.qwen3_onnx_state.take() {
                old_onnx.cancel_token.cancel();
                if let Some(h) = old_onnx.interval_handle {
                    h.abort();
                }
            }
            if let Some(old_cloud) = conn.streaming_cloud_asr.take() {
                drop(old_cloud);
            }
            if let Some(old_vad) = conn.qwen3_vad.take() {
                for task in old_vad.pending_tasks {
                    task.abort();
                }
            }
            // Flush virtual mic queue
            if let Ok(vmic_guard) = VIRTUAL_MIC.read() {
                if let Some(ref queue) = *vmic_guard {
                    queue.clear();
                }
            }
            conn.current_session_id.take()
        };

        if let Some(session_id) = stale_session_id {
            let emitter = event_emitter.lock().await;
            emitter.emit_listening_stopped(session_id);
        }
    }
}

async fn send_envelope_to_connection<T: Serialize>(
    conn_id: &str,
    message_type: MessageType,
    payload: &T,
    device_id: &str,
    secret_key: Option<&str>,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
) -> Result<(), String> {
    let payload_bytes =
        serde_json::to_vec(payload).map_err(|e| format!("Failed to encode payload: {}", e))?;
    let unix_timestamp = unix_seconds_now();
    // HMAC uses Unix epoch seconds (matches iOS timeIntervalSince1970),
    // but JSON timestamp uses Apple reference time (matches iOS JSONEncoder default).
    let hmac = secret_key.map(|secret| {
        generate_hmac_for_envelope(
            message_type,
            &payload_bytes,
            unix_timestamp,
            device_id,
            secret,
        )
    });

    let envelope = Envelope {
        type_: message_type.as_str().to_string(),
        payload: payload_bytes,
        timestamp: unix_timestamp - APPLE_EPOCH_OFFSET,
        device_id: device_id.to_string(),
        hmac,
    };

    let frame =
        serde_json::to_vec(&envelope).map_err(|e| format!("Failed to encode envelope: {}", e))?;

    let writer = {
        let conns = connections.read().await;
        conns
            .get(conn_id)
            .map(|conn| conn.writer.clone())
            .ok_or_else(|| format!("Connection not found: {}", conn_id))?
    };

    match writer {
        ConnectionWriter::Tcp(tcp_writer) => {
            let length = (frame.len() as u32).to_be_bytes();
            let mut w = tcp_writer.lock().await;
            w.write_all(&length)
                .await
                .map_err(|e| format!("Failed to write frame length: {}", e))?;
            w.write_all(&frame)
                .await
                .map_err(|e| format!("Failed to write frame body: {}", e))?;
        }
        ConnectionWriter::Ble(ble_sender) => {
            // Send raw JSON frame — the BLE event loop handles VM_STATUS notification
            ble_sender
                .send(frame)
                .map_err(|e| format!("Failed to send via BLE channel: {}", e))?;
        }
    }
    Ok(())
}

async fn send_error_to_connection(
    conn_id: &str,
    code: &str,
    message: &str,
    connections: &Arc<RwLock<HashMap<String, Connection>>>,
) -> Result<(), String> {
    let payload = ErrorPayload {
        code: code.to_string(),
        message: message.to_string(),
    };
    send_envelope_to_connection(
        conn_id,
        MessageType::Error,
        &payload,
        &windows_device_id(),
        None,
        connections,
    )
    .await
}

fn inject_text(text: &str) {
    // Use Auto to let the injector detect the best method (clipboard for terminals/browsers)
    crate::injection::inject_text_with_fallback(text).ok();
}

fn unix_seconds_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn generate_hmac_for_envelope(
    message_type: MessageType,
    payload: &[u8],
    unix_timestamp: f64,
    device_id: &str,
    secret_key: &str,
) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    type HmacSha256 = Hmac<Sha256>;

    let payload_b64 = STANDARD.encode(payload);
    let message = format!(
        "{}{}{}{}",
        message_type.as_str(),
        payload_b64,
        unix_timestamp,
        device_id
    );

    info!(
        "HMAC message: type={}, payload_b64={}..., ts={}, device_id={}",
        message_type.as_str(),
        &payload_b64[..payload_b64.len().min(40)],
        unix_timestamp,
        device_id
    );

    let mut mac =
        HmacSha256::new_from_slice(secret_key.as_bytes()).expect("HMAC accepts any key size");
    mac.update(message.as_bytes());
    let bytes = mac.finalize().into_bytes();
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Verify an HMAC for an envelope given the raw type string.
/// Returns true if the provided HMAC matches the expected one.
pub fn verify_hmac_for_envelope(
    message_type: &str,
    payload: &[u8],
    unix_timestamp: f64,
    device_id: &str,
    secret_key: &str,
    provided_hmac: &str,
) -> bool {
    // Convert string type to MessageType for the generate function
    let mt = match MessageType::from_str(message_type) {
        Some(mt) => mt,
        None => return false,
    };
    let expected = generate_hmac_for_envelope(mt, payload, unix_timestamp, device_id, secret_key);
    expected == provided_hmac
}

fn windows_device_id() -> String {
    let hostname = hostname::get()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|_| "windows".to_string());
    format!("windows-{}", hostname.to_lowercase().replace(' ', "-"))
}
