import fs from "node:fs";

const files = {
  index: fs.readFileSync("src/index.html", "utf8"),
  app: fs.readFileSync("src/app/app.js", "utf8"),
  commands: fs.readFileSync("src-tauri/src/commands.rs", "utf8"),
  network: fs.readFileSync("src-tauri/src/network.rs", "utf8"),
  macosPlatform: fs.readFileSync("src-tauri/src/platform/macos.rs", "utf8"),
  main: fs.readFileSync("src-tauri/src/main.rs", "utf8"),
  nsis: fs.readFileSync("src-tauri/nsis/installer.nsh", "utf8"),
  tauriConfig: fs.readFileSync("src-tauri/tauri.conf.json", "utf8"),
};

const forbiddenInstallPatterns = [
  /VBCABLE_Setup(?:_x64)?\.exe/i,
  /pnputil\s+\/add-driver/i,
  /Start-Process[^"\n']*VBCABLE/i,
  /Exec(?:Wait|Shell)?[^"\n']*VBCABLE/i,
];

const checks = [
  {
    name: "third-party config exposes driver status and compliant external actions",
    pass: files.index.includes('id="tp-driver-status"')
      && files.index.includes('id="tp-driver-open-official"')
      && files.index.includes('id="tp-driver-recheck"')
      && files.index.includes('id="vb-cable-guide-modal"')
      && files.index.includes('id="vb-cable-guide-open-folder"')
      && files.index.includes("正在检查虚拟音频驱动状态"),
  },
  {
    name: "third-party history re-recognition keeps native text capture focused",
    pass: !files.app.includes("const inputTimer = setTimeout")
      && files.macosPlatform.includes("NSTextView")
      && !files.macosPlatform.includes("setHidden: YES")
      && files.commands.includes("let saved_clipboard = crate::platform::get_clipboard_text().unwrap_or_default();")
      && files.commands.includes("stop_keyboard_capture_text")
      && !files.commands.includes("if captured_text.is_none() && has_keyboard_capture"),
  },
  {
    name: "Doubao/native input capture uses visible transparent NSTextView and always cleans up keyboard capture",
    pass: files.macosPlatform.includes("setAlphaValue")
      && files.macosPlatform.includes("setFrame:")
      && files.commands.includes("let keyboard_capture_text = if has_keyboard_capture")
      && files.commands.includes("sources checked: NSTextView, CGEvent tap, clipboard"),
  },
  {
    name: "history third-party recognition focuses the record input before backend recognition and writes returned text into it",
    pass: /async function triggerThirdPartyRecognition\(record, container\)[\s\S]*const manualInput = ensureManualRecognitionInput\(record, container\);[\s\S]*manualInput\.focus\(\);[\s\S]*await invoke\("recognize_history_third_party"/.test(files.app)
      && files.app.includes("function ensureManualRecognitionInput(record, container)")
      && files.app.includes("manualInput.setValue(result);")
      && files.app.includes("manualInput.scheduleSave();"),
  },
  {
    name: "history third-party recognition routes saved audio through the virtual microphone input",
    pass: files.commands.includes("switch_default_input_to_virtual_mic")
      && files.commands.includes("default_input_guard")
      && files.commands.includes("let use_virtual_mic_for_history = true;")
      && files.commands.includes("ensure_history_virtual_mic_ready")
      && files.commands.includes("Third-party re-recognition: virtual mic ready")
      && files.commands.includes("Third-party re-recognition: first history audio chunk sent to virtual mic")
      && files.commands.includes("Third-party re-recognition: history audio sent to virtual mic")
      && files.commands.includes("let mut playback_error: Option<String> = None;")
      && files.commands.includes("History audio was not accepted by the virtual microphone")
      && files.commands.includes("return Err(error);")
      && files.network.includes("pub fn push_to_virtual_mic(pcm: &[u8]) -> usize")
      && files.network.includes("queue.push(pcm)")
      && files.macosPlatform.includes("DefaultInputDeviceGuard")
      && files.macosPlatform.includes("find_input_device_by_name")
      && files.macosPlatform.includes("restored default input device")
      && files.macosPlatform.includes("VoiceMind Mic"),
  },
  {
    name: "live third-party recognition routes phone audio through the virtual microphone input",
    pass: files.network.includes("third_party_default_input_guard")
      && files.network.includes("release_third_party_default_input_guard")
      && files.network.includes("cleanup_third_party_session")
      && files.network.includes("Third-party ASR: default input guard active")
      && files.network.includes("Third-party ASR: first audio chunk sent to virtual mic")
      && files.network.includes("conn.third_party_default_input_guard = third_party_default_input_guard")
      && files.network.includes('cleanup_third_party_session(conn, "manual stop");')
      && files.network.includes('cleanup_third_party_session(&mut conn, "connection closed");')
      && files.network.includes('cleanup_third_party_session(conn, "audio idle timeout");')
      && files.network.includes("release_third_party_shortcut("),
  },
  {
    name: "frontend checks platform-specific virtual audio driver status before saving third-party settings",
    pass: files.app.includes("check_third_party_virtual_audio_driver")
      && files.app.includes("renderThirdPartyDriverStatus")
      && files.app.includes("VB_CABLE_OFFICIAL_URL")
      && files.app.includes("VoiceMind Mic")
      && !files.app.includes("当前平台不需要 VB-Audio"),
  },
  {
    name: "backend exposes detection and frontend opens guided official VB-Cable download",
    pass: files.commands.includes("pub async fn check_third_party_virtual_audio_driver")
      && files.main.includes("commands::check_third_party_virtual_audio_driver")
      && files.app.includes("showVbCableInstallGuide({ official_url: url })")
      && files.app.includes("openVbCableDownloadUrl")
      && files.app.includes("shellOpen(url)")
      && !files.app.includes('invoke("prepare_vb_cable_driver")')
      && files.commands.includes('required_driver: "VoiceMind Mic".to_string()')
      && !files.commands.includes('status: "not_required"')
      && !/pnputil\s+\/add-driver/i.test(files.commands)
      && !/pnputil\s+\/delete-driver/i.test(files.commands)
      && !files.commands.includes("pub async fn uninstall_vb_cable_driver")
      && !files.main.includes("commands::uninstall_vb_cable_driver"),
  },
  {
    name: "installer and app config do not silently integrate VB-CABLE setup",
    pass: !forbiddenInstallPatterns.some(pattern => pattern.test(files.nsis))
      && !forbiddenInstallPatterns.some(pattern => pattern.test(files.tauriConfig))
      && !files.tauriConfig.includes("vendor/vbcable")
      && !files.tauriConfig.includes("VBCABLE_Driver_Pack"),
  },
];

const failed = checks.filter(check => !check.pass);
if (failed.length > 0) {
  console.error("Third-party driver UI checks failed:");
  for (const check of failed) console.error(`- ${check.name}`);
  process.exit(1);
}

console.log("Third-party driver UI checks passed.");
