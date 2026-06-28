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
use coreaudio::sys::{
    kAudioDevicePropertyDeviceNameCFString, kAudioHardwareNoError,
    kAudioHardwarePropertyDefaultInputDevice, kAudioHardwarePropertyDevices,
    kAudioObjectPropertyElementMaster, kAudioObjectPropertyScopeGlobal,
    kAudioObjectPropertyScopeInput, kAudioObjectSystemObject, AudioDeviceID,
    AudioObjectGetPropertyData, AudioObjectGetPropertyDataSize, AudioObjectPropertyAddress,
    AudioObjectSetPropertyData,
};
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
// CoreAudio default input helpers
// ---------------------------------------------------------------------------

pub struct DefaultInputDeviceGuard {
    previous_device: AudioDeviceID,
    previous_device_name: String,
    target_device: AudioDeviceID,
}

impl DefaultInputDeviceGuard {
    pub fn previous_device_name(&self) -> &str {
        &self.previous_device_name
    }
}

impl Drop for DefaultInputDeviceGuard {
    fn drop(&mut self) {
        if self.previous_device == 0 || self.previous_device == self.target_device {
            return;
        }
        match set_default_input_device(self.previous_device) {
            Ok(()) => info!(
                "Third-party re-recognition: restored default input device to {}",
                self.previous_device_name
            ),
            Err(e) => warn!(
                "Third-party re-recognition: failed to restore default input device {}: {}",
                self.previous_device_name, e
            ),
        }
    }
}

pub fn switch_default_input_to_virtual_mic() -> Result<Option<DefaultInputDeviceGuard>, String> {
    let current = get_default_input_device()?;
    let current_name = get_audio_device_name(current).unwrap_or_else(|| format!("AudioDevice {}", current));
    let target = find_input_device_by_name("VoiceMind Mic")
        .ok_or_else(|| "未找到 VoiceMind Mic 输入设备，请确认驱动已安装并在系统音频设备列表中可见。".to_string())?;

    if current == target {
        info!(
            "Third-party re-recognition: default input already VoiceMind Mic ({})",
            current_name
        );
        return Ok(None);
    }

    let target_name = get_audio_device_name(target).unwrap_or_else(|| "VoiceMind Mic".to_string());
    set_default_input_device(target)?;
    info!(
        "Third-party re-recognition: switched default input from {} to {}",
        current_name, target_name
    );

    Ok(Some(DefaultInputDeviceGuard {
        previous_device: current,
        previous_device_name: current_name,
        target_device: target,
    }))
}

fn get_default_input_device() -> Result<AudioDeviceID, String> {
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyDefaultInputDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMaster,
    };
    let mut device: AudioDeviceID = 0;
    let mut data_size = std::mem::size_of::<AudioDeviceID>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject,
            &address,
            0,
            std::ptr::null(),
            &mut data_size,
            &mut device as *mut _ as *mut _,
        )
    };
    if status != kAudioHardwareNoError as i32 {
        return Err(format!("读取系统默认输入设备失败: OSStatus {}", status));
    }
    if device == 0 {
        return Err("系统没有默认输入设备".to_string());
    }
    Ok(device)
}

fn set_default_input_device(device: AudioDeviceID) -> Result<(), String> {
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyDefaultInputDevice,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMaster,
    };
    let data_size = std::mem::size_of::<AudioDeviceID>() as u32;
    let status = unsafe {
        AudioObjectSetPropertyData(
            kAudioObjectSystemObject,
            &address,
            0,
            std::ptr::null(),
            data_size,
            &device as *const _ as *const _,
        )
    };
    if status != kAudioHardwareNoError as i32 {
        return Err(format!("设置系统默认输入设备失败: OSStatus {}", status));
    }
    Ok(())
}

fn find_input_device_by_name(pattern: &str) -> Option<AudioDeviceID> {
    let needle = pattern.to_ascii_lowercase();
    match list_input_device_ids() {
        Ok(devices) => devices.into_iter().find(|device| {
            get_audio_device_name(*device)
                .map(|name| name.to_ascii_lowercase().contains(&needle))
                .unwrap_or(false)
        }),
        Err(e) => {
            warn!("Failed to list input devices for {}: {}", pattern, e);
            None
        }
    }
}

