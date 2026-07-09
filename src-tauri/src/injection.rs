//! Text injection and shortcut handling.
//!
//! Platform-specific injection logic (clipboard, keyboard simulation) lives in
//! `crate::platform`. This module re-exports those items for backward compatibility
//! and keeps the cross-platform shortcut parsing code.

use tracing::{error, info, warn};

#[cfg(windows)]
static RIGHT_ALT_HOLD_ACTIVE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

// ─── Re-export everything from the platform module ────────────────────────

pub use crate::platform::types::{ForegroundWindowGuard, InjectionMethod, TextInjector, LAST_INJECTED_CHAR_COUNT};
pub use crate::platform::{
    get_clipboard_text, inject_text_with_fallback, set_clipboard_text, simulate_return_key, simulate_undo,
    simulate_third_party_undo,
};

// ─── Shortcut parsing — Windows ───────────────────────────────────────────

/// Parse a shortcut string like "Ctrl+Space" or "Ctrl+Shift+V" into a list of VK codes.
/// Returns modifiers first, then the final key.
#[cfg(windows)]
pub fn parse_shortcut(shortcut: &str) -> Result<Vec<u16>, String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    let parts: Vec<&str> = shortcut.split('+').map(|s| s.trim()).collect();
    if parts.is_empty() {
        return Err("Empty shortcut".to_string());
    }

    let mut modifiers = Vec::new();
    let mut final_key: Option<u16> = None;

    let modifier_map: &[(&str, u16)] = &[
        ("左 Ctrl", VK_LCONTROL.0 as u16),
        ("右 Ctrl", VK_RCONTROL.0 as u16),
        ("左 Alt", VK_LMENU.0 as u16),
        ("右 Alt", VK_RMENU.0 as u16),
        ("左 Shift", VK_LSHIFT.0 as u16),
        ("右 Shift", VK_RSHIFT.0 as u16),
        ("左 Win", VK_LWIN.0 as u16),
        ("右 Win", VK_RWIN.0 as u16),
        // Generic names for backward compatibility
        ("Ctrl", VK_CONTROL.0 as u16),
        ("Alt", VK_MENU.0 as u16),
        ("Shift", VK_SHIFT.0 as u16),
        ("Win", VK_LWIN.0 as u16),
    ];

    for (i, part) in parts.iter().enumerate() {
        // Check if it's a modifier
        if let Some((_, vk)) = modifier_map
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(part))
        {
            modifiers.push(*vk);
            continue;
        }

        // It's the final key
        if final_key.is_some() {
            return Err(format!(
                "Multiple non-modifier keys in shortcut: {}",
                shortcut
            ));
        }

        let key = match *part {
            "Space" => VK_SPACE.0 as u16,
            "Enter" | "Return" => VK_RETURN.0 as u16,
            "Tab" => VK_TAB.0 as u16,
            "Esc" | "Escape" => VK_ESCAPE.0 as u16,
            "Backspace" | "Back" => VK_BACK.0 as u16,
            "Delete" | "Del" => VK_DELETE.0 as u16,
            "Insert" | "Ins" => VK_INSERT.0 as u16,
            "Home" => VK_HOME.0 as u16,
            "End" => VK_END.0 as u16,
            "PageUp" | "PgUp" => VK_PRIOR.0 as u16,
            "PageDown" | "PgDn" => VK_NEXT.0 as u16,
            "Up" => VK_UP.0 as u16,
            "Down" => VK_DOWN.0 as u16,
            "Left" => VK_LEFT.0 as u16,
            "Right" => VK_RIGHT.0 as u16,
            // OEM keys (punctuation / symbols)
            ";" => VK_OEM_1.0 as u16,
            "=" => VK_OEM_PLUS.0 as u16,
            "," => VK_OEM_COMMA.0 as u16,
            "-" => VK_OEM_MINUS.0 as u16,
            "." => VK_OEM_PERIOD.0 as u16,
            "/" => VK_OEM_2.0 as u16,
            "`" => VK_OEM_3.0 as u16,
            "[" => VK_OEM_4.0 as u16,
            "\\" => VK_OEM_5.0 as u16,
            "]" => VK_OEM_6.0 as u16,
            "'" => VK_OEM_7.0 as u16,
            s if s.len() == 1 => {
                let c = s.chars().next().unwrap();
                if c.is_ascii_alphabetic() {
                    c.to_ascii_uppercase() as u16
                } else if c.is_ascii_digit() {
                    0x30 + (c as u16 - '0' as u16)
                } else {
                    return Err(format!("Unsupported key character: {}", c));
                }
            }
            s if s.starts_with('F') || s.starts_with('f') => {
                if let Ok(n) = s[1..].parse::<u16>() {
                    if n >= 1 && n <= 12 {
                        0x70 + n - 1 // VK_F1=0x70
                    } else {
                        return Err(format!("Function key out of range (F1-F12): {}", s));
                    }
                } else {
                    return Err(format!("Unknown key: {}", s));
                }
            }
            s => return Err(format!("Unknown key: {}", s)),
        };
        final_key = Some(key);
    }

    let mut result = modifiers;
    if let Some(k) = final_key {
        result.push(k);
    }
    if result.is_empty() {
        return Err("No keys in shortcut".to_string());
    }
    Ok(result)
}

