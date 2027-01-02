# MemoBaton 文档中心

[English](README.md) · [项目首页](../README.zh-CN.md) · [版本下载](https://github.com/gyf2026/MemoBaton/releases/latest)

建议从**一台**你信任的设备开始运行中心，接入两位 AI 助手，先体验一次跨 AI 接力。语音录音、智能摘要和远程访问都可以随时按需开启。

## 用户指南

| 你想做什么 | 查看文档 |
|---|---|
| 在 macOS、Windows、Android、Docker 或 Linux 上安装 | [安装与部署指南](GETTING_STARTED.zh-CN.md) |
| 接入 Claude、Codex、Cursor、Muse、Dots 等助手 | [接入 AI 助手](AGENTS_GUIDE.zh-CN.md) |
| 配对手机、平板或另一台浏览器 | [设备配对](GETTING_STARTED.zh-CN.md#配对其他设备) |
| 会议录音、声纹登记与 ESP32 硬件接入 | [语音、声纹与硬件](RECORDING.zh-CN.md) |
| 备份和恢复中心数据 | [备份与恢复](GETTING_STARTED.zh-CN.md#备份与恢复) |

## 开发与参考

| 主题 | 查看文档 |
|---|---|
| 架构、插件机制与测试流程 | [开发指南](DEVELOPMENT.zh-CN.md) |
| HTTP、MCP、OAuth 与共享 SDK 契约 | [API 接口契约](RUST_API_CONTRACT.md) |
| 从源码构建桌面版、Android 与服务端 | [源码构建指南](BUILD.zh-CN.md) |
| 各端宿主与核心仓库 | [Memo Core 与服务端](../rust/README.md) · [桌面应用](../rust/desktop/README.md) · [Android 宿主](../android/README.md) |
| 硬件协议参考（实验性） | [ESP32 声纹采集协议](esp32-voice-capture-protocol.md) · [ESP32-C3](../firmware/esp32c3-xmini-xx41/README.md) · [ESP32-S3](../firmware/esp32s3-xingzhi-cube-1.54tft-wifi/README.md) |
| 远程切页快照机制说明 | [远程切页快照](remote-snapshots.md) |
| 产品官网本地预览与构建 | [官网说明](../website/README.md) |

## 隐私与授权

MemoBaton 将数据保存在你选择的设备上，所有权限清晰可控：

- **中心保存什么：** 获授权的助手会提交你的原话和它的公开回复。请勿上报密钥、口令、内部思考过程或文件全文。
- **读取范围如何生效：** `project` 读取权覆盖允许来源下的*全部*项目和非项目助手对话。项目 ID 只用来筛选上下文，不做安全隔离；需要严格隔离时请部署独立中心。随时可通过 `get_my_permissions` 查看当前生效权限。
- **数据何时会离开中心：** 接入的助手可能会把读到的文本发给它自己的模型服务商。只有当你主动配置并开启时，云端语音识别或外部大模型才会收到相应音频或文字。
- **设备配对与安全：** 一次性配对链接等同于凭据，管理链接包含完整主人权限。兑换前请核对目标中心和设备用途。设备遗失后请移除设备，并单独撤销相关授权与未使用的邀请。详见[安全说明](../SECURITY.md)。

## 常见问题

**需要额外订阅大模型或 API Key 吗？**  
不需要。保存对话、FTS5 搜索、项目自动识别、待办管理以及跨 AI 接力均不要求中心额外配置大模型。本地语义检索和自动摘要按需开启。

**为什么另一个助手查不到刚刚的对话？**  
先确认第一位助手确实调用了 `report` 并收到 `ok: true` 和 `material_id` 回执，再核对两位助手连接的是同一个中心、同一个项目以及允许的来源范围。

**为什么手机打不开电脑上的 `http://127.0.0.1:8766`？**  
手机上的 `127.0.0.1` 指向手机自己。请在中心开启局域网访问，或配置 Tailscale / HTTPS 入口，再重新生成包含可达地址的配对链接。

**不开麦克风也能正常使用吗？**  
完全可以。录音、转写和智能摘要都是可选组件，不影响核心记忆接力。

**可以同时运行多个中心吗？**  
可以。每个中心拥有独立数据库，互不同步。需要共享上下文的设备和助手请连向同一个中心。
