//! BLE (Bluetooth Low Energy) transport module for VoiceMind.
//!
//! macOS acts as BLE Peripheral (GATT Server), iPhone as Central (GATT Client).
//! Audio is Opus-encoded at 24kbps to fit within BLE bandwidth (~250kbps).
//!
//! This module provides:
//! - `BleManager` — lifecycle management (start/stop advertising, event handling)
//! - GATT service with 4 characteristics (CTRL, STATUS, AUDIO, META)
//! - Audio frame parsing and Opus decoding
//! - Control message reassembly
//! - BLE pairing with HMAC key exchange (reuses PairingManager)

pub mod framing;
pub mod gatt;
pub mod opus_dec;

use ble_peripheral_rust::gatt::peripheral_event::PeripheralEvent;
use ble_peripheral_rust::uuid::ShortUuid;
use ble_peripheral_rust::{Peripheral, PeripheralImpl};
use tauri::Emitter;
use crate::events::ConnectionChangedEvent;
use gatt::{VM_AUDIO_UUID, VM_CTRL_UUID, VM_SERVICE_UUID, VM_STATUS_UUID};
use opus_dec::OpusDecoder;
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{error, info, warn};
use uuid::Uuid;

/// Returns true if `s` looks like a raw device identifier (MAC address,
/// UUID, or long hex string) rather than a human-friendly name. Used to
/// avoid surfacing e.g. "6b:87:ad:61:b7:bd" as the device name shown to the
/// user when the real name hasn't arrived via pairConfirm yet.
fn looks_like_device_id(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return true;
    }
    // UUID (8-4-4-4-12 hex with dashes).
    if Uuid::parse_str(trimmed).is_ok() {
        return true;
    }
    // MAC address: aa:bb:cc:dd:ee:ff  (6 groups of 2 hex separated by : or -).
    let lower = trimmed.to_lowercase();
    let groups: Vec<&str> = lower.split(|c| c == ':' || c == '-').collect();
    if groups.len() == 6
        && groups.iter().all(|g| g.len() == 2 && g.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return true;
    }
    // Long hex-only blob (>= 16 chars, no separators) — e.g. an advertising id.
    trimmed.len() >= 16 && trimmed.chars().all(|c| c.is_ascii_hexdigit())
}

/// Coerce a possibly-identifier string into a friendly name. If `name` is
/// None or looks like a device id, return `fallback` (typically "iPhone").
fn friendly_name_or(name: Option<&str>, fallback: &str) -> String {
    match name {
        Some(n) if !looks_like_device_id(n) => n.to_string(),
        _ => fallback.to_string(),
    }
}

/// BLE connection state.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BleState {
    /// BLE is not initialized.
    Uninitialized,
    /// BLE hardware is powered off or unavailable.
    Unavailable,
    /// Peripheral is advertising, waiting for connection.
    Advertising,
    /// A remote central is connected.
    Connected { device_name: String },
    /// An error occurred.
    Error { message: String },
}

/// Serializable BLE status for frontend events and queries.
/// Matches the format expected by the JS `renderBleState(p)` function.
#[derive(Debug, Clone, serde::Serialize)]
pub struct BleStatusPayload {
    pub state: String,
    pub device_name: Option<String>,
    pub error: Option<String>,
}

impl From<&BleState> for BleStatusPayload {
    fn from(state: &BleState) -> Self {
        match state {
            BleState::Uninitialized => BleStatusPayload {
                state: "uninitialized".into(),
                device_name: None,
                error: None,
            },
            BleState::Unavailable => BleStatusPayload {
                state: "unavailable".into(),
                device_name: None,
                error: None,
            },
            BleState::Advertising => BleStatusPayload {
                state: "advertising".into(),
                device_name: None,
                error: None,
            },
            BleState::Connected { device_name } => BleStatusPayload {
                state: "connected".into(),
                device_name: Some(device_name.clone()),
                error: None,
            },
            BleState::Error { message } => BleStatusPayload {
                state: "error".into(),
                device_name: None,
                error: Some(message.clone()),
            },
        }
    }
}

/// Commands sent to the background BLE event loop.
enum BleCmd {
    Shutdown,
}

/// Thread-safe BLE manager that owns the peripheral lifecycle.
pub struct BleManager {
    state: Arc<std::sync::Mutex<BleState>>,
    cmd_tx: std::sync::Mutex<Option<mpsc::Sender<BleCmd>>>,
    task_handle: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    app_handle: std::sync::Mutex<Option<tauri::AppHandle>>,
    pairing_manager: std::sync::Mutex<Option<Arc<tokio::sync::Mutex<crate::pairing::PairingManager>>>>,
    connection_manager: std::sync::Mutex<Option<Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>>>,
    /// Channel for sending data back to the iPhone via VM_STATUS.
    /// The BLE event loop reads from this and forwards via peripheral.update_characteristic.
    outgoing_tx: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>>,
    /// Settings store reference for reading ASR engine config during audio sessions.
    settings_store: std::sync::Mutex<Option<Arc<tokio::sync::Mutex<crate::settings::SettingsStore>>>>,
}

// Safety: BleManager uses only std::sync::Mutex and tokio::sync::Mutex,
// both of which are Send + Sync.
unsafe impl Send for BleManager {}
unsafe impl Sync for BleManager {}

impl BleManager {
    pub fn new() -> Self {
        Self {
            state: Arc::new(std::sync::Mutex::new(BleState::Uninitialized)),
            cmd_tx: std::sync::Mutex::new(None),
            task_handle: tokio::sync::Mutex::new(None),
            app_handle: std::sync::Mutex::new(None),
            pairing_manager: std::sync::Mutex::new(None),
            connection_manager: std::sync::Mutex::new(None),
            outgoing_tx: std::sync::Mutex::new(None),
            settings_store: std::sync::Mutex::new(None),
        }
    }

    /// Set the Tauri app handle for emitting events.
    pub fn set_app_handle(&self, handle: tauri::AppHandle) {
        if let Ok(mut guard) = self.app_handle.lock() {
            *guard = Some(handle);
        }
    }

    /// Set the PairingManager reference (shared Arc from AppState).
    pub fn set_pairing_manager(&self, mgr: Arc<tokio::sync::Mutex<crate::pairing::PairingManager>>) {
        if let Ok(mut guard) = self.pairing_manager.lock() {
            *guard = Some(mgr);
        }
    }

