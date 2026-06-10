# Windows External Speech Driver Delivery

VoiceMind's Windows External speech mode can forward phone audio to a third-party speech app through a virtual audio cable. The short-term commercial delivery path uses VB-Audio Virtual Cable as an optional third-party dependency, but VoiceMind must not silently install or bundle it into the app installer without written authorization from VB-Audio.

The long-term Windows delivery path is a self-owned Microsoft-signed `VoiceMind Mic` virtual
microphone driver. See `docs/WINDOWS_ATTESTATION_SIGNING.md` for the first production signing
workflow.

## Delivery Policy

- Do not integrate VB-CABLE into the VoiceMind NSIS/WiX installer.
- Do not silently run `VBCABLE_Setup.exe`, `VBCABLE_Setup_x64.exe`, or `pnputil /add-driver` from VoiceMind.
- Do not request elevation for third-party driver installation from inside VoiceMind.
- Do allow a user-confirmed helper flow that opens the official VB-Audio ZIP download in the
  user's browser and shows a manual installation guide.
- Do link users to the official VB-Audio download/page. The current download button opens:
  https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip
- Do detect whether the virtual cable is present before enabling the External workflow.
- Do tell users that VB-Audio Virtual Cable is third-party software and must be installed manually under its own license terms.

## User Flow

1. User opens Speech > Third-party Speech Recognition (External).
2. VoiceMind checks local audio input/output devices for VB-CABLE names such as `CABLE Input`, `CABLE Output`, `VB-Audio`, or `VB-CABLE`.
3. If detected, VoiceMind allows saving External settings with virtual mic enabled.
4. If missing, VoiceMind shows a user-confirmed `Download VB-Cable` button.
5. User confirms the download. VoiceMind opens the official VB-Audio ZIP link in the local browser and shows an installation guide.
6. User downloads the ZIP in the browser, extracts it manually, runs `VBCABLE_Setup_x64.exe` as administrator, finishes the official installer, reboots if requested, then clicks Recheck in VoiceMind.

## Supported Windows Scope

- Windows 10/11.
- x64 and ARM64 systems.
- VoiceMind only checks support and device presence; the third-party installer handles driver compatibility details.

## Implementation Boundary

The backend command `check_third_party_virtual_audio_driver` returns a status object for UI decisions. It must remain detection-only. Any future integrated installation flow requires a separate legal/product decision and written redistribution or OEM permission.

The command exposes `install_integration_allowed: false` so the frontend and future release tooling can keep this boundary visible.

## Release Checklist

- Run `node scripts/check-third-party-driver-ui.mjs`.
- Confirm `src-tauri/nsis/installer.nsh` does not reference VB-CABLE setup files.
- Confirm `src-tauri/tauri.conf.json` does not include `vendor/vbcable` or `VBCABLE_Driver_Pack`.
- Confirm release notes describe VB-Audio Virtual Cable as optional third-party software.
