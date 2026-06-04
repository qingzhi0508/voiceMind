//! Shortcut recorder using GetAsyncKeyState polling.
//!
//! Polls all keys at 50ms intervals on a background thread.
//! Much simpler and more reliable than WH_KEYBOARD_LL hooks
//! which can be silently removed by Windows.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::AppHandle;

use windows::Win32::UI::Input::KeyboardAndMouse::*;

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

static RECORDING: AtomicBool = AtomicBool::new(false);
static RESULT: Mutex<Option<String>> = Mutex::new(None);

/// VK codes for modifier keys
const MODIFIER_VKS: &[u16] = &[
    VK_LCONTROL.0, VK_RCONTROL.0, VK_CONTROL.0,
    VK_LMENU.0, VK_RMENU.0, VK_MENU.0,
    VK_LSHIFT.0, VK_RSHIFT.0, VK_SHIFT.0,
    VK_LWIN.0, VK_RWIN.0,
];

/// VK codes for regular keys (letters, digits, function keys, special keys)
/// Note: F13-F24 (0x7C-0x87) are excluded — they are often false positives
/// from virtual keyboards, accessibility software, or screen readers.
fn all_key_codes() -> Vec<u16> {
    let mut vks = Vec::new();
    // A-Z
    for vk in 0x41..=0x5A { vks.push(vk); }
    // 0-9
    for vk in 0x30..=0x39 { vks.push(vk); }
    // F1-F12 only (F13-F24 are frequently phantom keys)
    for vk in VK_F1.0 as u16..=(VK_F12.0 as u16) { vks.push(vk); }
    // Special keys
    vks.push(VK_SPACE.0);
    vks.push(VK_RETURN.0);
    vks.push(VK_TAB.0);
    vks.push(VK_ESCAPE.0);
    vks.push(VK_BACK.0);
    vks.push(VK_DELETE.0);
    vks.push(VK_INSERT.0);
    vks.push(VK_HOME.0);
    vks.push(VK_END.0);
    vks.push(VK_PRIOR.0);
    vks.push(VK_NEXT.0);
    vks.push(VK_UP.0);
    vks.push(VK_DOWN.0);
    vks.push(VK_LEFT.0);
    vks.push(VK_RIGHT.0);
    vks
}

fn vk_to_name(vk: u16) -> String {
    let vk_key = VIRTUAL_KEY(vk);
    match vk_key {
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => "Ctrl".into(),
        VK_MENU | VK_LMENU | VK_RMENU => "Alt".into(),
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => "Shift".into(),
        VK_LWIN | VK_RWIN => "Win".into(),
        VK_SPACE => "Space".into(),
        VK_RETURN => "Enter".into(),
        VK_TAB => "Tab".into(),
        VK_ESCAPE => "Escape".into(),
        VK_BACK => "Backspace".into(),
        VK_DELETE => "Delete".into(),
        VK_INSERT => "Insert".into(),
        VK_HOME => "Home".into(),
        VK_END => "End".into(),
        VK_PRIOR => "PageUp".into(),
        VK_NEXT => "PageDown".into(),
        VK_UP => "Up".into(),
        VK_DOWN => "Down".into(),
        VK_LEFT => "Left".into(),
        VK_RIGHT => "Right".into(),
        _ => {
            let vk_u32 = vk as u32;
            if (VK_F1.0 as u32..=VK_F24.0 as u32).contains(&vk_u32) {
                format!("F{}", vk_u32 - VK_F1.0 as u32 + 1)
            } else if (0x41..=0x5A).contains(&vk_u32) {
                (vk as u8 as char).to_string()
            } else if (0x30..=0x39).contains(&vk_u32) {
                (vk as u8 as char).to_string()
            } else {
                format!("0x{:02X}", vk)
            }
        }
    }
}

