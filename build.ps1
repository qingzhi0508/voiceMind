# VoiceMind Windows 编译脚本
# 在 Windows 机器上的 PowerShell 中运行此脚本
# 使用方法: .\build.ps1 [-Release] [-SkipFrontend]

param(
    [switch]$Release,
    [switch]$SkipFrontend,
    [switch]$Dev
)

$ErrorActionPreference = "Stop"

# ====== 颜色输出 ======
function Write-Status($msg) { Write-Host "`n>>> $msg" -ForegroundColor Cyan }
function Write-Ok($msg)     { Write-Host "  [OK] $msg" -ForegroundColor Green }
function Write-Warn($msg)   { Write-Host "  [WARN] $msg" -ForegroundColor Yellow }
function Write-Err($msg)    { Write-Host "  [ERROR] $msg" -ForegroundColor Red }

# ====== 步骤 0: 环境检查 ======
Write-Status "步骤 0/5: 检查编译环境"

$missing = @()

# 检查 Rust
$rustcOk = $false
try {
    $rustcVer = rustc --version 2>&1
    if ($LASTEXITCODE -eq 0) { $rustcOk = $true; Write-Ok "rustc: $rustcVer" }
} catch {}
if (-not $rustcOk) { $missing += "Rust (rustc/cargo) — 请访问 https://rustup.rs 安装" }

# 检查 Cargo
$cargoOk = $false
try {
    $cargoVer = cargo --version 2>&1
    if ($LASTEXITCODE -eq 0) { $cargoOk = $true; Write-Ok "cargo: $cargoVer" }
} catch {}
if (-not $cargoOk) { $missing += "Cargo — 通常随 Rust 一起安装" }

# 检查 Node.js
$nodeOk = $false
try {
    $nodeVer = node --version 2>&1
    if ($LASTEXITCODE -eq 0) { $nodeOk = $true; Write-Ok "node: $nodeVer" }
} catch {}
if (-not $nodeOk) { $missing += "Node.js — 请访问 https://nodejs.org 安装 (推荐 LTS)" }

# 检查 npm
$npmOk = $false
try {
    $npmVer = npm --version 2>&1
    if ($LASTEXITCODE -eq 0) { $npmOk = $true; Write-Ok "npm: $npmVer" }
} catch {}
if (-not $npmOk) { $missing += "npm — 通常随 Node.js 一起安装" }

# 检查 MSVC (通过检查 cl.exe 或 VS 安装)
$msvcOk = $false
try {
    # 检查是否有 Visual Studio 或 Build Tools
    $vsWhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vsWhere) {
        $vsInfo = & $vsWhere -latest -property installationPath 2>&1
        if ($vsInfo) { $msvcOk = $true; Write-Ok "Visual Studio: $vsInfo" }
    }
    if (-not $msvcOk) {
        # 检查 rustc 能否找到 MSVC linker
        $linkCheck = cargo build --version 2>&1
        # 简单检查 link.exe
        $linkExe = Get-Command link.exe -ErrorAction SilentlyContinue
        if ($linkExe) { $msvcOk = $true; Write-Ok "MSVC linker found" }
    }
} catch {}
if (-not $msvcOk) { Write-Warn "无法确认 MSVC/Visual Studio 是否安装 — 编译时如果链接器报错请安装 Visual Studio Build Tools" }

if ($missing.Count -gt 0) {
    Write-Err "缺少必要的工具:"
    $missing | ForEach-Object { Write-Err "  - $_" }
    Write-Host "`n请安装上述工具后重新运行此脚本。" -ForegroundColor Red
    exit 1
}

# ====== 步骤 1: 进入项目目录 ======
Write-Status "步骤 1/5: 进入项目目录"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$projectDir = Resolve-Path (Join-Path $scriptDir "..")
Write-Ok "项目目录: $projectDir"
Set-Location $projectDir

# ====== 步骤 2: 安装前端依赖 ======
if (-not $SkipFrontend) {
    Write-Status "步骤 2/5: 安装前端依赖 (npm install)"
    if (-not (Test-Path "node_modules")) {
        npm install
        if ($LASTEXITCODE -ne 0) { Write-Err "npm install 失败"; exit 1 }
        Write-Ok "npm install 完成"
    } else {
        Write-Ok "node_modules 已存在，跳过 npm install"
    }

    # ====== 步骤 3: 构建前端 ======
    Write-Status "步骤 3/5: 构建前端 (vite build)"
    npm run build
    if ($LASTEXITCODE -ne 0) { Write-Err "前端构建失败"; exit 1 }
    Write-Ok "前端构建完成 -> dist/"
} else {
    Write-Status "步骤 2-3/5: 跳过前端构建 (使用 --SkipFrontend)"
}

# ====== 准备 SenseVoice 模型 (打包进安装包，开箱即用) ======
Write-Status "准备 SenseVoice 模型 (ensure-sensevoice-bundle.ps1)"
& (Join-Path $scriptDir "ensure-sensevoice-bundle.ps1")
if ($LASTEXITCODE -ne 0) { Write-Err "SenseVoice 模型准备失败"; exit 1 }
Write-Ok "SenseVoice 模型就绪"

# ====== 步骤 4: 编译 Rust 后端 ======
if ($Dev) {
    Write-Status "步骤 4/5: 编译 Rust 后端 (DEBUG 模式)"
    cargo build --manifest-path src-tauri/Cargo.toml
} elseif ($Release) {
    Write-Status "步骤 4/5: 编译 Rust 后端 (RELEASE 模式)"
    cargo build --release --manifest-path src-tauri/Cargo.toml
} else {
    # 默认 release
    Write-Status "步骤 4/5: 编译 Rust 后端 (RELEASE 模式, 默认)"
    cargo build --release --manifest-path src-tauri/Cargo.toml
}

if ($LASTEXITCODE -ne 0) {
    Write-Err "Rust 编译失败!"
    Write-Host "`n常见问题:" -ForegroundColor Yellow
    Write-Host "  1. 缺少 MSVC 链接器 -> 安装 Visual Studio Build Tools" -ForegroundColor Yellow
    Write-Host "  2. ONNX Runtime 依赖 -> 检查 ort crate 版本" -ForegroundColor Yellow
    Write-Host "  3. Windows SDK 缺失 -> 安装 Windows SDK" -ForegroundColor Yellow
    exit 1
}
Write-Ok "Rust 编译成功!"

# ====== 步骤 5: 验证产物 ======
Write-Status "步骤 5/5: 验证编译产物"

if ($Release -or (-not $Dev)) {
    $exePath = "src-tauri\target\release\voice-mind-windows.exe"
} else {
    $exePath = "src-tauri\target\debug\voice-mind-windows.exe"
}

if (Test-Path $exePath) {
    $exeInfo = Get-Item $exePath
    $sizeMB = [math]::Round($exeInfo.Length / 1MB, 2)
    Write-Ok "编译产物: $exePath ($sizeMB MB)"
} else {
    Write-Warn "未找到预期的编译产物: $exePath"
}

Write-Host "`n========================================" -ForegroundColor Green
Write-Host "  编译完成!" -ForegroundColor Green
Write-Host "========================================" -ForegroundColor Green

# ====== 可选: 开发模式运行 ======
if ($Dev) {
    Write-Status "启动开发模式..."
    npx tauri dev --manifest-path src-tauri/Cargo.toml
}
