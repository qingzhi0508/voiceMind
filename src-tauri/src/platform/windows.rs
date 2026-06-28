//! Windows-specific platform implementation.
//!
//! Contains clipboard, keyboard injection, and shortcut handling for Windows.

use windows::{
    Win32::Foundation::{HANDLE, HWND, MAX_PATH},
    Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData},
    Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
    Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId},
    Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_RETURN,
    },
    Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
        GetWindowThreadProcessId as GetWindowThreadProcessIdWin, SetForegroundWindow,
    },
};

use tracing::{error, info, warn};

use super::types::*;

// ---------------------------------------------------------------------------
// Foreground window guard (Windows-specific)
// ---------------------------------------------------------------------------

/// Captures and can restore the foreground window on Windows.
#[derive(Clone)]
pub struct WinForegroundWindowGuard {
    hwnd: HWND,
    pid: u32,
}

impl WinForegroundWindowGuard {
    pub fn capture() -> Option<Self> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }

            let mut pid: u32 = 0;
            GetWindowThreadProcessIdWin(hwnd, Some(&mut pid));

            Some(Self { hwnd, pid })
        }
    }

    #[allow(dead_code)]
    pub fn restore(&self) {
        unsafe {
            if !self.hwnd.0.is_null() {
                let target_tid = GetWindowThreadProcessId(self.hwnd, None);
                let current_tid = GetCurrentThreadId();

                if target_tid != current_tid {
                    let _ = AttachThreadInput(target_tid, current_tid, true);
                    let _ = SetForegroundWindow(self.hwnd);
                    let _ = AttachThreadInput(target_tid, current_tid, false);
                } else {
                    let _ = SetForegroundWindow(self.hwnd);
                }
            }
        }
    }

    pub fn get_window_title(&self) -> String {
        unsafe {
            let mut buffer: [u16; MAX_PATH as usize] = [0; MAX_PATH as usize];
            let len = GetWindowTextW(self.hwnd, &mut buffer);
            String::from_utf16_lossy(&buffer[..len as usize])
        }
    }

    #[allow(dead_code)]
    pub fn get_process_name(&self) -> String {
        format!("Process {}", self.pid)
    }
}

// ---------------------------------------------------------------------------
// TextInjector::inject — Windows implementation
// ---------------------------------------------------------------------------

impl TextInjector {
    pub fn inject(&self, text: &str) -> Result<(), String> {
        info!(
            "Starting text injection, method: {:?}, text length: {}",
            self.method,
            text.len()
        );

        let start_time = std::time::Instant::now();
        let window_info = Self::get_current_window_info();

        info!(
            "Target window: {} (PID: {})",
            window_info
                .as_ref()
                .map(|w| w.0.as_str())
                .unwrap_or("unknown"),
            window_info.as_ref().map(|w| w.1).unwrap_or(0)
        );

        let _guard = WinForegroundWindowGuard::capture();

        let final_method = match self.method {
            InjectionMethod::Auto => self.detect_best_method(&window_info),
            method => method,
        };

        info!("Selected injection method: {:?}", final_method);

        let result = match final_method {
            InjectionMethod::Keyboard => self.inject_keyboard_with_retry(text),
            InjectionMethod::Clipboard => self.inject_clipboard_with_retry(text),
            InjectionMethod::Auto => match self.inject_keyboard_with_retry(text) {
                Ok(_) => Ok(()),
                Err(e) => {
                    warn!("Keyboard injection failed: {}, trying clipboard", e);
                    self.inject_clipboard_with_retry(text)
                }
            },
        };

        let elapsed = start_time.elapsed();
        match &result {
            Ok(_) => info!(
                "Text injection completed successfully in {:?}, method: {:?}",
                elapsed, final_method
            ),
            Err(e) => error!("Text injection failed after {:?}: {}", elapsed, e),
        }

        result
    }

    fn get_current_window_info() -> Option<(String, u32)> {
        WinForegroundWindowGuard::capture().map(|guard| (guard.get_window_title(), guard.pid))
    }

    fn detect_best_method(&self, _window_info: &Option<(String, u32)>) -> InjectionMethod {
        InjectionMethod::Clipboard
    }

    fn inject_keyboard_with_retry(&self, text: &str) -> Result<(), String> {
        let mut last_error = String::new();

        for attempt in 0..MAX_RETRIES {
            match self.inject_keyboard(text) {
                Ok(_) => return Ok(()),
                Err(e) => {
                    last_error = e;
                    if attempt < MAX_RETRIES - 1 {
                        warn!(
                            "Keyboard injection attempt {} failed: {}",
                            attempt + 1,
                            last_error
                        );
                        std::thread::sleep(std::time::Duration::from_millis(
                            RETRY_DELAY_MS * (attempt + 1) as u64,
                        ));
                    }
                }
            }
        }

        Err(format!(
            "Keyboard injection failed after {} attempts: {}",
            MAX_RETRIES, last_error
        ))
    }

