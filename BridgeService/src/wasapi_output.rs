//! Audio output via `cpal` — cross-platform audio I/O.
//!
//! Renders PCM audio (48kHz / 16-bit / mono) to a virtual audio cable
//! (VB-Cable, VAC, etc.) or to the default audio output device.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig};

const TARGET_SAMPLE_RATE: u32 = 48_000;
const TARGET_CHANNELS: u16 = 1;

/// A cpal-based audio renderer that feeds PCM to a virtual audio cable endpoint.
pub struct WasapiRenderer {
    running: Arc<AtomicBool>,
    device_pattern: String,
    stream: std::sync::Mutex<Option<cpal::Stream>>,
}

#[derive(Debug)]
pub enum RenderError {
    NoAudioHost,
    DeviceNotFound(String),
    NoOutputConfig(String),
    StreamCreate(String),
}

impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RenderError::NoAudioHost => write!(f, "No audio host available"),
            RenderError::DeviceNotFound(name) => write!(f, "Audio device not found: {name}"),
            RenderError::NoOutputConfig(msg) => write!(f, "No supported output config: {msg}"),
            RenderError::StreamCreate(msg) => write!(f, "Failed to create stream: {msg}"),
        }
    }
}

impl WasapiRenderer {
    /// Create a new renderer targeting the given device name pattern.
    /// Use `None` for the default render device, or a substring like "VB-Audio" or "CABLE".
    pub fn new(device_pattern: Option<&str>) -> Result<Self, RenderError> {
        Ok(Self {
            running: Arc::new(AtomicBool::new(false)),
            device_pattern: device_pattern.unwrap_or("default").to_string(),
            stream: std::sync::Mutex::new(None),
        })
    }

    /// List all active render (playback) audio devices.
    pub fn list_render_devices() -> Result<Vec<String>, RenderError> {
        let host = cpal::default_host();
        let mut names = Vec::new();

        if let Some(default) = host.default_output_device() {
            if let Ok(name) = default.name() {
                names.push(format!("{} (default)", name));
            }
        }

        if let Ok(mut devices) = host.output_devices() {
            while let Some(dev) = devices.next() {
                if let Ok(name) = dev.name() {
                    if !names.iter().any(|n| n.starts_with(&name)) {
                        names.push(name);
                    }
                }
            }
        }

        Ok(names)
    }

