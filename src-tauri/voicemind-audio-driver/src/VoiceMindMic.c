// VoiceMindMic — AudioServerPlugin driver for macOS.
//
// Reads f32 samples from POSIX shared memory written by the VoiceMind app
// and presents them as a virtual microphone input device via the HAL.
//
// Based on NullAudio validation driver with hand-written CFPlugIn COM vtable
// for macOS 26 (Tahoe) compatibility.

#include <CoreAudio/AudioServerPlugIn.h>
#include <CoreAudio/CoreAudio.h>
#include <CoreFoundation/CoreFoundation.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <fcntl.h>
#include <unistd.h>
#include <os/log.h>
#include <stdio.h>
#include <errno.h>

// ─── Diagnostic logging ──────────────────────────────────────────────────
// Logging disabled for production — re-enable by setting VMM_DEBUG to 1
#define VMM_DEBUG 0

#if VMM_DEBUG
static os_log_t gLog = NULL;
static FILE* gDebugLog = NULL;

static void vmm_log_init(void) {
    if (!gDebugLog) {
        gDebugLog = fopen("/tmp/voicemind-driver-debug.log", "a");
        if (gDebugLog) {
            setbuf(gDebugLog, NULL); // unbuffered
        }
    }
    if (!gLog) {
        gLog = os_log_create("com.voicemind.driver.VoiceMindMic", "driver");
    }
}

#define VMM_LOG(fmt, ...) do { \
    vmm_log_init(); \
    os_log_info(gLog, fmt, ##__VA_ARGS__); \
} while(0)

#define VMM_ERR(fmt, ...) do { \
    vmm_log_init(); \
    os_log_error(gLog, fmt, ##__VA_ARGS__); \
} while(0)
#else
#define VMM_LOG(fmt, ...) ((void)0)
#define VMM_ERR(fmt, ...) ((void)0)
#endif

// ─── SHM Constants (must match shm_ring in main app) ──────────────────────

static const char kShmName[] = "/voicemind-audio-bus";
static const uint32_t kShmMagic = 0x564D4943;
static const uint32_t kRingCapacitySamples = 96000; // 2 seconds at 48kHz

// ─── SHM Header (must match Rust ShmHeader exactly) ──────────────────────

typedef struct {
    _Atomic uint32_t magic;
    _Atomic uint32_t version;
    _Atomic uint32_t sample_rate;
    _Atomic uint32_t channels;
    _Atomic uint64_t write_pos;
    _Atomic uint64_t read_pos;
    _Atomic uint32_t active;
    _Atomic uint32_t _padding;
} ShmHeader;

static const size_t kHeaderSize = sizeof(ShmHeader);
static const size_t kRingBytes  = kRingCapacitySamples * sizeof(float);
static const size_t kTotalShmSize = sizeof(ShmHeader) + kRingBytes;

// ─── Audio Constants ──────────────────────────────────────────────────────

static const AudioObjectID kDeviceObjectID    = 2;
static const AudioObjectID kStreamObjectID    = 3;
static const Float64       kSampleRate        = 48000.0;
static const UInt32        kBufferSize        = 512;

// ─── Global State ─────────────────────────────────────────────────────────

static _Atomic uint32_t gRefCount = 0;
static pthread_mutex_t  gMutex     = PTHREAD_MUTEX_INITIALIZER;
static Boolean gInitialized = false;
static Boolean gIORunning   = false;

// SHM state — protected by gMutex for open/close, lock-free atomics for reads
static void* gShmPtr = NULL;
static int   gShmFd  = -1;

#define kMaxClientCursors 32
typedef struct {
    UInt32 client_id;
    Boolean active;
    uint64_t read_pos;
} ClientCursor;

static pthread_mutex_t gClientCursorMutex = PTHREAD_MUTEX_INITIALIZER;
static ClientCursor gClientCursors[kMaxClientCursors];

static uint64_t current_write_pos(void) {
    void* shm = gShmPtr;
    if (shm == NULL) return 0;
    ShmHeader* header = (ShmHeader*)shm;
    return atomic_load_explicit(&header->write_pos, memory_order_acquire);
}

static ClientCursor* get_or_create_client_cursor(UInt32 client_id, uint64_t initial_read_pos) {
    ClientCursor* free_slot = NULL;

    pthread_mutex_lock(&gClientCursorMutex);
    for (size_t i = 0; i < kMaxClientCursors; i++) {
        if (gClientCursors[i].active && gClientCursors[i].client_id == client_id) {
            pthread_mutex_unlock(&gClientCursorMutex);
            return &gClientCursors[i];
        }
        if (!gClientCursors[i].active && free_slot == NULL) {
            free_slot = &gClientCursors[i];
        }
    }

    if (free_slot != NULL) {
        free_slot->client_id = client_id;
        free_slot->active = true;
        free_slot->read_pos = initial_read_pos;
        pthread_mutex_unlock(&gClientCursorMutex);
        return free_slot;
    }

    pthread_mutex_unlock(&gClientCursorMutex);
    return NULL;
}

