import fs from "node:fs";

const files = {
  index: fs.readFileSync("src/index.html", "utf8"),
  i18n: fs.readFileSync("src/app/i18n.js", "utf8"),
  layout: fs.readFileSync("src/app/layout.js", "utf8"),
  app: fs.readFileSync("src/app/app.js", "utf8"),
};

const checks = [
  {
    name: "permissions page exposes dynamic status ids",
    pass: files.index.includes('id="permission-status"')
      && files.index.includes('id="permission-icon"')
      && files.index.includes('id="permission-label"')
      && files.index.includes('id="permission-description"'),
  },
  {
    name: "permissions status is not statically translated as authorized",
    pass: !files.i18n.includes('["#permissions .perm-label", "permissions.authorized"]'),
  },
  {
    name: "permission copy has granted, denied, and checking states",
    pass: files.i18n.includes('"permissions.denied"')
      && files.i18n.includes('"permissions.checking"')
      && files.i18n.includes('"permissions.deniedDescription"')
      && files.i18n.includes('"permissions.authorizedDescription"'),
  },
  {
    name: "navigation refreshes permission status when opening permissions page",
    pass: files.layout.includes("onPermissionsPage")
      && files.app.includes("onPermissionsPage: () => checkAccessibilityPermission()"),
  },
  {
    name: "check button updates the page through shared permission checker",
    pass: files.app.includes("await checkAccessibilityPermission({ showToast: true })"),
  },
  {
    name: "permissions page exposes app debug path fields",
    pass: files.index.includes('id="permission-app-bundle-path"')
      && files.index.includes('id="permission-app-exe-path"')
      && files.app.includes('get_app_debug_paths')
      && files.app.includes('renderPermissionAppPaths'),
  },
];

const failed = checks.filter(check => !check.pass);
if (failed.length > 0) {
  console.error("Permissions UI checks failed:");
  for (const check of failed) console.error(`- ${check.name}`);
  process.exit(1);
}

console.log("Permissions UI checks passed.");
