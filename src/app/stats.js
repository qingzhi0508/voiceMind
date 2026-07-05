import { invoke } from "./tauri.js";
import { t, getLanguage } from "./i18n.js";
import { state } from "./state.js";
import { escHtml } from "./helpers.js";
import Chart from "chart.js/auto";

let currentRange = "7d";
let trendChart = null;
let statsReqId = 0;

const ENGINE_LABEL_KEYS = {
  sensevoice: "stats.engine.sensevoice",
  qwen3_local: "stats.engine.qwen3_local",
  qwen3_onnx: "stats.engine.qwen3_onnx",
  cloud: "stats.engine.cloud",
  local: "stats.engine.local",
  third_party: "stats.engine.third_party",
};

function engineLabel(engine) {
  if (!engine) return t("stats.engine.unknown");
  const key = ENGINE_LABEL_KEYS[engine];
  return key ? t(key) : engine;
}

function accentColor() {
  const v = getComputedStyle(document.documentElement).getPropertyValue("--accent").trim();
  return v || "#f59e0b";
}

function fmtDuration(ms) {
  const totalSec = Math.floor((ms || 0) / 1000);
  if (totalSec <= 0) return "0";
  const h = Math.floor(totalSec / 3600);
  const m = Math.floor((totalSec % 3600) / 60);
  const s = totalSec % 60;
  if (h > 0) return t("stats.durationHM", { h, m });
  if (m > 0) return t("stats.durationM", { m });
  return t("stats.durationS", { s });
}

function fmtChars(n) {
  const lang = getLanguage();
  if (n >= 10000) {
    // zh groups by 万 (10000); en groups by thousand (k). Different divisors per locale.
    if (lang === "zh-CN") return t("stats.charsWan", { v: (n / 10000).toFixed(1) });
    return t("stats.charsWan", { v: String(Math.round(n / 1000)) });
  }
  if (n >= 1000) return t("stats.charsQian", { v: (n / 1000).toFixed(1) });
  return String(n);
}

export async function loadStats(range) {
  if (range) currentRange = range;
  const mine = ++statsReqId;
  let stats;
  try {
    stats = await invoke("get_usage_stats", { range: currentRange });
  } catch (e) {
    console.error("[stats] load failed:", e);
    return;
  }
  if (mine !== statsReqId) return; // a newer request superseded this one
  renderCards(stats);
  renderEngine(stats);
  renderChart(stats);
  renderEmpty(stats);
}

function renderCards(stats) {
  const set = (id, v) => { const el = document.getElementById(id); if (el) el.textContent = v; };
  set("stat-duration", fmtDuration(stats.totals.duration_ms));
  set("stat-chars", fmtChars(stats.totals.chars));
  set("stat-count", String(stats.totals.count));
  set("stat-wpm", stats.totals.avg_wpm == null ? "—" : t("stats.wpm", { v: Math.round(stats.totals.avg_wpm) }));
}

function renderEngine(stats) {
  const root = document.getElementById("stats-engine-list");
  if (!root) return;
  const total = stats.by_engine.reduce((s, e) => s + e.count, 0);
  if (stats.by_engine.length === 0) { root.innerHTML = ""; return; }
  root.innerHTML = stats.by_engine.map(e => {
    const pct = total > 0 ? Math.round((e.count / total) * 100) : 0;
    const name = escHtml(engineLabel(e.engine));
    return `<div class="engine-row"><span class="engine-name">${name}</span><div class="engine-bar"><div class="engine-bar-fill" style="width:${pct}%"></div></div><span class="engine-pct">${pct}%</span><span class="engine-count">${e.count}</span></div>`;
  }).join("");
}

function renderChart(stats) {
  const canvas = document.getElementById("stats-trend-chart");
  if (!canvas) return;
  const labels = stats.daily.map(b => b.date.slice(5));
  const data = stats.daily.map(b => b.count);
  if (!trendChart) {
    trendChart = new Chart(canvas, {
      type: "line",
      data: { labels, datasets: [{ label: t("stats.dailyLabel"), data, borderColor: accentColor(), backgroundColor: "transparent", tension: 0.3, pointRadius: 2, pointBackgroundColor: accentColor() }] },
      options: { responsive: true, maintainAspectRatio: false, plugins: { legend: { display: false }, tooltip: { mode: "index", intersect: false } }, scales: { x: { grid: { display: false } }, y: { beginAtZero: true, ticks: { precision: 0 } } } },
    });
  } else {
    trendChart.data.labels = labels;
    trendChart.data.datasets[0].data = data;
    trendChart.data.datasets[0].label = t("stats.dailyLabel");
    trendChart.data.datasets[0].borderColor = accentColor();
    trendChart.data.datasets[0].pointBackgroundColor = accentColor();
    trendChart.update();
  }
}

function renderEmpty(stats) {
  const hasData = stats.totals.count > 0;
  const empty = document.getElementById("stats-empty");
  if (empty) empty.hidden = hasData;
  ["stats-trend-card", "stats-engine-card"].forEach(id => { const el = document.getElementById(id); if (el) el.hidden = !hasData; });
}

export function initStats() {
  const segs = document.querySelectorAll("#stats-range-picker .seg");
  segs.forEach(seg => {
    seg.addEventListener("click", () => {
      segs.forEach(s => s.classList.remove("active"));
      seg.classList.add("active");
      loadStats(seg.dataset.range);
    });
  });
}

export function rerenderStatsIfVisible() {
  if (state.page === "stats") loadStats();
}
