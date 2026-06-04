// test-audio.c — End-to-end test for VoiceMind Mic driver
//
// Part 1: Writes a 440Hz sine wave to shared memory (simulates iPhone app)
// Part 2: Reads from VoiceMind Mic via CoreAudio and verifies audio is present
//
// Build: cc -arch arm64 -framework CoreAudio -framework CoreFoundation -o test-audio test-audio.c
// Run:   ./test-audio

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <unistd.h>
#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <stdatomic.h>

#include <CoreAudio/CoreAudio.h>
#include <CoreFoundation/CoreFoundation.h>

// ─── SHM layout (must match VoiceMindMic.c) ───────────────────────────────

#define SHM_NAME    "/voicemind-audio-bus"
#define SHM_MAGIC   0x564D4943
#define SHM_RATE    48000
#define SHM_CHANS   1
#define RING_CAP    96000  // 2 seconds at 48kHz

typedef struct {
    _Atomic uint32_t magic;
    _Atomic uint32_t version;
    _Atomic uint32_t rate;
    _Atomic uint32_t channels;
    _Atomic uint32_t write_pos;
    _Atomic uint32_t read_pos;
    _Atomic uint32_t active;
    _Atomic uint32_t _pad;
} ShmHeader;

// ─── Part 1: Producer ─────────────────────────────────────────────────────

