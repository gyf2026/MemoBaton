# MemoBaton

![MemoBaton](docs/assets/memobaton-icon.png)

换个助手，也能接着做。由你掌控的跨软件、跨设备记忆与工作交接。

[测试流程](.github/workflows/test.yml) · [发布流程](.github/workflows/release.yml) · [Apache-2.0](LICENSE) · [第三方声明](THIRD_PARTY.txt)

**MemoBaton（原 Memophin / 记忆豚，衍生自 Locket）当前以跨平台 Memo Core + Server（`memobaton-server`）为核心，配套正式 React 桌面 Web（`frontend/web`）、原生 Memo 桌面宿主（`rust/desktop`）、纯 Rust Android APK（`android/`）以及多阶段 Docker 镜像（`rust/Dockerfile`）。**

[English](README.md) · [Memo Core](rust/README.md) · [原生桌面宿主](rust/desktop/README.md) · [Android 宿主](android/README.md) · [桌面 Web UI](frontend/web/README.md) · [Memo API 契约](docs/RUST_API_CONTRACT.md)

[更新记录](CHANGELOG.md) · [贡献指南](CONTRIBUTING.md) · [安全说明](SECURITY.md) · [录音与多设备回看](docs/RECORDING.zh-CN.md) · [从源码构建](docs/BUILD.zh-CN.md) · [远程切页](docs/remote-snapshots.md)

## 架构总览

| 组件 | 目录 | 职责说明 |
|---|---|---|
| **Memo Core & Server** | `rust/`（`crates/memobaton-core`、`crates/memobaton-server`） | 唯一 Rust 后端 + SQLite，四类目 Agent 权限（`project` / `commitments` / `activity` / `profile`），MCP 策略与同步指引自动下发，无模型项目自动匹配（`repo`、`workspace_path`、`project_name`），`session_title`，永久删除 Agent 会话，可选大模型两阶段语音润色与场景整理，按来源保存记忆画像，声纹与人物上下文，混合检索，备份恢复，多客户端连接同一中心，资源包下载，MCP HTTP/stdio 与 Skill HTTP API |
| **共享 TypeScript SDK** | `frontend/shared/`（`@memobaton/shared`） | 供正式 Web 与 Mobile 复用的强类型客户端、适配器、配对工具与人物匹配 |
| **正式桌面 Web UI** | `frontend/web/` | React + TypeScript 控制台，支持跨月连续时间线、可展开/收起的项目与非项目 AI 会话（含长按多选删除）、人物与声纹一体化管理（语音/时间线标题显示匹配人物标签）以及三入口设备接入（`客户端` / `录音设备` / `浏览器访问` 一次性配对链接） |
| **移动 Web UI** | `frontend/mobile/` | 独立构建的 React + TypeScript 移动界面，内置于 [Android 宿主](android/README.md) WebView，同时支持手机浏览器与电脑浏览器通过 `/mobile/#pair=` / `/#pair=` 一次性链接配对并收藏免密回访 |
| **原生桌面伴侣宿主** | `rust/desktop/` | 独立 Cargo 工作区（macOS / Windows），提供前台 GUI 伴侣面板与系统托盘常驻、远端记忆中心在线状态探测、`cpal` CoreAudio/WASAPI 录音采集、SQLite 离线队列、声纹采样与系统 Keychain / Credential Manager 存储 |
| **Android 宿主（`rustOnly`）** | `android/` | Java 宿主，打包 `libmemobaton_rust_server.so`（`arm64-v8a`）、`assets/mobile` 与 `assets/web`，零 Python/Chaquopy 运行时，内置 Tailscale（`tsnet`）私网/Funnel 与局域网接入，支持本机/远端录音及 `memobaton://pair` 深链 |
| **Docker** | `rust/Dockerfile`、`rust/docker-compose.yml` | 多阶段构建 `memobaton-server` 与 `frontend/web/dist`、`frontend/mobile/dist`（构建上下文必须为仓库根目录 `.`） |
| **Agent Skills** | `skills/memobaton/`、`skills/memobaton-http/`、`skills/memobaton-admin/` | 面向 MCP 客户端、仅支持 HTTP 的客户端及远程管理 Agent 的便携指引 |

多个客户端可以连接同一记忆中心。独立中心之间暂不支持自动同步。

## 快速开始

### 1. Memo 服务端安装脚本（macOS / Linux / Windows）

