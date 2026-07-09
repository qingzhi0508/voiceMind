#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod asr;
mod bonjour;
mod commands;
mod events;
mod injection;
mod local_mic;
mod hotkey_manager;
mod network;
mod overlay;
mod pairing;
mod platform;
pub mod qwen3_onnx;
pub mod sensevoice;
pub mod engine_usage;
mod qwen_asr;
mod settings;
#[cfg(windows)]
mod shortcut_recorder;
#[cfg(not(windows))]
mod shortcut_recorder_macos;
mod speech;
mod stats;
mod vad;
mod virtual_mic;

#[cfg(target_os = "macos")]
mod shm_ring;

mod ble;

use std::sync::Arc;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use tokio::sync::Mutex;
use tracing::{error, info, warn};
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

fn get_hostname() -> String {
    hostname::get()
        .map(|h| h.to_string_lossy().to_string())
        .unwrap_or_else(|_| "Unknown".to_string())
}

pub struct AppState {
    pub pairing_manager: Arc<Mutex<pairing::PairingManager>>,
    pub connection_manager: Arc<Mutex<network::ConnectionManager>>,
    pub history_store: Arc<Mutex<speech::HistoryStore>>,
    pub settings_store: Arc<Mutex<settings::SettingsStore>>,
    pub bonjour_service: Arc<Mutex<Option<bonjour::BonjourService>>>,
    pub asr_provider: Arc<Mutex<Option<asr::VolcengineProvider>>>,
    pub inbound_data_records:
        Arc<Mutex<std::collections::VecDeque<crate::commands::InboundDataRecord>>>,
    pub qwen3_onnx_engine: Arc<std::sync::Mutex<Option<qwen3_onnx::engine::Qwen3AsrEngine>>>,
    pub onnx_loading: Arc<std::sync::atomic::AtomicBool>,
    pub sensevoice_engine: Arc<std::sync::Mutex<Option<sensevoice::SenseVoiceEngine>>>,
    pub engine_usage: Arc<engine_usage::EngineUsageState>,
    pub ble_manager: Arc<ble::BleManager>,
}

/// Ensure Windows Firewall has an inbound rule allowing TCP connections to this app.
/// This is critical for iOS devices to connect during pairing. Without it, the packaged
/// release build silently fails because Windows blocks incoming connections to new binaries.
#[cfg(windows)]
fn ensure_firewall_rule(port: u16) {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x08000000;
    const RULE_NAME: &str = "VoiceMind";

    // Step 1: Check if rule already exists
    let check = Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &format!("name={}", RULE_NAME),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    if let Ok(output) = check {
        let stdout = String::from_utf8_lossy(&output.stdout).to_lowercase();
        // "no rules" or empty output means rule doesn't exist
        if stdout.contains("voicemind") && !stdout.contains("no rules") {
            info!("Firewall rule '{}' already exists", RULE_NAME);
            return;
        }
    }

    info!("Firewall rule '{}' not found, adding...", RULE_NAME);

    let exe_path = match std::env::current_exe() {
        Ok(p) => p.to_string_lossy().to_string(),
        Err(e) => {
            warn!("Cannot determine exe path for firewall rule: {}", e);
            return;
        }
    };

    // Step 2: Try direct add (works if running as admin)
    let result = Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={}", RULE_NAME),
            "dir=in",
            "action=allow",
            "enable=yes",
            &format!("program={}", exe_path),
            "protocol=tcp",
            &format!("localport={}", port),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    if let Ok(ref output) = result {
        if output.status.success() {
            info!("Firewall rule '{}' added successfully", RULE_NAME);
            return;
        }
        // If direct add failed (likely access denied), try elevated
        let stderr = String::from_utf8_lossy(&output.stderr);
        warn!("Direct firewall add failed: {}", stderr);
    }

    // Step 3: Elevated add via PowerShell (triggers UAC prompt once)
    if let Ok(temp) = std::env::var("TEMP") {
        let script_path = std::path::Path::new(&temp).join("voicemind_firewall.cmd");
        let script = format!(
            "@echo off\r\nnetsh advfirewall firewall add rule name=VoiceMind dir=in action=allow enable=yes program=\"{}\" protocol=tcp localport={}\r\ndel \"%~f0\"",
            exe_path, port
        );

        if std::fs::write(&script_path, &script).is_ok() {
            let script_str = script_path.to_string_lossy().to_string();
            let ps_cmd = format!("Start-Process -FilePath '{}' -Verb RunAs -Wait", script_str);
            let _ = Command::new("powershell")
                .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            info!("Elevated firewall rule add initiated (UAC prompt may appear)");
        }
    }
}

