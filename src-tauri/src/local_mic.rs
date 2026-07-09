//! Local microphone capture for the global hotkey feature.
//!
//! When the user presses the configured global hotkey, we capture audio from
//! the computer's own microphone via `cpal`, downmix to mono, resample to
//! 16kHz s16le, and feed it into the *existing* ASR pipeline through
//! `ConnectionManager::process_ble_audio_*` using a synthetic connection
//! (`LOCAL_MIC_CONN_ID`). This reuses the full phone-audio recognition path
//! (engine selection, VAD, streaming, injection, overlay, history) without a
//! real TCP/BLE transport.
//!
//! This module is intentionally cross-platform: `cpal` is used on both Windows
//! and macOS. The capture callback runs on a `cpal` audio thread; samples are
//! pushed into a [`PcmQueue`] (ring buffer) and drained by a tokio task that
//! forwards chunks to the connection manager.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tracing::{error, info, warn};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Device, SampleFormat, Stream, StreamConfig};

/// The synthetic connection id used to drive the ASR pipeline for local mic.
pub const LOCAL_MIC_CONN_ID: &str = "__local_mic__";

/// Target format expected by every ASR engine: 16kHz, mono, 16-bit signed LE.
const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Shared ring buffer of 16kHz mono s16le bytes, bridging the realtime cpal
/// capture callback thread and the async drain task that feeds the pipeline.
#[derive(Default)]
struct PcmQueue {
    data: std::sync::Mutex<Vec<u8>>,
    running: AtomicBool,
}

impl PcmQueue {
    fn new() -> Self {
        Self {
            data: std::sync::Mutex::new(Vec::with_capacity(16000 * 2)),
            running: AtomicBool::new(false),
        }
    }

    fn push(&self, pcm: &[u8]) {
        if !self.running.load(Ordering::SeqCst) {
            return;
        }
        if let Ok(mut q) = self.data.lock() {
            q.extend_from_slice(pcm);
            // Cap at ~2s of audio (16k samples * 2 bytes) to bound memory.
            let max_bytes = 16000 * 2 * 2;
            if q.len() > max_bytes {
                let excess = q.len() - max_bytes;
                q.drain(..excess);
            }
        }
    }

    fn drain(&self) -> Vec<u8> {
        if let Ok(mut q) = self.data.lock() {
            let out = q.clone();
            q.clear();
            out
        } else {
            Vec::new()
        }
    }

    fn clear(&self) {
        if let Ok(mut q) = self.data.lock() {
            q.clear();
        }
    }
}

unsafe impl Send for PcmQueue {}
unsafe impl Sync for PcmQueue {}

/// Owns a live cpal input stream (kept alive on a dedicated audio thread) and
/// the drain task that forwards audio to the ASR pipeline. The cpal `Stream`
/// is NOT stored here directly (it is `!Send` on some platforms and contains
/// native handles); instead the audio thread owns it and exits when
/// `running` flips to false. Dropping this stops capture.
pub struct LocalMicCapture {
    queue: Arc<PcmQueue>,
    audio_thread: Option<std::thread::JoinHandle<()>>,
    drain_handle: Option<tokio::task::JoinHandle<()>>,
}

