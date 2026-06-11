//! Virtual Microphone — platform-specific audio output.
//!
//! **Windows**: Renders PCM audio to a virtual audio cable (VB-Cable, VAC, etc.)
//! via `cpal` so third-party apps can capture from it as a microphone.
//!
//! **macOS**: Writes f32 samples to POSIX shared memory ring buffer.
//! The AudioServerPlugin driver (VoiceMindMic.driver) reads from this buffer
//! and presents a virtual microphone device to the system HAL.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tracing::{error, info};

const TARGET_SAMPLE_RATE: u32 = 48_000;
const TARGET_CHANNELS: u16 = 2;

// ============================================================
// Shared PcmQueue — used on both platforms as the virtual mic
// interface that network.rs pushes audio into.
// ============================================================

/// Shared PCM queue — the only Send+Sync state shared between threads.
pub struct PcmQueue {
    pub data: std::sync::Mutex<Vec<u8>>,
    pub running: AtomicBool,
    pub device_name: std::sync::Mutex<String>,
}

impl PcmQueue {
    pub fn new() -> Self {
        Self {
            data: std::sync::Mutex::new(Vec::with_capacity(48000 * 4)),
            running: AtomicBool::new(false),
            device_name: std::sync::Mutex::new(String::new()),
        }
    }

    pub fn push(&self, pcm: &[u8]) -> usize {
        if !self.running.load(Ordering::SeqCst) {
            return 0;
        }
        if let Ok(mut q) = self.data.lock() {
            q.extend_from_slice(pcm);
            let max_bytes = TARGET_SAMPLE_RATE as usize * TARGET_CHANNELS as usize * 2 * 2;
            if q.len() > max_bytes {
                let excess = q.len() - max_bytes;
                q.drain(..excess);
            }
            pcm.len()
        } else {
            0
        }
    }

