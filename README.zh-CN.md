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

换个 AI 继续做同一件事，最麻烦的往往是把前面聊过的事再讲一遍。

比如，你在手机上让一个助手记住：“演示改到周四，现场没网。”回到电脑前，你问另一个助手：“周四演示前要准备什么？”只要你允许它读这条记录，它就能查到你当时的原话，提醒你提前断网试一遍。

你也可以自己翻看对话、查会议决定、勾掉做完的事。只想用这些功能，无需另外配置大模型或开启录音。

**Android · Windows · macOS · Docker · Linux**

- **数据放哪儿，你来选。** 一部安卓手机就能运行续记。也可以把它装在电脑或服务器上，让其他设备连过来。
- **开会时可以用手机录音。** 即使当时没网，恢复连接后也能补传。开启转写和整理后，可以按说话人回看原话，也可以只把会议摘要分享给助手。
- **每个助手能看什么、做什么，由你决定。** 比如，让 Muse 添加待办，让 Dots 只读待办。即使能读会议摘要，助手也要得到你的单独授权才能看逐字转写。

对于 AI 对话，续记只保存助手经你授权发来的内容，不会自动导入各个平台的全部聊天记录。

## 从 Claude 换到 Codex，怎么接着做？

假设你正在开发一款名为 **Field Notes** 的旅行日记应用。你已经把 Claude 和 Codex 都连到了续记。最初，你想把日记导出成 PDF，后来又改了主意。

> 改成导出 Markdown。所有照片都留在这台设备上。

1. **让 Claude 记下你的新要求。** 它把这段对话保存到 Field Notes 项目。
2. **Codex 接手开发。** 它读到格式变了，也看到照片仍须保留在本机。完成 Markdown 导出测试后，它把结果写回项目。
3. **再问 Claude：“导出功能做好了吗？”** 它可以查到 Codex 做了哪些改动、跑了哪些测试。你也能打开项目，自己核对当初的要求和结果。

![Field Notes 示例，查看需求纠正与另一位助手上报的结果](docs/assets/demo/handoff.zh-CN.gif)

以上是续记的实际界面。示例对话和测试数据是虚构的。

## 快速开始