static void remove_client_cursor(UInt32 client_id) {
    pthread_mutex_lock(&gClientCursorMutex);
    for (size_t i = 0; i < kMaxClientCursors; i++) {
        if (gClientCursors[i].active && gClientCursors[i].client_id == client_id) {
            gClientCursors[i].active = false;
            break;
        }
    }
    pthread_mutex_unlock(&gClientCursorMutex);
}

// ─── SHM Operations ──────────────────────────────────────────────────────

static Boolean open_shm(void) {
    pthread_mutex_lock(&gMutex);

    if (gShmPtr != NULL) {
        pthread_mutex_unlock(&gMutex);
        return true;
    }

    int fd = shm_open(kShmName, O_RDWR, 0666);
    if (fd < 0) {
        VMM_ERR("open_shm: shm_open failed, errno=%d (%s)", errno, strerror(errno));
        pthread_mutex_unlock(&gMutex);
        return false;
    }

    void* ptr = mmap(NULL, kTotalShmSize, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
    if (ptr == MAP_FAILED) {
        VMM_ERR("open_shm: mmap failed, errno=%d (%s)", errno, strerror(errno));
        close(fd);
        pthread_mutex_unlock(&gMutex);
        return false;
    }

    ShmHeader* header = (ShmHeader*)ptr;
    uint32_t magic = atomic_load_explicit(&header->magic, memory_order_acquire);
    if (magic != kShmMagic) {
        VMM_ERR("open_shm: bad magic=0x%x, expected 0x%x", magic, kShmMagic);
        munmap(ptr, kTotalShmSize);
        close(fd);
        pthread_mutex_unlock(&gMutex);
        return false;
    }

    gShmPtr = ptr;
    gShmFd  = fd;
    VMM_LOG("open_shm: connected");
    pthread_mutex_unlock(&gMutex);
    return true;
}

static void close_shm(void) {
    pthread_mutex_lock(&gMutex);
    if (gShmPtr != NULL) {
        munmap(gShmPtr, kTotalShmSize);
        gShmPtr = NULL;
    }
    if (gShmFd >= 0) {
        close(gShmFd);
        gShmFd = -1;
    }
    pthread_mutex_unlock(&gMutex);
}

static size_t read_samples(Float32* out, size_t requested, UInt32 client_id) {
    void* shm = gShmPtr;
    if (shm == NULL) return 0;

    ShmHeader*     header = (ShmHeader*)shm;
    const Float32* ring   = (const Float32*)((uint8_t*)shm + kHeaderSize);

    uint64_t write_pos = atomic_load_explicit(&header->write_pos, memory_order_acquire);
    ClientCursor* cursor = get_or_create_client_cursor(client_id, write_pos);
    if (cursor == NULL) return 0;

    uint64_t read_pos = cursor->read_pos;
    uint64_t available = write_pos - read_pos;
    if (available > kRingCapacitySamples) {
        read_pos = write_pos - kRingCapacitySamples;
        available = kRingCapacitySamples;
    }

    size_t to_read = (available < requested) ? available : requested;
    uint64_t new_read_pos = read_pos;

    for (size_t i = 0; i < to_read; i++) {
        uint64_t idx = new_read_pos % kRingCapacitySamples;
        out[i] = ring[idx];
        new_read_pos++;
    }

    cursor->read_pos = new_read_pos;
    atomic_store_explicit(&header->read_pos, new_read_pos, memory_order_release);
    return to_read;
}

// ─── COM Object ───────────────────────────────────────────────────────────

typedef struct {
    AudioServerPlugInDriverInterface* vtable;
    uint32_t refcount;
} VoiceMindMicObject;

// Forward declarations for all vtable functions
static HRESULT   VMM_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface);
static ULONG     VMM_AddRef(void* inDriver);
static ULONG     VMM_Release(void* inDriver);
static OSStatus  VMM_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost);
static OSStatus  VMM_CreateDevice(AudioServerPlugInDriverRef inDriver, CFDictionaryRef inDescription, const AudioServerPlugInClientInfo* inClientInfo, AudioObjectID* outDeviceObjectID);
static OSStatus  VMM_DestroyDevice(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID);
static OSStatus  VMM_AddDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, const AudioServerPlugInClientInfo* inClientInfo);
static OSStatus  VMM_RemoveDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, const AudioServerPlugInClientInfo* inClientInfo);
static OSStatus  VMM_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt64 inChangeAction, void* inChangeInfo);
static OSStatus  VMM_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt64 inChangeAction, void* inChangeInfo);
static Boolean   VMM_HasProperty(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress);
static OSStatus  VMM_IsPropertySettable(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, Boolean* outIsSettable);
static OSStatus  VMM_GetPropertyDataSize(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32* outDataSize);
static OSStatus  VMM_GetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize, UInt32* outDataSize, void* outData);
static OSStatus  VMM_SetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize, const void* inData);
static OSStatus  VMM_StartIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID);
static OSStatus  VMM_StopIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID);
static OSStatus  VMM_GetZeroTimeStamp(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, Float64* outSampleTime, UInt64* outHostTime, UInt64* outSeed);
static OSStatus  VMM_WillDoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, Boolean* outWillDo, Boolean* outWillDoInPlace);
static OSStatus  VMM_BeginIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo);
static OSStatus  VMM_DoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, AudioObjectID inStreamObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo, void* ioMainBuffer, void* ioSecondaryBuffer);
static OSStatus  VMM_EndIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo);