    /// Start rendering audio from the provided PCM source closure.
    /// The closure returns chunks of raw i16 PCM samples (48kHz mono).
    /// Return `None` to output silence.
    pub fn start<F>(&self, mut source: F) -> Result<(), RenderError>
    where
        F: FnMut() -> Option<Vec<u8>> + Send + 'static,
    {
        if self.running.load(Ordering::SeqCst) {
            return Ok(());
        }

        let host = cpal::default_host();

        // Find device
        let device = if self.device_pattern.is_empty() || self.device_pattern == "default" {
            host.default_output_device()
                .ok_or_else(|| RenderError::DeviceNotFound("default".into()))?
        } else {
            let mut found = None;
            let pattern_lower = self.device_pattern.to_lowercase();
            if let Ok(mut devices) = host.output_devices() {
                while let Some(dev) = devices.next() {
                    if let Ok(name) = dev.name() {
                        if name.to_lowercase().contains(&pattern_lower) {
                            found = Some(dev);
                            break;
                        }
                    }
                }
            }
            found.unwrap_or_else(|| {
                host.default_output_device()
                    .unwrap_or_else(|| {
                        panic!("No output device found matching '{}'", self.device_pattern)
                    })
            })
        };

        let dev_name = device.name().unwrap_or_else(|_| "unknown".into());
        eprintln!("Audio: using device: {}", dev_name);

        // Find a supported config — prefer 48kHz f32 (most universal)
        let supported_config = device
            .supported_output_configs()
            .map_err(|e| RenderError::NoOutputConfig(e.to_string()))?
            .find(|c| {
                c.channels() >= TARGET_CHANNELS
                    && c.sample_format() == SampleFormat::F32
                    && c.min_sample_rate().0 <= TARGET_SAMPLE_RATE
                    && c.max_sample_rate().0 >= TARGET_SAMPLE_RATE
            })
            .or_else(|| {
                // Fallback: i16 at 48kHz
                device.supported_output_configs().ok()?.find(|c| {
                    c.channels() >= TARGET_CHANNELS
                        && c.sample_format() == SampleFormat::I16
                        && c.min_sample_rate().0 <= TARGET_SAMPLE_RATE
                        && c.max_sample_rate().0 >= TARGET_SAMPLE_RATE
                })
            })
            .or_else(|| {
                // Fallback: any format at 48kHz
                device.supported_output_configs().ok()?.find(|c| {
                    c.channels() >= TARGET_CHANNELS
                        && c.min_sample_rate().0 <= TARGET_SAMPLE_RATE
                        && c.max_sample_rate().0 >= TARGET_SAMPLE_RATE
                })
            })
            .ok_or_else(|| RenderError::NoOutputConfig("no suitable config".into()))?
            .with_sample_rate(cpal::SampleRate(TARGET_SAMPLE_RATE));

        let sample_format = supported_config.sample_format();
        let config: StreamConfig = supported_config.into();

        eprintln!(
            "Audio: config — {}Hz, {}ch, {:?}",
            config.sample_rate.0, config.channels, sample_format
        );

        self.running.store(true, Ordering::SeqCst);
        let running = self.running.clone();

        // Build a PCM queue shared between the source thread and the audio callback
        let pcm_queue: Arc<std::sync::Mutex<Vec<u8>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
        let queue_clone = pcm_queue.clone();
        let running_clone = running.clone();

        // Source feeder thread: pulls from user's closure and pushes into queue
        thread::spawn(move || {
            while running_clone.load(Ordering::SeqCst) {
                match source() {
                    Some(chunk) => {
                        let mut q = queue_clone.lock().unwrap();
                        q.extend_from_slice(&chunk);
                        // Keep queue bounded to ~2 seconds
                        let max_bytes = TARGET_SAMPLE_RATE as usize * 2 * 2;
                        if q.len() > max_bytes {
                            let excess = q.len() - max_bytes;
                            q.drain(..excess);
                        }
                        drop(q);
                    }
                    None => {
                        // Source exhausted — drain remaining audio then stop
                        running_clone.store(false, Ordering::SeqCst);
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
        });

        // Audio stream callback
        let stream = match sample_format {
            SampleFormat::F32 => self.build_stream_f32(&device, &config, pcm_queue.clone(), running.clone())?,
            SampleFormat::I16 => self.build_stream_i16(&device, &config, pcm_queue.clone(), running.clone())?,
            SampleFormat::U8 => self.build_stream_u8(&device, &config, pcm_queue.clone(), running.clone())?,
            fmt => return Err(RenderError::StreamCreate(format!("Unsupported sample format: {:?}", fmt))),
        };

        stream
            .play()
            .map_err(|e| RenderError::StreamCreate(e.to_string()))?;

        // NOTE: cpal::Stream is !Send, so we store it on the main thread.
        // The caller must hold the WasapiRenderer alive to keep the stream alive.
        // When stop() is called, running becomes false and the feeder thread stops;
        // the actual Stream is dropped when WasapiRenderer is dropped.
        self.stream
            .lock()
            .unwrap()
            .replace(stream);

        Ok(())
    }

    fn build_stream_i16(
        &self,
        device: &cpal::Device,
        config: &StreamConfig,
        queue: Arc<std::sync::Mutex<Vec<u8>>>,
        running: Arc<AtomicBool>,
    ) -> Result<Stream, RenderError> {
        let channels = config.channels as usize;
        device
            .build_output_stream(
                config,
                move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                    if !running.load(Ordering::SeqCst) {
                        data.fill(0);
                        return;
                    }
                    let mut q = queue.lock().unwrap();
                    // Read i16 samples from queue
                    let samples_needed = data.len();
                    let bytes_needed = samples_needed * 2;

                    if channels == 1 {
                        // Mono: direct copy
                        let have = q.len().min(bytes_needed);
                        let samples_from_queue = have / 2;
                        for (i, slot) in data.iter_mut().enumerate() {
                            if i < samples_from_queue {
                                let byte_idx = i * 2;
                                *slot = i16::from_le_bytes([q[byte_idx], q[byte_idx + 1]]);
                            } else {
                                *slot = 0;
                            }
                        }
                        q.drain(..have);
                    } else {
                        // Multi-channel: mono→stereo expansion
                        let mono_samples_available = (q.len() / 2).min(samples_needed / channels);
                        for (i, slot) in data.iter_mut().enumerate() {
                            let ch = i % channels;
                            let frame = i / channels;
                            if frame < mono_samples_available && ch == 0 {
                                let byte_idx = frame * 2;
                                *slot = i16::from_le_bytes([q[byte_idx], q[byte_idx + 1]]);
                            } else if frame < mono_samples_available {
                                let byte_idx = frame * 2;
                                *slot = i16::from_le_bytes([q[byte_idx], q[byte_idx + 1]]);
                            } else {
                                *slot = 0;
                            }
                        }
                        let consumed = mono_samples_available * 2;
                        q.drain(..consumed);
                    }
                },
                |err| eprintln!("Audio stream error: {}", err),
                None,
            )
            .map_err(|e| RenderError::StreamCreate(e.to_string()))
    }

    fn build_stream_f32(
        &self,
        device: &cpal::Device,
        config: &StreamConfig,
        queue: Arc<std::sync::Mutex<Vec<u8>>>,
        running: Arc<AtomicBool>,
    ) -> Result<Stream, RenderError> {
        let channels = config.channels as usize;
        device
            .build_output_stream(
                config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    if !running.load(Ordering::SeqCst) {
                        data.fill(0.0);
                        return;
                    }
                    let mut q = queue.lock().unwrap();
                    let mono_samples_available = q.len() / 2;
                    let frames_needed = data.len() / channels;

                    for (i, slot) in data.iter_mut().enumerate() {
                        let ch = i % channels;
                        let frame = i / channels;
                        if frame < mono_samples_available {
                            let byte_idx = frame * 2;
                            let i16_val =
                                i16::from_le_bytes([q[byte_idx], q[byte_idx + 1]]);
                            *slot = (i16_val as f32) / (i16::MAX as f32);
                        } else {
                            *slot = 0.0;
                        }
                    }
                    let consumed = mono_samples_available.min(frames_needed) * 2;
                    q.drain(..consumed);
                },
                |err| eprintln!("Audio stream error: {}", err),
                None,
            )
            .map_err(|e| RenderError::StreamCreate(e.to_string()))
    }

    fn build_stream_u8(
        &self,
        device: &cpal::Device,
        config: &StreamConfig,
        queue: Arc<std::sync::Mutex<Vec<u8>>>,
        running: Arc<AtomicBool>,
    ) -> Result<Stream, RenderError> {
        let channels = config.channels as usize;
        device
            .build_output_stream(
                config,
                move |data: &mut [u8], _: &cpal::OutputCallbackInfo| {
                    if !running.load(Ordering::SeqCst) {
                        data.fill(128); // U8 silence = 128
                        return;
                    }
                    let mut q = queue.lock().unwrap();
                    let mono_samples_available = q.len() / 2;
                    let frames_needed = data.len() / channels;

                    for (i, slot) in data.iter_mut().enumerate() {
                        let frame = i / channels;
                        if frame < mono_samples_available {
                            let byte_idx = frame * 2;
                            let i16_val = i16::from_le_bytes([q[byte_idx], q[byte_idx + 1]]);
                            // Convert i16 [-32768..32767] to u8 [0..255]
                            *slot = ((i16_val as i32 + 32768) >> 8) as u8;
                        } else {
                            *slot = 128; // silence
                        }
                    }
                    let consumed = mono_samples_available.min(frames_needed) * 2;
                    q.drain(..consumed);
                },
                |err| eprintln!("Audio stream error: {}", err),
                None,
            )
            .map_err(|e| RenderError::StreamCreate(e.to_string()))
    }

    /// Stop the renderer.
    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// Check if the renderer is currently running.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_render_devices_succeeds() {
        let devices = WasapiRenderer::list_render_devices();
        match devices {
            Ok(list) => {
                println!("Render devices:");
                for d in &list {
                    println!("  - {}", d);
                }
                assert!(!list.is_empty(), "Should have at least one audio device");
            }
            Err(e) => {
                eprintln!("Could not list devices (expected in headless env): {e}");
            }
        }
    }
}
