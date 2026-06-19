//! POSIX shared-memory ring buffer for cross-process audio IPC.
//!
//! The VoiceMind app writes f32 samples into this ring; the AudioServerPlugin
//! (VoiceMindMic.driver) reads them out in its `process_io` callback.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use tracing::info;

/// Magic number to validate the shared memory segment.
const SHM_MAGIC: u32 = 0x564D4943; // "VMIC"
/// Ring buffer capacity in f32 samples (~1 second at 48 kHz mono).
const RING_CAPACITY_SAMPLES: u32 = 96_000;
/// POSIX shared memory name.
pub const SHM_NAME: &str = "/voicemind-audio-bus";

/// Fixed header at the start of the shared memory segment.
/// Must match the layout used by the driver (voicemind-audio-driver).
#[repr(C)]
struct ShmHeader {
    magic: AtomicU32,
    version: AtomicU32,
    sample_rate: AtomicU32,
    channels: AtomicU32,
    write_pos: AtomicU64,  // monotonic next write cursor
    read_pos: AtomicU64,   // monotonic next read cursor
    active: AtomicU32,     // 1 = producer alive
    _padding: [u32; 1],
}

const HEADER_SIZE_BYTES: usize = std::mem::size_of::<ShmHeader>();
const RING_BYTES: usize = RING_CAPACITY_SAMPLES as usize * std::mem::size_of::<f32>();
const TOTAL_SHM_SIZE: usize = HEADER_SIZE_BYTES + RING_BYTES;

/// Producer side — opened by the VoiceMind app to write audio samples.
pub struct ShmProducer {
    fd: i32,
    ptr: *mut u8,
}

// SAFETY: The shared memory is accessed through atomic operations and the
// ring buffer is single-producer (this struct) / single-consumer (the driver).
unsafe impl Send for ShmProducer {}
unsafe impl Sync for ShmProducer {}

impl ShmProducer {
    /// Create (or open) the shared memory segment and set it up as producer.
    pub fn new() -> Result<Self, String> {
        let c_name = std::ffi::CString::new(SHM_NAME).unwrap();

        // Remove stale segment if it exists (ignore errors)
        unsafe { libc::shm_unlink(c_name.as_ptr()) };

        let fd = unsafe {
            libc::shm_open(
                c_name.as_ptr(),
                libc::O_CREAT | libc::O_RDWR | libc::O_EXCL,
                0o666,
            )
        };
        if fd < 0 {
            // O_EXCL failed — segment still exists, try without
            let fd2 = unsafe {
                libc::shm_open(
                    c_name.as_ptr(),
                    libc::O_RDWR,
                    0o666,
                )
            };
            if fd2 < 0 {
                return Err(format!("shm_open failed: errno {}", unsafe { *libc::__error() }));
            }
            // Unlink old and recreate
            unsafe { libc::shm_unlink(c_name.as_ptr()) };
            let fd3 = unsafe {
                libc::shm_open(
                    c_name.as_ptr(),
                    libc::O_CREAT | libc::O_RDWR | libc::O_EXCL,
                    0o666,
                )
            };
            if fd3 < 0 {
                unsafe { libc::close(fd2) };
                return Err(format!("shm_open recreate failed: errno {}", unsafe { *libc::__error() }));
            }
            unsafe { libc::close(fd2) };
            return Self::init_shm(fd3, c_name);
        }

        Self::init_shm(fd, c_name)
    }

    fn init_shm(fd: i32, _c_name: std::ffi::CString) -> Result<Self, String> {

        // Size the segment
        if unsafe { libc::ftruncate(fd, TOTAL_SHM_SIZE as i64) } < 0 {
            let e = unsafe { *libc::__error() };
            unsafe { libc::close(fd) };
            return Err(format!("ftruncate failed: errno {}", e));
        }

        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                TOTAL_SHM_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            let e = unsafe { *libc::__error() };
            unsafe { libc::close(fd) };
            return Err(format!("mmap failed: errno {}", e));
        }

        // Initialize header
        let header = ptr as *mut ShmHeader;
        unsafe {
            (*header).magic.store(SHM_MAGIC, Ordering::Release);
            (*header).version.store(1, Ordering::Release);
            (*header).sample_rate.store(48_000, Ordering::Release);
            (*header).channels.store(1, Ordering::Release);
            (*header).write_pos.store(0, Ordering::Release);
            (*header).read_pos.store(0, Ordering::Release);
            (*header).active.store(1, Ordering::Release);
        }

        info!("[ShmProducer] Created shared memory '{}' ({} bytes)", SHM_NAME, TOTAL_SHM_SIZE);

