import { invoke, listenApi } from "./tauri.js";

const shell = document.getElementById("overlay-shell");
const overlayText = document.getElementById("overlay-text");
const barEl = document.querySelector(".recognition-bar");

let pollTimer = null;
let resizePending = false;

function setState(mode) {
  shell.className = `overlay-shell ${mode}`;
}

function setText(text) {
  if (!overlayText) return;
  overlayText.textContent = text || "正在识别...";
}

// 文本会换行、胶囊高度随行数增长。测量实际胶囊高度后通知 Rust 把 overlay 窗口高度
// 调到刚好容下（宽度恒定，由 Rust 端 OVERLAY_WIDTH 控制），从而完整显示所有语句、不再截断。
// 胶囊是 align-items:center 的 flex 子项，高度由内容决定、不受窗口高度反向限制，
// 因此即便窗口暂时偏矮也能测到真实内容高度，随后扩窗容纳。
function requestResizeOverlay() {
  if (resizePending || !barEl) return;
  resizePending = true;
  requestAnimationFrame(() => {
    resizePending = false;
    const height = Math.ceil(barEl.getBoundingClientRect().height);
    if (!height) return;
    invoke("resize_overlay", { height })
      .catch(err => console.error("resize_overlay failed:", err));
  });
}

function applyOverlayPayload(payload = {}) {
  setState(payload.mode || "state-listening");
  setText(payload.text || payload.title || "");
  requestResizeOverlay();
}

function prepareOverlayHide() {
  setState("state-closing");
}

async function syncOverlayWindow() {
  try {
    await invoke("sync_overlay_window");
  } catch (error) {
    console.error("Failed to sync overlay window:", error);
  }
}

function startPolling() {
  if (pollTimer) return;
  void syncOverlayWindow();
  pollTimer = window.setInterval(() => {
    void syncOverlayWindow();
  }, 250);
}

async function bindEvents() {
  const listen = listenApi();
  if (!listen) {
    startPolling();
    return;
  }

  await listen("overlay-state", event => {
    applyOverlayPayload(event.payload || {});
    void syncOverlayWindow();
  });

  startPolling();
}

window.__overlayUpdate = applyOverlayPayload;
window.__overlayPrepareHide = prepareOverlayHide;
setText("");
void bindEvents();
