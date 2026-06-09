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
    state: std::sync::Mutex<BleState>,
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
            state: std::sync::Mutex::new(BleState::Uninitialized),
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
                    return Err("BLE already running".to_string());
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

        // Take pairing manager (move into the event loop)
        let pairing_mgr = self.pairing_manager.lock().ok().and_then(|mut g| g.take());

        // Clone the connection manager reference for the event loop
        let conn_mgr = self.connection_manager.lock().ok().and_then(|g| g.clone());

        // Clone the settings store for the event loop (third-party ASR setup)
        let settings_store = self.settings_store.lock().ok().and_then(|g| g.clone());

        // Create outgoing channel — BLE event loop reads, ConnectionManager writes
        let (outgoing_tx, outgoing_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        if let Ok(mut guard) = self.outgoing_tx.lock() {
            *guard = Some(outgoing_tx.clone());
        }

        // Set state optimistically — the event loop will emit the actual state
        self.set_state(BleState::Advertising);

        let handle = tokio::spawn(async move {
            if let Err(e) = Self::run_event_loop(
                app_handle,
                cmd_rx,
                pairing_mgr,
                conn_mgr,
                settings_store,
                outgoing_rx,
                outgoing_tx, // sender for create_ble_connection
            ).await {
                error!("[BLE] Event loop error: {}", e);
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

        // Wait for BLE to power on
        info!("[BLE] Waiting for Bluetooth to power on...");
        let mut powered = false;
        for _ in 0..50 {
            // ~5 seconds timeout
            match peripheral.is_powered().await {
                Ok(true) => {
                    powered = true;
                    break;
                }
                Ok(false) => {
                    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                }
                Err(e) => {
                    warn!("[BLE] Power check error: {}", e);
                    tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
                }
            }
        }

        if !powered {
            Self::emit_to(&app_handle, "ble-state-changed", &BleStatusPayload::from(&BleState::Unavailable));
            return Err("Bluetooth is not available or powered off".to_string());
        }

        info!("[BLE] Bluetooth powered on");
        Self::emit_to(&app_handle, "ble-state-changed", &BleStatusPayload::from(&BleState::Advertising));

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
        let mut connected_client: Option<String> = None;

        // BLE-paired device state
        let mut paired_device_id: Option<String> = None;
        let mut paired_device_name: Option<String> = None;
        let mut device_secret_key: Option<String> = None;
        let mut ble_conn_created = false;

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
                            if !is_powered {
                                Self::emit_to(&app_handle, "ble-state-changed", &BleStatusPayload::from(&BleState::Unavailable));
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
                                Self::emit_to(
                                    &app_handle,
                                    "ble-state-changed",
                                    &BleStatusPayload::from(&BleState::Connected {
                                        device_name: request.client,
                                    }),
                                );
                            } else {
                                connected_client = None;
                                Self::emit_to(&app_handle, "ble-state-changed", &BleStatusPayload::from(&BleState::Advertising));

                                // Clean up BLE pseudo-connection in ConnectionManager
                                if let (Some(ref cm), Some(ref dev_id)) = (&conn_mgr, paired_device_id.as_ref()) {
                                    let ble_conn_id = format!("ble-{}", dev_id);
                                    let cm_guard = cm.lock().await;
                                    cm_guard.remove_ble_connection(&ble_conn_id).await;
                                    info!("[BLE] Removed BLE pseudo-connection on disconnect");
                                }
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
                                    &pairing_manager,
                                    &conn_mgr,
                                    &outgoing_tx,
                                    &mut ctrl_reassembler,
                                    &value,
                                    &mut peripheral,
                                    &mut paired_device_id,
                                    &mut paired_device_name,
                                    &mut device_secret_key,
                                    &mut ble_conn_created,
                                ).await;
                            } else if request.characteristic == audio_uuid {
                                Self::handle_audio_write(
                                    &mut opus_decoder,
                                    &mut audio_session_active,
                                    &value,
                                    &conn_mgr,
                                    &paired_device_id,
                                    &settings_store,
                                    &app_handle,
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

        Self::emit_to(&app_handle, "ble-state-changed", &BleStatusPayload::from(&BleState::Uninitialized));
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

    /// Handle a write to VM_CTRL (control commands).
    /// Parses the JSON Envelope and dispatches to the appropriate handler.
    async fn handle_ctrl_write(
        app_handle: &Option<tauri::AppHandle>,
        pairing_manager: &Option<Arc<tokio::sync::Mutex<crate::pairing::PairingManager>>>,
        conn_mgr: &Option<Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>>,
        outgoing_tx: &tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
        reassembler: &mut framing::ControlReassembler,
        data: &[u8],
        peripheral: &mut Peripheral,
        paired_device_id: &mut Option<String>,
        paired_device_name: &mut Option<String>,
        device_secret_key: &mut Option<String>,
        ble_conn_created: &mut bool,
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

                            // If this ping has an HMAC from a known device, auto-resume session
                            if !*ble_conn_created && env.hmac.is_some() && !env.device_id.is_empty() {
                                if let Some(ref pm) = pairing_manager {
                                    if let Ok(mut pm_guard) = pm.try_lock() {
                                        if pm_guard.is_device_paired(&env.device_id) {
                                            if let Some(stored_key) = pm_guard.get_device_secret(&env.device_id) {
                                                // Verify HMAC to prove the iPhone knows the shared secret
                                                let hmac_valid = env.hmac.as_ref().map_or(false, |h| {
                                                    crate::network::verify_hmac_for_envelope(
                                                        &env.type_, &env.payload, env.timestamp, &env.device_id, &stored_key, h,
                                                    )
                                                });

                                                if hmac_valid {
                                                    let device_name = pm_guard.get_device_name(&env.device_id)
                                                        .unwrap_or_else(|| env.device_id.clone());
                                                    info!("[BLE] HMAC valid for known device {}, auto-resuming session", env.device_id);

                                                    // Update local paired device state
                                                    *paired_device_id = Some(env.device_id.clone());
                                                    *paired_device_name = Some(device_name.clone());
                                                    *device_secret_key = Some(stored_key.clone());

                                                    pm_guard.update_last_seen(&env.device_id);

                                                    // Create BLE pseudo-connection
                                                    if let Some(ref cm) = conn_mgr {
                                                        let ble_conn_id = format!("ble-{}", env.device_id);
                                                        let cm_guard = cm.lock().await;
                                                        match cm_guard.create_ble_connection(
                                                            ble_conn_id,
                                                            env.device_id.clone(),
                                                            device_name,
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

                                                    // Emit connection-changed event to frontend
                                                    Self::emit_to(
                                                        app_handle,
                                                        "connection-changed",
                                                        &ConnectionChangedEvent {
                                                            connected: true,
                                                            device_name: paired_device_name.clone(),
                                                            device_id: paired_device_id.clone(),
                                                            transport: Some("ble".into()),
                                                        },
                                                    );
                                                } else {
                                                    warn!("[BLE] HMAC verification failed for device {}", env.device_id);
                                                }
                                            }
                                        } else {
                                            info!("[BLE] Device {} not in paired devices list", env.device_id);
                                        }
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
                            // Keyword confirm/undo from iPhone — route directly to handler
                            info!("[BLE] Keyword message from device: {}", env.device_id);
                            crate::network::handle_keyword_standalone(&env);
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
            let key = mgr_guard.confirm_pairing(&payload.ios_id, &payload.ios_name);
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
    /// Decodes audio and feeds it to both virtual mic and the ASR pipeline
    /// via the BLE pseudo-connection's audio buffer.
    /// Also triggers third-party ASR setup (shortcut key press, virtual mic) on session start.
    async fn handle_audio_write(
        opus_decoder: &mut Option<OpusDecoder>,
        audio_session_active: &mut bool,
        data: &[u8],
        conn_mgr: &Option<Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>>,
        paired_device_id: &Option<String>,
        settings_store: &Option<Arc<tokio::sync::Mutex<crate::settings::SettingsStore>>>,
        app_handle: &Option<tauri::AppHandle>,
    ) {
        match framing::parse_audio_frame(data) {
            Ok(frame) => {
                if frame.is_start && !*audio_session_active {
                    *audio_session_active = true;
                    info!(
                        "[BLE] Audio session started: seq={}, rate={}Hz, ch={}, opus={}",
                        frame.seq, frame.sample_rate, frame.channels, frame.is_opus
                    );

                    // Trigger third-party ASR setup on audio session start
                    Self::setup_third_party_asr(conn_mgr, settings_store, app_handle, paired_device_id).await;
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
                    // Push to virtual microphone — resample to 48kHz mono (same as WiFi path)
                    let converted = crate::network::convert_pcm16_to_virtual_mic_format(
                        pcm_data, frame.sample_rate as u32, frame.channels as u32,
                    );
                    if !converted.is_empty() {
                        crate::network::push_to_virtual_mic(&converted);
                    }

                    // Feed directly into BLE pseudo-connection's audio buffer
                    // This bypasses the JSON envelope overhead for audio data
                    if let (Some(ref cm), Some(ref dev_id)) = (conn_mgr, paired_device_id) {
                        let ble_conn_id = format!("ble-{}", dev_id);
                        let conns = {
                            let cm_guard = cm.lock().await;
                            cm_guard.connections()
                        };
                        let mut conns_guard = conns.write().await;
                        if let Some(conn) = conns_guard.get_mut(&ble_conn_id) {
                            conn.audio_buffer.extend_from_slice(pcm_data);
                            conn.last_audio_activity = Some(std::time::Instant::now());

                            // Feed to cloud ASR if active
                            let cloud_session = conn.streaming_cloud_asr.as_ref().map(|s| s.session.clone());
                            if let Some(ref session) = cloud_session {
                                let mut session_guard = session.lock().await;
                                let _ = session_guard.send_audio(pcm_data).await;
                            }

                            // Feed to VAD if active (Qwen3 segmented recognition)
                            if let Some(ref mut vad_state) = conn.qwen3_vad {
                                let _events = vad_state.vad.feed(pcm_data);
                                vad_state.current_chunk.extend_from_slice(pcm_data);
                            }

                            // Feed to ONNX buffer if active
                            if let Some(ref onnx_state) = conn.qwen3_onnx_state {
                                let f32_samples: Vec<f32> = pcm_data
                                    .chunks(2)
                                    .filter_map(|c| {
                                        if c.len() == 2 {
                                            Some(i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                                        } else {
                                            None
                                        }
                                    })
                                    .collect();
                                if let Ok(mut buf) = onnx_state.audio_buffer.try_lock() {
                                    buf.extend(f32_samples);
                                }
                            }
                        }
                    }
                }

                if frame.is_end {
                    *audio_session_active = false;
                    info!("[BLE] Audio session ended: seq={}", frame.seq);

                    // Release third-party ASR shortcut on session end
                    Self::teardown_third_party_asr(conn_mgr, paired_device_id).await;
                }
            }
            Err(e) => {
                error!("[BLE] Invalid audio frame: {}", e);
            }
        }
    }

    /// On BLE audio session start, check if third-party ASR is configured
    /// and trigger the shortcut key + virtual mic setup.
    /// Mirrors the third-party setup in network.rs handle_audio_start.
    async fn setup_third_party_asr(
        conn_mgr: &Option<Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>>,
        settings_store: &Option<Arc<tokio::sync::Mutex<crate::settings::SettingsStore>>>,
        app_handle: &Option<tauri::AppHandle>,
        paired_device_id: &Option<String>,
    ) {
        // Read ASR engine setting (use lock().await, not try_lock())
        let asr_engine = if let Some(ref store) = settings_store {
            let guard = store.lock().await;
            guard.get().asr_engine.clone()
        } else {
            return;
        };

        if asr_engine != "third_party" {
            return;
        }

        info!("[BLE] Third-party ASR detected, setting up shortcut + virtual mic");

        // Read third-party settings (hold lock briefly)
        let tp = if let Some(ref store) = settings_store {
            let guard = store.lock().await;
            guard.get().third_party_asr.clone()
        } else {
            warn!("[BLE] No settings store");
            return;
        };

        // Start virtual mic if configured
        if tp.use_virtual_mic {
            let (active, _) = crate::network::get_virtual_mic_info();
            if !active {
                info!("[BLE] Starting virtual mic for third-party ASR");
                match crate::virtual_mic::VirtualMicHandle::start("CABLE") {
                    Ok(queue) => {
                        crate::network::set_global_virtual_mic(queue);
                        info!("[BLE] Virtual mic started");
                    }
                    Err(e) => warn!("[BLE] Failed to start virtual mic: {}", e),
                }
            }
        }

        // Pre-delay (match WiFi path behavior)
        let delay = tp.pre_delay_ms;
        if delay > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }

        // Determine shortcut mode
        let mode = if tp.shortcut_mode.eq_ignore_ascii_case("toggle") {
            "toggle"
        } else {
            "hold"
        };

        // Press shortcut key to trigger third-party app
        if !tp.shortcut.is_empty() {
            let keys = crate::injection::parse_shortcut(&tp.shortcut);
            match keys {
                Ok(ref vk_codes) if !vk_codes.is_empty() => {
                    info!("[BLE] Pressing third-party shortcut: {} keys, mode={}", vk_codes.len(), mode);
                    crate::injection::shortcut_key_down(vk_codes);

                    if mode == "toggle" {
                        crate::injection::shortcut_key_up(vk_codes);
                        info!("[BLE] Toggle mode: shortcut tap released {:?}", vk_codes);
                    }

                    // Store shortcut keys in BLE pseudo-connection for later release
                    if let (Some(ref cm), Some(ref dev_id)) = (conn_mgr, paired_device_id) {
                        let ble_conn_id = format!("ble-{}", dev_id);
                        let conns = {
                            let cm_guard = cm.lock().await;
                            cm_guard.connections()
                        };
                        let mut conns_guard = conns.write().await;
                        if let Some(conn) = conns_guard.get_mut(&ble_conn_id) {
                            conn.third_party_shortcut_keys = Some(vk_codes.clone());
                            conn.third_party_shortcut_mode = Some(mode.to_string());
                        }
                    }
                }
                Ok(_) => warn!("[BLE] Shortcut parsed to empty key list"),
                Err(e) => warn!("[BLE] Failed to parse shortcut '{}': {}", tp.shortcut, e),
            }
        }

        // Emit listening-started without overlay (match WiFi third-party behavior)
        if let Some(ref handle) = app_handle {
            let _ = handle.emit("listening-started", crate::events::ListeningStartedEvent {
                session_id: format!("ble-{}", chrono::Utc::now().timestamp_millis()),
                device_name: None,
            });
            // Hide overlay for third-party ASR (same as WiFi path)
            let _ = handle.emit("overlay-state", crate::events::OverlayStateEvent {
                mode: String::new(),
                title: String::new(),
                text: String::new(),
            });
        }
    }

    /// On BLE audio session end, release third-party shortcut keys.
    async fn teardown_third_party_asr(
        conn_mgr: &Option<Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>>,
        paired_device_id: &Option<String>,
    ) {
        if let (Some(ref cm), Some(ref dev_id)) = (conn_mgr, paired_device_id) {
            let ble_conn_id = format!("ble-{}", dev_id);
            let conns = {
                let cm_guard = cm.lock().await;
                cm_guard.connections()
            };
            let mut conns_guard = conns.write().await;
            if let Some(conn) = conns_guard.get_mut(&ble_conn_id) {
                if let Some(ref keys) = conn.third_party_shortcut_keys.take() {
                    let mode = conn.third_party_shortcut_mode.as_deref();
                    if mode == Some("toggle") {
                        // Toggle mode: tap shortcut again to stop recording
                        crate::injection::shortcut_key_down(keys);
                        crate::injection::shortcut_key_up(keys);
                        info!("[BLE] Toggle mode: shortcut tapped again to stop {:?}", keys);
                    } else {
                        // Hold mode: release keys
                        crate::injection::shortcut_key_up(keys);
                        info!("[BLE] Releasing third-party shortcut keys {:?}", keys);
                    }
                }
                conn.third_party_shortcut_mode = None;
            }
        }
    }
}
