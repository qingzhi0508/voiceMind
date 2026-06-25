# 语麦 VoiceMind

Tauri v2 + Rust 桌面应用。将手机变成电脑的无线麦克风，支持语音识别和文字注入。
支持编译成mac,windows 版本软件

## 核心功能
- **QR 配对**：生成 QR 码供手机扫描，HMAC-SHA256 安全认证
- **语音识别**：5 种 ASR 引擎可切换（系统语音、火山引擎云端、Qwen3-ASR 本地二进制、Qwen3-ASR ONNX 推理、第三方转发）
- **文字注入**：模拟键盘输入或剪贴板粘贴，将识别结果注入当前焦点应用
- **虚拟麦克风**：将手机音频路由到虚拟音频设备，供第三方应用采集
- **实时悬浮窗**：透明置顶窗口显示实时转录
- **VAD 分段**：WebRTC 语音活动检测，自动分割连续音频
- **Bonjour/mDNS**：局域网自动服务发现
- **历史管理**：识别记录存储、回放、重新识别、搜索、批量操作
- **自动更新**：Tauri updater + GitHub Releases
- **多语言 UI**：中文/英文，支持亮色/暗色/跟随系统主题

## 构建命令
- `npm install` — 安装依赖
- `npm run tauri dev` — 开发模式运行
- `npm run tauri build` — 编译生产版本
- `.\build.ps1` — 全流程构建脚本

## 发布
- `npm run release:github` — 发布到 GitHub Releases
- 详见 `docs/UPDATER.md`

## 关键目录
- `src/` — 前端（HTML/JS/CSS，Vite 构建，无框架）
- `src-tauri/src/` — Rust 后端
- `src-tauri/bin/` — 预构建 sidecar 二进制（qwen_asr 等）
- `src-tauri/src/qwen3_onnx/` — 纯 Rust ONNX 推理引擎
- `BridgeService/` — 音频桥接服务
- `scripts/` — 发布/构建脚本
- `vendor/` — 第三方驱动包

## 后端架构（src-tauri/src/）
| 模块 | 职责 |
|------|------|
| `main.rs` | 应用入口，初始化 Tauri、TCP 服务器、托盘、状态管理 |
| `commands.rs` | 40+ Tauri 命令（配对、连接、历史、ASR、设置、虚拟麦克风等） |
| `network.rs` | TCP 服务器 + 二进制协议（4字节长度前缀 + JSON 信封 + HMAC 签名） |
| `asr.rs` | 火山引擎云端 ASR（WebSocket 协议） |
| `qwen_asr.rs` | Qwen3-ASR 本地二进制管理（下载、模型、推理） |
| `qwen3_onnx/` | 纯 Rust ONNX 推理（encoder/decoder/tokenizer/audio） |
| `vad.rs` | WebRTC VAD 语音活动检测状态机 |
| `pairing.rs` | 设备配对（6位码、HMAC 密钥生成、锁定保护） |
| `injection.rs` | 文字注入（键盘模拟 / 剪贴板 / 自动回退） |
| `overlay.rs` | 悬浮窗管理（无边框、置顶、穿透点击） |
| `virtual_mic.rs` | 虚拟麦克风（音频重采样输出到虚拟设备） |
| `speech.rs` | 识别历史存储（JSON + WAV 音频文件） |
| `settings.rs` | 设置持久化（JSON 文件） |
| `bonjour.rs` | mDNS 服务广播 |
| `events.rs` | 事件桥接（Rust → Tauri 前端） |

## 前端结构（src/）
| 文件 | 职责 |
|------|------|
| `index.html` | 主窗口（侧边栏导航：首页、记录、语音、权限、设置、数据、关于）+ 首次引导 |
| `overlay.html` | 识别时悬浮窗 |
| `app/app.js` | 主逻辑：配对、设备管理、历史、ASR 引擎选择、设置、更新 |
| `app/state.js` | 全局响应式状态 |
| `app/i18n.js` | 国际化（zh-CN / en-US） |
| `app/theme.js` | 主题管理 |
| `app/layout.js` | 导航绑定、分段控件 |
| `app/overlay.js` | 悬浮窗逻辑 |
| `styles/app.css` | 主样式 |
| `styles/overlay.css` | 悬浮窗样式 |

## 网络协议
- **传输**：TCP，默认端口 8765（可配置）
- **帧格式**：4字节大端长度前缀 + JSON 信封
- **信封**：`{type, payload(base64), timestamp, deviceId, hmac}`
- **认证**：HMAC-SHA256，设备级共享密钥
- **消息类型**：pairConfirm, pairSuccess, audioStart, audioData, audioEnd, result, partialResult, ping/pong, keyword, textMessage, error

## ASR 引擎
| 引擎 | 配置键 | 说明 |
|------|--------|------|
| 系统语音识别 | `local` | 离线，使用系统内置语音组件 |
| 火山引擎 ASR | `cloud` | 云端 WebSocket，需配置 app_id / access_key / resource_id |
| Qwen3-ASR 本地 | `qwen3_local` | 本地 sidecar 二进制，支持 0.6B / 1.7B 模型，离线 |
| Qwen3-ASR ONNX | `qwen3_onnx` | 纯 Rust ONNX 推理，无外部二进制，0.6B 模型 |
| 第三方 | `third_party` | 通过虚拟麦克风 + 快捷键触发外部应用 |

## 权限
- 允许执行所有 Bash 命令（破坏性操作除外）
- 允许修改已存在的源文件
- 允许创建新的源文件

## 开发约定
- 提交前确保代码可以编译
- JS 编码禁止在双引号字符串中使用中文弯引号 `"\""` `"“"` `"”"`：它们会被 JS 引擎误解析为字符串结束符，导致整个模块加载失败。需要嵌套引号时使用直角引号 `「` `」` 或英文直引号 `\"`。

## UI 设计规范
- 遵循 `docs/design/vendor/apple-design-md/DESIGN.md` 中的设计规范（如有）
- 系统字体，tight line-height，negative letter-spacing
- 单一强调色 accent（定义在 CSS 变量中）
- 极简阴影，大量留白