// ─── Shortcut parsing — macOS ─────────────────────────────────────────────

#[cfg(target_os = "macos")]
mod macos_shortcut {
    /// macOS virtual keycodes for modifier keys
    const MODIFIER_KEYCODES: &[u16] = &[
        0x37, // Command
        0x36, // Right Command
        0x3A, // Option (Alt)
        0x3D, // Right Option
        0x3B, // Control
        0x3E, // Right Control
        0x38, // Shift
        0x3C, // Right Shift
        0x3F, // Fn
    ];

    pub fn is_modifier_keycode(keycode: u16) -> bool {
        MODIFIER_KEYCODES.contains(&keycode)
    }

    /// Parse a macOS shortcut string like "Cmd+Shift+S" into keycodes.
    /// Returns Vec<u16> where all elements are modifier keycodes except the last which is the final key.
    pub fn parse_shortcut(shortcut: &str) -> Result<Vec<u16>, String> {
        let parts: Vec<&str> = shortcut.split('+').map(|s| s.trim()).collect();
        if parts.is_empty() {
            return Err("Empty shortcut".to_string());
        }

        let mut modifiers = Vec::new();
        let mut final_key: Option<u16> = None;

        let modifier_map: &[(&str, u16)] = &[
            ("左 Cmd", 0x37),
            ("右 Cmd", 0x36),
            ("Cmd", 0x37),
            ("Command", 0x37),
            ("左 Ctrl", 0x3B),
            ("右 Ctrl", 0x3E),
            ("Ctrl", 0x3B),
            ("Control", 0x3B),
            ("左 Option", 0x3A),
            ("右 Option", 0x3D),
            ("Alt", 0x3A),
            ("Option", 0x3A),
            ("左 Shift", 0x38),
            ("右 Shift", 0x3C),
            ("Shift", 0x38),
            ("Fn", 0x3F),
        ];

        let key_map: &[(&str, u16)] = &[
            ("Space", 49),
            ("Enter", 36),
            ("Return", 36),
            ("Tab", 48),
            ("Esc", 53),
            ("Escape", 53),
            ("Backspace", 51),
            ("Delete", 51),
            ("Home", 115),
            ("End", 119),
            ("PageUp", 116),
            ("PgUp", 116),
            ("PageDown", 121),
            ("PgDn", 121),
            ("Up", 126),
            ("Down", 125),
            ("Left", 123),
            ("Right", 124),
        ];

        for part in &parts {
            // Check if it's a modifier
            if let Some((_, keycode)) = modifier_map
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(part))
            {
                modifiers.push(*keycode);
                continue;
            }

            // It's the final key
            if final_key.is_some() {
                return Err(format!(
                    "Multiple non-modifier keys in shortcut: {}",
                    shortcut
                ));
            }

            let key = if let Some((_, keycode)) = key_map
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(part))
            {
                *keycode
            } else if part.len() == 1 {
                let c = part.chars().next().unwrap();
                if c.is_ascii_alphabetic() {
                    // macOS virtual keycodes for letters (US QWERTY layout)
                    match c.to_ascii_uppercase() {
                        'A' => 0x00, 'S' => 0x01, 'D' => 0x02, 'F' => 0x03,
                        'H' => 0x04, 'G' => 0x05, 'Z' => 0x06, 'X' => 0x07,
                        'C' => 0x08, 'V' => 0x09, 'B' => 0x0B, 'Q' => 0x0C,
                        'W' => 0x0D, 'E' => 0x0E, 'R' => 0x0F, 'Y' => 0x10,
                        'T' => 0x11, 'O' => 0x1F, 'U' => 0x20, 'I' => 0x22,
                        'P' => 0x23, 'L' => 0x25, 'J' => 0x26, 'K' => 0x28,
                        'N' => 0x2D, 'M' => 0x2E,
                        _ => return Err(format!("Unsupported letter: {}", c)),
                    }
                } else if c.is_ascii_digit() {
                    match c {
                        '1' => 18, '2' => 19, '3' => 20, '4' => 21, '5' => 23,
                        '6' => 22, '7' => 26, '8' => 28, '9' => 25, '0' => 29,
                        _ => return Err(format!("Unsupported digit: {}", c)),
                    }
                } else {
                    return Err(format!("Unsupported key character: {}", c));
                }
            } else if part.starts_with('F') || part.starts_with('f') {
                if let Ok(n) = part[1..].parse::<u16>() {
                    if n >= 1 && n <= 16 {
                        122 + n - 1
                    } else {
                        return Err(format!("Function key out of range (F1-F16): {}", part));
                    }
                } else {
                    return Err(format!("Unknown key: {}", part));
                }
            } else {
                return Err(format!("Unknown key: {}", part));
            };