使用独立的 Memo 服务端安装脚本，运行时无需任何开发工具（无需 Rust、Node 或 Python），升级时保留已有数据目录，使用 `--init` 时会把初始管理凭据安全写入受限权限文件 `<data-dir>/.secrets/bootstrap-owner-token.json`（绝不向 stdout/日志打印明文令牌），且默认使用 `8766` 端口、拒绝占用旧版 `8765` 端口。

**macOS / Linux：**

```bash
# 使用包含 memobaton-server、web-dist/、mobile-dist/ 及所需运行库 的预编译发布包目录安装
./install-rust.sh --bundle . --init

# 或在源码仓库根目录编译并安装
./rust/scripts/install-rust.sh --build --prefix "$HOME/.local/share/memobaton-rust" --bin-dir "$HOME/.local/bin" --init
```

常用参数：`--data-dir <DIR>`、`--port <PORT>`（不可为 `8765`）、`--backup-before-upgrade`、`--init`。

**Windows（PowerShell，`rust/scripts/install-rust.ps1`）：**

```powershell
# 使用包含 memobaton-server.exe、web-dist\ 和 mobile-dist\ 的预编译发布包目录安装
.\install-rust.ps1 -BundleDir . -Init

# 或在源码仓库根目录编译并安装
.\rust\scripts\install-rust.ps1 -Build -Prefix "$env:LOCALAPPDATA\MemoBatonRust" -Init
```

常用参数：`-DataDir <DIR>`、`-Port <PORT>`（不可为 `8765`）、`-BackupBeforeUpgrade`、`-Init`。

安装完成后运行生成的启动器（Unix 下为 `memobaton-rust`，Windows 下为 `%LOCALAPPDATA%\MemoBatonRust\run-memobaton-rust.ps1`），打开 `http://127.0.0.1:8766/`。

### 2. 从源码构建运行

```bash
# 构建正式桌面 Web UI
npm --prefix frontend/web ci
npm --prefix frontend/web run build
npm --prefix frontend/mobile ci
npm --prefix frontend/mobile run build

# 使用独立数据目录和端口构建并启动 Memo 服务端
cd rust
cargo build --release --locked --bin memobaton-server
./target/release/memobaton-server --data-dir ./dev-data pair-local --json
./target/release/memobaton-server --data-dir ./dev-data --port 8766 --web-dir ../frontend/web/dist --mobile-dir ../frontend/mobile/dist --require-token
```

> 请勿粘贴、提交或记录 `pair-local --json` 输出的明文令牌。

### 独立中心与 MCP OAuth

Mac 应用和 Android 中心已带 Web。若交付目录中有 `memobaton-server`、`web/index.html` 和 `assets/mobile/index.html`，在该目录运行以下命令。首行仅用于首次本机配对，请妥善保管输出的令牌。服务只监听回环，未开放公网。

```sh
./memobaton-server --data-dir ./hub-data pair-local --json
./memobaton-server --data-dir ./hub-data --host 127.0.0.1 --port 8766 --require-token \
  --web-dir ./web --mobile-dir ./assets/mobile
```

直接打开 `http://127.0.0.1:8766/oauth-consent` 应返回 HTTP 200。没有请求片段时，页面会提示“授权链接无效”，请从客户端发起实际授权。若发行包使用 `web-dist` 和 `mobile-dist`，将两个目录参数改为对应路径。权限确认需要启用 MCP HTTP 和令牌校验。

- 回环 HTTP 支持手动登记。只有明确公布的非回环 HTTPS 根地址才提供动态注册。远程 OAuth 客户端填写 `https://中心域名/mcp`，在浏览器登录同一中心并核对权限。公布地址不会自动配置 TLS。
- HTTPS 反向代理须保留原始 `Host`（含非默认端口），保护上游连接，同源转发 `/mcp`、`/.well-known/*`、`/oauth/*` 和 `/api/*`。同源还须托管当前 Web 和静态资源，直接访问 `/oauth-consent` 必须返回 Web 入口并禁止嵌入框架。仅代理 API 会使动态授权跳转失败。
- 若同源没有 Web，请手动登记已有非管理员身份，使用一次性确认码（`web_consent=false`）。此方式仅适用于手动登记，无法完成动态注册的授权。

### 3. Docker 部署（Memo 服务端 + 正式 Web UI）

