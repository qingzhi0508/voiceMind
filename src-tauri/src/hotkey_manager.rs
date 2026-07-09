//! Global hotkey manager for the local-microphone recognition feature.
//!
//! Two backends:
//! - **Combos** (e.g. "左 Ctrl+Shift+V"): registered via
//!   `tauri-plugin-global-shortcut`, which supports press/release states for
//!   push-to-talk.
//! - **Single keys** (e.g. "右 Alt", "F1"): registered via a low-level backend
//!   because the accelerator plugin can't reliably capture a lone modifier or
//!   express hold-to-talk for one key. On Windows we use `RegisterHotKey` +
//!   `GetMessageW`; on macOS we use `NSEvent addGlobalMonitorForEvents`.
//!
//! On activation the manager emits Tauri events `hotkey-press` and
//! `hotkey-release`. The frontend state machine (app.js) consumes these to
//! start/stop local recognition. Keeping recognition out of the hook thread is
//! critical (hooks must return quickly).

use std::sync::Arc;
use tauri::{AppHandle, Emitter};
use tracing::{error, info, warn};

use crate::injection::{is_modifiers_only_combo, is_single_modifier_shortcut, to_accelerator};

/// Frontend event names.
pub const EVT_PRESS: &str = "hotkey-press";
pub const EVT_RELEASE: &str = "hotkey-release";

/// The mode governing how the hotkey behaves: PTT (hold) or toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyMode {
    PushToTalk,
    Toggle,
}

impl HotkeyMode {
    pub fn from_str(s: &str) -> Self {
        if s.eq_ignore_ascii_case("toggle") {
            HotkeyMode::Toggle
        } else {
            HotkeyMode::PushToTalk
        }
    }
}

/// Owns the global-shortcut plugin handle and the optional low-level single-key
/// thread. Re-registered whenever the user changes the hotkey.
pub struct HotkeyManager {
    app: AppHandle,
    /// Join handle for the Windows RegisterHotKey message-loop thread (or the
    /// macOS NSEvent monitor thread). None when no single-key is registered.
    single_key_thread: Option<std::thread::JoinHandle<()>>,
    /// Windows thread id of the single-key message loop (for posting WM_QUIT
    /// during teardown). 0 when no single-key thread is active.
    single_key_thread_id: u32,
    /// Token used to stop the single-key thread.
    stop_flag: Arc<std::sync::atomic::AtomicBool>,
}

impl HotkeyManager {
    pub fn new(app: AppHandle) -> Self {
        Self {
            app,
            single_key_thread: None,
            single_key_thread_id: 0,
            stop_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Reconfigure the global hotkey. Pass an empty `hotkey` to disable.
    pub fn reconfigure(&mut self, hotkey: &str, mode: HotkeyMode) -> Result<(), String> {
        // Always tear down any prior registration first.
        self.unregister_all();

        if hotkey.trim().is_empty() {
            info!("[Hotkey] Disabled (empty hotkey)");
            return Ok(());
        }

        if is_modifiers_only_combo(hotkey)
            || is_single_modifier_shortcut(hotkey)
            || is_single_non_modifier_key(hotkey)
        {
            self.register_single_key(hotkey, mode)?;
        } else {
            self.register_combo(hotkey, mode)?;
        }
        info!("[Hotkey] Registered '{}' (mode={:?})", hotkey, mode);
        Ok(())
    }

    /// Unregister everything (combo + single key). Called on reconfigure and
    /// on app shutdown.
    pub fn unregister_all(&mut self) {
        // Stop single-key thread.
        self.stop_flag
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // Wake the Windows message loop so GetMessageW returns; otherwise the
        // thread would block until the next hotkey press (which won't come).
        #[cfg(windows)]
        {
            use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
            if self.single_key_thread_id != 0 {
                unsafe {
                    let _ = PostThreadMessageW(
                        self.single_key_thread_id,
                        WM_QUIT,
                        windows::Win32::Foundation::WPARAM(0),
                        windows::Win32::Foundation::LPARAM(0),
                    );
                }
            }
        }
        if let Some(handle) = self.single_key_thread.take() {
            // Detach: the stop flag + WM_QUIT wakes the loop so it exits soon.
            let _ = handle;
        }
        self.single_key_thread_id = 0;
        // Re-arm a fresh stop flag for the next registration.
        self.stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));

        // Unregister any combos via the plugin. We unregister all known
        // accelerators; the plugin's unregister_all is simplest.
        use tauri_plugin_global_shortcut::GlobalShortcutExt;
        if let Err(e) = self.app.global_shortcut().unregister_all() {
            warn!("[Hotkey] unregister_all error: {}", e);
        }
    }

    // -- Combo (accelerator) backend ---------------------------------------

