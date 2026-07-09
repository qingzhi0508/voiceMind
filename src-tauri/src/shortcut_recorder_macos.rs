//! macOS shortcut recording via NSEvent monitoring (type4me-style).
//!
//! Uses `NSEvent.addLocalMonitorForEvents` for the recording UI.
//! This does NOT require Accessibility permissions — it only monitors
//! events within our own app's event stream.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::collections::HashSet;

use cocoa::base::{id, nil};
use objc::{class, msg_send, sel, sel_impl};
use tauri::AppHandle;

use crate::injection::is_modifier_keycode;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

static RECORDING: AtomicBool = AtomicBool::new(false);
static RESULT: Mutex<Option<String>> = Mutex::new(None);
/// Live in-progress combo, updated on every event so the UI can preview it.
static CURRENT: Mutex<String> = Mutex::new(String::new());

/// Wrapper to make raw pointer Send-safe (we only access from main thread).
struct SendId(id);
unsafe impl Send for SendId {}
unsafe impl Sync for SendId {}

/// Stored monitor handles so we can remove them later.
static LOCAL_MONITOR: Mutex<Option<SendId>> = Mutex::new(None);
static GLOBAL_MONITOR: Mutex<Option<SendId>> = Mutex::new(None);

// ---------------------------------------------------------------------------
// Keycode-to-name mapping
// ---------------------------------------------------------------------------

fn keycode_to_name(keycode: u16) -> String {
    match keycode {
        0x37 => "左 Cmd".into(),
        0x36 => "右 Cmd".into(),
        0x3B => "左 Ctrl".into(),
        0x3E => "右 Ctrl".into(),
        0x3A => "左 Option".into(),
        0x3D => "右 Option".into(),
        0x38 => "左 Shift".into(),
        0x3C => "右 Shift".into(),
        0x3F => "Fn".into(),
        49 => "Space".into(),
        36 => "Enter".into(),
        48 => "Tab".into(),
        53 => "Escape".into(),
        51 => "Delete".into(),
        115 => "Home".into(),
        119 => "End".into(),
        116 => "PageUp".into(),
        121 => "PageDown".into(),
        126 => "Up".into(),
        125 => "Down".into(),
        123 => "Left".into(),
        124 => "Right".into(),
        k if is_letter_keycode(k) => letter_for_keycode(k).to_string(),
        k if is_digit_keycode(k) => digit_for_keycode(k).to_string(),
        k if k >= 122 && k <= 137 => format!("F{}", k - 122 + 1),
        _ => format!("0x{:02X}", keycode),
    }
}

const LETTER_KEYCODES: &[(u16, char)] = &[
    (0x00, 'A'), (0x01, 'S'), (0x02, 'D'), (0x03, 'F'),
    (0x04, 'H'), (0x05, 'G'), (0x06, 'Z'), (0x07, 'X'),
    (0x08, 'C'), (0x09, 'V'), (0x0B, 'B'), (0x0C, 'Q'),
    (0x0D, 'W'), (0x0E, 'E'), (0x0F, 'R'), (0x10, 'Y'),
    (0x11, 'T'), (0x1F, 'O'), (0x20, 'U'), (0x22, 'I'),
    (0x23, 'P'), (0x25, 'L'), (0x26, 'J'), (0x28, 'K'),
    (0x2D, 'N'), (0x2E, 'M'),
];

const DIGIT_KEYCODES: &[(u16, char)] = &[
    (0x12, '1'), (0x13, '2'), (0x14, '3'), (0x15, '4'),
    (0x17, '5'), (0x16, '6'), (0x1A, '7'), (0x1C, '8'),
    (0x19, '9'), (0x1D, '0'),
];

fn is_letter_keycode(keycode: u16) -> bool {
    LETTER_KEYCODES.iter().any(|&(kc, _)| kc == keycode)
}
fn letter_for_keycode(keycode: u16) -> char {
    LETTER_KEYCODES.iter().find(|&&(kc, _)| kc == keycode).map(|&(_, c)| c).unwrap_or('?')
}
fn is_digit_keycode(keycode: u16) -> bool {
    DIGIT_KEYCODES.iter().any(|&(kc, _)| kc == keycode)
}
fn digit_for_keycode(keycode: u16) -> char {
    DIGIT_KEYCODES.iter().find(|&&(kc, _)| kc == keycode).map(|&(_, c)| c).unwrap_or('?')
}