Docker 构建上下文**必须**为仓库根目录（`.`）。首次在 `0.0.0.0` 启动前须先在同一数据卷初始化管理身份（fail-closed 鉴权保护）。

```bash
# 从仓库根目录直接构建镜像
docker build -f rust/Dockerfile -t memobaton-server:rust .

# 或使用独立的 Rust Compose 文件
docker compose -f rust/docker-compose.yml run --rm memobaton-rust \
  memobaton-server --data-dir /data pair-local --json
docker compose -f rust/docker-compose.yml up -d --build
```

默认仅监听回环地址 `http://127.0.0.1:8766/`（可通过 `MEMOBATON_PORT` 覆盖，旧版 `MEMOPHIN_PORT` 作为回退保留）。

### 4. 原生桌面宿主（`rust/desktop`）

```bash
# 构建并运行单元测试
npm --prefix frontend/web ci && npm --prefix frontend/web run build
npm --prefix frontend/mobile ci && npm --prefix frontend/mobile run build
cd rust/desktop
cargo test --locked

# 无头模式（CLI / SSH / CI）
cargo run --bin memobaton-desktop -- start --headless --port 8766 --control-port 0 --queue-flush-interval-secs 5

# 打包 macOS MemoBaton.app（可选 ZIP 与 SHA256SUMS）
./scripts/package-macos.sh --zip --arch arm64 --version 0.1.0

# 打包 Windows 便携 ZIP（含 SHA256SUMS.txt）
./scripts/package-windows.ps1 -Arch x64 -Version 0.1.0
```

完整参数（`--sign-identity`、`--headless`、`--control-port`、`--queue-flush-interval-secs` 等）与平台说明见 [rust/desktop/README.md](rust/desktop/README.md)。

### 5. Android `rustOnly` APK

需要 JDK 17、Android SDK 36/NDK（`27.2.12479018`）、Rust 目标 `aarch64-linux-android` 与 Node.js。

```bash
bash android/scripts/build_android_apk.sh --flavor rustOnly --build-type debug
# Release APK（未配置外部签名时输出未签名 release 包）
bash android/scripts/build_android_apk.sh --flavor rustOnly --build-type release
```

`rustOnly` APK 同时包含 `assets/mobile`、正式 `assets/web`（运行时解压并传给 `--web-dir`）以及 `lib/arm64-v8a/libmemobaton_rust_server.so`，不含任何 Chaquopy/Python 运行时，并支持 `memobaton://pair` 配对深链。详见 [android/README.md](android/README.md)。

## 核心能力

- **跨 Agent 接续与 MCP 自动下发**：
  - `report` 直接接受 `session_id`、`message_id`、`turn.user` / `turn.reply` 及可选的 `session_title`、`repo`、`workspace_path`、`project_name`，无需在每轮对话手动编写摘要或结构化 `items`。
  - 项目识别支持精确 `project_id`、归一化 Git 仓库指纹、同 `device_id` 工作区路径与已确认别名；未启用大模型时也能在携带元数据时自动归属并注册项目。
  - 四类目权限（`project` / `commitments` / `activity` / `profile`）及上报/同步策略（逐轮关键节点、定时上报、历史补报）在 MCP `initialize` 与无状态调用中自动下发刷新。
  - `recall`、`get_handoff`、`list_agent_conversations`、`query_facts`、`list_todos`、`create_todo`、`update_todo`、`get_evidence` 严格执行服务端令牌身份与项目/来源隔离；主人可彻底删除已上报的 Agent 会话。
- **语音、人物与时间线**：
  - 可选两阶段语音整理（单来源润色 + 跨设备场景归并）自动引用人物备注、别名与声纹档案；匹配到的人物标签（含本人 `我`）直接显示在语音整理、我的时间线、今天和详情页标题上。
  - 跨月时间线默认连续展示已加载记录，不再被月份边界截断，支持长按多选批量操作与按设备查看原始录音。
- **三入口一次性配对**：
  - 「已连接设备 → 接入新设备」提供 **客户端**（手机/电脑 App）、**录音设备**（仅上传录音）与 **浏览器访问**（复用一次性 `#pair=` 链接，内置 **手机浏览器链接** `/mobile/#pair=` 与 **电脑浏览器链接** `/#pair=` 切换；配对后收藏干净网址即可免密回访）。
