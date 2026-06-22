import { state } from "./state.js";
import { t } from "./i18n.js";

// Detects MAC addresses, UUIDs, and long hex blobs that are clearly device
// identifiers rather than human-friendly names.
const LOOKS_LIKE_ID = /^([0-9a-fA-F]{2}[:-]){5}[0-9a-fA-F]{2}$|^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$|^[0-9a-fA-F]{16,}$/;

// Coerce a possibly-identifier name to a friendly fallback ("iPhone").
export const friendlyDevice = (name) => {
  if (!name) return null;
  const s = String(name).trim();
  if (!s || LOOKS_LIKE_ID.test(s)) return t("home.iphoneFallback");
  return s;
};

export const pairedName = () => {
  const raw = state.deviceName || (state.devices[0] && state.devices[0].name) || null;
  return friendlyDevice(raw);
};

export const connLabel = () =>
  !state.serviceRunning
    ? t("status.serviceStopped")
    : state.listening
      ? t("status.listening")
      : state.connected
        ? t("status.connected")
        : t("status.disconnected");

export function summary() {
  const dn = friendlyDevice(state.deviceName);
  if (dn) {
    return state.listening
      ? t("status.summaryDeviceListening", { device: dn })
      : t("status.summaryDeviceReady", { device: dn });
  }
  const pn = pairedName();
  if (pn) {
    return t("status.summaryPairedOffline", { device: pn });
  }
  return t("status.summaryNoDevice");
}

export function escHtml(value) {
  const div = document.createElement("div");
  div.textContent = value;
  return div.innerHTML;
}
