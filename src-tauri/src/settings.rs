use serde::{Deserialize, Serialize};

fn default_theme() -> String {
    "system".to_string()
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
    "Ctrl+Win".to_string()
}
fn default_third_party_shortcut_mode() -> String {
    "hold".to_string()
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub language: String,
    pub injection_method: String,
    pub server_port: u16,
    pub hotkey: String,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_retention_days")]
    pub history_retention_days: u32,
    #[serde(default)]
    pub asr_engine: String,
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

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: "zh-CN".to_string(),
            injection_method: "keyboard".to_string(),
            server_port: 8765,
            hotkey: "".to_string(),
            theme: "system".to_string(),
            history_retention_days: 30,
            asr_engine: "cloud".to_string(),
            bonjour: BonjourSettings { enabled: true },
            asr: AsrSettings {
                provider: "".to_string(),
                app_id: "".to_string(),
                access_key: "".to_string(),
                access_key_secret: "".to_string(),
                resource_id: "volc.bigasr.sauc.duration".to_string(),
                asr_language: "zh-CN".to_string(),
            },
            qwen3_asr: Qwen3AsrSettings::default(),
            onboarding_completed: false,
            virtual_mic: VirtualMicSettings::default(),
            third_party_asr: ThirdPartyAsrSettings::default(),
        }
    }
}

pub struct SettingsStore {
    settings: Settings,
    storage_path: std::path::PathBuf,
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
}