// ─── IUnknown ─────────────────────────────────────────────────────────────

static HRESULT VMM_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface) {
    CFUUIDRef unknownUUID = CFUUIDCreateFromString(NULL, CFSTR("00000000-0000-0000-C000-000000000046"));
    CFUUIDRef requestedUUID = CFUUIDCreateFromUUIDBytes(NULL, inUUID);
    Boolean isKnown = CFEqual(requestedUUID, unknownUUID);

    if (!isKnown) {
        isKnown = CFEqual(requestedUUID, kAudioServerPlugInDriverInterfaceUUID);
    }

    CFRelease(requestedUUID);
    CFRelease(unknownUUID);

    if (isKnown) {
        *outInterface = inDriver;
        VMM_AddRef(inDriver);
        VMM_LOG("QueryInterface: matched, returning %p", inDriver);
        return S_OK;
    }

    *outInterface = NULL;
    VMM_ERR("QueryInterface: no match for UUID");
    return E_NOINTERFACE;
}

static ULONG VMM_AddRef(void* inDriver) {
    (void)inDriver;
    return atomic_fetch_add_explicit(&gRefCount, 1, memory_order_relaxed) + 1;
}

static ULONG VMM_Release(void* inDriver) {
    (void)inDriver;
    return atomic_fetch_sub_explicit(&gRefCount, 1, memory_order_relaxed) - 1;
}

// ─── Basic Operations ─────────────────────────────────────────────────────

static OSStatus VMM_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost) {
    (void)inDriver; (void)inHost;
    VMM_LOG("Initialize called, host=%p", (void*)inHost);
    gInitialized = true;
    // Lazy SHM open — non-RT thread, blocking OK
    // If app not running yet, silently succeed
    open_shm();
    return kAudioHardwareNoError;
}

static OSStatus VMM_CreateDevice(AudioServerPlugInDriverRef inDriver, CFDictionaryRef inDescription, const AudioServerPlugInClientInfo* inClientInfo, AudioObjectID* outDeviceObjectID) {
    (void)inDriver; (void)inDescription; (void)inClientInfo; (void)outDeviceObjectID;
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus VMM_DestroyDevice(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID) {
    (void)inDriver; (void)inDeviceObjectID;
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus VMM_AddDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, const AudioServerPlugInClientInfo* inClientInfo) {
    (void)inDriver; (void)inDeviceObjectID;
    if (inClientInfo != NULL) {
        get_or_create_client_cursor(inClientInfo->mClientID, current_write_pos());
    }
    return kAudioHardwareNoError;
}

static OSStatus VMM_RemoveDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, const AudioServerPlugInClientInfo* inClientInfo) {
    (void)inDriver; (void)inDeviceObjectID;
    if (inClientInfo != NULL) {
        remove_client_cursor(inClientInfo->mClientID);
    }
    return kAudioHardwareNoError;
}

static OSStatus VMM_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt64 inChangeAction, void* inChangeInfo) {
    (void)inDriver; (void)inDeviceObjectID; (void)inChangeAction; (void)inChangeInfo;
    return kAudioHardwareNoError;
}

static OSStatus VMM_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt64 inChangeAction, void* inChangeInfo) {
    (void)inDriver; (void)inDeviceObjectID; (void)inChangeAction; (void)inChangeInfo;
    return kAudioHardwareNoError;
}

// ─── Property Operations ──────────────────────────────────────────────────

static Boolean VMM_HasProperty(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress) {
    (void)inDriver; (void)inClientProcessID;
    UInt32 dataSize = 0;
    OSStatus status = VMM_GetPropertyDataSize(inDriver, inObjectID, inClientProcessID, inAddress, 0, NULL, &dataSize);
    Boolean result = (status == kAudioHardwareNoError);
    VMM_LOG("HasProperty: obj=%u sel=%u => %d", inObjectID, inAddress->mSelector, result);
    return result;
}

static OSStatus VMM_IsPropertySettable(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, Boolean* outIsSettable) {
    (void)inDriver; (void)inObjectID; (void)inClientProcessID; (void)inAddress;
    *outIsSettable = false;
    return kAudioHardwareNoError;
}

