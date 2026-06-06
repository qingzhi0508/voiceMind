import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";

const root = path.resolve(import.meta.dirname, "..");
const tauriConfigPath = path.join(root, "src-tauri", "tauri.conf.json");
const sourcePlistPath = path.join(root, "src-tauri", "Info.plist");

const requiredKeys = [
  "NSSpeechRecognitionUsageDescription",
  "NSMicrophoneUsageDescription",
];

function fail(message) {
  console.error(message);
  process.exit(1);
}

function readJson(file) {
  try {
    return JSON.parse(fs.readFileSync(file, "utf8"));
  } catch (error) {
    fail(`Failed to read ${file}: ${error.message}`);
  }
}

function readPlist(file) {
  const result = spawnSync("plutil", ["-convert", "json", "-o", "-", file], {
    encoding: "utf8",
  });

  if (result.status !== 0) {
    fail(`Failed to parse ${file}: ${result.stderr.trim()}`);
  }

  try {
    return JSON.parse(result.stdout);
  } catch (error) {
    fail(`Failed to parse plutil JSON output for ${file}: ${error.message}`);
  }
}

function resolvePlistTarget(input) {
  const targetPath = path.resolve(input);
  const stats = fs.existsSync(targetPath) ? fs.statSync(targetPath) : null;

  if (!stats) {
    fail(`Missing plist target: ${targetPath}`);
  }

  if (!stats.isDirectory()) {
    return { plistPath: targetPath, appPath: null };
  }

  if (path.extname(targetPath) !== ".app") {
    fail(`Expected a plist file or .app bundle, got directory: ${targetPath}`);
  }

  return {
    plistPath: path.join(targetPath, "Contents", "Info.plist"),
    appPath: targetPath,
  };
}

function checkPrivacyKeys(plistPath) {
  const plist = readPlist(plistPath);
  for (const key of requiredKeys) {
    if (typeof plist[key] !== "string" || plist[key].trim() === "") {
      fail(`Missing non-empty ${key} in ${plistPath}.`);
    }
  }
}

function checkAppSignature(appPath) {
  const result = spawnSync("codesign", ["-dv", "--verbose=4", appPath], {
    encoding: "utf8",
  });
  const output = `${result.stdout ?? ""}${result.stderr ?? ""}`;

  if (result.status !== 0) {
    fail(`Failed to inspect app signature for ${appPath}: ${output.trim()}`);
  }

  if (output.includes("Info.plist=not bound")) {
    fail(`App signature does not bind Info.plist: ${appPath}`);
  }

  if (!/Info\.plist entries=\d+/.test(output)) {
    fail(`App signature does not report bound Info.plist entries: ${appPath}`);
  }
}

const config = readJson(tauriConfigPath);
const configuredPlist = config.bundle?.macOS?.infoPlist;
if (configuredPlist !== "Info.plist") {
  fail('Expected tauri.conf.json bundle.macOS.infoPlist to be "Info.plist".');
}

const signingIdentity = config.bundle?.macOS?.signingIdentity;
if (signingIdentity !== "-") {
  fail('Expected tauri.conf.json bundle.macOS.signingIdentity to be "-".');
}

checkPrivacyKeys(sourcePlistPath);

const appPlistArg = process.argv[2];
if (appPlistArg) {
  const { plistPath, appPath } = resolvePlistTarget(appPlistArg);
  checkPrivacyKeys(plistPath);
  if (appPath) {
    checkAppSignature(appPath);
  }
}

console.log("macOS privacy plist check passed");
