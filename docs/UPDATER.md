# Windows 发布流程

## 架构概述

- Windows 应用使用 Tauri updater 插件进行自动更新。
- 更新源指向 GitHub Releases `qingzhi0508/VoiceMind`。
- 启动后静默检查更新，关于页面也提供手动更新入口。
- 发现新版本后直接在客户端内下载安装，安装后自动重启。

### 多平台签名

Windows 和 macOS 使用**各自独立的签名密钥对**：
- 每个 `tauri.conf.json` 嵌入各自的 `pubkey`
- `latest.json` 按平台条目隔离，每个平台有独立的 `signature`
- Tauri updater 只验证当前平台条目，使用该平台嵌入的 pubkey
- 发布脚本内置合并逻辑：先下载已有 `latest.json`，保留其他平台条目，再添加/覆盖自己的条目

因此不同机器编译不需要使用相同的签名密钥。

## 配置

### 更新端点

```
https://github.com/qingzhi0508/VoiceMind/releases/latest/download/latest.json
```

### 签名密钥

| 文件 | 路径 | 说明 |
|------|------|------|
| 私钥 | `~/.tauri/voicemind-updater.key` | Windows 签名私钥，空密码，**不可提交到仓库** |
| 公钥 | `src-tauri/tauri.conf.json` → `plugins.updater.pubkey` | 嵌入在应用中，用于验证更新签名 |

> **注意**：Tauri 不支持 `TAURI_SIGNING_PRIVATE_KEY_PATH` 环境变量，必须使用 `TAURI_SIGNING_PRIVATE_KEY`。

### GitHub 仓库

- 仓库：`qingzhi0508/VoiceMind`
- 发布标签格式：`v{version}`，如 `v0.6.3`

## 版本号位置

发布时需要同步更新以下文件的 `version` 字段：

| 文件 | 字段 |
|------|------|
| `package.json` | `version` |
| `src-tauri/tauri.conf.json` | `version` |

> 不需要修改 `src-tauri/Cargo.toml`（Tauri 使用 tauri.conf.json 的版本号）。

## 发布流程

### Step 1: 杀旧进程

避免端口 8765 被占用导致编译问题：

```bash
powershell -Command "Stop-Process -Name 'voice-mind-windows' -Force -ErrorAction SilentlyContinue; Stop-Process -Name 'qwen_asr' -Force -ErrorAction SilentlyContinue; Stop-Process -Name 'VoiceMind' -Force -ErrorAction SilentlyContinue"
```

### Step 2: 确定版本号

查看当前版本和自上次发布以来的变更：

```bash
cat src-tauri/tauri.conf.json | grep '"version"'
git log --oneline <上次版本bump的commit>..HEAD
```

根据变更类型确定新版本号（语义化版本）。

### Step 3: 更新版本号

编辑 `package.json` 和 `src-tauri/tauri.conf.json`，将 `version` 更新为新版本号。

### Step 4: 提交版本号变更

```bash
git add package.json src-tauri/tauri.conf.json
git commit -m "chore: bump version to {version}

Changes since {previous_version}:
- feat: ...
- fix: ..."
```

### Step 5: 编译

```bash
cd D:/my-data/voicemind-universe
export TAURI_SIGNING_PRIVATE_KEY="$(cat ~/.tauri/voicemind-updater.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
npm run tauri build
```

编译耗时约 4-5 分钟（主要是 Rust 编译）。产物在：

- NSIS 安装包：`src-tauri/target/release/bundle/nsis/VoiceMind_{version}_x64-setup.exe`
- MSI 安装包：`src-tauri/target/release/bundle/msi/VoiceMind_{version}_x64_zh-CN.msi`
- 签名文件：每个安装包同目录下自动生成 `.sig`（前提：`TAURI_SIGNING_PRIVATE_KEY` 已 export）

### Step 6: 清理旧产物

发布脚本会递归扫描整个 `target/release/bundle` 并上传**所有**匹配的安装包（`.msi`/`.exe`）。发布前必须删除旧版本产物，只保留本次版本，否则旧 MSI/EXE 会被一起上传、污染新 release。

另外，若 NSIS 和 MSI 同时有 `.sig`，脚本按字母序会选 **MSI** 作为更新器产物。为与历史一致（用 NSIS exe 作更新器），删除 `.msi.sig` 即可——MSI 仍作为下载资产上传。

> **签名本身无需手动**：`TAURI_SIGNING_PRIVATE_KEY` 已 export 时 `tauri build` 会自动为 NSIS + MSI 生成 `.sig`。
> 仅当漏签时手动补：`echo "" | npx tauri signer sign "src-tauri/target/release/bundle/nsis/VoiceMind_{version}_x64-setup.exe"`

### Step 7: 发布到 GitHub

先 DryRun 验证资产列表（注意：`--DryRun` 本身不跳过编译，必须配 `--SkipBuild`）：

```bash
export TAURI_SIGNING_PRIVATE_KEY="$(cat ~/.tauri/voicemind-updater.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
npm run release:github -- --SkipBuild --DryRun
```

确认输出的 "Installer assets" 只含本次版本、"Updater artifact" 用 NSIS exe 后，正式上传：

```bash
npm run release:github -- --SkipBuild
```

脚本会自动：
1. 查找 NSIS/MSI 安装包和 `.sig` 签名文件
2. 生成/合并 `latest.json` 更新清单
3. 创建或更新 GitHub Release 标签
4. 上传所有产物（安装包、签名、`latest.json`）

发布完成后在 https://github.com/qingzhi0508/VoiceMind/releases 确认。

## 历史版本 / 重新发布

如果需要为历史版本重新发布，指定版本和标签：

```bash
npm run release:github -- --SkipBuild --Version "0.5.0" --Tag "v0.5.0"
```

## Dry Run

仅检查生成的清单和产物列表，不上传。**注意 `--DryRun` 不跳过编译**（脚本总是先 build），验证已有产物时必须配 `--SkipBuild`：

```bash
npm run release:github -- --SkipBuild --DryRun
```

## 注意事项

- 如果 `latest.json` 或签名文件缺失，客户端会显示更新检查失败。
- 更换签名密钥会导致已发布客户端无法自动更新（需要手动下载），请妥善保管私钥。
- 发布脚本需要 `gh` CLI 已安装并认证（`gh auth status`）。
- 如果同时有 macOS 版本发布，两个平台使用相同标签 `v{version}`，`latest.json` 会自动合并两个平台的条目。
