//! macOS-specific platform implementation.
//!
//! Contains clipboard (NSPasteboard), keyboard injection (CGEvent),
//! and Apple Speech Recognition for macOS.

use cocoa::appkit::NSPasteboard;
use cocoa::base::{id, nil, YES};
use objc::{msg_send, class, sel, sel_impl};
use objc::runtime::{Object, BOOL};
use cocoa::foundation::{NSData, NSString, NSUInteger};
use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::Ordering;
use tracing::{error, info, warn};

use super::types::*;

extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

// ---------------------------------------------------------------------------
// Clipboard helpers (NSPasteboard)
// ---------------------------------------------------------------------------

/// Read the current text content of the clipboard via NSPasteboard.
pub fn get_clipboard_text() -> Option<String> {
    unsafe {
        let pasteboard: id = NSPasteboard::generalPasteboard(nil);
        let pasteboard_type: id = NSString::alloc(nil).init_str("public.utf8-plain-text");

        let data: id = msg_send![pasteboard, dataForType: pasteboard_type];
        if data == nil {
            return None;
        }

        let length: NSUInteger = msg_send![data, length];
        if length == 0 {
            return None;
        }

        let bytes: *const u8 = msg_send![data, bytes];
        let slice = std::slice::from_raw_parts(bytes, length as usize);
        let text = String::from_utf8_lossy(slice).to_string();
        Some(text)
    }
}

/// Write text to the system clipboard via NSPasteboard.
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    unsafe {
        let pasteboard: id = NSPasteboard::generalPasteboard(nil);
        let pasteboard_type: id = NSString::alloc(nil).init_str("public.utf8-plain-text");

        // clearContents
        let _: id = msg_send![pasteboard, clearContents];

        // Create NSString from the text
        let ns_text: id = NSString::alloc(nil).init_str(text);

        // setData:forType:
        let data: id = msg_send![ns_text, dataUsingEncoding: 4u64]; // NSUTF8StringEncoding = 4
        let success: bool = msg_send![pasteboard, setData: data forType: pasteboard_type];

        if success {
            Ok(())
        } else {
            Err("Failed to set clipboard data".to_string())
        }
    }
}

// ---------------------------------------------------------------------------
// TextInjector::inject — macOS implementation (Clipboard + Cmd+V via CGEvent)
// ---------------------------------------------------------------------------

impl TextInjector {
    /// Inject text into the currently focused application.
    ///
    /// On macOS we always use the clipboard method:
    /// save clipboard -> write text -> simulate Cmd+V -> wait -> restore clipboard.
    pub fn inject(&self, text: &str) -> Result<(), String> {
        info!(
            "Starting macOS text injection, method: {:?}, text length: {}",
            self.method,
            text.len()
        );

        if !accessibility_trusted() {
            return Err(
                "macOS Accessibility permission is required for text injection. Grant VoiceMind in System Settings > Privacy & Security > Accessibility."
                    .to_string(),
            );
        }

        let start_time = std::time::Instant::now();

        let result = match self.method {
            InjectionMethod::Keyboard => {
                // On macOS, keyboard simulation for arbitrary Unicode is unreliable;
                // fall through to clipboard-based injection.
                warn!("Keyboard injection method requested but not directly supported on macOS; using clipboard");
                self.inject_clipboard(text)
            }
            InjectionMethod::Clipboard | InjectionMethod::Auto => self.inject_clipboard(text),
        };

        let elapsed = start_time.elapsed();
        match &result {
            Ok(_) => info!(
                "macOS text injection completed successfully in {:?}",
                elapsed
            ),
            Err(e) => error!("macOS text injection failed after {:?}: {}", elapsed, e),
        }

        result
    }

