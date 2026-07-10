use crate::{asr, AppState, speech::HistoryItem};
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, PhysicalPosition, Position, State};
#[cfg(target_os = "macos")]
use tauri::path::BaseDirectory;
use std::net::UdpSocket;
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::info;

#[cfg(windows)]
use windows::Win32::Foundation::POINT;
#[cfg(windows)]
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITOR_DEFAULTTONEAREST, MONITORINFO,
};
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

#[cfg(target_os = "macos")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
}

#[cfg(target_os = "macos")]
use cocoa::base::id;
#[cfg(target_os = "macos")]
use objc::{class, msg_send, sel, sel_impl};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundDataRecord {
    pub id: String,
    pub timestamp: String,
    pub title: String,
    pub detail: String,
    pub category: String,  // "voice" | "pairing"
    pub severity: String,  // "info" | "warning" | "error"
}

#[derive(Debug, Clone, Serialize)]
pub struct OverlayAnchor {
    pub x: i32,
    pub y: i32,
    pub source: String,
}

const OVERLAY_BAR_WIDTH: i32 = 400; // 文本区最小宽度（短文本时的胶囊宽度）
const OVERLAY_BAR_MAX_WIDTH: i32 = 640; // 文本区最大宽度，超出换行，保证完整显示
const OVERLAY_BAR_HEIGHT: i32 = 52; // 单行最小高度
const OVERLAY_SHADOW_INSET: i32 = 16;
// overlay 窗口宽度恒定为「最大文本宽度 + 两侧阴影留白」，避免窗口宽度反向限制文本宽度；
// 高度随文本换行行数动态增长（由 resize_overlay 命令按测量到的胶囊高度调整）。
const OVERLAY_WIDTH: i32 = OVERLAY_BAR_MAX_WIDTH + OVERLAY_SHADOW_INSET * 2;
const OVERLAY_HEIGHT: i32 = OVERLAY_BAR_HEIGHT + OVERLAY_SHADOW_INSET * 2;
const OVERLAY_BOTTOM_OFFSET: i32 = 48;

#[derive(Debug, Clone, Serialize)]
pub struct AppDebugPaths {
    pub exe_path: String,
    pub bundle_path: Option<String>,
}

fn is_valid_local_ip(ip: &str) -> bool {
    // Filter out invalid/loopback/link-local IPs
    // Real network IPs (including 172.20.x.x, 192.168.x.x, 10.x.x.x) are accepted
    ip != "127.0.0.1"
        && ip != "0.0.0.0"
        && !ip.starts_with("127.")     // Loopback
        && !ip.starts_with("169.254.")  // Link-local (not routable)
}

fn is_private_ipv4(ip: &str) -> bool {
    ip.starts_with("10.")
        || ip.starts_with("192.168.")
        || ip.starts_with("172.16.")
        || ip.starts_with("172.17.")
        || ip.starts_with("172.18.")
        || ip.starts_with("172.19.")
        || ip.starts_with("172.20.")
        || ip.starts_with("172.21.")
        || ip.starts_with("172.22.")
        || ip.starts_with("172.23.")
        || ip.starts_with("172.24.")
        || ip.starts_with("172.25.")
        || ip.starts_with("172.26.")
        || ip.starts_with("172.27.")
        || ip.starts_with("172.28.")
        || ip.starts_with("172.29.")
        || ip.starts_with("172.30.")
        || ip.starts_with("172.31.")
}

fn is_likely_virtual_interface(name_lower: &str) -> bool {
    name_lower.contains("loopback")
        || name_lower.contains("isatap")
        || name_lower.contains("teredo")
        || name_lower.contains("vethernet")
        || name_lower.contains("hyper-v")
        || name_lower.contains("wsl")
        || name_lower.contains("docker")
        || name_lower.contains("virtual")
        || name_lower.contains("meta")
        || name_lower.contains("vmware")
        || name_lower.contains("virtualbox")
        || name_lower.contains("tap")
        || name_lower.contains("tun")
        || name_lower.contains("tunnel")
        || name_lower.contains("vpn")
        || name_lower.contains("tailscale")
        || name_lower.contains("zerotier")
        || name_lower.contains("wireguard")
        || name_lower.contains("ktconnect")
}

fn parse_interface_state_line(line: &str) -> Option<(String, bool)> {
    let trimmed = line.trim();
    let trimmed_lower = trimmed.to_lowercase();
    if !(trimmed_lower.starts_with("enabled")
        || trimmed_lower.starts_with("disabled")
        || trimmed_lower.starts_with("宸插惎鐢?")
        || trimmed_lower.starts_with("宸叉柇寮€"))
    {
        return None;
    }

    // netsh "show interface" output includes four columns and interface names can contain spaces.
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() < 4 {
        return None;
    }

    let is_connected = !trimmed_lower.contains("disconnected")
        && !trimmed_lower.contains("宸叉柇寮€");
    let name = tokens[3..].join(" ").trim().to_string();
    if name.is_empty() {
        return None;
    }
    Some((name, is_connected))
}

fn get_local_ip() -> Option<String> {
    // Try multiple methods to get a valid LAN IP, in order of preference

    // Method 1: Enumerate network interfaces (Windows) - most reliable
    info!("get_local_ip: trying enumerate_adapters");
    if let Some(ip) = enumerate_adapters() {
        info!("get_local_ip: enumerate_adapters returned: {}", ip);
        return Some(ip);
    }

    // Method 2: UDP socket connection (fallback, may return virtual IP)
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
        if socket.connect("8.8.8.8:80").is_ok() {
            if let Ok(ip) = socket.local_addr() {
                let ip_str = ip.ip().to_string();
                if is_valid_local_ip(&ip_str) {
                    info!("get_local_ip: found valid IP via UDP: {}", ip_str);
                    return Some(ip_str);
                } else {
                    info!("get_local_ip: UDP returned invalid IP: {}", ip_str);
                }
            }
        }
    }

    // Method 3: Try connecting to a different address (114.114.114.114 - DNS)
    if let Ok(socket) = UdpSocket::bind("0.0.0.0:0") {
        if socket.connect("114.114.114.114:80").is_ok() {
            if let Ok(ip) = socket.local_addr() {
                let ip_str = ip.ip().to_string();
                if is_valid_local_ip(&ip_str) {
                    info!("get_local_ip: found valid IP via 114.114.114.114: {}", ip_str);
                    return Some(ip_str);
                }
            }
        }
    }

    info!("get_local_ip: all methods failed");
    None
}

