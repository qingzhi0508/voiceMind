mod wasapi_output;

use chrono::Utc;
use serde::Serialize;
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use wasapi_output::WasapiRenderer;

const STREAM_SAMPLE_RATE: u32 = 48_000;
const STREAM_CHANNELS: u16 = 1;
const STREAM_BITS_PER_SAMPLE: u16 = 16;
const RING_BUFFER_SECONDS: usize = 10;
const RING_HEADER_SIZE: usize = 64;
const RING_MAGIC: &[u8; 4] = b"VMRB";
const RING_VERSION: u32 = 1;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(|s| s.as_str()).unwrap_or("status");

    match mode {
        "run" => run_bridge_loop(&args[2..]),
        "status" => print_status(&args[2..]),
        "devices" => list_devices(),
        "test-tone" => run_test_tone(&args[2..]),
        other => {
            eprintln!("Unknown mode: {other}");
            eprintln!("Usage: voicemind-bridge-service <run|status|devices|test-tone> [options]");
            std::process::exit(1);
        }
    }
}

fn list_devices() {
    match WasapiRenderer::list_render_devices() {
        Ok(devices) => {
            println!("Active render (playback) audio devices:");
            for (i, name) in devices.iter().enumerate() {
                let tag = if name.to_lowercase().contains("vb-audio")
                    || name.to_lowercase().contains("cable")
                    || name.to_lowercase().contains("virtual")
                {
                    " [virtual]"
                } else {
                    ""
                };
                println!("  {}: {}{}", i + 1, name, tag);
            }
            if devices.is_empty() {
                println!("  (none found)");
            }
        }
        Err(e) => {
            eprintln!("Failed to list devices: {e}");
            std::process::exit(1);
        }
    }
}

/// Run a test tone (440Hz sine wave) to the target device.
fn run_test_tone(args: &[String]) {
    let device = arg_value(args, "--device");
    let duration_secs: u64 = arg_value(args, "--duration")
        .and_then(|s| s.parse().ok())
        .unwrap_or(10);

    let device_str = device.as_deref();
    let renderer = match WasapiRenderer::new(device_str) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Failed to create renderer: {e}");
            std::process::exit(1);
        }
    };

    let total_samples = STREAM_SAMPLE_RATE as usize * duration_secs as usize;
    let generated = Arc::new(std::sync::Mutex::new(generate_sine_wave(440.0, total_samples)));
    let running = Arc::new(AtomicBool::new(true));
    let running_clone = running.clone();

    println!(
        "Playing 440Hz test tone for {}s to '{}' device...",
        duration_secs,
        device_str.unwrap_or("default")
    );
    println!("Press Ctrl+C to stop.");

    let running_inner = running.clone();
    ctrlc_handler(move || {
        running_inner.store(false, Ordering::SeqCst);
    });

    if let Err(e) = renderer.start(move || {
        if !running_clone.load(Ordering::SeqCst) {
            return None;
        }
        let chunk_size = STREAM_SAMPLE_RATE as usize / 10 * 2; // 100ms chunks
        let mut buf = generated.lock().unwrap();
        if buf.len() < chunk_size {
            let remaining = buf.len();
            let result = buf[..remaining].to_vec();
            buf.clear();
            if result.is_empty() {
                running_clone.store(false, Ordering::SeqCst);
                return None;
            }
            Some(result)
        } else {
            let result = buf[..chunk_size].to_vec();
            buf.drain(..chunk_size);
            Some(result)
        }
    }) {
        eprintln!("Failed to start renderer: {e}");
        std::process::exit(1);
    }

    // Wait until tone finishes or Ctrl+C
    while running.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(100));
    }
    renderer.stop();
    println!("Test tone finished.");
}