fn is_key_down(vk: u16) -> bool {
    unsafe { (windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

/// Normalize modifier VK to canonical name
fn modifier_name(vk: u16) -> Option<String> {
    let vk_key = VIRTUAL_KEY(vk);
    match vk_key {
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL => Some("Ctrl".into()),
        VK_MENU | VK_LMENU | VK_RMENU => Some("Alt".into()),
        VK_SHIFT | VK_LSHIFT | VK_RSHIFT => Some("Shift".into()),
        VK_LWIN | VK_RWIN => Some("Win".into()),
        _ => None,
    }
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

    // Pre-compute regular key list
    let regular_vks = all_key_codes();

    std::thread::Builder::new()
        .name("shortcut-recorder".into())
        .spawn(move || {
            tracing::info!("Shortcut recorder polling started");

            let mut held_modifiers: Vec<String> = Vec::new();
            let mut held_regular: Option<(u16, String)> = None;
            let mut peak_shortcut = String::new();
            let mut had_keys = false;

            while RECORDING.load(Ordering::Relaxed) {
                // Check modifier keys
                let mut current_mods: Vec<String> = Vec::new();
                for &vk in MODIFIER_VKS {
                    if is_key_down(vk) {
                        if let Some(name) = modifier_name(vk) {
                            if !current_mods.contains(&name) {
                                current_mods.push(name);
                            }
                        }
                    }
                }

                // Check regular keys
                let mut current_regular: Option<(u16, String)> = None;
                for &vk in &regular_vks {
                    if is_key_down(vk) {
                        current_regular = Some((vk, vk_to_name(vk)));
                        break; // Only one regular key at a time
                    }
                }

                // Build current shortcut
                let mut parts: Vec<String> = current_mods.clone();
                if let Some((_, ref name)) = current_regular {
                    parts.push(name.clone());
                }

                let shortcut = parts.join("+");

                if !shortcut.is_empty() {
                    had_keys = true;
                    if shortcut.len() > peak_shortcut.len() {
                        peak_shortcut = shortcut.clone();
                    }
                }

                // Detect release: we had keys before, now nothing
                if had_keys && shortcut.is_empty() {
                    // All keys released — finalize
                    if !peak_shortcut.is_empty() {
                        tracing::info!("Shortcut recorder finalized: {}", peak_shortcut);
                        if let Ok(mut r) = RESULT.lock() {
                            *r = Some(peak_shortcut.clone());
                        }
                    }
                    RECORDING.store(false, Ordering::SeqCst);
                    break;
                }

                // If a non-modifier key was pressed, finalize immediately
                if current_regular.is_some() {
                    // Wait a tiny bit for more modifiers to be detected
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    // Re-check modifiers
                    let mut final_mods: Vec<String> = Vec::new();
                    for &vk in MODIFIER_VKS {
                        if is_key_down(vk) {
                            if let Some(name) = modifier_name(vk) {
                                if !final_mods.contains(&name) {
                                    final_mods.push(name);
                                }
                            }
                        }
                    }
                    let mut final_parts: Vec<String> = final_mods;
                    if let Some((_, ref name)) = current_regular {
                        final_parts.push(name.clone());
                    }
                    let final_shortcut = final_parts.join("+");
                    tracing::info!("Shortcut recorder (immediate): {}", final_shortcut);
                    if let Ok(mut r) = RESULT.lock() {
                        *r = Some(if final_shortcut.is_empty() { current_regular.map(|(_, n)| n).unwrap_or_default() } else { final_shortcut });
                    }
                    RECORDING.store(false, Ordering::SeqCst);
                    break;
                }

                held_modifiers = current_mods;
                held_regular = current_regular;

                std::thread::sleep(std::time::Duration::from_millis(50));
            }

            tracing::info!("Shortcut recorder polling stopped");
        })
        .map_err(|e| format!("Failed to spawn recorder thread: {}", e))?;

    Ok(())
}

#[tauri::command]
pub fn stop_shortcut_recording() -> Result<(), String> {
    RECORDING.store(false, Ordering::SeqCst);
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
        current: if !done { String::new() } else { String::new() },
        peak: shortcut.clone(),
        done,
        shortcut,
    })
}