impl LocalMicCapture {
    /// Start capturing from the given input device (empty/"default" = system
    /// default input). `conn_mgr` must be the shared connection manager; the
    /// drain task forwards PCM via `process_ble_audio_data` using
    /// [`LOCAL_MIC_CONN_ID`].
    pub fn start(
        device_pattern: &str,
        conn_mgr: Arc<tokio::sync::Mutex<crate::network::ConnectionManager>>,
    ) -> Result<Self, String> {
        use std::sync::mpsc;

        let queue = Arc::new(PcmQueue::new());
        let pattern = device_pattern.to_string();
        let q = queue.clone();
        let (tx, rx) = mpsc::channel::<Result<(), String>>();

        // Audio thread owns the cpal Stream; exits when running flips false.
        // `q` (a clone of the queue Arc) is moved into the thread; the outer
        // `queue` is retained for stop() and the drain task.
        let audio_thread = std::thread::Builder::new()
            .name("local-mic-audio".into())
            .spawn(move || match build_input_stream(&pattern, q.clone()) {
                Ok(stream) => {
                    if let Err(e) = stream.play() {
                        let _ = tx.send(Err(format!("Failed to start input stream: {}", e)));
                        return;
                    }
                    q.running.store(true, Ordering::SeqCst);
                    let _ = tx.send(Ok(()));
                    // Keep stream alive until stopped.
                    while q.running.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    drop(stream);
                    info!("[LocalMic] audio stream dropped");
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                }
            })
            .map_err(|e| format!("Failed to spawn audio thread: {}", e))?;

        // Wait up to 5s for the audio thread to report success/failure.
        match rx.recv_timeout(std::time::Duration::from_secs(5)) {
            Ok(Ok(())) => info!("[LocalMic] audio thread started"),
            Ok(Err(e)) => {
                queue.running.store(false, Ordering::SeqCst);
                return Err(e);
            }
            Err(_) => {
                queue.running.store(false, Ordering::SeqCst);
                return Err("Local microphone timed out - no input device available".into());
            }
        }

        // Drain task: forward ~30ms chunks to the ASR pipeline.
        let drain_queue = queue.clone();
        let drain_handle = tokio::spawn(async move {
            // ~30ms of 16kHz mono s16le = 480 samples * 2 bytes = 960 bytes.
            const CHUNK_BYTES: usize = 960;
            let mut seq: u32 = 0;
            loop {
                if !drain_queue.running.load(Ordering::SeqCst) {
                    break;
                }
                let chunk = drain_queue.drain();
                if !chunk.is_empty() {
                    // Split into CHUNK_BYTES-sized pieces so VAD sees 30ms frames.
                    let mut start = 0;
                    while start < chunk.len() {
                        let end = (start + CHUNK_BYTES).min(chunk.len());
                        let piece = chunk[start..end].to_vec();
                        let session_id = format!("local-mic-{}", seq);
                        let mgr = conn_mgr.lock().await;
                        if let Err(e) = mgr
                            .process_ble_audio_data(
                                LOCAL_MIC_CONN_ID,
                                session_id,
                                piece,
                                seq,
                            )
                            .await
                        {
                            warn!("[LocalMic] forward error: {}", e);
                        }
                        seq = seq.wrapping_add(1);
                        start = end;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            info!("[LocalMic] drain task exited");
        });

        Ok(Self {
            queue,
            audio_thread: Some(audio_thread),
            drain_handle: Some(drain_handle),
        })
    }

    /// Stop capture and the drain task.
    pub fn stop(&mut self) {
        self.queue.running.store(false, Ordering::SeqCst);
        self.queue.clear();
        if let Some(handle) = self.drain_handle.take() {
            handle.abort();
        }
        // The audio thread exits its loop and drops the stream on its own; we
        // detach the join handle (it returns promptly).
        if let Some(handle) = self.audio_thread.take() {
            let _ = handle;
        }
        info!("[LocalMic] capture stopped");
    }
}

impl Drop for LocalMicCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

// SAFETY: LocalMicCapture holds an Arc<PcmQueue> (Send+Sync) and two JoinHandles
// (Send). The cpal Stream is owned by the audio thread, not by this struct, so
// no raw pointer crosses the boundary here.
unsafe impl Send for LocalMicCapture {}
unsafe impl Sync for LocalMicCapture {}

// ---------------------------------------------------------------------------
// cpal input stream construction
// ---------------------------------------------------------------------------

fn build_input_stream(device_pattern: &str, queue: Arc<PcmQueue>) -> Result<Stream, String> {
    let host = cpal::default_host();
    let device = if device_pattern.is_empty()
        || device_pattern.eq_ignore_ascii_case("default")
    {
        host.default_input_device()
            .ok_or_else(|| "No default input device found".to_string())?
    } else {
        let pattern_lower = device_pattern.to_lowercase();
        let mut found = None;
        if let Ok(mut devices) = host.input_devices() {
            while let Some(dev) = devices.next() {
                if let Ok(name) = dev.name() {
                    if name.to_lowercase().contains(&pattern_lower) {
                        found = Some(dev);
                        break;
                    }
                }
            }
        }
        found
            .or(host.default_input_device())
            .ok_or_else(|| format!("No input device matching '{}'", device_pattern))?
    };

    let dev_name = device.name().unwrap_or_else(|_| "unknown".into());
    info!("[LocalMic] Input device: {}", dev_name);

    let config = find_supported_input_config(&device)?;
    let sample_format = config.sample_format();
    let stream_config: StreamConfig = config.into();
    let in_rate = stream_config.sample_rate.0;
    let in_channels = stream_config.channels as usize;

    info!(
        "[LocalMic] Config: {}Hz, {}ch, {:?}",
        in_rate, in_channels, sample_format
    );

    let q = queue.clone();
    let stream = match sample_format {
        SampleFormat::F32 => device
            .build_input_stream(
                &stream_config,
                move |data: &[f32], _: &_| on_input_f32(data, in_rate, in_channels, &q),
                |err| error!("[LocalMic] stream error: {}", err),
                None,
            )
            .map_err(|e| format!("Failed to build input stream: {}", e))?,
        SampleFormat::I16 => device
            .build_input_stream(
                &stream_config,
                move |data: &[i16], _: &_| on_input_i16(data, in_rate, in_channels, &q),
                |err| error!("[LocalMic] stream error: {}", err),
                None,
            )
            .map_err(|e| format!("Failed to build input stream: {}", e))?,
        SampleFormat::U16 => device
            .build_input_stream(
                &stream_config,
                move |data: &[u16], _: &_| on_input_u16(data, in_rate, in_channels, &q),
                |err| error!("[LocalMic] stream error: {}", err),
                None,
            )
            .map_err(|e| format!("Failed to build input stream: {}", e))?,
        fmt => return Err(format!("Unsupported sample format: {:?}", fmt)),
    };

    Ok(stream)
}

fn find_supported_input_config(
    device: &Device,
) -> Result<cpal::SupportedStreamConfig, String> {
    // Prefer a config whose range covers 16kHz (so we can request it directly
    // and avoid resampling), then fall back to any F32/I16 config.
    device
        .supported_input_configs()
        .map_err(|e| format!("Failed to query input configs: {}", e))?
        .find(|c| {
            c.channels() >= 1
                && c.sample_format() == SampleFormat::F32
                && c.min_sample_rate().0 <= TARGET_SAMPLE_RATE
                && c.max_sample_rate().0 >= TARGET_SAMPLE_RATE
        })
        .or_else(|| {
            device.supported_input_configs().ok()?.find(|c| {
                c.channels() >= 1
                    && c.sample_format() == SampleFormat::I16
                    && c.min_sample_rate().0 <= TARGET_SAMPLE_RATE
                    && c.max_sample_rate().0 >= TARGET_SAMPLE_RATE
            })
        })
        .or_else(|| {
            // Fall back to any F32 config (will resample from its rate).
            device
                .supported_input_configs()
                .ok()?
                .find(|c| c.channels() >= 1 && c.sample_format() == SampleFormat::F32)
        })
        .or_else(|| {
            device
                .supported_input_configs()
                .ok()?
                .find(|c| c.channels() >= 1)
        })
        .map(|c| {
            if c.min_sample_rate().0 <= TARGET_SAMPLE_RATE
                && c.max_sample_rate().0 >= TARGET_SAMPLE_RATE
            {
                c.with_sample_rate(cpal::SampleRate(TARGET_SAMPLE_RATE))
            } else {
                // Device doesn't natively support 16kHz; pick its min rate and
                // resample in the capture callback.
                c.with_sample_rate(c.min_sample_rate())
            }
        })
        .ok_or_else(|| "No suitable input audio config found".to_string())
}

// ---------------------------------------------------------------------------
// Per-format capture callbacks: downmix -> resample -> s16le bytes -> queue
// ---------------------------------------------------------------------------

fn on_input_f32(data: &[f32], in_rate: u32, in_channels: usize, queue: &PcmQueue) {
    let mono = downmix_f32(data, in_channels);
    let bytes = resample_to_s16le(&mono, in_rate);
    if !bytes.is_empty() {
        queue.push(&bytes);
    }
}

fn on_input_i16(data: &[i16], in_rate: u32, in_channels: usize, queue: &PcmQueue) {
    let mono = downmix_i16(data, in_channels);
    let bytes = resample_to_s16le(&mono, in_rate);
    if !bytes.is_empty() {
        queue.push(&bytes);
    }
}

fn on_input_u16(data: &[u16], in_rate: u32, in_channels: usize, queue: &PcmQueue) {
    let mono: Vec<f32> = downmix_u16(data, in_channels);
    let bytes = resample_to_s16le(&mono, in_rate);
    if !bytes.is_empty() {
        queue.push(&bytes);
    }
}

fn downmix_f32(data: &[f32], channels: usize) -> Vec<f32> {
    let channels = channels.max(1);
    let frames = data.len() / channels;
    let mut out = Vec::with_capacity(frames);
    for f in 0..frames {
        let start = f * channels;
        let sum: f32 = data[start..start + channels].iter().sum();
        out.push(sum / channels as f32);
    }
    out
}

fn downmix_i16(data: &[i16], channels: usize) -> Vec<f32> {
    let channels = channels.max(1);
    let frames = data.len() / channels;
    let mut out = Vec::with_capacity(frames);
    for f in 0..frames {
        let start = f * channels;
        let sum: i32 = data[start..start + channels].iter().map(|s| *s as i32).sum();
        out.push(sum as f32 / channels as f32 / 32768.0);
    }
    out
}

fn downmix_u16(data: &[u16], channels: usize) -> Vec<f32> {
    let channels = channels.max(1);
    let frames = data.len() / channels;
    let mut out = Vec::with_capacity(frames);
    for f in 0..frames {
        let start = f * channels;
        let sum: i32 = data[start..start + channels]
            .iter()
            .map(|s| (*s as i32) - 32768)
            .sum();
        out.push(sum as f32 / channels as f32 / 32768.0);
    }
    out
}

/// Linear-interpolation resample from `in_rate` to 16kHz and convert to s16le
/// bytes. If `in_rate` already equals the target, just convert format.
fn resample_to_s16le(mono: &[f32], in_rate: u32) -> Vec<u8> {
    if mono.is_empty() {
        return Vec::new();
    }
    let src = if in_rate == TARGET_SAMPLE_RATE {
        mono.to_vec()
    } else {
        let in_rate = in_rate.max(1) as f32;
        let out_len =
            ((mono.len() as f32 * TARGET_SAMPLE_RATE as f32 / in_rate).ceil()) as usize;
        let mut out = Vec::with_capacity(out_len);
        for i in 0..out_len {
            let pos = i as f32 * in_rate / TARGET_SAMPLE_RATE as f32;
            let base = pos.floor() as usize;
            let frac = pos - base as f32;
            let a = mono.get(base).copied().unwrap_or(0.0);
            let b = mono.get(base + 1).copied().unwrap_or(a);
            out.push(a + (b - a) * frac);
        }
        out
    };

    let mut bytes = Vec::with_capacity(src.len() * 2);
    for s in src {
        let v = (s * 32767.0).clamp(-32768.0, 32767.0) as i16;
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    bytes
}

// ---------------------------------------------------------------------------
// Input device listing (for the settings UI)
// ---------------------------------------------------------------------------

/// List available audio input devices. The default input device is marked.
pub fn list_input_devices() -> Result<Vec<String>, String> {
    let host = cpal::default_host();
    let mut names = Vec::new();
    if let Some(default) = host.default_input_device() {
        if let Ok(name) = default.name() {
            names.push(format!("{} (default)", name));
        }
    }
    if let Ok(mut devices) = host.input_devices() {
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