fn generate_sine_wave(freq: f64, sample_count: usize) -> Vec<u8> {
    let mut buf = Vec::with_capacity(sample_count * 2);
    for i in 0..sample_count {
        let t = i as f64 / STREAM_SAMPLE_RATE as f64;
        let sample = (freq * 2.0 * std::f64::consts::PI * t).sin();
        let amplitude = 0.3; // 30% volume to avoid clipping
        let value = (sample * amplitude * i16::MAX as f64) as i16;
        buf.extend_from_slice(&value.to_le_bytes());
    }
    buf
}

fn ctrlc_handler<F: Fn() + Send + 'static>(_handler: F) {
    // ctrlc handler is optional; on Windows the WASAPI stream will stop when the process exits.
    // For proper Ctrl+C handling, add the `ctrlc` crate as a dependency.
}

#[derive(Serialize)]
struct BridgeStatus {
    service: &'static str,
    status: &'static str,
    sample_format: &'static str,
    heartbeat_at: String,
    inbox_path: String,
    stream_file: String,
    latest_capture: Option<String>,
    latest_capture_at: Option<String>,
    stream_bytes: usize,
    last_error: Option<String>,
}

fn print_status(args: &[String]) {
    let status_file = arg_value(args, "--status-file").map(PathBuf::from);
    if let Some(path) = status_file {
        match fs::read_to_string(&path) {
            Ok(content) => {
                println!("{content}");
                return;
            }
            Err(err) => {
                eprintln!("Failed to read status file {}: {}", path.display(), err);
                std::process::exit(1);
            }
        }
    }

    let payload = BridgeStatus {
        service: "VoiceMind BridgeService PoC",
        status: "skeleton",
        sample_format: "PCM 16-bit mono 48kHz",
        heartbeat_at: Utc::now().to_rfc3339(),
        inbox_path: "".to_string(),
        stream_file: "".to_string(),
        latest_capture: None,
        latest_capture_at: None,
        stream_bytes: 0,
        last_error: None,
    };
    println!("{}", serde_json::to_string_pretty(&payload).unwrap());
}

fn run_bridge_loop(args: &[String]) {
    let status_file = arg_value(args, "--status-file")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("bridge-status.json"));
    let inbox_dir = arg_value(args, "--inbox")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("inbox"));
    let stream_file = arg_value(args, "--stream-file")
        .map(PathBuf::from)
        .unwrap_or_else(default_stream_file);

    if let Some(parent) = status_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Some(parent) = stream_file.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::create_dir_all(&inbox_dir);

    let mut last_processed: Option<(PathBuf, SystemTime)> = None;

    loop {
        let latest_capture = latest_wav_in_dir(&inbox_dir);
        let mut last_error = None;
        let mut stream_bytes = 0usize;

        if let Some(capture) = latest_capture.clone() {
            let should_process = match &last_processed {
                Some((path, modified)) => path != &capture.path || *modified != capture.modified,
                None => true,
            };

            if should_process {
                match read_wav_pcm_16(&capture.path).and_then(|wav| convert_to_stream_pcm(&wav)) {
                    Ok(pcm) => {
                        match append_ring_buffer(&stream_file, &pcm) {
                            Ok(header) => {
                                stream_bytes = header.total_written as usize;
                                last_processed = Some((capture.path.clone(), capture.modified));
                            }
                            Err(err) => {
                                last_error = Some(format!("Failed to write ring buffer: {err}"));
                            }
                        }
                    }
                    Err(err) => {
                        last_error = Some(err);
                    }
                }
            } else if let Ok(header) = read_ring_header(&stream_file) {
                stream_bytes = header.total_written as usize;
            }
        } else if let Ok(header) = read_ring_header(&stream_file) {
            stream_bytes = header.total_written as usize;
        }

        let payload = BridgeStatus {
            service: "VoiceMind BridgeService PoC",
            status: if last_error.is_some() { "degraded" } else { "running" },
            sample_format: "PCM 16-bit mono 48kHz",
            heartbeat_at: Utc::now().to_rfc3339(),
            inbox_path: inbox_dir.display().to_string(),
            stream_file: stream_file.display().to_string(),
            latest_capture: latest_capture.as_ref().map(|c| c.path.display().to_string()),
            latest_capture_at: latest_capture.map(|c| format_system_time(c.modified)),
            stream_bytes,
            last_error,
        };

        if let Ok(json) = serde_json::to_string_pretty(&payload) {
            let _ = fs::write(&status_file, json);
        }

        thread::sleep(Duration::from_secs(1));
    }
}