static OSStatus VMM_GetPropertyDataSize(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32* outDataSize) {
    (void)inDriver; (void)inClientProcessID; (void)inQualifierDataSize; (void)inQualifierData;
    VMM_LOG("GetDataSize: obj=%u sel='%.4s' scope='%.4s' elem=%u", inObjectID, (char*)&inAddress->mSelector, (char*)&inAddress->mScope, inAddress->mElement);

    // ── Properties common to ALL objects ──
    switch (inAddress->mSelector) {
        case kAudioObjectPropertyBaseClass:              *outDataSize = sizeof(AudioClassID); return kAudioHardwareNoError;
        case kAudioObjectPropertyClass:                  *outDataSize = sizeof(AudioClassID); return kAudioHardwareNoError;
        case kAudioObjectPropertyOwner:                  *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
        case kAudioObjectPropertyName:                   *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
        case kAudioObjectPropertyCustomPropertyInfoList: *outDataSize = 0; return kAudioHardwareNoError;
    }

    switch (inObjectID) {
        case kAudioObjectPlugInObject:
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyManufacturer:                  *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioObjectPropertyOwnedObjects:                  *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
                case kAudioObjectPropertyCustomPropertyInfoList:        *outDataSize = 0; return kAudioHardwareNoError;
                case kAudioHardwarePropertyDevices:                     *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
                case kAudioPlugInPropertyBundleID:                      *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioPlugInPropertyTranslateUIDToDevice:          *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
                case kAudioPlugInPropertyBoxList:                        *outDataSize = 0; return kAudioHardwareNoError;
                case kAudioPlugInPropertyClockDeviceList:                *outDataSize = 0; return kAudioHardwareNoError;
                default:
                    VMM_ERR("GetDataSize: plugin unknown sel=0x%08X ('%.4s')", inAddress->mSelector, (char*)&inAddress->mSelector);
                    return kAudioHardwareUnknownPropertyError;
            }
        case kDeviceObjectID:
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyManufacturer:                  *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioObjectPropertyOwnedObjects:                  *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
                case kAudioObjectPropertyControlList:                   *outDataSize = 0; return kAudioHardwareNoError;
                case kAudioDevicePropertyDeviceUID:                     *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioDevicePropertyModelUID:                      *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioDevicePropertyTransportType:                 *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyRelatedDevices:                *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
                case kAudioDevicePropertyClockDomain:                   *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyDeviceIsAlive:                 *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyDeviceIsRunning:               *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyDeviceCanBeDefaultDevice:      *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice:*outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyNominalSampleRate:             *outDataSize = sizeof(Float64); return kAudioHardwareNoError;
                case kAudioDevicePropertyAvailableNominalSampleRates:   *outDataSize = sizeof(AudioValueRange); return kAudioHardwareNoError;
                case kAudioDevicePropertyStreams:
                    *outDataSize = (inAddress->mScope == kAudioObjectPropertyScopeOutput) ? 0 : sizeof(AudioObjectID);
                    return kAudioHardwareNoError;
                case kAudioDevicePropertySafetyOffset:                  *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyBufferFrameSize:               *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyBufferFrameSizeRange:          *outDataSize = sizeof(AudioValueRange); return kAudioHardwareNoError;
                case kAudioDevicePropertyUsesVariableBufferFrameSizes:  *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyLatency:                       *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyStreamConfiguration: {
                    *outDataSize = (inAddress->mScope == kAudioObjectPropertyScopeOutput)
                        ? offsetof(AudioBufferList, mBuffers[0])
                        : offsetof(AudioBufferList, mBuffers[0]) + sizeof(AudioBuffer);
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyPreferredChannelLayout:        *outDataSize = offsetof(AudioChannelLayout, mChannelDescriptions[0]); return kAudioHardwareNoError;
                case kAudioDevicePropertyPreferredChannelsForStereo:    *outDataSize = 2 * sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyIsHidden:                      *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyZeroTimeStampPeriod:           *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                default:
                    VMM_ERR("GetDataSize: device unknown sel=0x%08X ('%.4s')", inAddress->mSelector, (char*)&inAddress->mSelector);
                    return kAudioHardwareUnknownPropertyError;
            }
        case kStreamObjectID:
            switch (inAddress->mSelector) {
                case kAudioStreamPropertyIsActive:                  *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyDirection:                 *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyTerminalType:              *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyStartingChannel:           *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyLatency:                   *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyVirtualFormat:             *outDataSize = sizeof(AudioStreamBasicDescription); return kAudioHardwareNoError;
                case kAudioStreamPropertyPhysicalFormat:            *outDataSize = sizeof(AudioStreamBasicDescription); return kAudioHardwareNoError;
                case kAudioStreamPropertyAvailableVirtualFormats:   *outDataSize = sizeof(AudioStreamRangedDescription); return kAudioHardwareNoError;
                case kAudioStreamPropertyAvailablePhysicalFormats:  *outDataSize = sizeof(AudioStreamRangedDescription); return kAudioHardwareNoError;
                default:
                    VMM_ERR("GetDataSize: stream unknown sel=0x%08X ('%.4s')", inAddress->mSelector, (char*)&inAddress->mSelector);
                    return kAudioHardwareUnknownPropertyError;
            }
        default:
            VMM_ERR("GetDataSize: unknown obj=%u", inObjectID);
            return kAudioHardwareBadObjectError;
    }
}