    fn inject_clipboard(&self, text: &str) -> Result<(), String> {
        // Save the current clipboard content
        let previous = get_clipboard_text();

        // Write the new text to clipboard
        set_clipboard_text(text)?;

        // Brief pause to let the pasteboard settle
        std::thread::sleep(std::time::Duration::from_millis(50));

        // Simulate Cmd+V
        simulate_cmd_v();

        // Wait for the paste to complete
        std::thread::sleep(std::time::Duration::from_millis(200));

        // Restore the previous clipboard in a background thread
        let prev = previous;
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            if let Some(text) = prev {
                if let Err(e) = set_clipboard_text(&text) {
                    warn!("Failed to restore clipboard: {}", e);
                }
            }
        });

        Ok(())
    }
}

fn accessibility_trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

// ---------------------------------------------------------------------------
// CGEvent helpers
// ---------------------------------------------------------------------------

/// Create a CGEventSource for the combined session state.
fn new_event_source() -> Option<CGEventSource> {
    match CGEventSource::new(CGEventSourceStateID::CombinedSessionState) {
        Ok(s) => Some(s),
        Err(e) => {
            error!("Failed to create CGEventSource: {:?}", e);
            None
        }
    }
}

/// Simulate Cmd+V (paste) via CGEvent.
fn simulate_cmd_v() {
    let source = match new_event_source() {
        Some(s) => s,
        None => return,
    };

    // macOS keycodes: Cmd = 55, V = 9
    unsafe {
        // Cmd key down
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 55, true) {
            event.post(CGEventTapLocation::HID);
        }

        // V key down (with Cmd flag)
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 9, true) {
            event.set_flags(CGEventFlags::CGEventFlagCommand);
            event.post(CGEventTapLocation::HID);
        }

        // V key up
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 9, false) {
            event.set_flags(CGEventFlags::CGEventFlagCommand);
            event.post(CGEventTapLocation::HID);
        }

        // Cmd key up
        if let Ok(event) = CGEvent::new_keyboard_event(source, 55, false) {
            event.post(CGEventTapLocation::HID);
        }
    }
}

/// Simulate a Return key press (used for confirm action from iPhone).
pub fn simulate_return_key() {
    let source = match new_event_source() {
        Some(s) => s,
        None => return,
    };

    // Return key keycode = 36
    unsafe {
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 36, true) {
            event.post(CGEventTapLocation::HID);
        }
        if let Ok(event) = CGEvent::new_keyboard_event(source, 36, false) {
            event.post(CGEventTapLocation::HID);
        }
    }

    info!("Simulated Return key press");
}

/// Simulate undo: send backspace keystrokes to delete the last injected text.
///
/// Works universally (terminals, text editors, browsers) unlike Cmd+Z which
/// sends SIGTSTP in terminals.
pub fn simulate_undo() {
    let char_count = LAST_INJECTED_CHAR_COUNT.swap(0, Ordering::Relaxed);
    if char_count == 0 {
        info!("simulate_undo: no previous injection to undo");
        return;
    }

    let source = match new_event_source() {
        Some(s) => s,
        None => return,
    };

    // Backspace/Delete keycode = 51 on macOS
    // Send in chunks to avoid overwhelming the event tap
    let chunk_size = 200usize;
    for chunk_start in (0..char_count).step_by(chunk_size) {
        let chunk_end = (chunk_start + chunk_size).min(char_count);
        let chunk_len = chunk_end - chunk_start;

        unsafe {
            for _ in 0..chunk_len {
                if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 51, true) {
                    event.post(CGEventTapLocation::HID);
                }
                if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 51, false) {
                    event.post(CGEventTapLocation::HID);
                }
            }
        }

        if chunk_end < char_count {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    info!("Simulated undo: {} backspace keystrokes", char_count);
}

// ---------------------------------------------------------------------------
// Apple Speech Recognition
// ---------------------------------------------------------------------------

