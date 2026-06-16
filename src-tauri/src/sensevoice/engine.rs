use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineSenseVoiceModelConfig};
use std::path::Path;

/// Offline SenseVoice recognizer. Create once (load), call transcribe per segment.
/// The heavy OfflineRecognizer is reused across calls; sherpa-onnx handles all
/// frontend (fbank/LFR/CMVN/CTC/SentencePiece) internally.
pub struct SenseVoiceEngine {
    recognizer: OfflineRecognizer,
}

impl SenseVoiceEngine {
    /// Load the model from a directory containing model.int8.onnx + tokens.txt.
    pub fn new(model_dir: &Path) -> Result<Self, String> {
        let model = model_dir.join("model.int8.onnx");
        let tokens = model_dir.join("tokens.txt");
        if !model.exists() {
            return Err(format!("model not found: {}", model.display()));
        }
        if !tokens.exists() {
            return Err(format!("tokens not found: {}", tokens.display()));
        }

        let mut cfg = OfflineRecognizerConfig::default();
        cfg.model_config.sense_voice = OfflineSenseVoiceModelConfig {
            model: Some(model.to_string_lossy().to_string()),
            language: Some("auto".to_string()),
            use_itn: true,
        };
        cfg.model_config.tokens = Some(tokens.to_string_lossy().to_string());
        cfg.model_config.provider = Some("cpu".to_string());
        cfg.model_config.num_threads = 2;

        let recognizer = OfflineRecognizer::create(&cfg)
            .ok_or_else(|| "Failed to create SenseVoice recognizer".to_string())?;
        Ok(Self { recognizer })
    }

    /// Transcribe 16kHz mono f32 samples → text.
    pub fn transcribe(&self, samples: &[f32], sample_rate: u32) -> Result<String, String> {
        if samples.len() < 1600 {
            return Err("Audio too short (< 0.1s)".into());
        }
        let stream = self.recognizer.create_stream();
        stream.accept_waveform(sample_rate as i32, samples);
        self.recognizer.decode(&stream);
        Ok(stream.get_result().map(|r| r.text).unwrap_or_default())
    }
}

// Safe to share across threads via Arc (mirrors qwen3_onnx::engine::Qwen3AsrEngine).
unsafe impl Send for SenseVoiceEngine {}
unsafe impl Sync for SenseVoiceEngine {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires model at <models_dir>/sensevoice-small; run after download"]
    fn transcribe_smoke() {
        let dir = crate::sensevoice::model::get_model_dir();
        if !dir.exists() {
            return;
        }
        let engine = SenseVoiceEngine::new(&dir).expect("load");
        let silence = vec![0.0f32; 16000];
        let text = engine.transcribe(&silence, 16000).expect("transcribe");
        assert!(text.len() < 1000);
    }
}
