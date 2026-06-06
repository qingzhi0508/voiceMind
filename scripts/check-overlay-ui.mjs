import fs from "node:fs";

const files = {
  main: fs.readFileSync("src-tauri/src/main.rs", "utf8"),
  buildRs: fs.readFileSync("src-tauri/build.rs", "utf8"),
  infoPlist: fs.readFileSync("src-tauri/Info.plist", "utf8"),
  commands: fs.readFileSync("src-tauri/src/commands.rs", "utf8"),
  overlayRust: fs.readFileSync("src-tauri/src/overlay.rs", "utf8"),
  events: fs.readFileSync("src-tauri/src/events.rs", "utf8"),
  overlayHtml: fs.readFileSync("src/overlay.html", "utf8"),
  overlayCss: fs.readFileSync("src/styles/overlay.css", "utf8"),
  appCss: fs.readFileSync("src/styles/app.css", "utf8"),
};

const checks = [
  {
    name: "overlay window reserves type4me-sized capsule and shadow inset",
    pass: files.main.includes(".inner_size(432.0, 84.0)")
      && files.commands.includes("OVERLAY_BAR_WIDTH: i32 = 400")
      && files.commands.includes("OVERLAY_BAR_HEIGHT: i32 = 52")
      && files.commands.includes("OVERLAY_SHADOW_INSET: i32 = 16")
      && files.commands.includes("OVERLAY_WIDTH: i32 = OVERLAY_BAR_WIDTH + OVERLAY_SHADOW_INSET * 2")
      && files.commands.includes("OVERLAY_HEIGHT: i32 = OVERLAY_BAR_HEIGHT + OVERLAY_SHADOW_INSET * 2")
      && files.commands.includes("OVERLAY_BOTTOM_OFFSET: i32 = 48"),
  },
  {
    name: "macOS overlay follows the active screen like type4me",
    pass: files.overlayRust.includes("mouseLocation")
      && files.overlayRust.includes("NSScreen")
      && files.overlayRust.includes("visibleFrame")
      && files.overlayRust.includes("setFrameOrigin"),
  },
  {
    name: "overlay is transparent and click-through at the native window layer",
    pass: files.overlayRust.includes("setOpaque: NO")
      && files.overlayRust.includes("setBackgroundColor: clear")
      && files.overlayRust.includes("setIgnoresMouseEvents: YES"),
  },
  {
    name: "overlay native operations are dispatched to the macOS main thread",
    pass: files.events.includes("run_on_main_thread")
      && !files.events.includes("crate::commands::sync_overlay_window(handle.clone())")
      && !files.events.includes("crate::overlay::show_native_overlay(&window)")
      && !files.events.includes("crate::overlay::hide_native_overlay(&window)"),
  },
  {
    name: "overlay commands dispatch window work to the main thread without blocking the UI thread",
    pass: files.commands.includes("pub async fn show_overlay_window")
      && files.commands.includes("pub async fn hide_overlay_window")
      && files.commands.includes("pub async fn sync_overlay_window")
      && files.commands.includes("async fn run_overlay_window_task")
      && files.commands.includes("tokio::sync::oneshot::channel")
      && files.commands.includes("app.run_on_main_thread")
      && files.commands.includes("show_overlay_window_on_main_thread")
      && files.commands.includes("hide_overlay_window_on_main_thread")
      && files.commands.includes("sync_overlay_window_on_main_thread"),
  },
  {
    name: "delayed overlay hide returns to the main thread before hiding the window",
    pass: files.overlayRust.includes("std::thread::sleep(std::time::Duration::from_millis(95))")
      && files.overlayRust.includes("window.run_on_main_thread")
      && files.overlayRust.includes("hide_window.hide()"),
  },
  {
    name: "speech recognition privacy usage description is available to macOS TCC",
    pass: files.infoPlist.includes("NSSpeechRecognitionUsageDescription")
      && files.infoPlist.includes("NSMicrophoneUsageDescription")
      && files.buildRs.includes("sectcreate,__TEXT,__info_plist,Info.plist"),
  },
  {
    name: "overlay HTML exposes type4me-style indicator and visualizer",
    pass: files.overlayHtml.includes("bar-indicator")
      && files.overlayHtml.includes("indicator-dot")
      && files.overlayHtml.includes("bar-visualizer")
      && files.overlayHtml.includes("recognition-text"),
  },
  {
    name: "overlay CSS renders a compact dark capsule",
    pass: files.overlayCss.includes("border-radius: 999px")
      && files.overlayCss.includes("width: 400px")
      && files.overlayCss.includes("height: 52px")
      && files.overlayCss.includes("background: var(--bar-bg)")
      && files.overlayCss.includes("box-shadow:")
      && files.overlayCss.includes("white-space: nowrap"),
  },
  {
    name: "main app stylesheet does not import overlay-only styles",
    pass: !files.appCss.includes("overlay.css"),
  },
];

const failed = checks.filter(check => !check.pass);
if (failed.length > 0) {
  console.error("Overlay UI checks failed:");
  for (const check of failed) console.error(`- ${check.name}`);
  process.exit(1);
}

console.log("Overlay UI checks passed.");
