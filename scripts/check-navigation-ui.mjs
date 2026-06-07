import fs from "node:fs";

const files = {
  appCss: fs.readFileSync("src/styles/app.css", "utf8"),
  sidebarCss: fs.readFileSync("src/styles/sidebar.css", "utf8"),
  index: fs.readFileSync("src/index.html", "utf8"),
  overlay: fs.readFileSync("src/overlay.html", "utf8"),
  layout: fs.readFileSync("src/app/layout.js", "utf8"),
};

const checks = [
  {
    name: "main app stylesheet does not import overlay-only styles",
    pass: !files.appCss.includes("overlay.css"),
  },
  {
    name: "overlay window owns the overlay stylesheet",
    pass: files.overlay.includes('href="./styles/overlay.css"'),
  },
  {
    name: "main window uses the app stylesheet",
    pass: files.index.includes('href="./styles/app.css"'),
  },
  {
    name: "sidebar navigation binds nav data-page values to pages",
    pass: files.layout.includes("item.dataset.page")
      && files.layout.includes("showPage(item.dataset.page"),
  },
  {
    name: "sidebar connection status is anchored to the bottom of the sidebar",
    pass: /\.sidebar-status\s*\{[^}]*margin-top:\s*auto/.test(files.sidebarCss)
      && !/\.nav\.secondary\s*\{[^}]*margin-top:\s*auto/.test(files.sidebarCss),
  },
];

const failed = checks.filter(check => !check.pass);
if (failed.length > 0) {
  console.error("Navigation UI checks failed:");
  for (const check of failed) console.error(`- ${check.name}`);
  process.exit(1);
}

console.log("Navigation UI checks passed.");
