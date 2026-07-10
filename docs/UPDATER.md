# 发布流程（Windows / macOS）

## 架构概述

- Windows 应用使用 Tauri updater 插件进行自动更新。
- 更新源指向 GitHub Releases `qingzhi0508/VoiceMind`。
- 启动后静默检查更新，关于页面也提供手动更新入口。
- 发现新版本后直接在客户端内下载安装，安装后自动重启。

### 多平台签名

Windows 和 macOS 使用**各自独立的签名密钥对**，私钥保存在独立的私有仓库 `voicemind-secrets` 中（详见 `docs/SECRETS.md`）：
- **Windows 公钥**嵌入在 `src-tauri/tauri.conf.json`（base 配置）的 `plugins.updater.pubkey`
- **macOS 公钥**嵌入在 `src-tauri/tauri.macos.conf.json`（macOS 平台覆盖配置）；构建时按 RFC 7396 自动合并，覆盖 base 的 `pubkey`
- `latest.json` 按平台条目隔离（`windows` / `darwin-aarch64`），每个平台有独立的 `signature`
- Tauri updater 只验证当前平台条目，使用该平台嵌入的 pubkey
- 发布脚本内置合并逻辑：先下载已有 `latest.json`，保留其他平台条目，再添加/覆盖自己的条目

因此两台机器各自用自己的密钥发布，互不影响。**切勿把某个平台的公钥写进 base 的 `tauri.conf.json`**——那会让另一平台构建时嵌入错误公钥、自动更新验签失败。

## 配置

### 更新端点

```
https://github.com/qingzhi0508/VoiceMind/releases/latest/download/latest.json
```

### 签名密钥

签名密钥存放在独立的私有仓库 `voicemind-secrets`（本仓库不含任何私钥）。详见 `docs/SECRETS.md`。

| 平台 | 私钥位置（`voicemind-secrets` 仓库） | 公钥嵌入位置 |
|------|------|------|
| Windows | `windows/voicemind-updater.key` | `src-tauri/tauri.conf.json` -> `plugins.updater.pubkey`（base） |
| macOS | `macos/voicemind-updater.key`（**另一对独立密钥**，仅文件名相同） | `src-tauri/tauri.macos.conf.json` -> `plugins.updater.pubkey`（macOS 覆盖） |

两台的私钥是**不同的密钥对**，只是文件名相同。密码见 `voicemind-secrets` 仓库 README。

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

## Windows 发布流程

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
export TAURI_SIGNING_PRIVATE_KEY="$(cat ~/voicemind-secrets/windows/voicemind-updater.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="<密码见 voicemind-secrets>"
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
export TAURI_SIGNING_PRIVATE_KEY="$(cat ~/voicemind-secrets/windows/voicemind-updater.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="<密码见 voicemind-secrets>"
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

## macOS 发布流程

macOS 用**独立的签名密钥**：公钥在 `src-tauri/tauri.macos.conf.json`，私钥在独立私有仓库 `voicemind-secrets`（详见 `docs/SECRETS.md`）。发布脚本是 `scripts/publish-github-release.sh`，命令 `npm run release:github:mac` —— 脚本会**自动从仓库加载私钥**（无需手动 `export TAURI_SIGNING_PRIVATE_KEY`）。前置：`gh` 已登录（`gh auth login`）。

### Step 1: 停掉占用 target 的进程

release 构建写入 `target/release`，先停 dev 服务器和残留进程，避免锁冲突：

```bash
pkill -f "target/debug/voicemind"   # 若 dev 在跑
```

### Step 2: 确定版本号

同 Windows——看 `src-tauri/tauri.conf.json` 的 `version`，看自上次发布的 `git log`，按语义化版本 bump。

### Step 3: 更新版本号

`package.json` 和 `src-tauri/tauri.conf.json` 的 `version` 同步改成新号。**不要改 `Cargo.toml`**。

### Step 4: 提交版本号

```bash
git add package.json src-tauri/tauri.conf.json
git commit -m "chore: bump version to {version}"
git push
```

### Step 5: 编译（签名）

```bash
export TAURI_SIGNING_PRIVATE_KEY="$(cat ~/voicemind-secrets/macos/voicemind-updater.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
npm run tauri build
```

产物（`src-tauri/target/release/bundle/`）：
- 安装包：`dmg/VoiceMind_{version}_aarch64.dmg`
- 更新器产物 + 签名：`macos/VoiceMind.app.tar.gz` + `macos/VoiceMind.app.tar.gz.sig`