        Ok(Self { fd, ptr: ptr as *mut u8 })
    }

    /// Write f32 samples into the ring buffer.
    /// `samples` must be mono f32 at 48 kHz.
    /// If the ring is full, the oldest samples are overwritten.
    pub fn write_samples(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        let header = self.ptr as *mut ShmHeader;
        let ring_ptr = unsafe { self.ptr.add(HEADER_SIZE_BYTES) } as *mut f32;
        let capacity = RING_CAPACITY_SAMPLES as usize;

        let write_pos = unsafe { (*header).write_pos.load(Ordering::Acquire) };
        let mut next_write_pos = write_pos;

        for &sample in samples {
            let idx = (next_write_pos % RING_CAPACITY_SAMPLES as u64) as usize;
            unsafe {
                *ring_ptr.add(idx) = sample;
            }
            next_write_pos += 1;
        }

        // If we've written more than capacity, advance read_pos to skip overwritten data
        let read_pos = unsafe { (*header).read_pos.load(Ordering::Acquire) };
        let min_read = next_write_pos.saturating_sub(capacity as u64);
        if read_pos < min_read {
            unsafe {
                (*header).read_pos.store(min_read, Ordering::Release);
            }
        }

        unsafe {
            (*header).write_pos.store(next_write_pos, Ordering::Release);
        }
    }

    /// Write i16 PCM samples by converting them to f32 first.
    pub fn write_i16_pcm(&self, pcm: &[u8]) {
        if pcm.len() < 2 {
            return;
        }
        let samples: Vec<f32> = pcm
            .chunks_exact(2)
            .map(|chunk| {
                let val = i16::from_le_bytes([chunk[0], chunk[1]]);
                val as f32 / i16::MAX as f32
            })
            .collect();
        self.write_samples(&samples);
    }

    /// Mark the producer as inactive.
    pub fn deactivate(&self) {
        let header = self.ptr as *const ShmHeader;
        unsafe {
            (*header).active.store(0, Ordering::Release);
        }
    }
}

impl Drop for ShmProducer {
    fn drop(&mut self) {
        self.deactivate();
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, TOTAL_SHM_SIZE);
            libc::close(self.fd);
            libc::shm_unlink(std::ffi::CString::new(SHM_NAME).unwrap().as_ptr());
        }
        info!("[ShmProducer] Dropped, shared memory unlinked");
    }
}

/// Consumer side — opened by the AudioServerPlugin driver to read samples.
/// Also available for in-process testing.
pub struct ShmConsumer {
    ptr: *mut u8,
}

unsafe impl Send for ShmConsumer {}
unsafe impl Sync for ShmConsumer {}

impl ShmConsumer {
    /// Open an existing shared memory segment as consumer (read-only).
    pub fn open() -> Result<Self, String> {
        let c_name = std::ffi::CString::new(SHM_NAME).unwrap();
        let fd = unsafe {
            libc::shm_open(
                c_name.as_ptr(),
                libc::O_RDWR,
                0o666,
            )
        };
        if fd < 0 {
            return Err(format!("shm_open (consumer) failed: errno {}", unsafe { *libc::__error() }));
        }

        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                TOTAL_SHM_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            let e = unsafe { *libc::__error() };
            unsafe { libc::close(fd) };
            return Err(format!("mmap (consumer) failed: errno {}", e));
        }

        unsafe { libc::close(fd) }; // fd not needed after mmap

        // Validate magic
        let header = ptr as *const ShmHeader;
        let magic = unsafe { (*header).magic.load(Ordering::Acquire) };
        if magic != SHM_MAGIC {
            unsafe { libc::munmap(ptr, TOTAL_SHM_SIZE) };
            return Err(format!("Invalid magic: expected 0x{:08X}, got 0x{:08X}", SHM_MAGIC, magic));
        }

