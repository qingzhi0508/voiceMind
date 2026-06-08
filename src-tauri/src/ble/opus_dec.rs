//! Opus decoder wrapper for BLE audio.
//!
//! Decodes Opus frames (16kHz mono, 24kbps) into PCM16 for the virtual mic.

use opus::Channels;
use tracing::{error, info};

/// Opus decoder configuration for VoiceMind BLE.
/// Matches iPhone encoder settings: 16kHz mono, 24kbps, 20ms frames.
pub const OPUS_SAMPLE_RATE: u32 = 16000;
pub const OPUS_CHANNELS: Channels = Channels::Mono;
pub const OPUS_FRAME_DURATION_MS: u32 = 20;
/// Samples per 20ms frame at 16kHz.
pub const OPUS_FRAME_SAMPLES: usize = (OPUS_SAMPLE_RATE as usize * OPUS_FRAME_DURATION_MS as usize) / 1000;

/// Wrapper around the Opus decoder with error handling.
pub struct OpusDecoder {
    decoder: opus::Decoder,
}

impl OpusDecoder {
    /// Create a new Opus decoder for 16kHz mono audio.
    pub fn new() -> Result<Self, String> {
        let decoder = opus::Decoder::new(OPUS_SAMPLE_RATE, OPUS_CHANNELS)
            .map_err(|e| format!("Failed to create Opus decoder: {}", e))?;
        info!("[BLE Opus] Decoder created: {}Hz mono", OPUS_SAMPLE_RATE);
        Ok(Self { decoder })
    }

    /// Decode an Opus frame into PCM i16 samples.
    ///
    /// Returns the decoded samples as interleaved i16 values.
    /// Each 20ms frame at 16kHz mono produces 320 samples (640 bytes).
    pub fn decode(&mut self, opus_data: &[u8]) -> Result<Vec<i16>, String> {
        let mut output = vec![0i16; OPUS_FRAME_SAMPLES * 2]; // extra space for safety
        let samples = self
            .decoder
            .decode(opus_data, &mut output, false)
            .map_err(|e| format!("Opus decode error: {}", e))?;
        output.truncate(samples);
        Ok(output)
    }

    /// Decode an Opus frame and convert to little-endian PCM bytes.
    pub fn decode_to_pcm_bytes(&mut self, opus_data: &[u8]) -> Result<Vec<u8>, String> {
        let samples = self.decode(opus_data)?;
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_decoder_creation() {
        let decoder = OpusDecoder::new();
        assert!(decoder.is_ok(), "Opus decoder should create successfully");
    }
}