            final_key = Some(key);
        }

        let mut result = modifiers;
        if let Some(k) = final_key {
            result.push(k);
        }
        if result.is_empty() {
            return Err("No keys in shortcut".to_string());
        }
        Ok(result)
    }

    /// Extract the modifier flags from a parsed shortcut (all keys except the last).
    /// Returns a CGEventFlags-compatible u64.
    pub fn get_modifier_flags(keys: &[u16]) -> u64 {
        let mut flags: u64 = 0;
        for &key in &keys[..keys.len().saturating_sub(1)] {
            match key {
                0x37 | 0x36 => flags |= 0x00100000, // kCGEventFlagMaskCommand
                0x3B | 0x3E => flags |= 0x00040000, // kCGEventFlagMaskControl
                0x3A | 0x3D => flags |= 0x00080000, // kCGEventFlagMaskAlternate
                0x38 | 0x3C => flags |= 0x00020000, // kCGEventFlagMaskShift
                0x3F => flags |= 0x00800000,        // kCGEventFlagMaskSecondaryFn
                _ => {}
            }
        }
        flags
    }

    /// Get the final key (last element) from a parsed shortcut.
    pub fn get_final_keycode(keys: &[u16]) -> Option<u16> {
        keys.last().copied()
    }
}

#[cfg(target_os = "macos")]
pub use macos_shortcut::is_modifier_keycode;

#[cfg(target_os = "macos")]
pub fn parse_shortcut(shortcut: &str) -> Result<Vec<u16>, String> {
    macos_shortcut::parse_shortcut(shortcut)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn parse_shortcut(_shortcut: &str) -> Result<Vec<u16>, String> {
    Err("Shortcut parsing not supported on this platform".to_string())
}

// ─── shortcut_key_down / shortcut_key_up — Windows ────────────────────────

/// Check if a VK code is an extended key that needs KEYEVENTF_EXTENDEDKEY.
/// Right-side modifier keys and navigation keys require this flag for
/// low-level keyboard hooks (e.g. input methods) to correctly identify
/// them as the right-side variant.
#[cfg(windows)]
fn is_extended_key(vk: u16) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    matches!(
        VIRTUAL_KEY(vk),
        VK_RCONTROL | VK_RMENU | VK_RWIN
            | VK_INSERT | VK_DELETE | VK_HOME | VK_END
            | VK_PRIOR | VK_NEXT
            | VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT
            | VK_NUMLOCK
    )
}

