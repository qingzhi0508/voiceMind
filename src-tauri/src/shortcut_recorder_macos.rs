//! macOS shortcut recording via CGEventTap.
//!
//! Uses the `core_graphics` crate's safe CGEventTap API to listen for
//! KeyDown and FlagsChanged events on a background thread. When the user
//! presses a modifier + regular key combo, it is recorded as a shortcut
//! string (e.g. "Cmd+Shift+S") and stored in a global Mutex for polling.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use core_foundation::runloop::{kCFRunLoopCommonModes, CFRunLoop};
use core_graphics::event::{
    CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventType, CGEventFlags, EventField, KeyCode,
};
use tauri::AppHandle;

use crate::injection::is_modifier_keycode;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

static RECORDING: AtomicBool = AtomicBool::new(false);
static RESULT: Mutex<Option<String>> = Mutex::new(None);
/// Handle to the recorder thread so we can join it on stop.
static THREAD_HANDLE: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

// ---------------------------------------------------------------------------
// Keycode-to-name mapping
// ---------------------------------------------------------------------------

/// Convert a macOS keycode to its display name.
fn keycode_to_name(keycode: u16) -> String {
    match keycode {
        // Modifiers
        0x37 | 0x36 => "Cmd".into(),
        0x3B | 0x3E => "Ctrl".into(),
        0x3A | 0x3D => "Alt".into(),
        0x38 | 0x3C => "Shift".into(),

        // Special keys (matching parse_shortcut in injection.rs)
        k if k == KeyCode::SPACE => "Space".into(),
        k if k == KeyCode::RETURN => "Enter".into(),
        k if k == KeyCode::TAB => "Tab".into(),
        k if k == KeyCode::ESCAPE => "Escape".into(),
        k if k == KeyCode::FORWARD_DELETE => "Delete".into(),
        k if k == KeyCode::HOME => "Home".into(),
        k if k == KeyCode::END => "End".into(),
        k if k == KeyCode::PAGE_UP => "PageUp".into(),
        k if k == KeyCode::PAGE_DOWN => "PageDown".into(),
        k if k == KeyCode::UP_ARROW => "Up".into(),
        k if k == KeyCode::DOWN_ARROW => "Down".into(),
        k if k == KeyCode::LEFT_ARROW => "Left".into(),
        k if k == KeyCode::RIGHT_ARROW => "Right".into(),

        // Letters A-Z: keycodes 0x00-0x19 map to A-S (standard US layout),
        // but we use a layout-independent approach: A=0, B=11, etc.
        // Actually macOS keycodes for letters:
        // A=0x00, S=0x01, D=0x02, F=0x03, H=0x04, G=0x05, Z=0x06, X=0x07,
        // C=0x08, V=0x09, B=0x0B, Q=0x0C, W=0x0D, E=0x0E, R=0x0F, Y=0x10,
        // T=0x11, 1=0x12, 2=0x13, 3=0x14, 4=0x15, 6=0x16, 5=0x17,
        // =/=0x18, 9=0x19, 7=0x1A, -=0x1B, 8=0x1C, 0=0x1D, ]=0x1E, O=0x1F,
        // U=0x20, [=0x21, I=0x22, P=0x23, Enter=0x24, L=0x25, J=0x26,
        // '=0x27, K=0x28, ;=0x29, \=0x2A, ,=0x2B, /=0x2C, N=0x2D, M=0x2E,
        // `=0x32, Space=0x31

        // We use a lookup table for letter keycodes
        k if is_letter_keycode(k) => letter_for_keycode(k).to_string(),

        // Digits
        k if is_digit_keycode(k) => digit_for_keycode(k).to_string(),

        // Function keys F1-F16
        k if k == KeyCode::F1 => "F1".into(),
        k if k == KeyCode::F2 => "F2".into(),
        k if k == KeyCode::F3 => "F3".into(),
        k if k == KeyCode::F4 => "F4".into(),
        k if k == KeyCode::F5 => "F5".into(),
        k if k == KeyCode::F6 => "F6".into(),
        k if k == KeyCode::F7 => "F7".into(),
        k if k == KeyCode::F8 => "F8".into(),
        k if k == KeyCode::F9 => "F9".into(),
        k if k == KeyCode::F10 => "F10".into(),
        k if k == KeyCode::F11 => "F11".into(),
        k if k == KeyCode::F12 => "F12".into(),
        k if k == KeyCode::F13 => "F13".into(),
        k if k == KeyCode::F14 => "F14".into(),
        k if k == KeyCode::F15 => "F15".into(),
        k if k == KeyCode::F16 => "F16".into(),

        _ => format!("0x{:02X}", keycode),
    }
}