fn list_input_device_ids() -> Result<Vec<AudioDeviceID>, String> {
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioHardwarePropertyDevices,
        mScope: kAudioObjectPropertyScopeInput,
        mElement: kAudioObjectPropertyElementMaster,
    };
    let mut data_size = 0u32;
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            kAudioObjectSystemObject,
            &address,
            0,
            std::ptr::null(),
            &mut data_size,
        )
    };
    if status != kAudioHardwareNoError as i32 {
        return Err(format!("读取输入设备列表大小失败: OSStatus {}", status));
    }

    let count = data_size as usize / std::mem::size_of::<AudioDeviceID>();
    let mut devices = vec![0 as AudioDeviceID; count];
    let status = unsafe {
        AudioObjectGetPropertyData(
            kAudioObjectSystemObject,
            &address,
            0,
            std::ptr::null(),
            &mut data_size,
            devices.as_mut_ptr() as *mut _,
        )
    };
    if status != kAudioHardwareNoError as i32 {
        return Err(format!("读取输入设备列表失败: OSStatus {}", status));
    }
    Ok(devices)
}

fn get_audio_device_name(device: AudioDeviceID) -> Option<String> {
    let address = AudioObjectPropertyAddress {
        mSelector: kAudioDevicePropertyDeviceNameCFString,
        mScope: kAudioObjectPropertyScopeGlobal,
        mElement: kAudioObjectPropertyElementMaster,
    };
    let mut cf_string_ref: core_foundation::string::CFStringRef = std::ptr::null_mut();
    let mut data_size = std::mem::size_of::<core_foundation::string::CFStringRef>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device,
            &address,
            0,
            std::ptr::null(),
            &mut data_size,
            &mut cf_string_ref as *mut _ as *mut _,
        )
    };
    if status != kAudioHardwareNoError as i32 || cf_string_ref.is_null() {
        return None;
    }

    let cf_string = unsafe { CFString::wrap_under_create_rule(cf_string_ref) };
    Some(cf_string.to_string())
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

// ---------------------------------------------------------------------------
// Native text view overlay for capturing input method text injection
// ---------------------------------------------------------------------------

/// Create a small, nearly-invisible native NSTextView and add it to the
/// main window's content view (as a sibling of WKWebView, NOT inside it).
/// Returns the NSTextView pointer so the caller can read its value later.
///
/// Many third-party input methods (e.g. 豆包语音输入法) inject text via the
/// macOS responder chain (`insertText:`) or CGEvent keyboard simulation.
/// WKWebView's HTML textarea may not receive these injections correctly.
/// A native NSTextView is closer to what input methods expect for dictation
/// and marked/composition text than a tiny HTML textarea.
///
/// Returns `nil` on failure (logged but not fatal).
///
/// **MUST be called on the main thread** — AppKit UI operations are not
/// safe from background threads.
pub unsafe fn create_native_text_sink(ns_view: id) -> id {
    // Walk up to the window's content view — safer than adding to WKWebView directly
    let window: id = msg_send![ns_view, window];
    if window == nil {
        error!("create_native_text_sink: ns_view has no window");
        return nil;
    }
    let content_view: id = msg_send![window, contentView];
    if content_view == nil {
        error!("create_native_text_sink: window has no content view");
        return nil;
    }

    let frame = cocoa::foundation::NSRect::new(
        cocoa::foundation::NSPoint::new(1.0, 1.0),
        cocoa::foundation::NSSize::new(1.0, 1.0),
    );
    let text_view: id = msg_send![class!(NSTextView), alloc];
    if text_view == nil {
        error!("create_native_text_sink: NSTextView alloc failed");
        return nil;
    }
    let text_view: id = msg_send![text_view, initWithFrame: frame];
    if text_view == nil {
        error!("create_native_text_sink: initWithFrame failed");
        return nil;
    }
    let _: () = msg_send![text_view, setEditable: YES];
    let _: () = msg_send![text_view, setSelectable: YES];
    let _: () = msg_send![text_view, setRichText: cocoa::base::NO];
    let _: () = msg_send![text_view, setDrawsBackground: cocoa::base::NO];
    let _: () = msg_send![text_view, setFrame: frame];
    let _: () = msg_send![text_view, setAlphaValue: 0.01f64];
    let transparent_color: id = msg_send![class!(NSColor), clearColor];
    let _: () = msg_send![text_view, setTextColor: transparent_color];
    let _: () = msg_send![content_view, addSubview: text_view];

    // Make it the first responder so input methods target it
    let _: () = msg_send![window, makeFirstResponder: text_view];

    info!("Created native NSTextView sink for input method capture");
    text_view
}

/// Read the current text value from a native NSTextView **without removing it**.
/// Checks both committed text and marked/composition text from input methods.
///
/// Returns `None` if both are empty.
///
/// **MUST be called on the main thread** — AppKit UI operations are not
/// safe from background threads.
pub unsafe fn poll_native_text_sink(tf: id) -> Option<String> {
    if tf == nil {
        return None;
    }

    let ns_string: id = msg_send![tf, string];
    let len: NSUInteger = msg_send![ns_string, length];
    if len > 0 {
        let bytes: *const u8 = msg_send![ns_string, UTF8String];
        let c_str = std::ffi::CStr::from_ptr(bytes as *const i8);
        let s = c_str.to_string_lossy().to_string();
        info!("Native text sink has {} chars", s.len());
        return Some(s);
    }

    None
}