        Ok(Self { ptr: ptr as *mut u8 })
    }

    /// Read up to `out.len()` f32 samples from the ring buffer.
    /// Returns the number of samples actually read.
    pub fn read_samples(&self, out: &mut [f32]) -> usize {
        let header = self.ptr as *const ShmHeader;
        let ring_ptr = unsafe { self.ptr.add(HEADER_SIZE_BYTES) } as *const f32;
        let capacity = RING_CAPACITY_SAMPLES as usize;

        let write_pos = unsafe { (*header).write_pos.load(Ordering::Acquire) };
        let mut read_pos = unsafe { (*header).read_pos.load(Ordering::Acquire) };

        let mut available = write_pos.saturating_sub(read_pos);
        if available > capacity as u64 {
            read_pos = write_pos - capacity as u64;
            unsafe {
                (*header).read_pos.store(read_pos, Ordering::Release);
            }
            available = capacity as u64;
        }
        let available = available as usize;
        let to_read = available.min(out.len());

        for i in 0..to_read {
            let idx = ((read_pos + i as u64) % capacity as u64) as usize;
            out[i] = unsafe { *ring_ptr.add(idx) };
        }

        let new_read_pos = read_pos + to_read as u64;
        unsafe {
            (*header).read_pos.store(new_read_pos, Ordering::Release);
        }

        to_read
    }

    /// Check if the producer is active.
    pub fn is_producer_active(&self) -> bool {
        let header = self.ptr as *const ShmHeader;
        unsafe { (*header).active.load(Ordering::Acquire) == 1 }
    }

    /// Peek at available (unread) samples in the ring WITHOUT consuming them.
    /// For diagnostics: detect stale audio left over from a previous session.
    pub fn peek_available(&self) -> u64 {
        let header = self.ptr as *const ShmHeader;
        let write_pos = unsafe { (*header).write_pos.load(Ordering::Acquire) };
        let read_pos = unsafe { (*header).read_pos.load(Ordering::Acquire) };
        write_pos.saturating_sub(read_pos)
    }

    /// Discard all unread samples (advance read_pos to write_pos).
    /// Called at session boundaries so the driver doesn't deliver the previous
    /// session's stale audio (which can pile up to ~1s when the driver falls
    /// behind burst delivery) into the next capture.
    pub fn drain(&self) -> u64 {
        let header = self.ptr as *mut ShmHeader;
        let write_pos = unsafe { (*header).write_pos.load(Ordering::Acquire) };
        let read_pos = unsafe { (*header).read_pos.load(Ordering::Acquire) };
        let drained = write_pos.saturating_sub(read_pos);
        unsafe {
            (*header).read_pos.store(write_pos, Ordering::Release);
        }
        drained
    }

    /// Get the configured sample rate.
    #[allow(dead_code)]
    pub fn sample_rate(&self) -> u32 {
        let header = self.ptr as *const ShmHeader;
        unsafe { (*header).sample_rate.load(Ordering::Acquire) }
    }
}

impl Drop for ShmConsumer {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, TOTAL_SHM_SIZE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, OnceLock};

    static TEST_SHM_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    fn shm_test_guard() -> std::sync::MutexGuard<'static, ()> {
        TEST_SHM_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .expect("SHM test lock poisoned")
    }

    #[test]
    fn test_producer_consumer_roundtrip() {
        let _guard = shm_test_guard();
        // Clean up any stale segment
        unsafe { libc::shm_unlink(std::ffi::CString::new(SHM_NAME).unwrap().as_ptr()) };

        let producer = ShmProducer::new().expect("Failed to create producer");

        // Write some samples
        let input: Vec<f32> = (0..100).map(|i| i as f32 / 100.0).collect();
        producer.write_samples(&input);

        // Open consumer
        let consumer = ShmConsumer::open().expect("Failed to open consumer");
        assert!(consumer.is_producer_active());

        // Read samples back
        let mut output = vec![0.0f32; 100];
        let read = consumer.read_samples(&mut output);
        assert_eq!(read, 100);
        for (i, &val) in output.iter().enumerate() {
            assert!((val - input[i] as f32).abs() < 1e-6, "Mismatch at {}: {} vs {}", i, val, input[i]);
        }

        drop(producer);
        drop(consumer);
    }

    #[test]
    fn test_i16_pcm_conversion() {
        let _guard = shm_test_guard();
        unsafe { libc::shm_unlink(std::ffi::CString::new(SHM_NAME).unwrap().as_ptr()) };

        let producer = ShmProducer::new().expect("Failed to create producer");

        // Write i16 PCM: [1000, -1000, 0]
        let pcm: Vec<u8> = vec![
            0xE8, 0x03, // 1000 LE
            0x18, 0xFC, // -1000 LE
            0x00, 0x00, // 0 LE
        ];
        producer.write_i16_pcm(&pcm);

        let consumer = ShmConsumer::open().expect("Failed to open consumer");
        let mut out = vec![0.0f32; 3];
        let read = consumer.read_samples(&mut out);
        assert_eq!(read, 3);
        assert!((out[0] - 1000.0 / i16::MAX as f32).abs() < 1e-6);
        assert!((out[1] - (-1000.0 / i16::MAX as f32)).abs() < 1e-6);
        assert!(out[2].abs() < 1e-6);

        drop(producer);
        drop(consumer);
    }

    #[test]
    fn test_large_write_retains_newest_capacity_after_wraparound() {
        let _guard = shm_test_guard();
        unsafe { libc::shm_unlink(std::ffi::CString::new(SHM_NAME).unwrap().as_ptr()) };

        let producer = ShmProducer::new().expect("Failed to create producer");

        let samples_to_write = RING_CAPACITY_SAMPLES as usize + 128;
        let input: Vec<f32> = (0..samples_to_write).map(|i| i as f32).collect();
        producer.write_samples(&input);

        let consumer = ShmConsumer::open().expect("Failed to open consumer");
        let mut output = vec![0.0f32; RING_CAPACITY_SAMPLES as usize];
        let read = consumer.read_samples(&mut output);

        assert_eq!(read, RING_CAPACITY_SAMPLES as usize);
        assert_eq!(output[0], 128.0);
        assert_eq!(output[output.len() - 1], (samples_to_write - 1) as f32);

        drop(producer);
        drop(consumer);
    }
}