/// Map modifier keycodes to their canonical name (matching injection.rs parse_shortcut).
fn modifier_name_for_keycode(keycode: u16) -> Option<&'static str> {
    match keycode {
        0x37 | 0x36 => Some("Cmd"),
        0x3B | 0x3E => Some("Ctrl"),
        0x3A | 0x3D => Some("Alt"),
        0x38 | 0x3C => Some("Shift"),
        _ => None,
    }
}

/// Extract modifier names from CGEventFlags in canonical order.
fn modifiers_from_flags(flags: CGEventFlags) -> Vec<&'static str> {
    let mut mods = Vec::new();
    // Order: Ctrl, Alt, Shift, Cmd (matches typical display convention)
    if flags.contains(CGEventFlags::CGEventFlagControl) {
        mods.push("Ctrl");
    }
    if flags.contains(CGEventFlags::CGEventFlagAlternate) {
        mods.push("Alt");
    }
    if flags.contains(CGEventFlags::CGEventFlagShift) {
        mods.push("Shift");
    }
    if flags.contains(CGEventFlags::CGEventFlagCommand) {
        mods.push("Cmd");
    }
    mods
}

// ---------------------------------------------------------------------------
// Letter/digit keycode helpers
// ---------------------------------------------------------------------------

/// macOS keycodes for letters (US layout, layout-independent for display).
const LETTER_KEYCODES: &[(u16, char)] = &[
    (0x00, 'A'),
    (0x01, 'S'),
    (0x02, 'D'),
    (0x03, 'F'),
    (0x04, 'H'),
    (0x05, 'G'),
    (0x06, 'Z'),
    (0x07, 'X'),
    (0x08, 'C'),
    (0x09, 'V'),
    (0x0B, 'B'),
    (0x0C, 'Q'),
    (0x0D, 'W'),
    (0x0E, 'E'),
    (0x0F, 'R'),
    (0x10, 'Y'),
    (0x11, 'T'),
    (0x1F, 'O'),
    (0x20, 'U'),
    (0x22, 'I'),
    (0x23, 'P'),
    (0x25, 'L'),
    (0x26, 'J'),
    (0x28, 'K'),
    (0x2D, 'N'),
    (0x2E, 'M'),
];

const DIGIT_KEYCODES: &[(u16, char)] = &[
    (0x12, '1'),
    (0x13, '2'),
    (0x14, '3'),
    (0x15, '4'),
    (0x17, '5'),
    (0x16, '6'),
    (0x1A, '7'),
    (0x1C, '8'),
    (0x19, '9'),
    (0x1D, '0'),
];

fn is_letter_keycode(keycode: u16) -> bool {
    LETTER_KEYCODES.iter().any(|&(kc, _)| kc == keycode)
}

fn letter_for_keycode(keycode: u16) -> char {
    LETTER_KEYCODES
        .iter()
        .find(|&&(kc, _)| kc == keycode)
        .map(|&(_, c)| c)
        .unwrap_or('?')
}

fn is_digit_keycode(keycode: u16) -> bool {
    DIGIT_KEYCODES.iter().any(|&(kc, _)| kc == keycode)
}

