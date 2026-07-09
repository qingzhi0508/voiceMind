use serde::{Deserialize, Serialize};

fn default_theme() -> String {
    "system".to_string()
}
fn default_accent() -> String {
    "amber".to_string()
}
fn default_retention_days() -> u32 {
    30
}
fn default_virtual_mic_endpoint_name() -> String {
    "VoiceMind Virtual Microphone".to_string()
}
fn default_virtual_mic_mode() -> String {
    "bridge".to_string()
}
fn default_virtual_mic_sample_rate() -> u32 {
    48_000
}
fn default_third_party_pre_delay_ms() -> u64 {
    100
}
fn default_app_name_wechat() -> String {
    "\u{5fae}\u{4fe1}".to_string()
}
fn default_third_party_shortcut() -> String {
    "右 Alt".to_string()
}
fn default_third_party_shortcut_mode() -> String {
    "hold".to_string()
}
fn default_true() -> bool {
    true
}
fn default_hotkey_mode() -> String {
    "ptt".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub language: String,
    pub injection_method: String,
    pub server_port: u16,
    pub hotkey: String,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_accent")]
    pub accent: String,
    #[serde(default = "default_retention_days")]
    pub history_retention_days: u32,
    #[serde(default)]
    pub asr_engine: String,
    /// Windows-only: set true after the bundled SenseVoice model has been
    /// seeded (copied) to the writable models dir on first launch. Prevents
    /// re-seeding after a user manually deletes the model.
    #[serde(default)]
    pub sensevoice_seeded: bool,
    pub bonjour: BonjourSettings,
    pub asr: AsrSettings,
    #[serde(default)]
    pub qwen3_asr: Qwen3AsrSettings,
    #[serde(default)]
    pub onboarding_completed: bool,
    #[serde(default)]
    pub virtual_mic: VirtualMicSettings,
    #[serde(default)]
    pub third_party_asr: ThirdPartyAsrSettings,
    #[serde(default)]
    pub third_party_asr_profiles: Vec<ThirdPartyProfile>,
    #[serde(default)]
    pub third_party_active_profile_id: String,
    #[serde(default = "default_true")]
    pub third_party_enabled: bool,
    #[serde(default)]
    pub ble_active: bool,
    #[serde(default)]
    pub data_dir: Option<String>,
    // ── Global recording hotkey (invokes local-microphone recognition) ──
    /// The key combo string recorded by the shortcut recorder, e.g.
    /// "右 Alt" or "左 Ctrl+Shift+V". Empty means disabled.
    #[serde(default)]
    pub local_mic_hotkey: String,
    /// Behavior mode: "ptt" (push-to-talk, hold) or "toggle" (press to start/stop).
    #[serde(default = "default_hotkey_mode")]
    pub local_mic_hotkey_mode: String,
    /// Whether the global hotkey + local mic capture feature is enabled.
    #[serde(default = "default_true")]
    pub local_mic_enabled: bool,
    /// Preferred input device name; empty = system default input device.
    #[serde(default)]
    pub local_mic_device: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualMicSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_virtual_mic_mode")]
    pub mode: String,
    #[serde(default = "default_virtual_mic_endpoint_name")]
    pub endpoint_name: String,
    #[serde(default = "default_virtual_mic_sample_rate")]
    pub preferred_sample_rate: u32,
    #[serde(default)]
    pub auto_trigger_hotkey: bool,
}

