# ensure-sensevoice-bundle.ps1
# Ensures the SenseVoice model files (model.int8.onnx + tokens.txt) exist in
# src-tauri/bin/sensevoice-small/ so they get bundled into the Windows installer
# (tauri.conf.json bundle.resources includes "bin/sensevoice-small/**/*").
#
# Idempotent provisioning order:
#   1. Skip if already present (cached) — model.int8.onnx > 100MB + tokens.txt.
#   2. Else copy from the local app model dir (if the running app already
#      downloaded the model there) — no network needed.
#   3. Else download sensevoice-small.zip from GitHub releases and extract.
#
# The model dir is gitignored (228MB), so it is never committed.
$ErrorActionPreference = "Stop"

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$projectDir = Resolve-Path (Join-Path $scriptDir "..")
$bundleDir = Join-Path $projectDir "src-tauri\bin\sensevoice-small"
$modelFile = Join-Path $bundleDir "model.int8.onnx"
$tokensFile = Join-Path $bundleDir "tokens.txt"

function Test-ModelPresent {
    (Test-Path $modelFile) -and
    (Test-Path $tokensFile) -and
    ((Get-Item $modelFile -ErrorAction SilentlyContinue).Length -gt 100MB)
}

if (Test-ModelPresent) {
    Write-Host "sensevoice bundle: already present (cached), skipping." -ForegroundColor Green
    exit 0
}

Write-Host "sensevoice bundle: missing, provisioning..." -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $bundleDir | Out-Null

# 2. Copy from the local app model dir if the app already downloaded it.
$localDir = Join-Path $env:LOCALAPPDATA "com.voicemind.voiceinput\models\sensevoice-small"
$localModel = Join-Path $localDir "model.int8.onnx"
$localTokens = Join-Path $localDir "tokens.txt"
if ((Test-Path $localModel) -and (Test-Path $localTokens)) {
    Write-Host "sensevoice bundle: copying from local app model dir ($localDir)..."
    Copy-Item $localModel $modelFile -Force
    Copy-Item $localTokens $tokensFile -Force
    if (Test-ModelPresent) {
        $mb = [math]::Round((Get-Item $modelFile).Length / 1MB, 1)
        Write-Host "sensevoice bundle: copied from local cache ($mb MB)." -ForegroundColor Green
        exit 0
    }
    Write-Host "sensevoice bundle: local copy incomplete, will download." -ForegroundColor Yellow
}

# 3. Download from GitHub releases and extract.
$url = "https://github.com/qingzhi0508/VoiceMind/releases/download/models/sensevoice-small.zip"
$tmpZip = Join-Path $env:TEMP "voicemind_sensevoice_bundle.zip"
$tmpExtract = Join-Path $env:TEMP "voicemind_sensevoice_extract"
Write-Host "sensevoice bundle: downloading $url ..."
try {
    Invoke-WebRequest -Uri $url -OutFile $tmpZip -UseBasicParsing
} catch {
    throw "sensevoice bundle: download failed: $($_.Exception.Message)"
}
if (Test-Path $tmpExtract) { Remove-Item $tmpExtract -Recurse -Force }
Expand-Archive -Path $tmpZip -DestinationPath $tmpExtract -Force
$srcModel = Get-ChildItem -Path $tmpExtract -Recurse -Filter "model.int8.onnx" | Select-Object -First 1
$srcTokens = Get-ChildItem -Path $tmpExtract -Recurse -Filter "tokens.txt" | Select-Object -First 1
if (-not $srcModel -or -not $srcTokens) {
    throw "sensevoice bundle: zip did not contain model.int8.onnx + tokens.txt"
}
Copy-Item $srcModel.FullName $modelFile -Force
Copy-Item $srcTokens.FullName $tokensFile -Force
Remove-Item $tmpZip -Force -ErrorAction SilentlyContinue
Remove-Item $tmpExtract -Recurse -Force -ErrorAction SilentlyContinue

if (-not (Test-ModelPresent)) {
    throw "sensevoice bundle: provisioning failed"
}
$mb = [math]::Round((Get-Item $modelFile).Length / 1MB, 1)
Write-Host "sensevoice bundle: downloaded and extracted ($mb MB)." -ForegroundColor Green
