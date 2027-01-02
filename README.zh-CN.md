<p align="center">
  <img src="docs/assets/banner.zh-CN.svg" width="100%" alt="MemoBaton">
</p>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="docs/AGENTS_GUIDE.zh-CN.md">接入助手</a> ·
  <a href="docs/RECORDING.zh-CN.md">语音与硬件</a> ·
  <a href="docs/README.zh-CN.md">文档中心</a> ·
  <a href="https://github.com/gyf2026/MemoBaton/releases/latest">版本下载</a> ·
  <a href="LICENSE">Apache 2.0</a>
</p>

# 换哪个 AI，都不用从头讲一遍。

**MemoBaton（续记）是一个由你掌控、开源自托管的跨 AI 记忆与现实上下文中心。** 把你和不同助手的对话、需求改动、待办事项，以及线下会议的语音决定，统一存到你自己的设备上。换软件、换设备、换模型，上下文像接力棒一样无缝延续。

**Android · macOS · Windows · Docker · Linux · ESP32**

```mermaid
flowchart LR
  subgraph AI["AI 助手（按需授权接入）"]
    A1["Claude · Codex · Cursor"]
    A2["Windsurf · Kiro · OpenClaw"]
    A3["Muse · Dots（远程 MCP / OAuth）"]
  end

  subgraph Voice["现实语音（可选）"]
    V1["Android · macOS · Windows"]
    V2["ESP32 硬件固件（实验性）"]
  end

  subgraph Hub["你的 MemoBaton 中心（Rust + SQLite）"]
    H["单个轻量程序\n手机 · 电脑 · 服务器 · Docker"]
  end

  subgraph UI["多端界面"]
    U["桌面控制台与移动网页"]
  end

  AI <-->|"细粒度 MCP / OAuth / Skill"| Hub
  Voice -->|"离线队列与音频"| Hub
  Hub <-->|"一次性二维码配对"| UI
```

## 30 秒看懂一次接力

假设你正在开发旅行日记应用 **Field Notes**。最初你在 Claude 里说要导出 PDF，后来改了主意：

> “改成导出 Markdown，所有照片都留在这台设备上。”

1. **Claude 记下这次纠正。** 你授权它把你的原话和公开回复保存到 **Field Notes** 项目。
2. **Codex 无缝接手。** 新开一个会话，Codex 自动读取项目历史，看到导出格式已改为 Markdown、同时照片留在本机的要求依然有效，完成开发与测试后把结果写回中心。
3. **Claude 回头核对。** 下次再问 Claude，它能对照你当初的要求和 Codex 的测试结果直接回答；你也可以随时打开控制台亲自查看。

![Field Notes 示例，查看需求纠正与另一位助手上报的结果](docs/assets/demo/handoff.zh-CN.gif)

## 为什么选择 MemoBaton？

