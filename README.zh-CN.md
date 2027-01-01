<p align="center">
  <img src="docs/assets/banner.zh-CN.svg" width="100%" alt="MemoBaton">
</p>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="docs/AGENTS_GUIDE.md#接入助手">接入助手</a> ·
  <a href="docs/README.md#中文文档">使用文档</a> ·
  <a href="website/README.md">官网本地预览</a> ·
  <a href="LICENSE">Apache 2.0</a>
</p>

# 用哪个 AI，记忆都归你。

**MemoBaton（续记）｜由你掌控，简单易用的个人记忆与上下文中心。**

> 让记忆归你所有，让上下文随你延续。

把你想保留的 AI 对话、会议决定和待办集中起来。手机上记录，电脑上继续。数据存在哪里、允许哪些助手读写，都由你决定。

**接入后，像平时一样说话就行。** 告诉助手“请记住，演示提前到周四，仍要支持离线运行”。确认记录已保存后，下次问“演示前还要测什么？”获授权的助手就能查到改期记录和离线要求。基础接续无需额外的大模型或麦克风。

**Android · Windows · macOS · Docker · Linux**

- **你选在哪里保存。** 安卓手机、Windows 和 Mac 都能独立运行中心。也可以把中心部署在 Linux 服务器或 Docker 上，让手机和电脑连接到它。
- **你决定哪些现实记录能成为上下文。** 手机录音可以交给远端中心转写和整理。配置好相应功能后，你可以让助手参考会议摘要。读取逐字转写需要单独授权。
- **你决定每个助手能做什么。** 例如，允许 Muse 添加待办，让 Dots 读取待办。若希望 Dots 结合你的作息安排日程，再授权它读取相应来源的个人画像。

