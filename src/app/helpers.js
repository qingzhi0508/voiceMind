import { state } from "./state.js";
import { t } from "./i18n.js";

export const pairedName = () => state.deviceName || (state.devices[0] && state.devices[0].name) || null;

export const connLabel = () =>
  !state.serviceRunning
    ? t("status.serviceStopped")
    : state.listening
      ? t("status.listening")
      : state.connected
        ? t("status.connected")
        : t("status.disconnected");

export function summary() {
  if (state.deviceName) {
    return state.listening
      ? t("status.summaryDeviceListening", { device: state.deviceName })
      : t("status.summaryDeviceReady", { device: state.deviceName });
  }
  if (pairedName()) {
    return t("status.summaryPairedOffline", { device: pairedName() });
  }
  return t("status.summaryNoDevice");
}

export function escHtml(value) {
  const div = document.createElement("div");
  div.textContent = value;
  return div.innerHTML;
}
