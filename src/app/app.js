import { state } from "./state.js";
import { banner, historyList, devicesList, activityList } from "./dom.js";
import { invoke, listenApi } from "./tauri.js";
import { pairedName, connLabel, summary, escHtml, friendlyDevice } from "./helpers.js";
import { applyTheme, applyAccent } from "./theme.js";
import { initSpeechAsrLayout, bindNavigation, bindSegmentedPickers, closeEngineConfig } from "./layout.js";
import { initStats, loadStats, rerenderStatsIfVisible } from "./stats.js";
import { applyI18n, getLanguage, setLanguage, t } from "./i18n.js";
import { check as checkForAppUpdate } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import { open as shellOpen } from "@tauri-apps/plugin-shell";
import { getCurrentWindow } from "@tauri-apps/api/window";

console.log("[VM] Starting app, isTauri:", state.isTauri);
console.log("[VM] Nav items found:", document.querySelectorAll(".nav-item").length);

if (!state.isTauri) banner.style.display = "block";

try { applyTheme(localStorage.getItem("voicemind_theme") || "light"); console.log("[VM] applyTheme OK"); }
catch(e) { console.error("[VM] applyTheme error:", e); }
try { applyAccent(localStorage.getItem("voicemind_accent") || "amber"); console.log("[VM] applyAccent OK"); }
catch(e) { console.error("[VM] applyAccent error:", e); }

function initWindowFrame() {
  const platform = navigator.userAgentData?.platform || navigator.platform || "";
  const isWindows = /Win/i.test(platform);
  state.isWindows = isWindows;
  document.body.classList.toggle("platform-windows", isWindows);

  // Mac（非 Windows）：引擎列表顺序固定为
  // 系统语音 → 第三方 → 火山引擎 → SenseVoice → 千问 ASR。
  if (!isWindows) {
    const engineList = document.querySelector(".engine-list");
    if (engineList) {
      const macOrder = ["local", "third_party", "cloud", "sensevoice", "qwen3_local"];
      macOrder.forEach(engine => {
        const row = engineList.querySelector(`[data-engine='${engine}']`);
        if (row) engineList.appendChild(row); // 已存在则按序移动
      });
    }
  }

  if (!isWindows || !state.isTauri) return;

  const appWindow = getCurrentWindow();
  const windowFrame = document.querySelector(".window-frame");
  windowFrame?.addEventListener("pointerdown", event => {
    if (event.button !== 0 || event.target.closest(".traffic-lights")) return;
    appWindow.startDragging().catch(error => console.warn("window drag failed:", error));
  });
  windowFrame?.addEventListener("dblclick", event => {
    if (event.target.closest(".traffic-lights")) return;
    appWindow.toggleMaximize().catch(error => console.warn("window maximize failed:", error));
  });

  document.getElementById("window-minimize")?.addEventListener("click", () => {
    appWindow.minimize().catch(error => console.warn("window minimize failed:", error));
  });
  document.getElementById("window-toggle-maximize")?.addEventListener("click", () => {
    appWindow.toggleMaximize().catch(error => console.warn("window maximize failed:", error));
  });
  document.getElementById("window-close")?.addEventListener("click", () => {
    appWindow.close().catch(error => console.warn("window close failed:", error));
  });

  document.querySelectorAll("[data-resize-direction]").forEach(handle => {
    handle.addEventListener("pointerdown", event => {
      event.preventDefault();
      const direction = handle.dataset.resizeDirection;
      appWindow.startResizeDragging(direction).catch(error => {
        console.warn("window resize drag failed:", error);
      });
    });
  });
}

try { initWindowFrame(); console.log("[VM] initWindowFrame OK"); }
catch(e) { console.error("[VM] initWindowFrame error:", e); }

try { initSpeechAsrLayout(); console.log("[VM] initSpeechAsrLayout OK"); }
catch(e) { console.error("[VM] initSpeechAsrLayout error:", e); }

try { applyI18n(); console.log("[VM] applyI18n OK"); }
catch(e) { console.error("[VM] applyI18n error:", e); }

try {
  bindNavigation({
    onRecordsPage: () => refreshHistory(),
    onPermissionsPage: () => { checkAccessibilityPermission(); checkThirdPartyDriverStatus(); },
    onStatsPage: () => loadStats(),
  });
  console.log("[VM] bindNavigation OK");
} catch(e) { console.error("[VM] bindNavigation error:", e); }

try { initStats(); console.log("[VM] initStats OK"); }
catch(e) { console.error("[VM] initStats error:", e); }
bindSegmentedPickers({
  onDataFilterChange: filter => {
    state.dataFilter = filter;
    renderActivity();
  },
  onLanguageChange: language => {
    setLanguage(language);
    applyI18n();
    renderStatus();
    renderRecordsCount();
    renderHistory();
    renderDevices();
    renderActivity();
    renderEngineSelection();
    renderPermissionStatus(state.accessibilityStatus || "checking");
    renderQwen3ModelCards();
    renderThirdPartyDriverStatus();
    if (typeof renderSensevoiceCard === "function") renderSensevoiceCard();
    renderUpdateResult(state.updateInfo ? "available" : "idle");
    rerenderStatsIfVisible();
  },
});

const engineRows = [...document.querySelectorAll(".engine-row")];
const speechEngineHint = document.getElementById("speech-engine-hint");
const cloudEngineStatus = document.getElementById("engine-status-cloud");
const qwen3EngineStatus = document.getElementById("engine-status-qwen3");
const thirdPartyEngineStatus = document.getElementById("engine-status-third-party");
const sensevoiceEngineStatus = document.getElementById("engine-status-sensevoice");
const configPanel = document.getElementById("config-panel");
const configPanelBackdrop = document.getElementById("config-panel-backdrop");
const configPanelBack = document.getElementById("config-panel-back");
const configPanelTitle = document.getElementById("config-panel-title");
const configPanelStatus = document.getElementById("config-panel-status");
const recordsBatchToolbar = document.getElementById("records-batch-toolbar");
const recordsBatchCount = document.getElementById("records-batch-count");
const updateResult = document.getElementById("update-result");
const btnCheckUpdate = document.getElementById("btn-check-update");
const btnOpenReleases = document.getElementById("btn-open-releases");
const btnOpenWebsite = document.getElementById("btn-open-website");
const btnUserGuide = document.getElementById("btn-user-guide");
const btnToggleLog = document.getElementById("btn-toggle-log");
const logPanel = document.getElementById("log-panel");
const RELEASES_URL = "https://github.com/qingzhi0508/VoiceMind/releases";
const OFFICIAL_WEBSITE_URL = "https://voicemind.top-list.top/";
const VB_CABLE_OFFICIAL_URL = "https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack45.zip";
const IS_PREVIEW_MAC = navigator.userAgent.includes("Mac");

const historyAudioCache = new Map();
const historyAudioElements = new Map();
const historyAudioRecognizing = new Set();

function showVbCableInstallGuide(result = {}) {
  const modal = document.getElementById("vb-cable-guide-modal");
  const pathLabel = document.getElementById("vb-cable-guide-path");
  if (pathLabel) pathLabel.textContent = result.official_url || VB_CABLE_OFFICIAL_URL;
  if (modal) modal.hidden = false;
}

function hideVbCableInstallGuide() {
  const modal = document.getElementById("vb-cable-guide-modal");
  if (modal) modal.hidden = true;
}

function openVbCableDownloadUrl() {
  shellOpen(VB_CABLE_OFFICIAL_URL);
}

function formatAudioBytes(bytes) {
  const value = Number(bytes || 0);
  if (!value) return "";
  if (value >= 1024 * 1024) return `${(value / 1024 / 1024).toFixed(1)}MB`;
  return `${Math.max(1, Math.round(value / 1024))}KB`;
}

function getAudioDurationMs(record) {
  if (record.audio_duration_ms) return record.audio_duration_ms;
  if (record.audio_bytes && record.audio_sample_rate && record.audio_channels) {
    return Math.round((record.audio_bytes * 1000) / (record.audio_sample_rate * record.audio_channels * 2));
  }
  return null;
}

function formatAudioDuration(durationMs) {
  if (!durationMs) return "--\"";
  const totalSeconds = Math.max(1, Math.round(durationMs / 1000));
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return minutes ? `${minutes}:${String(seconds).padStart(2, "0")}` : `${seconds}\"`;
}


function getSystemSpeechLabel() {
  return t("records.recognize");
}

function isOriginalAudioPlaceholder(text) {
  const value = (text || "").trim().toLowerCase();
  if (!value) return true;
  if (value.includes("original audio")) return true;
  if (value.includes("\u539f\u59cb\u8bed\u97f3")) return true;
  if (value.includes("????")) return true;
  if (/^\u5fae\u4fe1\s*\?+$/.test(value)) return true;
  return false;
}

async function playHistoryAudio(record) {
  if (!record.audio_path) return;
  let audioData = historyAudioCache.get(record.id);
  if (!audioData) {
    audioData = await invoke("get_history_audio_data_url", { id: record.id });
    historyAudioCache.set(record.id, audioData);
  }

  for (const [id, audio] of historyAudioElements.entries()) {
    if (id !== record.id) audio.pause();
  }

  let audio = historyAudioElements.get(record.id);
  if (!audio) {
    audio = new Audio(audioData.data_url);
    audio.addEventListener("ended", renderHistory);
    audio.addEventListener("pause", renderHistory);
    audio.addEventListener("play", renderHistory);
    historyAudioElements.set(record.id, audio);
  }

  if (!audio.paused) audio.pause();
  else await audio.play();
}
  async function triggerThirdPartyRecognition(record, container) {
    const manualInput = ensureManualRecognitionInput(record, container);
    manualInput.focus();
    try {
      const result = await invoke("recognize_history_third_party", { id: record.id });
      // Backend may return recognized text from clipboard
      if (result) {
        manualInput.setValue(result);
        manualInput.scheduleSave();
        return;
      }
      manualInput.focus();
    } catch (e) {
      toast(`${t("records.recognizeFailed")}${e}`);
      return;
    }
  }

  function ensureManualRecognitionInput(record, container) {
    const existing = container.querySelector(".voice-manual-input");
    if (existing) {
      const input = existing.querySelector(".voice-manual-input-field");
      return {
        focus: () => input?.focus(),
        setValue: value => {
          if (input) input.value = value || "";
        },
        scheduleSave: () => input?.dispatchEvent(new Event("input", { bubbles: true })),
      };
    }

    const wrapper = document.createElement("div");
    wrapper.className = "voice-manual-input";

    const input = document.createElement("textarea");
    input.placeholder = t("records.manualInputPlaceholder");
    input.className = "voice-manual-input-field";
    input.rows = 1;

    let saveTimer = null;
    let saved = false;

    const doSave = async () => {
      if (saved) return;
      const text = input.value.trim();
      if (!text) return;
      saved = true;
      wrapper.remove();
      try {
        await invoke("update_history_text", { id: record.id, text });
        state.history = state.history.map(item =>
          item.id === record.id ? { ...item, text } : item
        );
        renderHistory();
        toast("识别完成");
      } catch (err) {
        toast(`${t("records.recognizeFailed")}${err}`);
      }
    };

    // Auto-save after 1.5s of no new text input
    input.addEventListener("input", () => {
      if (saveTimer) clearTimeout(saveTimer);
      if (input.value.trim()) {
        saveTimer = setTimeout(doSave, 1500);
      }
    });

    // Manual save on Enter (Shift+Enter for newline in textarea)
    input.addEventListener("keydown", async (e) => {
      if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        if (saveTimer) clearTimeout(saveTimer);
        doSave();
      } else if (e.key === "Escape") {
        if (saveTimer) clearTimeout(saveTimer);
        wrapper.remove();
      }
    });

    wrapper.appendChild(input);
    container.appendChild(wrapper);
    return {
      focus: () => input.focus(),
      setValue: value => {
        input.value = value || "";
      },
      scheduleSave: () => input.dispatchEvent(new Event("input", { bubbles: true })),
    };
  }

async function recognizeHistoryAudio(record) {
  if (!record.audio_path || historyAudioRecognizing.has(record.id)) return;
  historyAudioRecognizing.add(record.id);
  renderHistory();
  try {
    const result = await invoke("recognize_history_audio", { id: record.id });
    state.history = state.history.map(item => item.id === record.id ? {
      ...item,
      text: result.text || item.text,
      audio_duration_ms: result.duration_ms || item.audio_duration_ms,
      audio_bytes: result.bytes || item.audio_bytes,
    } : item);
    toast(result.text ? `\u8bc6\u522b\u5b8c\u6210` : "\u672a\u8bc6\u522b\u5230\u6587\u5b57");
  } catch (error) {
    // Extract first meaningful line from error (strip PowerShell boilerplate)
    const errStr = String(error || "");
    const firstLine = errStr.split("\n")[0].trim();
    const msg = firstLine.length > 100 ? firstLine.substring(0, 100) + "..." : firstLine;
    toast(`\u672c\u5730\u8bc6\u522b\u5931\u8d25: ${msg}`);
  } finally {
    historyAudioRecognizing.delete(record.id);
    renderHistory();
  }
}

function getFilteredHistoryItems() {
  let items = state.history;
  const q = state.recordsSearch.toLowerCase();
  if (q) items = items.filter(h => (h.text || "").toLowerCase().includes(q));
  return items;
}

function setRecordsBatchMode(enabled) {
  state.recordsBatchMode = enabled;
  if (!enabled) state.selectedHistoryIds = [];
  renderHistory();
}

function toggleHistorySelection(id) {
  const selected = new Set(state.selectedHistoryIds);
  if (selected.has(id)) selected.delete(id);
  else selected.add(id);
  state.selectedHistoryIds = [...selected];
  renderHistory();
}

function selectAllVisibleHistory() {
  state.selectedHistoryIds = getFilteredHistoryItems().map(item => item.id);
  renderHistory();
}

function updateRecordsBatchToolbar() {
  if (!recordsBatchToolbar || !recordsBatchCount) return;
  recordsBatchToolbar.hidden = !state.recordsBatchMode;
  recordsBatchCount.textContent = `\u5df2\u9009\u4e2d: ${state.selectedHistoryIds.length}`;
}

async function copySelectedHistory() {
  const selectedItems = getFilteredHistoryItems().filter(item => state.selectedHistoryIds.includes(item.id));
  if (!selectedItems.length) {
    toast("\u8bf7\u5148\u9009\u62e9\u8981\u590d\u5236\u7684\u8bb0\u5f55");
    return;
  }

  const content = selectedItems.map(item => {
    const time = item.timestamp || "";
    return `${time}\n${item.text || ""}`;
  }).join("\n\n");

  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(content);
    } else {
      const textarea = document.createElement("textarea");
      textarea.value = content;
      document.body.appendChild(textarea);
      textarea.select();
      document.execCommand("copy");
      textarea.remove();
    }
    toast(`\u5df2\u590d\u5236 ${selectedItems.length} \u6761\u8bb0\u5f55`);
  } catch (e) {
    toast(`\u590d\u5236\u5931\u8d25: ${e}`);
  }
}

async function deleteSelectedHistory() {
  const ids = [...state.selectedHistoryIds];
  if (!ids.length) {
    toast("\u8bf7\u5148\u9009\u62e9\u8981\u5220\u9664\u7684\u8bb0\u5f55");
    return;
  }

  if (!state.isTauri) {
    state.history = state.history.filter(item => !ids.includes(item.id));
    addActivity("\u6279\u91cf\u5220\u9664\u8bb0\u5f55", `\u5df2\u5220\u9664 ${ids.length} \u6761`, "records");
    setRecordsBatchMode(false);
    return;
  }

  try {
    await Promise.all(ids.map(id => invoke("delete_history_item", { id })));
    addActivity("\u6279\u91cf\u5220\u9664\u8bb0\u5f55", `\u5df2\u5220\u9664 ${ids.length} \u6761`, "records");
    await refreshHistory();
    setRecordsBatchMode(false);
    toast(`\u5df2\u5220\u9664 ${ids.length} \u6761\u8bb0\u5f55`);
  } catch (e) {
    toast(`\u6279\u91cf\u5220\u9664\u5931\u8d25: ${e}`);
  }
}