/// Remove a native NSTextView from its superview.
///
/// **MUST be called on the main thread** — AppKit UI operations are not
/// safe from background threads.
pub unsafe fn remove_native_text_sink(tf: id) {
    if tf == nil {
        return;
    }
    let _: () = msg_send![tf, removeFromSuperview];
    info!("Native text sink removed");
}

// ---------------------------------------------------------------------------
// CGEvent keyboard capture — intercepts all keyboard events to detect
// how third-party input methods (e.g. 豆包) inject text.
// ---------------------------------------------------------------------------

use core_foundation::runloop::{kCFRunLoopCommonModes, CFRunLoop};
use core_graphics::event::{
    CGEventTap, CGEventTapPlacement, CGEventTapOptions, CGEventType,
};

/// FFI for CGEventKeyboardGetUnicodeString (not exposed by core_graphics crate)
extern "C" {
    fn CGEventKeyboardGetUnicodeString(
        event: core_graphics::sys::CGEventRef,
        max_length: usize,
        actual_length: *mut usize,
        buffer: *mut u16,
    );
}

/// Global buffer for captured keyboard text.  Written from the CGEvent tap
/// callback (runs on the run-loop thread), read from any thread.
static KEYBOARD_CAPTURE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Leaked handle stored as a raw pointer so it survives across run_on_main_thread calls.
/// 0 = no active capture.
static KEYBOARD_CAPTURE_HANDLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Opaque handle kept alive via Box::into_raw / Box::from_raw.
struct KeyboardCaptureHandle {
    _tap: CGEventTap<'static>,
    run_loop: CFRunLoop,
    source: core_foundation::runloop::CFRunLoopSource,
}

/// Start capturing keyboard events via a listen-only CGEvent tap.
/// The handle is leaked into a global so it stays alive until `stop_keyboard_capture_text()`.
/// Returns `true` if the tap was created successfully.
///
/// **MUST be called on a thread with an active CFRunLoop** (e.g. main thread).
pub fn start_keyboard_capture() -> bool {
    // Clear previous capture
    if let Ok(mut buf) = KEYBOARD_CAPTURE.lock() {
        buf.clear();
    }

    let tap = CGEventTap::new(
        CGEventTapLocation::HID,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::ListenOnly,
        vec![CGEventType::KeyDown],
        |_proxy, _etype, event| {
            // Extract Unicode string from the key event.
            // We need the raw CGEventRef pointer — cast via transmute since
            // ForeignTypeRef::as_ptr isn't accessible from this crate.
            let mut length: usize = 0;
            let mut chars = [0u16; 20];
            unsafe {
                let event_ptr: core_graphics::sys::CGEventRef =
                    std::mem::transmute::<&CGEvent, core_graphics::sys::CGEventRef>(event);
                CGEventKeyboardGetUnicodeString(
                    event_ptr,
                    chars.len(),
                    &mut length,
                    chars.as_mut_ptr(),
                );
            }
            if length > 0 {
                let s = String::from_utf16_lossy(&chars[..length]);
                if !s.is_empty() {
                    info!("Keyboard capture: got {} chars: {:?}", s.len(), &s[..s.len().min(50)]);
                    if let Ok(mut buf) = KEYBOARD_CAPTURE.lock() {
                        buf.push_str(&s);
                    }
                }
            }
            None // Pass event through unchanged
        },
    );

    match tap {
        Ok(tap) => {
            let source = tap.mach_port
                .create_runloop_source(0)
                .expect("Failed to create runloop source for keyboard capture");
            let run_loop = CFRunLoop::get_current();
            unsafe {
                run_loop.add_source(&source, kCFRunLoopCommonModes);
            }
            tap.enable();
            // Leak the handle into a global raw pointer so it stays alive
            let handle = Box::new(KeyboardCaptureHandle { _tap: tap, run_loop, source });
            let ptr = Box::into_raw(handle) as usize;
            KEYBOARD_CAPTURE_HANDLE.store(ptr, std::sync::atomic::Ordering::SeqCst);
            info!("Keyboard capture started (listen-only CGEvent tap)");
            true
        }
        Err(()) => {
            error!("Failed to create CGEvent tap — accessibility permission required");
            false
        }
    }
}