fn digit_for_keycode(keycode: u16) -> char {
    DIGIT_KEYCODES
        .iter()
        .find(|&&(kc, _)| kc == keycode)
        .map(|&(_, c)| c)
        .unwrap_or('?')
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn start_shortcut_recording(_app: AppHandle) -> Result<(), String> {
    stop_shortcut_recording()?;

    // Reset result
    {
        let mut r = RESULT.lock().map_err(|e| e.to_string())?;
        *r = None;
    }

    RECORDING.store(true, Ordering::SeqCst);

    let handle = std::thread::Builder::new()
        .name("shortcut-recorder-macos".into())
        .spawn(move || {
            recorder_thread();
        })
        .map_err(|e| format!("Failed to spawn recorder thread: {}", e))?;

    {
        let mut th = THREAD_HANDLE.lock().unwrap();
        *th = Some(handle);
    }

    Ok(())
}

#[tauri::command]
pub fn stop_shortcut_recording() -> Result<(), String> {
    RECORDING.store(false, Ordering::SeqCst);
    // Stop the run loop on the recorder thread (if running)
    // The thread will see RECORDING == false and exit its loop.
    // We also stop the runloop to unblock it immediately.
    CFRunLoop::get_main().stop();
    Ok(())
}

/// Check if recording is active
pub fn is_recording() -> bool {
    RECORDING.load(Ordering::SeqCst)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct PollResult {
    pub current: String,
    pub peak: String,
    pub done: bool,
    pub shortcut: String,
}

#[tauri::command]
pub fn poll_recorded_shortcut() -> Result<PollResult, String> {
    let r = RESULT.lock().map_err(|e| e.to_string())?;
    let done = r.is_some();
    let shortcut = r.clone().unwrap_or_default();
    Ok(PollResult {
        current: String::new(),
        peak: shortcut.clone(),
        done,
        shortcut,
    })
}

// ---------------------------------------------------------------------------
// Recorder thread
// ---------------------------------------------------------------------------

/// Shared state between the callback and the thread.
struct RecorderState {
    /// Currently held modifier names (deduplicated, canonical order).
    held_modifiers: Vec<String>,
    /// The last non-modifier key that was pressed.
    held_regular: Option<String>,
    /// Best shortcut seen so far.
    peak_shortcut: String,
    /// Whether we've seen any key activity.
    had_keys: bool,
    /// The run loop for this thread (so the callback can stop it).
    run_loop: Option<CFRunLoop>,
}

fn recorder_thread() {
    tracing::info!("Shortcut recorder (macOS CGEventTap) started");

    let state = Box::new(RecorderState {
        held_modifiers: Vec::new(),
        held_regular: None,
        peak_shortcut: String::new(),
        had_keys: false,
        run_loop: None,
    });
    let state_ptr = Box::into_raw(state) as *mut std::ffi::c_void;

    // Create the event tap
    let tap = match CGEventTap::new(
        CGEventTapLocation::HID,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::ListenOnly,
        vec![CGEventType::KeyDown, CGEventType::FlagsChanged],
        move |_proxy, event_type, event| {
            handle_event(event_type, event, state_ptr);
            None // Pass event through (listen only)
        },
    ) {
        Ok(tap) => tap,
        Err(_) => {
            tracing::error!("Failed to create CGEventTap. Is Accessibility permission granted?");
            // Clean up state
            unsafe { drop(Box::from_raw(state_ptr as *mut RecorderState)); }
            RECORDING.store(false, Ordering::SeqCst);
            return;
        }
    };

    // Store the run loop reference in state so callback can stop it
    let run_loop = CFRunLoop::get_current();
    unsafe {
        let s = &mut *(state_ptr as *mut RecorderState);
        s.run_loop = Some(run_loop.clone());
    }

    // Create run loop source from the tap's mach port
    let source = match tap.mach_port.create_runloop_source(0) {
        Ok(s) => s,
        Err(_) => {
            tracing::error!("Failed to create run loop source from CGEventTap");
            unsafe { drop(Box::from_raw(state_ptr as *mut RecorderState)); }
            RECORDING.store(false, Ordering::SeqCst);
            return;
        }
    };

    // Enable the tap
    tap.enable();

    // Add source to run loop
    unsafe {
        run_loop.add_source(&source, kCFRunLoopCommonModes);
    }

    // Run with a timeout of 10 seconds total.
    // We run in 0.5s increments so we can check RECORDING flag.
    let start = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(10);

    while RECORDING.load(Ordering::Relaxed) && start.elapsed() < timeout {
        let result = CFRunLoop::run_in_mode(
            unsafe { kCFRunLoopCommonModes },
            std::time::Duration::from_millis(500),
            false,
        );
        // If the run loop was stopped (by callback detecting key release), break out.
        if result == core_foundation::runloop::CFRunLoopRunResult::Stopped {
            break;
        }
    }

    // Clean up
    unsafe {
        run_loop.remove_source(&source, kCFRunLoopCommonModes);
    }

    // If timeout occurred, stop recording
    if RECORDING.load(Ordering::Relaxed) {
        tracing::info!("Shortcut recorder timed out after 10s");
        RECORDING.store(false, Ordering::SeqCst);
    }

    // Reclaim state
    unsafe { drop(Box::from_raw(state_ptr as *mut RecorderState)); }

    tracing::info!("Shortcut recorder thread exiting");
}

/// Handle a CGEvent from the tap callback.
fn handle_event(event_type: CGEventType, event: &core_graphics::event::CGEvent, state_ptr: *mut std::ffi::c_void) {
    // Re-enable tap if it was disabled by timeout
    if event_type as u32 == CGEventType::TapDisabledByTimeout as u32
        || event_type as u32 == CGEventType::TapDisabledByUserInput as u32
    {
        // We can't re-enable from here directly since we don't have the tap handle,
        // but the tap will be re-enabled on next run loop iteration.
        // For listen-only taps this is generally fine.
        return;
    }

    if !RECORDING.load(Ordering::Relaxed) {
        return;
    }

    let state = unsafe { &mut *(state_ptr as *mut RecorderState) };

    let keycode = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) as u16;

    match event_type {
        CGEventType::FlagsChanged => {
            // Modifier key state changed. Update our held modifiers from the event flags.
            let flags = event.get_flags();
            let mods: Vec<String> = modifiers_from_flags(flags)
                .iter()
                .map(|s| s.to_string())
                .collect();

            state.held_modifiers = mods;

            // Build current shortcut display
            let shortcut = state.held_modifiers.join("+");

            if !shortcut.is_empty() {
                state.had_keys = true;
                if shortcut.len() > state.peak_shortcut.len() {
                    state.peak_shortcut = shortcut.clone();
                }
            }

            // If we had keys and now nothing is held, finalize
            if state.had_keys && state.held_modifiers.is_empty() && state.held_regular.is_none() {
                finalize_shortcut(state);
            }
        }

        CGEventType::KeyDown => {
            // Ignore modifier-only keydowns
            if is_modifier_keycode(keycode) {
                return;
            }

            // Ignore auto-repeat
            if event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0 {
                return;
            }

            let key_name = keycode_to_name(keycode);
            state.held_regular = Some(key_name.clone());
            state.had_keys = true;

            // Build the full shortcut with current modifiers + this key
            let flags = event.get_flags();
            let mut mods: Vec<String> = modifiers_from_flags(flags)
                .iter()
                .map(|s| s.to_string())
                .collect();

            // Deduplicate: don't add modifier name if the key is already a modifier
            let mut parts = mods.clone();
            parts.push(key_name.clone());

            let shortcut = parts.join("+");
            if shortcut.len() > state.peak_shortcut.len() {
                state.peak_shortcut = shortcut.clone();
            }
            state.peak_shortcut = shortcut;

            // Finalize immediately: when a non-modifier key is pressed, the shortcut is complete
            finalize_shortcut(state);
        }

        _ => {}
    }
}

/// Store the final shortcut and stop recording.
fn finalize_shortcut(state: &mut RecorderState) {
    if state.peak_shortcut.is_empty() {
        return;
    }

    tracing::info!("Shortcut recorder finalized: {}", state.peak_shortcut);

    if let Ok(mut r) = RESULT.lock() {
        *r = Some(state.peak_shortcut.clone());
    }

    RECORDING.store(false, Ordering::SeqCst);

    // Stop the run loop to unblock the recorder thread
    if let Some(ref rl) = state.run_loop {
        rl.stop();
    }
}
