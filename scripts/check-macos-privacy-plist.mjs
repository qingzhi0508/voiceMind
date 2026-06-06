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

const config = readJson(tauriConfigPath);
const configuredPlist = config.bundle?.macOS?.infoPlist;
if (configuredPlist !== "Info.plist") {
  fail('Expected tauri.conf.json bundle.macOS.infoPlist to be "Info.plist".');
}

const plist = readPlist(sourcePlistPath);
for (const key of requiredKeys) {
  if (typeof plist[key] !== "string" || plist[key].trim() === "") {
    fail(`Missing non-empty ${key} in ${sourcePlistPath}.`);
  }
}

const appPlistArg = process.argv[2];
if (appPlistArg) {
  const appPlistPath = path.resolve(appPlistArg);
  const appPlist = readPlist(appPlistPath);
  for (const key of requiredKeys) {
    if (typeof appPlist[key] !== "string" || appPlist[key].trim() === "") {
      fail(`Missing non-empty ${key} in ${appPlistPath}.`);
    }
  }
}

console.log("macOS privacy plist check passed");