#[cfg(windows)]
fn enumerate_adapters() -> Option<String> {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x08000000;

    // First, get the list of interfaces with their admin states
    let interface_output = Command::new("netsh")
        .args(["interface", "show", "interface"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    // Build a map of interface name -> connected state
    let mut interface_connected: std::collections::HashMap<String, bool> = std::collections::HashMap::new();

    if let Ok(output) = interface_output {
        let stdout = String::from_utf8_lossy(&output.stdout);
        info!("netsh interface show interface output:\n{}", stdout);

        for line in stdout.lines() {
            if let Some((name, is_connected)) = parse_interface_state_line(line) {
                interface_connected.insert(name.clone(), is_connected);
                info!("Interface '{}' connected={} (robust parse)", name, is_connected);
                continue;
            }
            let trimmed = line.trim();
            let trimmed_lower = trimmed.to_lowercase();
            // Check for both English and Chinese states
            if trimmed_lower.starts_with("enabled") || trimmed_lower.starts_with("disabled")
                || trimmed_lower.starts_with("已启用") || trimmed_lower.starts_with("已断开")
            {
                // Check if connected (not disconnected)
                let is_connected = !trimmed_lower.contains("disconnected")
                    && !trimmed_lower.contains("已断开");

                // Extract interface name - it's typically at the end
                let name = trimmed.split_whitespace().last().unwrap_or("").trim().to_string();
                if !name.is_empty() {
                    interface_connected.insert(name.clone(), is_connected);
                    info!("Interface '{}' connected={}", name, is_connected);
                }
            }
        }
    }

    // Use netsh to get interface IP addresses
    let output = Command::new("netsh")
        .args(["interface", "ipv4", "show", "addresses"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    info!("netsh ipv4 show addresses output:\n{}", stdout);

    // Collect all valid interfaces with their info
    #[derive(Debug)]
    struct InterfaceInfo {
        name: String,
        ip: Option<String>,
        has_gateway: bool,
        interface_metric: u32,
        is_connected: bool,
    }

    let mut interfaces: Vec<InterfaceInfo> = Vec::new();
    let mut current_name = String::new();
    let mut current_ip: Option<String> = None;
    let mut current_gateway = false;
    let mut current_metric: u32 = u32::MAX;

    for line in stdout.lines() {
        let trimmed = line.trim();
        let trimmed_lower = trimmed.to_lowercase();

        // Interface name line
        let is_interface_line = trimmed.starts_with("Interface \"")
            || trimmed.starts_with("Interface '")
            || (trimmed.starts_with("接口 \"") && trimmed.contains("的配置"));

        if is_interface_line {
            // Save previous interface
            if !current_name.is_empty() && current_ip.is_some() {
                let is_connected = interface_connected.get(&current_name).copied().unwrap_or(true);
                interfaces.push(InterfaceInfo {
                    name: current_name.clone(),
                    ip: current_ip.clone(),
                    has_gateway: current_gateway,
                    interface_metric: current_metric,
                    is_connected,
                });
            }

            // Reset for new interface
            current_name = if let Some(start) = trimmed.find('"').map(|i| i + 1) {
                if let Some(end) = trimmed[start..].find('"') {
                    trimmed[start..start + end].to_string()
                } else {
                    String::new()
                }
            } else if let Some(start) = trimmed.find('\'').map(|i| i + 1) {
                if let Some(end) = trimmed[start..].find('\'') {
                    trimmed[start..start + end].to_string()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };

            current_ip = None;
            current_gateway = false;
            current_metric = u32::MAX;
            continue;
        }

        let name_lower = current_name.to_lowercase();

        // Skip obviously virtual interfaces and empty names
        if is_likely_virtual_interface(&name_lower) || current_name.is_empty() {
            continue;
        }

        // Check for Interface Metric
        if trimmed_lower.contains("interfacemetric") && trimmed.contains(':') {
            if let Some(metric_str) = trimmed.split(':').last().map(|s| s.trim()) {
                if let Ok(metric) = metric_str.parse::<u32>() {
                    current_metric = metric;
                }
            }
        }

        // Check for default gateway
        if (trimmed_lower.starts_with("default gateway") || trimmed_lower.starts_with("默认网关"))
            && trimmed.contains(':')
        {
            if let Some(gateway) = trimmed.split(':').last().map(|s| s.trim()) {
                if !gateway.is_empty() && gateway != "None" && !gateway.contains("::") {
                    current_gateway = true;
                }
            }
        }

        // Check for IP address
        if (trimmed_lower.starts_with("ip address") || trimmed_lower.starts_with("ip 地址"))
            && trimmed.contains(':')
        {
            if let Some(ip) = trimmed.split(':').last().map(|s| s.trim()) {
                if ip.contains('.') && !ip.starts_with("0.") && !ip.is_empty() && ip != "0.0.0.0" {
                    current_ip = Some(ip.to_string());
                }
            }
        }
    }

    // Don't forget the last interface
    if !current_name.is_empty() && current_ip.is_some() {
        let is_connected = interface_connected.get(&current_name).copied().unwrap_or(true);
        interfaces.push(InterfaceInfo {
            name: current_name,
            ip: current_ip,
            has_gateway: current_gateway,
            interface_metric: current_metric,
            is_connected,
        });
    }

    // Filter: only consider connected interfaces with gateways
    // Also filter out interfaces with virtual/benchmarking IPs (198.18.x.x)
    interfaces.retain(|i| {
        let ip_lower = i.ip.as_ref().unwrap_or(&String::new()).to_lowercase();
        i.has_gateway
            && i.is_connected
            && i.interface_metric != u32::MAX
            && !ip_lower.starts_with("198.18.")
            && !ip_lower.starts_with("198.19.")
    });

    info!("enumerate_adapters: found {} valid connected interfaces with gateways", interfaces.len());
    for (i, intf) in interfaces.iter().enumerate() {
        info!("  {}. '{}' - IP: {:?}, has_gateway: {}, metric: {}, connected: {}",
              i + 1, intf.name, intf.ip, intf.has_gateway, intf.interface_metric, intf.is_connected);
    }

    // Prefer private LAN IP + non-virtual interface, then metric.
    interfaces.sort_by_key(|i| {
        let ip = i.ip.as_deref().unwrap_or("");
        let private_rank = if is_private_ipv4(ip) { 0 } else { 1 };
        let virtual_rank = if is_likely_virtual_interface(&i.name.to_lowercase()) { 1 } else { 0 };
        (private_rank, virtual_rank, i.interface_metric)
    });

    // Select the interface with lowest metric (currently active network)
    if let Some(intf) = interfaces.first() {
        let ip = intf.ip.as_deref().unwrap_or("");
        info!(
            "enumerate_adapters: selected interface '{}' with IP {} (metric: {}, private_lan: {}, virtual_like: {})",
            intf.name,
            ip,
            intf.interface_metric,
            is_private_ipv4(ip),
            is_likely_virtual_interface(&intf.name.to_lowercase())
        );
        return intf.ip.clone();
    }

    info!("enumerate_adapters: no eligible interface found after filtering");
    None
}

/// Extract IPv4 address from an adapter block of ipconfig output
#[allow(dead_code)]
fn extract_ipv4_from_block(block: &str) -> Option<String> {
    for line in block.lines() {
        let trimmed = line.trim();
        if trimmed.contains("IPv4") && trimmed.contains(":") {
            if let Some(ip) = trimmed.split(':').last().map(|s| s.trim().to_string()) {
                if !ip.is_empty()
                    && ip != "0.0.0.0"
                    && !ip.starts_with("127.")
                    && !ip.starts_with("169.254.")
                    && !ip.starts_with("198.18.")
                    && !ip.starts_with("198.19.")
                {
                    return Some(ip);
                }
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn enumerate_adapters() -> Option<String> {
    let output = std::process::Command::new("ifconfig")
        .output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut best_ip: Option<String> = None;
    let mut current_if_name = String::new();
    let mut current_is_up = false;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if !line.starts_with(char::is_whitespace) && trimmed.contains(':') {
            current_is_up = false;
            if let Some(name) = trimmed.split(':').next() {
                let name = name.trim();
                if name == "lo0" || name.starts_with("utun") || name.starts_with("bridge") || name.starts_with("awdl") || name.starts_with("llw") || name.starts_with("anpi") {
                    continue;
                }
                current_if_name = name.to_string();
            }
            continue;
        }
        if trimmed.contains("status") && trimmed.contains("active") {
            current_is_up = true;
        }
        if current_is_up && trimmed.contains("inet ") {
            if let Some(ip_part) = trimmed.split("inet ").nth(1) {
                let ip = ip_part.split_whitespace().next().unwrap_or("").trim();
                if !ip.is_empty() && !ip.starts_with("127.") && !ip.starts_with("169.254.") {
                    best_ip = Some(ip.to_string());
                    info!("enumerate_adapters (macOS): found IP {} on {}", ip, current_if_name);
                }
            }
        }
    }
    best_ip.or_else(|| local_ip_address::local_ip().ok().map(|ip| ip.to_string()))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn enumerate_adapters() -> Option<String> {
    local_ip_address::local_ip().ok().map(|ip| ip.to_string())
}

fn get_hostname() -> String {
    hostname::get()
        .map(|h| h.to_string_lossy().to_string())
        .unwrap_or_else(|_| "VoiceMind".to_string())
}

fn build_pairing_qr_payload(ip: Option<&str>, port: u16, code: &str) -> Result<String, String> {
    let ip = ip.ok_or_else(|| "Unable to determine local IP address".to_string())?;
    let device_name = get_hostname();
    let platform = if cfg!(target_os = "macos") { "mac" } else if cfg!(windows) { "windows" } else { "linux" };
    let device_id = format!("{}-{}", platform, device_name.to_lowercase().replace(' ', "-"));
    info!(
        "build_pairing_qr_payload: ip={}, port={}, code={}, device_name={}, device_id={}",
        ip, port, code, device_name, device_id
    );

    serde_json::to_string(&serde_json::json!({
        "ip": ip,
        "port": port,
        "deviceId": device_id,
        "deviceName": device_name,
        "pairingCode": code
    }))
    .map_err(|e| format!("Failed to serialize QR payload: {}", e))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AsrConfig {
    pub provider: String,
    pub app_id: String,
    #[serde(alias = "access_key_id")]
    pub access_key: String,
    #[serde(default)]
    pub access_key_secret: String,
    #[serde(alias = "cluster")]
    pub resource_id: String,
    pub asr_language: String,
    #[serde(default)]
    pub auth_mode: String, // "new" = 新版单 API Key；其它/空 = 旧版
    #[serde(default)]
    pub api_key: String, // 新版控制台单个 API Key
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairingQRCode {
    pub qr_content: String,
    pub pairing_code: String,
    pub expires_in: u64,
    pub ip: Option<String>,
    pub port: u16,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct PairedDevice {
    pub id: String,
    pub name: String,
    pub last_seen: Option<String>,
    /// "wifi" or "ble"
    pub transport: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ConnectionStatus {
    pub connected: bool,
    pub name: Option<String>,
    pub device_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    /// True while an audio/ASR session is active on this connection. The
    /// frontend polls `get_connection_status` every 2s and uses this field to
    /// self-heal stuck "正在发送语音" state when a `listening-stopped` event
    /// is missed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listening: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairingStatus {
    pub is_pairing_mode: bool,
    pub current_code: Option<String>,
    pub is_locked: bool,
    pub lockout_remaining_secs: Option<u64>,
    pub remaining_attempts: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StartPairingResult {
    pub success: bool,
    pub pairing_code: String,
    pub qr_content: String,
    pub message: Option<String>,
    pub ip: Option<String>,
    pub port: u16,
    /// Seconds until the pairing code expires. Frontend uses this to drive its
    /// countdown and trigger an auto-refresh at 0.
    pub expires_in: u64,
}

#[tauri::command]
pub async fn get_pairing_qr_code(state: State<'_, AppState>) -> Result<PairingQRCode, String> {
    let mut manager = state.pairing_manager.lock().await;

    if manager.is_locked() {
        return Err("Too many failed attempts. Please try again later.".to_string());
    }

    manager.start_pairing_mode();

    let code = manager.get_current_code();
    let port = manager.get_port();
    let expires_in = manager.code_validity_secs();
    let ip = get_local_ip();
    info!(
        "get_pairing_qr_code: pairing_mode={}, code={}, port={}, selected_ip={:?}",
        manager.is_pairing_mode(),
        code,
        port,
        ip
    );
    
    let qr_content = build_pairing_qr_payload(ip.as_deref(), port, &code)?;

    use qrcode::QrCode;
    use qrcode::render::svg;
    
    let qr_code = QrCode::new(qr_content.as_bytes())
        .map_err(|e| format!("Failed to generate QR code: {}", e))?;
    
    let svg_string = qr_code.render::<svg::Color>()
        .min_dimensions(200, 200)
        .build();
    
    let base64_image = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        svg_string.as_bytes()
    );

    Ok(PairingQRCode {
        qr_content: format!("data:image/svg+xml;base64,{}", base64_image),
        pairing_code: code,
        expires_in,
        ip: ip.clone(),
        port,
    })
}

#[tauri::command]
pub async fn start_pairing(state: State<'_, AppState>) -> Result<StartPairingResult, String> {
    let mut manager = state.pairing_manager.lock().await;

    if manager.is_locked() {
        let remaining = manager.get_lockout_remaining_secs().unwrap_or(0);
        return Ok(StartPairingResult {
            success: false,
            pairing_code: String::new(),
            qr_content: String::new(),
            message: Some(format!("Too many failed attempts. Try again in {} seconds.", remaining)),
            ip: None,
            port: 0,
            expires_in: 0,
        });
    }

    manager.start_pairing_mode();

    let code = manager.get_current_code();
    let port = manager.get_port();
    let ip = get_local_ip();
    
    let qr_content = build_pairing_qr_payload(ip.as_deref(), port, &code)?;

    use qrcode::QrCode;
    use qrcode::render::svg;
    
    let qr_code = QrCode::new(qr_content.as_bytes())
        .map_err(|e| format!("Failed to generate QR code: {}", e))?;
    
    let svg_string = qr_code.render::<svg::Color>()
        .min_dimensions(200, 200)
        .build();
    
    let base64_image = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        svg_string.as_bytes()
    );

    tracing::info!("Start pairing - generated code: {}, ip: {:?}, port: {}", code, ip, port);
    if let Some(selected_ip) = ip.as_deref() {
        tracing::info!(
            "Start pairing network diagnostic - selected_ip={}, private_lan={}",
            selected_ip,
            is_private_ipv4(selected_ip)
        );
    }
    tracing::info!("QR content length: {}", qr_content.len());

    Ok(StartPairingResult {
        success: true,
        pairing_code: code,
        qr_content: format!("data:image/svg+xml;base64,{}", base64_image),
        message: None,
        ip: ip.clone(),
        port,
        expires_in: manager.code_validity_secs(),
    })
}

#[tauri::command]
pub async fn stop_pairing(state: State<'_, AppState>) -> Result<(), String> {
    let mut manager = state.pairing_manager.lock().await;
    manager.stop_pairing_mode();
    Ok(())
}

#[tauri::command]
pub async fn start_listening(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let conn_mgr = state.connection_manager.lock().await;
    let session_id = conn_mgr.start_listening().await?;
    tracing::info!("Start listening requested, session: {}", session_id);
    Ok(serde_json::json!({
        "success": true,
        "session_id": session_id,
        "message": null
    }))
}

#[tauri::command]
pub async fn stop_listening(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let conn_mgr = state.connection_manager.lock().await;
    let session_id = conn_mgr.stop_listening().await?;
    tracing::info!("Stop listening requested, session: {}", session_id);
    Ok(serde_json::json!({
        "success": true,
        "session_id": session_id,
        "message": null
    }))
}

#[tauri::command]
pub async fn get_listening_status(state: State<'_, AppState>) -> Result<bool, String> {
    let manager = state.connection_manager.lock().await;
    let status = manager.get_connected_device().await;
    Ok(status.is_some())
}

// ===========================================================================
// Global recording hotkey + local-microphone recognition
// ===========================================================================

/// Holds the live local-mic capture for the duration of a hotkey-triggered
/// recognition session. Managed via `app.manage`.
pub struct LocalMicSession {
    pub capture: Mutex<Option<crate::local_mic::LocalMicCapture>>,
}

impl LocalMicSession {
    pub fn new() -> Self {
        Self {
            capture: Mutex::new(None),
        }
    }
}

/// Save the global recording hotkey + mode and re-register it live.
#[tauri::command]
pub async fn set_hotkey(
    hotkey: String,
    mode: String,
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    {
        let mut store = state.settings_store.lock().await;
        store.set_local_mic_hotkey(hotkey.clone())?;
        store.set_local_mic_hotkey_mode(mode.clone())?;
    }
    // Re-register the hotkey. HotkeyManager is managed as Tauri state.
    if let Some(mgr) = app.try_state::<std::sync::Mutex<crate::hotkey_manager::HotkeyManager>>()
    {
        let mode_val = crate::hotkey_manager::HotkeyMode::from_str(&mode);
        let mut guard = mgr.lock().map_err(|e| e.to_string())?;
        guard.reconfigure(&hotkey, mode_val)?;
    }
    Ok(())
}

/// Enable/disable the global hotkey feature. When disabling, unregister.
#[tauri::command]
pub async fn set_hotkey_enabled(
    enabled: bool,
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    let hotkey;
    let mode;
    {
        let mut store = state.settings_store.lock().await;
        store.set_local_mic_enabled(enabled)?;
        hotkey = store.get_local_mic_hotkey();
        mode = store.get_local_mic_hotkey_mode();
    }
    if let Some(mgr) = app.try_state::<std::sync::Mutex<crate::hotkey_manager::HotkeyManager>>()
    {
        let mode_val = crate::hotkey_manager::HotkeyMode::from_str(&mode);
        let mut guard = mgr.lock().map_err(|e| e.to_string())?;
        if enabled {
            guard.reconfigure(&hotkey, mode_val)?;
        } else {
            guard.reconfigure("", mode_val)?;
        }
    }
    Ok(())
}

/// Persist the preferred local-mic input device name.
#[tauri::command]
pub async fn set_local_mic_device(
    device: String,
    state: State<'_, AppState>,
) -> Result<(), String> {
    let mut store = state.settings_store.lock().await;
    store.set_local_mic_device(device)
}

/// List available audio input devices for the settings UI.
#[tauri::command]
pub async fn list_audio_input_devices() -> Result<Vec<String>, String> {
    crate::local_mic::list_input_devices()
}

/// Start a local-microphone recognition session: create a synthetic
/// connection, fire audioStart through the standard ASR pipeline, and begin
/// capturing from the configured input device. The session is owned by
/// [`LocalMicSession`] and stopped by [`stop_local_recognition`].
#[tauri::command]
pub async fn start_local_recognition(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<String, String> {
    use crate::local_mic::LOCAL_MIC_CONN_ID;

    // Read settings: device + chosen ASR engine. The "local" system speech
    // engine can't run a live local-mic session, so fall back to a
    // file/stream-capable engine. "third_party" routes through the virtual-mic
    // + shortcut path in handle_audio_start, so it is left as-is here.
    let (device, mut engine) = {
        let store = state.settings_store.lock().await;
        let s = store.get();
        (s.local_mic_device.clone(), s.asr_engine.clone())
    };
    if engine == "local" {
        // Prefer qwen3_onnx, then sensevoice, then cloud for live capture.
        let onnx_loaded = state
            .qwen3_onnx_engine
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);
        let sense_loaded = state
            .sensevoice_engine
            .lock()
            .map(|g| g.is_some())
            .unwrap_or(false);
        let original = engine.clone();
        engine = if onnx_loaded {
            "qwen3_onnx".to_string()
        } else if sense_loaded {
            "sensevoice".to_string()
        } else {
            "qwen3_onnx".to_string()
        };
        tracing::info!(
            "[LocalMic] ASR engine '{}' not usable for live local mic; falling back to '{}'",
            original,
            engine
        );
    }

    // If the chosen engine differs from the stored one, temporarily set it so
    // handle_audio_start picks the right branch. We restore on stop.
    {
        let mut store = state.settings_store.lock().await;
        let cur = store.get().asr_engine.clone();
        if cur != engine {
            tracing::info!("[LocalMic] Temporarily switching asr_engine {} -> {}", cur, engine);
            store.set_asr_engine_for_local_mic(&engine)?;
        }
    }

    let conn_mgr = state.connection_manager.clone();

    // Ensure a synthetic connection exists (idempotent).
    {
        let mgr = conn_mgr.lock().await;
        mgr.create_local_mic_connection(LOCAL_MIC_CONN_ID).await?;
    }

    // Begin the ASR session via the standard pipeline.
    let session_id = format!("local-{}", uuid::Uuid::new_v4());
    {
        let mgr = conn_mgr.lock().await;
        mgr.process_ble_audio_start(LOCAL_MIC_CONN_ID, session_id.clone(), 16000, 1)
            .await?;
    }

    // Start capturing.
    let capture = crate::local_mic::LocalMicCapture::start(&device, conn_mgr.clone())
        .map_err(|e| {
            // Roll back the session start on capture failure.
            let conn_mgr = conn_mgr.clone();
            let session_id = session_id.clone();
            tauri::async_runtime::spawn(async move {
                let mgr = conn_mgr.lock().await;
                let _ = mgr
                    .process_ble_audio_end(LOCAL_MIC_CONN_ID, session_id)
                    .await;
                let _ = mgr.remove_local_mic_connection(LOCAL_MIC_CONN_ID).await;
            });
            e
        })?;

    if let Some(session) = app.try_state::<LocalMicSession>() {
        let mut guard = session.capture.lock().await;
        *guard = Some(capture);
    }

    tracing::info!("[LocalMic] recognition started, session {}", session_id);
    Ok(session_id)
}

/// Stop the active local-microphone recognition session: stop capture, fire
/// audioEnd so the ASR engine finalizes + injects the text, then tear down
/// the synthetic connection.
#[tauri::command]
pub async fn stop_local_recognition(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    use crate::local_mic::LOCAL_MIC_CONN_ID;

    // Stop capture first so no more audio is fed after audioEnd.
    if let Some(session) = app.try_state::<LocalMicSession>() {
        let mut guard = session.capture.lock().await;
        if let Some(mut capture) = guard.take() {
            capture.stop();
        }
    }

    // End the ASR session: handle_audio_end finalizes the engine, injects text,
    // saves history, and hides the overlay. We don't gate on is_local_mic_listening
    // because a fast PTT release could race the still-in-flight start; calling
    // audio_end on a not-yet-Listening (or already-Paired) connection is safe.
    let sid = {
        let mgr = state.connection_manager.lock().await;
        mgr.current_session_id_for(LOCAL_MIC_CONN_ID)
            .await
            .unwrap_or_else(|| format!("local-{}", uuid::Uuid::new_v4()))
    };
    {
        let mgr = state.connection_manager.lock().await;
        let _ = mgr
            .process_ble_audio_end(LOCAL_MIC_CONN_ID, sid)
            .await;
    }
    // Restore the user's ASR engine if we temporarily switched it.
    {
        let mut store = state.settings_store.lock().await;
        store.restore_asr_engine_after_local_mic()?;
    }
    // Remove the synthetic connection (best-effort; the end handler may
    // already be running async).
    {
        let mgr = state.connection_manager.lock().await;
        let _ = mgr.remove_local_mic_connection(LOCAL_MIC_CONN_ID).await;
    }

    tracing::info!("[LocalMic] recognition stopped");
    Ok(())
}

#[tauri::command]
pub async fn start_service(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let mut conn_mgr = state.connection_manager.lock().await;
    let settings = state.settings_store.lock().await;
    let port = settings.get().server_port;
    drop(settings);

    let pairing_mgr = state.pairing_manager.clone();
    let history_store = state.history_store.clone();
    let asr_provider = state.asr_provider.clone();
    let settings_store = state.settings_store.clone();
    conn_mgr.start_server(port, pairing_mgr, history_store, asr_provider, settings_store).await?;
    tracing::info!("Service started on port {}", port);
    Ok(serde_json::json!({ "success": true, "port": port }))
}

#[tauri::command]
pub async fn stop_service(state: State<'_, AppState>) -> Result<serde_json::Value, String> {
    let mut conn_mgr = state.connection_manager.lock().await;
    conn_mgr.stop_server().await?;
    tracing::info!("Service stopped");
    Ok(serde_json::json!({ "success": true }))
}

#[tauri::command]
pub async fn get_service_status(state: State<'_, AppState>) -> Result<bool, String> {
    let conn_mgr = state.connection_manager.lock().await;
    Ok(conn_mgr.is_running())
}

#[tauri::command]
pub async fn get_pairing_status(state: State<'_, AppState>) -> Result<PairingStatus, String> {
    let mut manager = state.pairing_manager.lock().await;

    Ok(PairingStatus {
        is_pairing_mode: manager.is_pairing_mode(),
        current_code: if manager.is_pairing_mode() { Some(manager.get_current_code()) } else { None },
        is_locked: manager.is_locked(),
        lockout_remaining_secs: manager.get_lockout_remaining_secs(),
        remaining_attempts: manager.get_remaining_attempts(),
    })
}

#[tauri::command]
pub async fn confirm_pairing(state: State<'_, AppState>, device_id: String, device_name: String) -> Result<bool, String> {
    let mut manager = state.pairing_manager.lock().await;

    // Verify there's a pending device
    if !manager.is_pairing_mode() {
        return Err("Not in pairing mode".to_string());
    }

    manager.confirm_pairing(&device_id, &device_name, "wifi");
    Ok(true)
}

#[tauri::command]
pub async fn get_paired_devices(state: State<'_, AppState>) -> Result<Vec<PairedDevice>, String> {
    let mut manager = state.pairing_manager.lock().await;
    manager.reload_paired_devices();
    let devices = manager.get_paired_devices();
    tracing::info!("Returning {} paired devices", devices.len());
    Ok(devices)
}

#[tauri::command]
pub async fn remove_paired_device(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let mut manager = state.pairing_manager.lock().await;
    manager.remove_device(&id);
    Ok(())
}

#[tauri::command]
pub async fn get_connection_status(state: State<'_, AppState>) -> Result<Option<ConnectionStatus>, String> {
    // Check BLE connection first — if a BLE device is connected/paired, report that
    if let crate::ble::BleState::Connected { device_name } = state.ble_manager.state() {
        // Look up the BLE pseudo-connection's real listening state so the
        // frontend can self-heal a stuck "正在发送语音" via polling.
        let listening = {
            let manager = state.connection_manager.lock().await;
            manager.get_listening_for_transport("ble").await
        };
        return Ok(Some(ConnectionStatus {
            connected: true,
            name: Some(device_name),
            device_id: None,
            transport: Some("ble".into()),
            listening,
        }));
    }
    // Fall back to TCP connection manager
    let manager = state.connection_manager.lock().await;
    Ok(manager.get_connected_device().await)
}

#[tauri::command]
pub async fn get_history(state: State<'_, AppState>) -> Result<Vec<HistoryItem>, String> {
    let store = state.history_store.lock().await;
    Ok(store.get_all())
}

#[tauri::command]
pub async fn get_usage_stats(
    state: State<'_, AppState>,
    range: String,
) -> Result<crate::stats::UsageStats, String> {
    let range = crate::stats::parse_range(&range)?;
    let store = state.history_store.lock().await;
    let items = store.get_all();
    Ok(crate::stats::compute_usage_stats(&items, range))
}

#[tauri::command]
pub async fn clear_history(state: State<'_, AppState>) -> Result<(), String> {
    let mut store = state.history_store.lock().await;
    store.clear();
    Ok(())
}

#[tauri::command]
pub async fn delete_history_item(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let mut store = state.history_store.lock().await;
    store.delete(&id);
    Ok(())
}

fn ensure_history_virtual_mic_ready() -> Result<String, String> {
    let (active, device) = crate::network::get_virtual_mic_info();
    if active {
        info!(
            "Third-party re-recognition: virtual mic ready, device={}",
            device
        );
        return Ok(device);
    }

    let queue = crate::virtual_mic::VirtualMicHandle::start("CABLE")
        .map_err(|e| format!("Failed to start virtual mic: {}", e))?;
    crate::network::set_global_virtual_mic(queue);

    let (active, device) = crate::network::get_virtual_mic_info();
    if !active {
        return Err("Failed to start virtual mic: queue is not running".to_string());
    }

    info!(
        "Third-party re-recognition: virtual mic ready, device={}",
        device
    );
    Ok(device)
}

#[cfg(target_os = "macos")]
fn create_history_native_text_sink(app: &tauri::AppHandle) -> Option<usize> {
    let (tx, rx) = std::sync::mpsc::channel::<Option<usize>>();
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        let result = if let Some(window) = app_handle.get_webview_window("main") {
            if let Ok(ns_view) = window.ns_view() {
                unsafe {
                    let sink = crate::platform::create_native_text_sink(ns_view as cocoa::base::id);
                    if sink == cocoa::base::nil {
                        None
                    } else {
                        Some(sink as usize)
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let _ = tx.send(result);
    });
    match rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(ptr) => {
            if ptr.is_some() {
                info!("Native text sink created on main thread");
            } else {
                info!("Native text sink creation returned nil, will use clipboard fallback");
            }
            ptr
        }
        Err(e) => {
            info!("Native text sink creation timed out or failed: {}", e);
            None
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn create_history_native_text_sink(_app: &tauri::AppHandle) -> Option<usize> {
    None
}

#[cfg(target_os = "macos")]
fn poll_history_native_text_sink(app: &tauri::AppHandle, ptr: usize) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel::<Option<String>>();
    let _ = app.run_on_main_thread(move || {
        let result = unsafe { crate::platform::poll_native_text_sink(ptr as cocoa::base::id) };
        let _ = tx.send(result);
    });
    match rx.recv_timeout(std::time::Duration::from_secs(3)) {
        Ok(text) => text,
        Err(_) => {
            info!("Third-party re-recognition: text sink poll timed out");
            None
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn poll_history_native_text_sink(_app: &tauri::AppHandle, _ptr: usize) -> Option<String> {
    None
}

#[cfg(target_os = "macos")]
fn remove_history_native_text_sink(app: &tauri::AppHandle, ptr: usize) {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let _ = app.run_on_main_thread(move || {
        unsafe {
            crate::platform::remove_native_text_sink(ptr as cocoa::base::id);
        }
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(std::time::Duration::from_secs(3));
}

#[cfg(not(target_os = "macos"))]
fn remove_history_native_text_sink(_app: &tauri::AppHandle, _ptr: usize) {}

#[cfg(target_os = "macos")]
fn start_history_keyboard_capture(app: &tauri::AppHandle) -> bool {
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    let _ = app.run_on_main_thread(move || {
        let result = crate::platform::start_keyboard_capture();
        let _ = tx.send(result);
    });
    rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(false)
}

#[cfg(not(target_os = "macos"))]
fn start_history_keyboard_capture(_app: &tauri::AppHandle) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn stop_history_keyboard_capture_text(app: &tauri::AppHandle) -> String {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let _ = app.run_on_main_thread(move || {
        let text = crate::platform::stop_keyboard_capture_text();
        let _ = tx.send(text);
    });
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .unwrap_or_default()
}

#[cfg(not(target_os = "macos"))]
fn stop_history_keyboard_capture_text(_app: &tauri::AppHandle) -> String {
    String::new()
}

#[tauri::command]
pub async fn recognize_history_third_party(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<Option<String>, String> {
    // 1. Read audio from history
    let audio_path = {
        let store = state.history_store.lock().await;
        let record = store.get(&id).ok_or_else(|| "History record not found".to_string())?;
        record.audio_path.ok_or_else(|| "History record has no audio file".to_string())?
    };

    // 2. Read third-party active profile
    let tp_settings = {
        let settings = state.settings_store.lock().await;
        settings.get_active_third_party_profile().unwrap_or_else(|| {
            crate::settings::ThirdPartyProfile {
                id: String::new(),
                name: "Third-party ASR".into(),
                shortcut: "右 Alt".into(),
                shortcut_mode: "hold".into(),
                pre_delay_ms: 100,
                use_virtual_mic: true,
                builtin: false,
            }
        })
    };

    if tp_settings.shortcut.is_empty() {
        return Err("Third-party ASR shortcut not configured".to_string());
    }

    let use_virtual_mic_for_history = true;

    // 3. Start the virtual mic producer before routing the system default input.
    if use_virtual_mic_for_history {
        ensure_history_virtual_mic_ready()?;
    }

    // 4. Route system default input to the virtual mic if needed.
    //    Third-party input methods such as Doubao usually listen to the system
    //    default microphone, so history re-recognition must temporarily make
    //    VoiceMind Mic the default input before the shortcut starts recording.
    let default_input_guard = {
        #[cfg(target_os = "macos")]
        {
            if use_virtual_mic_for_history {
                let guard = crate::platform::switch_default_input_to_virtual_mic()?;
                if let Some(ref guard) = guard {
                    info!(
                        "Third-party re-recognition: default input guard active, previous={}",
                        guard.previous_device_name()
                    );
                }
                guard
            } else {
                None
            }
        }
        #[cfg(not(target_os = "macos"))]
        { None::<()> }
    };

    // 5. Read and parse WAV file
    let wav_bytes = std::fs::read(&audio_path)
        .map_err(|e| format!("Failed to read audio: {}", e))?;
    let pcm_start = find_pcm_start(&wav_bytes)?;
    let wav_info = parse_wav_header(&wav_bytes)?;
    let pcm_data = &wav_bytes[pcm_start..];

    // 6. Convert to virtual mic format (48kHz mono)
    let converted = crate::network::convert_pcm16_to_virtual_mic_format(
        pcm_data, wav_info.sample_rate, wav_info.channels,
    );
    if converted.is_empty() {
        return Err("History audio is empty after conversion".to_string());
    }

    // 7. Parse shortcut and press key down
    let keys = crate::injection::parse_shortcut(&tp_settings.shortcut)
        .map_err(|e| format!("Failed to parse shortcut: {}", e))?;
    let saved_clipboard = crate::platform::get_clipboard_text().unwrap_or_default();

    // 8. Prepare a native text sink so third-party input methods (Doubao, etc.)
    //    can inject recognized text through the macOS responder chain. This is
    //    created only after preflight work succeeds so error paths do not leave
    //    hidden focus targets or keyboard captures behind.
    let native_text_sink_ptr = create_history_native_text_sink(&app);

    // 8b. Capture text typed by input methods that simulate keyboard input
    //     instead of inserting through the native responder chain.
    let has_keyboard_capture = start_history_keyboard_capture(&app);

    let delay = tp_settings.pre_delay_ms;
    if delay > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
    }

    let mode = tp_settings.shortcut_mode.to_lowercase();
    crate::injection::shortcut_key_down(&keys);
    info!("Third-party re-recognition: shortcut key_down, mode={}", mode);

    if mode == "toggle" {
        crate::injection::shortcut_key_up(&keys);
        info!("Third-party re-recognition: toggle tap released");
    }

    tokio::time::sleep(std::time::Duration::from_millis(120)).await;

    // 9. Feed the saved history audio to the virtual mic in real-time chunks.
    let chunk_size = 4800; // ~50ms of 48kHz 16-bit mono
    let mut pushed_bytes = 0usize;
    let mut pushed_chunks = 0usize;
    let mut playback_error: Option<String> = None;
    for chunk in converted.chunks(chunk_size) {
        let accepted = crate::network::push_to_virtual_mic(chunk);
        if accepted == 0 {
            playback_error = Some(
                "History audio was not accepted by the virtual microphone".to_string(),
            );
            break;
        }

        pushed_bytes += accepted;
        pushed_chunks += 1;
        if pushed_chunks == 1 {
            info!(
                "Third-party re-recognition: first history audio chunk sent to virtual mic, input={} bytes @{}Hz/{}ch, output={} bytes @{}Hz/1ch",
                pcm_data.len(),
                wav_info.sample_rate,
                wav_info.channels,
                accepted,
                crate::network::VIRTUAL_MIC_SAMPLE_RATE
            );
        }

        let chunk_samples = accepted / 2;
        let chunk_duration_ms = ((chunk_samples as u64 * 1000)
            / crate::network::VIRTUAL_MIC_SAMPLE_RATE as u64)
            .max(10);
        tokio::time::sleep(std::time::Duration::from_millis(chunk_duration_ms)).await;
    }

    if pushed_bytes == 0 && playback_error.is_none() {
        playback_error = Some(
            "History audio was not accepted by the virtual microphone".to_string(),
        );
    }
    if playback_error.is_none() {
        info!(
            "Third-party re-recognition: history audio sent to virtual mic, total={} bytes, chunks={}",
            pushed_bytes, pushed_chunks
        );
    }

    // 10. Wait a bit for the last audio to be consumed
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // 11. Release shortcut (hold mode)
    if mode != "toggle" {
        crate::injection::shortcut_key_up(&keys);
        info!("Third-party re-recognition: shortcut key_up");
    } else {
        // Toggle mode: tap again to stop
        crate::injection::shortcut_key_down(&keys);
        crate::injection::shortcut_key_up(&keys);
        info!("Third-party re-recognition: toggle tap to stop");
    }

    info!("Third-party re-recognition: audio playback complete for {}", id);

    if let Some(error) = playback_error {
        if let Some(ptr) = native_text_sink_ptr {
            remove_history_native_text_sink(&app, ptr);
        }
        if has_keyboard_capture {
            let _ = stop_history_keyboard_capture_text(&app);
        }
        drop(default_input_guard);
        return Err(error);
    }

    // Wait for the third-party input method to finish recognition.
    // 豆包 does streaming recognition + final optimization, which can take
    // several seconds after audio ends. We poll the native text sink
    // multiple times to capture text whenever it appears.
    let mut captured_text: Option<String> = None;

    // Poll native NSTextView for committed input method text.
    // Total poll window: ~10 seconds (5 attempts × 2s interval)
    if let Some(ptr) = native_text_sink_ptr {
        for attempt in 0..5 {
            // Initial 3s wait, then 2s between polls
            let wait_ms = if attempt == 0 { 3000 } else { 2000 };
            tokio::time::sleep(std::time::Duration::from_millis(wait_ms)).await;

            if let Some(text) = poll_history_native_text_sink(&app, ptr) {
                info!(
                    "Third-party re-recognition: captured text on attempt {} ({} chars)",
                    attempt + 1,
                    text.len()
                );
                captured_text = Some(text);
                break;
            } else {
                info!(
                    "Third-party re-recognition: text sink still empty on attempt {}",
                    attempt + 1
                );
            }
        }

        // Clean up: remove the text field from the view hierarchy
        remove_history_native_text_sink(&app, ptr);
    }

    // Always stop CGEvent keyboard capture, even when NSTextView already caught
    // the result. Leaving the tap alive can steal later recognition attempts.
    let keyboard_capture_text = if has_keyboard_capture {
        stop_history_keyboard_capture_text(&app)
    } else {
        String::new()
    };

    // Fallback 1: use CGEvent keyboard text if the native text sink stayed empty.
    if captured_text.is_none() && !keyboard_capture_text.is_empty() {
        info!(
            "Third-party re-recognition: CGEvent keyboard capture got {} chars",
            keyboard_capture_text.len()
        );
        captured_text = Some(keyboard_capture_text);
    }

    // Fallback 2: check clipboard for changes
    if captured_text.is_none() {
        for i in 0..4 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            if let Some(current) = crate::platform::get_clipboard_text() {
                if !current.trim().is_empty() && current != saved_clipboard {
                    info!("Third-party re-recognition: detected clipboard text on check {} ({} chars)", i + 1, current.len());
                    captured_text = Some(current);
                    break;
                }
            }
        }
    }

    // Diagnostic summary: log which mechanism (if any) captured text
    info!(
        "Third-party re-recognition: result = {} (sources checked: NSTextView, CGEvent tap, clipboard)",
        if captured_text.is_some() { format!("captured {} chars", captured_text.as_ref().unwrap().len()) } else { "NONE".to_string() }
    );

    drop(default_input_guard);

    if let Some(text) = captured_text {
        let mut store = state.history_store.lock().await;
        store.update_text(&id, text.clone());
        Ok(Some(text))
    } else {
        Ok(None)
    }
}

#[tauri::command]
pub async fn update_history_text(state: State<'_, AppState>, id: String, text: String) -> Result<(), String> {
    let mut store = state.history_store.lock().await;
    store.update_text(&id, text);
    Ok(())
}


#[derive(Debug, Clone, Serialize)]
pub struct HistoryAudioData {
    pub data_url: String,
    pub bytes: usize,
    pub duration_ms: Option<u64>,
}

const HISTORY_PLAYBACK_TARGET_PEAK: i32 = 26_000;
const HISTORY_PLAYBACK_MAX_GAIN: f32 = 80.0;

#[derive(Debug, Clone)]
struct WavInfo {
    data_bytes: usize,
    duration_ms: Option<u64>,
}

fn read_history_wav_info(path: &str) -> Result<WavInfo, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Failed to read audio: {}", e))?;
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("Invalid WAV audio file".to_string());
    }

    let mut offset = 12usize;
    let mut sample_rate = 0u32;
    let mut channels = 0u32;
    let mut bits_per_sample = 0u16;
    let mut pcm_len = 0usize;
    let mut found_data = false;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_len = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let data_start = offset + 8;
        let data_end = data_start.saturating_add(chunk_len).min(bytes.len());

        if chunk_id == b"fmt " && data_end >= data_start + 16 {
            channels = u16::from_le_bytes(bytes[data_start + 2..data_start + 4].try_into().unwrap()) as u32;
            sample_rate = u32::from_le_bytes(bytes[data_start + 4..data_start + 8].try_into().unwrap());
            bits_per_sample = u16::from_le_bytes(bytes[data_start + 14..data_start + 16].try_into().unwrap());
        } else if chunk_id == b"data" {
            pcm_len = data_end - data_start;
            found_data = true;
            break;
        }

        offset = data_start + chunk_len + (chunk_len % 2);
    }

    if !found_data {
        return Err("WAV file missing data chunk".to_string());
    }
    if sample_rate == 0 || channels == 0 || bits_per_sample != 16 {
        return Err("Only 16-bit PCM WAV audio is supported".to_string());
    }

    Ok(WavInfo {
        data_bytes: bytes.len(),
        duration_ms: Some((pcm_len as u64 * 1000) / (sample_rate as u64 * channels as u64 * 2)),
    })
}

fn normalize_history_playback_wav(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("Invalid WAV audio file".to_string());
    }

    let mut offset = 12usize;
    let mut bits_per_sample = 0u16;
    let mut data_start = None;
    let mut data_len = 0usize;

    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_len = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let chunk_start = offset + 8;
        let chunk_end = chunk_start.saturating_add(chunk_len).min(bytes.len());

        if chunk_id == b"fmt " && chunk_end >= chunk_start + 16 {
            bits_per_sample = u16::from_le_bytes(bytes[chunk_start + 14..chunk_start + 16].try_into().unwrap());
        } else if chunk_id == b"data" {
            data_start = Some(chunk_start);
            data_len = chunk_end - chunk_start;
            break;
        }

        offset = chunk_start + chunk_len + (chunk_len % 2);
    }

    if bits_per_sample != 16 {
        return Err("Only 16-bit PCM WAV audio is supported".to_string());
    }

    let data_start = data_start.ok_or_else(|| "WAV file missing data chunk".to_string())?;
    if data_len < 2 {
        return Ok(bytes.to_vec());
    }

    let data_end = data_start + data_len;
    let pcm = &bytes[data_start..data_end];
    let peak = pcm
        .chunks_exact(2)
        .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]) as i32)
        .map(i32::abs)
        .max()
        .unwrap_or(0);

    if peak == 0 || peak >= HISTORY_PLAYBACK_TARGET_PEAK {
        return Ok(bytes.to_vec());
    }

    let gain = (HISTORY_PLAYBACK_TARGET_PEAK as f32 / peak as f32).min(HISTORY_PLAYBACK_MAX_GAIN);
    let mut normalized = bytes.to_vec();
    for chunk in normalized[data_start..data_end].chunks_exact_mut(2) {
        let sample = i16::from_le_bytes([chunk[0], chunk[1]]) as f32;
        let amplified = (sample * gain)
            .round()
            .clamp(i16::MIN as f32, i16::MAX as f32) as i16;
        chunk.copy_from_slice(&amplified.to_le_bytes());
    }

    Ok(normalized)
}

struct WavHeaderInfo {
    sample_rate: u32,
    channels: u32,
}

fn find_pcm_start(wav_bytes: &[u8]) -> Result<usize, String> {
    if wav_bytes.len() < 44 || &wav_bytes[0..4] != b"RIFF" {
        return Err("Invalid WAV file".to_string());
    }
    let mut offset = 12usize;
    while offset + 8 <= wav_bytes.len() {
        let chunk_id = &wav_bytes[offset..offset + 4];
        let chunk_len = u32::from_le_bytes(wav_bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        if chunk_id == b"data" {
            return Ok(offset + 8);
        }
        offset = offset + 8 + chunk_len + (chunk_len % 2);
    }
    Err("WAV file missing data chunk".to_string())
}

fn parse_wav_header(wav_bytes: &[u8]) -> Result<WavHeaderInfo, String> {
    if wav_bytes.len() < 44 {
        return Err("WAV file too small".to_string());
    }
    let mut offset = 12usize;
    let mut sample_rate = 0u32;
    let mut channels = 0u32;
    while offset + 8 <= wav_bytes.len() {
        let chunk_id = &wav_bytes[offset..offset + 4];
        let chunk_len = u32::from_le_bytes(wav_bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let data_start = offset + 8;
        let data_end = data_start.saturating_add(chunk_len).min(wav_bytes.len());
        if chunk_id == b"fmt " && data_end >= data_start + 16 {
            channels = u16::from_le_bytes(wav_bytes[data_start + 2..data_start + 4].try_into().unwrap()) as u32;
            sample_rate = u32::from_le_bytes(wav_bytes[data_start + 4..data_start + 8].try_into().unwrap());
            return Ok(WavHeaderInfo { sample_rate, channels });
        }
        offset = data_start + chunk_len + (chunk_len % 2);
    }
    Err("WAV fmt chunk not found".to_string())
}

fn pcm_i16_to_f32(pcm: &[u8]) -> Vec<f32> {
    pcm.chunks_exact(2)
        .map(|chunk| {
            let sample = i16::from_le_bytes([chunk[0], chunk[1]]);
            sample as f32 / 32768.0
        })
        .collect()
}

async fn recognize_with_cloud(
    asr_provider: &Arc<Mutex<Option<asr::VolcengineProvider>>>,
    pcm_data: &[u8],
    _sample_rate: u32,
    _channels: u32,
    settings: &crate::settings::Settings,
) -> Result<String, String> {
    use tokio::sync::oneshot;
    let (tx, rx) = oneshot::channel();
    let tx = Arc::new(std::sync::Mutex::new(Some(tx)));
    let callback = Arc::new(move |result: crate::asr::AsrResult| {
        if let Some(sender) = tx.lock().ok().and_then(|mut g| g.take()) {
            let _ = sender.send(result.text);
        }
    });

    let provider_guard = asr_provider.lock().await;
    let provider = provider_guard.as_ref()
        .ok_or_else(|| "Cloud ASR not configured. Please configure Volcengine ASR first.".to_string())?;

    let config = crate::asr::VolcengineConfig {
        app_id: settings.asr.app_id.clone(),
        access_key: settings.asr.access_key.clone(),
        resource_id: settings.asr.resource_id.clone(),
        language: settings.asr.asr_language.clone(),
        auth_mode: settings.asr.auth_mode.clone(),
        api_key: settings.asr.api_key.clone(),
    };

    let mut session = provider.create_session(callback);
    provider.connect_session(&mut session).await
        .map_err(|e| format!("Cloud ASR connect failed: {}", e))?;
    session.send_audio(pcm_data).await
        .map_err(|e| format!("Cloud ASR send failed: {}", e))?;
    session.finish().await
        .map_err(|e| format!("Cloud ASR finish failed: {}", e))?;

    drop(provider_guard);

    rx.await.map_err(|_| "Cloud ASR result channel closed".to_string())
}

#[cfg(windows)]
async fn recognize_with_system_speech(_audio_path: String, _language: String) -> Result<String, String> {
    // System.Speech local engine is removed on Windows (unreliable on real
    // audio). History re-recognition of old "local" recordings should fail
    // with a clear message instead of running the broken dictation path.
    Err("系统语音识别在 Windows 上已停用，请在设置中选择其他引擎后重新识别。".to_string())
}

#[cfg(target_os = "macos")]
async fn recognize_with_system_speech(audio_path: String, language: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || {
        crate::platform::recognize_with_apple_speech(&audio_path, &language)
    })
    .await
    .map_err(|e| format!("Apple Speech task failed: {}", e))?
}

#[cfg(not(any(windows, target_os = "macos")))]
async fn recognize_with_system_speech(_audio_path: String, _language: String) -> Result<String, String> {
    Err("System speech recognition is only available on Windows and macOS".to_string())
}

#[tauri::command]
pub async fn get_history_audio_data_url(state: State<'_, AppState>, id: String) -> Result<HistoryAudioData, String> {
    let record = {
        let store = state.history_store.lock().await;
        store.get(&id).ok_or_else(|| "History record not found".to_string())?
    };
    let audio_path = record.audio_path.ok_or_else(|| "History record has no audio file".to_string())?;
    let bytes = std::fs::read(&audio_path).map_err(|e| format!("Failed to read audio: {}", e))?;
    let duration_ms = read_history_wav_info(&audio_path).ok().and_then(|info| info.duration_ms).or(record.audio_duration_ms);
    let playback_bytes = normalize_history_playback_wav(&bytes).unwrap_or_else(|_| bytes.clone());
    let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &playback_bytes);
    Ok(HistoryAudioData { data_url: format!("data:audio/wav;base64,{}", encoded), bytes: bytes.len(), duration_ms })
}

#[tauri::command]
pub async fn open_file_location(path: String) -> Result<(), String> {
    let p = std::path::Path::new(&path);
    if !p.exists() {
        return Err(format!("File not found: {}", path));
    }
    #[cfg(windows)]
    {
        std::process::Command::new("explorer")
            .args(["/select,", &p.to_string_lossy()])
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["-R", &p.to_string_lossy()])
            .spawn()
            .map_err(|e| format!("Failed to open folder: {}", e))?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryAudioRecognitionResult {
    pub text: String,
    pub duration_ms: Option<u64>,
    pub bytes: usize,
}

/// Returns true if the Volcengine cloud ASR settings are fully configured.
/// Mirrors the frontend `isCloudConfigured` check (src/app/app.js:408):
/// needs `resource_id` plus either the new API key or the legacy app_id +
/// access_key pair.
fn cloud_asr_configured(settings: &crate::settings::Settings) -> bool {
    let asr = &settings.asr;
    if asr.resource_id.is_empty() {
        return false;
    }
    if asr.auth_mode == "new" {
        !asr.api_key.is_empty()
    } else {
        !asr.app_id.is_empty() && !asr.access_key.is_empty()
    }
}

/// Pick the first usable engine for history re-recognition, in priority order:
/// sensevoice → qwen3_onnx → qwen3_local → cloud. Used as a fallback when the
/// saved engine is unavailable (e.g. "local" on Windows, which is disabled),
/// or when the active engine is "third_party" (live-capture only) and the
/// saved audio needs a real transcription from a built-in engine.
fn resolve_history_engine(
    sensevoice_engine: &Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>,
    qwen3_onnx_engine: &Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>,
    asr_provider: &Arc<Mutex<Option<asr::VolcengineProvider>>>,
    settings: &crate::settings::Settings,
) -> Option<String> {
    // 1. SenseVoice: engine already loaded, or model downloaded (loadable now).
    if sensevoice_engine.lock().unwrap().is_some()
        || crate::sensevoice::model::is_model_downloaded()
    {
        return Some("sensevoice".to_string());
    }
    // 2. Qwen3-ASR ONNX engine already loaded.
    if qwen3_onnx_engine.lock().unwrap().is_some() {
        return Some("qwen3_onnx".to_string());
    }
    // 3. Qwen3-ASR local sidecar model downloaded.
    let model_size = &settings.qwen3_asr.model_size;
    if crate::qwen_asr::is_model_downloaded_for_size(model_size) {
        return Some("qwen3_local".to_string());
    }
    // 4. Cloud ASR fully configured AND provider initialized at runtime.
    //    recognize_with_cloud pulls a live session from asr_provider;
    //    if it was never initialized (no key saved at boot) the call fails.
    if cloud_asr_configured(settings)
        && asr_provider.try_lock().map_or(false, |g| g.is_some())
    {
        return Some("cloud".to_string());
    }
    None
}

/// Ensure the SenseVoice engine is loaded. If the model is downloaded but the
/// engine was never instantiated (e.g. user normally uses a different engine),
/// load it on demand. Shared by the `load_sensevoice_engine` command and the
/// history re-recognition path so saved audio can be transcribed even when the
/// user's active engine is something else (third_party / local-disabled).
async fn ensure_sensevoice_loaded(
    engine_arc: Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>,
) -> Result<(), String> {
    {
        let guard = engine_arc.lock().unwrap();
        if guard.is_some() {
            return Ok(());
        }
    }
    if !crate::sensevoice::model::is_model_downloaded() {
        return Err("SenseVoice model not downloaded".to_string());
    }
    let model_dir = crate::sensevoice::model::get_model_dir();
    let engine = tokio::task::spawn_blocking(move || {
        crate::sensevoice::SenseVoiceEngine::new(&model_dir)
    })
    .await
    .map_err(|e| format!("Task error: {}", e))?
    .map_err(|e| format!("SenseVoice engine init failed: {}", e))?;
    let mut guard = engine_arc.lock().unwrap();
    *guard = Some(engine);
    tracing::info!("SenseVoice engine loaded on demand for history re-recognition");
    Ok(())
}

/// Ensure the qwen3_onnx engine is loaded. Mirrors `ensure_sensevoice_loaded`.
/// Used by history re-recognition so a reaper-unloaded engine is reloaded on demand.
async fn ensure_qwen3_onnx_loaded(
    engine_arc: Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>,
    model_size: String,
) -> Result<(), String> {
    {
        let guard = engine_arc.lock().unwrap();
        if guard.is_some() {
            return Ok(());
        }
    }
    if !crate::qwen3_onnx::model::is_onnx_model_downloaded(&model_size) {
        return Err("Qwen3 ONNX model not downloaded".to_string());
    }
    let model_dir = crate::qwen3_onnx::model::get_onnx_model_dir(&model_size);
    let engine = tokio::task::spawn_blocking(move || {
        crate::qwen3_onnx::engine::Qwen3AsrEngine::new(&model_dir)
    })
    .await
    .map_err(|e| format!("Task error: {}", e))?
    .map_err(|e| format!("Qwen3 ONNX engine init failed: {}", e))?;
    let mut guard = engine_arc.lock().unwrap();
    *guard = Some(engine);
    tracing::info!("Qwen3 ONNX engine loaded on demand for history re-recognition");
    Ok(())
}

#[tauri::command]
pub async fn recognize_history_audio(state: State<'_, AppState>, id: String) -> Result<HistoryAudioRecognitionResult, String> {
    recognize_history_audio_impl(
        &state.history_store,
        &state.settings_store,
        &state.asr_provider,
        &state.qwen3_onnx_engine,
        &state.sensevoice_engine,
        &state.engine_usage,
        &id,
    )
    .await
}

/// Shared core of history re-recognition. Takes the engine state as Arc
/// references so it can be driven either by the `recognize_history_audio`
/// command (from the frontend) or by the fire-and-forget background task
/// spawned after a third-party record is saved.
async fn recognize_history_audio_impl(
    history_store: &Arc<Mutex<crate::speech::HistoryStore>>,
    settings_store: &Arc<Mutex<crate::settings::SettingsStore>>,
    asr_provider: &Arc<Mutex<Option<asr::VolcengineProvider>>>,
    qwen3_onnx_engine: &Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>,
    sensevoice_engine: &Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>,
    engine_usage: &Arc<crate::engine_usage::EngineUsageState>,
    id: &str,
) -> Result<HistoryAudioRecognitionResult, String> {
    let (audio_path, engine, settings) = {
        let store = history_store.lock().await;
        let record = store.get(id).ok_or_else(|| "History record not found".to_string())?;
        let audio_path = record.audio_path.ok_or_else(|| "History record has no audio file".to_string())?;
        drop(store);
        let settings = settings_store.lock().await;
        let s = settings.get();
        (audio_path, s.asr_engine.clone(), s)
    };

    let wav = read_history_wav_info(&audio_path)?;
    // Engines that can transcribe a saved audio file directly. Engines outside
    // this set ("third_party" designed for live capture, "", unknown values)
    // cannot re-recognize history audio — fall back to the first available
    // file-capable engine instead of erroring. "local" is kept file-capable on
    // macOS (Apple Speech) but excluded on Windows (disabled there).
    let mut file_capable = vec!["cloud", "qwen3_local", "qwen3_onnx", "sensevoice"];
    if !cfg!(windows) {
        file_capable.push("local");
    }
    let needs_fallback = !file_capable.contains(&engine.as_str());
    let resolved = if needs_fallback {
        match resolve_history_engine(sensevoice_engine, qwen3_onnx_engine, asr_provider, &settings) {
            Some(fallback) => {
                tracing::info!(
                    "History re-recognition: saved engine '{}' can't transcribe files, falling back to '{}'",
                    engine,
                    fallback
                );
                fallback
            }
            None => {
                return Err(
                    "当前没有可用的识别引擎，请先在设置中下载模型或配置火山引擎 ASR。".to_string(),
                )
            }
        }
    } else {
        engine.clone()
    };
    let text = match resolved.as_str() {
        "cloud" => {
            let audio_data = std::fs::read(&audio_path)
                .map_err(|e| format!("Failed to read audio: {}", e))?;
            // Extract PCM data from WAV (skip header)
            let pcm_start = find_pcm_start(&audio_data)?;
            let pcm_data = audio_data[pcm_start..].to_vec();
            let wav_info = parse_wav_header(&audio_data)?;
            recognize_with_cloud(asr_provider, &pcm_data, wav_info.sample_rate, wav_info.channels, &settings).await?
        }
        "qwen3_local" => {
            let audio_data = std::fs::read(&audio_path)
                .map_err(|e| format!("Failed to read audio: {}", e))?;
            let pcm_start = find_pcm_start(&audio_data)?;
            let pcm_data = &audio_data[pcm_start..];
            let wav_info = parse_wav_header(&audio_data)?;
            let config = crate::qwen_asr::QwenAsrConfig {
                model_size: settings.qwen3_asr.model_size.clone(),
                model_dir: crate::qwen_asr::get_model_dir(&settings.qwen3_asr.model_size),
                language: settings.qwen3_asr.language.clone(),
            };
            crate::qwen_asr::recognize_offline(pcm_data, wav_info.sample_rate, wav_info.channels, &config).await?
        }
        "qwen3_onnx" => {
            // Reload on demand in case the reaper unloaded the idle engine.
            ensure_qwen3_onnx_loaded(
                qwen3_onnx_engine.clone(),
                settings.qwen3_asr.model_size.clone(),
            )
            .await?;
            let audio_data = std::fs::read(&audio_path)
                .map_err(|e| format!("Failed to read audio: {}", e))?;
            let pcm_start = find_pcm_start(&audio_data)?;
            let pcm_data = &audio_data[pcm_start..];
            let wav_info = parse_wav_header(&audio_data)?;
            let engine_guard = qwen3_onnx_engine.lock().unwrap();
            let onnx_engine = engine_guard.as_ref()
                .ok_or_else(|| "ONNX engine not loaded. Please load it first.".to_string())?;
            let samples = pcm_i16_to_f32(pcm_data);
            let text = onnx_engine.transcribe(&samples, wav_info.sample_rate)?;
            engine_usage.mark_used("qwen3_onnx");
            text
        }
        "sensevoice" => {
            // Load the engine on demand if the model exists but the engine was
            // never instantiated (user's active engine may be something else).
            ensure_sensevoice_loaded(sensevoice_engine.clone()).await?;
            let audio_data = std::fs::read(&audio_path)
                .map_err(|e| format!("Failed to read audio: {}", e))?;
            let pcm_start = find_pcm_start(&audio_data)?;
            let pcm_data = &audio_data[pcm_start..];
            let wav_info = parse_wav_header(&audio_data)?;
            let engine_guard = sensevoice_engine.lock().unwrap();
            let sv_engine = engine_guard.as_ref()
                .ok_or_else(|| "SenseVoice engine failed to load".to_string())?;
            let samples = pcm_i16_to_f32(pcm_data);
            let text = sv_engine.transcribe(&samples, wav_info.sample_rate)?;
            engine_usage.mark_used("sensevoice");
            text
        }
        _ => {
            // Default: local / system speech
            let language = settings.qwen3_asr.language.clone();
            recognize_with_system_speech(audio_path, language).await?
        }
    };

    let text = text.trim().to_string();
    if !text.is_empty() {
        let mut store = history_store.lock().await;
        store.update_text(id, text.clone());
    }
    Ok(HistoryAudioRecognitionResult { text, duration_ms: wav.duration_ms, bytes: wav.data_bytes })
}

/// Background re-recognition for a just-saved third-party history record.
/// Spawned fire-and-forget after `"{app} original audio"` is stored, so the
/// saved audio gets a real transcription from a built-in engine without
/// blocking the live capture path. All errors are logged and swallowed — the
/// record keeps its placeholder text and the manual "re-recognize" button
/// remains usable. On success the frontend is notified via the
/// `history-text-updated` event so the UI refreshes silently.
pub async fn background_recognize_history_audio(
    history_store: Arc<Mutex<crate::speech::HistoryStore>>,
    settings_store: Arc<Mutex<crate::settings::SettingsStore>>,
    asr_provider: Arc<Mutex<Option<asr::VolcengineProvider>>>,
    qwen3_onnx_engine: Arc<std::sync::Mutex<Option<crate::qwen3_onnx::engine::Qwen3AsrEngine>>>,
    sensevoice_engine: Arc<std::sync::Mutex<Option<crate::sensevoice::SenseVoiceEngine>>>,
    engine_usage: Arc<crate::engine_usage::EngineUsageState>,
    app_handle: Option<tauri::AppHandle>,
    record_id: String,
) {
    // Early-out if the record was deleted before the task ran, or has no audio.
    {
        let store = history_store.lock().await;
        let Some(record) = store.get(&record_id) else {
            tracing::debug!(
                "Background re-recognition skipped: record {} no longer exists",
                record_id
            );
            return;
        };
        if record.audio_path.is_none() {
            tracing::debug!(
                "Background re-recognition skipped: record {} has no audio file",
                record_id
            );
            return;
        }
    }

    match recognize_history_audio_impl(
        &history_store,
        &settings_store,
        &asr_provider,
        &qwen3_onnx_engine,
        &sensevoice_engine,
        &engine_usage,
        &record_id,
    )
    .await
    {
        Ok(result) if !result.text.is_empty() => {
            info!(
                "Background re-recognition completed for record {}: \"{}\"",
                record_id, result.text
            );
            if let Some(handle) = &app_handle {
                #[derive(Clone, serde::Serialize)]
                struct HistoryTextUpdated {
                    id: String,
                    text: String,
                }
                let payload = HistoryTextUpdated {
                    id: record_id.clone(),
                    text: result.text,
                };
                if let Err(e) = handle.emit("history-text-updated", payload) {
                    tracing::warn!("Failed to emit history-text-updated: {}", e);
                }
            }
        }
        Ok(_) => {
            tracing::info!(
                "Background re-recognition returned empty text for record {}",
                record_id
            );
        }
        Err(e) => {
            tracing::warn!(
                "Background re-recognition failed for record {}: {}",
                record_id,
                e
            );
        }
    }
}

#[tauri::command]
pub async fn get_settings(state: State<'_, AppState>) -> Result<crate::settings::Settings, String> {
    let store = state.settings_store.lock().await;
    Ok(store.get())
}

#[tauri::command]
pub async fn save_settings(state: State<'_, AppState>, settings: crate::settings::Settings) -> Result<(), String> {
    let (old_engine, new_engine) = {
        let mut store = state.settings_store.lock().await;
        let old = store.get().asr_engine.clone();
        store.update(settings)?;
        let new = store.get().asr_engine.clone();
        (old, new)
    };
    tracing::info!("Settings saved (asr_engine: {} -> {})", old_engine, new_engine);

    // On engine switch, unload the switched-away heavy local engine immediately
    // to free hundreds of MB. If it still has an active recording session (rare —
    // switching mid-recording), skip: "don't unload mid-session" — the reaper
    // handles it once the session ends.
    if old_engine != new_engine {
        let usage = &state.engine_usage;
        if old_engine == "sensevoice"
            && new_engine != "sensevoice"
            && usage.active_sessions("sensevoice") == 0
        {
            *state.sensevoice_engine.lock().unwrap() = None;
            tracing::info!("SenseVoice unloaded on engine switch to {}", new_engine);
        }
        if old_engine == "qwen3_onnx"
            && new_engine != "qwen3_onnx"
            && usage.active_sessions("qwen3_onnx") == 0
        {
            *state.qwen3_onnx_engine.lock().unwrap() = None;
            tracing::info!("Qwen3 ONNX unloaded on engine switch to {}", new_engine);
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn get_server_port(state: State<'_, AppState>) -> Result<u16, String> {
    let manager = state.pairing_manager.lock().await;
    Ok(manager.get_port())
}

#[tauri::command]
pub async fn set_server_port(state: State<'_, AppState>, port: u16) -> Result<(), String> {
    let mut manager = state.pairing_manager.lock().await;
    manager.set_port(port);
    Ok(())
}

#[tauri::command]
pub async fn get_asr_config(state: State<'_, AppState>) -> Result<Option<AsrConfig>, String> {
    let settings = state.settings_store.lock().await;
    let s = settings.get();

    if s.asr.access_key.is_empty() && s.asr.api_key.is_empty() {
        return Ok(None);
    }

    Ok(Some(AsrConfig {
        provider: s.asr.provider.clone(),
        app_id: s.asr.app_id.clone(),
        access_key: s.asr.access_key.clone(),
        access_key_secret: s.asr.access_key_secret.clone(),
        resource_id: s.asr.resource_id.clone(),
        asr_language: s.asr.asr_language.clone(),
        auth_mode: s.asr.auth_mode.clone(),
        api_key: s.asr.api_key.clone(),
    }))
}

#[tauri::command]
pub async fn save_asr_config(state: State<'_, AppState>, config: AsrConfig) -> Result<(), String> {
    let mut settings = state.settings_store.lock().await;
    let mut s = settings.get();

    // Clone values before moving into s.asr
    let app_id = config.app_id.clone();
    let access_key = config.access_key.clone();
    let resource_id = config.resource_id.clone();
    let asr_language = config.asr_language.clone();
    let auth_mode = config.auth_mode.clone();
    let api_key = config.api_key.clone();

    s.asr.provider = config.provider;
    s.asr.app_id = app_id.clone();
    s.asr.access_key = access_key.clone();
    s.asr.access_key_secret = config.access_key_secret;
    s.asr.resource_id = resource_id.clone();
    s.asr.asr_language = asr_language.clone();
    s.asr.auth_mode = auth_mode.clone();
    s.asr.api_key = api_key.clone();

    settings.update(s)?;
    tracing::info!("ASR config saved (auth_mode={})", if auth_mode == "new" { "new" } else { "legacy" });

    // Update runtime ASR provider
    drop(settings);
    let mut asr_provider = state.asr_provider.lock().await;
    *asr_provider = Some(asr::VolcengineProvider::new(asr::VolcengineConfig {
        app_id,
        access_key,
        resource_id,
        language: asr_language,
        auth_mode,
        api_key,
    }));

    Ok(())
}

#[tauri::command]
pub async fn set_history_retention(state: State<'_, AppState>, days: u32) -> Result<(), String> {
    {
        let mut settings = state.settings_store.lock().await;
        let mut s = settings.get();
        s.history_retention_days = days;
        settings.update(s)?;
    }
    {
        let mut store = state.history_store.lock().await;
        store.cleanup_expired_with_days(days);
        store.save();
    }
    tracing::info!("History retention set to {} days", days);
    Ok(())
}

#[tauri::command]
pub async fn check_local_asr() -> Result<bool, String> {
    #[cfg(windows)]
    {
        // System.Speech local engine is removed on Windows — always report
        // unavailable so the UI hides/disables the engine card. macOS keeps
        // its Apple Speech path (separate cfg arm below).
        Ok(false)
    }
    #[cfg(target_os = "macos")]
    { Ok(true) }
    #[cfg(not(any(windows, target_os = "macos")))]
    { Ok(false) }
}

#[tauri::command]
pub async fn get_accessibility_status() -> Result<String, String> {
    #[cfg(windows)]
    { Ok("granted".to_string()) }
    #[cfg(target_os = "macos")]
    {
        let trusted = unsafe { AXIsProcessTrusted() };
        if trusted { Ok("granted".to_string()) } else { Ok("denied".to_string()) }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    { Ok("unknown".to_string()) }
}

#[tauri::command]
pub async fn open_accessibility_settings() -> Result<(), String> {
    #[cfg(windows)]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "ms-settings:easeofaccess-keyboard"])
            .spawn()
            .map_err(|e| format!("Failed to open settings: {}", e))?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .args(["x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"])
            .spawn()
            .map_err(|e| format!("Failed to open settings: {}", e))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn get_inbound_data_records(state: State<'_, AppState>) -> Result<Vec<InboundDataRecord>, String> {
    let records = state.inbound_data_records.lock().await;
    Ok(records.iter().cloned().collect())
}

#[tauri::command]
pub async fn clear_inbound_data_records(state: State<'_, AppState>) -> Result<(), String> {
    let mut records = state.inbound_data_records.lock().await;
    records.clear();
    Ok(())
}

#[tauri::command]
pub fn get_version(app: tauri::AppHandle) -> String {
    app.config().version.clone().unwrap_or_else(|| "0.0.0".to_string())
}

#[tauri::command]
pub fn get_app_debug_paths() -> Result<AppDebugPaths, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("Failed to get current executable path: {}", e))?;

    #[cfg(target_os = "macos")]
    let bundle_path = exe
        .ancestors()
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("app"))
        .map(|path| path.to_string_lossy().to_string());

    #[cfg(target_os = "windows")]
    let bundle_path = exe
        .ancestors()
        .nth(1)
        .map(|path| path.to_string_lossy().to_string());

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let bundle_path = None;

    Ok(AppDebugPaths {
        exe_path: exe.to_string_lossy().to_string(),
        bundle_path,
    })
}

#[tauri::command]
pub async fn get_data_dir(state: State<'_, AppState>) -> Result<String, String> {
    let store = state.settings_store.lock().await;
    let dir = store.get_data_dir();
    Ok(dir.to_string_lossy().to_string())
}

#[tauri::command]
pub async fn set_data_dir(state: State<'_, AppState>, dir: Option<String>) -> Result<(), String> {
    {
        let mut store = state.settings_store.lock().await;
        store.set_data_dir(dir)?;
    }

    let new_data_dir = {
        let store = state.settings_store.lock().await;
        store.get_data_dir()
    };

    // Update pairing manager path
    {
        let mut pm = state.pairing_manager.lock().await;
        pm.update_data_dir(&new_data_dir);
    }

    // Re-initialize history store with new path
    {
        let mut hs = state.history_store.lock().await;
        *hs = crate::speech::HistoryStore::new(&new_data_dir);
    }

    tracing::info!("Data directory changed to: {:?}", new_data_dir);
    Ok(())
}

#[tauri::command]
pub async fn test_asr_connection(state: State<'_, AppState>) -> Result<String, String> {
    let provider_guard = state.asr_provider.lock().await;
    match provider_guard.as_ref() {
        Some(provider) => provider.test_connection().await,
        None => Err("ASR provider not configured. Please set App ID, Access Key and Resource ID first.".to_string()),
    }
}

#[tauri::command]
pub async fn show_overlay_window(app: tauri::AppHandle) -> Result<(), String> {
    run_overlay_window_task(app, |app| show_overlay_window_on_main_thread(&app)).await
}

#[tauri::command]
pub async fn hide_overlay_window(app: tauri::AppHandle) -> Result<(), String> {
    run_overlay_window_task(app, |app| hide_overlay_window_on_main_thread(&app)).await
}

#[tauri::command]
pub async fn sync_overlay_window(app: tauri::AppHandle) -> Result<OverlayAnchor, String> {
    run_overlay_window_task(app, |app| sync_overlay_window_on_main_thread(&app)).await
}

#[tauri::command]
pub async fn resize_overlay(app: tauri::AppHandle, height: f64) -> Result<(), String> {
    run_overlay_window_task(app, move |app| resize_overlay_on_main_thread(&app, height)).await
}

pub(crate) fn resize_overlay_on_main_thread(
    app: &tauri::AppHandle,
    height: f64,
) -> Result<(), String> {
    let window = app
        .get_webview_window("overlay")
        .ok_or_else(|| "Overlay window not found".to_string())?;

    // 文本区高度由前端按实际换行后的胶囊高度测得；与最小值取大，再补两侧阴影留白。
    let bar_height = (height as i32).max(OVERLAY_BAR_HEIGHT);
    let win_height = (bar_height + OVERLAY_SHADOW_INSET * 2) as f64;

    // 宽度恒定（OVERLAY_WIDTH），只随文本行数调整高度。set_size 即便 resizable(false)
    // 也可用——resizable 只控制用户拖拽，不影响程序化 set_size。
    window
        .set_size(tauri::Size::Logical(tauri::LogicalSize::new(
            OVERLAY_WIDTH as f64,
            win_height,
        )))
        .map_err(|e| e.to_string())?;

    #[cfg(target_os = "macos")]
    {
        if crate::overlay::position_native_overlay(
            &window,
            OVERLAY_WIDTH as f64,
            win_height,
            OVERLAY_SHADOW_INSET as f64,
            OVERLAY_BOTTOM_OFFSET as f64,
        )
        .is_some()
        {
            return Ok(());
        }
    }

    #[cfg(windows)]
    {
        let anchor = overlay_anchor_for_height(bar_height);
        window
            .set_position(Position::Physical(PhysicalPosition::new(anchor.x, anchor.y)))
            .map_err(|e| e.to_string())?;
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = window.set_position(Position::Physical(PhysicalPosition::new(120, 120)));
    }

    Ok(())
}

pub(crate) fn show_overlay_window_on_main_thread(app: &tauri::AppHandle) -> Result<(), String> {
    let _ = sync_overlay_window_on_main_thread(app)?;
    let window = app
        .get_webview_window("overlay")
        .ok_or_else(|| "Overlay window not found".to_string())?;
    crate::overlay::show_native_overlay(&window);
    Ok(())
}

pub(crate) fn hide_overlay_window_on_main_thread(app: &tauri::AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("overlay")
        .ok_or_else(|| "Overlay window not found".to_string())?;
    crate::overlay::hide_native_overlay(&window);
    Ok(())
}

pub(crate) fn sync_overlay_window_on_main_thread(
    app: &tauri::AppHandle,
) -> Result<OverlayAnchor, String> {
    let window = app
        .get_webview_window("overlay")
        .ok_or_else(|| "Overlay window not found".to_string())?;

    #[cfg(target_os = "macos")]
    if let Some((x, y)) = crate::overlay::position_native_overlay(
        &window,
        OVERLAY_WIDTH as f64,
        OVERLAY_HEIGHT as f64,
        OVERLAY_SHADOW_INSET as f64,
        OVERLAY_BOTTOM_OFFSET as f64,
    ) {
        return Ok(OverlayAnchor {
            x,
            y,
            source: "active_screen_bottom_center".to_string(),
        });
    }

    let anchor = get_overlay_anchor();
    window
        .set_position(Position::Physical(PhysicalPosition::new(anchor.x, anchor.y)))
        .map_err(|e| e.to_string())?;
    Ok(anchor)
}

async fn run_overlay_window_task<T, F>(
    app: tauri::AppHandle,
    task: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(tauri::AppHandle) -> Result<T, String> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    let handle = app.clone();

    app.run_on_main_thread(move || {
        let _ = tx.send(task(handle));
    })
    .map_err(|e| e.to_string())?;

    rx.await
        .map_err(|_| "Overlay window task was cancelled".to_string())?
}

#[cfg(windows)]
fn get_overlay_anchor() -> OverlayAnchor {
    overlay_anchor_for_height(OVERLAY_BAR_HEIGHT)
}

#[cfg(windows)]
fn overlay_anchor_for_height(bar_height: i32) -> OverlayAnchor {
    unsafe {
        // Resolve the monitor that currently contains the mouse cursor so the
        // overlay follows the active screen on multi-monitor setups instead
        // of always landing on the primary display. Mirrors the macOS path,
        // which keys off NSEvent::mouseLocation.
        let mut cursor = POINT::default();
        // On failure cursor stays (0,0); MonitorFromPoint then maps it to the
        // primary monitor — a safe fallback for locked-session / no-input-
        // desktop edge cases.
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);

        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };

        // rcWork is the work area (excludes the taskbar), the Win32 analog of
        // the macOS visibleFrame. Fall back to primary-screen metrics only if
        // the (always-valid) handle somehow can't be queried.
        let (left, bottom, width) = if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let work = info.rcWork;
            (work.left, work.bottom, work.right - work.left)
        } else {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            (0, sh, sw)
        };

        // 宽度恒定（OVERLAY_WIDTH），x 居中不变；y 随动态胶囊高度上移，
        // 保证胶囊底部始终贴在距屏幕底边 OVERLAY_BOTTOM_OFFSET 处。
        let x = left + (width - OVERLAY_WIDTH) / 2;
        let y = bottom - OVERLAY_BOTTOM_OFFSET - bar_height - OVERLAY_SHADOW_INSET;
        OverlayAnchor {
            x,
            y,
            source: "cursor_monitor_bottom_center".to_string(),
        }
    }
}

#[cfg(target_os = "macos")]
fn get_overlay_anchor() -> OverlayAnchor {
    // Fallback only. The primary macOS path uses AppKit setFrameOrigin in
    // overlay::position_native_overlay so it matches type4me's bottom-left
    // coordinate system.
    let (vis_x, vis_y, vis_w, vis_h) = unsafe {
        let screen: id = msg_send![class!(NSScreen), mainScreen];
        let vis: cocoa::foundation::NSRect = msg_send![screen, visibleFrame];
        (
            vis.origin.x as i32,
            vis.origin.y as i32,
            vis.size.width as i32,
            vis.size.height as i32,
        )
    };
    let x = vis_x + (vis_w - OVERLAY_WIDTH) / 2;
    let y = vis_y + vis_h - OVERLAY_BOTTOM_OFFSET - OVERLAY_BAR_HEIGHT - OVERLAY_SHADOW_INSET;
    OverlayAnchor { x, y, source: "screen_bottom_center".to_string() }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn get_overlay_anchor() -> OverlayAnchor {
    OverlayAnchor { x: 120, y: 120, source: "fallback".to_string() }
}

/* ===== Announcement (official site) ===== */

const ANNOUNCEMENT_URL: &str = "https://voicemind.top-list.top/announcement.json";

#[derive(Debug, Clone, Serialize)]
pub struct Announcement {
    pub id: String,
    pub title: String,
    pub body: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub url: Option<String>,
    pub updated_at: Option<String>,
}

/// Fetch the latest announcement from the official website. Returns `Ok(None)`
/// when the site is unreachable, the payload is malformed, or `enabled` is false
/// — i.e. "not configured". The frontend just keeps the banner hidden then.
#[tauri::command]
pub async fn get_announcement() -> Result<Option<Announcement>, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()
        .map_err(|e| e.to_string())?;

    let resp = match client.get(ANNOUNCEMENT_URL).send().await {
        Ok(r) => r,
        Err(_) => return Ok(None),
    };
    if !resp.status().is_success() {
        return Ok(None);
    }

    let v: serde_json::Value = match resp.json().await {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };

    if !v.get("enabled").and_then(|e| e.as_bool()).unwrap_or(false) {
        return Ok(None);
    }

    let id = v
        .get("id")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if id.is_empty() {
        return Ok(None);
    }

    Ok(Some(Announcement {
        id,
        title: v
            .get("title")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        body: v
            .get("body")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        kind: v
            .get("type")
            .and_then(|x| x.as_str())
            .unwrap_or("info")
            .to_string(),
        url: v.get("url").and_then(|x| x.as_str()).map(|s| s.to_string()),
        updated_at: v
            .get("updated_at")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string()),
    }))
}

/* ===== Qwen3 ASR Commands ===== */

#[tauri::command]
pub async fn check_qwen3_asr(_state: State<'_, AppState>) -> Result<crate::qwen_asr::Qwen3CheckResult, String> {
    let binary_available = crate::qwen_asr::check_binary_available().is_ok();
    let models = vec![
        crate::qwen_asr::get_model_info("0.6b"),
        crate::qwen_asr::get_model_info("1.7b"),
    ];
    Ok(crate::qwen_asr::Qwen3CheckResult {
        binary_available,
        models,
    })
}

#[tauri::command]
pub async fn get_qwen3_models() -> Result<Vec<crate::qwen_asr::QwenModelInfo>, String> {
    Ok(vec![
        crate::qwen_asr::get_model_info("0.6b"),
        crate::qwen_asr::get_model_info("1.7b"),
    ])
}

#[tauri::command]
pub async fn download_qwen3_model(model_size: String, app: tauri::AppHandle) -> Result<(), String> {
    if model_size != "0.6b" && model_size != "1.7b" {
        return Err("Invalid model size. Use '0.6b' or '1.7b'".to_string());
    }
    crate::qwen_asr::download_model(&model_size, app).await
}

#[tauri::command]
pub async fn delete_qwen3_model(model_size: String) -> Result<(), String> {
    if model_size != "0.6b" && model_size != "1.7b" {
        return Err("Invalid model size. Use '0.6b' or '1.7b'".to_string());
    }
    crate::qwen_asr::delete_model(&model_size)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Qwen3AsrConfigPayload {
    pub model_size: String,
    pub language: String,
}

#[tauri::command]
pub async fn save_qwen3_asr_config(state: State<'_, AppState>, config: Qwen3AsrConfigPayload) -> Result<(), String> {
    let mut store = state.settings_store.lock().await;
    let mut settings = store.get();
    settings.qwen3_asr.model_size = config.model_size;
    settings.qwen3_asr.language = config.language;
    store.update(settings)?;
    tracing::info!("Qwen3 ASR config saved");
    Ok(())
}

#[tauri::command]
pub async fn download_qwen3_binary(app: tauri::AppHandle) -> Result<(), String> {
    crate::qwen_asr::download_qwen3_binary(app).await
}

// === Qwen3 ONNX Engine Commands ===

#[derive(serde::Serialize)]
pub struct Qwen3OnnxStatus {
    pub loaded: bool,
    pub model_size: Option<String>,
}

#[tauri::command]
pub async fn check_qwen3_onnx_model(model_size: String) -> Result<bool, String> {
    Ok(crate::qwen3_onnx::model::is_onnx_model_downloaded(&model_size))
}

#[tauri::command]
pub async fn download_qwen3_onnx_model(
    model_size: String,
    app_handle: tauri::AppHandle,
) -> Result<(), String> {
    crate::qwen3_onnx::model::download_onnx_model(&model_size, &app_handle).await
}

#[tauri::command]
pub async fn load_qwen3_onnx_engine(
    model_size: String,
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), String> {
    // Skip if engine already loaded
    {
        let guard = state.qwen3_onnx_engine.lock().unwrap();
        if guard.is_some() {
            tracing::info!("Qwen3 ONNX engine already loaded, skipping");
            return Ok(());
        }
    }

    // Prevent concurrent loading
    if state.onnx_loading.compare_exchange(
        false, true,
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
    ).is_err() {
        tracing::info!("Qwen3 ONNX engine already loading, skipping duplicate");
        return Ok(());
    }

    let model_dir = crate::qwen3_onnx::model::get_onnx_model_dir(&model_size);
    let loading_flag = state.onnx_loading.clone();
    let engine_arc = state.qwen3_onnx_engine.clone();

    let result = tokio::task::spawn_blocking(move || {
        crate::qwen3_onnx::engine::Qwen3AsrEngine::new(&model_dir)
    })
    .await
    .map_err(|e| format!("Task error: {}", e))?;

    match result {
        Ok(engine) => {
            let mut guard = engine_arc.lock().unwrap();
            *guard = Some(engine);
            tracing::info!("Qwen3 ONNX engine loaded for model size {}", model_size);
            state.engine_usage.mark_used("qwen3_onnx");
        }
        Err(e) => {
            tracing::error!("Qwen3 ONNX engine load failed: {}", e);
            loading_flag.store(false, std::sync::atomic::Ordering::SeqCst);
            return Err(e);
        }
    }

    loading_flag.store(false, std::sync::atomic::Ordering::SeqCst);
    Ok(())
}

#[tauri::command]
pub async fn unload_qwen3_onnx_engine(
    state: tauri::State<'_, crate::AppState>,
) -> Result<(), String> {
    let mut guard = state.qwen3_onnx_engine.lock().unwrap();
    *guard = None;
    tracing::info!("Qwen3 ONNX engine unloaded");
    Ok(())
}

#[tauri::command]
pub async fn get_qwen3_onnx_status(
    state: tauri::State<'_, crate::AppState>,
) -> Result<Qwen3OnnxStatus, String> {
    let guard = state.qwen3_onnx_engine.lock().unwrap();
    match guard.as_ref() {
        Some(_) => Ok(Qwen3OnnxStatus {
            loaded: true,
            model_size: Some("0.6b".into()),
        }),
        None => Ok(Qwen3OnnxStatus {
            loaded: false,
            model_size: None,
        }),
    }
}

// ============================================================
// SenseVoice ASR Commands
// ============================================================

#[tauri::command]
pub async fn load_sensevoice_engine(state: State<'_, AppState>) -> Result<(), String> {
    {
        let guard = state.sensevoice_engine.lock().unwrap();
        if guard.is_some() {
            return Ok(()); // already loaded
        }
    }
    if !crate::sensevoice::model::is_model_downloaded() {
        return Err("SenseVoice model not downloaded".into());
    }
    let model_dir = crate::sensevoice::model::get_model_dir();
    let engine_arc = state.sensevoice_engine.clone();
    tokio::task::spawn_blocking(move || {
        crate::sensevoice::SenseVoiceEngine::new(&model_dir)
    })
    .await
    .map_err(|e| format!("Task error: {}", e))?
    .map(|engine| {
        let mut guard = engine_arc.lock().unwrap();
        *guard = Some(engine);
        tracing::info!("SenseVoice engine loaded");
        state.engine_usage.mark_used("sensevoice");
    })
}

#[tauri::command]
pub async fn unload_sensevoice_engine(state: State<'_, AppState>) -> Result<(), String> {
    let mut guard = state.sensevoice_engine.lock().unwrap();
    *guard = None;
    tracing::info!("SenseVoice engine unloaded");
    Ok(())
}

#[tauri::command]
pub async fn get_sensevoice_status(state: State<'_, AppState>) -> Result<bool, String> {
    let guard = state.sensevoice_engine.lock().unwrap();
    Ok(guard.is_some())
}

#[tauri::command]
pub async fn check_sensevoice_model() -> Result<bool, String> {
    Ok(crate::sensevoice::model::is_model_downloaded())
}

#[tauri::command]
pub async fn download_sensevoice_model(app_handle: tauri::AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    // Unload any loaded engine before replacing model files.
    {
        let mut guard = state.sensevoice_engine.lock().unwrap();
        *guard = None;
    }
    crate::sensevoice::model::download_model(&app_handle).await
}

#[tauri::command]
pub async fn delete_sensevoice_model(state: State<'_, AppState>) -> Result<(), String> {
    {
        let mut guard = state.sensevoice_engine.lock().unwrap();
        *guard = None;
    }
    crate::sensevoice::model::delete_model()
}

// ============================================================
// Virtual Microphone Commands
// ============================================================

#[derive(Debug, Clone, Serialize)]
pub struct VirtualMicStatus {
    pub active: bool,
    pub device: String,
}

#[cfg(windows)]
const VB_CABLE_OFFICIAL_URL: &str =
    "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip";
#[cfg(windows)]
const VB_CABLE_REQUIRED_DRIVER: &str = "VB-Audio Virtual Cable";

#[derive(Debug, Clone, Serialize)]
pub struct ThirdPartyVirtualAudioDriverStatus {
    pub platform: String,
    pub arch: String,
    pub supported: bool,
    pub installed: bool,
    pub status: String,
    pub required_driver: String,
    pub official_url: String,
    pub install_integration_allowed: bool,
    pub device_names: Vec<String>,
    pub message: String,
}

#[cfg(windows)]
fn is_supported_third_party_driver_arch(arch: &str) -> bool {
    matches!(arch, "x86_64" | "aarch64")
}

#[cfg(windows)]
fn is_vb_cable_device_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("vb-audio")
        || lower.contains("vb cable")
        || lower.contains("vbcable")
        || lower.contains("cable input")
        || lower.contains("cable output")
}

#[cfg(windows)]
fn has_vb_cable_device(names: &[String]) -> bool {
    names.iter().any(|name| is_vb_cable_device_name(name))
}

#[cfg(windows)]
fn collect_windows_audio_device_names() -> Vec<String> {
    use cpal::traits::{DeviceTrait, HostTrait};

    let host = cpal::default_host();
    let mut names = Vec::new();

    if let Ok(devices) = host.output_devices() {
        for device in devices {
            if let Ok(name) = device.name() {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }

    if let Ok(devices) = host.input_devices() {
        for device in devices {
            if let Ok(name) = device.name() {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }

    names
}

#[tauri::command]
pub async fn check_third_party_virtual_audio_driver() -> Result<ThirdPartyVirtualAudioDriverStatus, String> {
    let arch = std::env::consts::ARCH.to_string();

    #[cfg(windows)]
    {
        let supported = is_supported_third_party_driver_arch(&arch);
        let device_names = collect_windows_audio_device_names();
        let installed = supported && has_vb_cable_device(&device_names);
        let status = if !supported {
            "unsupported"
        } else if installed {
            "installed"
        } else {
            "missing"
        };
        let message = if !supported {
            format!(
                "Windows {} is not supported by the bundled third-party virtual audio workflow.",
                arch
            )
        } else if installed {
            "VB-Audio Virtual Cable was detected. External speech recognition can receive VoiceMind audio through the virtual cable.".to_string()
        } else {
            "VB-Audio Virtual Cable was not detected. Open the official VB-Audio ZIP download, extract it, run VBCABLE_Setup_x64.exe as administrator, reboot if prompted, then recheck in VoiceMind.".to_string()
        };

        return Ok(ThirdPartyVirtualAudioDriverStatus {
            platform: "windows".to_string(),
            arch,
            supported,
            installed,
            status: status.to_string(),
            required_driver: VB_CABLE_REQUIRED_DRIVER.to_string(),
            official_url: VB_CABLE_OFFICIAL_URL.to_string(),
            install_integration_allowed: false,
            device_names,
            message,
        });
    }

    #[cfg(target_os = "macos")]
    {
        let driver_path = std::path::Path::new("/Library/Audio/Plug-Ins/HAL/VoiceMindMic.driver");
        let installed = driver_path.exists();
        let status = if installed { "installed" } else { "missing" };
        let message = if installed {
            "VoiceMind Mic 驱动已安装。第三方识别软件可以选择「VoiceMind Mic」作为麦克风输入。".to_string()
        } else {
            "未检测到 VoiceMind Mic 驱动。点击「安装驱动」按钮一键安装。".to_string()
        };

        Ok(ThirdPartyVirtualAudioDriverStatus {
            platform: "macos".to_string(),
            arch,
            supported: true,
            installed,
            status: status.to_string(),
            required_driver: "VoiceMind Mic".to_string(),
            official_url: String::new(),
            install_integration_allowed: true,
            device_names: crate::virtual_mic::list_devices().unwrap_or_default(),
            message,
        })
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Ok(ThirdPartyVirtualAudioDriverStatus {
            platform: std::env::consts::OS.to_string(),
            arch,
            supported: false,
            installed: false,
            status: "unsupported".to_string(),
            required_driver: String::new(),
            official_url: String::new(),
            install_integration_allowed: false,
            device_names: Vec::new(),
            message: "External virtual audio driver detection is not available on this platform.".to_string(),
        })
    }
}

/// Install VoiceMindMic.driver from bundled resources to /Library/Audio/Plug-Ins/HAL/
#[tauri::command]
pub async fn install_voicemind_mic_driver(app: tauri::AppHandle) -> Result<String, String> {
    #[cfg(not(target_os = "macos"))]
    {
        return Err("This feature is only available on macOS.".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        // Resolve the bundled driver from app resources
        let driver_resource = app.path()
            .resolve("bin/VoiceMindMic.driver", BaseDirectory::Resource)
            .map_err(|e| format!("Failed to resolve driver resource: {}", e))?;

        if !driver_resource.exists() {
            return Err(format!(
                "Driver bundle not found in app resources: {:?}",
                driver_resource
            ));
        }

        let driver_src = driver_resource.to_string_lossy().to_string();
        let target_dir = "/Library/Audio/Plug-Ins/HAL";
        let target = format!("{}/VoiceMindMic.driver", target_dir);

        // Use osascript to prompt for admin privileges
        let script = format!(
            r#"
do shell script "mkdir -p '{target_dir}' && rm -rf '{target}' && cp -R '{src}' '{target_dir}/' && chown -R root:wheel '{target}' && chmod -R go-w '{target}' && killall coreaudiod" with administrator privileges
"#,
            src = driver_src,
            target_dir = target_dir,
            target = target
        );

        let output = std::process::Command::new("osascript")
            .arg("-e")
            .arg(&script)
            .output()
            .map_err(|e| format!("Failed to run osascript: {}", e))?;

        if output.status.success() {
            // Verify installation
            if std::path::Path::new(&target).exists() {
                Ok("VoiceMind Mic 驱动安装成功！".to_string())
            } else {
                Err("安装命令执行成功但驱动文件未找到，请重试。".to_string())
            }
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("User canceled") || stderr.contains("-128") {
                Err("用户取消了安装。".to_string())
            } else {
                Err(format!("安装失败: {}", stderr))
            }
        }
    }
}

/// Uninstall VoiceMindMic.driver from /Library/Audio/Plug-Ins/HAL/
#[tauri::command]
pub async fn uninstall_voicemind_mic_driver() -> Result<String, String> {
    #[cfg(not(target_os = "macos"))]
    {
        return Err("This feature is only available on macOS.".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        let target = "/Library/Audio/Plug-Ins/HAL/VoiceMindMic.driver";

        // Nothing to do if already absent.
        if !std::path::Path::new(target).exists() {
            return Ok("驱动未安装，无需卸载。".to_string());
        }

        // Use osascript to prompt for admin privileges (mirrors install).
        let script = format!(
            r#"
do shell script "rm -rf '{target}' && killall coreaudiod" with administrator privileges
"#,
            target = target
        );

        let output = std::process::Command::new("osascript")
            .arg("-e")
            .arg(&script)
            .output()
            .map_err(|e| format!("Failed to run osascript: {}", e))?;

        if output.status.success() {
            // Verify removal
            if !std::path::Path::new(&target).exists() {
                Ok("VoiceMind Mic 驱动已卸载。".to_string())
            } else {
                Err("卸载命令执行成功但驱动文件仍存在，请重试。".to_string())
            }
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.contains("User canceled") || stderr.contains("-128") {
                Err("用户取消了卸载。".to_string())
            } else {
                Err(format!("卸载失败: {}", stderr))
            }
        }
    }
}

#[tauri::command]
pub async fn start_virtual_mic(
    _state: tauri::State<'_, crate::AppState>,
    device: Option<String>,
) -> Result<VirtualMicStatus, String> {
    #[cfg(windows)]
    let device_pattern = device.unwrap_or_else(|| "CABLE".into());
    #[cfg(target_os = "macos")]
    let device_pattern = device.unwrap_or_else(|| "".into());

    let queue = crate::virtual_mic::VirtualMicHandle::start(&device_pattern)?;
    let dev_name = queue.device_name();

    // Update global reference so network.rs pushes to the new queue
    crate::network::set_global_virtual_mic(queue);

    Ok(VirtualMicStatus { active: true, device: dev_name })
}

#[tauri::command]
pub async fn stop_virtual_mic(
    _state: tauri::State<'_, crate::AppState>,
) -> Result<VirtualMicStatus, String> {
    crate::virtual_mic::VirtualMicHandle::stop();
    crate::network::clear_global_virtual_mic();
    Ok(VirtualMicStatus { active: false, device: String::new() })
}

#[tauri::command]
pub async fn get_virtual_mic_status(
    _state: tauri::State<'_, crate::AppState>,
) -> Result<VirtualMicStatus, String> {
    // Read from the global static directly
    let (active, device) = {
        crate::network::get_virtual_mic_info()
    };
    Ok(VirtualMicStatus { active, device })
}

#[tauri::command]
pub async fn list_audio_devices() -> Result<Vec<String>, String> {
    crate::virtual_mic::list_devices()
}

// === Third-Party ASR Commands ===

#[tauri::command]
pub async fn get_third_party_settings(
    state: State<'_, AppState>,
) -> Result<crate::settings::ThirdPartyAsrSettings, String> {
    let store = state.settings_store.lock().await;
    Ok(store.get().third_party_asr)
}

#[derive(serde::Deserialize)]
pub struct ThirdPartyAsrConfigPayload {
    pub enabled: bool,
    pub app_name: String,
    pub shortcut: String,
    pub pre_delay_ms: u64,
    pub use_virtual_mic: bool,
}

#[tauri::command]
pub async fn save_third_party_settings(
    state: State<'_, AppState>,
    config: ThirdPartyAsrConfigPayload,
) -> Result<(), String> {
    // Validate shortcut if provided
    if !config.shortcut.is_empty() {
        crate::injection::parse_shortcut(&config.shortcut)?;
    }
    let mut store = state.settings_store.lock().await;
    let mut settings = store.get();
    settings.third_party_asr.enabled = config.enabled;
    settings.third_party_asr.app_name = config.app_name;
    settings.third_party_asr.shortcut = config.shortcut;
    settings.third_party_asr.pre_delay_ms = config.pre_delay_ms;
    settings.third_party_asr.use_virtual_mic = config.use_virtual_mic;
    store.update(settings)?;
    tracing::info!("Third-party ASR settings saved");
    Ok(())
}

// ── Third-party ASR profile commands (multi-app) ──


#[derive(serde::Serialize)]
pub struct ThirdPartyProfilesResponse {
    pub profiles: Vec<crate::settings::ThirdPartyProfile>,
    pub active_id: String,
    pub enabled: bool,
}

#[tauri::command]
pub async fn get_third_party_profiles(
    state: State<'_, AppState>,
) -> Result<ThirdPartyProfilesResponse, String> {
    let store = state.settings_store.lock().await;
    let (profiles, active_id, enabled) = store.get_third_party_profiles();
    Ok(ThirdPartyProfilesResponse { profiles, active_id, enabled })
}

#[tauri::command]
pub async fn save_third_party_profile(
    state: State<'_, AppState>,
    profile: crate::settings::ThirdPartyProfile,
) -> Result<(), String> {
    // Validate shortcut if provided
    if !profile.shortcut.is_empty() {
        crate::injection::parse_shortcut(&profile.shortcut)?;
    }
    let mut store = state.settings_store.lock().await;
    store.save_third_party_profile(profile)?;
    tracing::info!("Third-party ASR profile saved");
    Ok(())
}

#[tauri::command]
pub async fn delete_third_party_profile(
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let mut store = state.settings_store.lock().await;
    store.delete_third_party_profile(&id)?;
    tracing::info!("Third-party ASR profile deleted: {}", id);
    Ok(())
}

#[tauri::command]
pub async fn set_active_third_party_profile(
    state: State<'_, AppState>,
    id: String,
) -> Result<(), String> {
    let mut store = state.settings_store.lock().await;
    store.set_active_third_party_profile(&id)?;
    tracing::info!("Third-party ASR active profile set: {}", id);
    Ok(())
}

// ============================================================
// BLE (Bluetooth) commands — macOS only
// ============================================================

#[tauri::command]
pub async fn ble_start(state: State<'_, AppState>, app: tauri::AppHandle) -> Result<(), String> {
    let mgr = state.ble_manager.clone();

    // Wire up dependencies before starting
    mgr.set_app_handle(app);

    // Share the same PairingManager used by WiFi pairing (same pairing codes)
    let pairing_mgr = state.pairing_manager.clone();
    mgr.set_pairing_manager(pairing_mgr);

    // Share the same ConnectionManager for ASR pipeline routing
    let conn_mgr = state.connection_manager.clone();
    mgr.set_connection_manager(conn_mgr);

    // Share the same SettingsStore for third-party ASR setup
    let settings_store = state.settings_store.clone();
    mgr.set_settings_store(settings_store);

    // Persist BLE active state so it auto-starts on next launch
    {
        let mut store = state.settings_store.lock().await;
        let _ = store.set_ble_active(true);
        let _ = store.save();
    }

    mgr.start().await
}

#[tauri::command]
pub async fn ble_stop(state: State<'_, AppState>) -> Result<(), String> {
    let mgr = state.ble_manager.clone();

    // Persist BLE inactive state
    {
        let mut store = state.settings_store.lock().await;
        let _ = store.set_ble_active(false);
        let _ = store.save();
    }

    mgr.stop().await
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct BleStatusResult {
    pub state: String,
    pub device_name: Option<String>,
    pub error: Option<String>,
}

#[tauri::command]
pub async fn ble_status(state: State<'_, AppState>) -> Result<BleStatusResult, String> {
    let mgr = state.ble_manager.clone();
    let st = mgr.state();
    let result = match &st {
        crate::ble::BleState::Uninitialized => BleStatusResult {
            state: "uninitialized".into(),
            device_name: None,
            error: None,
        },
        crate::ble::BleState::Unavailable => BleStatusResult {
            state: "unavailable".into(),
            device_name: None,
            error: None,
        },
        crate::ble::BleState::Advertising => BleStatusResult {
            state: "advertising".into(),
            device_name: None,
            error: None,
        },
        crate::ble::BleState::Connected { device_name } => BleStatusResult {
            state: "connected".into(),
            device_name: Some(device_name.clone()),
            error: None,
        },
        crate::ble::BleState::Error { message } => BleStatusResult {
            state: "error".into(),
            device_name: None,
            error: Some(message.clone()),
        },
    };
    Ok(result)
}


#[cfg(test)]
mod tests {
    use super::normalize_history_playback_wav;

    fn test_wav_from_samples(samples: &[i16]) -> Vec<u8> {
        let sample_rate = 16_000u32;
        let channels = 1u16;
        let bits_per_sample = 16u16;
        let data_len = (samples.len() * 2) as u32;
        let byte_rate = sample_rate * channels as u32 * (bits_per_sample as u32 / 8);
        let block_align = channels * (bits_per_sample / 8);
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    fn peak_i16(pcm: &[u8]) -> i32 {
        pcm.chunks_exact(2)
            .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]) as i32)
            .map(i32::abs)
            .max()
            .unwrap_or(0)
    }

    #[test]
    fn history_playback_wav_is_normalized_for_quiet_recordings() {
        let original = test_wav_from_samples(&[0, 180, -240, 500, -500, 120]);
        let normalized = normalize_history_playback_wav(&original).expect("normalize playback wav");

        assert_eq!(original.len(), normalized.len());
        assert_eq!(&original[..44], &normalized[..44]);
        assert_eq!(peak_i16(&original[44..]), 500);
        assert!(
            peak_i16(&normalized[44..]) >= 20_000,
            "expected playback copy to be much louder"
        );
    }
}