    fn register_combo(&self, hotkey: &str, mode: HotkeyMode) -> Result<(), String> {
        let accelerator = to_accelerator(hotkey)
            .ok_or_else(|| format!("Cannot translate hotkey to accelerator: {}", hotkey))?;

        use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
        let app = self.app.clone();
        let mode_val = mode;

        // on_shortcut fires on both press and release in v2; we disambiguate
        // via ShortcutState. For toggle mode we only act on press.
        self.app
            .global_shortcut()
            .on_shortcut(accelerator.as_str(), move |_app, _shortcut, event| {
                let pressed = event.state == ShortcutState::Pressed;
                match mode_val {
                    HotkeyMode::PushToTalk => {
                        let evt = if pressed { EVT_PRESS } else { EVT_RELEASE };
                        if let Err(e) = app.emit(evt, ()) {
                            warn!("[Hotkey] emit {} error: {}", evt, e);
                        }
                    }
                    HotkeyMode::Toggle => {
                        if pressed {
                            if let Err(e) = app.emit(EVT_PRESS, ()) {
                                warn!("[Hotkey] emit {} error: {}", EVT_PRESS, e);
                            }
                        }
                        // ignore release in toggle mode
                    }
                }
            })
            .map_err(|e| format!("Failed to register accelerator '{}': {}", accelerator, e))
    }

    // -- Single-key backend ------------------------------------------------

    fn register_single_key(&mut self, hotkey: &str, mode: HotkeyMode) -> Result<(), String> {
        let stop = self.stop_flag.clone();
        let app = self.app.clone();
        let hk = hotkey.to_string();

        let (handle, tid) = register_single_key_thread(hk, mode, app, stop)?;
        self.single_key_thread = Some(handle);
        self.single_key_thread_id = tid;
        Ok(())
    }
}

impl Drop for HotkeyManager {
    fn drop(&mut self) {
        self.unregister_all();
    }
}

/// Whether the shortcut is a single non-modifier key (e.g. "F1", "V", "Space").
fn is_single_non_modifier_key(shortcut: &str) -> bool {
    let parts: Vec<&str> = shortcut.split('+').map(|s| s.trim()).collect();
    if parts.len() != 1 {
        return false;
    }
    !is_single_modifier_shortcut(shortcut)
}

// ── Platform single-key thread ─────────────────────────────────────────────

