# Install and run MemoBaton

[Documentation](README.md) · [安装与部署](#安装与部署) · [Connect assistants](AGENTS_GUIDE.md)

**New to MemoBaton?** Start with one device. An [ARM64 Android phone](../android/README.md) can host a hub on its own. On Mac or Windows, use the [desktop installer](#desktop-app). Before the first release, [Docker](#docker-compose) or a [source build](#standalone-server) works without a desktop package. Once the hub is running, [connect an assistant](AGENTS_GUIDE.md#grant-access) and ask it to save a decision. You can [pair another device](#devices) later. No extra language model is needed for basic handoffs.

Choose one installation method. You need one hub, even if several assistants or devices use it. Only the source build and Docker commands require the repository root. Pick an unused port. The default is `8766` and the installers reserve `8765`.

## Desktop app

The desktop companion includes the server and both web interfaces. It can also connect to an existing hub. Quit the app before updating. The installer leaves hub data and preferences in place and does not launch the app automatically.

After the first public desktop release, run one command from any directory. It downloads and executes the [macOS](../rust/desktop/scripts/install-macos.sh) or [Windows](../rust/desktop/scripts/install-windows.ps1) installer from the [latest release](https://github.com/gyf2026/MemoBaton/releases/latest). Review the script before running it. It checks the matching ZIP against the release’s `SHA256SUMS.txt`.

**macOS Terminal**

```sh
(installer=$(curl -fsSL https://github.com/gyf2026/MemoBaton/releases/latest/download/install-macos.sh) && /bin/bash -c "$installer")
```

**Windows PowerShell**

```powershell
& ([scriptblock]::Create((Invoke-RestMethod -UseBasicParsing -ErrorAction Stop https://github.com/gyf2026/MemoBaton/releases/latest/download/install-windows.ps1)))
```

- **macOS** · Apple silicon or Intel. Open MemoBaton in Applications. The installer uses `~/Applications` when the system directory is not writable or a user copy exists.
- **Windows x64** · PowerShell 5.1 or later. The app installs under `%LOCALAPPDATA%\Programs\MemoBaton` and creates a shortcut on your desktop.

**Offline or before the first public release** · Use a trusted desktop ZIP from [desktop packaging](../rust/desktop/README.md) and its 64-character SHA-256. Replace the sample filename and digest below. Local macOS builds write `SHA256SUMS`, and local Windows builds write `.zip.sha256`. Leave the ZIP intact.

```sh
bash rust/desktop/scripts/install-macos.sh --archive ./MemoBaton-macos-arm64.zip --sha256 EXPECTED_SHA256
```

```powershell
.\rust\desktop\scripts\install-windows.ps1 -Archive .\MemoBaton-windows-1.0.0-x64.zip -Sha256 EXPECTED_SHA256
```

## Docker Compose

Use Docker with Linux containers and Compose v2 or later. On a fresh installation run the [three quick-start commands](../README.md#quick-start) in a private terminal. The image includes the server, both Web interfaces and the Linux speech runtime. Keep `pair-local --json` output private. The `console_token` grants owner access.

The Compose file uses the fixed container name `memobaton-rust` and volume `memobaton-rust-data`. If those names already exist, check the existing deployment before initializing. Setting `MEMOBATON_PORT` changes only the host port. For a separate test instance, give the container and volume separate names as well.

```sh
docker compose -f rust/docker-compose.yml ps
docker compose -f rust/docker-compose.yml exec -T memobaton-rust memobaton-server --data-dir /data doctor --json
```

The container should be healthy. Use `docker compose -f rust/docker-compose.yml stop` to pause and `docker compose -f rust/docker-compose.yml start` to resume. Preserve the named volume when upgrading. Avoid `down -v` unless you intend to delete the data.

## Standalone server

From source, install Git, Node.js 24 with npm, stable Rust with Cargo and a native build toolchain. Linux also needs Bash, curl, tar, bzip2 and sha256sum for staging the supported CPU runtime. The installer builds both interfaces and the server. An installed bundle runs without these development tools.

**macOS or Linux** · Run from the source root.

```sh
./rust/scripts/install-rust.sh --build --prefix "$HOME/.local/share/memobaton-rust" --init
"$HOME/.local/share/memobaton-rust/bin/memobaton-rust"
```

**Windows** · Run in PowerShell from the source root with the MSVC build tools available.

```powershell
.\rust\scripts\install-rust.ps1 -Build -Prefix "$env:LOCALAPPDATA\MemoBatonRust" -Init
& "$env:LOCALAPPDATA\MemoBatonRust\run-memobaton-rust.ps1"
```

**Prebuilt server archive** · If you have a server bundle, verify its checksum and extract it first. From the extracted directory run `./install-rust.sh --bundle . --init` or `.\install-rust.ps1 -BundleDir . -Init` instead of building. Use the launcher path printed by the installer. A source ZIP is different from a platform bundle.

On a fresh install, `--init` or `-Init` writes credentials to `<data-dir>/.secrets/bootstrap-owner-token.json`. The default data directory is `data` under the chosen prefix. Read the file privately, store the credentials securely and use the `console_token` value for the first login. Only use the launcher on subsequent starts.

## Verify the first login

1. On the server computer, open [the console](http://127.0.0.1:8766/) and enter the console token. Use your chosen port if it differs. Check that [the mobile interface](http://127.0.0.1:8766/mobile/) also opens.
2. Before signing in, an anonymous request to `/api/status` should return `401` on a token-protected hub. A successful login should let you open the management screens.
3. [Connect two assistants](AGENTS_GUIDE.md) using separate grants. Do not give assistants the console token.

## Devices

Use **Connected devices → Add device**. Choose a client for a native app, a recorder for upload-only access, or browser access for a one-time desktop or mobile link. Confirm the grant before redemption. A management invitation conveys owner privileges. Bookmark the clean URL after pairing, never the invitation.

The default Docker binding accepts connections only from the host. A phone needs a reachable private route or HTTPS endpoint. On a native host, explicitly enable the desired network interface. For a container, set up a trusted reverse proxy or configure a deliberate port binding with authentication. Saving an address in settings does not create a route or configure TLS. Private HTTP carries credentials and content in cleartext. Use HTTPS for public access.

Only a trusted device should receive a management invitation. If a link expires or has already been used, issue a fresh one. [Pairing details](RUST_API_CONTRACT.md#mobile-web-delivery-and-device-pairing) · [Android networking](../android/README.md)

## Backup

For a running Compose hub, run the following before upgrading. Add `--include-audio` to the backup command to include active recordings. The default snapshot contains the database only.

```sh
docker compose -f rust/docker-compose.yml exec -T memobaton-rust memobaton-server --data-dir /data backup --out /data/backups
docker compose -f rust/docker-compose.yml cp memobaton-rust:/data/backups ../memobaton-backups
```

Keep the copied directory outside the source tree in protected storage. Keep the SQLite file and its matching `.meta.json` together. The backup excludes credential directories. Keep a separate recovery plan for those credentials. Test restore into a **new** directory with the standalone server binary. Replace the example paths with your actual files.

```sh
memobaton-server restore --from /path/to/backup.sqlite3 --to /path/to/new-directory
memobaton-server --data-dir /path/to/new-directory doctor --json
```

Check the restored data before switching the live deployment. [Recovery details](RUST_API_CONTRACT.md#36-backups)

---

## 安装与部署

[中文文档](README.md#中文文档) · [接入助手](AGENTS_GUIDE.md#接入助手)

**第一次使用？** 选一台设备就够了。一部 [ARM64 安卓手机](../android/README.md)就能运行中心，Mac 和 Windows 可以使用[桌面安装脚本](#桌面版安装)。首版发布前可用 [Docker 或源码构建](#其他部署方式)。启动后先[接入助手](AGENTS_GUIDE.md#接入助手)，请它保存一条决定，再到中心核对。需要跨端使用时再[配对其他设备](#手机和其他设备)。基础接续无需额外配置大模型。

在一台可信设备上选择一种安装方式。只有源码构建和 Docker 部署需要从仓库根目录运行。默认使用 `8766`，安装脚本保留 `8765`。如要更换端口，Docker 部署设置 `MEMOBATON_PORT`，独立服务安装时使用 `--port` 或 `-Port`。

### 桌面版安装

首个桌面版公开发布后，在任意目录执行一条命令即可安装，无需先下载源码。命令会从 [GitHub 最新发布页](https://github.com/gyf2026/MemoBaton/releases/latest)下载并执行脚本。运行前可查看 [Mac 脚本](../rust/desktop/scripts/install-macos.sh)和 [Windows 脚本](../rust/desktop/scripts/install-windows.ps1)。脚本会校验桌面 ZIP 的 SHA-256。更新时请先退出 MemoBaton，再执行相同命令。中心数据会保留。

**macOS 终端**

```sh
(installer=$(curl -fsSL https://github.com/gyf2026/MemoBaton/releases/latest/download/install-macos.sh) && /bin/bash -c "$installer")
```

**Windows PowerShell**

```powershell
& ([scriptblock]::Create((Invoke-RestMethod -UseBasicParsing -ErrorAction Stop https://github.com/gyf2026/MemoBaton/releases/latest/download/install-windows.ps1)))
```

- **macOS**　支持 Apple 芯片和 Intel。安装后在 Finder 的「应用程序」中打开 MemoBaton。系统目录不可写或用户目录已有副本时，安装到 `~/Applications`。
- **Windows x64**　使用 PowerShell 5.1 或更高版本。程序位于 `%LOCALAPPDATA%\Programs\MemoBaton`，安装后双击桌面上的 MemoBaton 快捷方式。
- **离线安装或尚未发布首版**　按[离线命令示例](#desktop-app)传入未解压的桌面 ZIP 和来自可信构建的 64 位十六进制 SHA-256。Mac 从打包目录的 `SHA256SUMS` 读取 ZIP 对应值，Windows 查看同名 `.zip.sha256`。源码包和独立服务端包不适用。

### 其他部署方式

**Docker Compose**　使用 Linux 容器模式和 Compose v2 或更新版本。全新安装时，按[快速开始](../README.zh-CN.md#快速开始)构建、初始化并启动。第二条命令会在终端输出凭据，私下保存。运行 `docker compose -f rust/docker-compose.yml ps` 查看健康状态。停用时用 `stop`，恢复时用 `start`。请保留数据卷，`down -v` 会删除卷内数据。

默认容器名为 `memobaton-rust`，卷名为 `memobaton-rust-data`。若已存在同名资源，先核对原部署。只改端口不能隔离数据。多实例还须分别设置容器名和卷名。

**独立服务**　准备 Git、Node.js 24、npm、稳定版 Rust、Cargo 和本机编译工具。Windows 需 MSVC 工具，Linux 还需 Bash、curl、tar、bzip2 和 sha256sum。按上方[分平台命令](#standalone-server)安装和启动。若使用已编译的服务端包，请先验证校验和并解压，再在解压目录执行 `./install-rust.sh --bundle . --init` 或 `.\install-rust.ps1 -BundleDir . -Init`。源码压缩包需先构建。

全新安装时，独立服务脚本将凭据写入 `<数据目录>/.secrets/bootstrap-owner-token.json`，默认数据目录为安装目录下的 `data`。私下保存凭据，在宿主机打开[桌面控制台](http://127.0.0.1:8766/)，输入 `console_token` 的值。以后只需运行启动器。还可核对[移动网页](http://127.0.0.1:8766/mobile/)是否可用。令牌保护开启时，匿名请求 `/api/status` 返回 `401` 属于正常行为。

## 手机和其他设备

在「已连接设备 → 接入新设备」选择客户端、录音设备或浏览器访问。浏览器可选电脑或手机链接。管理邀请包含完整主人权限，只交给本人可信设备。配对成功后收藏清除凭据的网址。过期或已使用的邀请需要重新签发。

默认 Docker 端口只在宿主机可见。手机需要能到达的私网入口或 HTTPS 地址。原生宿主需主动开启相应监听。容器可在保留鉴权的前提下配置可信反向代理或指定网络接口。保存地址不会自动开通网络或配置 TLS。局域网 HTTP 会明文传送令牌与数据，公网必须使用 HTTPS。[Android 网络说明](../android/README.md)

## 备份与恢复

升级前先执行上方[备份命令](#backup)。默认备份只有数据库，需要录音原件时加 `--include-audio`。将数据库和配套的 `.meta.json` 文件一起转移到源码目录之外的受保护位置。备份不含凭据目录，另行保管凭据。用独立服务程序恢复到全新目录，核对 `doctor` 结果和恢复内容后再切换服务。[源码构建与宿主打包](BUILD.zh-CN.md)
