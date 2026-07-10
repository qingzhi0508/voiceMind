# 签名密钥与构建（开源版）

本仓库（开源）**不含任何签名密钥**。自动更新签名密钥存放在独立的私有仓库 `voicemind-secrets` 中，构建签名版时通过环境变量加载。

## 为什么这样设计

签名私钥一旦泄露，任何人都能伪造被所有客户端自动更新接受的安装包（等价于远程代码执行）。因此私钥不能进入公开仓库的 git 历史。本仓库曾因便利性将私钥提交进历史，开源前已轮换全新密钥对并迁移到私有仓库。

## 当前密钥

| 平台 | Key ID | 公钥嵌入位置 | 密码 |
|------|--------|------------|------|
| Windows | `D80CE690A28ACE0A` | `src-tauri/tauri.conf.json` -> `plugins.updater.pubkey` | 见 `voicemind-secrets` 仓库 |
| macOS | `CD8E90AE91CB35BB` | `src-tauri/tauri.macos.conf.json` -> `plugins.updater.pubkey` | （空） |

> 旧的 Windows 密钥（`F148C9C8BE7C8C9C` / `EE1444133A838BAA`）和 macOS 密钥（`63F63367FF57F6B0`）已于 2026-07-10 轮换作废。

## 构建签名版

### 前置：克隆密钥仓库

```bash
git clone <voicemind-secrets 仓库地址> ~/voicemind-secrets
```

### Windows

```powershell
$env:TAURI_SIGNING_PRIVATE_KEY = Get-Content ~/voicemind-secrets/windows/voicemind-updater.key -Raw
$env:TAURI_SIGNING_PRIVATE_KEY_PASSWORD = "<密码>"
npm run tauri build
```

### macOS

```bash
export TAURI_SIGNING_PRIVATE_KEY="$(cat ~/voicemind-secrets/macos/voicemind-updater.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""
npm run tauri build
```

> **注意**：Tauri 不支持 `TAURI_SIGNING_PRIVATE_KEY_PATH` 环境变量，必须使用 `TAURI_SIGNING_PRIVATE_KEY`。

## 发布流程

发布脚本（`publish-github-release.ps1` / `.sh`）在构建前会检查环境变量是否已设置，未设置则报错退出并提示从 `voicemind-secrets` 加载。其余发布流程不变，详见 `docs/UPDATER.md`。

## 多平台签名

Windows 和 macOS 使用**各自独立的签名密钥对**：
- Windows 公钥嵌在 `src-tauri/tauri.conf.json`（base 配置）
- macOS 公钥嵌在 `src-tauri/tauri.macos.conf.json`（macOS 平台覆盖配置）；构建时按 RFC 7396 自动合并，覆盖 base 的 `pubkey`
- `latest.json` 按平台条目隔离（`windows-x86_64` / `darwin-aarch64`），每个平台有独立的 `signature`
- Tauri updater 只验证当前平台条目，使用该平台嵌入的 pubkey

因此两台机器各自用自己的密钥发布，互不影响。**切勿把某个平台的公钥写进 base 的 `tauri.conf.json`**——那会让另一平台构建时嵌入错误公钥、自动更新验签失败。

## 轮换密钥

如果密钥泄露或需要更换：

1. 生成新密钥对：
   ```bash
   npx tauri signer generate -w <secrets>/windows/voicemind-updater.key -p "<新密码>"
   npx tauri signer generate -w <secrets>/macos/voicemind-updater.key -p ""
   ```
2. 把新公钥内容更新进 `tauri.conf.json` / `tauri.macos.conf.json` 的 `plugins.updater.pubkey`。
3. 用新私钥重新签名发布所有受影响的版本。
4. 通知用户升级到新密钥签名的版本（旧密钥签名的更新不再可信）。