#[cfg(not(windows))]
fn ensure_firewall_rule(_port: u16) {
    // macOS doesn't need explicit firewall rules for local TCP
}

fn setup_logging() {
    let log_dir = dirs::data_local_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("VoiceMind")
        .join("logs");

    // Try to create log directory, but don't fail if it doesn't work
    if let Err(e) = std::fs::create_dir_all(&log_dir) {
        eprintln!("Warning: Could not create log directory: {}", e);
    }

    let file_appender = RollingFileAppender::new(Rotation::DAILY, &log_dir, "voicemind.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    // Use stdout for console output + file for persistent logs
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stdout) // Console output
                .with_ansi(true),
        )
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(non_blocking) // File output
                .with_ansi(false),
        )
        .with(tracing_subscriber::EnvFilter::new("info"))
        .init();

    // Keep guard alive for the lifetime of the program
    Box::leak(Box::new(guard));
}

/// Windows-only: seed the bundled SenseVoice model from the read-only install
/// dir into the writable models dir on first launch, so the engine works with
/// zero download. Runs once (guarded by `sensevoice_seeded` in Settings).
#[cfg(windows)]
fn seed_bundled_sensevoice(
    app: &tauri::AppHandle,
    settings_store: &Arc<Mutex<settings::SettingsStore>>,
) {
    use tauri::path::BaseDirectory;
    // settings_store is a tokio Mutex; setup() is sync, so bridge via block_on.
    tauri::async_runtime::block_on(async move {
        {
            let store = settings_store.lock().await;
            if store.get().sensevoice_seeded {
                return;
            }
        }
        let target_dir = settings::models_dir().join("sensevoice-small");
        let files = ["model.int8.onnx", "tokens.txt"];
        let already_present = files.iter().all(|f| target_dir.join(f).exists());
        if !already_present {
            let bundle_dir = match app.path().resolve("bin/sensevoice-small", BaseDirectory::Resource) {
                Ok(p) => p,
                Err(e) => {
                    warn!("sensevoice seed: resolve bundle dir failed: {}", e);
                    return;
                }
            };
            if !bundle_dir.exists() {
                warn!("sensevoice seed: bundle not present (dev build) — skipping copy");
            } else if let Err(e) = std::fs::create_dir_all(&target_dir) {
                warn!("sensevoice seed: create_dir_all failed: {}", e);
                return;
            } else {
                for f in files {
                    let src = bundle_dir.join(f);
                    if src.exists() {
                        if let Err(e) = std::fs::copy(&src, target_dir.join(f)) {
                            warn!("sensevoice seed: copy {} failed: {}", f, e);
                            return; // leave unseeded; retry next launch
                        }
                    }
                }
                info!("sensevoice seed: copied bundled model to {:?}", target_dir);
            }
        }
        // Mark seeded (present, copied, or bundle-absent in dev) so we don't retry.
        let mut store = settings_store.lock().await;
        let mut cfg = store.get();
        cfg.sensevoice_seeded = true;
        let _ = store.update(cfg);
        let _ = store.save();
    });
}