    /// Clear all buffered audio data. Called at session start to prevent
    /// stale audio from a previous recording from bleeding into the new session.
    pub fn clear(&self) {
        if let Ok(mut q) = self.data.lock() {
            q.clear();
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn device_name(&self) -> String {
        self.device_name
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

// SAFETY: PcmQueue only uses std::sync::Mutex which is Send+Sync.
unsafe impl Send for PcmQueue {}
unsafe impl Sync for PcmQueue {}

// ============================================================
// VirtualMicHandle — platform-specific implementation
// ============================================================

/// Manages the audio output. On Windows this owns a cpal stream thread;
/// on macOS this owns a shared memory producer + a feeder thread.
pub struct VirtualMicHandle {
    queue: Arc<PcmQueue>,
    #[cfg(windows)]
    thread_handle: Option<std::thread::JoinHandle<()>>,
    #[cfg(target_os = "macos")]
    shm_producer: Option<Arc<crate::shm_ring::ShmProducer>>,
    #[cfg(target_os = "macos")]
    feeder_handle: Option<std::thread::JoinHandle<()>>,
}

impl VirtualMicHandle {
    pub fn queue(&self) -> &Arc<PcmQueue> {
        &self.queue
    }

    /// Stop the active virtual microphone output, if any.
    pub fn stop() {
        #[cfg(target_os = "macos")]
        clear_global_handle();
    }

    /// Start the virtual microphone output.
    ///
    /// **Windows**: Spawns a cpal audio thread outputting to a virtual cable.
    /// **macOS**: Creates shared memory producer and spawns a feeder thread that
    ///           reads from PcmQueue and writes to the shared memory ring buffer.
    pub fn start(device_pattern: &str) -> Result<Arc<PcmQueue>, String> {
        let queue = Arc::new(PcmQueue::new());

        #[cfg(windows)]
        {
            use std::sync::mpsc;

            let pattern = device_pattern.to_string();
            let q = queue.clone();
            let (tx, rx) = mpsc::channel::<Result<(), String>>();

            let handle = std::thread::Builder::new()
                .name("virtual-mic-audio".into())
                .spawn(move || {
                    // Initialize audio output first, then signal result
                    match init_audio_output(&q, &pattern) {
                        Ok(_stream) => {
                            // Signal success
                            let _ = tx.send(Ok(()));
                            // Keep stream alive in the run loop
                            while q.running.load(Ordering::SeqCst) {
                                std::thread::sleep(std::time::Duration::from_millis(100));
                            }
                            drop(_stream);
                            info!("[VirtualMic] Stopped");
                        }
                        Err(e) => {
                            error!("[VirtualMic] Audio init error: {}", e);
                            let _ = tx.send(Err(e));
                        }
                    }
                })
                .map_err(|e| format!("Failed to spawn audio thread: {}", e))?;

            // Wait up to 5 seconds for the audio thread to report success or failure
            match rx.recv_timeout(std::time::Duration::from_secs(5)) {
                Ok(Ok(())) => {
                    info!("[VirtualMic] Audio thread started successfully");
                }
                Ok(Err(e)) => {
                    return Err(format!("Virtual microphone failed: {}", e));
                }
                Err(_) => {
                    return Err(
                        "Virtual microphone timed out — check that VB-Cable or a virtual \
                         audio cable is installed"
                            .into(),
                    );
                }
            }

            let _ = handle; // thread runs until queue.running is false

            Ok(queue)
        }

        #[cfg(target_os = "macos")]
        {
            let _ = device_pattern; // macOS uses shared memory, no device pattern needed

            // Create shared memory producer
            let producer = crate::shm_ring::ShmProducer::new()?;
            info!("[VirtualMic] macOS shared memory producer created");

            let producer_arc = Arc::new(producer);
            let q = queue.clone();
            let shm = producer_arc.clone();

            // Mark as running
            queue.running.store(true, Ordering::SeqCst);
            *queue.device_name.lock().unwrap() = "VoiceMind Mic (SHM)".to_string();

            // Spawn feeder thread: reads from PcmQueue, writes to SHM
            let handle = std::thread::Builder::new()
                .name("virtual-mic-shm-feeder".into())
                .spawn(move || {
                    run_shm_feeder(&q, &shm);
                })
                .map_err(|e| format!("Failed to spawn SHM feeder thread: {}", e))?;

            // Store in global static handle
            set_global_handle(VirtualMicHandle {
                queue: queue.clone(),
                shm_producer: Some(producer_arc),
                feeder_handle: Some(handle),
            });

            Ok(queue)
        }
    }
}

impl Drop for VirtualMicHandle {
    fn drop(&mut self) {
        self.queue.running.store(false, Ordering::SeqCst);
    }
}

// ============================================================
// macOS: Global handle storage
// ============================================================

#[cfg(target_os = "macos")]
use std::sync::RwLock;

#[cfg(target_os = "macos")]
static GLOBAL_HANDLE: RwLock<Option<VirtualMicHandle>> = RwLock::new(None);

#[cfg(target_os = "macos")]
fn set_global_handle(handle: VirtualMicHandle) {
    if let Ok(mut guard) = GLOBAL_HANDLE.write() {
        *guard = Some(handle);
    }
}

#[cfg(target_os = "macos")]
fn clear_global_handle() {
    if let Ok(mut guard) = GLOBAL_HANDLE.write() {
        *guard = None;
    }
}

/// macOS: Feeder thread reads i16 PCM from PcmQueue and writes f32 to shared memory.
#[cfg(target_os = "macos")]
fn run_shm_feeder(queue: &Arc<PcmQueue>, shm: &crate::shm_ring::ShmProducer) {
    info!("[VirtualMic] SHM feeder thread started");

    while queue.is_running() {
        let pcm_data = {
            let mut q = match queue.data.lock() {
                Ok(q) => q,
                Err(_) => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
            };
            if q.is_empty() {
                drop(q);
                std::thread::sleep(std::time::Duration::from_millis(1));
                continue;
            }
            let data: Vec<u8> = q.drain(..).collect();
            data
        };

        shm.write_i16_pcm(&pcm_data);
    }

    info!("[VirtualMic] SHM feeder thread stopped");
}

// ============================================================
// Windows: cpal audio output
// ============================================================

#[cfg(windows)]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(windows)]
use cpal::{default_host, Device, OutputCallbackInfo, SampleFormat, Stream, StreamConfig};

/// Initialize cpal output: find device, build stream, start playback.
/// Returns the owned Stream on success (caller must keep it alive).
#[cfg(windows)]
fn init_audio_output(queue: &Arc<PcmQueue>, device_pattern: &str) -> Result<Stream, String> {
    let host = default_host();
    let device = if device_pattern.is_empty() || device_pattern.eq_ignore_ascii_case("default") {
        host.default_output_device()
            .ok_or_else(|| "No default output device found".to_string())?
    } else {
        let pattern_lower = device_pattern.to_lowercase();
        let mut found = None;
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
        found
            .or(host.default_output_device())
            .ok_or_else(|| format!("No output device matching '{}'", device_pattern))?
    };

    let dev_name = device.name().unwrap_or_else(|_| "unknown".into());
    info!("[VirtualMic] Device: {}", dev_name);
    *queue.device_name.lock().unwrap() = dev_name.clone();

    let config = find_supported_config(&device)?;
    let sample_format = config.sample_format();
    let stream_config: StreamConfig = config.into();
    let channels = stream_config.channels as usize;

    info!(
        "[VirtualMic] Config: {}Hz, {}ch, {:?}",
        stream_config.sample_rate.0, stream_config.channels, sample_format
    );

    let q = queue.clone();
    let stream: Stream = match sample_format {
        SampleFormat::F32 => build_stream_f32(&device, &stream_config, q, channels)?,
        SampleFormat::I16 => build_stream_i16(&device, &stream_config, q, channels)?,
        SampleFormat::U8 => build_stream_u8(&device, &stream_config, q, channels)?,
        fmt => return Err(format!("Unsupported sample format: {:?}", fmt)),
    };

    stream
        .play()
        .map_err(|e| format!("Failed to play stream: {}", e))?;
    queue.running.store(true, Ordering::SeqCst);
    info!("[VirtualMic] Started output to '{}'", dev_name);

    Ok(stream)
}

/// The audio thread: owns cpal::Stream, runs until stopped.
#[cfg(windows)]
fn run_audio_thread(queue: &Arc<PcmQueue>, device_pattern: &str) -> Result<(), String> {
    let _stream = init_audio_output(queue, device_pattern)?;

    // Keep thread alive — stream is dropped when thread exits
    while queue.running.load(Ordering::SeqCst) {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }

    info!("[VirtualMic] Stopped");
    Ok(())
}

#[cfg(windows)]
fn find_supported_config(device: &Device) -> Result<cpal::SupportedStreamConfig, String> {
    device
        .supported_output_configs()
        .map_err(|e| format!("Failed to query configs: {}", e))?
        .find(|c| {
            c.channels() >= TARGET_CHANNELS
                && c.sample_format() == SampleFormat::F32
                && c.min_sample_rate().0 <= TARGET_SAMPLE_RATE
                && c.max_sample_rate().0 >= TARGET_SAMPLE_RATE
        })
        .or_else(|| {
            device.supported_output_configs().ok()?.find(|c| {
                c.channels() >= TARGET_CHANNELS
                    && c.sample_format() == SampleFormat::I16
                    && c.min_sample_rate().0 <= TARGET_SAMPLE_RATE
                    && c.max_sample_rate().0 >= TARGET_SAMPLE_RATE
            })
        })
        .or_else(|| {
            device.supported_output_configs().ok()?.find(|c| {
                c.channels() >= TARGET_CHANNELS
                    && c.min_sample_rate().0 <= TARGET_SAMPLE_RATE
                    && c.max_sample_rate().0 >= TARGET_SAMPLE_RATE
            })
        })
        .map(|c| c.with_sample_rate(cpal::SampleRate(TARGET_SAMPLE_RATE)))
        .ok_or_else(|| "No suitable audio config found".to_string())
}

#[cfg(windows)]
fn build_stream_f32(
    device: &Device,
    config: &StreamConfig,
    queue: Arc<PcmQueue>,
    channels: usize,
) -> Result<Stream, String> {
    device
        .build_output_stream(
            config,
            move |data: &mut [f32], _: &OutputCallbackInfo| {
                if !queue.running.load(Ordering::SeqCst) {
                    data.fill(0.0);
                    return;
                }
                let mut q = match queue.data.lock() {
                    Ok(q) => q,
                    Err(_) => {
                        data.fill(0.0);
                        return;
                    }
                };
                let mono_available = q.len() / 2;
                let frames_needed = data.len() / channels;
                for (i, slot) in data.iter_mut().enumerate() {
                    let frame = i / channels;
                    if frame < mono_available {
                        let byte_idx = frame * 2;
                        let val = i16::from_le_bytes([q[byte_idx], q[byte_idx + 1]]);
                        *slot = val as f32 / i16::MAX as f32;
                    } else {
                        *slot = 0.0;
                    }
                }
                let consumed = mono_available.min(frames_needed) * 2;
                if consumed > 0 {
                    q.drain(..consumed);
                }
            },
            |err| error!("[VirtualMic] Stream error: {}", err),
            None,
        )
        .map_err(|e| format!("Failed to build F32 stream: {}", e))
}

#[cfg(windows)]
fn build_stream_i16(
    device: &Device,
    config: &StreamConfig,
    queue: Arc<PcmQueue>,
    channels: usize,
) -> Result<Stream, String> {
    device
        .build_output_stream(
            config,
            move |data: &mut [i16], _: &OutputCallbackInfo| {
                if !queue.running.load(Ordering::SeqCst) {
                    data.fill(0);
                    return;
                }
                let mut q = match queue.data.lock() {
                    Ok(q) => q,
                    Err(_) => {
                        data.fill(0);
                        return;
                    }
                };
                let mono_available = q.len() / 2;
                let frames_needed = data.len() / channels;
                for (i, slot) in data.iter_mut().enumerate() {
                    let frame = i / channels;
                    if frame < mono_available {
                        let byte_idx = frame * 2;
                        *slot = i16::from_le_bytes([q[byte_idx], q[byte_idx + 1]]);
                    } else {
                        *slot = 0;
                    }
                }
                let consumed = mono_available.min(frames_needed) * 2;
                if consumed > 0 {
                    q.drain(..consumed);
                }
            },
            |err| error!("[VirtualMic] Stream error: {}", err),
            None,
        )
        .map_err(|e| format!("Failed to build I16 stream: {}", e))
}

#[cfg(windows)]
fn build_stream_u8(
    device: &Device,
    config: &StreamConfig,
    queue: Arc<PcmQueue>,
    channels: usize,
) -> Result<Stream, String> {
    device
        .build_output_stream(
            config,
            move |data: &mut [u8], _: &OutputCallbackInfo| {
                if !queue.running.load(Ordering::SeqCst) {
                    data.fill(128);
                    return;
                }
                let mut q = match queue.data.lock() {
                    Ok(q) => q,
                    Err(_) => {
                        data.fill(128);
                        return;
                    }
                };
                let mono_available = q.len() / 2;
                let frames_needed = data.len() / channels;
                for (i, slot) in data.iter_mut().enumerate() {
                    let frame = i / channels;
                    if frame < mono_available {
                        let byte_idx = frame * 2;
                        let val = i16::from_le_bytes([q[byte_idx], q[byte_idx + 1]]);
                        *slot = ((val as i32 + 32768) >> 8) as u8;
                    } else {
                        *slot = 128;
                    }
                }
                let consumed = mono_available.min(frames_needed) * 2;
                if consumed > 0 {
                    q.drain(..consumed);
                }
            },
            |err| error!("[VirtualMic] Stream error: {}", err),
            None,
        )
        .map_err(|e| format!("Failed to build U8 stream: {}", e))
}

// ============================================================
// List devices
// ============================================================

/// List all active render (playback) audio devices.
#[cfg(windows)]
pub fn list_devices() -> Result<Vec<String>, String> {
    use cpal::traits::HostTrait;
    let host = default_host();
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

/// macOS: list available audio devices (input devices for virtual mic context).
#[cfg(target_os = "macos")]
pub fn list_devices() -> Result<Vec<String>, String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    let mut names = Vec::new();
    if let Some(default) = host.default_input_device() {
        if let Ok(name) = DeviceTrait::name(&default) {
            names.push(format!("{} (default input)", name));
        }
    }
    if let Ok(mut devices) = host.input_devices() {
        while let Some(dev) = devices.next() {
            if let Ok(name) = DeviceTrait::name(&dev) {
                if !names.iter().any(|n| n.starts_with(&name)) {
                    names.push(name);
                }
            }
        }
    }
    Ok(names)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn stop_clears_global_handle_and_marks_queue_stopped() {
        let queue = VirtualMicHandle::start("").expect("start macOS virtual mic");
        assert!(queue.is_running());

        VirtualMicHandle::stop();

        assert!(!queue.is_running());
        assert!(GLOBAL_HANDLE.read().expect("global handle lock").is_none());
    }
}
