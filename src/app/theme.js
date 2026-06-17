export function applyTheme(theme) {
  if (theme === "system") {
    const dark = window.matchMedia("(prefers-color-scheme: dark)").matches;
    document.documentElement.setAttribute("data-theme", dark ? "dark" : "light");
  } else {
    document.documentElement.setAttribute("data-theme", theme);
  }
  localStorage.setItem("voicemind_theme", theme);
  document.querySelectorAll("#theme-picker .seg").forEach(seg => seg.classList.toggle("active", seg.dataset.val === theme));
}

// Accent color — switches via <html data-accent="..."> (see tokens.css).
// Kept independent from theme so accent persists across light/dark/system.
export function applyAccent(accent) {
  const valid = ["coral", "indigo", "violet", "amber"];
  const value = valid.includes(accent) ? accent : "amber";
  document.documentElement.setAttribute("data-accent", value);
  localStorage.setItem("voicemind_accent", value);
  document.querySelectorAll("#accent-picker .seg").forEach(seg => seg.classList.toggle("active", seg.dataset.val === value));
}