/// Map a VK code to its hardware scan code.
/// Many input methods and low-level hooks verify the scan code field,
/// so we must provide the correct value for simulated keyboard events.
#[cfg(windows)]
fn vk_to_scan_code(vk: u16) -> u16 {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    match VIRTUAL_KEY(vk) {
        VK_LCONTROL | VK_RCONTROL => 0x1D,
        VK_LMENU | VK_RMENU => 0x38,
        VK_LSHIFT => 0x2A,
        VK_RSHIFT => 0x36,
        VK_LWIN | VK_RWIN => 0x5B,
        VK_SPACE => 0x39,
        VK_RETURN => 0x1C,
        VK_TAB => 0x0F,
        VK_ESCAPE => 0x01,
        VK_BACK => 0x0E,
        VK_DELETE => 0x53,
        VK_INSERT => 0x52,
        VK_HOME => 0x47,
        VK_END => 0x4F,
        VK_PRIOR => 0x49,
        VK_NEXT => 0x51,
        VK_UP => 0x48,
        VK_DOWN => 0x50,
        VK_LEFT => 0x4B,
        VK_RIGHT => 0x4D,
        VK_NUMLOCK => 0x45,
        _ => {
            let vk_u32 = vk as u32;
            if (0x70..=0x7B).contains(&vk_u32) {
                // F1-F12: scan codes are a special range
                match vk_u32 {
                    0x70 => 0x3B, 0x71 => 0x3C, 0x72 => 0x3D, 0x73 => 0x3E,
                    0x74 => 0x3F, 0x75 => 0x40, 0x76 => 0x41, 0x77 => 0x42,
                    0x78 => 0x43, 0x79 => 0x44, 0x7A => 0x57, 0x7B => 0x58,
                    _ => 0,
                }
            } else {
                // Use MapVirtualKeyW(MAPVK_VK_TO_VSC) for other keys
                unsafe {
                    windows::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyW(
                        vk_u32,
                        windows::Win32::UI::Input::KeyboardAndMouse::MAPVK_VK_TO_VSC,
                    ) as u16
                }
            }
        }
    }
}

/// Build a keyboard INPUT for a given VK code and direction.
///
/// For right-side modifier keys (VK_RMENU, VK_RCONTROL, VK_RWIN) we use
/// KEYEVENTF_SCANCODE mode — sending raw scan codes instead of virtual key
/// codes.  This bypasses the Windows IME / AltGr translation layer, making
/// simulated right-Alt indistinguishable from a physical key press for
/// low-level hooks and input methods (e.g. WeChat IME voice recording).
#[cfg(windows)]
fn make_key_input(vk: u16, up: bool) -> windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    let scan = vk_to_scan_code(vk);

    // Right-side modifier keys: use scan-code only mode to bypass IME interception.
    // Physical right Alt produces scan code 0x38 with 0xE0 prefix (extended).
    // KEYEVENTF_SCANCODE + KEYEVENTF_EXTENDEDKEY reproduces this exactly.
    if matches!(VIRTUAL_KEY(vk), VK_RMENU | VK_RCONTROL | VK_RWIN) {
        flags |= KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY;
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0), // ignore VK, use scan code only
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    } else {
        // Other keys: standard wVk + scan code approach
        if is_extended_key(vk) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
}

#[cfg(windows)]
fn is_right_alt_only(keys: &[u16]) -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_RMENU;
    keys.len() == 1 && keys[0] == VK_RMENU.0 as u16
}

#[cfg(windows)]
fn send_right_alt_event(up: bool) {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    let mut flags = KEYEVENTF_EXTENDEDKEY;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    unsafe {
        keybd_event(VK_RMENU.0 as u8, 0x38, flags, 0);
    }
}

