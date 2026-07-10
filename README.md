# 语麦 VoiceMind

> 把手机变成电脑的无线麦克风 - 即说即写，语音转文字。

VoiceMind 让你的手机通过 Wi-Fi 或蓝牙连接电脑，成为高质量无线麦克风，开口说话，文字就直接出现在你正在用的应用里。无需额外硬件，扫码配对即可使用。

## ✨ 核心功能

- **📱 无线麦克风** - 手机经 Wi-Fi 或蓝牙连接电脑，实时传输高质量音频。扫码即连，告别线缆
- **🎙️ 多引擎语音识别** - 5 种引擎自由切换：系统语音 / 火山引擎云端 / SenseVoice / Qwen3-ASR 本地大模型 / 第三方输入法。离线、云端、隐私，你说了算
- **🚀 第三方语音转发** - 把手机语音自动转发到微信语音输入、闪电说、豆包输入法等第三方工具，借用它们的识别能力，不消耗自己的 token，不用手动切换应用
- **⌨️ 即说即写** - 识别结果像键盘打字一样直接进入当前应用 - 聊天、写文档、填表单，光标在哪文字就在哪
- **🎤 全局热键录音** - 不用手机也能语音输入。设置全局快捷键，按住说话、松开出字，在任何应用中随时唤起电脑麦克风识别
- **🗨️ 实时悬浮窗** - 透明置顶窗口实时显示正在说的话，边说边看，心里有底
- **✂️ 智能断句** - WebRTC VAD 自动检测停顿，连续语音精准切分，长篇口述也能一段段清晰呈现
- **🔍 零配置连接** - 局域网自动发现，扫码配对，HMAC 安全认证，无需手动输入地址
- **🗂️ 历史管理** - 随时回看、回放、搜索说过的话，支持用不同引擎重新识别，批量导出
- **🌐 多语言 & 主题** - 中文 / English 双语界面，亮色 / 暗色 / 跟随系统三种主题
- **🔄 自动更新** - 有新版本自动检测升级，始终保持最新

## 🚀 下载安装

| 平台 | 下载 |
|------|------|
| Windows | [最新版本（.exe 安装包）](https://github.com/qingzhi0508/VoiceMind/releases/latest) |
| macOS | [最新版本（.dmg）](https://github.com/qingzhi0508/VoiceMind/releases/latest) |

> 全部版本请见 [Releases](https://github.com/qingzhi0508/VoiceMind/releases)　·　官方网站 [voicemind.top-list.top](https://voicemind.top-list.top)

## 🧠 语音识别引擎

VoiceMind 支持多种可切换的识别引擎，按需选择：

| 引擎 | 是否联网 | 说明 |
|------|---------|------|
| 系统语音识别 | 否 | 使用系统自带语音功能，开箱即用 |
| Volcengine ASR | 是 | 云端识别，准确率高，需填写账号密钥 |
| SenseVoice | 否 | 多语种本地识别，首次下载约 240 MB 后离线使用 |
| Qwen3-ASR | 否 | 本地大模型识别，需下载模型 |
| 第三方转发 | - | 转发语音到第三方应用，借用其识别能力 |

### 🚀 第三方语音转发

不想自己配置 ASR 引擎、不想消耗 API token？第三方转发模式让你直接复用已有的语音输入工具：

- **自动转发** - 语麦把手机采集的语音实时转发到你指定的第三方应用（微信语音输入、闪电说、豆包输入法等）
- **零配置识别** - 无需填写任何 API 密钥，不消耗自己的 token，识别由第三方工具完成
- **无缝衔接** - 按下热键即开始转发，松开即结束，第三方工具的识别结果直接输入到当前光标位置
- **多应用支持** - 任何支持语音输入的桌面应用都可以接入

## 📐 界面

简洁美观的设计，支持亮色、暗色、跟随系统三种主题，细节贴近原生应用体验。

---

如有问题或建议，欢迎在 [Issues](https://github.com/qingzhi0508/VoiceMind/issues) 反馈。

## 🛠️ 开发

### 环境要求

- [Node.js](https://nodejs.org) LTS
- [Rust](https://rustup.rs) (stable)
- Windows: Visual Studio Build Tools (MSVC + Windows SDK)
- macOS: Xcode Command Line Tools

### 从源码构建

```bash
# 克隆仓库
git clone https://github.com/qingzhi0508/VoiceMind.git
cd VoiceMind

# 安装依赖
npm install

# 开发模式运行
npm run tauri dev

# 编译生产版本
npm run tauri build
```

> **签名构建**：自动更新签名密钥存放在独立的私有仓库 `voicemind-secrets` 中。如需构建可自动更新的签名版本，请参考 [docs/SECRETS.md](docs/SECRETS.md)。无签名密钥仍可正常编译和本地使用，只是无法通过 Tauri updater 自动更新。

更多构建细节参见 [AGENTS.md](AGENTS.md) 和 [docs/UPDATER.md](docs/UPDATER.md)。

## 📄 许可证

本项目基于 [GPL-3.0](LICENSE) 许可证开源。使用、修改和分发请遵守许可证条款。

### 第三方依赖

- [ble-peripheral-rust](vendor/ble-peripheral-rust/) - MIT License, Copyright (c) 2024 Rohit Kumar
- VB-CABLE 虚拟音频驱动 - 需用户自行安装（许可不允许再分发），见 [官网](https://vb-audio.com/Cable/)