function isCloudConfigured(settings = state.settings) {
  const asr = settings && settings.asr;
  if (!asr || !asr.resource_id) return false;
  if (asr.auth_mode === "new") return Boolean(asr.api_key);
  return Boolean(asr.app_id && asr.access_key);
}

// ── Volcengine ASR 接入版本（新版单 API Key / 旧版 App ID + Access Token）──
function getAsrAuthMode() {
  const active = document.querySelector("#asr-auth-toggle .seg.active");
  return active ? active.dataset.auth : "new";
}
function setAsrAuthMode(mode) {
  const m = mode === "new" ? "new" : "legacy";
  document.querySelectorAll("#asr-auth-toggle .seg").forEach(b => {
    b.classList.toggle("active", b.dataset.auth === m);
  });
  const isNew = m === "new";
  const n = document.getElementById("asr-auth-new");
  const l = document.getElementById("asr-auth-legacy");
  if (n) n.hidden = !isNew;
  if (l) l.hidden = isNew;
}

function isEngineSelectable(engine) {
  if (engine === "cloud") return state.asrConfigured;
  if (engine === "local") return !state.isWindows;
  if (engine === "qwen3_local") return state.qwen3BinaryAvailable &&
    (state.qwen3Models["0.6b"].downloaded || state.qwen3Models["1.7b"].downloaded);
  if (engine === "third_party") return state.thirdPartyConfigured || Boolean(state.settings?.third_party_asr?.shortcut);
  if (engine === "sensevoice") return state.sensevoiceDownloaded;
  return false;
}

function getPreferredEngine() {
  const saved = state.settings && state.settings.asr_engine;
  if (saved === "cloud" && state.asrConfigured) return "cloud";
  // qwen3_local / sensevoice availability loads ASYNC after the first render.
  // While their status is still loading, keep the saved selection rather than
  // falling back to "local" — otherwise renderEngineSelection() clobbers the
  // persisted choice on every startup before the async load confirms it.
  if (saved === "qwen3_local") {
    if (isEngineSelectable("qwen3_local")) return "qwen3_local";
    if (!state.qwen3StatusLoaded) return "qwen3_local";
  }
  if (saved === "third_party" && isEngineSelectable("third_party")) return "third_party";
  if (saved === "sensevoice") {
    if (isEngineSelectable("sensevoice")) return "sensevoice";
    if (!state.sensevoiceStatusLoaded) return "sensevoice";
  }
  if (saved === "local" && state.localAsrAvailable !== false && !state.isWindows) return "local";
  if (state.localAsrAvailable !== false && !state.isWindows) return "local";
  if (isEngineSelectable("qwen3_local")) return "qwen3_local";
  if (isEngineSelectable("sensevoice")) return "sensevoice";
  if (state.asrConfigured) return "cloud";
  if (isEngineSelectable("third_party")) return "third_party";
  return state.isWindows ? "cloud" : "local";
}

function setAsrConfigExpanded(expanded) {
  if (expanded) openEngineConfig("cloud"); else closeEngineConfig();
}

function setQwen3ConfigExpanded(expanded) {
  if (expanded) openEngineConfig("qwen3_local"); else closeEngineConfig();
}

function setThirdPartyConfigExpanded(expanded) {
  if (expanded) openEngineConfig("third_party"); else closeEngineConfig();
}

function setSensevoiceConfigExpanded(expanded) {
  if (expanded) openEngineConfig("sensevoice"); else closeEngineConfig();
}

function isThirdPartyVirtualMicReady(status = state.thirdPartyDriverStatus) {
  if (!status) return false;
  return Boolean(status.supported && status.installed);
}

function isThirdPartyDriverMac(status = state.thirdPartyDriverStatus) {
  return status ? status.platform === "macos" : IS_PREVIEW_MAC;
}

function renderThirdPartyDriverStatus(status = state.thirdPartyDriverStatus) {
  // Keep the compact in-panel banner in sync (shown only when driver missing).
  updateThirdPartyDriverBanner();
  const card = document.getElementById("tp-driver-status");
  const icon = document.getElementById("tp-driver-icon");
  const title = document.getElementById("tp-driver-title");
  const desc = document.getElementById("tp-driver-desc");
  const officialBtn = document.getElementById("tp-driver-open-official");
  const installBtn = document.getElementById("tp-driver-install");
  const uninstallBtn = document.getElementById("tp-driver-uninstall");
  const recheckBtn = document.getElementById("tp-driver-recheck");
  const vmicEl = document.getElementById("tp-use-virtual-mic");
  if (!card || !icon || !title || !desc) return;
  desc.style.display = "";

  const driverName = (status && status.required_driver) || t("speech.tpDriverDefaultName");
  const isMac = isThirdPartyDriverMac(status);

  card.classList.remove("checking", "installed", "missing", "unsupported");
  if (uninstallBtn) uninstallBtn.hidden = true;

  if (state.thirdPartyDriverChecking || !status) {
    card.classList.add("checking");
    icon.textContent = "...";
    title.textContent = t("speech.tpDriverCheckingTitle");
    desc.textContent = isMac
      ? t("speech.tpDriverMacCheckingDesc")
      : t("speech.tpDriverWinCheckingDesc");
    if (officialBtn) officialBtn.hidden = isMac;
    if (installBtn) installBtn.style.display = "none";
    if (recheckBtn) recheckBtn.disabled = state.thirdPartyDriverChecking;
    if (vmicEl) vmicEl.disabled = false;
    return;
  }

  const hasOfficialUrl = status.official_url && status.official_url.length > 0;
  const officialUrl = hasOfficialUrl ? status.official_url : "";
  if (officialBtn) {
    officialBtn.hidden = !hasOfficialUrl;
    officialBtn.dataset.url = officialUrl;
    officialBtn.textContent = isMac ? t("speech.tpDriverOpenOfficialMac") : t("speech.tpDownloadVBCable");
  }
  if (recheckBtn) recheckBtn.disabled = false;

  if (!status.supported) {
    card.classList.add("unsupported");
    icon.textContent = "!";
    title.textContent = t("speech.tpDriverUnsupportedTitle", { name: driverName });
    desc.textContent = status.message || t("speech.tpDriverUnsupportedDesc");
    if (vmicEl) {
      vmicEl.checked = false;
      vmicEl.disabled = true;
      updateThirdPartyToggle(false);
    }
    return;
  }

  if (status.installed) {
    card.classList.add("installed");
    icon.textContent = "✓";
    title.textContent = t("speech.tpDriverInstalledTitle");
    desc.textContent = "";
    desc.style.display = "none";
    if (vmicEl) vmicEl.disabled = false;
    if (officialBtn && !isMac) officialBtn.hidden = true;
    if (installBtn) installBtn.style.display = "none";
    if (uninstallBtn) uninstallBtn.hidden = !isMac;
    return;
  }

  card.classList.add("missing");
  icon.textContent = "!";
  title.textContent = t("speech.tpDriverMissingTitle", { name: driverName });
  if (isMac) {
    desc.textContent = t("speech.tpDriverMacMissingDesc");
    if (installBtn) installBtn.style.display = "";
    if (officialBtn) officialBtn.hidden = true;
  } else {
    desc.textContent = t("speech.tpDriverWinMissingDesc");
    if (installBtn) installBtn.style.display = "none";
  }
  if (vmicEl) vmicEl.disabled = false;
}

// Show a compact banner inside the third-party config panel only when the
// driver is NOT installed. The full status card now lives on the Permissions
// page; here we just nudge the user to go there.
function updateThirdPartyDriverBanner() {
  const banner = document.getElementById("tp-driver-banner");
  const titleEl = document.getElementById("tp-driver-banner-title");
  if (!banner) return;
  const status = state.thirdPartyDriverStatus;
  // Hide while checking or when installed/supported-and-ok.
  if (state.thirdPartyDriverChecking || !status) { banner.hidden = true; return; }
  if (status.supported && status.installed) { banner.hidden = true; return; }
  // Missing or unsupported → show banner with appropriate title.
  banner.hidden = false;
  if (titleEl) {
    titleEl.textContent = status.supported
      ? t("permissions.driverBannerTitle")
      : t("permissions.driverBannerUnsupportedTitle");
  }
}

async function checkThirdPartyDriverStatus({ showToast = false } = {}) {
  if (!state.isTauri) {
    const isMac = IS_PREVIEW_MAC;
    state.thirdPartyDriverStatus = {
      platform: isMac ? "macos" : "windows",
      status: "missing",
      supported: true,
      installed: false,
      official_url: isMac ? "" : VB_CABLE_OFFICIAL_URL,
      required_driver: isMac ? "VoiceMind Mic" : "VB-Audio Virtual Cable",
      message: t("speech.tpDriverPreviewMsg"),
    };
    renderThirdPartyDriverStatus();
    return state.thirdPartyDriverStatus;
  }

  state.thirdPartyDriverChecking = true;
  renderThirdPartyDriverStatus();
  try {
    const status = await invoke("check_third_party_virtual_audio_driver");
    state.thirdPartyDriverStatus = status;
    if (showToast) {
      if (isThirdPartyVirtualMicReady(status)) toast(t("speech.tpDriverReadyToast"));
      else toast(t("speech.tpDriverMissingToast"));
    }
    return status;
  } catch (e) {
    const isMac = IS_PREVIEW_MAC;
    state.thirdPartyDriverStatus = {
      platform: isMac ? "macos" : "windows",
      status: "unsupported",
      supported: false,
      installed: false,
      official_url: isMac ? "" : VB_CABLE_OFFICIAL_URL,
      required_driver: isMac ? "VoiceMind Mic" : "VB-Audio Virtual Cable",
      message: `驱动状态检测失败: ${e}`,
    };
    if (showToast) toast(`驱动状态检测失败: ${e}`);
    return state.thirdPartyDriverStatus;
  } finally {
    state.thirdPartyDriverChecking = false;
    renderThirdPartyDriverStatus();
  }
}

function openEngineConfig(engine) {
  const speechSection = document.getElementById("speech");
  if (!speechSection) return;

  // Hide all config sections first
  document.querySelectorAll(".config-section").forEach(s => s.hidden = true);

  // Show the relevant config section
  const section = document.getElementById(`config-${engine}`);
  if (section) section.hidden = false;

  // Set panel title and status
  const titles = {
    cloud: "Volcengine ASR",
    qwen3_local: "Qwen3-ASR",
    third_party: "第三方语音识别",
    sensevoice: "SenseVoice",
  };
  if (configPanelTitle) configPanelTitle.textContent = titles[engine] || engine;

  // Set status badge
  if (configPanelStatus) {
    configPanelStatus.className = "config-panel-status";
    if (engine === "cloud") {
      configPanelStatus.textContent = state.asrConfigured ? t("speech.configured") : t("speech.notConfigured");
      configPanelStatus.classList.add(state.asrConfigured ? "available" : "warning");
    } else if (engine === "qwen3_local") {
      const selectable = isEngineSelectable("qwen3_local");
      configPanelStatus.textContent = selectable ? t("speech.ready") : t("speech.notReady");
      configPanelStatus.classList.add(selectable ? "available" : "warning");
    } else if (engine === "third_party") {
      configPanelStatus.textContent = state.thirdPartyConfigured ? t("speech.configured") : t("speech.notConfigured");
      configPanelStatus.classList.add(state.thirdPartyConfigured ? "available" : "warning");
    } else if (engine === "sensevoice") {
      const selectable = isEngineSelectable("sensevoice");
      configPanelStatus.textContent = selectable ? t("speech.ready") : t("speech.notReady");
      configPanelStatus.classList.add(selectable ? "available" : "warning");
    }
  }

  // Show backdrop
  if (configPanelBackdrop) configPanelBackdrop.hidden = false;

  // Open panel
  speechSection.classList.add("panel-open");

  // Update state
  state.asrConfigExpanded = engine === "cloud";
  state.qwen3ConfigExpanded = engine === "qwen3_local";
  state.thirdPartyConfigExpanded = engine === "third_party";
  state.sensevoiceConfigExpanded = engine === "sensevoice";

  // Check accessibility permission for macOS when opening third-party config
  if (engine === "third_party") {
    checkAccessibilityPermission();
    checkThirdPartyDriverStatus();
  }
}

function updateEngineHint(message) {
  if (!speechEngineHint) return;
  speechEngineHint.textContent = message || "";
  speechEngineHint.hidden = !message;
}

function updateSpeechEngineActions() {
  const focusEngine = state.pendingEngine || (state.settings && state.settings.asr_engine) || (state.isWindows ? "cloud" : "local");
  let hintText = t("speech.hint");

  if (focusEngine === "cloud") {
    hintText = state.asrConfigured ? t("speech.cloudHintConfigured") : t("speech.cloudHintMissing");
  } else if (focusEngine === "local") {
    hintText = state.localAsrAvailable === false ? t("speech.localHintUnavailable") : "";
  } else if (focusEngine === "qwen3_local") {
    if (!state.qwen3BinaryAvailable) hintText = t("speech.qwenHintBinaryMissing");
    else if (!state.qwen3Models["0.6b"].downloaded && !state.qwen3Models["1.7b"].downloaded) hintText = t("speech.qwenHintModelMissing");
    else hintText = "";
  } else if (focusEngine === "third_party") {
    hintText = state.thirdPartyConfigured ? "" : t("speech.thirdPartyHintMissing");
  } else if (focusEngine === "sensevoice") {
    hintText = state.sensevoiceDownloaded ? "" : t("speech.senseHintModelMissing");
  }

  if (cloudEngineStatus) {
    cloudEngineStatus.textContent = state.asrConfigured ? t("speech.configured") : t("speech.notConfigured");
    cloudEngineStatus.className = state.asrConfigured ? "engine-status available" : "engine-status warning";
    cloudEngineStatus.disabled = false;
    cloudEngineStatus.title = state.asrConfigured ? t("speech.configured") : t("speech.notConfigured");
  }

  if (qwen3EngineStatus) {
    const hasModel = state.qwen3Models["0.6b"].downloaded || state.qwen3Models["1.7b"].downloaded;
    if (!state.qwen3BinaryAvailable) {
      qwen3EngineStatus.textContent = state.qwen3BinaryDownloading ? t("speech.downloading") : t("speech.notInstalled");
      qwen3EngineStatus.className = "engine-status error";
    } else if (hasModel) {
      qwen3EngineStatus.textContent = t("speech.available");
      qwen3EngineStatus.className = "engine-status available";
    } else {
      qwen3EngineStatus.textContent = t("speech.notDownloaded");
      qwen3EngineStatus.className = "engine-status warning";
    }
    qwen3EngineStatus.disabled = false;
    qwen3EngineStatus.title = "Qwen3-ASR";
  }

  if (thirdPartyEngineStatus) {
    thirdPartyEngineStatus.textContent = state.thirdPartyConfigured ? t("speech.configured") : t("speech.notConfigured");
    thirdPartyEngineStatus.className = state.thirdPartyConfigured ? "engine-status available" : "engine-status warning";
    thirdPartyEngineStatus.disabled = false;
    thirdPartyEngineStatus.title = t("speech.thirdParty");
  }

  if (sensevoiceEngineStatus) {
    if (state.sensevoiceDownloaded) {
      sensevoiceEngineStatus.textContent = t("speech.available");
      sensevoiceEngineStatus.className = "engine-status available";
    } else {
      sensevoiceEngineStatus.textContent = t("speech.notDownloaded");
      sensevoiceEngineStatus.className = "engine-status warning";
    }
    sensevoiceEngineStatus.disabled = false;
    sensevoiceEngineStatus.title = t("speech.senseName");
  }

  updateEngineHint(hintText);
}
function renderEngineSelection() {
  const currentEngine = getPreferredEngine();
  if (state.settings) state.settings.asr_engine = currentEngine;

  engineRows.forEach(row => {
    const engine = row.dataset.engine;
    const isSelected = engine === currentEngine;
    row.classList.toggle("selected", isSelected);
    row.classList.toggle("locked",
      (engine === "cloud" && !state.asrConfigured) ||
      (engine === "qwen3_local" && !isEngineSelectable("qwen3_local")) ||
      (engine === "third_party" && !isEngineSelectable("third_party")) ||
      (engine === "sensevoice" && !isEngineSelectable("sensevoice"))
    );
    row.classList.toggle("unavailable",
      (engine === "local" && state.localAsrAvailable === false) ||
      (engine === "qwen3_local" && !state.qwen3BinaryAvailable)
    );
  });

  updateSpeechEngineActions();
}

