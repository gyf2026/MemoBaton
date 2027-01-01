# MemoBaton documentation

[Project overview](../README.md) · [中文文档](#中文文档) · [API reference](RUST_API_CONTRACT.md)

Start with one hub on a trusted device. Connect two assistants to that same hub and try a first handoff before enabling recording, cloud services or remote access.

| What are you trying to do? | Guide |
|---|---|
| Install a hub, sign in or back it up | [Getting started](GETTING_STARTED.md) |
| Share a project between assistants | [Connection templates and first handoff](AGENTS_GUIDE.md) |
| Pair another browser, computer or phone | [Devices](GETTING_STARTED.md#devices) |
| Build a native app | [Desktop](../rust/desktop/README.md) · [Android](../android/README.md) · [Build checklist in Chinese](BUILD.zh-CN.md) |
| Extend the server or work on the UI | [Architecture and plugins](DEVELOPMENT.md) · [HTTP, MCP and SDK reference](RUST_API_CONTRACT.md) |
| Connect a recorder | [Device pairing](RUST_API_CONTRACT.md#mobile-web-delivery-and-device-pairing) · [ESP32 protocol in Chinese](esp32-voice-capture-protocol.md) |

## Privacy

- **What the hub stores.** An authorized assistant can report your words and its public reply. These can include sensitive information. Review the sharing policy before granting writes or enabling historical imports. Exclude secrets, private reasoning and raw file contents.
- **Who can read it.** Project read access includes *all* project and non-project assistant turns within the allowed sources. Review the effective grant using `get_my_permissions`. Select a separate hub for isolated environments. An ID in a request narrows that query. The underlying grant remains unchanged.
- **Where data goes.** Data resides with the hub. A connected assistant may send retrieved text to its own provider. Cloud speech recognition receives audio and external language models receive the content selected for processing. Keep those integrations disabled if you do not want those transfers.
- **Who controls a device.** Treat pairing links as credentials. A management invitation can grant full ownership. Review the device, purpose and hub before claiming a link. Remove a lost device and separately revoke any grants or unused invitations you no longer trust. See the [security policy](../SECURITY.md).

## FAQ

**Do I need an API key?** Basic storage, retrieval and handoff work without an additional model API key. Your assistant still needs its own way to run. Local semantic search and speech features may need downloaded models.

**Why is a conversation missing?** Check that the first assistant actually submitted a turn and received a receipt. Confirm the second assistant uses the same hub, correct project and permitted source. A sampled handoff can omit older messages. Read additional evidence only when authorized.

**Can my phone open the address from my computer?** On your phone, `127.0.0.1` points to the phone. Use a reachable private address or a properly configured HTTPS endpoint and a fresh pairing link. The default Docker configuration exposes the hub only on the host.

**Can I enable recording later?** Yes. Audio capture, transcription and organization have separate requirements. Verify each stage separately. [Recording behavior](RUST_API_CONTRACT.md#recording-corrections-and-scene-memory)

**Can I run several hubs?** Yes. Independent hubs keep separate histories. Connect every participating assistant to the same hub for shared work.

---

## 中文文档

[项目首页](../README.zh-CN.md) · [英文文档](#memobaton-documentation) · [接口契约](RUST_API_CONTRACT.md)

先在一台可信设备上运行中心，给两位助手分别授权，完成第一次接续。录音、云服务和远程访问都可以以后再开。

| 想做什么 | 从这里开始 |
|---|---|
| 安装中心、首次登录、备份 | [安装与部署](GETTING_STARTED.md#安装与部署) |
| 让两个助手接续同一个项目 | [接入助手](AGENTS_GUIDE.md#接入助手) |
| 接入另一台电脑、手机或浏览器 | [设备配对](GETTING_STARTED.md#手机和其他设备) · [远程页面缓存](remote-snapshots.md) |
| 构建应用 | [源码构建](BUILD.zh-CN.md) · [桌面伴侣](../rust/desktop/README.md) · [Android 宿主](../android/README.md) |
| 管理录音、转写与跨设备回看 | [录音指南](RECORDING.zh-CN.md) · [ESP32 协议](esp32-voice-capture-protocol.md) |
| 开发插件或修改界面 | [架构与插件](DEVELOPMENT.md#架构与插件) · [共享 SDK 与 API](RUST_API_CONTRACT.md) |

## 隐私与授权

- **中心保存什么。** 获准的助手可以写入用户原话和公开回复。开启写入或导入历史前，先核对分享范围。排除密钥、口令、内部思考和文件原文。
- **谁可以读。** 项目读取权覆盖允许来源的全部项目和非项目助手对话。通过 `get_my_permissions` 查看生效权限。项目 ID 只筛选当前查询，需要数据隔离时请分开部署。
- **哪些内容可能外发。** 数据保存在中心。接入的助手可能把读取的内容交给自己的服务商。云端语音识别会收到音频，外部大模型会收到选定的处理内容。若不希望发生这些传输，请关闭相应接入。
- **如何管理设备。** 配对链接等同凭据，管理邀请可授予完整主人权限。兑换前核对中心、设备和用途。设备遗失后，移除设备，并单独撤销相关授权和未使用的邀请。[安全说明](../SECURITY.md)

## 常见问题

**需要模型 API 密钥吗？** 保存、检索和接续不要求中心额外配置模型。助手仍需具备自己的运行条件。语义检索和语音功能可能需要下载模型。

**为什么另一个助手找不到对话？** 确认原助手已上报并拿到回执，再核对中心、项目和来源范围。接续信息可能只展示部分历史，按授权补查缺失的依据。

**为什么手机打不开电脑上的地址？** 手机上的 `127.0.0.1` 指向手机自己。请使用手机能访问的私网地址或配置好的 HTTPS 入口，并重新生成配对链接。默认 Docker 端口只供宿主本机使用。

**以后再启用录音可以吗？** 可以。采集、转写和整理需要分别检查。收到录音回执，只表示中心已收到片段。

**能同时运行多个中心吗？** 可以，各自保留独立历史。需要接续同一份工作时，请让参与的助手连接同一中心。