/// Recognize speech from an audio file using the Apple Speech framework (SFSpeechRecognizer).
///
/// This runs Speech.framework in the VoiceMind process so macOS TCC attributes the
/// permission request to the app bundle instead of a transient `/usr/bin/swift` process.
pub fn recognize_with_apple_speech(audio_path: &str, language: &str) -> Result<String, String> {
    let locale = if language.trim().is_empty() || language == "auto" {
        "zh-CN".to_string()
    } else {
        language.to_string()
    };

    recognize_with_apple_speech_in_process(audio_path, &locale)
}

fn apple_speech_backend_name() -> &'static str {
    "speech-framework-in-process"
}

#[derive(Default)]
struct SpeechWaitState {
    done: bool,
    text: String,
    error: Option<String>,
}

fn recognize_with_apple_speech_in_process(audio_path: &str, locale: &str) -> Result<String, String> {
    use block::ConcreteBlock;

    if !std::path::Path::new(audio_path).exists() {
        return Err(format!("Apple Speech audio file does not exist: {}", audio_path));
    }

    unsafe {
        let auth_status: i64 = msg_send![class!(SFSpeechRecognizer), authorizationStatus];
        if auth_status != 3 {
            let exe_path = std::env::current_exe()
                .map_err(|e| format!("Failed to inspect VoiceMind executable path: {}", e))?;
            let parent_pid = current_parent_pid();
            if !can_request_speech_authorization_in_context(&exe_path, parent_pid) {
                return Err(format!(
                    "Apple Speech local ASR requires launching VoiceMind.app from Finder or `open`, not the direct executable at {}. Start the packaged app once so macOS can show the Speech Recognition permission prompt safely.",
                    exe_path.display()
                ));
            }
            request_speech_authorization()?;
        }
    }

    let state = Arc::new((Mutex::new(SpeechWaitState::default()), Condvar::new()));
    let callback_state = state.clone();

    let recognition_block = ConcreteBlock::new(move |result: id, error_obj: id| {
        if error_obj != nil {
            let message = ns_error_description(error_obj)
                .unwrap_or_else(|| "Apple Speech recognition failed".to_string());
            let (lock, cvar) = &*callback_state;
            if let Ok(mut guard) = lock.lock() {
                guard.error = Some(message);
                guard.done = true;
                cvar.notify_one();
            }
            return;
        }

        if result == nil {
            return;
        }

        unsafe {
            let is_final: BOOL = msg_send![result, isFinal];
            if is_final != YES {
                return;
            }

            let transcription: id = msg_send![result, bestTranscription];
            let formatted: id = msg_send![transcription, formattedString];
            let text = ns_string_to_string(formatted).unwrap_or_default();
            let (lock, cvar) = &*callback_state;
            if let Ok(mut guard) = lock.lock() {
                guard.text = text;
                guard.done = true;
                cvar.notify_one();
            }
        }
    })
    .copy();

    unsafe {
        let locale_id = ns_string(locale);
        let locale_obj: id = msg_send![class!(NSLocale), alloc];
        let locale_obj: id = msg_send![locale_obj, initWithLocaleIdentifier: locale_id];
        let recognizer: id = msg_send![class!(SFSpeechRecognizer), alloc];
        let recognizer: id = msg_send![recognizer, initWithLocale: locale_obj];

        if recognizer == nil {
            return Err(format!("Apple Speech recognizer unavailable for locale {}", locale));
        }

        let available: BOOL = msg_send![recognizer, isAvailable];
        if available != YES {
            return Err("Apple Speech recognizer is not available".to_string());
        }

        let path = ns_string(audio_path);
        let url: id = msg_send![class!(NSURL), fileURLWithPath: path];
        let request: id = msg_send![class!(SFSpeechURLRecognitionRequest), alloc];
        let request: id = msg_send![request, initWithURL: url];
        let _: () = msg_send![request, setShouldReportPartialResults: false];
        let _task: id = msg_send![recognizer, recognitionTaskWithRequest: request resultHandler: &*recognition_block];
    }

    let (lock, cvar) = &*state;
    let guard = lock
        .lock()
        .map_err(|_| "Apple Speech wait state lock poisoned".to_string())?;
    let (guard, timeout) = cvar
        .wait_timeout_while(guard, std::time::Duration::from_secs(45), |state| !state.done)
        .map_err(|_| "Apple Speech wait state lock poisoned".to_string())?;

    if timeout.timed_out() && !guard.done {
        return Err("Apple Speech timed out waiting for recognition result".to_string());
    }

    if let Some(error) = guard.error.clone() {
        return Err(error);
    }

    Ok(guard.text.trim().to_string())
}

