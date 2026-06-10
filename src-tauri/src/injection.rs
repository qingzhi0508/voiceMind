//! Text injection and shortcut handling.
//!
//! Platform-specific injection logic (clipboard, keyboard simulation) lives in
//! `crate::platform`. This module re-exports those items for backward compatibility
//! and keeps the cross-platform shortcut parsing code.

use tracing::{error, info, warn};

// ─── Re-export everything from the platform module ────────────────────────

pub use crate::platform::types::{ForegroundWindowGuard, InjectionMethod, TextInjector, LAST_INJECTED_CHAR_COUNT};
pub use crate::platform::{
    get_clipboard_text, inject_text_with_fallback, set_clipboard_text, simulate_return_key, simulate_undo,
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

/// Press down all keys in the shortcut (modifiers first, then final key).
#[cfg(windows)]
pub fn shortcut_key_down(keys: &[u16]) {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    let inputs: Vec<INPUT> = keys
        .iter()
        .map(|&vk| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        })
        .collect();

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

    let inputs: Vec<INPUT> = keys
        .iter()
        .rev()
        .map(|&vk| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        })
        .collect();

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

// ─── Windows shortcut tests ───────────────────────────────────────────────

#[cfg(all(test, windows))]
mod shortcut_tests {
    use super::parse_shortcut;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_LWIN};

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
}
