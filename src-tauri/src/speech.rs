use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const MAX_RECORDS: usize = 1000;
const EXPIRY_DAYS: i64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub id: String,
    pub text: String,
    pub source: String,
    pub timestamp: String,
    pub session_id: Option<String>,
    #[serde(default)]
    pub audio_path: Option<String>,
    #[serde(default)]
    pub audio_sample_rate: Option<u32>,
    #[serde(default)]
    pub audio_channels: Option<u32>,
    #[serde(default)]
    pub audio_bytes: Option<usize>,
    #[serde(default)]
    pub audio_duration_ms: Option<u64>,
    #[serde(default)]
    pub engine: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryItem {
    pub id: String,
    pub text: String,
    pub source: String,
    pub timestamp: String,
    pub session_id: Option<String>,
    pub audio_path: Option<String>,
    pub audio_sample_rate: Option<u32>,
    pub audio_channels: Option<u32>,
    pub audio_bytes: Option<usize>,
    #[serde(default)]
    pub audio_duration_ms: Option<u64>,
    #[serde(default)]
    pub engine: Option<String>,
}

impl From<HistoryRecord> for HistoryItem {
    fn from(record: HistoryRecord) -> Self {
        HistoryItem {
            id: record.id,
            text: record.text,
            source: record.source,
            timestamp: record.timestamp,
            session_id: record.session_id,
            audio_path: record.audio_path,
            audio_sample_rate: record.audio_sample_rate,
            audio_channels: record.audio_channels,
            audio_bytes: record.audio_bytes,
            audio_duration_ms: record.audio_duration_ms,
            engine: record.engine,
        }
    }
}

pub struct HistoryStore {
    records: Vec<HistoryRecord>,
    storage_path: std::path::PathBuf,
}

impl HistoryStore {
    pub fn new(data_dir: &std::path::Path) -> Self {
        let storage_path = data_dir.join("history.json");

        let mut store = Self {
            records: Vec::new(),
            storage_path,
        };
        store.load();
        store.cleanup_expired();
        store
    }

    pub fn add(&mut self, text: String, source: String, session_id: Option<String>, engine: Option<String>) -> String {
        self.add_with_audio(text, source, session_id, None, None, None, None, None, engine)
    }

    pub fn add_with_audio(
        &mut self,
        text: String,
        source: String,
        session_id: Option<String>,
        audio_path: Option<String>,
        audio_sample_rate: Option<u32>,
        audio_channels: Option<u32>,
        audio_bytes: Option<usize>,
        audio_duration_ms: Option<u64>,
        engine: Option<String>,
    ) -> String {
        let now = chrono::Local::now();
        let id = Uuid::new_v4().to_string();
        let record = HistoryRecord {
            id: id.clone(),
            text,
            source,
            timestamp: now.format("%Y-%m-%d %H:%M:%S").to_string(),
            session_id,
            audio_path,
            audio_sample_rate,
            audio_channels,
            audio_bytes,
            audio_duration_ms,
            engine,
        };

        // Keep only last 1000 records
        if self.records.len() >= MAX_RECORDS {
            if let Some(record) = self.records.first() {
                Self::delete_audio_file(record.audio_path.as_deref());
            }
            self.records.remove(0);
        }

        self.records.push(record);
        self.save();
        id
    }

    pub fn get_all(&self) -> Vec<HistoryItem> {
        // Return in reverse order (newest first)
        self.records
            .iter()
            .rev()
            .map(|r| r.clone().into())
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<HistoryItem> {
        self.records
            .iter()
            .find(|r| r.id == id)
            .cloned()
            .map(Into::into)
    }

    pub fn update_text(&mut self, id: &str, text: String) -> bool {
        if let Some(record) = self.records.iter_mut().find(|r| r.id == id) {
            record.text = text;
            self.save();
            true
        } else {
            false
        }
    }

    pub fn cleanup_expired(&mut self) {
        self.cleanup_expired_with_days(EXPIRY_DAYS as u32);
    }

    pub fn cleanup_expired_with_days(&mut self, days: u32) {
        let expiry = chrono::Local::now() - chrono::Duration::days(days as i64);
        let expiry_naive = expiry.naive_local();
        self.records.retain(|r| {
            if let Ok(dt) = NaiveDateTime::parse_from_str(&r.timestamp, "%Y-%m-%d %H:%M:%S") {
                dt > expiry_naive
            } else {
                true
            }
        });
    }

    pub fn delete(&mut self, id: &str) {
        if let Some(record) = self.records.iter().find(|r| r.id == id) {
            Self::delete_audio_file(record.audio_path.as_deref());
        }
        self.records.retain(|r| r.id != id);
        self.save();
    }

    pub fn clear(&mut self) {
        for record in &self.records {
            Self::delete_audio_file(record.audio_path.as_deref());
        }
        self.records.clear();
        self.save();
    }

    pub fn search(&self, query: &str) -> Vec<HistoryItem> {
        let query_lower = query.to_lowercase();
        self.records
            .iter()
            .filter(|r| r.text.to_lowercase().contains(&query_lower))
            .map(|r| r.clone().into())
            .collect()
    }

    pub fn cleanup_expired_and_save(&mut self) {
        self.cleanup_expired();
        self.save();
    }

    pub fn save(&self) {
        if let Some(parent) = self.storage_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        if let Ok(data) = serde_json::to_string_pretty(&self.records) {
            std::fs::write(&self.storage_path, data).ok();
        }
    }

    fn load(&mut self) {
        if let Ok(data) = std::fs::read_to_string(&self.storage_path) {
            if let Ok(records) = serde_json::from_str::<Vec<HistoryRecord>>(&data) {
                self.records = records;
                if self.enrich_audio_metadata() {
                    self.save();
                }
            }
        }
    }

    fn enrich_audio_metadata(&mut self) -> bool {
        let mut changed = false;
        for record in &mut self.records {
            let Some(path) = record.audio_path.as_deref() else {
                continue;
            };
            if let Ok(metadata) = std::fs::metadata(path) {
                let file_bytes = metadata.len() as usize;
                if record.audio_bytes != Some(file_bytes) {
                    record.audio_bytes = Some(file_bytes);
                    changed = true;
                }
            }
            if record.audio_duration_ms.is_none() {
                if let (Some(bytes), Some(sample_rate), Some(channels)) = (
                    record.audio_bytes,
                    record.audio_sample_rate,
                    record.audio_channels,
                ) {
                    if sample_rate > 0 && channels > 0 {
                        let pcm_bytes = bytes.saturating_sub(44);
                        record.audio_duration_ms = Some(
                            (pcm_bytes as u64 * 1000) / (sample_rate as u64 * channels as u64 * 2),
                        );
                        changed = true;
                    }
                }
            }
            if record.text.contains("????") {
                record.text = "WeChat original audio".to_string();
                changed = true;
            }
        }
        changed
    }

    fn delete_audio_file(path: Option<&str>) {
        if let Some(path) = path {
            let _ = std::fs::remove_file(path);
        }
    }
}