impl Default for VirtualMicSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: default_virtual_mic_mode(),
            endpoint_name: default_virtual_mic_endpoint_name(),
            preferred_sample_rate: default_virtual_mic_sample_rate(),
            auto_trigger_hotkey: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BonjourSettings {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Qwen3AsrSettings {
    #[serde(default = "default_qwen3_model_size")]
    pub model_size: String,
    #[serde(default = "default_qwen3_language")]
    pub language: String,
}

fn default_qwen3_model_size() -> String {
    "0.6b".to_string()
}
fn default_qwen3_language() -> String {
    "auto".to_string()
}

impl Default for Qwen3AsrSettings {
    fn default() -> Self {
        Self {
            model_size: default_qwen3_model_size(),
            language: default_qwen3_language(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrSettings {
    pub provider: String,
    pub app_id: String,
    #[serde(alias = "access_key_id")]
    pub access_key: String,
    #[serde(default)]
    pub access_key_secret: String, // kept for backward compat, not used by new API
    #[serde(alias = "cluster")]
    pub resource_id: String,
    pub asr_language: String,
    #[serde(default)]
    pub auth_mode: String, // "new" = 新版控制台单 API Key (X-Api-Key)；其它/空 = 旧版三头鉴权
    #[serde(default)]
    pub api_key: String, // 新版控制台单个 API Key
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThirdPartyAsrSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_app_name_wechat")]
    pub app_name: String,
    #[serde(default = "default_third_party_shortcut")]
    pub shortcut: String,
    #[serde(default = "default_third_party_shortcut_mode")]
    pub shortcut_mode: String,
    #[serde(default = "default_third_party_pre_delay_ms")]
    pub pre_delay_ms: u64,
    #[serde(default = "default_true")]
    pub use_virtual_mic: bool,
}

impl Default for ThirdPartyAsrSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            app_name: "\u{5fae}\u{4fe1}".to_string(),
            shortcut: default_third_party_shortcut(),
            shortcut_mode: default_third_party_shortcut_mode(),
            pre_delay_ms: default_third_party_pre_delay_ms(),
            use_virtual_mic: true,
        }
    }
}

// ── Third-party ASR profile (multi-app support) ──

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThirdPartyProfile {
    pub id: String,
    pub name: String,
    pub shortcut: String,
    pub shortcut_mode: String,
    pub pre_delay_ms: u64,
    pub use_virtual_mic: bool,
    pub builtin: bool,
}

impl ThirdPartyProfile {
    pub fn builtin_defaults() -> Vec<Self> {
        vec![
            Self {
                id: "builtin-wechat".into(),
                name: "\u{5fae}\u{4fe1}".into(),
                shortcut: "右 Alt".into(),
                shortcut_mode: "hold".into(),
                pre_delay_ms: 100,
                use_virtual_mic: true,
                builtin: true,
            },
            Self {
                id: "builtin-sogou".into(),
                name: "\u{641c}\u{72d7}".into(),
                shortcut: "Ctrl+Shift+S".into(),
                shortcut_mode: "hold".into(),
                pre_delay_ms: 100,
                use_virtual_mic: true,
                builtin: true,
            },
            Self {
                id: "builtin-doubao".into(),
                name: "\u{8c46}\u{5305}".into(),
                shortcut: "Ctrl+J".into(),
                shortcut_mode: "hold".into(),
                pre_delay_ms: 100,
                use_virtual_mic: true,
                builtin: true,
            },
        ]
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "zh-CN".to_string(),
            injection_method: "keyboard".to_string(),
            server_port: 8765,
            hotkey: "".to_string(),
            theme: "system".to_string(),
            accent: "amber".to_string(),
            history_retention_days: 30,
            asr_engine: if cfg!(target_os = "macos") {
                "local".to_string()
            } else {
                "sensevoice".to_string()
            },
            sensevoice_seeded: false,
            bonjour: BonjourSettings { enabled: true },
            asr: AsrSettings {
                provider: "".to_string(),
                app_id: "".to_string(),
                access_key: "".to_string(),
                access_key_secret: "".to_string(),
                resource_id: "volc.seedasr.sauc.duration".to_string(),
                asr_language: "zh-CN".to_string(),
                auth_mode: "".to_string(),
                api_key: "".to_string(),
            },
            qwen3_asr: Qwen3AsrSettings::default(),
            onboarding_completed: false,
            virtual_mic: VirtualMicSettings::default(),
            third_party_asr: ThirdPartyAsrSettings::default(),
            third_party_asr_profiles: vec![],
            third_party_active_profile_id: String::new(),
            third_party_enabled: true,
            ble_active: false,
            data_dir: None,
            local_mic_hotkey: String::new(),
            local_mic_hotkey_mode: default_hotkey_mode(),
            local_mic_enabled: true,
            local_mic_device: String::new(),
        }
    }
}

pub struct SettingsStore {
    settings: Settings,
    storage_path: std::path::PathBuf,
    /// When the local-mic feature temporarily swaps the ASR engine (because the
    /// user's configured engine can't do live local capture), the original
    /// engine is stashed here and restored after the session ends. In-memory
    /// only (not persisted).
    saved_asr_engine: Option<String>,
}

impl SettingsStore {
    pub fn new() -> Self {
        let storage_path = dirs::data_local_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("VoiceMind")
            .join("settings.json");

        let mut store = Self {
            settings: Settings::default(),
            storage_path,
            saved_asr_engine: None,
        };
        store.load();
        store
    }

    pub fn load(&mut self) {
        if let Ok(data) = std::fs::read_to_string(&self.storage_path) {
            if let Ok(settings) = serde_json::from_str::<Settings>(&data) {
                self.settings = settings;
            }
        }
        self.migrate_third_party_profiles();
    }

    /// Migrate from the old single ThirdPartyAsrSettings to the new multi-profile system.
    fn migrate_third_party_profiles(&mut self) {
        if !self.settings.third_party_asr_profiles.is_empty() {
            return; // already migrated
        }

        let old = &self.settings.third_party_asr;

        // Create a migrated profile from old settings (only if old has non-default data)
        let migrated = ThirdPartyProfile {
            id: "migrated".into(),
            name: if old.app_name.is_empty() {
                "\u{5fae}\u{4fe1}".into()
            } else {
                old.app_name.clone()
            },
            shortcut: old.shortcut.clone(),
            shortcut_mode: old.shortcut_mode.clone(),
            pre_delay_ms: old.pre_delay_ms,
            use_virtual_mic: old.use_virtual_mic,
            builtin: false,
        };

        self.settings.third_party_asr_profiles = vec![migrated];
        self.settings.third_party_active_profile_id = "migrated".into();
        self.settings.third_party_enabled = old.enabled;

        if let Err(e) = self.save() {
            tracing::warn!("Failed to persist third-party profile migration: {}", e);
        }
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.storage_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create directory: {}", e))?;
        }
        let data = serde_json::to_string_pretty(&self.settings)
            .map_err(|e| format!("Failed to serialize settings: {}", e))?;
        std::fs::write(&self.storage_path, data)
            .map_err(|e| format!("Failed to write settings: {}", e))?;
        Ok(())
    }

    pub fn get(&self) -> Settings {
        self.settings.clone()
    }

    pub fn update(&mut self, settings: Settings) -> Result<(), String> {
        self.settings = settings;
        self.save()
    }

    pub fn get_language(&self) -> String {
        self.settings.language.clone()
    }

    pub fn set_language(&mut self, language: String) -> Result<(), String> {
        self.settings.language = language;
        self.save()
    }

    pub fn get_injection_method(&self) -> String {
        self.settings.injection_method.clone()
    }

    pub fn set_injection_method(&mut self, method: String) -> Result<(), String> {
        self.settings.injection_method = method;
        self.save()
    }

    pub fn get_server_port(&self) -> u16 {
        self.settings.server_port
    }

    pub fn set_server_port(&mut self, port: u16) -> Result<(), String> {
        self.settings.server_port = port;
        self.save()
    }

    pub fn get_hotkey(&self) -> String {
        self.settings.hotkey.clone()
    }

    pub fn set_hotkey(&mut self, hotkey: String) -> Result<(), String> {
        self.settings.hotkey = hotkey;
        self.save()
    }

    // ── Local-mic global hotkey ──

    pub fn get_local_mic_hotkey(&self) -> String {
        self.settings.local_mic_hotkey.clone()
    }

    pub fn set_local_mic_hotkey(&mut self, hotkey: String) -> Result<(), String> {
        self.settings.local_mic_hotkey = hotkey;
        self.save()
    }

    pub fn get_local_mic_hotkey_mode(&self) -> String {
        self.settings.local_mic_hotkey_mode.clone()
    }

    pub fn set_local_mic_hotkey_mode(&mut self, mode: String) -> Result<(), String> {
        self.settings.local_mic_hotkey_mode = mode;
        self.save()
    }

    pub fn get_local_mic_enabled(&self) -> bool {
        self.settings.local_mic_enabled
    }

    pub fn set_local_mic_enabled(&mut self, enabled: bool) -> Result<(), String> {
        self.settings.local_mic_enabled = enabled;
        self.save()
    }

    pub fn get_local_mic_device(&self) -> String {
        self.settings.local_mic_device.clone()
    }

    pub fn set_local_mic_device(&mut self, device: String) -> Result<(), String> {
        self.settings.local_mic_device = device;
        self.save()
    }

    /// Temporarily swap the active ASR engine for a local-mic session (the
    /// user's configured engine may not support live local capture, e.g.
    /// "local" system speech or "third_party"). The original engine is saved
    /// in memory and restored by [`restore_asr_engine_after_local_mic`]. This
    /// is intentionally NOT persisted so a crash mid-session can't strand the
    /// saved engine on the fallback value; handle_audio_start reads the
    /// in-memory settings, which is what matters for the live session.
    pub fn set_asr_engine_for_local_mic(&mut self, engine: &str) -> Result<(), String> {
        if self.saved_asr_engine.is_none() {
            self.saved_asr_engine = Some(self.settings.asr_engine.clone());
        }
        self.settings.asr_engine = engine.to_string();
        Ok(())
    }

    /// Restore the ASR engine saved by [`set_asr_engine_for_local_mic`], if any.
    pub fn restore_asr_engine_after_local_mic(&mut self) -> Result<(), String> {
        if let Some(orig) = self.saved_asr_engine.take() {
            self.settings.asr_engine = orig;
            self.save()
        } else {
            Ok(())
        }
    }

    pub fn set_ble_active(&mut self, active: bool) -> Result<(), String> {
        self.settings.ble_active = active;
        self.save()
    }

    // ── Third-party profile helpers ──

    pub fn get_third_party_profiles(&self) -> (Vec<ThirdPartyProfile>, String, bool) {
        let profiles = if self.settings.third_party_asr_profiles.is_empty() {
            ThirdPartyProfile::builtin_defaults()
        } else {
            self.settings.third_party_asr_profiles.clone()
        };
        let active_id = if self.settings.third_party_active_profile_id.is_empty() {
            profiles.first().map(|p| p.id.clone()).unwrap_or_default()
        } else {
            self.settings.third_party_active_profile_id.clone()
        };
        (profiles, active_id, self.settings.third_party_enabled)
    }

    pub fn get_active_third_party_profile(&self) -> Option<ThirdPartyProfile> {
        let (profiles, active_id, _) = self.get_third_party_profiles();
        profiles.into_iter().find(|p| p.id == active_id)
    }

    pub fn save_third_party_profile(&mut self, profile: ThirdPartyProfile) -> Result<(), String> {
        if profile.name.trim().is_empty() {
            return Err("Profile name cannot be empty".into());
        }
        let profiles = &mut self.settings.third_party_asr_profiles;
        if let Some(existing) = profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile;
        } else {
            profiles.push(profile);
        }
        self.save()
    }

    pub fn delete_third_party_profile(&mut self, id: &str) -> Result<(), String> {
        let profiles = &mut self.settings.third_party_asr_profiles;
        let target = profiles.iter().find(|p| p.id == id);
        match target {
            Some(p) if p.builtin => Err("Cannot delete built-in profile".into()),
            Some(_) => {
                profiles.retain(|p| p.id != id);
                if self.settings.third_party_active_profile_id == id {
                    self.settings.third_party_active_profile_id =
                        profiles.first().map(|p| p.id.clone()).unwrap_or_default();
                }
                self.save()
            }
            None => Err("Profile not found".into()),
        }
    }

    pub fn set_active_third_party_profile(&mut self, id: &str) -> Result<(), String> {
        if !self.settings.third_party_asr_profiles.iter().any(|p| p.id == id) {
            return Err("Profile not found".into());
        }
        self.settings.third_party_active_profile_id = id.to_string();
        self.save()
    }

    pub fn set_third_party_enabled(&mut self, enabled: bool) -> Result<(), String> {
        self.settings.third_party_enabled = enabled;
        self.save()
    }

    /// Returns the default data directory (always under LOCALAPPDATA).
    pub fn default_data_dir() -> std::path::PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| std::path::PathBuf::from("."))
            .join("VoiceMind")
    }

    /// Returns the configured data directory, or the default if none is set.
    pub fn get_data_dir(&self) -> std::path::PathBuf {
        if let Some(ref dir) = self.settings.data_dir {
            if !dir.is_empty() {
                let path = std::path::PathBuf::from(dir);
                let _ = std::fs::create_dir_all(&path);
                return path;
            }
        }
        Self::default_data_dir()
    }

    /// Validates and sets a custom data directory.
    pub fn set_data_dir(&mut self, dir: Option<String>) -> Result<(), String> {
        if let Some(ref d) = dir {
            if !d.is_empty() {
                let path = std::path::PathBuf::from(d);
                std::fs::create_dir_all(&path)
                    .map_err(|e| format!("Cannot create directory: {}", e))?;
                let test_file = path.join(".voicemind_write_test");
                std::fs::write(&test_file, b"test")
                    .map_err(|e| format!("Directory is not writable: {}", e))?;
                let _ = std::fs::remove_file(&test_file);
            }
        }
        tracing::info!("data_dir changing to: {:?}", dir);
        self.settings.data_dir = dir;
        self.save()
    }
}