- **MCP 与 Skill 传输**：
  - 支持 Streamable HTTP（`POST /mcp`）、stdio 桥接（`memobaton-server stdio --url <url>`，凭据通过 `MEMOBATON_TOKEN` 传入，兼容 `MEMOPHIN_TOKEN`）与无状态 Skill HTTP（`/api/skill/*`）。
  - 使用 `memobaton-server connect --url http://127.0.0.1:8766/mcp --client codex --transport http` 生成不含明文令牌的客户端配置模板。
- **资源包、录音与备份**：
  - `POST /api/admin/resources/download` 支持 `.part` 流式下载与 HTTP `Range`/`206` 断点续传、SSRF 校验、磁盘空间预检、SHA-256 + Ed25519 验签及 `active`/`previous` 原子切换。
  - `GET /api/recordings/{id}/audio` 仅对主人或本人管理设备流式返回 WAV（支持 `Accept-Ranges: bytes`）；`DELETE /api/recordings/{id}` 需 `X-MemoBaton-Admin: 1` 并原子删除音频与关联转写。
  - `memobaton-server backup` 通过 `VACUUM INTO` 生成排除 `.secrets/` 的校验快照，`restore` 仅恢复至全新目录。

## 当前边界与验证状态

- **[OAuth](docs/RUST_API_CONTRACT.md#mcp-oauth-clients)** 访问和刷新凭据在服务重启后失效。用原 Client ID 重新连接并授权。没有 Web 时，主人可为原手动登记的客户端重发一次码。
- **签名与商店发布**：发版工作流支持可选签名密钥（macOS 使用 `MACOS_SIGN_IDENTITY`，缺省为 ad-hoc `-`；Android 使用 `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`，缺失时回退输出已验证的未签名 release APK）。目前尚未配置应用商店发布或 Windows Authenticode 代码签名。
- **Windows 原生桌面真机验证**：Win32 FFI（`Cred*W`、`Reg*W`、`Shell_NotifyIconW`、`ConsentStore`、`WASAPI` 采集）在正式发布前仍需在隔离的真实 Windows 机器上完成实测。
- **可选 ML/ASR 插件**：插件注册声明不代表本地模型已安装；`insights` 默认关闭，`voiceprint` 在缺失模型时返回 `missing_dependency`，`semantic` 未就绪时自动回退至 FTS5/LIKE。

## CI/CD 与本地验证

`.github/workflows/` 工作流说明：
- **`test.yml`**：主流程验证 Rust 跨平台技术栈（`rust-core-and-server` 覆盖 Linux/macOS/Windows、`rust-desktop` 覆盖 macOS/Windows、`frontend`、`android-pure-rust`、`docker-smoke`）。
- **`release.yml`**：由 `v*` 标签或 `workflow_dispatch` 触发，构建跨平台 `memobaton-server` 归档包（Linux `x86_64`、macOS `arm64`/`x64`、Windows `x64`）、原生 `rust/desktop` 桌面包、Android `rustOnly` release APK 与 `SHA256SUMS.txt`，推送标签或手动填写标签时发布到 GitHub Releases。手动运行时留空标签即可仅构建。
- **`web-package.yml`**：将正式 `frontend/web/dist` 打包为 `memobaton-web-<build>.zip`，附带 `web-package.json`、`index.json` 与 `SHA256SUMS.txt`。

本地验证命令：

```bash
# Memo Core & Server
cd rust
cargo test --locked
cargo build --locked
python3 scripts/test_handoff_transports.py
uv run --no-project --with mcp==2.3.0 python scripts/test_mcp_sdk.py
python3 scripts/verify_install_recovery.py --bin target/debug/memobaton-server
python3 scripts/xplat_rust_verify.py --bin target/debug/memobaton-server

# 原生桌面宿主
cd ../rust/desktop && cargo test --locked

# 前端工作区
cd ../..
npm --prefix frontend/web ci
npm --prefix frontend/mobile ci
npm --prefix frontend/shared test
npm --prefix frontend/web test && npm --prefix frontend/web run typecheck && npm --prefix frontend/web run build
npm --prefix frontend/mobile test && npm --prefix frontend/mobile run typecheck && npm --prefix frontend/mobile run build

# Android rustOnly JVM 单测
cd android && ./gradlew :app:testDebugUnitTest
```

## 许可证

[Apache License 2.0](LICENSE) · [贡献指南](CONTRIBUTING.md) · [安全说明](SECURITY.md)