**续记已经开源，可以自己部署。** 你可以用 [Docker Compose](#docker-compose) 启动，或[从源码安装](docs/GETTING_STARTED.md#其他部署方式)。也可以在 [ARM64 安卓手机](android/README.md)上运行。我们还没有在 GitHub 上发布桌面安装包。

装好后，打开控制台就能查看记录和管理待办。

- **想让助手帮你记？** 支持 OAuth 动态注册的客户端，填入续记的 HTTPS MCP 地址，在浏览器确认权限即可。其他客户端可以在「接入 Agent」里生成配置。[查看接入步骤](docs/AGENTS_GUIDE.md#接入助手)
- **想在另一台设备上用？** 确认它能访问你的中心，在「已连接设备」生成一次性链接，用安卓手机扫码，或在新设备上粘贴链接[完成配对](docs/GETTING_STARTED.md#手机和其他设备)。

登录页或桌面侧栏可切换 **English** 和 **简体中文**，浏览器会记住你的选择。

<details>
<summary>Mac 和 Windows 一键安装命令（首版发布后可用）</summary>

发布后，可在任意目录执行对应命令，从 GitHub 下载并运行安装脚本。Mac 安装后从「应用程序」打开 MemoBaton，Windows 使用桌面快捷方式。

**macOS 终端**

```sh
(installer=$(curl -fsSL https://github.com/gyf2026/MemoBaton/releases/latest/download/install-macos.sh) && /bin/bash -c "$installer")
```

**Windows PowerShell**

```powershell
& ([scriptblock]::Create((Invoke-RestMethod -UseBasicParsing -ErrorAction Stop https://github.com/gyf2026/MemoBaton/releases/latest/download/install-windows.ps1)))
```

[检查安装脚本、离线安装与更新](docs/GETTING_STARTED.md#桌面版安装)

</details>

### Docker Compose

没有源码时，可[下载 ZIP](https://github.com/gyf2026/MemoBaton/archive/refs/heads/main.zip) 并解压。**全新安装**时，在源码根目录运行以下命令，需要 Docker Compose 和 Linux 容器。首次构建会下载依赖。第二条命令会显示私密凭据，请在私人终端中执行，妥善保存，避免粘贴到对话或公开问题中。

```sh
docker compose -f rust/docker-compose.yml build
docker compose -f rust/docker-compose.yml run --rm memobaton-rust memobaton-server --data-dir /data pair-local --json
docker compose -f rust/docker-compose.yml up -d --wait
```

在运行 Docker 的设备上打开[桌面控制台](http://127.0.0.1:8766/)，用 `console_token` 的值登录。[移动网页](http://127.0.0.1:8766/mobile/)连接同一中心。后续启动只需最后一条命令。

> **授权前请留意**　助手有项目读取权限后，能看到获准来源下的所有项目和未归入项目的对话。给项目起不同的名字不能隔离数据。需要完全分开时，请使用不同的中心。不要把自己的管理令牌交给助手。

### 选一种适合你的部署方式

| 我想做什么 | 从这里开始 |
|---|---|
| 在电脑或服务器上运行中心 | [Docker 和独立服务安装](docs/GETTING_STARTED.md#安装与部署) · [macOS / Linux 脚本](rust/scripts/install-rust.sh) · [Windows 脚本](rust/scripts/install-rust.ps1) |
| 用托盘应用管理中心，按需录音 | [macOS 和 Windows 桌面伴侣](rust/desktop/README.md) · [打包步骤](docs/BUILD.zh-CN.md) |
| 用手机运行中心，或让手机连接已有中心 | [安卓版](android/README.md) · [移动网页与配对](docs/GETTING_STARTED.md#手机和其他设备) |
| 接入 Codex、Claude、Cursor 等助手 | [MCP、stdio、OAuth 和 HTTP 接入指南](docs/AGENTS_GUIDE.md#接入助手) |

## 在不同设备上使用同一个中心

<table>
<tr>
<td width="73%" valign="top"><img src="docs/assets/demo/desktop.zh-CN.png" alt="桌面控制台示例"></td>
<td width="27%" valign="top"><img src="docs/assets/demo/mobile.zh-CN.png" alt="移动界面示例"></td>
</tr>
</table>

- **找回当时的决定。** 搜索对话原文，看看一件事是谁提的、后来怎么改的、最后做到了哪一步。
- **回听会议。** Windows、Mac 和安卓手机都能录音。找到一段转写，点「回听本段」就能听到当时的原话。[录音指南](docs/RECORDING.zh-CN.md)
- **控制数据去向。** 分别授权项目、待办、活动和个人画像。接入的助手及外部模型服务可能收到你交给它们的内容。[隐私与配对](docs/README.md#隐私与授权)
- **备份数据。** 备份数据库时，记得另外保存登录凭据和录音原件。[备份与恢复](docs/GETTING_STARTED.md#备份与恢复)

手机和电脑连到同一个中心，就能看到同一份记录。如果两台设备各自运行了一个中心，记录会分开保存，目前不会自动同步。

## 参与开发

[架构与插件](docs/DEVELOPMENT.md#架构与插件) · [接口契约](docs/RUST_API_CONTRACT.md) · [测试流程](.github/workflows/test.yml) · [版本记录](CHANGELOG.md) · [贡献指南](CONTRIBUTING.md) · [安全问题反馈](SECURITY.md)

遇到问题，欢迎[提个 Issue](https://github.com/gyf2026/MemoBaton/issues/new/choose)，告诉我们你用的设备、版本、做了什么，以及哪里和预期不同。请先删掉私人对话、令牌和配对链接。安全问题请[私下报告](SECURITY.md)。

MemoBaton 原名 Memophin（记忆豚），衍生自 Locket。[Apache License 2.0](LICENSE) · [项目署名](NOTICE) · [第三方声明](THIRD_PARTY.txt)