    fn inject_clipboard_with_retry(&self, text: &str) -> Result<(), String> {
        let mut last_error = String::new();

        for attempt in 0..MAX_RETRIES {
            match self.inject_clipboard_impl(text) {
                Ok(_) => return Ok(()),
                Err(e) => {
                    last_error = e;
                    if attempt < MAX_RETRIES - 1 {
                        warn!(
                            "Clipboard injection attempt {} failed: {}",
                            attempt + 1,
                            last_error
                        );
                        std::thread::sleep(std::time::Duration::from_millis(
                            RETRY_DELAY_MS * (attempt + 1) as u64,
                        ));
                    }
                }
            }
        }

        Err(format!(
            "Clipboard injection failed after {} attempts: {}",
            MAX_RETRIES, last_error
        ))
    }

    fn inject_keyboard(&self, text: &str) -> Result<(), String> {
        let chars: Vec<char> = text.chars().collect();
        let total_chars = chars.len();
        let mut injected = 0;

        for chunk in chars.chunks(CHUNK_SIZE) {
            let mut inputs: Vec<INPUT> = Vec::with_capacity(chunk.len() * 2);

            for c in chunk {
                if let Err(e) = Self::send_unicode_char(*c, &mut inputs) {
                    warn!("Failed to create input for char '{}': {}", c, e);
                }
            }

            if !inputs.is_empty() {
                unsafe {
                    let result = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                    if result as u32 != inputs.len() as u32 {
                        return Err(format!(
                            "SendInput failed: returned {}, expected {}",
                            result,
                            inputs.len()
                        ));
                    }
                }
            }

            injected += chunk.len();

            if injected < total_chars {
                std::thread::sleep(std::time::Duration::from_millis(CHUNK_DELAY_MS));
            }
        }

        Ok(())
    }