#[cfg(windows)]
fn start_right_alt_hold() {
    use std::sync::atomic::Ordering;

    if RIGHT_ALT_HOLD_ACTIVE.swap(true, Ordering::SeqCst) {
        return;
    }

    send_right_alt_event(false);
    info!("Shortcut key_down: right Alt hold started with key repeat");

    let _ = std::thread::Builder::new()
        .name("right-alt-hold-repeat".into())
        .spawn(|| {
            // Brief delay before key-repeat kicks in (mimics OS auto-repeat).
            std::thread::sleep(std::time::Duration::from_millis(280));
            // Keep re-pressing right-Alt so the target app stays in its
            // "held" state for the entire recording — including long sessions.
            // The loop ends the instant stop_right_alt_hold() clears the flag
            // (on key_up / session cleanup), and we ALWAYS release right-Alt
            // after the loop, so it can never be left stuck.
            //
            // There is deliberately NO fixed time cap: a cap would silently
            // cut off long recordings. Leak prevention instead comes from
            // release_all_modifiers(), which stops this thread on the next
            // shortcut_key_down and on every key_up / cleanup path.
            while RIGHT_ALT_HOLD_ACTIVE.load(Ordering::SeqCst) {
                send_right_alt_event(false);
                std::thread::sleep(std::time::Duration::from_millis(55));
            }
            // Always release on exit, no matter why the loop ended.
            RIGHT_ALT_HOLD_ACTIVE.store(false, Ordering::SeqCst);
            send_right_alt_event(true);
        });
}

#[cfg(windows)]
fn stop_right_alt_hold() {
    use std::sync::atomic::Ordering;

    // No-op if the hold thread wasn't running — avoids needless latency and a
    // spurious right-Alt KEYUP on every ordinary shortcut release.
    if !RIGHT_ALT_HOLD_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    std::thread::sleep(std::time::Duration::from_millis(20));
    send_right_alt_event(true);
    info!("Shortcut key_up: right Alt hold stopped");
}

