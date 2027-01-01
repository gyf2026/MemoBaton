# 安装与部署指南

[English](GETTING_STARTED.md) · [文档中心](README.zh-CN.md) · [接入 AI 助手](AGENTS_GUIDE.zh-CN.md)

只需要部署**一个中心**，之后把手机、电脑和所有 AI 助手都连向它即可。下面按使用场景选择最适合你的方式。

## 选择部署方式

| 部署方式 | 适合场景 | 自带网页界面 | 支持本机录音 |
|---|---|---|---|
| **桌面伴侣**（macOS / Windows） | 日常个人主力使用，带托盘常驻与管理面板 | 是（桌面 + 移动） | 是 |
| **Android APK**（ARM64） | 直接用手机当独立中心，或作为随身录音机 | 是（桌面 + 移动） | 是（后台离线队列） |
| **Docker Compose** | 家庭服务器、NAS、VPS 与隔离环境部署 | 是（桌面 + 移动） | 可远程配对录音端 |
| **独立服务端** | 不想装 Docker 的 Linux / macOS / Windows 服务器 | 是（桌面 + 移动） | 可远程配对录音端 |

默认服务端口为 `8766`（安装脚本保留 `8765`）。核心记忆与接力功能无需额外配置大模型 API Key。

## 桌面版安装

桌面伴侣内置 `memobaton-server`、桌面与移动双端网页、系统托盘常驻以及可选的本机录音；也可以只作为远程录音端配对到另一台中心。

在任意终端执行一条命令即可安装或更新。更新前请先退出 MemoBaton，原有数据和配置会自动保留。

**macOS 终端**（Apple 芯片 / Intel）

```sh
(installer=$(curl -fsSL https://github.com/gyf2026/MemoBaton/releases/latest/download/install-macos.sh) && /bin/bash -c "$installer")
```

**Windows PowerShell**（x64，PowerShell 5.1+）

```powershell
& ([scriptblock]::Create((Invoke-RestMethod -UseBasicParsing -ErrorAction Stop https://github.com/gyf2026/MemoBaton/releases/latest/download/install-windows.ps1)))
```

- **macOS：** 安装后在「应用程序」打开 **MemoBaton**（目录不可写时自动安装到 `~/Applications`）。
- **Windows：** 安装后双击桌面上的 **MemoBaton** 快捷方式（程序位于 `%LOCALAPPDATA%\Programs\MemoBaton`）。