- **以原话为依据的跨 AI 接力。** 保存你真实说过的话和每一次需求纠正，而不是靠黑盒摘要赌运气。新的明确要求只替换冲突条件，其余约束完整保留。
- **零额外大模型也能用。** 不需要先掏钱买模型 API Key。基础存取、FTS5 搜索、Git/工作区自动匹配项目、待办追踪和交接开箱即用；需要时再按需开启本地混合向量检索或自动摘要。
- **纯 Rust 单程序 + SQLite，一部旧安卓手机就能当中心。** 无需部署 Postgres 和向量数据库全家桶。ARM64 安卓手机（内置局域网与 Tailscale 访问）、macOS、Windows、Linux 或 Docker 都能直接跑。
- **把现实世界说出来的决定，也接进 AI 上下文。** 支持 Android、macOS、Windows 及实验性 [ESP32 硬件固件](docs/RECORDING.zh-CN.md#esp32-硬件固件实验性)离线录音与补传；本地 Sherpa ONNX 转写、说话人区分与声纹登记，点击转写就能回听原音，摘要 / 逐字转写 / 原音三级隔离。
- **4 大类目细粒度权限 + 主流生态开箱接入。** 按「项目 / 待办 / 现实活动（含独立转写开关）/ 个人画像」×「来源」分别授权，原始录音永远只归你自己。

## 快速开始

只需要在**一台**设备上运行中心，之后随时把手机、电脑和 AI 助手连过来。

### 桌面应用（macOS & Windows）

内置服务端、双端网页、系统托盘常驻与可选本机录音。任意终端执行一行命令即可安装或更新（保留已有数据）：

**macOS 终端**

```sh
(installer=$(curl -fsSL https://github.com/gyf2026/MemoBaton/releases/latest/download/install-macos.sh) && /bin/bash -c "$installer")
```

**Windows PowerShell**

```powershell
& ([scriptblock]::Create((Invoke-RestMethod -UseBasicParsing -ErrorAction Stop https://github.com/gyf2026/MemoBaton/releases/latest/download/install-windows.ps1)))
```

Mac 安装后在「应用程序」打开 MemoBaton，Windows 双击桌面快捷方式启动。[离线安装、校验和与更新说明](docs/GETTING_STARTED.zh-CN.md#桌面版安装)

### Android（ARM64）

前往 [GitHub Releases](https://github.com/gyf2026/MemoBaton/releases/latest) 下载 APK，或[从源码构建](android/README.md)。同一个 App 既能**在手机上独立运行记忆中心**（可选局域网或 Tailscale 共享），也能作为**远程客户端与后台录音机**连向已有中心。

### Docker Compose

在仓库根目录执行（Linux 容器模式，全新安装）：

```sh
docker compose -f rust/docker-compose.yml build
docker compose -f rust/docker-compose.yml run --rm memobaton-rust memobaton-server --data-dir /data pair-local --json
docker compose -f rust/docker-compose.yml up -d --wait
```

妥善保存第二步输出的 `console_token`，随后打开[桌面控制台](http://127.0.0.1:8766/)或[移动网页](http://127.0.0.1:8766/mobile/)。后续启动只需执行最后一条命令。

### Linux / 独立服务端

可从 [Releases](https://github.com/gyf2026/MemoBaton/releases/latest) 下载预编译服务端包，或用 [install-rust.sh](rust/scripts/install-rust.sh) / [install-rust.ps1](rust/scripts/install-rust.ps1) 从源码安装。完整方案对比与备份方法见[安装与部署指南](docs/GETTING_STARTED.zh-CN.md)。

### 上手三步

1. **打开控制台**，登录页或侧栏可随时切换 **简体中文 / English**。
2. **配对其他设备**：进入「已连接设备 → 接入新设备」，用一次性链接或二维码连接手机或另一台电脑。
3. **接入 AI 助手**：通过 OAuth 一键授权或「接入 Agent」生成配置，然后完成你的[第一次 2 分钟接力](docs/AGENTS_GUIDE.zh-CN.md#第一次接力)。

## 支持的 AI 客户端

每位助手使用独立的身份、凭据和权限范围。

| 客户端 | 推荐接入方式 | 指南 |
|---|---|---|
| **Claude Code、Codex、Cursor、Kiro、Windsurf、OpenClaw** | Streamable HTTP MCP（`/mcp`） | [接入助手](docs/AGENTS_GUIDE.zh-CN.md#客户端模板) |
| **Claude Desktop** | 本机 `stdio` 桥接（`memobaton-server stdio`） | [接入助手](docs/AGENTS_GUIDE.zh-CN.md#客户端模板) |
| **云端助手（如 Muse、Dots）** | 远程 HTTPS MCP + OAuth 动态注册 | [OAuth 授权](docs/AGENTS_GUIDE.zh-CN.md#授权接入) |
| **支持 HTTP 调用的 Agent 与脚本** | HTTP Skill（`/api/skill/`） | [HTTP Skill](skills/memobaton-http/SKILL.md) |

## 多设备共用同一个中心

<table>
<tr>
<td width="73%" valign="top"><img src="docs/assets/demo/desktop.zh-CN.png" alt="MemoBaton 桌面控制台示例"></td>
<td width="27%" valign="top"><img src="docs/assets/demo/mobile.zh-CN.png" alt="MemoBaton 移动界面示例"><br><sub>移动网页 &amp; Android</sub></td>
</tr>
</table>

- **随时回溯决策。** 搜索历史原话、核对任务依据，一眼看清哪位助手汇报了什么结果。
- **点转写听原音。** 看到关键会议记录，点一下就能回听当时的原始录音（仅限主人与本人管理设备）。
- **一次性二维码配对。** 轻松接入手机、平板或第二台电脑，无需把管理令牌交给助手。
- **轻量可恢复备份。** 一条命令备份 SQLite（可选包含录音原件），凭据目录独立保管。[备份与恢复](docs/GETTING_STARTED.zh-CN.md#备份与恢复)

## 隐私与边界

我们对数据流向保持透明：

- **主动授权上报。** 中心只保存已接入客户端经你授权提交的内容，不会自动抓取各平台的全部历史聊天。
- **四类权限范围。** `project` 读取权覆盖获准来源下的全部项目和非项目对话；项目 ID 仅用于筛选上下文，不等同于安全隔离。需要彻底隔离时请部署独立中心。
- **语音三级权限。** 活动摘要、逐字转写（`transcript:read`）和原始录音（仅限主人）互相独立。
- **外部服务完全自选。** 只有当你主动配置并授权时，外部大模型或云端语音服务才会收到对应数据。
- **多中心暂不自动同步。** 多台设备连到同一个中心即可共享记录；各自独立运行的中心互不同步。

更多细节见[安全说明](SECURITY.md)与[隐私说明](docs/README.zh-CN.md#隐私与授权)。

## 文档与参与开发

| 主题 | 链接 |
|---|---|
| 文档中心与常见问题 | [docs/README.zh-CN.md](docs/README.zh-CN.md) · [English](docs/README.md) |
| 安装部署、配对与备份 | [docs/GETTING_STARTED.zh-CN.md](docs/GETTING_STARTED.zh-CN.md) |
| 接入 AI 助手与 OAuth | [docs/AGENTS_GUIDE.zh-CN.md](docs/AGENTS_GUIDE.zh-CN.md) |
| 语音录音、声纹与 ESP32 | [docs/RECORDING.zh-CN.md](docs/RECORDING.zh-CN.md) |
| 架构、插件与测试 | [docs/DEVELOPMENT.zh-CN.md](docs/DEVELOPMENT.zh-CN.md) · [接口契约](docs/RUST_API_CONTRACT.md) |
| 贡献指南与变更记录 | [CONTRIBUTING.md](CONTRIBUTING.md) · [CHANGELOG.md](CHANGELOG.md) |

遇到问题或有想法，欢迎[提一个 Issue](https://github.com/gyf2026/MemoBaton/issues/new/choose)（提交前请移除私人对话、令牌和配对链接）。安全漏洞请通过[私密渠道报告](SECURITY.md)。

<sub>MemoBaton 原名 Memophin（记忆豚），衍生自 Locket。基于 [Apache-2.0](LICENSE) 开源 · [NOTICE](NOTICE) · [THIRD_PARTY.txt](THIRD_PARTY.txt)</sub>