> macOS 公钥来自 `tauri.macos.conf.json`（构建时自动合并覆盖 base）。换密钥后可用 `npx tauri build --no-bundle` 编译，再 `grep -a <公钥指纹的 base64 片段> target/release/voicemind` 确认嵌入的公钥正确（例如 Mac 公钥 `63F63367` 对应片段 `IDYzRjYzMzY3RkY1N0Y2QjAK`）。

### Step 6: 清理旧产物

发布脚本会上传 `bundle` 下**所有** `.dmg`。发布前删掉旧版本产物，只留本次：

```bash
rm -rf src-tauri/target/release/bundle   # 然后重跑 Step 5，或手动只删旧版本文件
```

### Step 7: 发布到 GitHub

先 dry-run 校验资产（`--skip-build` 跳过编译，复用已有产物）：

```bash
npm run release:github:mac -- --skip-build --dry-run
```

确认：`Updater artifact` 用的是 `VoiceMind.app.tar.gz`、`latest.json` 的 `platforms` 含 `darwin-aarch64` 且 `signature` 存在。然后正式上传：

```bash
npm run release:github:mac -- --skip-build
```

脚本会：查找 `.dmg` + `.app.tar.gz` + `.sig` → 生成/合并 `latest.json`（保留 Windows 条目）→ 创建/更新 GitHub Release `v{version}` → 上传所有产物。

发布后在 https://github.com/qingzhi0508/VoiceMind/releases 确认。

### 构建注意：DMG 打包失败（hdiutil 残留挂载）

`npm run tauri build` 偶发在 DMG 打包步骤失败，报：

```
failed to bundle project error running bundle_dmg.sh
```

绝大多数情况是**上一次（本次或更早）的 DMG 打包残留了一个读写挂载没卸载**，导致 `bundle_dmg.sh` 里的 `hdiutil` 创建/挂载冲突（Rust 编译和 `.app` 打包都正常，只是最后这步挂了）。排查与修复：

```bash
# 1. 看有没有残留挂载（rw.*.dmg 或 VoiceMind/dmg.* 卷）
hdiutil info | grep -i "voicemind\|rw\.\|dmg\."
ls /Volumes/

# 2. 卸载残留卷（用 /Volumes 下的卷名；detach 失败可改 diskutil）
hdiutil detach "/Volumes/<卷名>" -force        # 或： diskutil eject force diskN

# 3. 清理 rw 中间产物
rm -f src-tauri/target/release/bundle/macos/rw.*.dmg

# 4. 重新构建（Rust 已缓存，只重跑打包，很快）
export TAURI_SIGNING_PRIVATE_KEY="$(cat ~/voicemind-secrets/macos/voicemind-updater.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
npm run tauri build
```

> 提示：Tauri 打包器会**吞掉 `bundle_dmg.sh` 自身的 stderr**，npm 输出里只看得到 "failed to run bundle_dmg.sh"，真正的 hdiutil 错误看不到——所以直接按「残留挂载」排查，几乎都是这个原因。清掉后重试即可。

### 网络注意（国内）

直连 GitHub 上传大文件（`.dmg`/`.app.tar.gz` 各 ~5MB）经常**卡住或报 `Post "https://api.github.com/graphql": EOF`**；小文件（`latest.json`/`.sig`）一般能传上。如果卡住：

1. 先 `Ctrl-C` 中断发布脚本（release 已创建，`latest.json`+`.sig` 可能已上传）。
2. 开代理/VPN 后，用 `--clobber` 幂等补传缺失的大文件：

```bash
gh release upload v{version} --repo qingzhi0508/VoiceMind --clobber \
  src-tauri/target/release/bundle/dmg/VoiceMind_{version}_aarch64.dmg \
  src-tauri/target/release/bundle/macos/VoiceMind.app.tar.gz
```

3. 用 `gh release view v{version} --repo qingzhi0508/VoiceMind --json assets --jq '.assets[].name'` 确认 4 个资产齐全（`.dmg`/`.app.tar.gz`/`.sig`/`latest.json`）。

> 若 `latest.json` 已发布但 `.app.tar.gz` 还没传上去，旧客户端检查更新会 404——可临时把 release 标为 prerelease（`gh release edit v{version} --repo qingzhi0508/VoiceMind --prerelease`）规避，资产补齐后再 `--prerelease=false`。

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