fn request_speech_authorization() -> Result<(), String> {
    use block::ConcreteBlock;

    let state = Arc::new((Mutex::new(None::<i64>), Condvar::new()));
    let callback_state = state.clone();
    let block = ConcreteBlock::new(move |status: i64| {
        let (lock, cvar) = &*callback_state;
        if let Ok(mut guard) = lock.lock() {
            *guard = Some(status);
            cvar.notify_one();
        }
    })
    .copy();

    unsafe {
        let _: () = msg_send![class!(SFSpeechRecognizer), requestAuthorization: &*block];
    }

    let (lock, cvar) = &*state;
    let guard = lock
        .lock()
        .map_err(|_| "Apple Speech authorization lock poisoned".to_string())?;
    let (guard, timeout) = cvar
        .wait_timeout_while(guard, std::time::Duration::from_secs(30), |status| status.is_none())
        .map_err(|_| "Apple Speech authorization lock poisoned".to_string())?;

    if timeout.timed_out() {
        return Err("Apple Speech authorization timed out".to_string());
    }

    match *guard {
        Some(3) => Ok(()),
        Some(1) => Err("Apple Speech authorization denied".to_string()),
        Some(2) => Err("Apple Speech authorization restricted".to_string()),
        Some(0) => Err("Apple Speech authorization was not determined".to_string()),
        Some(status) => Err(format!("Apple Speech authorization failed with status {}", status)),
        None => Err("Apple Speech authorization did not complete".to_string()),
    }
}

fn current_parent_pid() -> u32 {
    unsafe { libc::getppid() as u32 }
}

fn can_request_speech_authorization_in_context(exe_path: &Path, parent_pid: u32) -> bool {
    parent_pid == 1 && exe_path.ancestors().any(is_app_bundle_path)
}

fn is_app_bundle_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == std::ffi::OsStr::new("app"))
}

fn ns_error_description(error_obj: id) -> Option<String> {
    if error_obj == nil {
        return None;
    }

    unsafe {
        let localized: id = msg_send![error_obj, localizedDescription];
        ns_string_to_string(localized)
    }
}

fn ns_string(value: &str) -> id {
    unsafe { NSString::alloc(nil).init_str(value) }
}

fn ns_string_to_string(value: id) -> Option<String> {
    if value == nil {
        return None;
    }

    unsafe {
        let utf8: *const std::os::raw::c_char = msg_send![value, UTF8String];
        if utf8.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::apple_speech_backend_name;
    use super::can_request_speech_authorization_in_context;
    use std::path::Path;

    #[test]
    fn apple_speech_uses_in_process_framework_backend() {
        assert_eq!(apple_speech_backend_name(), "speech-framework-in-process");
    }

    #[test]
    fn apple_speech_authorization_request_requires_launch_services_app_context() {
        let bundled_exe = Path::new(
            "/tmp/VoiceMind.app/Contents/MacOS/voicemind",
        );
        let direct_exe = Path::new("/tmp/VoiceMind.app/Contents/MacOS/voicemind");
        let dev_exe = Path::new("/tmp/target/debug/voicemind");

        assert!(can_request_speech_authorization_in_context(bundled_exe, 1));
        assert!(!can_request_speech_authorization_in_context(direct_exe, 42));
        assert!(!can_request_speech_authorization_in_context(dev_exe, 1));
    }
}