static int produce_sine_wave(float duration_sec) {
    printf("=== Part 1: Writing %.1f second 440Hz sine wave to SHM ===\n", duration_sec);

    // Unlink existing SHM first
    shm_unlink(SHM_NAME);

    size_t total_size = sizeof(ShmHeader) + RING_CAP * sizeof(float);
    printf("SHM size: %zu bytes\n", total_size);
    int fd = shm_open(SHM_NAME, O_CREAT | O_RDWR, 0666);
    if (fd < 0) { perror("shm_open"); return -1; }
    if (ftruncate(fd, total_size) < 0) { perror("ftruncate"); close(fd); return -1; }

    void *ptr = mmap(NULL, total_size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    close(fd);
    if (ptr == MAP_FAILED) { perror("mmap"); return -1; }

    ShmHeader *hdr = (ShmHeader *)ptr;
    float *ring = (float *)((char *)ptr + sizeof(ShmHeader));

    memset(ptr, 0, total_size);
    atomic_store_explicit(&hdr->magic, SHM_MAGIC, memory_order_release);
    atomic_store_explicit(&hdr->version, 1, memory_order_release);
    atomic_store_explicit(&hdr->rate, SHM_RATE, memory_order_release);
    atomic_store_explicit(&hdr->channels, SHM_CHANS, memory_order_release);
    atomic_store_explicit(&hdr->write_pos, 0, memory_order_release);
    atomic_store_explicit(&hdr->read_pos, 0, memory_order_release);
    atomic_store_explicit(&hdr->active, 1, memory_order_release);

    uint32_t total_samples = (uint32_t)(SHM_RATE * duration_sec);
    uint32_t written = 0;

    printf("Writing %u samples (%.1fs)...\n", total_samples, duration_sec);

    while (written < total_samples) {
        uint32_t wp = atomic_load_explicit(&hdr->write_pos, memory_order_acquire);
        uint32_t rp = atomic_load_explicit(&hdr->read_pos, memory_order_acquire);
        uint32_t avail = RING_CAP - (wp - rp); // space available

        if (avail == 0) {
            usleep(1000); // wait 1ms for consumer to read
            continue;
        }

        uint32_t chunk = avail;
        if (chunk > 4800) chunk = 4800; // max 100ms at a time
        if (written + chunk > total_samples) chunk = total_samples - written;

        for (uint32_t i = 0; i < chunk; i++) {
            double t = (double)(written + i) / SHM_RATE;
            ring[(wp + i) % RING_CAP] = (float)(0.5 * sin(2.0 * M_PI * 440.0 * t));
        }

        written += chunk;
        atomic_store_explicit(&hdr->write_pos, wp + chunk, memory_order_release);

        // Simulate real-time: sleep to match sample rate
        usleep((chunk * 1000000UL) / SHM_RATE);
    }

    printf("Wrote %u samples. Keeping SHM active for recording...\n", written);

    // Keep writing silence to keep SHM active
    while (1) {
        uint32_t wp = atomic_load_explicit(&hdr->write_pos, memory_order_acquire);
        uint32_t rp = atomic_load_explicit(&hdr->read_pos, memory_order_acquire);
        uint32_t avail = RING_CAP - (wp - rp);
        if (avail > 0) {
            uint32_t chunk = avail > 4800 ? 4800 : avail;
            for (uint32_t i = 0; i < chunk; i++) {
                ring[(wp + i) % RING_CAP] = 0.0f; // silence
            }
            atomic_store_explicit(&hdr->write_pos, wp + chunk, memory_order_release);
        }
        usleep(10000); // 10ms
    }

    // unreachable, but cleanup for reference
    atomic_store_explicit(&hdr->active, 0, memory_order_release);
    munmap(ptr, total_size);
    shm_unlink(SHM_NAME);
    return 0;
}

// ─── Part 2: Consumer ─────────────────────────────────────────────────────

static AudioDeviceID find_voicemind_mic(void) {
    AudioObjectPropertyAddress addr = {
        kAudioHardwarePropertyDevices,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain
    };
    UInt32 size = 0;
    OSStatus err = AudioObjectGetPropertyDataSize(kAudioObjectSystemObject, &addr, 0, NULL, &size);
    if (err) return 0;

    AudioDeviceID *devs = malloc(size);
    UInt32 count = size / sizeof(AudioDeviceID);
    err = AudioObjectGetPropertyData(kAudioObjectSystemObject, &addr, 0, NULL, &size, devs);
    if (err) { free(devs); return 0; }

    AudioDeviceID found = 0;
    for (UInt32 i = 0; i < count; i++) {
        // Use DeviceNameCFString which returns a proper CFStringRef
        AudioObjectPropertyAddress nameAddr = {
            kAudioDevicePropertyDeviceNameCFString,
            kAudioObjectPropertyScopeGlobal,
            kAudioObjectPropertyElementMain
        };
        CFStringRef name = NULL;
        UInt32 nameSize = sizeof(name);
        err = AudioObjectGetPropertyData(devs[i], &nameAddr, 0, NULL, &nameSize, &name);
        if (err != noErr || name == NULL) continue;

        char buf[256] = {0};
        Boolean ok = CFStringGetCString(name, buf, sizeof(buf), kCFStringEncodingUTF8);
        CFRelease(name);
        if (!ok) continue;

        if (strstr(buf, "VoiceMind")) {
            found = devs[i];
            printf("Found VoiceMind Mic: device ID %u, name: %s\n", devs[i], buf);
        }
    }
    free(devs);
    return found;
}

typedef struct {
    float *buffer;
    uint32_t total_frames;
    uint32_t frames_captured;
    uint32_t nonzero_frames;
    double sum_amplitude;
} RecordState;

static OSStatus io_proc(AudioDeviceID inDevice,
                        const AudioTimeStamp *inNow,
                        const AudioBufferList *inInputData,
                        const AudioTimeStamp *inInputTime,
                        AudioBufferList *outOutputData,
                        const AudioTimeStamp *inOutputTime,
                        void *inClientData) {
    (void)inDevice; (void)inNow; (void)inInputTime; (void)outOutputData; (void)inOutputTime;

    RecordState *state = (RecordState *)inClientData;
    const float *src = (const float *)inInputData->mBuffers[0].mData;
    UInt32 frames = inInputData->mBuffers[0].mDataByteSize / sizeof(float);

    uint32_t to_copy = frames;
    if (state->frames_captured + to_copy > state->total_frames) {
        to_copy = state->total_frames - state->frames_captured;
    }

    if (to_copy > 0 && state->buffer) {
        memcpy(state->buffer + state->frames_captured, src, to_copy * sizeof(float));
    }

    // Count non-zero frames
    for (UInt32 i = 0; i < frames; i++) {
        float s = (i < to_copy) ? src[i] : 0.0f;
        if (fabsf(s) > 0.001f) {
            state->nonzero_frames++;
            state->sum_amplitude += fabsf(s);
        }
    }

    state->frames_captured += to_copy;
    return noErr;
}

static int consume_and_verify(float duration_sec) {
    printf("\n=== Part 2: Recording %.1f seconds from VoiceMind Mic ===\n", duration_sec);

    AudioDeviceID dev = find_voicemind_mic();
    if (!dev) {
        printf("❌ VoiceMind Mic device not found!\n");
        return -1;
    }

    // Set buffer frame size to 512 for low latency
    UInt32 bufSize = 512;
    AudioObjectPropertyAddress addr = {
        kAudioDevicePropertyBufferFrameSize,
        kAudioObjectPropertyScopeGlobal,
        kAudioObjectPropertyElementMain
    };
    AudioObjectSetPropertyData(dev, &addr, 0, NULL, sizeof(bufSize), &bufSize);

    // Check stream format
    AudioStreamBasicDescription fmt;
    UInt32 fmtSize = sizeof(fmt);
    addr.mSelector = kAudioStreamPropertyPhysicalFormat;
    addr.mScope = kAudioDevicePropertyScopeInput;
    OSStatus err = AudioObjectGetPropertyData(dev, &addr, 0, NULL, &fmtSize, &fmt);
    if (err) {
        printf("⚠️  Could not get stream format: %d\n", err);
    } else {
        printf("Stream format: %.4s, %g Hz, %u ch, %u bits\n",
               (char *)&fmt.mFormatID, fmt.mSampleRate,
               fmt.mChannelsPerFrame, fmt.mBitsPerChannel);
    }

    uint32_t total_frames = (uint32_t)(SHM_RATE * duration_sec);
    RecordState state = {0};
    state.buffer = calloc(total_frames, sizeof(float));
    state.total_frames = total_frames;

    // Install IO proc
    AudioDeviceIOProcID procID = NULL;
    err = AudioDeviceCreateIOProcID(dev, io_proc, &state, &procID);
    if (err) {
        printf("❌ AudioDeviceCreateIOProcID failed: %d\n", err);
        free(state.buffer);
        return -1;
    }

    err = AudioDeviceStart(dev, procID);
    if (err) {
        printf("❌ AudioDeviceStart failed: %d\n", err);
        AudioDeviceDestroyIOProcID(dev, procID);
        free(state.buffer);
        return -1;
    }

    printf("Recording... ");
    fflush(stdout);

    // Wait for recording to complete
    while (state.frames_captured < total_frames) {
        usleep(10000);
        printf(".");
        fflush(stdout);
    }
    printf("\n");

    AudioDeviceStop(dev, procID);
    AudioDeviceDestroyIOProcID(dev, procID);

    // Analyze results
    printf("\n=== Results ===\n");
    printf("Captured: %u / %u frames\n", state.frames_captured, total_frames);
    printf("Non-zero frames (>0.001): %u (%.1f%%)\n",
           state.nonzero_frames,
           total_frames > 0 ? 100.0 * state.nonzero_frames / total_frames : 0.0);

    if (state.nonzero_frames > 0) {
        printf("Avg amplitude of non-zero: %.4f\n",
               state.sum_amplitude / state.nonzero_frames);
    }

    // Check for periodicity (440Hz sine wave should have ~110 samples per period at 48kHz)
    int found_periodicity = 0;
    if (state.nonzero_frames > 1000) {
        // Find first peak
        int first_peak = -1;
        for (uint32_t i = 10; i < state.frames_captured - 10 && i < 5000; i++) {
            if (state.buffer[i] > 0.3f && state.buffer[i] >= state.buffer[i-1] && state.buffer[i] >= state.buffer[i+1]) {
                first_peak = i;
                break;
            }
        }
        if (first_peak > 0) {
            // Find next peak
            for (uint32_t i = first_peak + 50; i < state.frames_captured - 10 && i < (uint32_t)(first_peak + 200); i++) {
                if (state.buffer[i] > 0.3f && state.buffer[i] >= state.buffer[i-1] && state.buffer[i] >= state.buffer[i+1]) {
                    int period = i - first_peak;
                    double freq = (double)SHM_RATE / period;
                    printf("Detected period: %d samples → %.1f Hz\n", period, freq);
                    if (fabs(freq - 440.0) < 50.0) {
                        found_periodicity = 1;
                    }
                    break;
                }
            }
        }
    }

    // Write raw samples to file for manual inspection
    FILE *f = fopen("/tmp/voicemind-test-recording.raw", "wb");
    if (f) {
        fwrite(state.buffer, sizeof(float), state.frames_captured, f);
        fclose(f);
        printf("\nRaw samples saved to /tmp/voicemind-test-recording.raw\n");
        printf("Play with: ffplay -f f32le -ar 48000 -ac 1 /tmp/voicemind-test-recording.raw\n");
    }

    // Verdict
    printf("\n");
    if (state.nonzero_frames > total_frames / 10 && found_periodicity) {
        printf("✅ PASS — Audio signal detected with correct frequency!\n");
        printf("   VoiceMind Mic is fully functional.\n");
    } else if (state.nonzero_frames > total_frames / 20) {
        printf("⚠️  PARTIAL — Audio signal detected but frequency unclear.\n");
        printf("   Driver reads SHM successfully. Check SHM producer timing.\n");
    } else if (state.frames_captured > 0) {
        printf("❌ FAIL — Captured %u frames but all silent.\n", state.frames_captured);
        printf("   Driver loaded but no audio from SHM.\n");
        printf("   Make sure the producer is running and writing to SHM.\n");
    } else {
        printf("❌ FAIL — No frames captured at all.\n");
    }

    free(state.buffer);
    return (state.nonzero_frames > total_frames / 20) ? 0 : -1;
}

// ─── Main ──────────────────────────────────────────────────────────────────

int main(int argc, char *argv[]) {
    printf("VoiceMind Mic — End-to-End Audio Test\n");
    printf("======================================\n\n");

    if (argc > 1 && strcmp(argv[1], "record") == 0) {
        return consume_and_verify(2.0f);
    }

    if (argc > 1 && strcmp(argv[1], "produce") == 0) {
        return produce_sine_wave(5.0f);
    }

    // Default: fork producer, then record
    printf("Running full test: producer + consumer\n\n");

    pid_t pid = fork();
    if (pid == 0) {
        // Child: producer
        produce_sine_wave(5.0f);
        exit(0);
    }

    // Parent: wait for producer to start
    printf("Producer started (PID %d), waiting 500ms for SHM...\n", pid);
    usleep(500000);

    int result = consume_and_verify(2.0f);

    // Kill producer
    kill(pid, SIGTERM);
    waitpid(pid, NULL, 0);

    // Cleanup SHM
    shm_unlink(SHM_NAME);
    printf("\nCleaned up shared memory.\n");

    return result;
}