#[derive(Clone)]
struct CaptureInfo {
    path: PathBuf,
    modified: SystemTime,
}

fn latest_wav_in_dir(dir: &Path) -> Option<CaptureInfo> {
    let mut latest: Option<CaptureInfo> = None;
    let entries = fs::read_dir(dir).ok()?;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("wav") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        match &latest {
            Some(best) if modified <= best.modified => {}
            _ => latest = Some(CaptureInfo { path, modified }),
        }
    }

    latest
}

fn read_wav_pcm_16(path: &Path) -> Result<WavPcm, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut header = [0u8; 12];
    file.read_exact(&mut header)
        .map_err(|e| format!("Failed to read WAV header: {e}"))?;
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Err("Not a RIFF/WAVE file".to_string());
    }

    let mut fmt_channels = None;
    let mut fmt_sample_rate = None;
    let mut fmt_bits_per_sample = None;
    let mut data = Vec::new();

    loop {
        let mut chunk_header = [0u8; 8];
        if file.read_exact(&mut chunk_header).is_err() {
            break;
        }
        let chunk_id = &chunk_header[0..4];
        let chunk_size = u32::from_le_bytes(chunk_header[4..8].try_into().unwrap()) as usize;
        let mut chunk_data = vec![0u8; chunk_size];
        file.read_exact(&mut chunk_data)
            .map_err(|e| format!("Failed to read WAV chunk: {e}"))?;
        if chunk_size % 2 == 1 {
            let _ = file.seek(SeekFrom::Current(1));
        }

        if chunk_id == b"fmt " {
            if chunk_data.len() < 16 {
                return Err("Invalid fmt chunk".to_string());
            }
            let audio_format = u16::from_le_bytes([chunk_data[0], chunk_data[1]]);
            if audio_format != 1 {
                return Err("Only PCM WAV is supported".to_string());
            }
            fmt_channels = Some(u16::from_le_bytes([chunk_data[2], chunk_data[3]]));
            fmt_sample_rate = Some(u32::from_le_bytes([
                chunk_data[4], chunk_data[5], chunk_data[6], chunk_data[7],
            ]));
            fmt_bits_per_sample = Some(u16::from_le_bytes([chunk_data[14], chunk_data[15]]));
        } else if chunk_id == b"data" {
            data = chunk_data;
        }
    }

    let channels = fmt_channels.ok_or_else(|| "Missing fmt chunk".to_string())?;
    let sample_rate = fmt_sample_rate.ok_or_else(|| "Missing sample rate".to_string())?;
    let bits_per_sample = fmt_bits_per_sample.ok_or_else(|| "Missing bits per sample".to_string())?;
    if bits_per_sample != 16 {
        return Err("Only 16-bit WAV input is supported".to_string());
    }
    if data.is_empty() {
        return Err("WAV contains no data".to_string());
    }

    Ok(WavPcm {
        channels,
        sample_rate,
        samples: data,
    })
}

struct WavPcm {
    channels: u16,
    sample_rate: u32,
    samples: Vec<u8>,
}