/// Read the data_dir from the settings file on disk without requiring a live SettingsStore.
/// Used during early initialization before AppState is fully constructed.
pub fn read_data_dir_from_disk() -> std::path::PathBuf {
    let settings_path = dirs::data_local_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("VoiceMind")
        .join("settings.json");

    if let Ok(data) = std::fs::read_to_string(&settings_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&data) {
            if let Some(dir) = val.get("data_dir").and_then(|v| v.as_str()) {
                if !dir.is_empty() {
                    return std::path::PathBuf::from(dir);
                }
            }
        }
    }
    SettingsStore::default_data_dir()
}

/// Writable directory for downloaded ASR models (used by both the qwen3 binary
/// engine and the qwen3-onnx engine).
///
/// - **Windows**: legacy `%LOCALAPPDATA%\com.voicemind.voiceinput\models` — kept
///   for back-compat so already-downloaded models aren't orphaned.
/// - **macOS / Linux**: under the app's per-user data dir
///   (`~/Library/Application Support/VoiceMind/models`). This is absolute and
///   writable even inside a signed `.app` bundle, whose CWD / exe-dir is
///   read-only. The previous CWD-relative fallback (`./models`) resolved to the
///   read-only root `/` in an installed app and made model downloads fail with
///   "Read-only file system (os error 30)".
pub fn models_dir() -> std::path::PathBuf {
    #[cfg(target_os = "windows")]
    {
        let lad = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
        std::path::PathBuf::from(lad)
            .join("com.voicemind.voiceinput")
            .join("models")
    }
    #[cfg(not(target_os = "windows"))]
    {
        read_data_dir_from_disk().join("models")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_asr_engine_matches_platform() {
        // macOS 默认本机系统语音识别；Windows 仍默认 SenseVoice（内置模型）。
        let expected = if cfg!(target_os = "macos") { "local" } else { "sensevoice" };
        assert_eq!(Settings::default().asr_engine, expected);
    }
}
