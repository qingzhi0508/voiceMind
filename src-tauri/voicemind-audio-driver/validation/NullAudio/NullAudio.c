// Minimal NullAudio AudioServerPlugin — outputs silence, used to validate macOS 26 HAL plugin loading.
// Based on Apple's AudioServerPlugIn.h interface definition.

#include <CoreAudio/AudioServerPlugIn.h>
#include <CoreAudio/CoreAudio.h>
#include <CoreFoundation/CoreFoundation.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <string.h>

// Object IDs
static const AudioObjectID kPluginObjectID = kAudioObjectPlugInObject; // must be 1
static const AudioObjectID kDeviceObjectID = 2;
static const AudioObjectID kInputStreamObjectID = 3;
static const Float64 kSampleRate = 48000.0;
static const UInt32 kBufferSize = 512;

// Global state
static UInt32 gRefCount = 0;
static pthread_mutex_t gMutex = PTHREAD_MUTEX_INITIALIZER;
static Boolean gInitialized = false;
static Boolean gIORunning = false;

// The COM object returned to coreaudiod.
// AudioServerPlugInDriverRef is AudioServerPlugInDriverInterface**
// So the factory returns a pointer to a pointer to the vtable struct.
typedef struct {
    AudioServerPlugInDriverInterface* vtable;
    UInt32 refcount;
} NullAudioObject;

// Forward declarations for all vtable functions
static HRESULT    NullAudio_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface);
static ULONG      NullAudio_AddRef(void* inDriver);
static ULONG      NullAudio_Release(void* inDriver);
static OSStatus   NullAudio_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost);
static OSStatus   NullAudio_CreateDevice(AudioServerPlugInDriverRef inDriver, CFDictionaryRef inDescription, const AudioServerPlugInClientInfo* inClientInfo, AudioObjectID* outDeviceObjectID);
static OSStatus   NullAudio_DestroyDevice(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID);
static OSStatus   NullAudio_AddDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, const AudioServerPlugInClientInfo* inClientInfo);
static OSStatus   NullAudio_RemoveDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, const AudioServerPlugInClientInfo* inClientInfo);
static OSStatus   NullAudio_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt64 inChangeAction, void* inChangeInfo);
static OSStatus   NullAudio_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt64 inChangeAction, void* inChangeInfo);
static Boolean    NullAudio_HasProperty(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress);
static OSStatus   NullAudio_IsPropertySettable(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, Boolean* outIsSettable);
static OSStatus   NullAudio_GetPropertyDataSize(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32* outDataSize);
static OSStatus   NullAudio_GetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize, UInt32* outDataSize, void* outData);
static OSStatus   NullAudio_SetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize, const void* inData);
static OSStatus   NullAudio_StartIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID);
static OSStatus   NullAudio_StopIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID);
static OSStatus   NullAudio_GetZeroTimeStamp(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, Float64* outSampleTime, UInt64* outHostTime, UInt64* outSeed);
static OSStatus   NullAudio_WillDoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, Boolean* outWillDo, Boolean* outWillDoInPlace);
static OSStatus   NullAudio_BeginIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo);
static OSStatus   NullAudio_DoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, AudioObjectID inStreamObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo, void* ioMainBuffer, void* ioSecondaryBuffer);
static OSStatus   NullAudio_EndIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo);

// ─── IUnknown ─────────────────────────────────────────────────────────────

static HRESULT NullAudio_QueryInterface(void* inDriver, REFIID inUUID, LPVOID* outInterface) {
    // Check for IUnknown UUID
    CFUUIDRef unknownUUID = CFUUIDCreateFromString(NULL, CFSTR("00000000-0000-0000-C000-000000000046"));
    CFUUIDRef requestedUUID = CFUUIDCreateFromUUIDBytes(NULL, inUUID);
    Boolean isUnknown = CFEqual(requestedUUID, unknownUUID);

    if (!isUnknown) {
        // Check for AudioServerPlugInDriverInterface UUID
        CFUUIDRef driverUUID = kAudioServerPlugInDriverInterfaceUUID;
        isUnknown = CFEqual(requestedUUID, driverUUID);
    }

    CFRelease(requestedUUID);
    CFRelease(unknownUUID);

    if (isUnknown) {
        *outInterface = inDriver;
        NullAudio_AddRef(inDriver);
        return S_OK;
    }

    *outInterface = NULL;
    return E_NOINTERFACE;
}

static ULONG NullAudio_AddRef(void* inDriver) {
    pthread_mutex_lock(&gMutex);
    #pragma unused(inDriver)
    ULONG count = ++gRefCount;
    pthread_mutex_unlock(&gMutex);
    return count;
}

