//! Shared types used by both platform implementations.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Tracks the character count of the last injected text, used by simulate_undo.
pub static LAST_INJECTED_CHAR_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Injection method selection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InjectionMethod {
    Auto,
    Keyboard,
    Clipboard,
}

impl Default for InjectionMethod {
    fn default() -> Self {
        InjectionMethod::Auto
    }
}

/// Configuration for text injection.
pub struct TextInjector {
    pub method: InjectionMethod,
}

impl TextInjector {
    pub fn new(method: InjectionMethod) -> Self {
        Self { method }
    }
}

/// Inject text with automatic fallback (keyboard → clipboard).
/// Updates LAST_INJECTED_CHAR_COUNT on success.
pub fn inject_text_with_fallback(text: &str) -> Result<(), String> {
    let injector = TextInjector::new(InjectionMethod::Auto);

    let result = match injector.inject(text) {
        Ok(_) => Ok(()),
        Err(e) => {
            tracing::error!("Primary injection failed: {}", e);
            let clipboard_injector = TextInjector::new(InjectionMethod::Clipboard);
            clipboard_injector.inject(text)
        }
    };

    if result.is_ok() {
        LAST_INJECTED_CHAR_COUNT.store(text.chars().count(), Ordering::Relaxed);
    }

    result
}

/// Placeholder guard for foreground window tracking.
/// On macOS this is a no-op (macOS doesn't need foreground window switching for injection).
pub struct ForegroundWindowGuard;

impl ForegroundWindowGuard {
    pub fn capture() -> Option<Self> {
        None
    }
}

/// Constants shared across platforms.
pub const CHUNK_SIZE: usize = 500;
pub const CHUNK_DELAY_MS: u64 = 10;
pub const MAX_RETRIES: u32 = 3;
pub const RETRY_DELAY_MS: u64 = 100;