    /// Set the ConnectionManager reference (shared Arc from AppState).
    /// Needed for routing BLE audio messages to the ASR pipeline.
    pub fn set_connection_manager(&self, mgr: Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>) {
        if let Ok(mut guard) = self.connection_manager.lock() {
            *guard = Some(mgr);
        }
    }

    /// Set the SettingsStore reference for reading ASR engine config during audio sessions.
    pub fn set_settings_store(&self, store: Arc<tokio::sync::Mutex<crate::settings::SettingsStore>>) {
        if let Ok(mut guard) = self.settings_store.lock() {
            *guard = Some(store);
        }
    }

    /// Get the current BLE state (for frontend queries).
    pub fn state(&self) -> BleState {
        self.state
            .lock()
            .map(|g| g.clone())
            .unwrap_or(BleState::Uninitialized)
    }

    fn set_state(&self, new_state: BleState) {
        if let Ok(mut guard) = self.state.lock() {
            let prev = guard.clone();
            *guard = new_state.clone();
            if prev != new_state {
                info!("[BLE] State: {:?} -> {:?}", prev, new_state);
                self.emit_state_event(&new_state);
            }
        }
    }

    fn emit_state_event(&self, state: &BleState) {
        if let Ok(guard) = self.app_handle.lock() {
            if let Some(ref handle) = *guard {
                let payload = BleStatusPayload::from(state);
                let _ = handle.emit("ble-state-changed", payload);
            }
        }
    }

