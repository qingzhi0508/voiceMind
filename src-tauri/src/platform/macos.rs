//! macOS-specific platform implementation.
//!
//! Contains clipboard (NSPasteboard), keyboard injection (CGEvent),
//! and Apple Speech Recognition for macOS.

use cocoa::appkit::NSPasteboard;
use cocoa::base::{id, nil};
use objc::{msg_send, class, sel, sel_impl};
use cocoa::foundation::{NSData, NSString, NSUInteger};
use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use std::sync::atomic::Ordering;
use tracing::{error, info, warn};

use super::types::*;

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
/// This function writes a Swift script to a temp file, executes it with `/usr/bin/swift`,
/// and parses the stdout for the recognized text. It is synchronous and blocking.
pub fn recognize_with_apple_speech(audio_path: &str, language: &str) -> Result<String, String> {
    use std::io::Write;

    let locale = if language.trim().is_empty() || language == "auto" {
        "zh-CN".to_string()
    } else {
        language.to_string()
    };

    let script_path = std::env::temp_dir().join(format!(
        "voicemind_apple_speech_{}.swift",
        uuid::Uuid::new_v4()
    ));

    let script = r#"
import Foundation
import Speech
let audioPath = CommandLine.arguments[1]
let localeId = CommandLine.arguments[2]
let semaphore = DispatchSemaphore(value: 0)
var finalText = ""
var finalError: String? = nil
SFSpeechRecognizer.requestAuthorization { status in
    guard status == .authorized else { finalError = "Apple Speech authorization denied"; semaphore.signal(); return }
    guard let recognizer = SFSpeechRecognizer(locale: Locale(identifier: localeId)) else { finalError = "Apple Speech recognizer unavailable"; semaphore.signal(); return }
    let request = SFSpeechURLRecognitionRequest(url: URL(fileURLWithPath: audioPath))
    request.shouldReportPartialResults = false
    recognizer.recognitionTask(with: request) { result, error in
        if let result = result, result.isFinal { finalText = result.bestTranscription.formattedString; semaphore.signal() }
        else if let error = error { finalError = error.localizedDescription; semaphore.signal() }
    }
}
_ = semaphore.wait(timeout: .now() + 45)
if let error = finalError { FileHandle.standardError.write(error.data(using: .utf8)!); exit(1) }
print(finalText)
"#;

    {
        let mut file = std::fs::File::create(&script_path)
            .map_err(|e| format!("Failed to create Apple Speech script: {}", e))?;
        file.write_all(script.as_bytes())
            .map_err(|e| format!("Failed to write Apple Speech script: {}", e))?;
    }

    let output = std::process::Command::new("/usr/bin/swift")
        .arg(&script_path)
        .arg(audio_path)
        .arg(&locale)
        .output()
        .map_err(|e| format!("Failed to start Apple Speech: {}", e))?;

    // Clean up the temp script
    let _ = std::fs::remove_file(&script_path);

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            "Apple Speech failed".to_string()
        } else {
            stderr
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}
