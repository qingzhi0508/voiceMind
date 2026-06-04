# VoiceMind macOS Virtual Microphone

`VoiceMindMic.driver` is a CoreAudio HAL Audio Server Plug-in. The Tauri app writes 48 kHz mono `f32` samples into `/voicemind-audio-bus`; the driver reads that shared-memory ring and exposes `VoiceMind Mic` as a system input device.

## Build

```bash
cd src-tauri/voicemind-audio-driver
./build-bundle.sh --sign - --arch arm64
```

Use `--arch universal` to build both `arm64` and `x86_64` slices:

```bash
./build-bundle.sh --sign - --arch universal
```

The bundle is written to `src/VoiceMindMic.driver`.

## Install

```bash
cd src-tauri/voicemind-audio-driver
./install.sh
```

The install script copies the bundle into `/Library/Audio/Plug-Ins/HAL`, sets `root:wheel`, removes group/world write bits, and restarts `coreaudiod`.

## Verify

Run diagnostics first:

```bash
cd src-tauri/voicemind-audio-driver
./diagnose.sh
```

Build the end-to-end test utility:

```bash
cc -arch arm64 -framework CoreAudio -framework CoreFoundation -o /tmp/voicemind-test-audio test-audio.c
```

Then run:

```bash
/tmp/voicemind-test-audio e2e
```

Modes:

- `produce`: write a 440 Hz sine wave into the shared-memory ring until interrupted.
- `consume`: record from the installed `VoiceMind Mic` device and verify non-silent audio.
- `e2e`: fork a local producer, consume from `VoiceMind Mic`, then clean up shared memory.

To verify through the app instead of the synthetic producer:

1. Start VoiceMind with `npm run tauri dev`.
2. Start the virtual microphone from the app.
3. Send phone audio to the desktop.
4. Select `VoiceMind Mic` as the input device in a recording app or in System Settings.
5. Use `./diagnose.sh` if the device does not appear.

## Uninstall

```bash
cd src-tauri/voicemind-audio-driver
./uninstall.sh
```