static ULONG NullAudio_Release(void* inDriver) {
    pthread_mutex_lock(&gMutex);
    #pragma unused(inDriver)
    ULONG count = --gRefCount;
    pthread_mutex_unlock(&gMutex);
    return count;
}

// ─── Basic Operations ─────────────────────────────────────────────────────

static OSStatus NullAudio_Initialize(AudioServerPlugInDriverRef inDriver, AudioServerPlugInHostRef inHost) {
    #pragma unused(inDriver, inHost)
    gInitialized = true;
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_CreateDevice(AudioServerPlugInDriverRef inDriver, CFDictionaryRef inDescription, const AudioServerPlugInClientInfo* inClientInfo, AudioObjectID* outDeviceObjectID) {
    #pragma unused(inDriver, inDescription, inClientInfo, outDeviceObjectID)
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus NullAudio_DestroyDevice(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID) {
    #pragma unused(inDriver, inDeviceObjectID)
    return kAudioHardwareUnsupportedOperationError;
}

static OSStatus NullAudio_AddDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, const AudioServerPlugInClientInfo* inClientInfo) {
    #pragma unused(inDriver, inDeviceObjectID, inClientInfo)
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_RemoveDeviceClient(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, const AudioServerPlugInClientInfo* inClientInfo) {
    #pragma unused(inDriver, inDeviceObjectID, inClientInfo)
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_PerformDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt64 inChangeAction, void* inChangeInfo) {
    #pragma unused(inDriver, inDeviceObjectID, inChangeAction, inChangeInfo)
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_AbortDeviceConfigurationChange(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt64 inChangeAction, void* inChangeInfo) {
    #pragma unused(inDriver, inDeviceObjectID, inChangeAction, inChangeInfo)
    return kAudioHardwareNoError;
}

// ─── Property Operations ──────────────────────────────────────────────────

static Boolean NullAudio_HasProperty(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress) {
    #pragma unused(inDriver, inClientProcessID)
    // Check if we know the property by trying to get its size
    UInt32 dataSize = 0;
    OSStatus status = NullAudio_GetPropertyDataSize(inDriver, inObjectID, inClientProcessID, inAddress, 0, NULL, &dataSize);
    return (status == kAudioHardwareNoError);
}

static OSStatus NullAudio_IsPropertySettable(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, Boolean* outIsSettable) {
    #pragma unused(inDriver, inObjectID, inClientProcessID, inAddress)
    *outIsSettable = false;
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_GetPropertyDataSize(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32* outDataSize) {
    #pragma unused(inDriver, inClientProcessID, inQualifierDataSize, inQualifierData)

    switch (inObjectID) {
        case kAudioObjectPlugInObject: // plugin
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyOwnedObjects: *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
                case kAudioObjectPropertyManufacturer: *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                default: return kAudioHardwareUnknownPropertyError;
            }
        case 2: // device
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyName:                          *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioObjectPropertyManufacturer:                  *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioDevicePropertyDeviceUID:                     *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioDevicePropertyModelUID:                      *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioDevicePropertyTransportType:                 *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyRelatedDevices:                *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
                case kAudioDevicePropertyClockDomain:                   *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyDeviceIsAlive:                 *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyDeviceIsRunning:               *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyDeviceCanBeDefaultDevice:      *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyNominalSampleRate:             *outDataSize = sizeof(Float64); return kAudioHardwareNoError;
                case kAudioDevicePropertyAvailableNominalSampleRates:   *outDataSize = sizeof(AudioValueRange); return kAudioHardwareNoError;
                case kAudioObjectPropertyOwnedObjects:                  *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
                case kAudioDevicePropertyStreams:                       *outDataSize = sizeof(AudioObjectID); return kAudioHardwareNoError;
                case kAudioDevicePropertySafetyOffset:                  *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyBufferFrameSize:               *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyBufferFrameSizeRange:          *outDataSize = sizeof(AudioValueRange); return kAudioHardwareNoError;
                case kAudioDevicePropertyUsesVariableBufferFrameSizes:  *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioDevicePropertyLatency:                       *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioObjectPropertyControlList:                   *outDataSize = 0; return kAudioHardwareNoError;
                default: return kAudioHardwareUnknownPropertyError;
            }
        case 3: // input stream
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyName:                      *outDataSize = sizeof(CFStringRef); return kAudioHardwareNoError;
                case kAudioStreamPropertyIsActive:                  *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyDirection:                 *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyTerminalType:              *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyStartingChannel:           *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyLatency:                   *outDataSize = sizeof(UInt32); return kAudioHardwareNoError;
                case kAudioStreamPropertyVirtualFormat:             *outDataSize = sizeof(AudioStreamBasicDescription); return kAudioHardwareNoError;
                case kAudioStreamPropertyPhysicalFormat:            *outDataSize = sizeof(AudioStreamBasicDescription); return kAudioHardwareNoError;
                case kAudioStreamPropertyAvailableVirtualFormats:   *outDataSize = sizeof(AudioStreamBasicDescription); return kAudioHardwareNoError;
                case kAudioStreamPropertyAvailablePhysicalFormats:  *outDataSize = sizeof(AudioStreamBasicDescription); return kAudioHardwareNoError;
                default: return kAudioHardwareUnknownPropertyError;
            }
        default:
            return kAudioHardwareBadObjectError;
    }
}

static OSStatus NullAudio_GetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize, UInt32* outDataSize, void* outData) {
    #pragma unused(inDriver, inClientProcessID, inQualifierDataSize, inQualifierData)
    *outDataSize = inDataSize;

    switch (inObjectID) {
        case kAudioObjectPlugInObject: // plugin
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyOwnedObjects: {
                    AudioObjectID* ids = (AudioObjectID*)outData;
                    ids[0] = kDeviceObjectID;
                    return kAudioHardwareNoError;
                }
                case kAudioObjectPropertyManufacturer: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("VoiceMind");
                    return kAudioHardwareNoError;
                }
                default: return kAudioHardwareUnknownPropertyError;
            }
        case 2: // device
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyName: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("NullAudio Test");
                    return kAudioHardwareNoError;
                }
                case kAudioObjectPropertyManufacturer: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("VoiceMind");
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyDeviceUID: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("com.voicemind.driver.NullAudioTest");
                    return kAudioHardwareNoError;
                }
                case kAudioDevicePropertyModelUID: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("com.voicemind.driver.NullAudioTest");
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
                case kAudioObjectPropertyOwnedObjects:
                case kAudioDevicePropertyStreams: {
                    AudioObjectID* ids = (AudioObjectID*)outData;
                    ids[0] = kInputStreamObjectID;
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
                case kAudioObjectPropertyControlList: {
                    *outDataSize = 0;
                    return kAudioHardwareNoError;
                }
                default: return kAudioHardwareUnknownPropertyError;
            }
        case 3: // input stream
            switch (inAddress->mSelector) {
                case kAudioObjectPropertyName: {
                    CFStringRef* str = (CFStringRef*)outData;
                    *str = CFSTR("Input");
                    return kAudioHardwareNoError;
                }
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
                    asbd->mSampleRate = kSampleRate;
                    asbd->mFormatID = kAudioFormatLinearPCM;
                    asbd->mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
                    asbd->mBytesPerPacket = 4;
                    asbd->mFramesPerPacket = 1;
                    asbd->mBytesPerFrame = 4;
                    asbd->mChannelsPerFrame = 1;
                    asbd->mBitsPerChannel = 32;
                    return kAudioHardwareNoError;
                }
                case kAudioStreamPropertyAvailableVirtualFormats:
                case kAudioStreamPropertyAvailablePhysicalFormats: {
                    AudioStreamBasicDescription* asbd = (AudioStreamBasicDescription*)outData;
                    memset(asbd, 0, sizeof(AudioStreamBasicDescription));
                    asbd->mSampleRate = kSampleRate;
                    asbd->mFormatID = kAudioFormatLinearPCM;
                    asbd->mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
                    asbd->mBytesPerPacket = 4;
                    asbd->mFramesPerPacket = 1;
                    asbd->mBytesPerFrame = 4;
                    asbd->mChannelsPerFrame = 1;
                    asbd->mBitsPerChannel = 32;
                    return kAudioHardwareNoError;
                }
                default: return kAudioHardwareUnknownPropertyError;
            }
        default:
            return kAudioHardwareBadObjectError;
    }
}