    fn send_unicode_char(c: char, inputs: &mut Vec<INPUT>) -> Result<(), String> {
        let scan_code = c as u16;

        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: scan_code,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });

        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: scan_code,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });

        Ok(())
    }

    fn inject_clipboard_impl(&self, text: &str) -> Result<(), String> {
        let previous = get_clipboard_text();

        set_clipboard_text(text)?;

        std::thread::sleep(std::time::Duration::from_millis(100));

        self.send_ctrl_v();

        std::thread::sleep(std::time::Duration::from_millis(200));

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

    fn send_ctrl_v(&self) {
        let inputs = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_CONTROL,
                        wScan: 0,
                        dwFlags: KEYBD_EVENT_FLAGS(0),
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0x56),
                        wScan: 0,
                        dwFlags: KEYBD_EVENT_FLAGS(0),
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0x56),
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_CONTROL,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];

        unsafe {
            let result = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            if result as u32 != inputs.len() as u32 {
                warn!(
                    "SendInput for Ctrl+V returned {}, expected {}",
                    result,
                    inputs.len()
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Clipboard helpers
// ---------------------------------------------------------------------------

/// Read the current text content of the clipboard.
pub fn get_clipboard_text() -> Option<String> {
    use windows::Win32::Foundation::HGLOBAL;

    unsafe {
        if OpenClipboard(None).is_ok() {
            // 13 = CF_UNICODETEXT
            if let Ok(handle) = GetClipboardData(13) {
                if !handle.is_invalid() {
                    let hglobal = HGLOBAL(handle.0 as *mut _);
                    let ptr = GlobalLock(hglobal);
                    if !ptr.is_null() {
                        let u16_ptr = ptr as *const u16;
                        let len = (0..).take_while(|&i| *u16_ptr.add(i) != 0).count();
                        let text = String::from_utf16_lossy(std::slice::from_raw_parts(u16_ptr, len));
                        let _ = GlobalUnlock(hglobal);
                        CloseClipboard().ok();
                        return Some(text);
                    }
                }
            }
            CloseClipboard().ok();
        }
    }
    None
}

/// Write text to the system clipboard.
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    use windows::Win32::Foundation::HGLOBAL;

    unsafe {
        if OpenClipboard(None).is_err() {
            return Err("Failed to open clipboard".to_string());
        }

        EmptyClipboard().map_err(|e| format!("Failed to empty clipboard: {}", e))?;

        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let size = wide.len() * 2;

        let handle = GlobalAlloc(GMEM_MOVEABLE, size)
            .map_err(|e| format!("Failed to allocate global memory: {}", e))?;

        let hglobal = HGLOBAL(handle.0 as *mut _);
        let ptr = GlobalLock(hglobal);
        if ptr.is_null() {
            CloseClipboard().ok();
            return Err("Failed to lock memory".to_string());
        }

        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr as *mut u16, wide.len());
        let _ = GlobalUnlock(hglobal);

        let handle_as_hwnd = HANDLE(handle.0);
        // 13 = CF_UNICODETEXT (UTF-16), matching the UTF-16 encoded data above
        let _ = SetClipboardData(13, Some(handle_as_hwnd));

        CloseClipboard().ok();
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Simulated keystrokes
// ---------------------------------------------------------------------------

/// Simulate a Return key press (used for confirm action from iPhone).
pub fn simulate_return_key() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_RETURN,
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_RETURN,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];

    unsafe {
        let result = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        if result as u32 != inputs.len() as u32 {
            warn!(
                "simulate_return_key: SendInput returned {}, expected {}",
                result,
                inputs.len()
            );
        }
    }
    info!("Simulated Return key press");
}

/// Simulate undo: send backspace keystrokes to delete the last injected text.
/// Works universally (terminals, text editors, browsers) unlike Ctrl+Z which
/// sends SIGTSTP in terminals.
pub fn simulate_undo() {
    use std::sync::atomic::Ordering;

    let char_count = LAST_INJECTED_CHAR_COUNT.swap(0, Ordering::Relaxed);
    if char_count == 0 {
        info!("simulate_undo: no previous injection to undo");
        return;
    }

    // Send backspace keystrokes in chunks to delete the injected characters
    let chunk_size = 200usize;
    for chunk_start in (0..char_count).step_by(chunk_size) {
        let chunk_end = (chunk_start + chunk_size).min(char_count);
        let chunk_len = chunk_end - chunk_start;

        let mut inputs: Vec<INPUT> = Vec::with_capacity(chunk_len * 2);
        for _ in 0..chunk_len {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_BACK,
                        wScan: 0,
                        dwFlags: KEYBD_EVENT_FLAGS(0),
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_BACK,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }

        unsafe {
            let result = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
            if result as u32 != inputs.len() as u32 {
                warn!(
                    "simulate_undo: SendInput returned {}, expected {}",
                    result,
                    inputs.len()
                );
            }
        }

        if chunk_end < char_count {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    info!("Simulated undo: {} backspace keystrokes", char_count);
}

/// Check whether the foreground window belongs to a terminal emulator.
///
/// Terminals interpret Ctrl+Z as SIGTSTP (suspend process) instead of undo,
/// so the caller must fall back to Backspace for terminal windows.
///
/// Detection is by window title keyword (Windows has no stable bundle id from
/// the foreground HWND). Matches: Windows Terminal, PowerShell, cmd.exe,
/// 命令提示符, ConEmu, WezTerm, Tabby, Neovide, VS Code's integrated terminal.
///
/// Returns `false` if the foreground window / title cannot be read (fail-open).
pub fn is_foreground_terminal() -> bool {
    let title = match WinForegroundWindowGuard::capture() {
        Some(guard) => guard.get_window_title(),
        None => return false,
    };
    if title.is_empty() {
        return false;
    }
    // Substrings that reliably indicate a terminal window title.
    const TERMINAL_KEYWORDS: &[&str] = &[
        "Windows Terminal",
        "PowerShell",
        "cmd.exe",
        "命令提示符",
        "ConEmu",
        "WezTerm",
        "Tabby",
        "Neovide",
        "neovim",
    ];
    TERMINAL_KEYWORDS.iter().any(|kw| title.contains(kw))
        || title.contains("Visual Studio Code") && title.contains("Terminal")
}

/// Simulate undo for the third-party ASR engine.
///
/// The third-party engine's text is injected by an external input method, so
/// `LAST_INJECTED_CHAR_COUNT` is always 0 and the regular `simulate_undo()`
/// is a no-op. Instead:
///   - non-terminal apps → Ctrl+Z (clears the whole committed phrase);
///   - terminal apps     → a single Backspace per tap (Ctrl+Z would SIGTSTP).
pub fn simulate_third_party_undo() {
    if is_foreground_terminal() {
        let inputs: [INPUT; 2] = [
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_BACK,
                        wScan: 0,
                        dwFlags: KEYBD_EVENT_FLAGS(0),
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VK_BACK,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            },
        ];
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
        info!("Third-party undo: terminal detected, sent one Backspace");
        return;
    }

    // Ctrl+Z: VK_CONTROL = 0x11, 'Z' = 0x5A.
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_LCONTROL;
    let inputs: [INPUT; 4] = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LCONTROL,
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0x5A),
                    wScan: 0,
                    dwFlags: KEYBD_EVENT_FLAGS(0),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0x5A),
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LCONTROL,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
    info!("Third-party undo: sent Ctrl+Z");
}

// ---------------------------------------------------------------------------
// Shortcut parsing and execution
// ---------------------------------------------------------------------------

/// Parse a shortcut string like "Ctrl+Space" or "Ctrl+Shift+V" into a list of VK codes.
/// Returns modifiers first, then the final key.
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

/// Press down all keys in the shortcut (modifiers first, then final key).
pub fn shortcut_key_down(keys: &[u16]) {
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
pub fn shortcut_key_up(keys: &[u16]) {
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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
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