脚本会自动从 [GitHub Releases](https://github.com/gyf2026/MemoBaton/releases/latest) 核对 `SHA256SUMS.txt`。运行前也可审阅 [install-macos.sh](../rust/desktop/scripts/install-macos.sh) 与 [install-windows.ps1](../rust/desktop/scripts/install-windows.ps1)。

### 离线安装

从 Releases 下载对应平台的桌面 ZIP 与 SHA-256 校验值（或按[源码构建指南](BUILD.zh-CN.md)自行打包），再传入脚本：

```sh
bash rust/desktop/scripts/install-macos.sh --archive ./MemoBaton-macos-arm64.zip --sha256 EXPECTED_SHA256
```

```powershell
.\rust\desktop\scripts\install-windows.ps1 -Archive .\MemoBaton-windows-0.1.0-x64.zip -Sha256 EXPECTED_SHA256
```

## Android 应用（ARM64）

前往 [GitHub Releases](https://github.com/gyf2026/MemoBaton/releases/latest) 下载 ARM64 APK（或参考 [android/README.md](../android/README.md) 从源码构建）。

- **独立中心模式：** 直接在手机上运行完整 Rust + SQLite 服务。进入「更多 → 网络管理」可按需开启局域网或内置 Tailscale 访问，让电脑连过来。
- **远程客户端与录音机模式：** 扫码配对到已有中心，在手机上浏览记忆、管理待办，并使用后台离线录音队列自动补传。

## Docker Compose

需要支持 Linux 容器的 Docker 与 Compose v2+。全新安装时，在仓库根目录运行：

```sh
docker compose -f rust/docker-compose.yml build
docker compose -f rust/docker-compose.yml run --rm memobaton-rust memobaton-server --data-dir /data pair-local --json
docker compose -f rust/docker-compose.yml up -d --wait
```

第二步会输出包含 `console_token` 的主人凭据，请妥善保存，切勿粘贴到对话或公开位置。随后在宿主机浏览器打开 [http://127.0.0.1:8766/](http://127.0.0.1:8766/) 登录。

- **暂停 / 恢复：** `docker compose -f rust/docker-compose.yml stop` / `start`
- **健康检查：** `docker compose -f rust/docker-compose.yml exec -T memobaton-rust memobaton-server --data-dir /data doctor --json`
- **修改端口：** 设置环境变量 `MEMOBATON_PORT`（如需部署多套完全独立的实例，还须同时更改容器名与数据卷名，避免复用 `memobaton-rust` 和 `memobaton-rust-data`）。
- **升级：** 拉取新代码重新构建，保留数据卷即可（除非确定删数据，否则不要执行 `down -v`）。

## 独立服务端

从 [GitHub Releases](https://github.com/gyf2026/MemoBaton/releases/latest) 下载预编译服务端包，校验解压后执行：

- **macOS / Linux：** `./install-rust.sh --bundle . --init`
- **Windows：** `.\install-rust.ps1 -BundleDir . -Init`

如需从源码直接构建（需准备 Git、Node.js 24 与 npm、稳定版 Rust/Cargo 及本机编译工具；Linux 另需 Bash、curl、tar、bzip2 和 sha256sum）：

**macOS 或 Linux**

```sh
./rust/scripts/install-rust.sh --build --prefix "$HOME/.local/share/memobaton-rust" --init
"$HOME/.local/share/memobaton-rust/bin/memobaton-rust"
```

**Windows PowerShell**（需 MSVC 构建工具）

```powershell
.\rust\scripts\install-rust.ps1 -Build -Prefix "$env:LOCALAPPDATA\MemoBatonRust" -Init
& "$env:LOCALAPPDATA\MemoBatonRust\run-memobaton-rust.ps1"
```

全新安装时，`--init` / `-Init` 会将初始凭据写入 `<数据目录>/.secrets/bootstrap-owner-token.json`。首次登录使用其中的 `console_token`，后续启动直接运行启动器即可。

## 验证首次登录

1. 打开[桌面控制台](http://127.0.0.1:8766/)，使用 `console_token` 登录（桌面伴侣可直接一键打开）。
2. 确认[移动网页](http://127.0.0.1:8766/mobile/)也能正常访问同一中心。
3. 未登录请求 `/api/status` 返回 `401` 属于正常保护行为。
4. 接下来前往[接入 AI 助手](AGENTS_GUIDE.zh-CN.md)为每位助手签发独立权限——不要把主人 `console_token` 交给助手。

## 配对其他设备

想在手机、平板或另一台电脑上访问你的中心：

1. **确保网络可达：**
   - 默认 Docker 端口仅监听 `127.0.0.1`。家庭可信局域网内可暴露私网地址，或通过 Tailscale / 反向代理接入。
   - 桌面版和 Android 宿主可在「网络管理」中直接开关局域网或 Tailscale。
   - 公网或不信任网络务必使用 **HTTPS**。
2. **生成一次性链接：** 在控制台打开「已连接设备 → 接入新设备」，按需选择「客户端」「录音设备」或「浏览器访问」（桌面 / 移动），将二维码或 `#pair=` 链接交给自己的可信设备。
3. **收藏干净网址：** 配对成功后收藏去掉 `#pair=` 片段的网址。管理链接拥有完整主人权限，如过期或疑遭泄露请立即重新签发。

## 备份与恢复

默认备份包含 SQLite 数据库及配套 `.meta.json`。如需一并备份当前有效录音，加上 `--include-audio`。凭据目录（`.secrets/`）不会进入备份，请另行妥善保管。

**备份运行中的 Docker 中心：**

```sh
docker compose -f rust/docker-compose.yml exec -T memobaton-rust memobaton-server --data-dir /data backup --out /data/backups
docker compose -f rust/docker-compose.yml cp memobaton-rust:/data/backups ../memobaton-backups
```

**恢复到全新目录并验证：**

```sh
memobaton-server restore --from /path/to/backup.sqlite3 --to /path/to/new-directory
memobaton-server --data-dir /path/to/new-directory doctor --json
```

`restore` 绝不会覆盖已有目录。先通过 `doctor` 核对无误后再切换正式服务。
