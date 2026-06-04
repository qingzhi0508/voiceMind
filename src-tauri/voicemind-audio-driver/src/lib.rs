//! VoiceMindMic — AudioServerPlugin driver for macOS.
//!
//! Reads f32 samples from POSIX shared memory written by the VoiceMind app
//! and presents them as a virtual microphone input device via the HAL.

use std::sync::atomic::{AtomicU32, Ordering};

use tympan_aspl::{
    DeviceSpec, Driver, IoBuffer, OsStatus, RealtimeContext, StreamFormat, StreamSpec,
};

/// Shared memory layout constants — must match shm_ring.rs in the main app.
const SHM_NAME: &[u8] = b"/voicemind-audio-bus\0";
const SHM_MAGIC: u32 = 0x564D4943;
const RING_CAPACITY_SAMPLES: u32 = 96_000;

#[repr(C)]
struct ShmHeader {
    magic: AtomicU32,
    version: AtomicU32,
    sample_rate: AtomicU32,
    channels: AtomicU32,
    write_pos: AtomicU32,
    read_pos: AtomicU32,
    active: AtomicU32,
    _padding: [u32; 1],
}

const HEADER_SIZE_BYTES: usize = std::mem::size_of::<ShmHeader>();
const RING_BYTES: usize = RING_CAPACITY_SAMPLES as usize * std::mem::size_of::<f32>();
const TOTAL_SHM_SIZE: usize = HEADER_SIZE_BYTES + RING_BYTES;

struct VoiceMindDriver {
    shm_ptr: *mut u8,
    shm_fd: i32,
}

// Safety: The driver is only accessed from one thread at a time (HAL contract).
// The shm_ptr is only read/written in process_io which is under the HAL's realtime lock.
unsafe impl Send for VoiceMindDriver {}

impl VoiceMindDriver {
    fn open_shm() -> Result<(*mut u8, i32), String> {
        let fd = unsafe {
            libc::shm_open(
                SHM_NAME.as_ptr() as *const i8,
                libc::O_RDWR,
                0o666,
            )
        };
        if fd < 0 {
            return Err(format!("shm_open failed: errno {}", unsafe { *libc::__error() }));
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

        // Validate magic
        let header = ptr as *const ShmHeader;
        let magic = unsafe { (*header).magic.load(Ordering::Acquire) };
        if magic != SHM_MAGIC {
            unsafe { libc::munmap(ptr, TOTAL_SHM_SIZE) };
            unsafe { libc::close(fd) };
            return Err(format!("Invalid magic: 0x{:08X}", magic));
        }

        Ok((ptr as *mut u8, fd))
    }

    fn read_samples(&self, out: &mut [f32]) -> usize {
        let header = self.shm_ptr as *const ShmHeader;
        let ring_ptr = unsafe { self.shm_ptr.add(HEADER_SIZE_BYTES) } as *const f32;

        let read_pos = unsafe { (*header).read_pos.load(Ordering::Acquire) };
        let write_pos = unsafe { (*header).write_pos.load(Ordering::Acquire) };

        let available = if write_pos >= read_pos {
            (write_pos - read_pos) as usize
        } else {
            (RING_CAPACITY_SAMPLES - read_pos + write_pos) as usize
        };

        let to_read = available.min(out.len());
        let mut new_read_pos = read_pos;

        for i in 0..to_read {
            let idx = (new_read_pos % RING_CAPACITY_SAMPLES) as usize;
            out[i] = unsafe { *ring_ptr.add(idx) };
            new_read_pos = (new_read_pos + 1) % RING_CAPACITY_SAMPLES;
        }

        unsafe {
            (*header).read_pos.store(new_read_pos, Ordering::Release);
        }

        to_read
    }
}

impl Drop for VoiceMindDriver {
    fn drop(&mut self) {
        if !self.shm_ptr.is_null() {
            unsafe {
                libc::munmap(self.shm_ptr as *mut libc::c_void, TOTAL_SHM_SIZE);
            }
        }
        if self.shm_fd >= 0 {
            unsafe {
                libc::close(self.shm_fd);
            }
        }
    }
}

impl Driver for VoiceMindDriver {
    const NAME: &'static str = "VoiceMind Mic";
    const MANUFACTURER: &'static str = "VoiceMind";
    const VERSION: &'static str = "1.0.0";

    fn new() -> Self {
        // Zero I/O in constructor — just initialize empty state.
        // shm_open in coreaudiod sandbox can cause crashes on macOS 26.
        VoiceMindDriver {
            shm_ptr: std::ptr::null_mut(),
            shm_fd: -1,
        }
    }

    fn device(&self) -> DeviceSpec {
        DeviceSpec::new(
            "com.voicemind.driver.VoiceMindMic",
            "VoiceMind Mic",
            Self::MANUFACTURER,
        )
        .with_input(StreamSpec::input(StreamFormat::float32(48_000.0, 1)))
    }

    fn initialize(&mut self) -> Result<(), OsStatus> {
        // Try to open shared memory during initialization.
        // This runs on a non-realtime thread — blocking I/O is allowed.
        // If SHM doesn't exist yet (app not running), silently succeed.
        if self.shm_ptr.is_null() {
            if let Ok((ptr, fd)) = Self::open_shm() {
                self.shm_ptr = ptr;
                self.shm_fd = fd;
            }
        }
        Ok(())
    }

    fn start_io(&mut self) -> Result<(), OsStatus> {
        // Retry SHM open when IO starts — the app may have launched by now.
        if self.shm_ptr.is_null() {
            if let Ok((ptr, fd)) = Self::open_shm() {
                self.shm_ptr = ptr;
                self.shm_fd = fd;
            }
        }
        Ok(())
    }

    fn process_io(&mut self, _rt: &RealtimeContext, buffer: &mut IoBuffer<'_>) {
        // If shared memory not available, output silence
        if self.shm_ptr.is_null() {
            buffer.output.fill(0.0);
            return;
        }

        // Check producer is active
        let header = self.shm_ptr as *const ShmHeader;
        let active = unsafe { (*header).active.load(Ordering::Acquire) };
        if active != 1 {
            buffer.output.fill(0.0);
            return;
        }

        // Read samples from ring buffer
        let read = self.read_samples(buffer.output);
        // Fill remaining with silence
        if read < buffer.output.len() {
            buffer.output[read..].fill(0.0);
        }
    }
}

tympan_aspl::plugin_entry!(VoiceMindDriver);