fn convert_to_stream_pcm(input: &WavPcm) -> Result<Vec<u8>, String> {
    let frame_size = input.channels as usize * 2;
    if frame_size == 0 || input.samples.len() < frame_size {
        return Err("Invalid PCM frame size".to_string());
    }

    let sample_count = input.samples.len() / 2;
    let mut source = Vec::with_capacity(sample_count);
    for chunk in input.samples.chunks_exact(2) {
        source.push(i16::from_le_bytes([chunk[0], chunk[1]]));
    }

    let mono = if input.channels == 1 {
        source
    } else {
        let mut mixed = Vec::with_capacity(source.len() / input.channels as usize);
        for frame in source.chunks_exact(input.channels as usize) {
            let sum: i32 = frame.iter().map(|s| *s as i32).sum();
            mixed.push((sum / input.channels as i32) as i16);
        }
        mixed
    };

    let mut resampled = if input.sample_rate == 48_000 {
        mono
    } else {
        resample_linear(&mono, input.sample_rate, 48_000)
    };

    let mut out = Vec::with_capacity(resampled.len() * 2);
    for sample in resampled.drain(..) {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug)]
struct RingHeader {
    capacity: u64,
    write_pos: u64,
    total_written: u64,
    updated_at_unix_ms: u64,
}

fn append_ring_buffer(path: &Path, pcm: &[u8]) -> Result<RingHeader, String> {
    let capacity = ring_capacity_bytes() as u64;
    let mut file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| format!("Failed to open ring buffer {}: {e}", path.display()))?;

    let mut header = read_ring_header_from_file(&mut file).unwrap_or(RingHeader {
        capacity,
        write_pos: 0,
        total_written: 0,
        updated_at_unix_ms: 0,
    });

    if header.capacity != capacity {
        header = RingHeader {
            capacity,
            write_pos: 0,
            total_written: 0,
            updated_at_unix_ms: 0,
        };
    }

    file.set_len(RING_HEADER_SIZE as u64 + capacity)
        .map_err(|e| format!("Failed to size ring buffer: {e}"))?;

    let incoming_len = pcm.len() as u64;
    let final_write_pos = (header.write_pos + incoming_len) % capacity;
    let write_start = if incoming_len >= capacity {
        final_write_pos
    } else {
        header.write_pos
    };
    let bytes_to_write = if incoming_len >= capacity {
        &pcm[pcm.len() - capacity as usize..]
    } else {
        pcm
    };

    write_ring_bytes(&mut file, write_start, capacity, bytes_to_write)?;

    header.write_pos = final_write_pos;
    header.total_written = header.total_written.saturating_add(incoming_len);
    header.updated_at_unix_ms = Utc::now().timestamp_millis() as u64;
    write_ring_header_to_file(&mut file, header)?;
    Ok(header)
}

fn ring_capacity_bytes() -> usize {
    STREAM_SAMPLE_RATE as usize
        * STREAM_CHANNELS as usize
        * (STREAM_BITS_PER_SAMPLE as usize / 8)
        * RING_BUFFER_SECONDS
}

fn write_ring_bytes(
    file: &mut fs::File,
    write_pos: u64,
    capacity: u64,
    bytes: &[u8],
) -> Result<(), String> {
    if bytes.is_empty() {
        return Ok(());
    }

    let first_len = bytes.len().min((capacity - write_pos) as usize);
    file.seek(SeekFrom::Start(RING_HEADER_SIZE as u64 + write_pos))
        .map_err(|e| format!("Failed to seek ring buffer: {e}"))?;
    file.write_all(&bytes[..first_len])
        .map_err(|e| format!("Failed to write ring buffer: {e}"))?;

    if first_len < bytes.len() {
        file.seek(SeekFrom::Start(RING_HEADER_SIZE as u64))
            .map_err(|e| format!("Failed to seek ring buffer wrap: {e}"))?;
        file.write_all(&bytes[first_len..])
            .map_err(|e| format!("Failed to write ring buffer wrap: {e}"))?;
    }

    file.flush()
        .map_err(|e| format!("Failed to flush ring buffer: {e}"))?;
    Ok(())
}

fn read_ring_header(path: &Path) -> Result<RingHeader, String> {
    let mut file = fs::File::open(path)
        .map_err(|e| format!("Failed to open ring buffer {}: {e}", path.display()))?;
    read_ring_header_from_file(&mut file)
}