/// Force-release every modifier key (both left/right Ctrl/Alt/Shift/Win) and
/// stop any leaked right-Alt hold thread.
///
/// A KEYUP for a key that isn't currently held is a harmless no-op, so this is
/// always safe. It is the safety net that guarantees an interrupted shortcut
/// simulation can never leave a modifier "stuck down" — which would otherwise
/// make every subsequent system-wide keypress arrive combined with that ghost
/// modifier (the "I press one key and another comes out" symptom).
#[cfg(windows)]
fn release_all_modifiers() {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    stop_right_alt_hold();

    let modifiers: [u16; 8] = [
        VK_LCONTROL.0, VK_RCONTROL.0,
        VK_LMENU.0, VK_RMENU.0,
        VK_LSHIFT.0, VK_RSHIFT.0,
        VK_LWIN.0, VK_RWIN.0,
    ];
    let inputs: Vec<INPUT> = modifiers
        .iter()
        .map(|&vk| make_key_input(vk, true))
        .collect();
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Public entry point to clear any stuck modifier keys.
///
/// Called once at app startup so a modifier left "stuck down" by a previous
/// (possibly crashed) run — which would otherwise corrupt the whole system's
/// keyboard input — is guaranteed to be released before the user does anything.
#[cfg(windows)]
pub fn reset_keyboard_state() {
    release_all_modifiers();
}

#[cfg(not(windows))]
pub fn reset_keyboard_state() {}

/// Press down all keys in the shortcut (modifiers first, then final key).
#[cfg(windows)]
pub fn shortcut_key_down(keys: &[u16]) {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    // Start from a clean keyboard state: release any modifier that a previous
    // (possibly interrupted) simulation may have left pressed.
    release_all_modifiers();

    if is_right_alt_only(keys) {
        start_right_alt_hold();
        return;
    }

    let inputs: Vec<INPUT> = keys.iter().map(|&vk| make_key_input(vk, false)).collect();

    unsafe {
        let result = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if result as u32 != inputs.len() as u32 {
            warn!(
                "shortcut_key_down: SendInput returned {}, expected {}",
                result,
                inputs.len()
            );
        }
    }
    info!("Shortcut key_down: {:?}", keys);
}

/// Release all keys in reverse order (final key first, then modifiers).
#[cfg(windows)]
pub fn shortcut_key_up(keys: &[u16]) {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    if !is_right_alt_only(keys) {
        let inputs: Vec<INPUT> = keys.iter().rev().map(|&vk| make_key_input(vk, true)).collect();

        unsafe {
            let result = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            if result as u32 != inputs.len() as u32 {
                warn!(
                    "shortcut_key_up: SendInput returned {}, expected {}",
                    result,
                    inputs.len()
                );
            }
        }
    }

    // Safety net: stop the right-Alt hold thread (if any) and force-release
    // every modifier so nothing can remain stuck — even if the targeted
    // KEYUPs above were partially lost.
    release_all_modifiers();
    info!("Shortcut key_up (reverse): {:?}", keys);
}

// ─── shortcut_key_down / shortcut_key_up — macOS ──────────────────────────

#[cfg(target_os = "macos")]
pub fn shortcut_key_down(keys: &[u16]) {
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    if keys.is_empty() {
        return;
    }

    let source = match CGEventSource::new(CGEventSourceStateID::CombinedSessionState) {
        Ok(s) => s,
        Err(e) => {
            error!("Failed to create CGEventSource for key_down: {:?}", e);
            return;
        }
    };

    let flags = macos_shortcut::get_modifier_flags(keys);
    let final_keycode = macos_shortcut::get_final_keycode(keys);

    // 1. Press each modifier key individually so the target app sees a
    //    realistic modifier-state change sequence.  Many apps (and macOS
    //    system shortcut handlers) will not recognise a shortcut if the
    //    modifier key-down events are missing.
    let modifier_keys = &keys[..keys.len().saturating_sub(1)];
    for &keycode in modifier_keys {
        match CGEvent::new_keyboard_event(source.clone(), keycode, true) {
            Ok(event) => {
                event.post(CGEventTapLocation::HID);
            }
            Err(e) => {
                warn!("Failed to create modifier key_down event (0x{:x}): {:?}", keycode, e);
            }
        }
    }

    // Brief pause so the run-loop can deliver the modifier state to apps.
    if !modifier_keys.is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(30));
    }

    // 2. Press the final key with all modifier flags applied.
    if let Some(keycode) = final_keycode {
        match CGEvent::new_keyboard_event(source, keycode, true) {
            Ok(event) => {
                if flags != 0 {
                    event.set_flags(CGEventFlags::from_bits_truncate(flags));
                }
                event.post(CGEventTapLocation::HID);
                info!("macOS shortcut key_down: keycode=0x{:x}, flags=0x{:x}", keycode, flags);
            }
            Err(e) => {
                error!("Failed to create key_down CGEvent: {:?}", e);
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub fn shortcut_key_up(keys: &[u16]) {
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    if keys.is_empty() {
        return;
    }

    let source = match CGEventSource::new(CGEventSourceStateID::CombinedSessionState) {
        Ok(s) => s,
        Err(e) => {
            error!("Failed to create CGEventSource for key_up: {:?}", e);
            return;
        }
    };

    let flags = macos_shortcut::get_modifier_flags(keys);
    let final_keycode = macos_shortcut::get_final_keycode(keys);

    // 1. Release the final key first (still holding modifier flags).
    if let Some(keycode) = final_keycode {
        match CGEvent::new_keyboard_event(source.clone(), keycode, false) {
            Ok(event) => {
                if flags != 0 {
                    event.set_flags(CGEventFlags::from_bits_truncate(flags));
                }
                event.post(CGEventTapLocation::HID);
                info!("macOS shortcut key_up: keycode=0x{:x}", keycode);
            }
            Err(e) => {
                error!("Failed to create key_up CGEvent: {:?}", e);
            }
        }
    }

    // 2. Release each modifier key in reverse order.
    let modifier_keys = &keys[..keys.len().saturating_sub(1)];
    for &keycode in modifier_keys.iter().rev() {
        match CGEvent::new_keyboard_event(source.clone(), keycode, false) {
            Ok(event) => {
                event.post(CGEventTapLocation::HID);
            }
            Err(e) => {
                warn!("Failed to create modifier key_up event (0x{:x}): {:?}", keycode, e);
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn shortcut_key_down(_keys: &[u16]) {}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn shortcut_key_up(_keys: &[u16]) {}

// ─── Shortcut string -> Tauri accelerator / RegisterHotKey ─────────────────
//
// The recorder produces CJK modifier names like "右 Alt" / "左 Ctrl+Shift+V".
// The global-shortcut plugin and RegisterHotKey want different forms:
//   - accelerator: "AltRight", "Control+Shift+V", "F1"
//   - RegisterHotKey: (fsModifiers, vk)
// These helpers translate the recorder output so the hotkey manager can pick
// the right backend (plugin for combos, RegisterHotKey for single keys).

/// Convert a recorder-style shortcut string into a Tauri accelerator string
/// (e.g. "右 Alt" -> "AltRight", "左 Ctrl+Shift+V" -> "Control+Shift+V",
/// "F1" -> "F1"). Returns None if the string can't be mapped.
pub fn to_accelerator(shortcut: &str) -> Option<String> {
    let parts: Vec<&str> = shortcut.split('+').map(|s| s.trim()).collect();
    if parts.is_empty() {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for part in &parts {
        let mapped = match *part {
            // Modifiers - collapsed to generic accelerator tokens.
            "左 Ctrl" | "右 Ctrl" | "Ctrl" | "Control" => "Control",
            "左 Alt" | "右 Alt" | "Alt" | "Option" => "Alt",
            "左 Shift" | "右 Shift" | "Shift" => "Shift",
            "左 Win" | "右 Win" | "Win" | "Cmd" | "Command" => "Super",
            // Regular keys
            "Space" => "Space",
            "Enter" | "Return" => "Return",
            "Tab" => "Tab",
            "Esc" | "Escape" => "Escape",
            "Backspace" | "Back" => "Backspace",
            "Delete" | "Del" => "Delete",
            "Insert" | "Ins" => "Insert",
            "Home" => "Home",
            "End" => "End",
            "PageUp" | "PgUp" => "PageUp",
            "PageDown" | "PgDn" => "PageDown",
            "Up" => "Up",
            "Down" => "Down",
            "Left" => "Left",
            "Right" => "Right",
            ";" => "Semicolon",
            "=" => "Equal",
            "," => "Comma",
            "-" => "Minus",
            "." => "Period",
            "/" => "Slash",
            "`" => "Backquote",
            "[" => "BracketLeft",
            "\\" => "Backslash",
            "]" => "BracketRight",
            "'" => "Quote",
            // Function keys: Tauri accepts "F1".."F24" verbatim.
            s if (s.starts_with('F') || s.starts_with('f'))
                && s[1..].parse::<u16>().map(|n| (1..=24).contains(&n)).unwrap_or(false) =>
            {
                let n: u16 = s[1..].parse().unwrap();
                out.push(format!("F{}", n));
                continue;
            }
            s if s.len() == 1 => {
                let c = s.chars().next().unwrap();
                if c.is_ascii_alphanumeric() {
                    // Uppercase single letter/digit.
                    &s[..1]
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        out.push(mapped.to_string());
    }
    if out.is_empty() {
        return None;
    }
    Some(out.join("+"))
}

/// Whether the shortcut is a single modifier key (e.g. "右 Alt", "左 Ctrl")
/// with no trailing regular key. These are handled by the low-level backend
/// (RegisterHotKey on Windows) rather than the accelerator plugin.
pub fn is_single_modifier_shortcut(shortcut: &str) -> bool {
    let parts: Vec<&str> = shortcut.split('+').map(|s| s.trim()).collect();
    if parts.len() != 1 {
        return false;
    }
    matches!(
        parts[0],
        "左 Ctrl" | "右 Ctrl"
            | "左 Alt" | "右 Alt"
            | "左 Shift" | "右 Shift"
            | "左 Win" | "右 Win"
            | "左 Option" | "右 Option"
            | "左 Cmd" | "右 Cmd"
            | "Fn"
    )
}

/// Whether the shortcut is a multi-modifier combo with no main key (e.g.
/// "Control+Alt", "Ctrl+Shift"). These cannot be registered as accelerators
/// and are not valid single-key shortcuts either.
pub fn is_modifiers_only_combo(shortcut: &str) -> bool {
    let parts: Vec<&str> = shortcut.split('+').map(|s| s.trim()).collect();
    if parts.len() < 2 {
        return false;
    }
    let modifiers = [
        "左 Ctrl", "右 Ctrl", "Ctrl", "Control",
        "左 Alt", "右 Alt", "Alt", "Option",
        "左 Shift", "右 Shift", "Shift",
        "左 Win", "右 Win", "Win", "Cmd", "Command",
        "左 Option", "右 Option", "左 Cmd", "右 Cmd", "Fn",
    ];
    parts.iter().all(|p| modifiers.contains(p))
}

// ─── Windows shortcut tests ───────────────────────────────────────────────

#[cfg(all(test, windows))]
mod shortcut_tests {
    use super::{is_extended_key, make_key_input, parse_shortcut};
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    #[test]
    fn parses_modifier_only_shortcut() {
        let keys = parse_shortcut("Ctrl+Win").expect("Ctrl+Win should parse");
        assert_eq!(keys, vec![VK_CONTROL.0 as u16, VK_LWIN.0 as u16]);
    }

    #[test]
    fn parses_modifier_plus_final_key_shortcut() {
        let keys = parse_shortcut("Ctrl+Shift+V").expect("Ctrl+Shift+V should parse");
        assert_eq!(keys, vec![0x11, 0x10, 0x56]);
    }

    #[test]
    fn parses_right_alt_shortcut() {
        let keys = parse_shortcut("右 Alt").expect("右 Alt should parse");
        assert_eq!(keys, vec![VK_RMENU.0 as u16], "右 Alt should map to VK_RMENU");
    }

    #[test]
    fn parses_left_ctrl_shortcut() {
        let keys = parse_shortcut("左 Ctrl").expect("左 Ctrl should parse");
        assert_eq!(keys, vec![VK_LCONTROL.0 as u16], "左 Ctrl should map to VK_LCONTROL");
    }

    #[test]
    fn parses_right_ctrl_plus_j() {
        let keys = parse_shortcut("右 Ctrl+J").expect("右 Ctrl+J should parse");
        assert_eq!(keys, vec![VK_RCONTROL.0 as u16, 0x4A]);
    }

    #[test]
    fn right_alt_is_extended_key() {
        assert!(is_extended_key(VK_RMENU.0 as u16), "VK_RMENU should be extended");
        assert!(is_extended_key(VK_RCONTROL.0 as u16), "VK_RCONTROL should be extended");
        assert!(is_extended_key(VK_RWIN.0 as u16), "VK_RWIN should be extended");
        assert!(!is_extended_key(VK_LMENU.0 as u16), "VK_LMENU should NOT be extended");
        assert!(!is_extended_key(VK_LCONTROL.0 as u16), "VK_LCONTROL should NOT be extended");
        assert!(!is_extended_key(VK_LWIN.0 as u16), "VK_LWIN should NOT be extended");
    }

    #[test]
    fn right_alt_input_uses_physical_scan_code() {
        let input = make_key_input(VK_RMENU.0 as u16, false);
        let ki = unsafe { input.Anonymous.ki };
        assert_eq!(ki.wVk, VIRTUAL_KEY(0));
        assert_eq!(ki.wScan, 0x38);
        assert!(ki.dwFlags.contains(KEYEVENTF_SCANCODE));
        assert!(ki.dwFlags.contains(KEYEVENTF_EXTENDEDKEY));
        assert!(!ki.dwFlags.contains(KEYEVENTF_KEYUP));
    }
}