/// Extract modifier names from NSEvent modifierFlags (NSUInteger).
fn modifiers_from_nsflags(flags: u64) -> Vec<&'static str> {
    let mut mods = Vec::new();
    if flags & 0x00040000 != 0 { mods.push("Ctrl"); }
    if flags & 0x00080000 != 0 { mods.push("Option"); }
    if flags & 0x00020000 != 0 { mods.push("Shift"); }
    if flags & 0x00100000 != 0 { mods.push("Cmd"); }
    if flags & 0x00800000 != 0 { mods.push("Fn"); }
    mods
}

// ---------------------------------------------------------------------------
// Per-session state (behind Arc for sharing with ObjC blocks)
// ---------------------------------------------------------------------------

use std::sync::Arc;

struct RecState {
    /// Currently held modifier keycodes (for left/right distinction).
    held_modifier_keycodes: Mutex<HashSet<u16>>,
    /// Currently held modifier names (derived from keycodes).
    held_modifiers: Mutex<Vec<String>>,
    /// Last non-modifier key pressed.
    held_regular: Mutex<Option<String>>,
    /// Best shortcut seen so far.
    peak_shortcut: Mutex<String>,
    /// Whether any key activity has been seen.
    had_keys: AtomicBool,
}

impl RecState {
    fn new() -> Self {
        Self {
            held_modifier_keycodes: Mutex::new(HashSet::new()),
            held_modifiers: Mutex::new(Vec::new()),
            held_regular: Mutex::new(None),
            peak_shortcut: Mutex::new(String::new()),
            had_keys: AtomicBool::new(false),
        }
    }
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn start_shortcut_recording(_app: AppHandle) -> Result<(), String> {
    stop_shortcut_recording()?;

    {
        let mut r = RESULT.lock().map_err(|e| e.to_string())?;
        *r = None;
        let mut c = CURRENT.lock().map_err(|e| e.to_string())?;
        c.clear();
    }

    RECORDING.store(true, Ordering::SeqCst);

    let state = Arc::new(RecState::new());

    unsafe {
        // NSKeyDownMask = 1 << 10, NSFlagsChangedMask = 1 << 12
        let mask: u64 = (1 << 10) | (1 << 12);

        // --- Local monitor (events in our own app) ---
        let s1 = state.clone();
        let local_block = block::ConcreteBlock::new(move |event: id| -> id {
            if RECORDING.load(Ordering::Relaxed) {
                handle_nsevent(event, &s1);
            }
            event // pass through — never consume
        });
        let local_block = local_block.copy();
        let local_handle: id = msg_send![class!(NSEvent),
            addLocalMonitorForEventsMatchingMask: mask
            handler: &*local_block as *const _ as id
        ];
        if let Ok(mut m) = LOCAL_MONITOR.lock() {
            *m = Some(SendId(local_handle));
        }
        tracing::info!("Shortcut recorder: local NSEvent monitor installed");

        // --- Global monitor (events in other apps) ---
        let s2 = state.clone();
        let global_block = block::ConcreteBlock::new(move |event: id| -> () {
            if RECORDING.load(Ordering::Relaxed) {
                handle_nsevent(event, &s2);
            }
        });
        let global_block = global_block.copy();
        let global_handle: id = msg_send![class!(NSEvent),
            addGlobalMonitorForEventsMatchingMask: mask
            handler: &*global_block as *const _ as id
        ];
        if let Ok(mut m) = GLOBAL_MONITOR.lock() {
            *m = Some(SendId(global_handle));
        }
        tracing::info!("Shortcut recorder: global NSEvent monitor installed");

        // Auto-stop after 10 seconds
        std::thread::spawn(|| {
            let start = std::time::Instant::now();
            while RECORDING.load(Ordering::Relaxed) && start.elapsed() < std::time::Duration::from_secs(10) {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
            if RECORDING.load(Ordering::Relaxed) {
                tracing::info!("Shortcut recorder timed out after 10s");
                RECORDING.store(false, Ordering::SeqCst);
                remove_monitors();
            }
        });
    }

    Ok(())
}

#[tauri::command]
pub fn stop_shortcut_recording() -> Result<(), String> {
    RECORDING.store(false, Ordering::SeqCst);
    remove_monitors();
    Ok(())
}

fn remove_monitors() {
    unsafe {
        if let Ok(mut m) = LOCAL_MONITOR.lock() {
            if let Some(SendId(handle)) = m.take() {
                if handle != nil {
                    let _: () = msg_send![class!(NSEvent), removeMonitor: handle];
                }
            }
        }
        if let Ok(mut m) = GLOBAL_MONITOR.lock() {
            if let Some(SendId(handle)) = m.take() {
                if handle != nil {
                    let _: () = msg_send![class!(NSEvent), removeMonitor: handle];
                }
            }
        }
    }
}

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
    let current = if done {
        String::new()
    } else {
        CURRENT.lock().map(|c| c.clone()).unwrap_or_default()
    };
    Ok(PollResult {
        current,
        peak: shortcut.clone(),
        done,
        shortcut,
    })
}

// ---------------------------------------------------------------------------
// Event handler
// ---------------------------------------------------------------------------

fn handle_nsevent(event: id, state: &Arc<RecState>) {
    unsafe {
        let event_type: i32 = msg_send![event, type];
        let keycode: u16 = msg_send![event, keyCode];

        // NSKeyDown = 10, NSFlagsChanged = 12
        match event_type {
            12 => {
                // FlagsChanged — modifier key state changed
                // Track individual keycodes via toggle (pressed ↔ released)
                if is_modifier_keycode(keycode) {
                    let mut held_kcs = state.held_modifier_keycodes.lock().unwrap();
                    if held_kcs.contains(&keycode) {
                        held_kcs.remove(&keycode);
                    } else {
                        held_kcs.insert(keycode);
                    }
                }

                // Build ordered modifier names from held keycodes
                let ordered: Vec<u16> = vec![0x3B, 0x3E, 0x3A, 0x3D, 0x38, 0x3C, 0x37, 0x36, 0x3F];
                let held_kcs = state.held_modifier_keycodes.lock().unwrap();
                let mods: Vec<String> = ordered.iter()
                    .filter(|kc| held_kcs.contains(kc))
                    .map(|kc| keycode_to_name(*kc))
                    .collect();
                drop(held_kcs);

                *state.held_modifiers.lock().unwrap() = mods;
                let shortcut = state.held_modifiers.lock().unwrap().join("+");
                // Publish live preview
                if let Ok(mut c) = CURRENT.lock() {
                    *c = shortcut.clone();
                }
                if !shortcut.is_empty() {
                    state.had_keys.store(true, Ordering::Relaxed);
                    let mut peak = state.peak_shortcut.lock().unwrap();
                    if shortcut.len() > peak.len() {
                        *peak = shortcut.clone();
                    }
                }

                // If all keys released after some activity, finalize
                let mods_empty = state.held_modifiers.lock().unwrap().is_empty();
                let regular_none = state.held_regular.lock().unwrap().is_none();
                if state.had_keys.load(Ordering::Relaxed) && mods_empty && regular_none {
                    finalize(state);
                }
            }
            10 => {
                // KeyDown — non-modifier key pressed
                if is_modifier_keycode(keycode) {
                    return;
                }
                let repeat: bool = msg_send![event, isARepeat];
                if repeat {
                    return;
                }

                let key_name = keycode_to_name(keycode);
                *state.held_regular.lock().unwrap() = Some(key_name.clone());
                state.had_keys.store(true, Ordering::Relaxed);

                let mut parts: Vec<String> = state.held_modifiers.lock().unwrap().clone();
                parts.push(key_name);

                let shortcut = parts.join("+");
                *state.peak_shortcut.lock().unwrap() = shortcut.clone();
                if let Ok(mut c) = CURRENT.lock() {
                    *c = shortcut;
                }

                // Finalize immediately on non-modifier key press
                finalize(state);
            }
            _ => {}
        }
    }
}

fn finalize(state: &Arc<RecState>) {
    let shortcut = state.peak_shortcut.lock().unwrap().clone();
    if shortcut.is_empty() {
        return;
    }
    tracing::info!("Shortcut recorder finalized: {}", shortcut);
    if let Ok(mut r) = RESULT.lock() {
        *r = Some(shortcut);
    }
    RECORDING.store(false, Ordering::SeqCst);
    remove_monitors();
}