fn main() {
    setup_logging();

    info!("VoiceMind starting on {}...", std::env::consts::OS);

    // Wait a bit for system to be ready
    std::thread::sleep(std::time::Duration::from_millis(500));

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .setup(|app| {
            info!("Setting up VoiceMind...");

            // Run as an accessory (agent) app on macOS: removes the Dock icon +
            // app menu bar so the overlay window can render above native
            // fullscreen apps (a Regular app's windows cannot, on macOS 27).
            // Main window is still reachable via the tray menu. See overlay.rs.
            overlay::set_app_accessory_policy();

            // Clear any modifier keys a previous (possibly crashed) run may
            // have left "stuck down" — otherwise the whole system's keyboard
            // input would arrive corrupted (e.g. every key combined with a
            // phantom Ctrl/Alt). Harmless no-op if nothing is stuck.
            injection::reset_keyboard_state();

            // Create temporary settings for initialization
            let init_settings = settings::SettingsStore::new().get();
            let hostname = get_hostname();
            let data_dir = settings::read_data_dir_from_disk();

            let state = AppState {
                pairing_manager: Arc::new(Mutex::new(pairing::PairingManager::new(&data_dir))),
                connection_manager: Arc::new(Mutex::new(network::ConnectionManager::new())),
                history_store: Arc::new(Mutex::new(speech::HistoryStore::new(&data_dir))),
                settings_store: Arc::new(Mutex::new(settings::SettingsStore::new())),
                bonjour_service: Arc::new(Mutex::new(None)),
                asr_provider: Arc::new(Mutex::new(None)),
                inbound_data_records: Arc::new(Mutex::new(std::collections::VecDeque::new())),
                qwen3_onnx_engine: Arc::new(std::sync::Mutex::new(None)),
                onnx_loading: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                sensevoice_engine: Arc::new(std::sync::Mutex::new(None)),
                engine_usage: Arc::new(engine_usage::EngineUsageState::new()),
                ble_manager: Arc::new(ble::BleManager::new()),
            };

            // Manage state first before accessing it
            app.manage(state);

            // Manage the local-mic capture session holder (lives for the app's
            // lifetime; holds the active capture between hotkey press/release).
            app.manage(commands::LocalMicSession::new());

            // Manage the global hotkey manager.
            app.manage(std::sync::Mutex::new(hotkey_manager::HotkeyManager::new(
                app.handle().clone(),
            )));

            let overlay_window =
                WebviewWindowBuilder::new(app, "overlay", WebviewUrl::App("overlay.html".into()))
                    .title("语麦")
                    .visible(false)
                    .transparent(true)
                    .decorations(false)
                    .resizable(false)
                    .skip_taskbar(true)
                    .always_on_top(true)
                    .shadow(false)
                    .focused(false)
                    .inner_size(672.0, 84.0)
                    .build()?;
            let _ = overlay_window.set_ignore_cursor_events(true);
            overlay::apply_native_overlay_style(&overlay_window);

            // Set app handle for connection manager and start WebSocket server
            let conn_mgr = app.state::<AppState>().connection_manager.clone();
            let pairing_mgr = app.state::<AppState>().pairing_manager.clone();
            let history_store = app.state::<AppState>().history_store.clone();
            let asr_provider = app.state::<AppState>().asr_provider.clone();
            let settings_store = app.state::<AppState>().settings_store.clone();

            // Windows: seed the bundled SenseVoice model into the writable models
            // dir on first launch (zero-download out-of-box engine). No-op after.
            #[cfg(windows)]
            seed_bundled_sensevoice(app.handle(), &settings_store);

            let onnx_engine = app.state::<AppState>().qwen3_onnx_engine.clone();
            let onnx_loading = app.state::<AppState>().onnx_loading.clone();
            let sensevoice_engine = app.state::<AppState>().sensevoice_engine.clone();
            let engine_usage = app.state::<AppState>().engine_usage.clone();
            let app_handle = app.handle().clone();
            let server_port = init_settings.server_port;
            let auto_start_ble = init_settings.ble_active;
            let ble_mgr = app.state::<AppState>().ble_manager.clone();
            let ble_pairing_mgr = app.state::<AppState>().pairing_manager.clone();
            let ble_conn_mgr = app.state::<AppState>().connection_manager.clone();
            let ble_settings_store = app.state::<AppState>().settings_store.clone();
            let ble_app_handle = app.handle().clone();

            tauri::async_runtime::spawn(async move {
                // Set app handle first
                {
                    let conn_guard = conn_mgr.lock().await;
                    conn_guard.set_app_handle(app_handle);
                }

                // Set ONNX engine reference
                {
                    let mut conn_mgr_guard = conn_mgr.lock().await;
                    conn_mgr_guard.set_onnx_engine(onnx_engine);
                    conn_mgr_guard.set_onnx_loading(onnx_loading);
                    conn_mgr_guard.set_sensevoice_engine(sensevoice_engine);
                    conn_mgr_guard.set_engine_usage(engine_usage);
                }

                // Start WebSocket server
                let mut conn_mgr_guard = conn_mgr.lock().await;
                match conn_mgr_guard
                    .start_server(
                        server_port,
                        pairing_mgr,
                        history_store.clone(),
                        asr_provider,
                        settings_store,
                    )
                    .await
                {
                    Ok(_) => {
                        info!("WebSocket server started on port {}", server_port);
                        // Ensure Windows Firewall allows incoming connections
                        ensure_firewall_rule(server_port);
                    }
                    Err(e) => {
                        error!("Failed to start WebSocket server: {}", e);
                    }
                }

                if auto_start_ble {
                    ble_mgr.set_app_handle(ble_app_handle);
                    ble_mgr.set_pairing_manager(ble_pairing_mgr);
                    ble_mgr.set_connection_manager(ble_conn_mgr);
                    ble_mgr.set_settings_store(ble_settings_store);
                    match ble_mgr.start().await {
                        Ok(_) => info!("BLE auto-started from saved setting"),
                        Err(e) => error!("Failed to auto-start BLE: {}", e),
                    }
                }
            });

            // Initialize Bonjour service if enabled
            if init_settings.bonjour.enabled {
                let hostname = hostname.clone();
                let port = init_settings.server_port;
                let bonjour_service_arc = app.state::<AppState>().bonjour_service.clone();
                tauri::async_runtime::spawn(async move {
                    let mut service = bonjour::BonjourService::new(&hostname, port);
                    if let Err(e) = service.start().await {
                        error!("Failed to start Bonjour: {}", e);
                    } else {
                        info!("Bonjour service started on port {}", port);
                        let mut bonjour = bonjour_service_arc.lock().await;
                        *bonjour = Some(service);
                    }
                });
            }

            // Initialize ASR provider if configured (新版单 API Key 或 旧版 Access Token 任一存在)
            if !init_settings.asr.access_key.is_empty() || !init_settings.asr.api_key.is_empty() {
                let provider = asr::VolcengineProvider::new(asr::VolcengineConfig {
                    app_id: init_settings.asr.app_id.clone(),
                    access_key: init_settings.asr.access_key.clone(),
                    resource_id: init_settings.asr.resource_id.clone(),
                    language: init_settings.asr.asr_language.clone(),
                    auth_mode: init_settings.asr.auth_mode.clone(),
                    api_key: init_settings.asr.api_key.clone(),
                });
                let asr_provider_arc = app.state::<AppState>().asr_provider.clone();
                tauri::async_runtime::spawn(async move {
                    let mut asr = asr_provider_arc.lock().await;
                    *asr = Some(provider);
                });
                info!("ASR provider initialized");
            }

            // Setup system tray (locale-aware labels)
            let is_zh = sys_locale::get_locale()
                .map(|l| l.to_lowercase().starts_with("zh"))
                .unwrap_or(false);

            let quit_text = if is_zh { "退出语麦" } else { "Quit VoiceMind" };
            let show_text = if is_zh { "显示窗口" } else { "Show Window" };
            let pair_text = if is_zh { "开始配对" } else { "Start Pairing" };
            let tooltip_text = if is_zh { "语麦 - iPhone 无线麦克风" } else { "VoiceMind - iPhone as Microphone" };

            let quit_item = MenuItem::with_id(app, "quit", quit_text, true, None::<&str>)?;
            let show_item = MenuItem::with_id(app, "show", show_text, true, None::<&str>)?;
            let pair_item = MenuItem::with_id(app, "pair", pair_text, true, None::<&str>)?;

            let menu = Menu::with_items(app, &[&show_item, &pair_item, &quit_item])?;

            let tray_img = image::load_from_memory(include_bytes!("../icons/32x32.png"))
                .expect("Failed to load tray icon image");
            let rgba = tray_img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let icon = tauri::image::Image::new_owned(rgba.into_raw(), w, h);
            let _tray = TrayIconBuilder::new()
                .icon(icon)
                .menu(&menu)
                .tooltip(tooltip_text)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "quit" => {
                        info!("Quit requested from tray");
                        app.exit(0);
                    }
                    "show" => {
                        if let Some(window) = app.get_webview_window("main") {
                            window.show().ok();
                            window.set_focus().ok();
                        }
                    }
                    "pair" => {
                        if let Some(window) = app.get_webview_window("main") {
                            window.show().ok();
                            window.set_focus().ok();
                            window.emit("start-pairing", ()).ok();
                        }
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(window) = app.get_webview_window("main") {
                            window.show().ok();
                            window.set_focus().ok();
                        }
                    }
                })
                .build(app)?;

            info!("VoiceMind setup complete");

            // Show main window immediately
            info!("Attempting to get main window...");
            if let Some(window) = app.get_webview_window("main") {
                info!("Main window found, attempting to show...");
                match window.show() {
                    Ok(_) => info!("Main window shown successfully"),
                    Err(e) => error!("Failed to show main window: {}", e),
                }
                info!("Attempting to set focus...");
                match window.set_focus() {
                    Ok(_) => info!("Main window focused successfully"),
                    Err(e) => error!("Failed to set focus: {}", e),
                }
                info!("Attempting to set title...");
                match window.set_title("") {
                    Ok(_) => info!("Main window title set successfully"),
                    Err(e) => error!("Failed to set title: {}", e),
                }
                #[cfg(windows)]
                {
                    if let Err(e) = window.set_decorations(false) {
                        error!("Failed to disable main window decorations: {}", e);
                    }
                    if let Err(e) = window.set_shadow(true) {
                        error!("Failed to enable main window shadow: {}", e);
                    }
                }
                info!("Attempting to set size...");
                match window.set_size(tauri::Size::Logical(tauri::LogicalSize {
                    width: 1100.0,
                    height: 750.0,
                })) {
                    Ok(_) => info!("Main window size set successfully"),
                    Err(e) => error!("Failed to set size: {}", e),
                }
                info!("Attempting to center window...");
                match window.center() {
                    Ok(_) => info!("Main window centered successfully"),
                    Err(e) => error!("Failed to center window: {}", e),
                }
                info!("Main window settings updated");
            } else {
                error!("Main window not found");
            }

            // Log WebView2 status
            info!("WebView2 runtime status: Checking...");
            let webview2_status = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS")
                .unwrap_or_else(|_| "Not set".to_string());
            info!("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: {}", webview2_status);

            // Idle-engine reaper: every 60s unload heavy local engines that have
            // been unused for >= 60s with no active recording session. Frees hundreds
            // of MB when the user idles on a different engine or stops recording.
            // reap_engine guards on active_sessions, so a live session is never torn
            // down; a reaped engine is auto-reloaded on next use (load commands /
            // ensure_*_loaded in history re-recognition).
            let reaper_sv_engine = app.state::<AppState>().sensevoice_engine.clone();
            let reaper_onnx_engine = app.state::<AppState>().qwen3_onnx_engine.clone();
            let reaper_usage = app.state::<AppState>().engine_usage.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(crate::engine_usage::IDLE_THRESHOLD).await;
                    let sv_engine = reaper_sv_engine.clone();
                    let onnx_engine = reaper_onnx_engine.clone();
                    let usage = reaper_usage.clone();
                    // reap_engine locks each engine's Mutex only briefly and never
                    // alongside last_used, so it can't deadlock with transcription.
                    let _ = tokio::task::spawn_blocking(move || {
                        crate::engine_usage::reap_engine(
                            &sv_engine,
                            &usage.sensevoice_last_used,
                            &usage.sensevoice_active_sessions,
                            crate::engine_usage::IDLE_THRESHOLD,
                            "SenseVoice",
                        );
                        crate::engine_usage::reap_engine(
                            &onnx_engine,
                            &usage.qwen3_onnx_last_used,
                            &usage.qwen3_onnx_active_sessions,
                            crate::engine_usage::IDLE_THRESHOLD,
                            "Qwen3 ONNX",
                        );
                    })
                    .await;
                }
            });

            // Initialize the global recording hotkey from saved settings.
            let hk_app = app.handle().clone();
            let hk_settings = app.state::<AppState>().settings_store.clone();
            tauri::async_runtime::spawn(async move {
                let (hotkey, mode, enabled) = {
                    let store = hk_settings.lock().await;
                    let s = store.get();
                    (s.local_mic_hotkey, s.local_mic_hotkey_mode, s.local_mic_enabled)
                };
                if !enabled || hotkey.trim().is_empty() {
                    info!("[Hotkey] Disabled on startup (enabled={} hotkey={:?})", enabled, hotkey);
                    return;
                }
                if let Some(mgr) = hk_app.try_state::<std::sync::Mutex<hotkey_manager::HotkeyManager>>() {
                    let mode_val = hotkey_manager::HotkeyMode::from_str(&mode);
                    if let Ok(mut guard) = mgr.lock() {
                        if let Err(e) = guard.reconfigure(&hotkey, mode_val) {
                            error!("[Hotkey] startup reconfigure failed: {}", e);
                        }
                    }
                }
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                // Hide window instead of closing
                window.hide().ok();
                api.prevent_close();
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_pairing_qr_code,
            commands::start_pairing,
            commands::stop_pairing,
            commands::get_pairing_status,
            commands::confirm_pairing,
            commands::get_paired_devices,
            commands::remove_paired_device,
            commands::get_connection_status,
            commands::get_history,
            commands::get_usage_stats,
            commands::clear_history,
            commands::delete_history_item,
            commands::update_history_text,
            commands::recognize_history_third_party,
            commands::get_history_audio_data_url,
            commands::open_file_location,
            commands::recognize_history_audio,
            commands::get_settings,
            commands::save_settings,
            commands::get_server_port,
            commands::set_server_port,
            commands::get_asr_config,
            commands::save_asr_config,
            commands::start_listening,
            commands::stop_listening,
            commands::get_listening_status,
            commands::get_accessibility_status,
            commands::open_accessibility_settings,
            commands::get_inbound_data_records,
            commands::clear_inbound_data_records,
            commands::set_history_retention,
            commands::start_service,
            commands::stop_service,
            commands::get_service_status,
            commands::check_local_asr,
            commands::test_asr_connection,
            commands::get_version,
            commands::get_announcement,
            commands::get_app_debug_paths,
            commands::get_data_dir,
            commands::set_data_dir,
            commands::show_overlay_window,
            commands::hide_overlay_window,
            commands::sync_overlay_window,
            commands::resize_overlay,
            commands::check_qwen3_asr,
            commands::get_qwen3_models,
            commands::download_qwen3_model,
            commands::delete_qwen3_model,
            commands::save_qwen3_asr_config,
            commands::download_qwen3_binary,
            commands::check_qwen3_onnx_model,
            commands::download_qwen3_onnx_model,
            commands::load_qwen3_onnx_engine,
            commands::unload_qwen3_onnx_engine,
            commands::get_qwen3_onnx_status,
            commands::load_sensevoice_engine,
            commands::unload_sensevoice_engine,
            commands::get_sensevoice_status,
            commands::check_sensevoice_model,
            commands::download_sensevoice_model,
            commands::delete_sensevoice_model,
            commands::start_virtual_mic,
            commands::stop_virtual_mic,
            commands::get_virtual_mic_status,
            commands::list_audio_devices,
            commands::get_third_party_settings,
            commands::check_third_party_virtual_audio_driver,
            commands::install_voicemind_mic_driver,
            commands::uninstall_voicemind_mic_driver,
            commands::save_third_party_settings,
            commands::get_third_party_profiles,
            commands::save_third_party_profile,
            commands::delete_third_party_profile,
            commands::set_active_third_party_profile,
            commands::ble_start,
            commands::ble_stop,
            commands::ble_status,
            commands::set_hotkey,
            commands::set_hotkey_enabled,
            commands::set_local_mic_device,
            commands::list_audio_input_devices,
            commands::start_local_recognition,
            commands::stop_local_recognition,
            #[cfg(windows)]
            shortcut_recorder::start_shortcut_recording,
            #[cfg(windows)]
            shortcut_recorder::stop_shortcut_recording,
            #[cfg(windows)]
            shortcut_recorder::poll_recorded_shortcut,
            #[cfg(not(windows))]
            shortcut_recorder_macos::start_shortcut_recording,
            #[cfg(not(windows))]
            shortcut_recorder_macos::stop_shortcut_recording,
            #[cfg(not(windows))]
            shortcut_recorder_macos::poll_recorded_shortcut,
        ])
        .run(tauri::generate_context!());

    if let Err(e) = result {
        error!("Error running VoiceMind: {}", e);
        std::process::exit(1);
    }
}