async function selectAsrEngine(engine, { silent = false } = {}) {
  if (!isEngineSelectable(engine)) return false;

  if (state.settings) state.settings.asr_engine = engine;
  state.pendingEngine = engine;
  renderEngineSelection();

  if (state.isTauri && state.settings) {
    try {
      await invoke("save_settings", { settings: { ...state.settings, asr_engine: engine } });
      if (!silent) {
        const labels = {
          local: "\u5df2\u5207\u6362\u5230\u7cfb\u7edf\u672c\u5730\u8bc6\u522b",
          cloud: "\u5df2\u5207\u6362\u5230 Volcengine ASR",
          qwen3_local: "\u5df2\u5207\u6362\u5230 Qwen3-ASR \u672c\u5730\u8bc6\u522b",
          third_party: "\u5df2\u5207\u6362\u5230\u7b2c\u4e09\u65b9\u8bed\u97f3\u8bc6\u522b",
          sensevoice: "\u5df2\u5207\u6362\u5230 SenseVoice \u672c\u5730\u8bc6\u522b",
        };
        toast(labels[engine] || "\u5df2\u5207\u6362\u5f15\u64ce");
      }
    } catch (e) {
      toast(`\u5207\u6362\u5931\u8d25: ${e}`);
      return false;
    }
  }

  return true;
}

    /* ===== Render ===== */
    function renderStatus() {
      const dot = document.getElementById("side-dot");
      dot.className = "dot";
      if (state.listening) dot.classList.add("listening");
      else if (state.connected) dot.classList.add("connected");
      document.getElementById("side-title").textContent = connLabel();
      const transportTag = state.transport === "ble" ? ` · ${t("status.ble")}` : "";
      const displayName = friendlyDevice(state.deviceName);
      document.getElementById("side-detail").textContent = displayName
        ? `${displayName}${transportTag} ${state.listening ? t("status.sendingVoice") : t("status.connectedSuffix")}`
        : (pairedName() ? t("status.pairedOfflineDetail", { device: pairedName() }) : t("status.waitingIPhone"));

      const connBadge = document.getElementById("home-badge-conn");
      if (connBadge) {
        connBadge.className = "stat-badge";
        if (state.listening) connBadge.classList.add("listening");
        else if (state.connected) connBadge.classList.add("connected");
        else connBadge.classList.add("disconnected");
      }
      const homeConnLabel = document.getElementById("home-conn-label");
      if (homeConnLabel) homeConnLabel.textContent = connLabel();

      document.getElementById("home-summary").textContent = summary();
      document.getElementById("home-status").textContent = connLabel();
      document.getElementById("home-device").textContent = pairedName() || t("home.none");
      document.getElementById("home-network").textContent = state.pairingIp ? `${state.pairingIp}:${state.pairingPort || "-"}` : t("home.loading");

      const statusTone = state.listening ? "listening" : state.connected ? "connected" : "disconnected";
      const serviceTone = state.serviceRunning ? "running" : "stopped";
      const statusCard = document.getElementById("home-status-card");
      if (statusCard) statusCard.className = `mini status-mini ${statusTone}`;
      const serviceCard = document.getElementById("home-service-card");
      if (serviceCard) serviceCard.className = `mini status-mini ${serviceTone}`;
      const serviceStatus = document.getElementById("home-service-status");
      if (serviceStatus) serviceStatus.textContent = state.serviceRunning ? t("home.serviceRunning") : t("home.serviceStopped");
      const signalRadar = document.querySelector(".signal-radar");
      if (signalRadar) signalRadar.className = `signal-radar ${statusTone} ${serviceTone}`;

      const btn = document.getElementById("btn-toggle-service");
      btn.textContent = state.serviceRunning ? t("home.stopService") : t("home.startService");
      btn.classList.toggle("danger", state.serviceRunning);
      btn.classList.toggle("primary", !state.serviceRunning);

      updatePairingCardVisibility();
    }

    // Show/hide the QR pairing card based on connection state. The card is
    // visible by default (to scan & pair); once a device connects it collapses
    // until the user reopens it via the #btn-open-pairing toggle in the status area.
    function updatePairingCardVisibility() {
      const card = document.querySelector(".pairing-card");
      const dashboard = document.querySelector(".home-dashboard");
      const toggleBtn = document.getElementById("btn-open-pairing");
      const showCard = !state.connected || !!state.pairingManuallyOpened;
      if (card) card.classList.toggle("collapsed", !showCard);
      if (dashboard) dashboard.classList.toggle("pairing-collapsed", !showCard);
      if (toggleBtn) {
        toggleBtn.hidden = !state.connected;
        toggleBtn.textContent = state.pairingManuallyOpened
          ? t("home.collapsePairing")
          : t("home.pairNewDevice");
      }
      // Don't keep regenerating pairing codes while the card is hidden.
      if (!showCard && pairingCountdownTimer) stopPairingCountdown();
    }

    function renderRecordsCount() {
      const homeRecordsCount = document.getElementById("home-records-count");
      if (homeRecordsCount) homeRecordsCount.textContent = t("records.total", { count: state.history.length });
      const recordsTotal = document.getElementById("records-total-count");
      if (recordsTotal) recordsTotal.textContent = t("records.total", { count: state.history.length });
    }

    function createItem(title, detail, meta, action, badge) {
      const el = document.createElement("div");
      el.className = "item";
      const main = document.createElement("div");
      main.className = "item-main";
      const titleHtml = badge
        ? `<span class="item-badge">${escHtml(badge)}</span>${escHtml(title)}`
        : escHtml(title);
      main.innerHTML = `<div class="item-title">${titleHtml}</div><div class="item-detail">${escHtml(detail)}</div>`;
      const side = document.createElement("div");
      side.className = "item-meta";
      side.textContent = meta || "";
      if (action) { side.appendChild(document.createElement("br")); side.appendChild(action); }
      el.append(main, side);
      return el;
    }

    function renderList(container, items, emptyText, builder) {
      container.innerHTML = "";
      if (!items.length) { container.innerHTML = `<div class="empty">${escHtml(emptyText)}</div>`; return; }
      items.forEach(x => container.appendChild(builder(x)));
    }

    /* ===== Activity with category/severity ===== */
    function addActivity(title, detail, category, severity) {
      category = category || "info";
      severity = severity || "info";
      const sig = `${category}::${title}::${detail}`;
      if (state.activity[0] && state.activity[0].sig === sig) return;
      state.activity.unshift({
        sig, title, detail, category, severity,
        time: new Date().toLocaleTimeString(getLanguage(), { hour: "2-digit", minute: "2-digit", second: "2-digit" })
      });
      state.activity = state.activity.slice(0, 50);
      renderActivity();
    }

    function renderActivity() {
      let items = state.activity;
      if (state.dataFilter !== "all") {
        items = items.filter(a => a.category === state.dataFilter);
      }
      const q = document.getElementById("data-search").value.toLowerCase();
      if (q) items = items.filter(a => a.title.toLowerCase().includes(q) || a.detail.toLowerCase().includes(q));

      renderList(activityList, items, t("data.empty"), x => {
        const el = createItem(x.title, x.detail, x.time);
        const sev = document.createElement("span");
        sev.className = `sev ${x.severity}`;
        sev.textContent = x.severity === "warning" ? t("data.warning") : x.severity === "error" ? t("data.error") : t("data.info");
        el.querySelector(".item-meta").prepend(sev);
        return el;
      });
      renderDataSummary();
    }

    function renderDataSummary() {
      const all = state.activity;
      document.getElementById("data-total").textContent = t("data.total", { count: all.length });
      document.getElementById("data-voice").textContent = t("data.voiceCount", { count: all.filter(a => a.category === "voice").length });
      document.getElementById("data-pairing").textContent = t("data.pairingCount", { count: all.filter(a => a.category === "pairing" || a.category === "connection").length });
      document.getElementById("data-errors").textContent = t("data.errors", { count: all.filter(a => a.severity === "error").length });
    }

    /* ===== Records with date grouping + search ===== */
    function renderHistory() {
      let items = getFilteredHistoryItems();
      historyList.innerHTML = "";
      updateRecordsBatchToolbar();
      if (!items.length) {
        historyList.innerHTML = `<div class="empty">${escHtml(t("records.noHistory"))}</div>`;
        return;
      }
      const today = new Date().toDateString();
      const yesterday = new Date(Date.now() - 86400000).toDateString();
      const groups = {};
      items.forEach(r => {
        const d = r.timestamp ? new Date(r.timestamp.replace(/-/g, "/")).toDateString() : today;
        const label = d === today ? t("records.today") : d === yesterday ? t("records.yesterday") : d;
        if (!groups[label]) groups[label] = [];
        groups[label].push(r);
      });
      Object.entries(groups).forEach(([label, records]) => {
        const group = document.createElement("div");
        group.className = "date-group";
        group.innerHTML = `<div class="date-label">${escHtml(label)}</div>`;
        const list = document.createElement("div");
        list.className = "list";
        records.forEach(r => {
          const src = r.source || "";
          const badge = src && src !== "asr" ? `<span class="source-badge ios">${escHtml(src)}</span>` : `<span class="source-badge local">Local</span>`;
          const el = document.createElement("div");
          const selected = state.selectedHistoryIds.includes(r.id);
          el.className = `item${state.recordsBatchMode ? " selectable" : ""}${selected ? " selected" : ""}`;
          const time = r.timestamp ? (r.timestamp.split(" ")[1] || r.timestamp) : "";
          if (state.recordsBatchMode) {
            const check = document.createElement("label");
            check.className = "item-check";
            const input = document.createElement("input");
            input.type = "checkbox";
            input.checked = selected;
            input.addEventListener("click", event => event.stopPropagation());
            input.addEventListener("change", () => toggleHistorySelection(r.id));
            check.appendChild(input);
            el.appendChild(check);
            el.addEventListener("click", () => toggleHistorySelection(r.id));
          }
          const main = document.createElement("div");
          main.className = "item-main";
          if (r.audio_path) {
            const durationMs = getAudioDurationMs(r);
            const audioSize = formatAudioBytes(r.audio_bytes);
            const durationLabel = formatAudioDuration(durationMs);
            const isPlaying = historyAudioElements.get(r.id) && !historyAudioElements.get(r.id).paused;
            const isRecognizing = historyAudioRecognizing.has(r.id);
            const voiceRecord = document.createElement("div");
            voiceRecord.className = "voice-record";

            const header = document.createElement("div");
            header.className = "voice-record-header";
            header.innerHTML = `${badge}<span class="voice-time">${escHtml(time)}</span>`;
            voiceRecord.appendChild(header);

            const row = document.createElement("div");
            row.className = "voice-message-row";
            const playButton = document.createElement("button");
            playButton.type = "button";
            playButton.className = `voice-bubble${isPlaying ? " playing" : ""}`;
            playButton.innerHTML = `<span class="voice-play-icon">${isPlaying ? "&#10074;&#10074;" : "&#9654;"}</span><span class="voice-wave">)))</span><span class="voice-duration">${escHtml(durationLabel)}</span>`;
            playButton.addEventListener("click", event => {
              event.stopPropagation();
              playHistoryAudio(r).catch(error => toast(`\u64ad\u653e\u5931\u8d25: ${error}`));
            });
            row.appendChild(playButton);

            const actionGroup = document.createElement("div");
            actionGroup.className = "voice-actions";

            const recognizeButton = document.createElement("button");
            recognizeButton.type = "button";
            recognizeButton.className = "voice-open";
            recognizeButton.disabled = isRecognizing;
            recognizeButton.textContent = isRecognizing ? t("records.recognizing") : getSystemSpeechLabel();
            recognizeButton.addEventListener("click", event => {
              event.stopPropagation();
              // Re-recognition always uses built-in ASR to process the saved
              // audio file directly. Third-party engines (like 豆包) are
              // designed for live recording and don't reliably read from the
              // virtual microphone, so re-routing saved audio through the
              // virtual mic produces poor results.
              recognizeHistoryAudio(r);
            });
            actionGroup.appendChild(recognizeButton);

            const openAudio = document.createElement("button");
            openAudio.className = "voice-open";
            openAudio.type = "button";
            openAudio.textContent = t("records.openFolder");
            openAudio.addEventListener("click", event => {
              event.stopPropagation();
              invoke("open_file_location", { path: r.audio_path }).catch(error => toast(`\u6253\u5f00\u5931\u8d25: ${error}`));
            });
            actionGroup.appendChild(openAudio);
            row.appendChild(actionGroup);
            voiceRecord.appendChild(row);

            if (!isOriginalAudioPlaceholder(r.text)) {
              const transcript = document.createElement("div");
              transcript.className = "voice-text";
              transcript.textContent = r.text;
              voiceRecord.appendChild(transcript);
            }

            const metaInfo = [audioSize, durationMs ? t("records.duration", { duration: durationLabel }) : "", r.audio_sample_rate ? `${r.audio_sample_rate}Hz` : "", r.audio_channels ? `${r.audio_channels}ch` : ""].filter(Boolean).join(" \u00b7 ");
            if (metaInfo) {
              const audioMeta = document.createElement("div");
              audioMeta.className = "voice-audio-meta";
              audioMeta.textContent = metaInfo;
              voiceRecord.appendChild(audioMeta);
            }
            main.appendChild(voiceRecord);
          } else {
            main.innerHTML = `<div class="item-title">${badge} ${escHtml(r.text || t("records.emptyContent"))}</div>`;
          }
          const meta = document.createElement("div");
          meta.className = "item-meta";
          meta.textContent = r.audio_path ? "" : time;
          el.append(main, meta);
          list.appendChild(el);
        });
        group.appendChild(list);
        historyList.appendChild(group);
      });
      renderRecordsCount();
    }

    /* ===== Devices ===== */
    function renderDevices() {
      renderList(devicesList, state.devices, t("device.empty"), d => {
        const btn = document.createElement("button");
        btn.className = "btn secondary";
        btn.type = "button";
        btn.textContent = t("device.remove");
        btn.addEventListener("click", async () => {
          try {
            await invoke("remove_paired_device", { id: d.id });
            addActivity("\u8bbe\u5907\u5df2\u79fb\u9664", d.name, "pairing");
            await refreshDevices();
          } catch (e) { toast(`\u79fb\u9664\u8bbe\u5907\u5931\u8d25: ${e}`); }
        });
        const badge = d.transport === "ble" ? t("device.transport.ble") : (d.transport === "wifi" ? t("device.transport.wifi") : null);
        return createItem(d.name || t("device.unnamed"), d.last_seen ? t("device.lastSeen", { time: d.last_seen }) : t("device.id", { id: d.id }), "", btn, badge);
      });
    }

    /* ===== Tauri async ===== */

    /* ===== Pairing code countdown + auto-refresh =====
       The pairing code expires after `expires_in` seconds (returned by the
       backend). We run a 1s tick that renders the remaining time and, on
       expiry, silently regenerates a fresh code + QR. */
    let pairingCountdownTimer = null;
    let pairingExpiresAt = 0;          // epoch ms when current code expires
    let pairingAutoRefreshing = false; // reentrancy guard for auto-refresh

    function fmtCountdown(totalSecs) {
      if (totalSecs < 0) totalSecs = 0;
      const m = Math.floor(totalSecs / 60);
      const s = totalSecs % 60;
      return `${m}:${String(s).padStart(2, "0")}`;
    }

    function renderPairingCountdown() {
      const el = document.getElementById("pairing-countdown");
      if (!el) return;
      const remaining = Math.round((pairingExpiresAt - Date.now()) / 1000);
      if (remaining > 0) {
        el.textContent = t("home.pairingCountdown", { time: fmtCountdown(remaining) });
        el.classList.toggle("urgent", remaining <= 10);
        el.hidden = false;
      } else {
        el.hidden = true;
        el.classList.remove("urgent");
      }
    }

    function stopPairingCountdown() {
      if (pairingCountdownTimer) {
        clearInterval(pairingCountdownTimer);
        pairingCountdownTimer = null;
      }
      const el = document.getElementById("pairing-countdown");
      if (el) el.hidden = true;
    }

    function startPairingCountdown(expiresInSecs) {
      stopPairingCountdown();
      pairingExpiresAt = Date.now() + Math.max(1, expiresInSecs) * 1000;
      renderPairingCountdown();
      pairingCountdownTimer = setInterval(() => {
        const remaining = Math.round((pairingExpiresAt - Date.now()) / 1000);
        if (remaining > 0) {
          renderPairingCountdown();
        } else {
          stopPairingCountdown();
          autoRefreshPairing();
        }
      }, 1000);
    }

    async function autoRefreshPairing() {
      if (pairingAutoRefreshing) return;
      pairingAutoRefreshing = true;
      try {
        await refreshPairing();
      } catch (e) {
        console.error("autoRefreshPairing", e);
      } finally {
        pairingAutoRefreshing = false;
      }
      // If refresh did not restart the countdown (lockout / error), retry
      // shortly so the displayed code never stays stuck on an expired one.
      if (!pairingCountdownTimer) {
        setTimeout(autoRefreshPairing, 10000);
      }
    }

    async function refreshConnection() {
      if (!state.isTauri) return;
      try {
        const s = await invoke("get_connection_status");
        const next = Boolean(s && s.connected);
        const nextName = s && s.name ? s.name : null;
        const changed = state.connected !== next || state.deviceName !== nextName;
        state.connected = next;
        state.deviceName = nextName;
        state.deviceId = s && s.device_id ? s.device_id : null;
        state.transport = (s && s.transport) || null;
        // Self-heal stuck "正在发送语音": if the backend reports we're no longer
        // listening but our local state still says we are (a listening-stopped
        // event was missed — easy on BLE when an audioEnd frame is lost), clear
        // it. One-directional (true → false) only: never override a real
        // listening-started event from the event listener.
        if (state.listening && s && typeof s.listening === "boolean" && !s.listening) {
          state.listening = false;
        }
        if (changed) {
          addActivity(next ? "\u8fde\u63a5\u5df2\u5efa\u7acb" : "\u8bbe\u5907\u5df2\u65ad\u5f00", next ? `${nextName || "iPhone"} \u5df2\u8fde\u63a5` : "\u8bbe\u5907\u65ad\u5f00", "connection");
          if (next) {
            // Connected: the QR card has served its purpose, so collapse it and
            // stop regenerating codes. Reopen via the status-area toggle.
            state.pairingManuallyOpened = false;
            stopPairingCountdown();
          } else {
            // Disconnected: bring the QR card back with a fresh code.
            refreshPairing();
          }
        }
        renderStatus();
      } catch (e) { console.error("refreshConnection error:", e); }
    }

    async function refreshPairing() {
      if (!state.isTauri) return;
      try {
        const r = await invoke("start_pairing");
        if (!r || !r.success) { stopPairingCountdown(); toast(r && r.message ? r.message : "\u751f\u6210\u914d\u5bf9\u7801\u5931\u8d25"); return; }
        state.pairingCode = r.pairing_code || "";
        state.pairingIp = r.ip || null;
        state.pairingPort = r.port || null;
        document.getElementById("pairing-code").textContent = state.pairingCode || "------";
        document.getElementById("pairing-meta").textContent = `IP: ${state.pairingIp || "\u672a\u77e5"}  \u7aef\u53e3: ${state.pairingPort || "-"}`;
        const qr = document.getElementById("qr-box");
        qr.innerHTML = "";
        if (r.qr_content) {
          const img = document.createElement("img");
          img.src = r.qr_content;
          img.alt = "Pairing QR";
          qr.appendChild(img);
        } else {
          qr.innerHTML = `<div class="empty">&#x4e8c;&#x7ef4;&#x7801;&#x5c1a;&#x672a;&#x751f;&#x6210;</div>`;
        }
        addActivity("\u914d\u5bf9\u7801\u5df2\u5237\u65b0", `\u9a8c\u8bc1\u7801: ${state.pairingCode}`, "pairing");
        startPairingCountdown(r.expires_in || 120);
        renderStatus();
      } catch (e) { stopPairingCountdown(); console.error("refreshPairing", e); toast(`\u751f\u6210\u914d\u5bf9\u7801\u5931\u8d25: ${e}`); }
    }

    async function refreshDevices() {
      if (!state.isTauri) return;
      try {
        const ds = await invoke("get_paired_devices");
        state.devices = Array.isArray(ds) ? ds : [];
        renderDevices();
        renderStatus();
      } catch (e) { console.error("refreshDevices", e); }
    }

    async function refreshHistory() {
      if (!state.isTauri) return;
      try {
        const h = await invoke("get_history");
        state.history = Array.isArray(h) ? h : [];
        renderHistory();
      } catch (e) { console.error("refreshHistory error:", e); }
    }

    async function loadSettings() {
      if (!state.isTauri) return;
      try {
        const s = await invoke("get_settings");
        state.settings = s || null;
        if (!s) return;
        const inj = (s.injection_method || "keyboard");
        document.querySelectorAll(`input[name="injection"]`).forEach(r => r.checked = r.value === inj);
        setLanguage(s.language || getLanguage());
        applyI18n();
        document.getElementById("setting-port").value = s.server_port || 8765;
        if (s.asr) {
          document.getElementById("setting-asr-appid").value = s.asr.app_id || "";
          document.getElementById("setting-asr-accesskey").value = s.asr.access_key || "";
          const apikeyEl = document.getElementById("setting-asr-apikey");
          if (apikeyEl) apikeyEl.value = s.asr.api_key || "";
          // 接入版本：显式 auth_mode，或凭据推断（有 api_key 无 app_id → 新版）。
          const isNew = s.asr.auth_mode === "new"
            || (!s.asr.auth_mode && s.asr.api_key && !s.asr.app_id);
          setAsrAuthMode(isNew ? "new" : "legacy");
          const resourceIdEl = document.getElementById("setting-asr-resourceid");
          // Default to 豆包 2.0 小时版 (新版). Migrate away from legacy BigModel 1.0.
          const savedRid = s.asr.resource_id || "";
          const rid = (savedRid && savedRid !== "volc.bigasr.sauc.duration")
            ? savedRid
            : "volc.seedasr.sauc.duration";
          if (rid && !resourceIdEl.querySelector(`option[value="${rid}"]`)) {
            const opt = document.createElement("option");
            opt.value = rid;
            opt.textContent = rid;
            resourceIdEl.prepend(opt);
          }
          resourceIdEl.value = rid;
          document.getElementById("setting-asr-language").value = s.asr.asr_language || "zh-CN";
        }
        const rd = s.history_retention_days || 30;
        document.querySelectorAll("#retention-picker .seg").forEach(seg => seg.classList.toggle("active", parseInt(seg.dataset.days) === rd));
        state.asrConfigured = isCloudConfigured(s);
        state.thirdPartyConfigured = Boolean(s.third_party_asr && s.third_party_asr.shortcut);
        if (s.third_party_asr) {
          updateThirdPartyToggle(s.third_party_asr.use_virtual_mic !== false);
        }
        const cloudEl = document.getElementById("engine-status-cloud");
        if (state.asrConfigured) { cloudEl.textContent = t("speech.configured"); cloudEl.className = "engine-status available"; }
        else { cloudEl.textContent = t("speech.notConfigured"); cloudEl.className = "engine-status warning"; }
        if (state.isWindows) {
          // Local (System.Speech) engine removed on Windows — card is hidden via CSS.
          state.localAsrAvailable = false;
        } else {
          try {
            const localOk = await invoke("check_local_asr");
            state.localAsrAvailable = Boolean(localOk);
            const localEl = document.getElementById("engine-status-local");
            if (localOk) { localEl.textContent = t("speech.available"); localEl.className = "engine-status available"; }
            else { localEl.textContent = t("speech.unavailable"); localEl.className = "engine-status error"; }
          } catch(e) {}
        }
        state.pendingEngine = s.asr_engine || (state.isWindows ? "cloud" : "local");
        renderEngineSelection();
        // Load third-party ASR settings
        await loadThirdPartySettings();
        // Skip auto-select for engines whose download status loads async later
        // (qwen3_local via loadQwen3Status, sensevoice via loadSensevoiceStatus).
        // Only auto-select if no engine saved or saved engine is definitely
        // unavailable (not just not loaded yet) — otherwise the saved selection
        // is silently reverted on every restart while status is still loading.
        const savedEngineAtBoot = s.asr_engine;
        const isAsyncLoadingEngine =
          (savedEngineAtBoot === "qwen3_local" && !state.qwen3StatusLoaded) ||
          (savedEngineAtBoot === "sensevoice" && !state.sensevoiceStatusLoaded);
        const savedEngineDefinitelyUnavailable =
          !savedEngineAtBoot ||
          (savedEngineAtBoot === "local" && state.isWindows) ||
          (!isEngineSelectable(savedEngineAtBoot) &&
            !isAsyncLoadingEngine &&
            savedEngineAtBoot !== "qwen3_local" &&
            savedEngineAtBoot !== "sensevoice");
        if (savedEngineDefinitelyUnavailable) {
          const switched = await selectAsrEngine(getPreferredEngine(), { silent: true });
          // selectAsrEngine refuses to persist a non-selectable engine. On
          // Windows the saved "local" engine is permanently disabled, so if no
          // engine is selectable yet (models still loading / cloud not
          // configured) we still must correct the persisted value — otherwise
          // history re-recognition on the backend keeps reading the dead
          // "local" selection. Fall back to the platform default (sensevoice).
          if (!switched && savedEngineAtBoot === "local" && state.isWindows) {
            const corrected = "sensevoice";
            try {
              await invoke("save_settings", { settings: { ...state.settings, asr_engine: corrected } });
              if (state.settings) state.settings.asr_engine = corrected;
              state.pendingEngine = corrected;
              renderEngineSelection();
              console.info("Corrected dead 'local' engine to 'sensevoice' on Windows");
            } catch (e) {
              console.warn("Failed to correct dead local engine:", e);
            }
          }
        }
        if (s.theme) applyTheme(s.theme);
        if (s.accent) applyAccent(s.accent);
        // Load data directory
        try {
          const currentDataDir = await invoke("get_data_dir");
          document.getElementById("setting-data-dir").value = currentDataDir;
        } catch (e) { console.error("load data dir:", e); }
        // Load Qwen3 status
        await loadQwen3Status();
        try {
          const onnxDownloaded = await invoke("check_qwen3_onnx_model", { modelSize: "0.6b" });
          if (state.qwen3Models["0.6b"] && !state.qwen3Models["0.6b"].downloaded && onnxDownloaded) {
            state.qwen3Models["0.6b"].downloaded = true;
          }
        } catch (e) { /* ONNX not available yet */ }
        // Load SenseVoice status
        await loadSensevoiceStatus();
        // Load global recording hotkey settings
        try { loadHotkeySettings(s); } catch (e) { console.error("loadHotkeySettings", e); }
      } catch (e) { console.error("loadSettings", e); }
    }

    function updateHotkeyEnabledToggle(checked) {
      const el = document.getElementById("hotkey-enabled");
      if (el) el.checked = checked;
    }

    async function loadHotkeySettings(s) {
      const hkInput = document.getElementById("gk-shortcut");
      const hkMode = document.getElementById("gk-shortcut-mode");
      const hkEnabled = document.getElementById("hotkey-enabled");
      const hkDevice = document.getElementById("gk-input-device");
      if (hkInput) hkInput.value = s.local_mic_hotkey || "";
      if (hkMode) hkMode.value = (s.local_mic_hotkey_mode === "toggle") ? "toggle" : "ptt";
      const enabled = s.local_mic_enabled !== false;
      if (hkEnabled) hkEnabled.checked = enabled;
      updateHotkeyEnabledToggle(enabled);
      // Populate input device dropdown
      if (hkDevice) {
        try {
          const devices = await invoke("list_audio_input_devices");
          const current = s.local_mic_device || "";
          hkDevice.innerHTML = "";
          const defOpt = document.createElement("option");
          defOpt.value = "";
          defOpt.textContent = t("hotkey.defaultDevice");
          hkDevice.appendChild(defOpt);
          (devices || []).forEach(name => {
            const opt = document.createElement("option");
            // The "(default)" suffix from the backend marks the default device.
            const clean = name.replace(/\s*\(default\)\s*$/i, "").trim();
            opt.value = clean;
            opt.textContent = name;
            if (clean && current && clean.toLowerCase() === current.toLowerCase()) opt.selected = true;
            hkDevice.appendChild(opt);
          });
        } catch (e) { console.error("list_audio_input_devices", e); }
      }
    }

    async function startLocalRecognition() {
      if (!state.isTauri || state.localMicActive) return;
      // The third-party engine relies on an external app's own mic capture via
      // the virtual mic; it cannot be driven by the local-mic hotkey.
      const engine = getPreferredEngine();
      if (engine === "third_party") {
        toast(t("hotkey.thirdPartyNotSupported"));
        return;
      }
      // Serialize start/stop so a fast release can't run before start completes.
      const run = (async () => {
        // Set the flag eagerly so a fast release (PTT tap) doesn't skip stop.
        // Reset on error below.
        state.localMicActive = true;
        try {
          await invoke("start_local_recognition");
          state.localMicToggleArmed = true;
        } catch (e) {
          state.localMicActive = false;
          console.error("start_local_recognition", e);
          toast(`${t("hotkey.startFailed")}: ${typeof e === "string" ? e : (e.message || String(e))}`);
        }
      })();
      state.localMicOp = run;
      await run;
    }

    async function stopLocalRecognition() {
      if (!state.isTauri) return;
      // Wait for any in-flight start to finish first, so we stop a session that
      // actually exists (avoids a stuck session on a fast PTT tap).
      if (state.localMicOp) { try { await state.localMicOp; } catch (_) {} }
      if (!state.localMicActive) return;
      const run = (async () => {
        try {
          await invoke("stop_local_recognition");
        } catch (e) {
          console.error("stop_local_recognition", e);
        } finally {
          state.localMicActive = false;
        }
      })();
      state.localMicOp = run;
      await run;
    }

    async function saveSettings() {
      if (!state.isTauri) return;
      const inj = document.querySelector('input[name="injection"]:checked').value;
      const lang = document.querySelector("#lang-picker .seg.active").dataset.val;
      const next = {
        ...(state.settings || {}),
        language: lang,
        injection_method: inj,
        server_port: Number(document.getElementById("setting-port").value || 8765),
        hotkey: state.settings && state.settings.hotkey || "",
        bonjour: state.settings && state.settings.bonjour || { enabled: true },
        theme: localStorage.getItem("voicemind_theme") || "light",
        accent: localStorage.getItem("voicemind_accent") || "amber",
        data_dir: state.settings && state.settings.data_dir || undefined,
        asr: {
          provider: state.settings && state.settings.asr ? state.settings.asr.provider || "" : "",
          app_id: state.settings && state.settings.asr ? state.settings.asr.app_id || "" : "",
          access_key: state.settings && state.settings.asr ? state.settings.asr.access_key || "" : "",
          access_key_secret: state.settings && state.settings.asr ? state.settings.asr.access_key_secret || "" : "",
          resource_id: state.settings && state.settings.asr ? state.settings.asr.resource_id || "" : "",
          asr_language: document.getElementById("setting-asr-language").value
        }
      };
      try {
        await invoke("save_settings", { settings: next });
        state.settings = next;
        addActivity("\u8bbe\u7f6e\u5df2\u4fdd\u5b58", "\u914d\u7f6e\u5df2\u5199\u5165", "settings");
        toast("\u8bbe\u7f6e\u5df2\u4fdd\u5b58");
      } catch (e) { toast(`\u4fdd\u5b58\u5931\u8d25: ${e}`); }
    }

    async function saveASR() {
      if (!state.isTauri) return;
      const authMode = getAsrAuthMode();
      const config = {
        provider: "volcengine",
        app_id: document.getElementById("setting-asr-appid").value.trim(),
        access_key: document.getElementById("setting-asr-accesskey").value.trim(),
        access_key_secret: "",
        resource_id: document.getElementById("setting-asr-resourceid").value,
        asr_language: document.getElementById("setting-asr-language").value,
        auth_mode: authMode,
        api_key: (document.getElementById("setting-asr-apikey").value || "").trim()
      };
      // 新版只需 API Key + 模型；旧版需 App ID + Access Token。
      if (authMode === "new") {
        if (!config.api_key) { toast("请填写新版控制台的 API Key"); return; }
      } else if (!config.app_id || !config.access_key) {
        toast("请填写 App ID 与 Access Token");
        return;
      }
      try {
        await invoke("save_asr_config", { config });
        addActivity("ASR \u914d\u7f6e\u5df2\u4fdd\u5b58", `\u8bed\u8a00: ${config.asr_language}`, "settings");
        state.pendingEngine = "cloud";
        toast("ASR \u914d\u7f6e\u5df2\u4fdd\u5b58");
        await loadSettings();
        await selectAsrEngine("cloud", { silent: true });
        toast("ASR \u914d\u7f6e\u5df2\u4fdd\u5b58\uff0c\u5df2\u5207\u6362\u5230 Volcengine ASR");
        closeEngineConfig();
      } catch (e) { toast(`ASR \u4fdd\u5b58\u5931\u8d25: ${e}`); }
    }

    /* ===== Qwen3 ASR ===== */
    // Accessibility permission check for macOS
    function renderPermissionStatus(status) {
      state.accessibilityStatus = status;
      const box = document.getElementById("permission-status");
      const icon = document.getElementById("permission-icon");
      const label = document.getElementById("permission-label");
      const description = document.getElementById("permission-description");
      if (!box || !icon || !label || !description) return;

      const normalized = status === "granted" || status === "authorized" ? "granted"
        : status === "denied" ? "denied"
        : status === "preview" ? "preview"
        : status === "unsupported" ? "unsupported"
        : "checking";

      box.classList.remove("granted", "denied", "checking");
      if (normalized === "granted" || normalized === "preview" || normalized === "unsupported") {
        box.classList.add("granted");
        icon.textContent = "\u2713";
        label.textContent = normalized === "preview" ? t("permissions.previewAuthorized") : t("permissions.authorized");
        description.textContent = normalized === "preview"
          ? t("permissions.previewDescription")
          : normalized === "unsupported"
            ? t("permissions.unsupportedDescription")
            : t("permissions.authorizedDescription");
        return;
      }

      if (normalized === "denied") {
        box.classList.add("denied");
        icon.textContent = "!";
        label.textContent = t("permissions.denied");
        description.textContent = t("permissions.deniedDescription");
        return;
      }

      box.classList.add("checking");
      icon.textContent = "...";
      label.textContent = t("permissions.checking");
      description.textContent = t("permissions.checkingDescription");
    }

    function isMacPlatform() {
      try {
        const platform = navigator.platform || "";
        return platform.indexOf("Mac") !== -1 || platform.indexOf("macOS") !== -1;
      } catch (_) {
        return false;
      }
    }

    function renderPermissionAppPaths(paths = {}) {
      const bundleEl = document.getElementById("permission-app-bundle-path");
      const exeEl = document.getElementById("permission-app-exe-path");
      if (!bundleEl || !exeEl) return;

      bundleEl.textContent = paths.bundle_path || t("permissions.pathUnavailable");
      exeEl.textContent = paths.exe_path || t("permissions.pathUnavailable");
    }

    async function loadPermissionAppPaths() {
      if (!state.isTauri) {
        renderPermissionAppPaths({});
        return;
      }

      try {
        const paths = await invoke("get_app_debug_paths");
        state.appDebugPaths = paths;
        renderPermissionAppPaths(paths);
      } catch (e) {
        console.error("Failed to load app debug paths:", e);
        renderPermissionAppPaths({});
      }
    }

    async function checkAccessibilityPermission({ showToast = false } = {}) {
      await loadPermissionAppPaths();

      if (!state.isTauri) {
        renderPermissionStatus("preview");
        if (showToast) toast(t("permissions.previewAuthorized"));
        return "preview";
      }

      if (!isMacPlatform()) {
        renderPermissionStatus("unsupported");
        return "unsupported";
      }

      renderPermissionStatus("checking");

      try {
        const status = await invoke("get_accessibility_status");
        const normalized = status === "granted" || status === "authorized" ? "granted"
          : status === "denied" ? "denied"
          : "checking";
        renderPermissionStatus(normalized);

        const banner = document.getElementById("accessibility-banner");
        const btn = document.getElementById("open-accessibility-btn");

        if (banner && normalized === "denied") {
          banner.hidden = false;
          banner.classList.remove("granted");
        } else if (banner) {
          banner.hidden = true;
        }

        if (btn && !btn._listenerAdded) {
          btn.addEventListener("click", async () => {
            try {
              await invoke("open_accessibility_settings");
            } catch (_) {}
            toast("请在系统设置中授权后重启语麦");
          });
          btn._listenerAdded = true;
        }
        if (showToast) toast(`${t("permissions.title")}: ${normalized === "granted" ? t("permissions.authorized") : t("permissions.denied")}`);
        return normalized;
      } catch (e) {
        console.error("Failed to check accessibility:", e);
        if (showToast) toast(`\u68c0\u67e5\u5931\u8d25: ${e}`);
        return "unknown";
      }
    }

    async function loadThirdPartySettings() {
      if (!state.isTauri) return;
      try {
        const result = await invoke("get_third_party_profiles");
        state.thirdPartyProfiles = result.profiles || [];
        state.thirdPartyActiveProfileId = result.active_id || '';
        renderThirdPartyProfileTabs();
        fillThirdPartyForm();
        await checkThirdPartyDriverStatus();
        state.thirdPartyConfigured = state.thirdPartyProfiles.length > 0;
        renderEngineSelection();
      } catch (e) {
        console.error("loadThirdPartySettings", e);
      }
    }

    function renderThirdPartyProfileTabs() {
      const container = document.getElementById("tp-profile-tabs");
      if (!container) return;
      container.innerHTML = "";
      state.thirdPartyProfiles.forEach(profile => {
        const tab = document.createElement("button");
        tab.type = "button";
        tab.className = "profile-tab" + (profile.id === state.thirdPartyActiveProfileId ? " active" : "");
        tab.dataset.profileId = profile.id;
        tab.textContent = profile.name;
        if (profile.builtin) {
          const lock = document.createElement("span");
          lock.className = "profile-tab-lock";
          lock.textContent = " \u{1f512}";
          tab.appendChild(lock);
        }
        tab.addEventListener("click", () => switchThirdPartyProfile(profile.id));
        container.appendChild(tab);
      });
      // Add button — toggles inline input
      const addBtn = document.createElement("button");
      addBtn.type = "button";
      addBtn.className = "profile-tab profile-tab-add";
      addBtn.textContent = "+";
      addBtn.addEventListener("click", showAddProfileInput);
      container.appendChild(addBtn);
      // Update delete button visibility
      updateDeleteButtonVisibility();
    }

    function updateDeleteButtonVisibility() {
      const btn = document.getElementById("tp-delete-profile");
      if (!btn) return;
      const active = state.thirdPartyProfiles.find(p => p.id === state.thirdPartyActiveProfileId);
      btn.style.display = (active && !active.builtin) ? "" : "none";
    }

    function fillThirdPartyForm() {
      const profile = state.thirdPartyProfiles.find(p => p.id === state.thirdPartyActiveProfileId);
      if (!profile) return;
      const shortcutEl = document.getElementById("tp-shortcut");
      const delayEl = document.getElementById("tp-pre-delay");
      const delayValueEl = document.getElementById("tp-pre-delay-value");
      const modeEl = document.getElementById("tp-shortcut-mode");
      const vmicEl = document.getElementById("tp-use-virtual-mic");
      if (shortcutEl) shortcutEl.value = profile.shortcut || "";
      if (delayEl) delayEl.value = String(profile.pre_delay_ms ?? 100);
      if (delayValueEl) delayValueEl.textContent = `${profile.pre_delay_ms ?? 100} ms`;
      if (modeEl) modeEl.value = profile.shortcut_mode || "hold";
      if (vmicEl) vmicEl.checked = profile.use_virtual_mic !== false;
      updateThirdPartyToggle(profile.use_virtual_mic !== false);
    }

    async function switchThirdPartyProfile(id) {
      try {
        await invoke("set_active_third_party_profile", { id });
        state.thirdPartyActiveProfileId = id;
        renderThirdPartyProfileTabs();
        fillThirdPartyForm();
      } catch (e) {
        console.error("switchThirdPartyProfile", e);
      }
    }

    function showAddProfileInput() {
      const modal = document.getElementById("add-profile-modal");
      const nameInput = document.getElementById("add-profile-name");
      if (!modal || !nameInput) return;
      nameInput.value = "";
      modal.hidden = false;
      nameInput.focus();
    }

    function hideAddProfileModal() {
      const modal = document.getElementById("add-profile-modal");
      if (modal) modal.hidden = true;
    }

    async function confirmAddProfile() {
      const nameInput = document.getElementById("add-profile-name");
      const name = nameInput ? nameInput.value.trim() : "";
      if (!name) return;
      hideAddProfileModal();
      const id = "custom-" + Date.now();
      const profile = { id, name, shortcut: "", shortcut_mode: "hold", pre_delay_ms: 100, use_virtual_mic: true, builtin: false };
      try {
        await invoke("save_third_party_profile", { profile });
        await invoke("set_active_third_party_profile", { id });
        state.thirdPartyProfiles.push(profile);
        state.thirdPartyActiveProfileId = id;
        renderThirdPartyProfileTabs();
        fillThirdPartyForm();
      } catch (e) {
        console.error("addThirdPartyProfile", e);
      }
    }

    async function deleteThirdPartyProfileById() {
      const id = state.thirdPartyActiveProfileId;
      const profile = state.thirdPartyProfiles.find(p => p.id === id);
      if (!profile || profile.builtin) return;
      const deleteBtn = document.getElementById("tp-delete-profile");
      if (!deleteBtn || deleteBtn.dataset.confirming === "true") return;
      const originalHTML = deleteBtn.innerHTML;
      deleteBtn.dataset.confirming = "true";
      const yesText = (typeof i18n !== "undefined" && i18n.t) ? (i18n.t("confirm") || "\u{786e}\u{5b9a}") : "\u{786e}\u{5b9a}";
      const noText = (typeof i18n !== "undefined" && i18n.t) ? (i18n.t("cancel") || "\u{53d6}\u{6d88}") : "\u{53d6}\u{6d88}";
      deleteBtn.innerHTML = `<span class="del-confirm-label">\u{786e}\u{5b9a}\u{5220}\u{9664}\u{ff1f}</span><span class="del-confirm-yes">${yesText}</span><span class="del-confirm-no">${noText}</span>`;
      const reset = () => { deleteBtn.innerHTML = originalHTML; deleteBtn.dataset.confirming = "false"; };
      deleteBtn.querySelector(".del-confirm-yes").addEventListener("click", async (e) => {
        e.stopPropagation();
        reset();
        try {
          await invoke("delete_third_party_profile", { id });
          state.thirdPartyProfiles = state.thirdPartyProfiles.filter(p => p.id !== id);
          state.thirdPartyActiveProfileId = state.thirdPartyProfiles[0]?.id || "";
          renderThirdPartyProfileTabs();
          fillThirdPartyForm();
        } catch (err) {
          console.error("deleteThirdPartyProfile", err);
        }
      });
      deleteBtn.querySelector(".del-confirm-no").addEventListener("click", (e) => { e.stopPropagation(); reset(); });
    }

    function updateThirdPartyToggle(checked) {
      const track = document.getElementById("tp-toggle-track");
      const thumb = document.getElementById("tp-toggle-thumb");
      if (track) track.style.background = checked ? "var(--accent)" : "#555";
      if (thumb) { thumb.style.left = checked ? "" : "2px"; thumb.style.right = checked ? "2px" : ""; }
    }

    async function loadQwen3Status() {
      if (!state.isTauri) return;
      try {
        const result = await invoke("check_qwen3_asr");
        state.qwen3BinaryAvailable = result.binary_available;
        if (result.models) {
          result.models.forEach(m => {
            state.qwen3Models[m.size] = { downloaded: m.downloaded };
          });
        }
        state.qwen3StatusLoaded = true;
        renderQwen3ModelCards();
        renderEngineSelection();
        // Re-evaluate engine selection now that qwen3 status is known
        const saved = state.settings && state.settings.asr_engine;
        if (saved && !isEngineSelectable(saved)) {
          await selectAsrEngine(getPreferredEngine(), { silent: true });
        }
      } catch (e) {
        console.error("loadQwen3Status error:", e);
      }
    }

    function renderQwen3ModelCards() {
      const activeModel = state.settings && state.settings.qwen3_asr ? state.settings.qwen3_asr.model_size : "0.6b";
      ["0.6b", "1.7b"].forEach(size => {
        const model = state.qwen3Models[size];
        const statusEl = document.getElementById(`qwen3-status-${size}`);
        const btn = document.getElementById(`qwen3-btn-${size}`);
        const radio = document.getElementById(`qwen3-radio-${size}`);
        const card = document.querySelector(`.qwen3-model-card[data-model="${size}"]`);
        if (!statusEl || !btn) return;

        if (state.qwen3Downloading === size) {
          statusEl.textContent = t("speech.downloading");
          statusEl.className = "qwen3-model-status downloading";
          btn.textContent = t("speech.downloading");
          btn.disabled = true;
        } else if (model && model.downloaded) {
          statusEl.textContent = t("speech.downloaded");
          statusEl.className = "qwen3-model-status downloaded";
          btn.textContent = t("speech.delete");
          btn.className = "btn danger qwen3-action-btn";
          btn.disabled = false;
        } else {
          statusEl.textContent = t("speech.notDownloaded");
          statusEl.className = "qwen3-model-status";
          btn.textContent = t("speech.download");
          btn.className = "btn primary qwen3-action-btn";
          btn.disabled = false;
        }

        // Update radio button state
        if (radio) {
          radio.checked = (activeModel === size);
          radio.disabled = !(model && model.downloaded);
        }
        if (card) {
          card.classList.toggle("active", activeModel === size && model && model.downloaded);
        }
      });

      // Load language from settings
      if (state.settings && state.settings.qwen3_asr) {
        const langEl = document.getElementById("qwen3-language");
        if (langEl) langEl.value = state.settings.qwen3_asr.language || "auto";
      }
    }

    async function downloadQwen3Model(size) {
      if (!state.isTauri || state.qwen3Downloading) return;
      state.qwen3Downloading = size;
      renderQwen3ModelCards();

      try {
        await invoke("download_qwen3_model", { modelSize: size });
      } catch (e) {
        toast(`\u4e0b\u8f7d\u5931\u8d25: ${e}`);
        state.qwen3Downloading = null;
        renderQwen3ModelCards();
      }
    }

    async function deleteQwen3Model(size) {
      if (!state.isTauri) return;
      if (!confirm(`\u786e\u5b9a\u5220\u9664 Qwen3-ASR ${size} \u6a21\u578b\uff1f`)) return;

      try {
        await invoke("delete_qwen3_model", { modelSize: size });
        state.qwen3Models[size] = { downloaded: false };
        toast(`\u5df2\u5220\u9664 Qwen3-ASR ${size} \u6a21\u578b`);
        renderQwen3ModelCards();
        renderEngineSelection();
      } catch (e) {
        toast(`\u5220\u9664\u5931\u8d25: ${e}`);
      }
    }

    async function saveQwen3Config() {
      if (!state.isTauri) return;
      // Read active model from radio buttons
      const activeRadio = document.querySelector('input[name="qwen3-active-model"]:checked');
      const modelSize = activeRadio ? activeRadio.value : (state.settings && state.settings.qwen3_asr ? state.settings.qwen3_asr.model_size : "0.6b");
      const config = {
        model_size: modelSize,
        language: document.getElementById("qwen3-language").value,
      };
      try {
        await invoke("save_qwen3_asr_config", { config });
        toast("Qwen3 \u914d\u7f6e\u5df2\u4fdd\u5b58");
        await loadSettings();
        await selectAsrEngine("qwen3_local");
        closeEngineConfig();
      } catch (e) {
        toast(`\u4fdd\u5b58\u5931\u8d25: ${e}`);
      }
    }

    // Qwen3 model action buttons
    ["0.6b", "1.7b"].forEach(size => {
      const btn = document.getElementById(`qwen3-btn-${size}`);
      if (btn) {
        btn.addEventListener("click", event => {
          event.stopPropagation();
          const model = state.qwen3Models[size];
          if (model && model.downloaded) {
            deleteQwen3Model(size);
          } else {
            downloadQwen3Model(size);
          }
        });
      }
    });

    const saveQwen3ConfigBtn = document.getElementById("save-qwen3-config");
    if (saveQwen3ConfigBtn) {
      saveQwen3ConfigBtn.addEventListener("click", saveQwen3Config);
    }

    async function loadSensevoiceStatus() {
      if (!state.isTauri) return;
      try {
        const downloaded = await invoke("check_sensevoice_model");
        state.sensevoiceDownloaded = Boolean(downloaded);
        state.sensevoiceStatusLoaded = true;
        renderSensevoiceCard();
        renderEngineSelection();
        // Re-evaluate engine selection now that sensevoice status is known
        const saved = state.settings && state.settings.asr_engine;
        if (saved && !isEngineSelectable(saved)) {
          await selectAsrEngine(getPreferredEngine(), { silent: true });
        }
      } catch (e) {
        console.warn("loadSensevoiceStatus error:", e);
      }
    }

    function renderSensevoiceCard() {
      const statusEl = document.getElementById("sensevoice-status");
      const btn = document.getElementById("sensevoice-btn");
      if (!statusEl || !btn) return;

      if (state.sensevoiceDownloading) {
        statusEl.textContent = t("speech.downloading");
        statusEl.className = "qwen3-model-status downloading";
        btn.textContent = t("speech.downloading");
        btn.className = "btn primary qwen3-action-btn";
        btn.disabled = true;
      } else if (state.sensevoiceDownloaded) {
        statusEl.textContent = t("speech.downloaded");
        statusEl.className = "qwen3-model-status downloaded";
        btn.textContent = t("speech.delete");
        btn.className = "btn danger qwen3-action-btn";
        btn.disabled = false;
      } else {
        statusEl.textContent = t("speech.notDownloaded");
        statusEl.className = "qwen3-model-status";
        btn.textContent = t("speech.download");
        btn.className = "btn primary qwen3-action-btn";
        btn.disabled = false;
      }
    }

    async function downloadSensevoice() {
      if (!state.isTauri || state.sensevoiceDownloading) return;
      state.sensevoiceDownloading = true;
      renderSensevoiceCard();
      try {
        await invoke("download_sensevoice_model");
      } catch (e) {
        toast(`${t("speech.downloadFailed")}: ${e}`);
        state.sensevoiceDownloading = false;
        renderSensevoiceCard();
      }
    }

    async function deleteSensevoice() {
      if (!state.isTauri) return;
      if (!confirm(t("speech.confirmDelete"))) return;
      try {
        await invoke("delete_sensevoice_model");
        state.sensevoiceDownloaded = false;
        toast(t("speech.senseDeleted"));
        renderSensevoiceCard();
        renderEngineSelection();
        const saved = state.settings && state.settings.asr_engine;
        if (saved === "sensevoice") {
          await selectAsrEngine(getPreferredEngine(), { silent: true });
        }
      } catch (e) {
        toast(String(e));
      }
    }

    // SenseVoice model action button
    const sensevoiceBtn = document.getElementById("sensevoice-btn");
    if (sensevoiceBtn) {
      sensevoiceBtn.addEventListener("click", event => {
        event.stopPropagation();
        if (state.sensevoiceDownloaded) {
          deleteSensevoice();
        } else {
          downloadSensevoice();
        }
      });
    }


    async function toggleService() {
      if (!state.isTauri) return;
      try {
        if (state.serviceRunning) {
          await invoke("stop_service");
          state.serviceRunning = false;
          state.connected = false;
          state.listening = false;
          addActivity("\u670d\u52a1\u5df2\u505c\u6b62", "\u672c\u5730\u670d\u52a1\u5df2\u5173\u95ed", "connection");
          toast("\u670d\u52a1\u5df2\u505c\u6b62");
        } else {
          const r = await invoke("start_service");
          state.serviceRunning = true;
          addActivity("\u670d\u52a1\u5df2\u542f\u52a8", `\u7aef\u53e3: ${r && r.port || "-"}`, "connection");
          toast("\u670d\u52a1\u5df2\u542f\u52a8");
        }
        renderStatus();
      } catch (e) { toast(`\u670d\u52a1\u64cd\u4f5c\u5931\u8d25: ${e}`); }
    }

     // Engine row click handler
     engineRows.forEach(row => {
       row.addEventListener("click", async () => {
         const engine = row.dataset.engine;
         state.pendingEngine = engine;

         // Local engine: just select
         if (engine === "local") {
           closeEngineConfig();
           await selectAsrEngine(engine);
           return;
         }

         // Cloud engine
         if (engine === "cloud") {
           if (!state.asrConfigured) {
             openEngineConfig("cloud");
             renderEngineSelection();
             return;
           }
           closeEngineConfig();
           await selectAsrEngine(engine);
           return;
         }

         // Qwen3 engine
         if (engine === "qwen3_local") {
           if (!state.qwen3BinaryAvailable) {
             closeEngineConfig();
             renderEngineSelection();
             updateEngineHint("Qwen3-ASR 引擎未安装，请点击下载引擎按钮下载。");
             return;
           }
           if (!isEngineSelectable("qwen3_local")) {
             openEngineConfig("qwen3_local");
             renderEngineSelection();
             return;
           }
           closeEngineConfig();
           await selectAsrEngine(engine);
           return;
         }

         // Third-party engine
         if (engine === "third_party") {
           if (!state.thirdPartyConfigured) {
             openEngineConfig("third_party");
             renderEngineSelection();
             return;
           }
           closeEngineConfig();
           await selectAsrEngine(engine);
           return;
         }

         // SenseVoice engine
         if (engine === "sensevoice") {
           if (!isEngineSelectable("sensevoice")) {
             openEngineConfig("sensevoice");
             renderEngineSelection();
             return;
           }
           closeEngineConfig();
           await selectAsrEngine(engine);
           return;
         }
       });
     });
    function toast(message) {

      const old = document.querySelector(".toast");
      if (old) old.remove();
      const el = document.createElement("div");
      el.className = "toast";
      el.textContent = message;
      document.body.appendChild(el);
      setTimeout(() => el.remove(), 2800);
    }

    /* ===== App update ===== */
    async function installUpdate() {
      if (!state.updateInfo || state.updateInstalling) return;
      state.updateInstalling = true;
      state.updateProgress = null;
      renderUpdateResult("installing");

      try {
        await state.updateInfo.downloadAndInstall(event => {
          if (event.event === "Started") {
            state.updateProgress = { downloaded: 0, total: event.data.contentLength || 0 };
          } else if (event.event === "Progress") {
            const current = state.updateProgress || { downloaded: 0, total: 0 };
            current.downloaded += event.data.chunkLength;
            state.updateProgress = current;
            renderUpdateResult("installing");
          } else if (event.event === "Finished") {
            state.updateProgress = { ...(state.updateProgress || { downloaded: 0, total: 0 }), finished: true };
            renderUpdateResult("installing");
          }
        });

        renderUpdateResult("installed");
        toast("\u66f4\u65b0\u5df2\u4e0b\u8f7d\u5b89\u88c5\uff0c\u6b63\u5728\u91cd\u542f\u5e94\u7528");
        setTimeout(() => {
          relaunch().catch(error => {
            console.error("relaunch failed:", error);
            toast("\u66f4\u65b0\u5df2\u5b89\u88c5\uff0c\u8bf7\u624b\u52a8\u91cd\u542f\u5e94\u7528");
          });
        }, 1200);
      } catch (e) {
        console.error("installUpdate error:", e);
        renderUpdateResult("error", e.message || String(e));
      } finally {
        state.updateInstalling = false;
      }
    }

    async function checkUpdate({ silent = false } = {}) {
      if (state.updateChecking || state.updateInstalling) return;
      state.updateChecking = true;
      renderUpdateResult("checking");

      try {
        const update = await checkForAppUpdate({ timeout: 15000 });
        state.updateInfo = update;
        state.updateProgress = null;

        if (update) {
          renderUpdateResult("available");
        } else {
          renderUpdateResult("up-to-date");
        }
      } catch (e) {
        console.error("checkUpdate error:", e);
        if (silent) {
          renderUpdateResult("idle");
        } else {
          renderUpdateResult("error", e.message || String(e));
        }
      } finally {
        state.updateChecking = false;
      }
    }

    function formatDownloadProgress() {
      if (!state.updateProgress) return "";
      const downloaded = state.updateProgress.downloaded || 0;
      const total = state.updateProgress.total || 0;
      if (!total) return "\u6b63\u5728\u4e0b\u8f7d\u66f4\u65b0\u5305...";
      const percent = Math.max(0, Math.min(100, Math.round(downloaded / total * 100)));
      return `\u4e0b\u8f7d\u8fdb\u5ea6 ${percent}% (${Math.round(downloaded / 1024)} KB / ${Math.round(total / 1024)} KB)`;
    }

    function renderUpdateResult(status, detail = "") {
      if (!updateResult) return;

      if (status === "idle") {
        updateResult.hidden = true;
        updateResult.innerHTML = "";
        return;
      }

      updateResult.hidden = false;

      if (status === "checking") {
        updateResult.innerHTML = `<div class="update-status checking">\u6b63\u5728\u68c0\u67e5\u66f4\u65b0...</div>`;
        return;
      }

      if (status === "up-to-date") {
        updateResult.innerHTML = `<div class="update-status up-to-date">&#10003; \u5f53\u524d\u5df2\u662f\u6700\u65b0\u7248\u672c (v${escHtml(state.currentVersion || "-")})</div>`;
        return;
      }

      if (status === "error") {
        updateResult.innerHTML = `<div class="update-status error">\u66f4\u65b0\u68c0\u67e5\u5931\u8d25${detail ? `: ${escHtml(detail)}` : ""}</div>`;
        return;
      }

      if (status === "available") {
        const info = state.updateInfo;
        updateResult.innerHTML = `
          <div class="update-card">
            <h4>\u53d1\u73b0\u65b0\u7248\u672c v${escHtml(info.version)}</h4>
            <p>\u5f53\u524d\u7248\u672c v${escHtml(info.currentVersion)} \u53ef\u5347\u7ea7\u81f3 v${escHtml(info.version)}${info.date ? `\n\u53d1\u5e03\u65f6\u95f4: ${escHtml(info.date)}` : ""}</p>
            ${info.body ? `<p>${escHtml(info.body)}</p>` : ""}
            <div class="toolbar" style="margin-top:0">
              <button class="btn primary" type="button" id="btn-install-update">\u4e0b\u8f7d\u5e76\u5b89\u88c5</button>
              <a href="${RELEASES_URL}" target="_blank" rel="noopener" style="font-size:13px;color:var(--accent)">\u67e5\u770b Releases</a>
            </div>
          </div>`;
        const installButton = document.getElementById("btn-install-update");
        if (installButton) installButton.addEventListener("click", installUpdate);
        return;
      }

      if (status === "installing") {
        updateResult.innerHTML = `
          <div class="update-card">
            <h4>\u6b63\u5728\u5b89\u88c5\u66f4\u65b0</h4>
            <p>${escHtml(formatDownloadProgress())}</p>
            <div class="update-status checking">\u8bf7\u4fdd\u6301\u5e94\u7528\u8fd0\u884c\uff0c\u5b89\u88c5\u5b8c\u6210\u540e\u5c06\u81ea\u52a8\u91cd\u542f\u3002</div>
          </div>`;
        return;
      }

      if (status === "installed") {
        updateResult.innerHTML = `<div class="update-status up-to-date">\u66f4\u65b0\u5df2\u5b89\u88c5\uff0c\u6b63\u5728\u91cd\u542f...</div>`;
      }
    }

    if (btnOpenReleases) {
      btnOpenReleases.addEventListener("click", () => shellOpen(RELEASES_URL));
    }

    if (btnOpenWebsite) {
      btnOpenWebsite.addEventListener("click", () => shellOpen(OFFICIAL_WEBSITE_URL));
    }

    if (btnUserGuide) {
      // Handled in init() after onboarding is ready
    }

    if (btnCheckUpdate) {
      btnCheckUpdate.addEventListener("click", () => checkUpdate());
    }