    /// Start BLE advertising. Spawns a background task that:
    /// 1. Creates the BLE Peripheral
    /// 2. Adds the VoiceMind GATT service
    /// 3. Starts advertising
    /// 4. Handles events (connections, writes, etc.)
    pub async fn start(&self) -> Result<(), String> {
        // Check if already running via task handle
        {
            let guard = self.task_handle.lock().await;
            if let Some(ref handle) = *guard {
                if !handle.is_finished() {
                    return Ok(());
                }
            }
        }

        let (cmd_tx, cmd_rx) = mpsc::channel::<BleCmd>(16);
        if let Ok(mut guard) = self.cmd_tx.lock() {
            *guard = Some(cmd_tx);
        }

        // Clone the app handle for the event loop task
        let app_handle = self
            .app_handle
            .lock()
            .ok()
            .and_then(|g| g.clone());

        // Clone pairing manager so BLE can be stopped/restarted without losing dependencies.
        let pairing_mgr = self.pairing_manager.lock().ok().and_then(|g| g.clone());

        // Clone the connection manager reference for the event loop
        let conn_mgr = self.connection_manager.lock().ok().and_then(|g| g.clone());

        // Clone the settings store for the event loop (third-party ASR setup)
        let settings_store = self.settings_store.lock().ok().and_then(|g| g.clone());
        let state_store = self.state.clone();

        // Create outgoing channel — BLE event loop reads, ConnectionManager writes
        let (outgoing_tx, outgoing_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        if let Ok(mut guard) = self.outgoing_tx.lock() {
            *guard = Some(outgoing_tx.clone());
        }

        // Set state optimistically — the event loop will emit the actual state
        self.set_state(BleState::Advertising);

        let handle = tokio::spawn(async move {
            if let Err(e) = Self::run_event_loop(
                state_store.clone(),
                app_handle.clone(),
                cmd_rx,
                pairing_mgr,
                conn_mgr,
                settings_store,
                outgoing_rx,
                outgoing_tx, // sender for create_ble_connection
            ).await {
                error!("[BLE] Event loop error: {}", e);
                // Notify frontend that BLE failed.
                Self::update_ble_state(&state_store, &app_handle, BleState::Error {
                    message: e.clone(),
                });
                if let Some(ref app) = app_handle {
                    use tauri::Emitter;
                    let user_msg = if e.contains("Aborted") || e.contains("aborted") || e.contains("peripheral") {
                        "Bluetooth adapter does not support BLE advertising (peripheral role). This is common with some Realtek adapters. Please use Wi-Fi connection instead."
                    } else {
                        "Failed to start Bluetooth. Please check your Bluetooth is enabled."
                    };
                    let _ = app.emit("ble-error", serde_json::json!({
                        "error": user_msg,
                        "detail": e,
                    }));
                }
            }
        });

        {
            let mut guard = self.task_handle.lock().await;
            *guard = Some(handle);
        }

        Ok(())
    }

    /// Stop BLE advertising and disconnect any clients.
    pub async fn stop(&self) -> Result<(), String> {
        // Clone the sender inside the std::sync::Mutex lock, then send outside
        let sender = {
            let guard = self.cmd_tx.lock().map(|g| g.clone());
            guard.ok().flatten()
        };
        if let Some(tx) = sender {
            let _ = tx.send(BleCmd::Shutdown).await;
        }

        {
            let mut guard = self.task_handle.lock().await;
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }

        self.set_state(BleState::Uninitialized);
        info!("[BLE] Stopped");
        Ok(())
    }

    /// Main event loop: creates peripheral, adds service, advertises, handles events.
    /// Runs entirely in a spawned task with owned resources.
    async fn run_event_loop(
        state_store: Arc<std::sync::Mutex<BleState>>,
        app_handle: Option<tauri::AppHandle>,
        mut cmd_rx: mpsc::Receiver<BleCmd>,
        pairing_manager: Option<Arc<tokio::sync::Mutex<crate::pairing::PairingManager>>>,
        conn_mgr: Option<Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>>,
        settings_store: Option<Arc<tokio::sync::Mutex<crate::settings::SettingsStore>>>,
        mut outgoing_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
        outgoing_tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    ) -> Result<(), String> {
        let (event_tx, mut event_rx) = mpsc::channel::<PeripheralEvent>(256);

        info!("[BLE] Creating peripheral...");
        let mut peripheral = Peripheral::new(event_tx)
            .await
            .map_err(|e| format!("Failed to create BLE peripheral: {}", e))?;

        // Wait for Bluetooth to power on. We deliberately do NOT give up after a few
        // seconds: on a flapping Mac the radio may be in an off-phase at launch, and the
        // old 5s-timeout behaviour left BLE dead forever with no retry (the bug we're
        // fixing). Keep watching until BT comes on or BLE is shut down.
        info!("[BLE] Waiting for Bluetooth to power on...");
        Self::update_ble_state(&state_store, &app_handle, BleState::Unavailable);
        let mut wait_checks: u32 = 0;
        loop {
            // Stay responsive to Shutdown while we wait for the radio.
            match cmd_rx.try_recv() {
                Ok(BleCmd::Shutdown) => {
                    info!("[BLE] Shutdown while waiting for Bluetooth");
                    Self::update_ble_state(&state_store, &app_handle, BleState::Uninitialized);
                    return Ok(());
                }
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    info!("[BLE] Command channel closed while waiting for Bluetooth");
                    return Ok(());
                }
                _ => {}
            }
            match peripheral.is_powered().await {
                Ok(true) => break,
                Ok(false) => {
                    wait_checks = wait_checks.saturating_add(1);
                    if wait_checks % 20 == 0 {
                        info!(
                            "[BLE] Bluetooth still off after {} checks (~{}s); keeping watch...",
                            wait_checks,
                            wait_checks / 4
                        );
                    }
                    tokio::time::sleep(tokio::time::Duration::from_millis(250)).await;
                }
                Err(e) => {
                    warn!("[BLE] Power check error: {}; retrying...", e);
                    tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
                }
            }
        }

        info!("[BLE] Bluetooth powered on (after {} checks)", wait_checks);
        Self::update_ble_state(&state_store, &app_handle, BleState::Advertising);

        // On Windows, check if the adapter supports BLE peripheral role.
        // Many adapters (especially Realtek) only support central role and
        // cannot advertise -- GattServiceProvider.StartAdvertising returns
        // Aborted silently.
        match peripheral.is_peripheral_supported().await {
            Ok(true) => {
                info!("[BLE] Adapter supports peripheral role");
            }
            Ok(false) => {
                error!("[BLE] This Bluetooth adapter does NOT support peripheral/advertising role. BLE disabled.");
                Self::update_ble_state(&state_store, &app_handle, BleState::Unavailable);
                if let Some(ref app) = app_handle {
                    use tauri::Emitter;
                    let _ = app.emit("ble-error", serde_json::json!({
                        "error": "This Bluetooth adapter does not support peripheral/advertising role. BLE is unavailable on this device."
                    }));
                }
                return Err("Bluetooth adapter does not support peripheral role".to_string());
            }
            Err(e) => {
                warn!("[BLE] Failed to check peripheral role support: {} (continuing)", e);
            }
        }

        // Add VoiceMind GATT service
        let service = gatt::build_vm_service();
        peripheral
            .add_service(&service)
            .await
            .map_err(|e| format!("Failed to add GATT service: {}", e))?;
        info!("[BLE] GATT service added");

        // Start advertising
        let service_uuid = Uuid::from_string(VM_SERVICE_UUID);
        peripheral
            .start_advertising("VoiceMind", &[service_uuid])
            .await
            .map_err(|e| format!("Failed to start advertising: {}", e))?;

        info!("[BLE] Advertising as 'VoiceMind'");

        // Prepare Opus decoder for audio
        let mut opus_decoder = OpusDecoder::new().ok();
        let mut ctrl_reassembler = framing::ControlReassembler::new();
        let mut audio_session_active = false;
        let mut audio_session_id: Option<String> = None;
        let mut connected_client: Option<String> = None;

        // BLE-paired device state
        let mut paired_device_id: Option<String> = None;
        let mut paired_device_name: Option<String> = None;
        let mut device_secret_key: Option<String> = None;
        let mut ble_conn_created = false;

        // --- Power-state recovery (fix for macOS Bluetooth power-state flapping) ---
        // The system BT power state can oscillate poweredOff<->poweredOn — a known
        // macOS instability (aggravated by many paired devices + Continuity/Find My).
        // The old code only reacted to powered=false and NEVER recovered when power
        // returned, so the app got stuck in `Unavailable` forever while Bluetooth was
        // actually back on, holding a stale CBPeripheralManager. We now re-advertise on
        // recovery and tear down cleanly on power loss, debounced so we don't thrash.
        //
        // Note: the vendored ble-peripheral-rust wraps a single process-wide
        // CBPeripheralManager (OnceCell), and a second Peripheral::new() is broken, so
        // we MUST reuse this one Peripheral — recovery = re-advertise, not recreate.
        let mut power_on = true; // verified powered=true just above
        let mut last_readvertise: Option<std::time::Instant> = None;
        let mut flap_count: u32 = 0;
        let mut flap_window_start = std::time::Instant::now();
        const READVERTISE_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
        const FLAP_WARN_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
        const FLAP_WARN_THRESHOLD: u32 = 8;

        // Event loop
        loop {
            tokio::select! {
                // Handle commands from main thread
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(BleCmd::Shutdown) => {
                            info!("[BLE] Shutdown requested");
                            let _ = peripheral.stop_advertising().await;
                            break;
                        }
                        None => {
                            // Channel closed
                            break;
                        }
                    }
                }

                // Forward outgoing data from ConnectionManager to iPhone via VM_STATUS
                outgoing = outgoing_rx.recv() => {
                    match outgoing {
                        Some(data) => {
                            let status_uuid = Uuid::from_string(VM_STATUS_UUID);
                            match peripheral.update_characteristic(status_uuid, data).await {
                                Ok(_) => {
                                    // info!("[BLE] Forwarded outgoing data via VM_STATUS");
                                }
                                Err(e) => {
                                    warn!("[BLE] Failed to forward data via VM_STATUS: {}", e);
                                }
                            }
                        }
                        None => {
                            info!("[BLE] Outgoing channel closed");
                            // Don't break — the BLE connection can still operate
                        }
                    }
                }

                // Handle BLE events
                event = event_rx.recv() => {
                    match event {
                        Some(PeripheralEvent::StateUpdate { is_powered }) => {
                            info!("[BLE] State update: powered={}", is_powered);

                            // Flap-rate diagnostics: count transitions per window and warn
                            // when the BT subsystem is visibly unstable.
                            flap_count = flap_count.saturating_add(1);
                            if flap_window_start.elapsed() >= FLAP_WARN_WINDOW {
                                if flap_count >= FLAP_WARN_THRESHOLD {
                                    warn!(
                                        "[BLE] Bluetooth power state changed {} times in {:?} — \
                                         macOS BT subsystem is unstable (known Apple Silicon issue). \
                                         App keeps auto-recovering.",
                                        flap_count, FLAP_WARN_WINDOW
                                    );
                                }
                                flap_count = 0;
                                flap_window_start = std::time::Instant::now();
                            }

                            if is_powered {
                                if !power_on {
                                    // Bluetooth power restored after being off — recover.
                                    power_on = true;
                                    info!("[BLE] Bluetooth power restored");
                                    // Debounce: don't re-advertise more often than
                                    // READVERTISE_MIN_INTERVAL, so a flapping radio doesn't
                                    // make us hammer startAdvertising.
                                    let should_readvertise = last_readvertise
                                        .map(|t| t.elapsed() >= READVERTISE_MIN_INTERVAL)
                                        .unwrap_or(true);
                                    if should_readvertise {
                                        last_readvertise = Some(std::time::Instant::now());
                                        let service_uuid = Uuid::from_string(VM_SERVICE_UUID);
                                        // The GATT service stays registered on the singleton
                                        // CBPeripheralManager across power cycles, so we only
                                        // resume advertising — re-adding would error as a duplicate.
                                        match peripheral
                                            .start_advertising("VoiceMind", &[service_uuid])
                                            .await
                                        {
                                            Ok(_) => info!("[BLE] Re-advertising after power recovery"),
                                            Err(e) => warn!(
                                                "[BLE] Re-advertise after recovery returned: {} \
                                                 (usually harmless — 'already in progress' or 5s timeout)",
                                                e
                                            ),
                                        }
                                        Self::update_ble_state(
                                            &state_store,
                                            &app_handle,
                                            BleState::Advertising,
                                        );
                                    } else {
                                        info!("[BLE] Skipping re-advertise to debounce power flapping");
                                    }
                                }
                                // else: already powered on, nothing to do.
                            } else if power_on {
                                // Bluetooth power went off — pause and tear down live state so
                                // we don't feed a dead ASR pipeline or leave the frontend showing
                                // "connected". Recovery happens automatically on the next powered=true.
                                power_on = false;
                                info!(
                                    "[BLE] Bluetooth power off — pausing BLE; will recover \
                                     automatically when power returns"
                                );
                                if audio_session_active {
                                    let sess = audio_session_id.take();
                                    if let (Some(ref cm), Some(ref dev_id), Some(session_id)) =
                                        (&conn_mgr, paired_device_id.as_ref(), sess)
                                    {
                                        let ble_conn_id = format!("ble-{}", dev_id);
                                        let cm_guard = cm.lock().await;
                                        let _ = cm_guard
                                            .process_ble_audio_end(&ble_conn_id, session_id)
                                            .await;
                                        // Also drop the pseudo-connection so the
                                        // watchdog stops monitoring it and any
                                        // residual Listening state is cleared +
                                        // listening-stopped emitted.
                                        cm_guard.remove_ble_connection(&ble_conn_id).await;
                                    }
                                    audio_session_active = false;
                                } else if let (Some(ref cm), Some(ref dev_id)) =
                                    (&conn_mgr, paired_device_id.as_ref())
                                {
                                    // No active audio session, but a pseudo-connection
                                    // may still exist (e.g. paired but idle). Remove it
                                    // so stale Listening state can't survive a power-off.
                                    let ble_conn_id = format!("ble-{}", dev_id);
                                    let cm_guard = cm.lock().await;
                                    cm_guard.remove_ble_connection(&ble_conn_id).await;
                                }
                                let was_connected = connected_client.take().is_some();
                                Self::update_ble_state(
                                    &state_store,
                                    &app_handle,
                                    BleState::Unavailable,
                                );
                                if was_connected {
                                    Self::emit_to(
                                        &app_handle,
                                        "connection-changed",
                                        &ConnectionChangedEvent {
                                            connected: false,
                                            device_name: None,
                                            device_id: None,
                                            transport: Some("ble".into()),
                                        },
                                    );
                                }
                            }
                        }

                        Some(PeripheralEvent::CharacteristicSubscriptionUpdate { request, subscribed }) => {
                            info!(
                                "[BLE] Subscription on {}: {} ({})",
                                request.characteristic,
                                if subscribed { "subscribed" } else { "unsubscribed" },
                                request.client,
                            );
                            if subscribed {
                                connected_client = Some(request.client.clone());
                                // Try to resolve a friendly device name from pairing records.
                                // Avoid surfacing a raw MAC/UUID (request.client) — fall back to
                                // "iPhone" until pairConfirm delivers the real name.
                                let mut friendly_name = paired_device_name.clone()
                                    .unwrap_or_else(|| request.client.clone());
                                if looks_like_device_id(&friendly_name) {
                                    if let Some(ref pm) = pairing_manager {
                                        if let Ok(mgr) = pm.try_lock() {
                                            if let Some(name) = mgr.get_device_name(&request.client) {
                                                friendly_name = name;
                                            }
                                        }
                                    }
                                    if looks_like_device_id(&friendly_name) {
                                        friendly_name = "iPhone".to_string();
                                    }
                                }
                                Self::update_ble_state(
                                    &state_store,
                                    &app_handle,
                                    BleState::Connected {
                                        device_name: friendly_name.clone(),
                                    },
                                );
                                Self::emit_to(
                                    &app_handle,
                                    "connection-changed",
                                    &ConnectionChangedEvent {
                                        connected: true,
                                        device_name: Some(friendly_name),
                                        device_id: None,
                                        transport: Some("ble".into()),
                                    },
                                );
                            } else {
                                connected_client = None;
                                Self::update_ble_state(&state_store, &app_handle, BleState::Advertising);

                                // Clean up BLE pseudo-connection in ConnectionManager
                                if let (Some(ref cm), Some(ref dev_id)) = (&conn_mgr, paired_device_id.as_ref()) {
                                    let ble_conn_id = format!("ble-{}", dev_id);
                                    let cm_guard = cm.lock().await;
                                    if let Some(session_id) = audio_session_id.take() {
                                        let _ = cm_guard.process_ble_audio_end(&ble_conn_id, session_id).await;
                                    }
                                    cm_guard.remove_ble_connection(&ble_conn_id).await;
                                    info!("[BLE] Removed BLE pseudo-connection on disconnect");
                                }
                                audio_session_active = false;
                                audio_session_id = None;
                                // Emit connection-changed to frontend so main status updates
                                Self::emit_to(
                                    &app_handle,
                                    "connection-changed",
                                    &ConnectionChangedEvent {
                                        connected: false,
                                        device_name: None,
                                        device_id: None,
                                        transport: Some("ble".into()),
                                    },
                                );
                                ble_conn_created = false;
                            }
                        }

                        Some(PeripheralEvent::ReadRequest { request, offset, responder }) => {
                            let _ = responder.send(
                                ble_peripheral_rust::gatt::peripheral_event::ReadRequestResponse {
                                    value: vec![],
                                    response: ble_peripheral_rust::gatt::peripheral_event::RequestResponse::Success,
                                },
                            );
                        }

                        Some(PeripheralEvent::WriteRequest { request, value, offset, responder }) => {
                            let _ = responder.send(
                                ble_peripheral_rust::gatt::peripheral_event::WriteRequestResponse {
                                    response: ble_peripheral_rust::gatt::peripheral_event::RequestResponse::Success,
                                },
                            );

                            let ctrl_uuid = Uuid::from_string(VM_CTRL_UUID);
                            let audio_uuid = Uuid::from_string(VM_AUDIO_UUID);

                            if request.characteristic == ctrl_uuid {
                                Self::handle_ctrl_write(
                                    &app_handle,
                                    &state_store,
                                    &pairing_manager,
                                    &conn_mgr,
                                    &settings_store,
                                    &outgoing_tx,
                                    &mut ctrl_reassembler,
                                    &value,
                                    &mut peripheral,
                                    &mut paired_device_id,
                                    &mut paired_device_name,
                                    &mut device_secret_key,
                                    &mut ble_conn_created,
                                    &mut audio_session_active,
                                    &mut audio_session_id,
                                ).await;
                            } else if request.characteristic == audio_uuid {
                                Self::handle_audio_write(
                                    &mut opus_decoder,
                                    &mut audio_session_active,
                                    &mut audio_session_id,
                                    &value,
                                    &conn_mgr,
                                    &paired_device_id,
                                ).await;
                            } else {
                                warn!(
                                    "[BLE] Write on unexpected characteristic: {}",
                                    request.characteristic
                                );
                            }
                        }

                        None => {
                            info!("[BLE] Event channel closed");
                            break;
                        }
                    }
                }
            }
        }

        Self::update_ble_state(&state_store, &app_handle, BleState::Uninitialized);
        Ok(())
    }

    /// Helper to emit events without needing &self.
    fn emit_to(
        app_handle: &Option<tauri::AppHandle>,
        event_name: &str,
        payload: impl serde::Serialize + std::fmt::Debug,
    ) {
        if let Some(ref handle) = app_handle {
            if let Err(e) = handle.emit(event_name, &payload) {
                error!("[BLE] Failed to emit {}: {}", event_name, e);
            }
        }
    }

    fn update_ble_state(
        state_store: &Arc<std::sync::Mutex<BleState>>,
        app_handle: &Option<tauri::AppHandle>,
        new_state: BleState,
    ) {
        let changed = if let Ok(mut guard) = state_store.lock() {
            let prev = guard.clone();
            *guard = new_state.clone();
            if prev != new_state {
                info!("[BLE] State: {:?} -> {:?}", prev, new_state);
                true
            } else {
                false
            }
        } else {
            true
        };

        if changed {
            Self::emit_to(app_handle, "ble-state-changed", &BleStatusPayload::from(&new_state));
        }
    }

    /// Handle a write to VM_CTRL (control commands).
    /// Parses the JSON Envelope and dispatches to the appropriate handler.
    async fn handle_ctrl_write(
        app_handle: &Option<tauri::AppHandle>,
        state_store: &Arc<std::sync::Mutex<BleState>>,
        pairing_manager: &Option<Arc<tokio::sync::Mutex<crate::pairing::PairingManager>>>,
        conn_mgr: &Option<Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>>,
        settings_store: &Option<Arc<tokio::sync::Mutex<crate::settings::SettingsStore>>>,
        outgoing_tx: &tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
        reassembler: &mut framing::ControlReassembler,
        data: &[u8],
        peripheral: &mut Peripheral,
        paired_device_id: &mut Option<String>,
        paired_device_name: &mut Option<String>,
        device_secret_key: &mut Option<String>,
        ble_conn_created: &mut bool,
        audio_session_active: &mut bool,
        audio_session_id: &mut Option<String>,
    ) {
        info!("[BLE] VM_CTRL write: {} bytes", data.len());
        if let Some(complete) = reassembler.feed(data) {
            info!("[BLE] Reassembled control message: {} bytes", complete.len());
            // Try to parse as JSON Envelope
            let envelope: Result<crate::network::Envelope, _> = serde_json::from_slice(&complete);
            match envelope {
                Ok(env) => {
                    info!(
                        "[BLE] Control envelope: type={}, device={}",
                        env.type_, env.device_id
                    );
                    match env.type_.as_str() {
                        "pairConfirm" => {
                            Self::handle_pair_confirm(
                                app_handle,
                                &state_store,
                                pairing_manager,
                                conn_mgr,
                                outgoing_tx,
                                &env,
                                peripheral,
                                paired_device_id,
                                paired_device_name,
                                device_secret_key,
                                ble_conn_created,
                            ).await;
                        }
                        "ping" => {
                            info!("[BLE] Ping received from device: {}", env.device_id);

                            // If this ping has an HMAC from a known device, auto-resume session.
                            // BLE must do the same rehydration as WiFi; otherwise CoreBluetooth can
                            // show "connected" while audio is dropped because no ASR pseudo-connection exists.
                            if !*ble_conn_created && env.hmac.is_some() && !env.device_id.is_empty() {
                                if let Some(ref pm) = pairing_manager {
                                    let provided_hmac = env.hmac.as_deref().unwrap_or_default();
                                    let hmac_valid_for = |secret: &str| {
                                        crate::network::verify_hmac_for_envelope(
                                            &env.type_,
                                            &env.payload,
                                            env.timestamp,
                                            &env.device_id,
                                            secret,
                                            provided_hmac,
                                        ) || crate::network::verify_hmac_for_envelope(
                                            &env.type_,
                                            &env.payload,
                                            env.timestamp + 978_307_200.0,
                                            &env.device_id,
                                            secret,
                                            provided_hmac,
                                        )
                                    };

                                    let resumed_device = {
                                        let mut pm_guard = pm.lock().await;
                                        if let Some(stored_key) = pm_guard.get_device_secret(&env.device_id) {
                                            if hmac_valid_for(&stored_key) {
                                                let device_name = pm_guard
                                                    .get_device_name(&env.device_id)
                                                    .unwrap_or_else(|| env.device_id.clone());
                                                pm_guard.update_last_seen(&env.device_id);
                                                Some((env.device_id.clone(), device_name, stored_key))
                                            } else {
                                                warn!("[BLE] HMAC verification failed for device {}", env.device_id);
                                                None
                                            }
                                        } else {
                                            let matching_device = pm_guard
                                                .get_paired_device_records()
                                                .into_iter()
                                                .find(|device| hmac_valid_for(&device.secret_key));

                                            if let Some(previous_device) = matching_device {
                                                let migrated = pm_guard
                                                    .migrate_device_id(&previous_device.id, &env.device_id)
                                                    .unwrap_or_else(|| previous_device.clone());
                                                warn!(
                                                    "[BLE] Recovered paired device {} as {}",
                                                    previous_device.id,
                                                    env.device_id
                                                );
                                                Some((
                                                    env.device_id.clone(),
                                                    migrated.name,
                                                    migrated.secret_key,
                                                ))
                                            } else {
                                                info!("[BLE] Device {} not in paired devices list", env.device_id);
                                                None
                                            }
                                        }
                                    };

                                    if let Some((device_id, device_name, stored_key)) = resumed_device {
                                        info!("[BLE] HMAC valid for known device {}, auto-resuming session", device_id);

                                        *paired_device_id = Some(device_id.clone());
                                        *paired_device_name = Some(device_name.clone());
                                        *device_secret_key = Some(stored_key.clone());

                                        if let Some(ref cm) = conn_mgr {
                                            let ble_conn_id = format!("ble-{}", device_id);
                                            let cm_guard = cm.lock().await;
                                            match cm_guard.create_ble_connection(
                                                ble_conn_id,
                                                device_id.clone(),
                                                device_name.clone(),
                                                stored_key,
                                                outgoing_tx.clone(),
                                            ).await {
                                                Ok(_) => {
                                                    info!("[BLE] BLE pseudo-connection auto-created for resumed session");
                                                    *ble_conn_created = true;
                                                }
                                                Err(e) => {
                                                    error!("[BLE] Failed to create BLE pseudo-connection: {}", e);
                                                }
                                            }
                                        }

                                        Self::emit_to(
                                            app_handle,
                                            "connection-changed",
                                            &ConnectionChangedEvent {
                                                connected: true,
                                                device_name: Some(device_name),
                                                device_id: Some(device_id),
                                                transport: Some("ble".into()),
                                            },
                                        );
                                    }
                                }
                            }

                            // Extract nonce from ping payload so we can echo it back
                            let nonce = serde_json::from_slice::<serde_json::Value>(&env.payload)
                                .ok()
                                .and_then(|v| v.get("nonce").and_then(|n| n.as_str().map(String::from)))
                                .unwrap_or_default();

                            // Build pong payload JSON (matches iOS PongPayload.nonce)
                            let pong_inner = serde_json::json!({ "nonce": nonce });
                            let pong_inner_bytes = serde_json::to_vec(&pong_inner).unwrap_or_default();

                            // Wrap in envelope format that iOS parseAndDeliverEnvelope expects:
                            // {"type":"pong","payload":"<base64>","timestamp":...,"deviceId":"","hmac":null}
                            let pong_envelope = serde_json::json!({
                                "type": "pong",
                                "payload": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &pong_inner_bytes),
                                "timestamp": std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_secs_f64())
                                    .unwrap_or(0.0),
                                "deviceId": "",
                                "hmac": serde_json::Value::Null,
                            });
                            if let Ok(bytes) = serde_json::to_vec(&pong_envelope) {
                                let status_uuid = Uuid::from_string(VM_STATUS_UUID);
                                info!("[BLE] Sending pong ({} bytes) via VM_STATUS...", bytes.len());
                                match peripheral.update_characteristic(status_uuid, bytes).await {
                                    Ok(_) => info!("[BLE] Pong sent via VM_STATUS"),
                                    Err(e) => warn!("[BLE] Failed to send pong: {}", e),
                                }
                            }
                        }
                        "audioStart" | "audioData" | "audioEnd" => {
                            // Route audio messages through the TCP ASR pipeline
                            let msg_type = env.type_.clone();

                            // audioStart 经 VM_CTRL 显式到达时，记录其 sessionId 到本地
                            // session 状态，这样后续 VM_AUDIO 的 is_start 帧不会重复建
                            // session（避免两个 session_id 互相覆盖导致音频帧被丢弃）。
                            // audioData/audioEnd 帧仍用 audio_session_id 匹配。
                            if msg_type == "audioStart" {
                                if let Ok(start_payload) =
                                    serde_json::from_slice::<crate::network::AudioStartPayload>(&env.payload)
                                {
                                    *audio_session_active = true;
                                    *audio_session_id = Some(start_payload.session_id.clone());
                                    info!(
                                        "[BLE] audioStart envelope 建立会话 session_id={} defer_injection={}",
                                        start_payload.session_id, start_payload.defer_injection
                                    );
                                }
                            }

                            if let (Some(ref cm), Some(ref dev_id)) = (conn_mgr, paired_device_id) {
                                let ble_conn_id = format!("ble-{}", dev_id);
                                let cm_guard = cm.lock().await;
                                if let Err(e) = cm_guard.process_ble_message(&ble_conn_id, env).await {
                                    warn!("[BLE] ASR pipeline error for {}: {}", msg_type, e);
                                }
                            } else {
                                warn!("[BLE] Dropping {} — no ConnectionManager or paired device", msg_type);
                            }
                        }
                        "keyword" => {
                            // Keyword confirm/undo from iPhone — route directly to handler.
                            // Read the active engine first so the undo path can pick the
                            // right strategy (third-party uses simulate_third_party_undo).
                            let asr_engine = match settings_store.as_ref() {
                                Some(store) => {
                                    store.lock().await.get().asr_engine.clone()
                                }
                                None => String::new(),
                            };
                            info!("[BLE] Keyword message from device: {}", env.device_id);
                            crate::network::handle_keyword_standalone(&env, &asr_engine);
                        }
                        "textMessage" | "error" => {
                            info!("[BLE] {} message from device: {} ({} bytes payload)",
                                env.type_, env.device_id, env.payload.len());
                            // Can be extended to route through ConnectionManager if needed
                        }
                        other => {
                            info!("[BLE] Unknown control type: {}", other);
                        }
                    }
                }
                Err(e) => {
                    // Not a valid JSON envelope — might be raw text or unsupported format
                    let text = String::from_utf8_lossy(&complete);
                    info!("[BLE] Non-envelope control data: {} bytes", complete.len());
                    if !text.is_empty() && text.len() < 200 {
                        info!("[BLE] Ctrl payload: {}", text);
                    }
                    let _ = e; // suppress unused
                }
            }
        }
    }

    /// Handle a pairConfirm envelope received via BLE.
    async fn handle_pair_confirm(
        app_handle: &Option<tauri::AppHandle>,
        state_store: &Arc<std::sync::Mutex<BleState>>,
        pairing_manager: &Option<Arc<tokio::sync::Mutex<crate::pairing::PairingManager>>>,
        conn_mgr: &Option<Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>>,
        outgoing_tx: &tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
        envelope: &crate::network::Envelope,
        peripheral: &mut Peripheral,
        paired_device_id: &mut Option<String>,
        paired_device_name: &mut Option<String>,
        device_secret_key: &mut Option<String>,
        ble_conn_created: &mut bool,
    ) {
        // Parse pairConfirm payload
        let payload: Result<crate::network::PairConfirmPayload, _> =
            serde_json::from_slice(&envelope.payload);
        let payload = match payload {
            Ok(p) => p,
            Err(e) => {
                error!("[BLE] Invalid pairConfirm payload: {}", e);
                return;
            }
        };

        info!(
            "[BLE] pairConfirm: ios_id={}, ios_name={}, short_code={}",
            payload.ios_id, payload.ios_name, payload.short_code
        );

        // Verify the pairing code with PairingManager
        let mgr = match pairing_manager {
            Some(ref m) => m,
            None => {
                error!("[BLE] No PairingManager available — was ble_start called with pairing_manager set?");
                Self::send_error_notification(peripheral, "No PairingManager").await;
                return;
            }
        };

        let secret_key = {
            let mut mgr_guard = mgr.lock().await;
            if mgr_guard.is_locked() {
                warn!("[BLE] Pairing locked");
                Self::send_error_notification(peripheral, "Pairing locked").await;
                return;
            }
            if !mgr_guard.is_valid_code(&payload.short_code) {
                warn!(
                    "[BLE] Invalid pairing code: {} (expected: {})",
                    payload.short_code,
                    mgr_guard.get_current_code()
                );
                mgr_guard.record_failed_attempt();
                Self::send_error_notification(peripheral, "Invalid pairing code").await;
                return;
            }
            let key = mgr_guard.confirm_pairing(&payload.ios_id, &payload.ios_name, "ble");
            key
        };

        info!(
            "[BLE] Pairing confirmed for {} ({})",
            payload.ios_name, payload.ios_id
        );

        // Update local paired device state
        *paired_device_id = Some(payload.ios_id.clone());
        *paired_device_name = Some(payload.ios_name.clone());
        *device_secret_key = Some(secret_key.clone());

        // Send pairSuccess via VM_STATUS notification
        let response = crate::network::PairSuccessPayload {
            shared_secret: secret_key.clone(),
        };
        match serde_json::to_vec(&response) {
            Ok(bytes) => {
                // Wrap in a minimal JSON envelope for the phone to parse
                let status_msg = serde_json::json!({
                    "type": "pairSuccess",
                    "payload": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &bytes),
                    "timestamp": std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs_f64())
                        .unwrap_or(0.0),
                    "deviceId": "",
                });
                match serde_json::to_vec(&status_msg) {
                    Ok(msg_bytes) => {
                        info!("[BLE] Sending pairSuccess ({} bytes) via VM_STATUS...", msg_bytes.len());
                        let status_uuid = Uuid::from_string(VM_STATUS_UUID);
                        match peripheral.update_characteristic(status_uuid, msg_bytes).await {
                            Ok(_) => info!("[BLE] pairSuccess sent via VM_STATUS notification"),
                            Err(e) => error!("[BLE] Failed to send pairSuccess: {} — client may not be subscribed", e),
                        }
                    }
                    Err(e) => error!("[BLE] Failed to serialize status message: {}", e),
                }
            }
            Err(e) => error!("[BLE] Failed to serialize pairSuccess response: {}", e),
        }

        // Update BleState with the real device name (replaces UUID from subscription)
        Self::update_ble_state(
            &state_store,
            app_handle,
            BleState::Connected {
                device_name: payload.ios_name.clone(),
            },
        );

        // Emit connection-changed event to frontend
        Self::emit_to(
            app_handle,
            "connection-changed",
            &ConnectionChangedEvent {
                connected: true,
                device_name: Some(payload.ios_name.clone()),
                device_id: Some(payload.ios_id.clone()),
                transport: Some("ble".into()),
            },
        );

        // Create BLE pseudo-connection in ConnectionManager for ASR pipeline routing
        if !*ble_conn_created {
            if let Some(ref cm) = conn_mgr {
                let ble_conn_id = format!("ble-{}", payload.ios_id);
                let cm_guard = cm.lock().await;
                match cm_guard.create_ble_connection(
                    ble_conn_id,
                    payload.ios_id.clone(),
                    payload.ios_name.clone(),
                    secret_key.clone(),
                    outgoing_tx.clone(),
                ).await {
                    Ok(_) => {
                        info!("[BLE] BLE pseudo-connection created for ASR pipeline");
                        *ble_conn_created = true;
                    }
                    Err(e) => {
                        error!("[BLE] Failed to create BLE pseudo-connection: {}", e);
                    }
                }
            } else {
                warn!("[BLE] No ConnectionManager — BLE ASR pipeline not available");
            }
        }
    }

    /// Send an error notification via VM_STATUS so the iPhone knows what went wrong.
    async fn send_error_notification(peripheral: &mut Peripheral, message: &str) {
        let error_msg = serde_json::json!({
            "type": "error",
            "payload": base64::Engine::encode(
                &base64::engine::general_purpose::STANDARD,
                serde_json::to_vec(&serde_json::json!({"code": "pairing_error", "message": message}))
                    .unwrap_or_default()
            ),
            "timestamp": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0),
            "deviceId": "",
        });
        if let Ok(bytes) = serde_json::to_vec(&error_msg) {
            let status_uuid = Uuid::from_string(VM_STATUS_UUID);
            if let Err(e) = peripheral.update_characteristic(status_uuid, bytes).await {
                warn!("[BLE] Failed to send error notification: {}", e);
            }
        }
    }

    /// Handle a write to VM_AUDIO (compressed audio stream).
    /// Decodes audio and routes PCM through the same ASR lifecycle as TCP audio.
    async fn handle_audio_write(
        opus_decoder: &mut Option<OpusDecoder>,
        audio_session_active: &mut bool,
        audio_session_id: &mut Option<String>,
        data: &[u8],
        conn_mgr: &Option<Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>>,
        paired_device_id: &Option<String>,
    ) {
        match framing::parse_audio_frame(data) {
            Ok(frame) => {
                let ble_conn_id = paired_device_id
                    .as_ref()
                    .map(|dev_id| format!("ble-{}", dev_id));
                let pcm_sample_rate = if frame.is_opus {
                    opus_dec::OPUS_SAMPLE_RATE
                } else {
                    frame.sample_rate as u32
                };
                let pcm_channels = if frame.is_opus {
                    1
                } else {
                    frame.channels.max(1) as u32
                };

                // VM_AUDIO 的 is_start 帧处理。
                // 关键协调：iOS 现在会在发音频前先经 VM_CTRL 发 audioStart envelope，
                // envelope 已经建立了 session（audio_session_active=true，session_id 是
                // iOS 的 UUID）。VM_AUDIO 的 is_start 帧到达时不应该重复建 session，
                // 否则两个 session_id 互相覆盖会导致音频帧被当过期 session 丢弃。
                //
                // 判断依据：envelope 建的 session_id 不是 "ble-" 开头；
                // VM_AUDIO 兜底建的才是 "ble-<uuid>"。
                let session_started_by_envelope = audio_session_id
                    .as_ref()
                    .map(|id| !id.starts_with("ble-"))
                    .unwrap_or(false);

                if frame.is_start && *audio_session_active && !session_started_by_envelope {
                    // 连续两次录音的旧逻辑：is_start 时已有 VM_AUDIO 兜底建的 session → 关闭旧的再建新的。
                    if let (Some(ref cm), Some(ref conn_id), Some(old_session_id)) =
                        (conn_mgr, ble_conn_id.as_ref(), audio_session_id.take())
                    {
                        let cm_guard = cm.lock().await;
                        let _ = cm_guard.process_ble_audio_end(conn_id, old_session_id).await;
                        info!("[BLE] Closed stale audio session before starting a new one");
                    }
                    *audio_session_active = false;
                }

                if frame.is_start && session_started_by_envelope {
                    // envelope 已建好 session，VM_AUDIO is_start 只标记活跃、不重建。
                    info!(
                        "[BLE] VM_AUDIO is_start 复用 envelope 建立的 session {:?}",
                        audio_session_id
                    );
                } else if frame.is_start || !*audio_session_active {
                    *audio_session_active = true;
                    let session_id = format!("ble-{}", Uuid::new_v4());
                    *audio_session_id = Some(session_id.clone());
                    info!(
                        "[BLE] Audio session started (VM_AUDIO fallback): seq={}, frame_rate={}Hz, frame_ch={}, pcm_rate={}Hz, pcm_ch={}, opus={}",
                        frame.seq,
                        frame.sample_rate,
                        frame.channels,
                        pcm_sample_rate,
                        pcm_channels,
                        frame.is_opus
                    );

                    if let (Some(ref cm), Some(ref conn_id)) = (conn_mgr, ble_conn_id.as_ref()) {
                        let cm_guard = cm.lock().await;
                        if let Err(e) = cm_guard.process_ble_audio_start(
                            conn_id,
                            session_id,
                            pcm_sample_rate,
                            pcm_channels,
                        ).await {
                            warn!("[BLE] Failed to start ASR pipeline for VM_AUDIO: {}", e);
                        }
                    } else {
                        warn!("[BLE] Dropping VM_AUDIO start - no ConnectionManager or paired device");
                    }
                }

                let pcm = if frame.is_opus {
                    if let Some(ref mut decoder) = opus_decoder {
                        match decoder.decode_to_pcm_bytes(&frame.payload) {
                            Ok(pcm) => Some(pcm),
                            Err(e) => {
                                error!("[BLE] Opus decode error: {}", e);
                                None
                            }
                        }
                    } else {
                        warn!("[BLE] No Opus decoder available, dropping audio frame");
                        None
                    }
                } else {
                    // Raw PCM passthrough (no Opus)
                    Some(frame.payload.clone())
                };

                if let Some(ref pcm_data) = pcm {
                    if pcm_data.is_empty() {
                        // Start/end marker frames may legitimately carry no audio payload.
                    } else
                    if let (Some(ref cm), Some(ref conn_id), Some(ref session_id)) =
                        (conn_mgr, ble_conn_id.as_ref(), audio_session_id.as_ref())
                    {
                        let cm_guard = cm.lock().await;
                        if let Err(e) = cm_guard.process_ble_audio_data(
                            conn_id,
                            session_id.to_string(),
                            pcm_data.clone(),
                            frame.seq as u32,
                        ).await {
                            warn!("[BLE] Failed to feed VM_AUDIO frame to ASR pipeline: {}", e);
                        }
                    }
                }

                if frame.is_end {
                    *audio_session_active = false;
                    info!("[BLE] Audio session ended: seq={}", frame.seq);

                    if let (Some(ref cm), Some(ref conn_id), Some(session_id)) =
                        (conn_mgr, ble_conn_id.as_ref(), audio_session_id.take())
                    {
                        let cm_guard = cm.lock().await;
                        if let Err(e) = cm_guard.process_ble_audio_end(
                            conn_id,
                            session_id,
                        ).await {
                            warn!("[BLE] Failed to end ASR pipeline for VM_AUDIO: {}", e);
                        }
                    }
                }
            }
            Err(e) => {
                error!("[BLE] Invalid audio frame: {}", e);
            }
        }
    }

}
