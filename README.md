# VoiceMind

> 把手机变成电脑的无线麦克风 —— 即说即写，语音转文字。

VoiceMind 是一款 Tauri + Rust 桌面应用。你的手机通过 Wi-Fi 成为电脑的高质量无线麦克风，实时语音识别后把文字直接「打」进当前焦点应用。无需额外硬件，扫码配对即可使用。

## ✨ 核心功能

- **📱 无线麦克风** — 手机经 Wi-Fi 实时传输音频到电脑，音质远超蓝牙或普通 USB 麦
- **🎙️ 多引擎语音识别** — 离线 / 云端自由切换，兼顾隐私、成本与准确率
- **⌨️ 文字注入** — 模拟键盘输入或剪贴板粘贴，识别结果直达当前焦点应用
- **🔊 虚拟麦克风** — 把手机音频路由到虚拟音频设备，供 OBS、会议软件等第三方采集
- **🗨️ 实时悬浮窗** — 透明置顶窗口实时显示转录文字
- **✂️ VAD 智能分段** — WebRTC 语音活动检测，自动分割连续语音
- **🔍 零配置发现** — Bonjour / mDNS 局域网自动服务发现
- **🗂️ 历史管理** — 识别记录存储、音频回放、重新识别、搜索、批量操作
- **🔄 自动更新** — 通过 GitHub Releases 静默升级
- **🌐 多语言** — 中文 / English，亮色 / 暗色 / 跟随系统

## 🚀 下载安装

| 平台 | 下载 |
|------|------|
| Windows | [最新版本（.exe 安装包）](https://github.com/qingzhi0508/VoiceMind/releases/latest) |
| macOS | [最新版本（.dmg）](https://github.com/qingzhi0508/VoiceMind/releases/latest) |

> 全部版本请见 [Releases](https://github.com/qingzhi0508/VoiceMind/releases)　·　官方网站 [voicemind.top-list.top](https://voicemind.top-list.top)

## 🧠 语音识别引擎

VoiceMind 支持多种可切换的 ASR 引擎，按需选择：

| 引擎 | 类型 | 说明 |
|------|------|------|
| 系统语音识别 | 离线 | 系统内置语音组件，无需额外下载 |
| Volcengine ASR | 云端 | 火山引擎 WebSocket，高准确率，需配置密钥 |
| SenseVoice | 离线 | 基于 sherpa-onnx 的多语种本地模型（约 240 MB），零外部依赖 |
| Qwen3-ASR | 离线 | 本地推理，支持 0.6B / 1.7B 模型 |
| 第三方转发 | 桥接 | 通过虚拟麦克风 + 快捷键触发外部语音输入法 |

## 🔧 工作原理

```
📱 手机（麦克风）
      │  Wi-Fi / TCP（HMAC-SHA256 加签）
      ▼
💻 VoiceMind 桌面端
      │
      ├──▶ 🎙️ ASR 识别  ──▶ ⌨️ 文字注入到当前焦点应用
      ├──▶ 🔊 虚拟麦克风（供第三方应用采集）
      └──▶ 🗂️ 历史记录（回放 / 重新识别 / 搜索）
```

- **传输**：TCP，4 字节长度前缀 + JSON 信封
- **认证**：6 位配对码 + 设备级共享密钥，扫码即配对

## 🛠️ 技术栈

- **桌面端**：Tauri v2 + Rust
- **前端**：原生 HTML / CSS / JavaScript（Vite 构建，无框架）
- **ASR / 音频**：sherpa-onnx、ONNX Runtime、WebRTC VAD
- **平台**：Windows、macOS

## 📐 设计理念

界面遵循极简美学：系统字体、紧凑行高、单一强调色、大量留白。支持亮色 / 暗色 / 跟随系统主题，细节向原生应用看齐。

---

Made with Rust 🦀