请为每个助手[单独配置连接和权限](docs/AGENTS_GUIDE.md#接入助手)。中心只接收接入端按授权实际提交的内容，不会自动导入各平台的全部历史。

## 一次接续是怎样发生的

假设你正在开发一款名为 **Field Notes** 的旅行日记。最初，你想把日记导出成 PDF，后来又改了主意。

> 改成导出 Markdown。所有照片都留在这台设备上。

1. **Claude 记下纠正。** 你授权它把这次需求和公开回复保存到 Field Notes 项目。
2. **Codex 接手开发。** 它读到格式变了，也看到照片仍须保留在本机。完成 Markdown 导出测试后，它把结果写回项目。
3. **Claude 回读结果。** 你再问进展时，它可以对照需求原话和测试结果回答。是否验收，由你决定。

![Field Notes 示例，查看需求纠正与另一位助手上报的结果](docs/assets/demo/handoff.zh-CN.gif)

演示在真实界面中使用虚构对话和测试数字。每位助手都需要接入并实际调用工具。助手没有分享过的对话，中心无法自行读取。

## 快速开始

1. **选一台设备。** [ARM64 安卓手机](android/README.md)就能独立运行中心。Mac 或 Windows 可用下方桌面安装命令。首版发布前，可直接使用 [Docker Compose](#docker-compose) 或[从源码构建](docs/GETTING_STARTED.md#其他部署方式)。
2. **按需接入助手。** 支持 OAuth 动态注册的客户端只需填入中心的 HTTPS MCP 地址，在浏览器确认权限。其他客户端从「接入 Agent」生成配置。[试着保存并接续一条决定](docs/AGENTS_GUIDE.md#第一次接续)。
3. **按需添加设备。** 确认新设备能访问中心后，在「已连接设备」生成一次性链接。用安卓手机扫码，或在可信设备上粘贴链接完成[配对](docs/GETTING_STARTED.md#手机和其他设备)。

登录页或桌面侧栏可切换 **English** 和 **简体中文**，浏览器会记住你的选择。

### 一条命令安装桌面版

首个桌面版公开发布后，在任意目录执行对应命令即可从 GitHub 下载并运行安装脚本，无需克隆仓库。Mac 安装后从「应用程序」打开 MemoBaton，Windows 使用桌面快捷方式。

**macOS 终端**

```sh
(installer=$(curl -fsSL https://github.com/gyf2026/MemoBaton/releases/latest/download/install-macos.sh) && /bin/bash -c "$installer")
```

**Windows PowerShell**

```powershell
& ([scriptblock]::Create((Invoke-RestMethod -UseBasicParsing -ErrorAction Stop https://github.com/gyf2026/MemoBaton/releases/latest/download/install-windows.ps1)))
```

[检查安装脚本、离线安装与更新](docs/GETTING_STARTED.md#桌面版安装)

### Docker Compose

没有源码时，可[下载 ZIP](https://github.com/gyf2026/MemoBaton/archive/refs/heads/main.zip) 并解压。**全新安装**时，在源码根目录运行以下命令，需要 Docker Compose 和 Linux 容器。首次构建会下载依赖。第二条命令会显示私密凭据，请在私人终端中执行，妥善保存，避免粘贴到对话或公开问题中。

```sh
docker compose -f rust/docker-compose.yml build
docker compose -f rust/docker-compose.yml run --rm memobaton-rust memobaton-server --data-dir /data pair-local --json
docker compose -f rust/docker-compose.yml up -d --wait
```

在运行 Docker 的设备上打开[桌面控制台](http://127.0.0.1:8766/)，用 `console_token` 的值登录。[移动网页](http://127.0.0.1:8766/mobile/)连接同一中心。后续启动只需最后一条命令。

点击「接入 Agent」，为两个助手分别授权。先给第一个助手项目写入权，给第二个助手项目读取权，再按[第一次接续](docs/AGENTS_GUIDE.md#接入助手)检查第二个助手能否找到你刚才的要求。

> **授权前请注意** · 项目读取权覆盖允许来源中的全部项目和非项目助手对话。项目 ID 用于选择上下文。需要独立数据边界时，请使用不同的中心。切勿把主人凭据填入助手配置。

### 选一种适合你的部署方式

| 我想做什么 | 从这里开始 |
|---|---|
| 在电脑或服务器上运行中心 | [Docker 和独立服务安装](docs/GETTING_STARTED.md#安装与部署) · [macOS / Linux 脚本](rust/scripts/install-rust.sh) · [Windows 脚本](rust/scripts/install-rust.ps1) |
| 用托盘应用管理中心，按需录音 | [macOS 和 Windows 桌面伴侣](rust/desktop/README.md) · [打包步骤](docs/BUILD.zh-CN.md) |
| 用手机运行中心，或让手机连接已有中心 | [Android ARM64 宿主](android/README.md) · [移动网页与配对](docs/GETTING_STARTED.md#手机和其他设备) |
| 接入 Codex、Claude、Cursor 等助手 | [MCP、stdio、OAuth 和 HTTP 接入指南](docs/AGENTS_GUIDE.md#接入助手) |

## 在不同设备上使用同一个中心

<table>
<tr>
<td width="73%" valign="top"><img src="docs/assets/demo/desktop.zh-CN.png" alt="桌面控制台示例"></td>
<td width="27%" valign="top"><img src="docs/assets/demo/mobile.zh-CN.png" alt="移动界面示例"></td>
</tr>
</table>

- **追溯决定。** 搜索历史对话，核对待办依据和执行结果。上报进展后，待办仍需显式更新状态。
- **补充现实中的信息。** 桌面伴侣和 Android 支持按需录音、离线排队。配好相应组件后，可以转写语音、标记说话人、在时间线上回看。[录音指南](docs/RECORDING.zh-CN.md)
- **控制数据去向。** 分别授权项目、待办、活动和个人画像。接入的助手及外部模型服务可能收到你交给它们的内容。[隐私与配对](docs/README.md#隐私与授权)
- **保留可恢复的副本。** 备份 SQLite，另行规划凭据和录音原件的保存。[备份与恢复](docs/GETTING_STARTED.md#备份与恢复)

多个客户端可以使用同一个中心。独立中心之间暂不自动同步。

## 接下来关注什么

- **跨助手接续**。验证更多客户端能否找回用户最后一次纠正，并带回可核对的执行结果。
- **设备可靠性**。继续验证 Windows 录音、Android 后台续传和断线恢复。

## 参与开发

[架构与插件](docs/DEVELOPMENT.md#架构与插件) · [接口契约](docs/RUST_API_CONTRACT.md) · [测试流程](.github/workflows/test.yml) · [版本记录](CHANGELOG.md) · [贡献指南](CONTRIBUTING.md) · [安全问题反馈](SECURITY.md)

欢迎在其他助手上复现第一次接续、验证 Windows 和 Android 真机录音，或改进安装文档。反馈时请注明平台、版本和脱敏后的复现步骤。安全问题请通过私下渠道报告。

MemoBaton 原名 Memophin（记忆豚），衍生自 Locket。[Apache License 2.0](LICENSE) · [项目署名](NOTICE) · [第三方声明](THIRD_PARTY.txt)