fn read_ring_header_from_file(file: &mut fs::File) -> Result<RingHeader, String> {
    let mut header = [0u8; RING_HEADER_SIZE];
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("Failed to seek ring header: {e}"))?;
    file.read_exact(&mut header)
        .map_err(|e| format!("Failed to read ring header: {e}"))?;

    if &header[0..4] != RING_MAGIC {
        return Err("Invalid ring buffer magic".to_string());
    }
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    if version != RING_VERSION {
        return Err("Unsupported ring buffer version".to_string());
    }
    let sample_rate = u32::from_le_bytes(header[8..12].try_into().unwrap());
    let channels = u16::from_le_bytes(header[12..14].try_into().unwrap());
    let bits_per_sample = u16::from_le_bytes(header[14..16].try_into().unwrap());
    if sample_rate != STREAM_SAMPLE_RATE
        || channels != STREAM_CHANNELS
        || bits_per_sample != STREAM_BITS_PER_SAMPLE
    {
        return Err("Ring buffer audio format mismatch".to_string());
    }

    Ok(RingHeader {
        capacity: u64::from_le_bytes(header[16..24].try_into().unwrap()),
        write_pos: u64::from_le_bytes(header[24..32].try_into().unwrap()),
        total_written: u64::from_le_bytes(header[32..40].try_into().unwrap()),
        updated_at_unix_ms: u64::from_le_bytes(header[40..48].try_into().unwrap()),
    })
}

fn write_ring_header_to_file(file: &mut fs::File, header: RingHeader) -> Result<(), String> {
    let mut bytes = [0u8; RING_HEADER_SIZE];
    bytes[0..4].copy_from_slice(RING_MAGIC);
    bytes[4..8].copy_from_slice(&RING_VERSION.to_le_bytes());
    bytes[8..12].copy_from_slice(&STREAM_SAMPLE_RATE.to_le_bytes());
    bytes[12..14].copy_from_slice(&STREAM_CHANNELS.to_le_bytes());
    bytes[14..16].copy_from_slice(&STREAM_BITS_PER_SAMPLE.to_le_bytes());
    bytes[16..24].copy_from_slice(&header.capacity.to_le_bytes());
    bytes[24..32].copy_from_slice(&header.write_pos.to_le_bytes());
    bytes[32..40].copy_from_slice(&header.total_written.to_le_bytes());
    bytes[40..48].copy_from_slice(&header.updated_at_unix_ms.to_le_bytes());

    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("Failed to seek ring header: {e}"))?;
    file.write_all(&bytes)
        .map_err(|e| format!("Failed to write ring header: {e}"))?;
    file.flush()
        .map_err(|e| format!("Failed to flush ring header: {e}"))?;
    Ok(())
}

fn resample_linear(samples: &[i16], input_rate: u32, output_rate: u32) -> Vec<i16> {
    if samples.is_empty() || input_rate == 0 || output_rate == 0 {
        return Vec::new();
    }
    if input_rate == output_rate {
        return samples.to_vec();
    }

    let output_len = ((samples.len() as u64 * output_rate as u64) / input_rate as u64) as usize;
    if output_len == 0 {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(output_len);
    let step = input_rate as f64 / output_rate as f64;
    for index in 0..output_len {
        let source_pos = index as f64 * step;
        let left = source_pos.floor() as usize;
        let right = (left + 1).min(samples.len() - 1);
        let frac = source_pos - left as f64;
        let left_sample = samples[left] as f64;
        let right_sample = samples[right] as f64;
        let interpolated = left_sample + (right_sample - left_sample) * frac;
        out.push(interpolated.round().clamp(i16::MIN as f64, i16::MAX as f64) as i16);
    }
    out
}

fn format_system_time(time: SystemTime) -> String {
    let datetime: chrono::DateTime<Utc> = time.into();
    datetime.to_rfc3339()
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == name)
        .map(|pair| pair[1].clone())
}