#[cfg(windows)]
fn register_single_key_thread(
    hotkey: String,
    mode: HotkeyMode,
    app: AppHandle,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> Result<(std::thread::JoinHandle<()>, u32), String> {
    use std::sync::mpsc;
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT, MSG,
    };

    let keys = crate::injection::parse_shortcut(&hotkey)?;
    if keys.is_empty() {
        return Err("Shortcut has no keys".to_string());
    }

    // Separate modifier VKs from regular VKs.
    let (mods_flags, reg_vk, release_vk) = build_register_hotkey_params(&keys)?;
    let reg_vk_u32 = reg_vk as u32;

    let (tid_tx, tid_rx) = mpsc::channel::<u32>();

    let handle = std::thread::Builder::new()
        .name("hotkey-single-key".into())
        .spawn(move || {
            unsafe {
                let thread_id = windows::Win32::System::Threading::GetCurrentThreadId();
                let _ = tid_tx.send(thread_id);
                let hotkey_id: i32 = 0xB001;
                let result = RegisterHotKey(None, hotkey_id, mods_flags, reg_vk_u32);
                if result.is_err() {
                    error!(
                        "[Hotkey] RegisterHotKey failed for vk=0x{:02X} mods={:?}: {}",
                        reg_vk_u32, mods_flags, result.unwrap_err()
                    );
                    return;
                }
                info!(
                    "[Hotkey] RegisterHotKey ok: vk=0x{:02X} mods={:?}",
                    reg_vk_u32, mods_flags
                );

                let mut msg: MSG = std::mem::zeroed();
                loop {
                    if stop.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                    let r = GetMessageW(&mut msg, None, 0, 0).0;
                    if r == 0 {
                        break;
                    }
                    if r == -1 {
                        error!("[Hotkey] GetMessageW error");
                        break;
                    }
                    if msg.message == WM_HOTKEY {
                        match mode {
                            HotkeyMode::Toggle => {
                                let _ = app.emit(EVT_PRESS, ());
                            }
                            HotkeyMode::PushToTalk => {
                                let _ = app.emit(EVT_PRESS, ());
                                wait_for_release(release_vk, &stop);
                                let _ = app.emit(EVT_RELEASE, ());
                            }
                        }
                    }
                }
                let _ = UnregisterHotKey(None, hotkey_id);
                let _ = PostThreadMessageW(
                    thread_id,
                    WM_QUIT,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
                info!("[Hotkey] single-key thread exiting");
            }
        })
        .map_err(|e| format!("Failed to spawn hotkey thread: {}", e))?;

    let tid = tid_rx
        .recv_timeout(std::time::Duration::from_millis(500))
        .unwrap_or(0);
    Ok((handle, tid))
}

#[cfg(windows)]
fn wait_for_release(vk: u16, stop: &Arc<std::sync::atomic::AtomicBool>) {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    // Give a small grace so the same press that triggered us isn't seen as
    // already-released.
    std::thread::sleep(std::time::Duration::from_millis(120));
    while !stop.load(std::sync::atomic::Ordering::SeqCst) {
        let down = unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 };
        if !down {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

/// Build RegisterHotKey parameters from a list of VKs. Handles:
/// - Single modifier (e.g. [VK_RMENU]) -> MOD_ALT, vk=0
/// - Multi-modifier combo (e.g. [VK_RCONTROL, VK_RMENU]) -> MOD_CONTROL|MOD_ALT, vk=0
/// - Modifier+key combo (e.g. [VK_LCONTROL, VK_A]) -> MOD_CONTROL, vk=VK_A
/// Returns (mod_flags, reg_vk, release_poll_vk).
#[cfg(windows)]
fn build_register_hotkey_params(
    keys: &[u16],
) -> Result<(windows::Win32::UI::Input::KeyboardAndMouse::HOT_KEY_MODIFIERS, u16, u16), String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;

    let mut mod_flags: u32 = MOD_NOREPEAT.0;
    let mut main_vk: u16 = 0;
    let mut last_vk: u16 = *keys.last().unwrap_or(&0);

    for &vk in keys {
        match vk {
            v if v == VK_LCONTROL.0 || v == VK_RCONTROL.0 => {
                mod_flags |= MOD_CONTROL.0;
            }
            v if v == VK_LMENU.0 || v == VK_RMENU.0 => {
                mod_flags |= MOD_ALT.0;
            }
            v if v == VK_LSHIFT.0 || v == VK_RSHIFT.0 => {
                mod_flags |= MOD_SHIFT.0;
            }
            v if v == VK_LWIN.0 || v == VK_RWIN.0 => {
                mod_flags |= MOD_WIN.0;
            }
            _ => {
                main_vk = vk;
            }
        }
    }

    Ok((HOT_KEY_MODIFIERS(mod_flags), main_vk, last_vk))
}

// ── macOS single-key (NSEvent global monitor) ──────────────────────────────

#[cfg(target_os = "macos")]
fn register_single_key_thread(
    hotkey: String,
    mode: HotkeyMode,
    app: AppHandle,
    stop: Arc<std::sync::atomic::AtomicBool>,
) -> Result<(std::thread::JoinHandle<()>, u32), String> {
    let keys = crate::injection::parse_shortcut(&hotkey)?;
    let target_kc = *keys
        .last()
        .ok_or_else(|| "Single-key shortcut has no key".to_string())?;
    let is_mod = crate::injection::is_modifier_keycode(target_kc);

    let app_for_block = app.clone();

    let handle = std::thread::Builder::new()
        .name("hotkey-single-key".into())
        .spawn(move || {
            // macOS: poll CGEventSource modifier flags for modifier-key
            // shortcuts (no Accessibility permission needed). Non-modifier
            // single keys fall back to false (combos are preferred for those).
            let mut was_down = false;
            // Grace period so the registration click isn't captured.
            std::thread::sleep(std::time::Duration::from_millis(300));
            loop {
                if stop.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let down = macos_key_down(target_kc, is_mod);
                if down && !was_down {
                    let _ = app_for_block.emit(EVT_PRESS, ());
                } else if !down && was_down && mode == HotkeyMode::PushToTalk {
                    let _ = app_for_block.emit(EVT_RELEASE, ());
                }
                was_down = down;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
        })
        .map_err(|e| format!("Failed to spawn hotkey thread: {}", e))?;
    Ok((handle, 0))
}

#[cfg(target_os = "macos")]
fn macos_key_down(target_kc: u16, is_mod: bool) -> bool {
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    if is_mod {
        let state = CGEventSource::new(CGEventSourceStateID::CombinedSessionState);
        if let Ok(src) = state {
            let flags = src.flags();
            // Map target keycode to its flag bit.
            let mask: u64 = match target_kc {
                0x37 | 0x36 => 0x00100000, // Cmd
                0x3B | 0x3E => 0x00040000, // Ctrl
                0x3A | 0x3D => 0x00080000, // Option
                0x38 | 0x3C => 0x00020000, // Shift
                0x3F => 0x00800000,        // Fn
                _ => 0,
            };
            return (flags & mask) != 0;
        }
    }
    // Non-modifier single keys are not polled here; combos handle those.
    false
}

// ── Unsupported platform stub ──────────────────────────────────────────────

#[cfg(not(any(windows, target_os = "macos")))]
fn register_single_key_thread(
    _hotkey: String,
    _mode: HotkeyMode,
    _app: AppHandle,
    _stop: Arc<std::sync::atomic::AtomicBool>,
) -> Result<(std::thread::JoinHandle<()>, u32), String> {
    Err("Global hotkeys are not supported on this platform".to_string())
}
