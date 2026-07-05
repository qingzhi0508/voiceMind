import { state } from "./state.js";
import { pages, navItems } from "./dom.js";
import { applyTheme, applyAccent } from "./theme.js";
import { t } from "./i18n.js";

export function closeEngineConfig() {
  const speechSection = document.getElementById("speech");
  if (!speechSection) return;
  speechSection.classList.remove("panel-open");
  const backdrop = document.getElementById("config-panel-backdrop");
  if (backdrop) backdrop.hidden = true;
  // Hide all config sections
  document.querySelectorAll(".config-section").forEach(s => s.hidden = true);
  state.asrConfigExpanded = false;
  state.qwen3ConfigExpanded = false;
  state.thirdPartyConfigExpanded = false;
}

export function initSpeechAsrLayout() {
  const settingsPage = document.getElementById("settings");
  if (!settingsPage) return;

  if (!document.getElementById("settings-actions")) {
    const toolbar = document.createElement("div");
    toolbar.className = "toolbar";
    toolbar.id = "settings-actions";
    toolbar.innerHTML = [
      `<button id="save-settings-secondary" class="btn primary" type="button">${t("settings.save")}</button>`,
      `<button id="reload-settings-secondary" class="btn secondary" type="button">${t("settings.reload")}</button>`,
    ].join("");
    settingsPage.appendChild(toolbar);
  }
}

export function showPage(id, { onRecordsPage, onPermissionsPage, onStatsPage } = {}) {
  state.page = id;
  pages.forEach(page => page.classList.toggle("active", page.id === id));
  navItems.forEach(item => item.classList.toggle("active", item.dataset.page === id));
  // Close config panel when navigating away
  closeEngineConfig();
  if (id === "records" && onRecordsPage) onRecordsPage();
  if (id === "permissions" && onPermissionsPage) onPermissionsPage();
  if (id === "stats" && onStatsPage) onStatsPage();
}

export function bindNavigation(options = {}) {
  navItems.forEach(item => item.addEventListener("click", () => showPage(item.dataset.page, options)));
}

export function bindSegmentedPickers({ onDataFilterChange, onLanguageChange } = {}) {
  document.querySelectorAll(".seg-picker").forEach(picker => {
    picker.querySelectorAll(".seg").forEach(seg => {
      seg.addEventListener("click", () => {
        picker.querySelectorAll(".seg").forEach(button => button.classList.remove("active"));
        seg.classList.add("active");
        if (picker.id === "theme-picker") applyTheme(seg.dataset.val);
        if (picker.id === "accent-picker") applyAccent(seg.dataset.val);
        if (picker.id === "lang-picker" && onLanguageChange) onLanguageChange(seg.dataset.val);
        if (picker.id === "data-filter" && onDataFilterChange) onDataFilterChange(seg.dataset.filter);
      });
    });
  });
}