fn default_stream_file() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("VoiceMind")
        .join("virtual-mic")
        .join("bridge-ringbuffer.vmrb")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    fn pcm_samples(bytes: &[u8]) -> Vec<i16> {
        bytes
            .chunks_exact(2)
            .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
            .collect()
    }

    #[test]
    fn converts_stereo_to_mono() {
        let input = WavPcm {
            channels: 2,
            sample_rate: 48_000,
            samples: pcm_bytes(&[1000, -1000, 2000, 2000]),
        };

        let output = convert_to_stream_pcm(&input).unwrap();
        assert_eq!(pcm_samples(&output), vec![0, 2000]);
    }

    #[test]
    fn keeps_48k_mono_samples() {
        let input = WavPcm {
            channels: 1,
            sample_rate: 48_000,
            samples: pcm_bytes(&[-100, 0, 100]),
        };

        let output = convert_to_stream_pcm(&input).unwrap();
        assert_eq!(pcm_samples(&output), vec![-100, 0, 100]);
    }

    #[test]
    fn resamples_to_48k() {
        let input = WavPcm {
            channels: 1,
            sample_rate: 24_000,
            samples: pcm_bytes(&[0, 1000]),
        };

        let output = convert_to_stream_pcm(&input).unwrap();
        assert_eq!(pcm_samples(&output).len(), 4);
    }

    #[test]
    fn reads_pcm_wav_data() {
        let path = std::env::temp_dir().join(format!(
            "voicemind-wav-test-{}.wav",
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let samples = pcm_bytes(&[11, -22, 33, -44]);
        write_test_wav(&path, 2, 48_000, &samples);

        let wav = read_wav_pcm_16(&path).unwrap();
        assert_eq!(wav.channels, 2);
        assert_eq!(wav.sample_rate, 48_000);
        assert_eq!(wav.samples, samples);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn writes_ring_buffer_header() {
        let path = std::env::temp_dir().join(format!(
            "voicemind-ring-test-{}.vmrb",
            Utc::now().timestamp_nanos_opt().unwrap()
        ));

        let header = append_ring_buffer(&path, &pcm_bytes(&[1, 2, 3])).unwrap();
        let read = read_ring_header(&path).unwrap();

        assert_eq!(read.capacity, ring_capacity_bytes() as u64);
        assert_eq!(read.total_written, 6);
        assert_eq!(read.write_pos, 6);
        assert_eq!(header.total_written, read.total_written);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn ring_buffer_wraps() {
        let path = std::env::temp_dir().join(format!(
            "voicemind-ring-wrap-test-{}.vmrb",
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        let capacity = ring_capacity_bytes();
        let payload = vec![7u8; capacity + 128];

        let header = append_ring_buffer(&path, &payload).unwrap();
        assert_eq!(header.capacity, capacity as u64);
        assert_eq!(header.write_pos, 128);
        assert_eq!(header.total_written, (capacity + 128) as u64);

        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.len(), (RING_HEADER_SIZE + capacity) as u64);

        let _ = fs::remove_file(path);
    }

    fn write_test_wav(path: &Path, channels: u16, sample_rate: u32, pcm: &[u8]) {
        let byte_rate = sample_rate * channels as u32 * 2;
        let block_align = channels * 2;
        let mut data = Vec::new();
        data.extend_from_slice(b"RIFF");
        data.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
        data.extend_from_slice(b"WAVE");
        data.extend_from_slice(b"fmt ");
        data.extend_from_slice(&16u32.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&channels.to_le_bytes());
        data.extend_from_slice(&sample_rate.to_le_bytes());
        data.extend_from_slice(&byte_rate.to_le_bytes());
        data.extend_from_slice(&block_align.to_le_bytes());
        data.extend_from_slice(&16u16.to_le_bytes());
        data.extend_from_slice(b"data");
        data.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
        data.extend_from_slice(pcm);
        fs::write(path, data).unwrap();
    }
}