/// Read the accumulated keyboard capture text and stop capturing.
/// **MUST be called on the main thread** to safely clean up the runloop source.
pub fn stop_keyboard_capture_text() -> String {
    // Reclaim and drop the handle, explicitly removing the runloop source.
    let ptr = KEYBOARD_CAPTURE_HANDLE.swap(0, std::sync::atomic::Ordering::SeqCst);
    if ptr != 0 {
        unsafe {
            let handle = Box::from_raw(ptr as *mut KeyboardCaptureHandle);
            handle.run_loop.remove_source(&handle.source, kCFRunLoopCommonModes);
            // Drop happens here.
        }
        info!("Keyboard capture stopped");
    }

    if let Ok(mut buf) = KEYBOARD_CAPTURE.lock() {
        let text = std::mem::take(&mut *buf);
        if text.is_empty() {
            info!("Keyboard capture: no text captured");
        } else {
            info!("Keyboard capture: total {} chars captured", text.len());
        }
        text
    } else {
        String::new()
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

/// Check whether the frontmost application is a terminal emulator.
///
/// Terminals interpret Cmd+Z as SIGTSTP (suspend process) instead of undo,
/// so the caller must fall back to Backspace for terminal apps.
///
/// Detects by the app's bundle identifier (more stable than the window title):
///   - com.apple.Terminal          (macOS built-in Terminal)
///   - com.googlecode.iterm2       (iTerm2)
///   - com.todesktop.*             (to-packaged Electron terminals: Tabby, etc.)
///   - com.microsoft.VSCode        (integrated terminal is the common undo trap)
///   - com.github.wez.wezterm      (WezTerm)
///   - com.neovide.neovide         (Neovide / Neovim GUI)
///
/// Returns `false` if the frontmost app cannot be determined (fail-open: treat
/// unknown apps as non-terminal so Cmd+Z still works for the common case).
pub fn is_foreground_terminal() -> bool {
    unsafe {
        let workspace: id = match msg_send![class!(NSWorkspace), sharedWorkspace] {
            ws if ws != nil => ws,
            _ => return false,
        };
        let frontmost: id = msg_send![workspace, frontmostApplication];
        if frontmost == nil {
            return false;
        }
        let bundle_id: id = msg_send![frontmost, bundleIdentifier];
        if bundle_id == nil {
            return false;
        }
        let bundle_str: String = {
            let cf = CFString::wrap_under_create_rule(bundle_id as *const _);
            cf.to_string()
        };

        // Exact matches for well-known terminal apps.
        const TERMINAL_BUNDLES: &[&str] = &[
            "com.apple.Terminal",
            "com.googlecode.iterm2",
            "com.github.wez.wezterm",
            "com.neovide.neovide",
            "com.microsoft.VSCode",
            "com.microsoft.VSCodeInsiders",
            "com.todesktop.230313mzl4w4u92", // Tabby
            "com.electron.tabsvsta",         // Tabby (alt)
        ];

        if TERMINAL_BUNDLES.contains(&bundle_str.as_str()) {
            return true;
        }
        // Prefix match: many Electron-based terminals use "com.todesktop.*"
        bundle_str.starts_with("com.todesktop.")
    }
}

/// Simulate undo for the third-party ASR engine.
///
/// Unlike the built-in engines, the third-party engine's recognized text is
/// injected directly by an external input method (豆包 / 搜狗 / 微信输入法),
/// so the PC never knows how many characters were inserted — the
/// `LAST_INJECTED_CHAR_COUNT` counter is always 0 and the regular
/// `simulate_undo()` is a no-op.
///
/// Instead we:
///   - non-terminal apps → Cmd+Z (most editors / chat apps treat the input
///     method's commit as one undoable unit, so this clears the whole phrase);
///   - terminal apps     → a single Backspace (Cmd+Z would SIGTSTP the shell;
///     one Backspace per tap lets the user delete character-by-character).
pub fn simulate_third_party_undo() {
    let source = match new_event_source() {
        Some(s) => s,
        None => return,
    };

    if is_foreground_terminal() {
        // Backspace/Delete keycode = 51 on macOS. One keystroke per tap.
        unsafe {
            if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 51, true) {
                event.post(CGEventTapLocation::HID);
            }
            if let Ok(event) = CGEvent::new_keyboard_event(source, 51, false) {
                event.post(CGEventTapLocation::HID);
            }
        }
        info!("Third-party undo: terminal detected, sent one Backspace");
        return;
    }

    // Cmd+Z. macOS keycodes: Cmd = 55, Z = 6.
    unsafe {
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 55, true) {
            event.post(CGEventTapLocation::HID);
        }
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 6, true) {
            event.set_flags(CGEventFlags::CGEventFlagCommand);
            event.post(CGEventTapLocation::HID);
        }
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), 6, false) {
            event.set_flags(CGEventFlags::CGEventFlagCommand);
            event.post(CGEventTapLocation::HID);
        }
        if let Ok(event) = CGEvent::new_keyboard_event(source, 55, false) {
            event.post(CGEventTapLocation::HID);
        }
    }
    info!("Third-party undo: sent Cmd+Z");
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