static OSStatus VMM_GetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize, UInt32* outDataSize, void* outData) {
    (void)inDriver; (void)inClientProcessID; (void)inQualifierDataSize; (void)inQualifierData;
    VMM_LOG("GetData: obj=%u sel='%.4s' dataSize=%u", inObjectID, (char*)&inAddress->mSelector, inDataSize);
    *outDataSize = inDataSize;

    // Global guard: if caller passed 0 bytes, don't write anything
    if (inDataSize == 0) {
        VMM_LOG("GetData: inDataSize=0, skipping write");
        return kAudioHardwareNoError;
    }

    // ── Properties common to ALL objects ──
    switch (inAddress->mSelector) {
        case kAudioObjectPropertyBaseClass: {
            if (inDataSize < sizeof(AudioClassID)) { *outDataSize = 0; return kAudioHardwareNoError; }
            AudioClassID* cid = (AudioClassID*)outData;
            *cid = kAudioObjectClassID;
            return kAudioHardwareNoError;
        }
        case kAudioObjectPropertyClass: {
            if (inDataSize < sizeof(AudioClassID)) { *outDataSize = 0; return kAudioHardwareNoError; }
            AudioClassID* cid = (AudioClassID*)outData;
            switch (inObjectID) {
                case kAudioObjectPlugInObject: *cid = kAudioPlugInClassID; break;
                case kDeviceObjectID:          *cid = kAudioDeviceClassID; break;
                case kStreamObjectID:          *cid = kAudioStreamClassID; break;
                default:                       *cid = kAudioObjectClassID; break;
            }
            return kAudioHardwareNoError;
        }
        case kAudioObjectPropertyOwner: {
            if (inDataSize < sizeof(AudioObjectID)) { *outDataSize = 0; return kAudioHardwareNoError; }
            AudioObjectID* oid = (AudioObjectID*)outData;
            switch (inObjectID) {
                case kAudioObjectPlugInObject: *oid = kAudioObjectUnknown; break;
                case kDeviceObjectID:          *oid = kAudioObjectPlugInObject; break;
                case kStreamObjectID:          *oid = kDeviceObjectID; break;
                default:                       *oid = kAudioObjectUnknown; break;
            }
            return kAudioHardwareNoError;
        }
        case kAudioObjectPropertyName: {
            if (inDataSize < sizeof(CFStringRef)) { *outDataSize = 0; return kAudioHardwareNoError; }
            CFStringRef* str = (CFStringRef*)outData;
            switch (inObjectID) {
                case kAudioObjectPlugInObject: *str = CFSTR("VoiceMind"); break;
                case kDeviceObjectID:          *str = CFSTR("VoiceMind Mic"); break;
                case kStreamObjectID:          *str = CFSTR("Input"); break;
                default:                       *str = CFSTR("Unknown"); break;
            }
            return kAudioHardwareNoError;
        }
        case kAudioObjectPropertyCustomPropertyInfoList: {
            *outDataSize = 0;
            return kAudioHardwareNoError;
        }
    }

    switch (inObjectID) {
        case kAudioObjectPlugInObject:
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyManufacturer: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("VoiceMind");
                    return kAudioHardwareNoError;
                }
                case kAudioObjectPropertyOwnedObjects:
                case kAudioHardwarePropertyDevices: {
                    AudioObjectID* ids = (AudioObjectID*)outData;
                    ids[0] = kDeviceObjectID;
                    return kAudioHardwareNoError;
                }
                case kAudioObjectPropertyCustomPropertyInfoList: {
                    *outDataSize = 0;
                    return kAudioHardwareNoError;
                }
                case kAudioPlugInPropertyBundleID: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("com.voicemind.driver.VoiceMindMic");
                    return kAudioHardwareNoError;
                }
                case kAudioPlugInPropertyTranslateUIDToDevice: {
                    AudioObjectID* oid = (AudioObjectID*)outData;
                    *oid = kDeviceObjectID;
                    return kAudioHardwareNoError;
                }
                case kAudioPlugInPropertyBoxList:
                case kAudioPlugInPropertyClockDeviceList: {
                    *outDataSize = 0;
                    return kAudioHardwareNoError;
                }
                default:
                    VMM_ERR("GetData: plugin unknown sel=0x%08X ('%.4s')", inAddress->mSelector, (char*)&inAddress->mSelector);
                    return kAudioHardwareUnknownPropertyError;
            }
        case kDeviceObjectID:
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyManufacturer: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("VoiceMind");
                    return kAudioHardwareNoError;
                }
                case kAudioObjectPropertyOwnedObjects: {
                    AudioObjectID* ids = (AudioObjectID*)outData;
                    ids[0] = kStreamObjectID;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyStreams: {
                    if (inAddress->mScope == kAudioObjectPropertyScopeOutput) {
                        *outDataSize = 0;
                        return kAudioHardwareNoError;
                    }
                    AudioObjectID* ids = (AudioObjectID*)outData;
                    ids[0] = kStreamObjectID;
                    *outDataSize = sizeof(AudioObjectID);
                    return kAudioHardwareNoError;
                }
                case kAudioObjectPropertyControlList: {
                    *outDataSize = 0;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyDeviceUID: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("com.voicemind.driver.VoiceMindMic");
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyModelUID: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("com.voicemind.driver.VoiceMindMic");
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyTransportType: {
                    UInt32* val = (UInt32*)outData;
                    *val = kAudioDeviceTransportTypeVirtual;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyRelatedDevices: {
                    AudioObjectID* ids = (AudioObjectID*)outData;
                    ids[0] = kDeviceObjectID;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyClockDomain: {
                    UInt32* val = (UInt32*)outData;
                    *val = 0;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyDeviceIsAlive: {
                    UInt32* val = (UInt32*)outData;
                    *val = 1;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyDeviceIsRunning: {
                    UInt32* val = (UInt32*)outData;
                    *val = gIORunning ? 1 : 0;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyDeviceCanBeDefaultDevice: {
                    UInt32* val = (UInt32*)outData;
                    *val = 1;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyDeviceCanBeDefaultSystemDevice: {
                    UInt32* val = (UInt32*)outData;
                    *val = 1;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyNominalSampleRate: {
                    Float64* val = (Float64*)outData;
                    *val = kSampleRate;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyAvailableNominalSampleRates: {
                    AudioValueRange* range = (AudioValueRange*)outData;
                    range->mMinimum = kSampleRate;
                    range->mMaximum = kSampleRate;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertySafetyOffset: {
                    UInt32* val = (UInt32*)outData;
                    *val = 0;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyBufferFrameSize: {
                    UInt32* val = (UInt32*)outData;
                    *val = kBufferSize;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyBufferFrameSizeRange: {
                    AudioValueRange* range = (AudioValueRange*)outData;
                    range->mMinimum = kBufferSize;
                    range->mMaximum = kBufferSize;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyUsesVariableBufferFrameSizes: {
                    UInt32* val = (UInt32*)outData;
                    *val = 0;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyLatency: {
                    UInt32* val = (UInt32*)outData;
                    *val = 0;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyStreamConfiguration: {
                    AudioBufferList* abl = (AudioBufferList*)outData;
                    if (inAddress->mScope == kAudioObjectPropertyScopeOutput) {
                        abl->mNumberBuffers = 0;
                        *outDataSize = offsetof(AudioBufferList, mBuffers[0]);
                        return kAudioHardwareNoError;
                    }
                    abl->mNumberBuffers = 1;
                    abl->mBuffers[0].mNumberChannels = 1;
                    abl->mBuffers[0].mDataByteSize = kBufferSize * sizeof(Float32);
                    abl->mBuffers[0].mData = NULL;
                    *outDataSize = offsetof(AudioBufferList, mBuffers[0]) + sizeof(AudioBuffer);
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyPreferredChannelLayout: {
                    AudioChannelLayout* layout = (AudioChannelLayout*)outData;
                    memset(layout, 0, offsetof(AudioChannelLayout, mChannelDescriptions));
                    layout->mChannelLayoutTag = kAudioChannelLayoutTag_Mono;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyPreferredChannelsForStereo: {
                    UInt32* chans = (UInt32*)outData;
                    chans[0] = 1;
                    chans[1] = 1;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyIsHidden: {
                    UInt32* val = (UInt32*)outData;
                    *val = 0;
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyZeroTimeStampPeriod: {
                    UInt32* val = (UInt32*)outData;
                    *val = kBufferSize;
                    return kAudioHardwareNoError;
                }
                default:
                    VMM_ERR("GetData: device unknown sel=0x%08X ('%.4s')", inAddress->mSelector, (char*)&inAddress->mSelector);
                    return kAudioHardwareUnknownPropertyError;
            }
        case kStreamObjectID:
            switch (inAddress->mSelector) {
                case kAudioStreamPropertyIsActive: {
                    UInt32* val = (UInt32*)outData;
                    *val = 1;
                    return kAudioHardwareNoError;
                }
                case kAudioStreamPropertyDirection: {
                    UInt32* val = (UInt32*)outData;
                    *val = 1; // input
                    return kAudioHardwareNoError;
                }
                case kAudioStreamPropertyTerminalType: {
                    UInt32* val = (UInt32*)outData;
                    *val = kAudioStreamTerminalTypeMicrophone;
                    return kAudioHardwareNoError;
                }
                case kAudioStreamPropertyStartingChannel: {
                    UInt32* val = (UInt32*)outData;
                    *val = 1;
                    return kAudioHardwareNoError;
                }
                case kAudioStreamPropertyLatency: {
                    UInt32* val = (UInt32*)outData;
                    *val = 0;
                    return kAudioHardwareNoError;
                }
                case kAudioStreamPropertyVirtualFormat:
                case kAudioStreamPropertyPhysicalFormat: {
                    AudioStreamBasicDescription* asbd = (AudioStreamBasicDescription*)outData;
                    memset(asbd, 0, sizeof(AudioStreamBasicDescription));
                    asbd->mSampleRate       = kSampleRate;
                    asbd->mFormatID         = kAudioFormatLinearPCM;
                    asbd->mFormatFlags      = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
                    asbd->mBytesPerPacket   = 4;
                    asbd->mFramesPerPacket  = 1;
                    asbd->mBytesPerFrame    = 4;
                    asbd->mChannelsPerFrame = 1;
                    asbd->mBitsPerChannel   = 32;
                    return kAudioHardwareNoError;
                }
                case kAudioStreamPropertyAvailableVirtualFormats:
                case kAudioStreamPropertyAvailablePhysicalFormats: {
                    AudioStreamRangedDescription* asrd = (AudioStreamRangedDescription*)outData;
                    memset(asrd, 0, sizeof(AudioStreamRangedDescription));
                    asrd->mFormat.mSampleRate       = kSampleRate;
                    asrd->mFormat.mFormatID         = kAudioFormatLinearPCM;
                    asrd->mFormat.mFormatFlags      = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
                    asrd->mFormat.mBytesPerPacket   = 4;
                    asrd->mFormat.mFramesPerPacket  = 1;
                    asrd->mFormat.mBytesPerFrame    = 4;
                    asrd->mFormat.mChannelsPerFrame = 1;
                    asrd->mFormat.mBitsPerChannel   = 32;
                    asrd->mSampleRateRange.mMinimum = kSampleRate;
                    asrd->mSampleRateRange.mMaximum = kSampleRate;
                    return kAudioHardwareNoError;
                }
                default:
                    VMM_ERR("GetData: stream unknown sel=0x%08X ('%.4s')", inAddress->mSelector, (char*)&inAddress->mSelector);
                    return kAudioHardwareUnknownPropertyError;
            }
        default:
            return kAudioHardwareBadObjectError;
    }
}

static OSStatus VMM_SetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize, const void* inData) {
    (void)inDriver; (void)inObjectID; (void)inClientProcessID; (void)inAddress;
    (void)inQualifierDataSize; (void)inQualifierData; (void)inDataSize; (void)inData;
    return kAudioHardwareNoError;
}

// ─── IO Operations ────────────────────────────────────────────────────────

static OSStatus VMM_StartIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID) {
    (void)inDriver; (void)inDeviceObjectID; (void)inClientID;
    gIORunning = true;
    // Retry SHM open when IO starts — app may have launched by now
    open_shm();
    return kAudioHardwareNoError;
}

static OSStatus VMM_StopIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID) {
    (void)inDriver; (void)inDeviceObjectID; (void)inClientID;
    gIORunning = false;
    close_shm();
    return kAudioHardwareNoError;
}

static OSStatus VMM_GetZeroTimeStamp(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, Float64* outSampleTime, UInt64* outHostTime, UInt64* outSeed) {
    (void)inDriver; (void)inDeviceObjectID; (void)inClientID;
    static pthread_mutex_t sTimestampMutex = PTHREAD_MUTEX_INITIALIZER;
    static Boolean sTimestampInitialized = false;
    static UInt64 sAnchorHostTime = 0;
    static Float64 sAnchorSampleTime = 0.0;
    static Float64 sHostTicksPerFrame = 0.0;

    pthread_mutex_lock(&sTimestampMutex);
    if (!sTimestampInitialized) {
        mach_timebase_info_data_t timebase;
        mach_timebase_info(&timebase);
        double ticks_per_second = (double)timebase.denom * 1000000000.0 / (double)timebase.numer;
        sHostTicksPerFrame = ticks_per_second / kSampleRate;
        sAnchorHostTime = mach_absolute_time();
        sTimestampInitialized = true;
    }

    UInt64 host_time = mach_absolute_time();
    UInt64 elapsed_host_ticks = host_time - sAnchorHostTime;
    Float64 elapsed_frames = (sHostTicksPerFrame > 0.0)
        ? ((Float64)elapsed_host_ticks / sHostTicksPerFrame)
        : 0.0;

    *outSampleTime = sAnchorSampleTime + elapsed_frames;
    *outHostTime = host_time;
    *outSeed = 1;
    pthread_mutex_unlock(&sTimestampMutex);
    return kAudioHardwareNoError;
}

static OSStatus VMM_WillDoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, Boolean* outWillDo, Boolean* outWillDoInPlace) {
    (void)inDriver; (void)inDeviceObjectID; (void)inClientID;
    *outWillDo = (inOperationID == kAudioServerPlugInIOOperationReadInput);
    *outWillDoInPlace = *outWillDo;
    VMM_LOG("WillDoIOOperation: op='%.4s' will=%d", (char*)&inOperationID, *outWillDo);
    return kAudioHardwareNoError;
}

static OSStatus VMM_BeginIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo) {
    (void)inDriver; (void)inDeviceObjectID; (void)inClientID; (void)inOperationID;
    (void)inIOBufferFrameSize; (void)inIOCycleInfo;
    return kAudioHardwareNoError;
}

static OSStatus VMM_DoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, AudioObjectID inStreamObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo, void* ioMainBuffer, void* ioSecondaryBuffer) {
    (void)inDriver; (void)inDeviceObjectID; (void)inStreamObjectID; (void)inClientID;
    (void)inIOCycleInfo; (void)ioSecondaryBuffer;

    if (inOperationID != kAudioServerPlugInIOOperationReadInput) {
        return kAudioHardwareNoError;
    }

    if (!ioMainBuffer) return kAudioHardwareNoError;

    Float32* buffer = (Float32*)ioMainBuffer;
    size_t totalFrames = inIOBufferFrameSize;

    // If SHM not connected, output silence
    if (gShmPtr == NULL) {
        open_shm();
    }

    if (gShmPtr == NULL) {
        VMM_LOG("DoIOOperation: no SHM, frames=%u", inIOBufferFrameSize);
        memset(buffer, 0, totalFrames * sizeof(Float32));
        return kAudioHardwareNoError;
    }

    // Check producer is active
    ShmHeader* header = (ShmHeader*)gShmPtr;
    uint32_t active = atomic_load_explicit(&header->active, memory_order_acquire);
    if (active != 1) {
        VMM_LOG("DoIOOperation: inactive producer, frames=%u", inIOBufferFrameSize);
        memset(buffer, 0, totalFrames * sizeof(Float32));
        return kAudioHardwareNoError;
    }

    // Read samples from ring buffer
    size_t read = read_samples(buffer, totalFrames, inClientID);
    if (read > 0) {
        VMM_LOG("DoIOOperation: read=%zu frames=%u first=%f", read, inIOBufferFrameSize, buffer[0]);
    }

    // Fill remaining with silence
    if (read < totalFrames) {
        memset(buffer + read, 0, (totalFrames - read) * sizeof(Float32));
    }

    return kAudioHardwareNoError;
}

static OSStatus VMM_EndIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo) {
    (void)inDriver; (void)inDeviceObjectID; (void)inClientID; (void)inOperationID;
    (void)inIOBufferFrameSize; (void)inIOCycleInfo;
    return kAudioHardwareNoError;
}

// ─── VTable ───────────────────────────────────────────────────────────────

static AudioServerPlugInDriverInterface gVTable = {
    ._reserved = NULL,
    .QueryInterface                = VMM_QueryInterface,
    .AddRef                        = VMM_AddRef,
    .Release                       = VMM_Release,
    .Initialize                    = VMM_Initialize,
    .CreateDevice                  = VMM_CreateDevice,
    .DestroyDevice                 = VMM_DestroyDevice,
    .AddDeviceClient               = VMM_AddDeviceClient,
    .RemoveDeviceClient            = VMM_RemoveDeviceClient,
    .PerformDeviceConfigurationChange = VMM_PerformDeviceConfigurationChange,
    .AbortDeviceConfigurationChange   = VMM_AbortDeviceConfigurationChange,
    .HasProperty                   = VMM_HasProperty,
    .IsPropertySettable            = VMM_IsPropertySettable,
    .GetPropertyDataSize           = VMM_GetPropertyDataSize,
    .GetPropertyData               = VMM_GetPropertyData,
    .SetPropertyData               = VMM_SetPropertyData,
    .StartIO                       = VMM_StartIO,
    .StopIO                        = VMM_StopIO,
    .GetZeroTimeStamp              = VMM_GetZeroTimeStamp,
    .WillDoIOOperation             = VMM_WillDoIOOperation,
    .BeginIOOperation              = VMM_BeginIOOperation,
    .DoIOOperation                 = VMM_DoIOOperation,
    .EndIOOperation                = VMM_EndIOOperation,
};

// Global instance
static VoiceMindMicObject gInstance = {
    .vtable   = &gVTable,
    .refcount = 1,
};

// ─── CFPlugIn Factory ─────────────────────────────────────────────────────

__attribute__((visibility("default")))
void* VoiceMindMicFactory(CFAllocatorRef allocator, CFUUIDRef typeUUID) {
    (void)allocator;

    VMM_LOG("Factory called");

    if (!CFEqual(typeUUID, kAudioServerPlugInTypeUUID)) {
        VMM_ERR("Factory: type UUID mismatch, returning NULL");
        return NULL;
    }

    VMM_AddRef(NULL);
    VMM_LOG("Factory: returning vtable pointer %p", (void*)&gInstance.vtable);
    return &gInstance.vtable;
}
