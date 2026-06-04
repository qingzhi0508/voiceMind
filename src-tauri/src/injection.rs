#[cfg(windows)]
use windows::{
    Win32::Foundation::{HWND, MAX_PATH},
    Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId},
    Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    },
    Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
        GetWindowThreadProcessId as GetWindowThreadProcessIdWin, SetForegroundWindow,
    },
};

use tracing::{error, info, warn};

use std::sync::atomic::{AtomicUsize, Ordering};

/// Tracks the character count of the last injected text, used by simulate_undo.
static LAST_INJECTED_CHAR_COUNT: AtomicUsize = AtomicUsize::new(0);

const CHUNK_SIZE: usize = 500;
const CHUNK_DELAY_MS: u64 = 10;
const MAX_RETRIES: u32 = 3;
const RETRY_DELAY_MS: u64 = 100;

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

pub struct TextInjector {
    method: InjectionMethod,
}

#[cfg(windows)]
#[derive(Clone)]
struct ForegroundWindowGuard {
    hwnd: HWND,
    pid: u32,
}

#[cfg(windows)]
impl ForegroundWindowGuard {
    fn capture() -> Option<Self> {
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
    fn restore(&self) {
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

    fn get_window_title(&self) -> String {
        unsafe {
            let mut buffer: [u16; MAX_PATH as usize] = [0; MAX_PATH as usize];
            let len = GetWindowTextW(self.hwnd, &mut buffer);
            String::from_utf16_lossy(&buffer[..len as usize])
        }
    }

    #[allow(dead_code)]
    fn get_process_name(&self) -> String {
        format!("Process {}", self.pid)
    }
}

#[cfg(not(windows))]
struct ForegroundWindowGuard;

#[cfg(not(windows))]
impl ForegroundWindowGuard {
    fn capture() -> Option<Self> {
        None
    }
}

#[cfg(windows)]
impl TextInjector {
    pub fn new(method: InjectionMethod) -> Self {
        Self { method }
    }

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

        let _guard = ForegroundWindowGuard::capture();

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
        ForegroundWindowGuard::capture().map(|guard| (guard.get_window_title(), guard.pid))
    }

    fn detect_best_method(&self, window_info: &Option<(String, u32)>) -> InjectionMethod {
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

    #[cfg(windows)]
    fn send_unicode_char(c: char, inputs: &mut Vec<INPUT>) -> Result<(), String> {
        let scan_code = c as u16;

        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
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
                    wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0),
                    wScan: scan_code,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        });

        Ok(())
    }

    #[cfg(not(windows))]
    fn send_unicode_char(_c: char, _inputs: &mut Vec<INPUT>) -> Result<(), String> {
        Err("Unicode input not supported on this platform".to_string())
    }

    fn inject_clipboard_impl(&self, text: &str) -> Result<(), String> {
        let previous = get_clipboard_text();

        set_clipboard_text(text)?;

        std::thread::sleep(std::time::Duration::from_millis(100));

        #[cfg(windows)]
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

    #[cfg(windows)]
    fn send_ctrl_v(&self) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
            KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_CONTROL,
        };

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

fn get_clipboard_text() -> Option<String> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::HGLOBAL;
        use windows::Win32::System::DataExchange::{
            CloseClipboard, GetClipboardData, OpenClipboard,
        };
        use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};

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
                            let text =
                                String::from_utf16_lossy(std::slice::from_raw_parts(u16_ptr, len));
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

    #[cfg(not(windows))]
    {
        None
    }
}

fn set_clipboard_text(text: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{HANDLE, HGLOBAL};
        use windows::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
        };
        use windows::Win32::System::Memory::{
            GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
        };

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

    #[cfg(not(windows))]
    {
        Err("Clipboard not supported on this platform".to_string())
    }
}

pub fn inject_text_with_fallback(text: &str) -> Result<(), String> {
    let injector = TextInjector::new(InjectionMethod::Auto);

    let result = match injector.inject(text) {
        Ok(_) => Ok(()),
        Err(e) => {
            error!("Primary injection failed: {}", e);

            let clipboard_injector = TextInjector::new(InjectionMethod::Clipboard);
            clipboard_injector.inject(text)
        }
    };

    if result.is_ok() {
        LAST_INJECTED_CHAR_COUNT.store(text.chars().count(), Ordering::Relaxed);
    }

    result
}

#[cfg(not(windows))]
impl TextInjector {
    pub fn new(method: InjectionMethod) -> Self {
        Self { method }
    }

    pub fn inject(&self, text: &str) -> Result<(), String> {
        info!("Text injection on macOS: {} chars", text.len());
        // macOS implementation uses clipboard + Cmd+V via objc
        // For now, return not-supported until objc injection is implemented
        Err("Text injection not yet implemented for macOS".to_string())
    }
}

/// Simulate a Return key press (used for confirm action from iPhone).
#[cfg(windows)]
pub fn simulate_return_key() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_RETURN,
    };

    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_RETURN,
                    wScan: 0,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(0),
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

#[cfg(not(windows))]
pub fn simulate_return_key() {
    warn!("simulate_return_key not supported on this platform");
}

/// Simulate undo: send backspace keystrokes to delete the last injected text.
/// Works universally (terminals, text editors, browsers) unlike Ctrl+Z which
/// sends SIGTSTP in terminals.
#[cfg(windows)]
pub fn simulate_undo() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_BACK,
    };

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
                        dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(0),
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

#[cfg(not(windows))]
pub fn simulate_undo() {
    let char_count = LAST_INJECTED_CHAR_COUNT.swap(0, Ordering::Relaxed);
    warn!(
        "simulate_undo not supported on this platform ({} chars)",
        char_count
    );
}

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

#[cfg(target_os = "macos")]
mod macos_shortcut {
    use super::*;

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
            ("Cmd", 0x37),
            ("Command", 0x37),
            ("Ctrl", 0x3B),
            ("Control", 0x3B),
            ("Alt", 0x3A),
            ("Option", 0x3A),
            ("Shift", 0x38),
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

    if let Some(keycode) = final_keycode {
        match CGEvent::new_keyboard_event(source, keycode, true) {
            Ok(event) => {
                if flags != 0 {
                    event.set_flags(CGEventFlags::from_bits_truncate(flags));
                }
                event.post(CGEventTapLocation::HID);
                info!("macOS shortcut key_down: keycode={}, flags=0x{:x}", keycode, flags);
            }
            Err(e) => {
                error!("Failed to create key_down CGEvent: {:?}", e);
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn shortcut_key_down(_keys: &[u16]) {}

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

    let final_keycode = macos_shortcut::get_final_keycode(keys);

    if let Some(keycode) = final_keycode {
        match CGEvent::new_keyboard_event(source, keycode, false) {
            Ok(event) => {
                event.set_flags(CGEventFlags::from_bits_truncate(0));
                event.post(CGEventTapLocation::HID);
                info!("macOS shortcut key_up: keycode={}", keycode);
            }
            Err(e) => {
                error!("Failed to create key_up CGEvent: {:?}", e);
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn shortcut_key_up(_keys: &[u16]) {}