/* ===== Event bindings ===== */
    document.getElementById("btn-toggle-service").addEventListener("click", toggleService);
    document.getElementById("btn-pairing").addEventListener("click", refreshPairing);
    document.getElementById("btn-open-pairing").addEventListener("click", () => {
      if (state.pairingManuallyOpened) {
        state.pairingManuallyOpened = false;
        stopPairingCountdown();
      } else {
        state.pairingManuallyOpened = true;
        refreshPairing();
      }
      renderStatus();
    });
    document.getElementById("btn-refresh-devices").addEventListener("click", refreshDevices);
    document.getElementById("refresh-history").addEventListener("click", refreshHistory);
    document.getElementById("toggle-records-batch").addEventListener("click", () => {
      setRecordsBatchMode(!state.recordsBatchMode);
    });
    document.getElementById("cancel-records-batch").addEventListener("click", () => setRecordsBatchMode(false));
    document.getElementById("select-all-records").addEventListener("click", selectAllVisibleHistory);
    document.getElementById("copy-selected-records").addEventListener("click", copySelectedHistory);
    document.getElementById("delete-selected-records").addEventListener("click", deleteSelectedHistory);
    document.getElementById("clear-history").addEventListener("click", async () => {
      if (!state.isTauri) return;
      try {
        await invoke("clear_history");
        state.history = [];
        state.selectedHistoryIds = [];
        state.recordsBatchMode = false;
        renderHistory();
        addActivity("\u5386\u53f2\u5df2\u6e05\u7a7a", "\u8bc6\u522b\u8bb0\u5f55\u5df2\u5220\u9664", "records");
      } catch (e) {
        toast(`\u6e05\u7a7a\u5931\u8d25: ${e}`);
      }
    });
    const saveSettingsPrimaryButton = document.getElementById("save-settings");
    if (saveSettingsPrimaryButton) saveSettingsPrimaryButton.addEventListener("click", saveSettings);
    document.getElementById("save-asr").addEventListener("click", saveASR);
    document.getElementById("test-asr-connection").addEventListener("click", async () => {
      if (!state.isTauri) { toast("仅桌面端可用"); return; }
      toast("正在测试 ASR 连接...");
      try {
        const result = await invoke("test_asr_connection");
        toast(`ASR 连接测试: ${result}`);
      } catch (e) {
        toast(`ASR 连接失败: ${e}`);
      }
    });
    document.getElementById("reload-settings").addEventListener("click", loadSettings);
    // 接入版本切换（新版 / 旧版）
    document.querySelectorAll("#asr-auth-toggle .seg").forEach(seg => {
      seg.addEventListener("click", () => setAsrAuthMode(seg.dataset.auth));
    });
    // 显隐 API Key / Access Token
    document.querySelectorAll(".volc-eye").forEach(btn => {
      btn.addEventListener("click", () => {
        const row = btn.closest(".volc-input-row");
        const input = row && row.querySelector("input");
        if (!input) return;
        const revealed = row.classList.toggle("revealed");
        input.type = revealed ? "text" : "password";
      });
    });
    // Status button clicks open the config panel.
    if (cloudEngineStatus) {
      cloudEngineStatus.addEventListener("click", event => {
        event.stopPropagation();
        state.pendingEngine = "cloud";
        openEngineConfig("cloud");
        updateSpeechEngineActions();
      });
    }
    if (qwen3EngineStatus) {
      qwen3EngineStatus.addEventListener("click", event => {
        event.stopPropagation();
        state.pendingEngine = "qwen3_local";
        openEngineConfig("qwen3_local");
        updateSpeechEngineActions();
        loadQwen3Status();
      });
    }
    if (thirdPartyEngineStatus) {
      thirdPartyEngineStatus.addEventListener("click", event => {
        event.stopPropagation();
        state.pendingEngine = "third_party";
        openEngineConfig("third_party");
        updateSpeechEngineActions();
      });
    }
    if (sensevoiceEngineStatus) {
      sensevoiceEngineStatus.addEventListener("click", event => {
        event.stopPropagation();
        state.pendingEngine = "sensevoice";
        openEngineConfig("sensevoice");
        updateSpeechEngineActions();
        loadSensevoiceStatus();
      });
    }

    // Panel back button & backdrop
    if (configPanelBack) {
      configPanelBack.addEventListener("click", () => {
        closeEngineConfig();
        updateSpeechEngineActions();
      });
    }
    if (configPanelBackdrop) {
      configPanelBackdrop.addEventListener("click", () => {
        closeEngineConfig();
        updateSpeechEngineActions();
      });
    }
    // Third-party config save (profile-based)
    document.getElementById("save-third-party-config")?.addEventListener("click", async () => {
      const activeProfile = state.thirdPartyProfiles.find(p => p.id === state.thirdPartyActiveProfileId);
      if (!activeProfile) return;
      const shortcut = document.getElementById("tp-shortcut")?.value || "";
      const shortcutMode = document.getElementById("tp-shortcut-mode")?.value || "hold";
      const preDelay = parseInt(document.getElementById("tp-pre-delay")?.value || "100");
      const useVirtualMic = document.getElementById("tp-use-virtual-mic")?.checked !== false;
      if (!shortcut.trim()) {
        toast("请先设置录音快捷键");
        return;
      }
      try {
        if (useVirtualMic) {
          const driverStatus = await checkThirdPartyDriverStatus();
          if (!isThirdPartyVirtualMicReady(driverStatus)) {
            const isMac = isThirdPartyDriverMac(driverStatus);
            toast(isMac
              ? "请先安装 VoiceMind Mic 驱动，安装完成后重新检测"
              : "请先从 VB-Audio 官方页面手动安装虚拟音频驱动，安装并重启后再重新检测");
            return;
          }
        }
        const updatedProfile = {
          ...activeProfile,
          shortcut,
          shortcut_mode: shortcutMode,
          pre_delay_ms: preDelay,
          use_virtual_mic: useVirtualMic,
        };
        await invoke("save_third_party_profile", { profile: updatedProfile });
        await invoke("set_active_third_party_profile", { id: updatedProfile.id });
        const idx = state.thirdPartyProfiles.findIndex(p => p.id === activeProfile.id);
        if (idx >= 0) state.thirdPartyProfiles[idx] = updatedProfile;
        state.thirdPartyActiveProfileId = updatedProfile.id;
        state.thirdPartyConfigured = true;
        renderEngineSelection();
        closeEngineConfig();
        toast("第三方语音识别配置已保存");
      } catch (err) {
        toast("保存失败: " + err);
      }
    });
    // Third-party delete profile
    document.getElementById("tp-delete-profile")?.addEventListener("click", deleteThirdPartyProfileById);
    // Third-party shortcut recording (polling-based)
    const recordBtn = document.getElementById("tp-record-shortcut");
    if (recordBtn) {
      recordBtn.addEventListener("click", async () => {
        const shortcutInput = document.getElementById("tp-shortcut");
        if (!shortcutInput) return;
        recordBtn.textContent = "\u6309\u4e0b\u5feb\u6377\u952e...";
        recordBtn.disabled = true;
        shortcutInput.value = "";

        try {
          await invoke("start_shortcut_recording");
        } catch (e) {
          console.error("Failed to start shortcut recording:", e);
          shortcutInput.value = "";
          alert(typeof e === "string" ? e : (e.message || String(e)));
          recordBtn.textContent = "\u5f55\u5236";
          recordBtn.disabled = false;
          return;
        }

        // 12-second safety timeout so the button never stays disabled forever
        let timeoutGuard = setTimeout(() => {
          clearInterval(pollInterval);
          try { invoke("stop_shortcut_recording"); } catch (_) {}
          recordBtn.textContent = "\u5f55\u5236";
          recordBtn.disabled = false;
        }, 12000);

        // Poll every 100ms for recorded keys
        const pollInterval = setInterval(async () => {
          try {
            const result = await invoke("poll_recorded_shortcut");
            if (result.current) {
              shortcutInput.value = result.current;
              recordBtn.textContent = "\u677e\u5f00\u6309\u952e\u5b8c\u6210\u5f55\u5236";
            }
            if (result.done) {
              clearTimeout(timeoutGuard);
              clearInterval(pollInterval);
              shortcutInput.value = result.shortcut;
              recordBtn.textContent = "\u5f55\u5236";
              recordBtn.disabled = false;
              try { await invoke("stop_shortcut_recording"); } catch (_) {}
            }
          } catch (e) {
            console.error("poll error:", e);
            clearTimeout(timeoutGuard);
            clearInterval(pollInterval);
            recordBtn.textContent = "\u5f55\u5236";
            recordBtn.disabled = false;
          }
        }, 100);
      });
    }
    // Third-party delay slider
    document.getElementById("tp-pre-delay")?.addEventListener("input", e => {
      const val = e.target.value;
      const label = document.getElementById("tp-pre-delay-value");
      if (label) label.textContent = `${val} ms`;
    });
    // Third-party virtual mic toggle
    document.getElementById("tp-use-virtual-mic")?.addEventListener("change", e => {
      updateThirdPartyToggle(e.target.checked);
    });

    // ── Global recording hotkey (local-mic recognition) ──
    const gkRecordBtn = document.getElementById("gk-record-shortcut");
    if (gkRecordBtn) {
      gkRecordBtn.addEventListener("click", async () => {
        const shortcutInput = document.getElementById("gk-shortcut");
        if (!shortcutInput) return;
        gkRecordBtn.textContent = t("hotkey.recording");
        gkRecordBtn.disabled = true;
        shortcutInput.value = "";
        try {
          await invoke("start_shortcut_recording");
        } catch (e) {
          console.error("Failed to start shortcut recording:", e);
          shortcutInput.value = "";
          alert(typeof e === "string" ? e : (e.message || String(e)));
          gkRecordBtn.textContent = t("hotkey.recordBtn");
          gkRecordBtn.disabled = false;
          return;
        }
        let timeoutGuard = setTimeout(() => {
          clearInterval(pollInterval);
          try { invoke("stop_shortcut_recording"); } catch (_) {}
          gkRecordBtn.textContent = t("hotkey.recordBtn");
          gkRecordBtn.disabled = false;
        }, 12000);
        const pollInterval = setInterval(async () => {
          try {
            const result = await invoke("poll_recorded_shortcut");
            if (result.current) {
              shortcutInput.value = result.current;
              gkRecordBtn.textContent = t("hotkey.releaseToFinish");
            }
            if (result.done) {
              clearTimeout(timeoutGuard);
              clearInterval(pollInterval);
              shortcutInput.value = result.shortcut;
              gkRecordBtn.textContent = t("hotkey.recordBtn");
              gkRecordBtn.disabled = false;
              try { await invoke("stop_shortcut_recording"); } catch (_) {}
              // Save immediately so the hotkey is re-registered live.
              await saveGlobalHotkey();
            }
          } catch (e) {
            console.error("gk poll error:", e);
            clearTimeout(timeoutGuard);
            clearInterval(pollInterval);
            gkRecordBtn.textContent = t("hotkey.recordBtn");
            gkRecordBtn.disabled = false;
          }
        }, 100);
      });
    }
    // Re-register on mode change.
    document.getElementById("gk-shortcut-mode")?.addEventListener("change", async () => {
      await saveGlobalHotkey();
    });
    // Persist input device selection.
    document.getElementById("gk-input-device")?.addEventListener("change", async (e) => {
      try { await invoke("set_local_mic_device", { device: e.target.value }); }
      catch (err) { console.error("set_local_mic_device", err); }
    });
    // Enable/disable toggle.
    document.getElementById("hotkey-enabled")?.addEventListener("change", async (e) => {
      updateHotkeyEnabledToggle(e.target.checked);
      try { await invoke("set_hotkey_enabled", { enabled: e.target.checked }); }
      catch (err) { console.error("set_hotkey_enabled", err); }
    });

    async function saveGlobalHotkey() {
      const hotkey = document.getElementById("gk-shortcut")?.value || "";
      const mode = document.getElementById("gk-shortcut-mode")?.value || "ptt";
      try {
        await invoke("set_hotkey", { hotkey, mode });
        if (state.settings) {
          state.settings.local_mic_hotkey = hotkey;
          state.settings.local_mic_hotkey_mode = mode;
        }
        toast(t("hotkey.saved"));
      } catch (e) {
        console.error("set_hotkey", e);
        toast(`${t("hotkey.saveFailed")}: ${typeof e === "string" ? e : (e.message || String(e))}`);
      }
    }

    document.getElementById("tp-driver-open-official")?.addEventListener("click", async () => {
      const btn = document.getElementById("tp-driver-open-official");
      const url = btn?.dataset.url || "";
      if (!url) return;
      if (url.includes("download.vb-audio.com")) {
        const ok = confirm("语麦将使用本机浏览器打开 VB-Audio 官方 ZIP 下载链接。\n\n下载完成后，请在浏览器的下载目录中找到 VBCABLE_Driver_Pack45.zip，手动解压，然后按安装教程运行官方安装器。\n\n是否继续？");
        if (!ok) return;
        shellOpen(url);
        showVbCableInstallGuide({ official_url: url });
        toast("已打开 VB-Audio 官方下载链接，请按教程完成安装");
        return;
      }
      shellOpen(url);
    });
    document.getElementById("tp-driver-install")?.addEventListener("click", async () => {
      const btn = document.getElementById("tp-driver-install");
      if (!btn || btn.disabled) return;
      btn.disabled = true;
      btn.textContent = "正在安装...";
      try {
        const result = await window.__TAURI_INTERNALS__.invoke("install_voicemind_mic_driver");
        toast(result || "安装成功");
        await checkThirdPartyDriverStatus({ showToast: true });
      } catch (err) {
        if (String(err).includes("cancelled") || String(err).includes("取消")) {
          toast("安装已取消");
        } else {
          toast("安装失败：" + err);
        }
      } finally {
        btn.disabled = false;
        btn.textContent = "安装 VoiceMind Mic";
      }
    });
    document.getElementById("tp-driver-uninstall")?.addEventListener("click", async () => {
      const btn = document.getElementById("tp-driver-uninstall");
      if (!btn || btn.disabled) return;
      btn.disabled = true;
      btn.textContent = "正在卸载...";
      try {
        const result = await window.__TAURI_INTERNALS__.invoke("uninstall_voicemind_mic_driver");
        toast(result || "卸载成功");
        await checkThirdPartyDriverStatus({ showToast: true });
      } catch (err) {
        if (String(err).includes("cancelled") || String(err).includes("取消")) {
          toast("卸载已取消");
        } else {
          toast("卸载失败：" + err);
        }
      } finally {
        btn.disabled = false;
        btn.textContent = "卸载驱动";
      }
    });
    document.getElementById("tp-driver-recheck")?.addEventListener("click", () => {
      checkThirdPartyDriverStatus({ showToast: true });
    });
    document.getElementById("tp-driver-goto-perm")?.addEventListener("click", () => {
      // Navigate to the Permissions page (where the full driver card now lives).
      document.querySelector('[data-page="permissions"]')?.click();
    });
    document.getElementById("vb-cable-guide-close")?.addEventListener("click", hideVbCableInstallGuide);
    document.getElementById("vb-cable-guide-modal")?.addEventListener("click", event => {
      if (event.target?.id === "vb-cable-guide-modal") hideVbCableInstallGuide();
    });
    document.getElementById("vb-cable-guide-open-folder")?.addEventListener("click", openVbCableDownloadUrl);
    document.getElementById("vb-cable-guide-recheck")?.addEventListener("click", async () => {
      await checkThirdPartyDriverStatus({ showToast: true });
    });
    // Add Profile Modal events
    document.getElementById("add-profile-close")?.addEventListener("click", hideAddProfileModal);
    document.getElementById("add-profile-cancel-btn")?.addEventListener("click", hideAddProfileModal);
    document.getElementById("add-profile-confirm-btn")?.addEventListener("click", confirmAddProfile);
    document.getElementById("add-profile-modal")?.addEventListener("click", event => {
      if (event.target?.id === "add-profile-modal") hideAddProfileModal();
    });
    document.getElementById("add-profile-name")?.addEventListener("keydown", event => {
      if (event.key === "Enter") confirmAddProfile();
      if (event.key === "Escape") hideAddProfileModal();
    });
    document.addEventListener("keydown", event => {
      if (event.key === "Escape" && (state.asrConfigExpanded || state.qwen3ConfigExpanded || state.thirdPartyConfigExpanded)) {
        closeEngineConfig();
        updateSpeechEngineActions();
      }
    });
    document.getElementById("save-settings-secondary").addEventListener("click", saveSettings);
    document.getElementById("reload-settings-secondary").addEventListener("click", loadSettings);
    document.getElementById("clear-activity").addEventListener("click", () => { state.activity = []; renderActivity(); });

    document.getElementById("records-search").addEventListener("input", e => { state.recordsSearch = e.target.value; renderHistory(); });
    document.querySelectorAll("#retention-picker .seg").forEach(seg => {
      seg.addEventListener("click", async () => {
        const days = parseInt(seg.dataset.days);
        document.querySelectorAll("#retention-picker .seg").forEach(s => s.classList.remove("active"));
        seg.classList.add("active");
        if (state.isTauri) {
          try {
            await invoke("set_history_retention", { days });
            toast(`\u4fdd\u5b58\u65f6\u95f4\u5df2\u8bbe\u4e3a ${days} \u5929`);
            await refreshHistory();
          } catch (e) {
            toast(`\u8bbe\u7f6e\u5931\u8d25: ${e}`);
          }
        }
      });
    });
    document.getElementById("data-search").addEventListener("input", () => renderActivity());

    document.getElementById("btn-check-perm").addEventListener("click", async () => {
      await checkAccessibilityPermission({ showToast: true });
    });
    document.getElementById("btn-open-settings").addEventListener("click", async () => {
      if (!state.isTauri) { toast("\u4ec5\u684c\u9762\u7aef\u53ef\u7528"); return; }
      try {
        await invoke("open_accessibility_settings");
        toast(t("permissions.deniedDescription"));
      } catch (e) {
        toast(`\u6253\u5f00\u5931\u8d25: ${e}`);
      }
    });

    // Data directory browse button
    document.getElementById("btn-browse-data-dir").addEventListener("click", async () => {
      if (!state.isTauri) { toast(t("settings.dataDirUpdated")); return; }
      try {
        const selected = await window.__TAURI__.dialog.open({
          directory: true,
          multiple: false,
          title: t("settings.dataDir"),
        });
        if (selected) {
          const dir = typeof selected === "string" ? selected : selected;
          document.getElementById("setting-data-dir").value = dir;
          await invoke("set_data_dir", { dir });
          toast(t("settings.dataDirUpdated"));
        }
      } catch (e) {
        toast(`选择目录失败: ${e}`);
      }
    });

    // Data directory reset button
    document.getElementById("btn-reset-data-dir").addEventListener("click", async () => {
      if (!state.isTauri) return;
      try {
        await invoke("set_data_dir", { dir: null });
        const defaultDir = await invoke("get_data_dir");
        document.getElementById("setting-data-dir").value = defaultDir;
        toast(t("settings.dataDirReset"));
      } catch (e) {
        toast(`重置失败: ${e}`);
      }
    });

    /* ===== Tauri events ===== */
    const unlisteners = [];
    async function bindEvents() {
      const listen = listenApi();
      if (!listen) return;
      unlisteners.push(await listen("connection-changed", async event => {
        const p = event.payload || {};
        console.log("connection-changed event received:", p);
        const next = Boolean(p.connected);
        const nextName = p.device_name || p.name || null;
        const changed = state.connected !== next || state.deviceName !== nextName;
        state.connected = next;
        state.deviceName = nextName;
        state.deviceId = p.device_id || p.deviceId || null;
        // WiFi priority: don't downgrade to BLE if WiFi is already active
        if (next && state.transport === "wifi" && p.transport === "ble") {
          // Keep current WiFi transport
        } else {
          state.transport = p.transport || (next ? "wifi" : null);
        }
        if (!next) state.listening = false;
        if (changed) addActivity(next ? "\u8fde\u63a5\u5df2\u5efa\u7acb" : "\u8bbe\u5907\u5df2\u65ad\u5f00", next ? `${nextName || "iPhone"} \u5df2\u8fde\u63a5` : "\u8bbe\u5907\u65ad\u5f00", "connection");
        renderStatus();
        await Promise.all([refreshConnection(), refreshDevices()]);
      }));
      unlisteners.push(await listen("listening-started", event => {
        state.listening = true;
        renderStatus();
        addActivity("监听已开始", `${(event.payload || {}).device_name || state.deviceName || "iPhone"}`, "voice");
        // Show recognition bar
        const bar = document.getElementById("recognition-bar");
        const text = document.getElementById("recognition-text");
        if (bar && text) { text.textContent = "正在识别..."; bar.hidden = false; }
      }));
      unlisteners.push(await listen("listening-stopped", event => {
        state.listening = false;
        renderStatus();
        addActivity("监听已停止", `会话 ${(event.payload || {}).session_id || "-"}`, "voice");
        // Hide recognition bar if no result arrives within 3s (ASR may fail)
        const bar = document.getElementById("recognition-bar");
        if (bar && !bar.hidden) {
          setTimeout(() => { if (bar) bar.hidden = true; }, 3000);
        }
      }));
      // Global recording hotkey -> local-microphone recognition state machine.
      // PTT mode: press = start, release = stop.
      // Toggle mode: press toggles start/stop (armed to avoid auto-repeat).
      unlisteners.push(await listen("hotkey-press", async () => {
        if (state.localMicActive) {
          // Toggle mode: a second press stops the session.
          const mode = state.settings && state.settings.local_mic_hotkey_mode;
          if (mode === "toggle" && state.localMicToggleArmed) {
            state.localMicToggleArmed = false;
            await stopLocalRecognition();
          }
          return;
        }
        await startLocalRecognition();
      }));
      unlisteners.push(await listen("hotkey-release", async () => {
        const mode = state.settings && state.settings.local_mic_hotkey_mode;
        if (mode === "ptt" && state.localMicActive) {
          await stopLocalRecognition();
        }
        // Arm toggle for the next press cycle.
        state.localMicToggleArmed = true;
      }));
      unlisteners.push(await listen("recognition-result", async event => {
        const p = event.payload || {};
        state.noteText = p.text || "";
        renderStatus();
        addActivity("识别结果", p.text || "(空)", "voice");
        // Show final text on bar, then hide after injection
        const bar = document.getElementById("recognition-bar");
        const text = document.getElementById("recognition-text");
        if (bar && text && p.text) { text.textContent = p.text; }
        setTimeout(() => { if (bar) bar.hidden = true; }, 1500);
        await refreshHistory();
      }));
      // Background re-recognition (third-party engine): a saved record that
      // was stored with a placeholder "{app} original audio" gets silently
      // re-recognized by a built-in local engine and its text updated here.
      // Update the matching record in place + re-render, without a full reload.
      unlisteners.push(await listen("history-text-updated", event => {
        const p = event.payload || {};
        if (!p.id || !p.text) return;
        const exists = state.history.some(item => item.id === p.id);
        if (!exists) return;
        state.history = state.history.map(item => item.id === p.id ? {
          ...item,
          text: p.text,
        } : item);
        renderHistory();
      }));
      unlisteners.push(await listen("partial-result", event => {
        const p = event.payload || {};
        if (p.text) {
          state.noteText = p.text;
          renderStatus();
          const text = document.getElementById("recognition-text");
          if (text) text.textContent = p.text;
        }
      }));
      unlisteners.push(await listen("error", event => {
        const p = event.payload || {};
        console.error("Backend error:", p);
        addActivity("\u274c \u9519\u8bef", p.message || "\u672a\u77e5\u9519\u8bef", "connection");
        toast(p.message || "\u53d1\u751f\u9519\u8bef");
        // Hide recognition bar on error
        state.listening = false;
        renderStatus();
        const bar = document.getElementById("recognition-bar");
        if (bar) bar.hidden = true;
      }));
      unlisteners.push(await listen("qwen3-download-progress", event => {
        const p = event.payload || {};
        if (!p.model_size) return;

        const progressBar = document.getElementById(`qwen3-progress-${p.model_size}`);
        const progressText = document.getElementById(`qwen3-progress-text-${p.model_size}`);
        const progressFill = progressBar ? progressBar.querySelector(".qwen3-progress-fill") : null;

        if (p.status === "downloading") {
          if (progressBar) progressBar.hidden = false;
          if (progressText) progressText.hidden = false;
          if (progressFill) progressFill.style.width = `${Math.round(p.progress * 100)}%`;
          if (progressText) {
            const percent = Math.round(p.progress * 100);
            const currentFile = p.current_file || "";
            const shortFile = currentFile.length > 30 ? "..." + currentFile.slice(-27) : currentFile;
            progressText.textContent = `${percent}% - ${shortFile}`;
          }
        } else if (p.status === "completed") {
          if (progressBar) progressBar.hidden = true;
          if (progressText) progressText.hidden = true;
          if (progressFill) progressFill.style.width = "100%";
          state.qwen3Models[p.model_size] = { downloaded: true };
          state.qwen3Downloading = null;
          toast(`Qwen3-ASR ${p.model_size} \u6a21\u578b\u4e0b\u8f7d\u5b8c\u6210`);
          renderQwen3ModelCards();
          renderEngineSelection();
        } else if (p.status === "failed") {
          state.qwen3Downloading = null;
          renderQwen3ModelCards();
        }
      }));
      unlisteners.push(await listen("qwen3-binary-download-progress", async event => {
        const p = event.payload || {};
        if (p.status === "completed") {
          state.qwen3BinaryAvailable = true;
          state.qwen3BinaryDownloading = false;
          toast("Qwen3-ASR 引擎下载完成");
          updateSpeechEngineActions();
          renderEngineSelection();
        } else if (p.status === "extracting") {
          // extracting
        } else if (p.status === "downloading") {
          state.qwen3BinaryDownloading = true;
        }
      }));
      unlisteners.push(await listen("sensevoice-download-progress", event => {
        const p = event.payload || {};
        const bar = document.getElementById("sensevoice-progress-bar");
        const text = document.getElementById("sensevoice-progress-text");
        const fill = bar ? bar.querySelector(".qwen3-progress-fill") : null;
        if (p.status === "downloading" || p.status === "extracting") {
          if (bar) bar.hidden = false;
          if (text) text.hidden = false;
          const percent = Math.max(0, Math.min(100, Math.round(p.progress)));
          if (fill) fill.style.width = `${percent}%`;
          if (text) {
            const currentFile = p.current_file || "";
            const shortFile = currentFile.length > 30 ? "..." + currentFile.slice(-27) : currentFile;
            const fileSuffix = shortFile ? ` - ${shortFile}` : "";
            text.textContent = `${percent}%${fileSuffix}`;
          }
        } else if (p.status === "completed") {
          if (bar) bar.hidden = true;
          if (text) text.hidden = true;
          state.sensevoiceDownloading = false;
          state.sensevoiceDownloaded = true;
          renderSensevoiceCard();
          renderEngineSelection();
          toast(t("speech.downloadComplete"));
        } else if (p.status === "failed") {
          state.sensevoiceDownloading = false;
          renderSensevoiceCard();
        }
      }));

      // BLE state change event
      unlisteners.push(await listen("ble-state-changed", event => {
        const p = event.payload || {};
        console.log("ble-state-changed:", p);
        renderBleState(p);

        // Also drive main status when BLE connects/disconnects
        // Belt-and-suspenders alongside connection-changed + syncStatus polling
        if (p.state === "connected") {
          if (!state.connected) {
            state.connected = true;
            state.deviceName = p.device_name || null;
            state.transport = "ble";
            renderStatus();
            refreshDevices();
          }
        } else if (p.state === "advertising" || p.state === "uninitialized" || p.state === "error") {
          if (state.transport === "ble") {
            state.connected = false;
            state.deviceName = null;
            state.transport = null;
            state.listening = false;
            renderStatus();
          }
        }
      }));
      unlisteners.push(await listen("ble-error", event => {
        const p = event.payload || {};
        console.error("ble-error:", p);
        toast(p.error || p.detail || "Bluetooth error");
      }));
    }

    /* ===== BLE ===== */
    const btnBleToggle = document.getElementById("btn-ble-toggle");
    const bleStateText = document.getElementById("ble-state-text");
    const bleDeviceText = document.getElementById("ble-device-text");
    const bleStatusBadge = document.getElementById("ble-status-badge");

    function renderBleState(p) {
      const state = p.state || "uninitialized";
      const labels = {
        uninitialized: "未启用",
        unavailable: "不可用",
        advertising: "广播中...",
        connected: "已连接",
        error: "错误",
      };
      if (bleStateText) bleStateText.textContent = labels[state] || state;
      if (bleDeviceText) bleDeviceText.textContent = p.device_name || "--";
      if (bleStatusBadge) {
        bleStatusBadge.textContent = labels[state] || state;
        bleStatusBadge.className = "summary-badge" + (
          state === "connected" ? " green" :
          state === "advertising" ? " blue" :
          state === "error" ? " red" : ""
        );
      }
      if (btnBleToggle) {
        const isActive = state === "advertising" || state === "connected";
        btnBleToggle.textContent = isActive ? "停止蓝牙" : "启动蓝牙";
        btnBleToggle.className = isActive ? "btn secondary" : "btn primary";
      }
    }

    if (btnBleToggle) {
      btnBleToggle.addEventListener("click", async () => {
        if (!window.__TAURI__) return;
        try {
          const status = await invoke("ble_status");
          const isActive = status.state === "advertising" || status.state === "connected";
          if (isActive) {
            await invoke("ble_stop");
          } else {
            await invoke("ble_start");
          }
          // Re-query status after toggle
          const newStatus = await invoke("ble_status");
          renderBleState(newStatus);
        } catch (e) {
          console.error("BLE toggle error:", e);
          if (bleStatusBadge) { bleStatusBadge.textContent = "错误"; bleStatusBadge.className = "summary-badge red"; }
        }
      });
    }

    /* ===== Init ===== */
    // Onboarding functionality
    function initOnboarding() {
      const overlay = document.getElementById('onboarding-overlay');
      const prevBtn = document.getElementById('onboarding-prev');
      const nextBtn = document.getElementById('onboarding-next');
      const finishBtn = document.getElementById('onboarding-finish');
      const closeBtn = document.getElementById('onboarding-close');
      const progressDots = document.querySelectorAll('.progress-dot');
      const steps = document.querySelectorAll('.onboarding-step');
      let currentStep = 1;
      const totalSteps = steps.length;

      function showStep(step) {
        // Hide all steps
        steps.forEach((s, index) => {
          s.classList.toggle('active', index + 1 === step);
          s.hidden = index + 1 !== step;
        });

        // Update progress dots
        progressDots.forEach((dot, index) => {
          dot.classList.toggle('active', index + 1 <= step);
        });

        // Update buttons
        prevBtn.hidden = step === 1;
        nextBtn.hidden = step === totalSteps;
        finishBtn.hidden = step !== totalSteps;

        currentStep = step;
      }

      function nextStep() {
        if (currentStep < totalSteps) {
          showStep(currentStep + 1);
        }
      }

      function prevStep() {
        if (currentStep > 1) {
          showStep(currentStep - 1);
        }
      }

      function finishOnboarding() {
        overlay.style.display = 'none';
        // Save to backend settings
        if (state.isTauri && state.settings) {
          state.settings.onboarding_completed = true;
          invoke("save_settings", { settings: state.settings }).catch(e => console.error("save onboarding:", e));
        }
      }

      function closeOnboarding() {
        overlay.style.display = 'none';
      }

      // Bind events
      if (nextBtn) nextBtn.addEventListener('click', nextStep);
      if (prevBtn) prevBtn.addEventListener('click', prevStep);
      if (finishBtn) finishBtn.addEventListener('click', finishOnboarding);
      if (closeBtn) closeBtn.addEventListener('click', closeOnboarding);

      // Expose show function for the user guide button.
      return function showOnboarding() {
        showStep(1);
        overlay.style.display = 'flex';
      };
    }

    let activeAnnouncementId = null;

    // 拉取官网公告并在首页展示。官网不可达 / 未配置（enabled:false）/ 已被用户关闭时
    // 都保持隐藏（graceful），不弹任何错误。
    async function loadAnnouncement() {
      const banner = document.getElementById("announcement-banner");
      if (!banner) return;
      let ann;
      try {
        ann = await invoke("get_announcement");
      } catch (e) {
        console.warn("get_announcement failed:", e);
        return;
      }
      if (!ann) return;
      // 关闭过的公告按 id 记忆，避免重复打扰；换新公告（id 变化）会重新出现
      const dismissed = localStorage.getItem("vm_dismissed_announcement");
      if (dismissed && dismissed === ann.id) return;

      const titleEl = document.getElementById("announcement-title");
      const bodyEl = document.getElementById("announcement-body");
      const linkEl = document.getElementById("announcement-link");
      if (titleEl) titleEl.textContent = ann.title || "";
      if (bodyEl) bodyEl.textContent = ann.body || "";
      banner.className = `card announcement-banner announcement--${ann.kind || "info"}`;
      if (linkEl) {
        if (ann.url) {
          linkEl.href = ann.url;
          linkEl.textContent = t("announcement.view");
          linkEl.hidden = false;
        } else {
          linkEl.hidden = true;
        }
      }
      activeAnnouncementId = ann.id;
      banner.hidden = false;
    }

    async function init() {
      renderStatus(); renderHistory(); renderDevices(); renderActivity();
      // Check Tauri via invoke availability
      const hasInvoke = window.__TAURI__ && window.__TAURI__.core && typeof window.__TAURI__.core.invoke === "function";
      console.log("init: Tauri available:", !!window.__TAURI__, "hasInvoke:", hasInvoke);
      if (!hasInvoke) { console.warn("Tauri not available, running in preview mode"); return; }
      state.isTauri = true;

      // Initialize onboarding
      const showOnboarding = initOnboarding();

      if (btnUserGuide) {
        btnUserGuide.addEventListener("click", () => {
          if (showOnboarding) showOnboarding();
        });
      }

      if (btnToggleLog) {
        btnToggleLog.addEventListener("click", () => {
          const visible = logPanel && !logPanel.hidden;
          if (logPanel) logPanel.hidden = !logPanel.hidden;
          if (btnToggleLog) btnToggleLog.textContent = visible ? "查看日志" : "收起日志";
        });
      }

      // Primary: polling sync every 2 seconds (always works, no event dependency)
      async function syncStatus() {
        try { state.serviceRunning = await invoke("get_service_status"); } catch(e) {}
        await Promise.all([refreshConnection(), refreshDevices()]).catch(e => console.error("syncStatus", e));
        renderStatus();
      }
      // Initial load
      await syncStatus();
      await Promise.all([refreshPairing(), refreshHistory(), loadSettings()]);

      // Load app version
      try {
        state.currentVersion = await invoke("get_version");
        const verEl = document.getElementById("about-version");
        if (verEl) verEl.textContent = `Version ${state.currentVersion}`;
      } catch (e) { console.warn("get_version failed:", e); }

      // 官方公告（失败 / 未配置时静默隐藏）
      const dismissAnnouncementBtn = document.getElementById("announcement-dismiss");
      if (dismissAnnouncementBtn) {
        dismissAnnouncementBtn.setAttribute("aria-label", t("announcement.dismiss"));
        dismissAnnouncementBtn.addEventListener("click", () => {
          if (activeAnnouncementId) localStorage.setItem("vm_dismissed_announcement", activeAnnouncementId);
          const ab = document.getElementById("announcement-banner");
          if (ab) ab.hidden = true;
        });
      }
      loadAnnouncement();

      // Auto check update after startup; keep failures silent until user checks manually.
      setTimeout(() => checkUpdate({ silent: true }), 3000);

      console.log("init: initial load done, connected:", state.connected);
      // Start polling
      setInterval(syncStatus, 2000);

      // Secondary: try event listeners for real-time updates (optional)
      try { await bindEvents(); console.log("init: event listeners registered"); }
      catch (e) { console.warn("init: event listeners failed, polling only:", e); }

      // Load initial BLE status and auto-start if it was active last session
      try {
        const bleStatus = await invoke("ble_status");
        renderBleState(bleStatus);
        // Auto-start BLE if it was active when the app was last closed
        if (bleStatus.state === "uninitialized" && state.settings && state.settings.ble_active) {
          console.log("init: auto-starting BLE (was active last session)");
          try {
            await invoke("ble_start");
            const newStatus = await invoke("ble_status");
            renderBleState(newStatus);
          } catch (e) { console.warn("init: BLE auto-start failed:", e); }
        }
      } catch (e) { /* BLE not available on this platform */ }
    }
    init();