static OSStatus NullAudio_SetPropertyData(AudioServerPlugInDriverRef inDriver, AudioObjectID inObjectID, pid_t inClientProcessID, const AudioObjectPropertyAddress* inAddress, UInt32 inQualifierDataSize, const void* inQualifierData, UInt32 inDataSize, const void* inData) {
    #pragma unused(inDriver, inObjectID, inClientProcessID, inAddress, inQualifierDataSize, inQualifierData, inDataSize, inData)
    return kAudioHardwareNoError; // Accept all sets silently
}

// ─── IO Operations ────────────────────────────────────────────────────────

static OSStatus NullAudio_StartIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID) {
    #pragma unused(inDriver, inDeviceObjectID, inClientID)
    gIORunning = true;
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_StopIO(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID) {
    #pragma unused(inDriver, inDeviceObjectID, inClientID)
    gIORunning = false;
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_GetZeroTimeStamp(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, Float64* outSampleTime, UInt64* outHostTime, UInt64* outSeed) {
    #pragma unused(inDriver, inDeviceObjectID, inClientID)
    static Float64 sSampleTime = 0.0;
    static UInt64 sSeed = 0;
    *outSampleTime = sSampleTime;
    sSampleTime += kBufferSize;
    *outHostTime = mach_absolute_time();
    *outSeed = sSeed;
    sSeed++;
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_WillDoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, Boolean* outWillDo, Boolean* outWillDoInPlace) {
    #pragma unused(inDriver, inDeviceObjectID, inClientID, inOperationID)
    // We do input (ReadInput) in-place
    *outWillDo = true;
    *outWillDoInPlace = true;
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_BeginIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo) {
    #pragma unused(inDriver, inDeviceObjectID, inClientID, inOperationID, inIOBufferFrameSize, inIOCycleInfo)
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_DoIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, AudioObjectID inStreamObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo, void* ioMainBuffer, void* ioSecondaryBuffer) {
    #pragma unused(inDriver, inDeviceObjectID, inStreamObjectID, inClientID, inOperationID, inIOBufferFrameSize, inIOCycleInfo, ioSecondaryBuffer)
    // Output silence for input device
    if (ioMainBuffer) {
        memset(ioMainBuffer, 0, inIOBufferFrameSize * sizeof(Float32));
    }
    return kAudioHardwareNoError;
}

static OSStatus NullAudio_EndIOOperation(AudioServerPlugInDriverRef inDriver, AudioObjectID inDeviceObjectID, UInt32 inClientID, UInt32 inOperationID, UInt32 inIOBufferFrameSize, const AudioServerPlugInIOCycleInfo* inIOCycleInfo) {
    #pragma unused(inDriver, inDeviceObjectID, inClientID, inOperationID, inIOBufferFrameSize, inIOCycleInfo)
    return kAudioHardwareNoError;
}

// ─── VTable (AudioServerPlugInDriverInterface) ────────────────────────────

static AudioServerPlugInDriverInterface gVTable = {
    ._reserved = NULL,
    .QueryInterface = NullAudio_QueryInterface,
    .AddRef = NullAudio_AddRef,
    .Release = NullAudio_Release,
    .Initialize = NullAudio_Initialize,
    .CreateDevice = NullAudio_CreateDevice,
    .DestroyDevice = NullAudio_DestroyDevice,
    .AddDeviceClient = NullAudio_AddDeviceClient,
    .RemoveDeviceClient = NullAudio_RemoveDeviceClient,
    .PerformDeviceConfigurationChange = NullAudio_PerformDeviceConfigurationChange,
    .AbortDeviceConfigurationChange = NullAudio_AbortDeviceConfigurationChange,
    .HasProperty = NullAudio_HasProperty,
    .IsPropertySettable = NullAudio_IsPropertySettable,
    .GetPropertyDataSize = NullAudio_GetPropertyDataSize,
    .GetPropertyData = NullAudio_GetPropertyData,
    .SetPropertyData = NullAudio_SetPropertyData,
    .StartIO = NullAudio_StartIO,
    .StopIO = NullAudio_StopIO,
    .GetZeroTimeStamp = NullAudio_GetZeroTimeStamp,
    .WillDoIOOperation = NullAudio_WillDoIOOperation,
    .BeginIOOperation = NullAudio_BeginIOOperation,
    .DoIOOperation = NullAudio_DoIOOperation,
    .EndIOOperation = NullAudio_EndIOOperation,
};

// Global instance — the factory returns &gInstance which is an AudioServerPlugInDriverRef
// (AudioServerPlugInDriverInterface**) since gInstance.vtable is AudioServerPlugInDriverInterface*
// and &gInstance.vtable is AudioServerPlugInDriverInterface**.
static NullAudioObject gInstance = {
    .vtable = &gVTable,
    .refcount = 1,
};

// ─── CFPlugIn Factory ─────────────────────────────────────────────────────

__attribute__((visibility("default")))
void* NullAudioFactoryExport(CFAllocatorRef allocator, CFUUIDRef typeUUID) {
    #pragma unused(allocator)

    // Only respond to the AudioServerPlugIn type UUID
    if (!CFEqual(typeUUID, kAudioServerPlugInTypeUUID)) {
        return NULL;
    }

    NullAudio_AddRef(NULL);
    // Return pointer to the vtable pointer — this is AudioServerPlugInDriverRef
    return &gInstance.vtable;
}
