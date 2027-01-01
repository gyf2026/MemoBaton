# MemoBaton Memo Core

MemoBaton（原 Memophin / 记忆豚）让不同软件里的 Agent 按授权共享记忆、待办和工作上下文。本目录包含跨平台 Memo Core 与 `memobaton-server`。旧版 Python 安装脚本、旧版控制台和 Electron 桌面托管服务仅作参考，不能用于安装或升级 Memo 后端。

This workspace contains the cross-platform Memo Core and `memobaton-server`. Use a dedicated data directory and an unused port (default `8766`; never `8765`). Existing `memophin.sqlite3` databases, `MEMOPHIN_*` env vars, and `X-Memophin-*` headers remain supported as compatibility fallbacks.

完整 HTTP / MCP / Skill / SDK 接口契约见 [RUST_API_CONTRACT.md](../docs/RUST_API_CONTRACT.md)。

[录音处理与恢复](../docs/RECORDING.zh-CN.md) · [构建与部署](../docs/BUILD.zh-CN.md) · [版本与验证](../CHANGELOG.md)

独立中心、设备宿主和网页可分开部署。上传回执只确认接收。识别、单来源整理及跨设备比较分开执行，超时与失败处理各自独立。部署后分别检查 HTTP 接收、识别模型和自动整理配置。Windows 服务安装脚本安装桌面和移动 Web。

**运行入口与安装 / Runtime entry points**

- 独立安装脚本：[install-rust.sh](scripts/install-rust.sh)（macOS / Linux）与 [install-rust.ps1](scripts/install-rust.ps1)（Windows），运行时零开发工具依赖，升级保留数据目录。
- 服务通过 `--web-dir <path>`（或环境变量 `MEMOBATON_WEB_DIR`）直接托管正式 [桌面 Web UI](../frontend/web/README.md) 静态产物。
- 另用 `--mobile-dir <path>` 或 `MEMOBATON_MOBILE_DIR` 指向移动 Web 的 dist 目录，同源入口为 `/mobile/`，共享 `/api/`。也可将可信构建放在服务程序旁的 `mobile-dist/`。缺少移动产物时该入口返回 404。详见[移动交付与设备配对](../docs/RUST_API_CONTRACT.md#mobile-web-delivery-and-device-pairing)。
- 容器使用本目录 [Dockerfile](Dockerfile) 与 [docker-compose.yml](docker-compose.yml)（构建上下文必须为仓库根目录 `.`）。空数据卷启动 `0.0.0.0` 前须先初始化管理身份并启用令牌鉴权。不要记录或分享配对输出。
- `pair-local` 供受信任的本机宿主准备控制台和录音凭据，不签发跨设备一次性邀请链接。

## 实现与调用边界

- [共享 Core](crates/memobaton-core/src)包含存储、授权、项目识别、语义检索、项目整理、规则、备份恢复、资源包下载与验签、运维状态和[插件注册](crates/memobaton-core/src/plugins.rs)。注册声明不能证明对应模型已安装或任务可运行（例如 `insights` 默认关闭，`voiceprint` 在未安装模型时返回 `missing_dependency`，`semantic` 未配置时自动回退 FTS5/LIKE）。
- [服务入口](crates/memobaton-server/src/main.rs)与 [HTTP 路由](crates/memobaton-server/src/api.rs)包含状态、管理、项目与进展、待办、录音播放与删除、记忆 CRUD/恢复、规则、资源包下载、健康与审计、设备、声纹、连接模板、备份同步、MCP 和 Skill。使用 `POST /mcp` 的 `tools/list` 或 `GET /api/skill/tools` 发现工具，用当前身份核对权限。Skill 支持 `POST /api/skill/tools/{tool_name}` 和 `POST /api/skill/call`。实际参数和行为见[工具实现](crates/memobaton-server/src/tools.rs)。
- [共享 SDK](../frontend/shared)、[桌面 Web](../frontend/web)、[移动界面](../frontend/mobile)、[原生桌面宿主](../rust/desktop/README.md)与 [Android 宿主](../android/README.md)分别处理接口、交互与设备能力。

## 跨 Agent 接续（原文优先）

- MCP HTTP 访问 `/mcp`。运行 `memobaton-server connect --url http://127.0.0.1:<端口>/mcp [--client <name>] [--transport <http|stdio>]` 输出客户端模板（支持 `codex`、`claude_desktop`、`claude_code`、`cursor`、`kiro`、`windsurf`、`openclaw`、`skill_http`，永不读取或内嵌明文令牌）。stdio 客户端调用 `memobaton-server stdio --url <地址>`，由宿主注入 `MEMOBATON_TOKEN`（兼容 `MEMOPHIN_TOKEN`）。桥接进程只访问选定 HTTP 后端，允许 HTTPS、本机回环 HTTP 和可信局域网私有 IP 的 HTTP，拒绝重定向。局域网须主动开启并使用令牌认证。HTTP 明文传输令牌和记忆内容，公网必须使用 HTTPS。Skill 使用 HTTP。SDK 的 `context` 访问 `POST /api/context/{tool_name}`，无需启用外部 Agent 插件。
- 每个 Agent 使用独立令牌，按需授予 `project:read`、`project:write`、`commitments:read` 和 `commitments:write`。项目读取权覆盖允许来源的所有项目与非项目 Agent 对话。`project_id` 用于选择上下文，不能隔离项目。通过 `get_my_permissions` 核对类目、来源和工具。录音摘要和转写需要单独授权。
- **纯对话上报**：`report` 使用稳定的 `session_id`、`message_id`，日常只需传入 `turn.user` 和面向用户的公开 `turn.reply`（`turn.source` 可选，默认 `"original"`；不含思考过程、reasoning/thinking、文件内容和带凭据链接），两者各限 100000 个 Unicode 字符。**不再要求** Agent 在常规上报时编写摘要、`items` 或 `topic_key`；结构化 `items` 仅作可选补充。`occurred_at` 应记录真实事件时间，缺失时按 `received_at` 回退（标注 `time_source: "received_at_fallback"`）；旧时间补报不会挤掉最新对话。
- **最近 N 轮、Session 接续与服务端身份过滤**：`recall(mode="recent"|"dialogue"|"user_inputs")` 支持 `order: "asc"|"desc"`、`recent_turns`、`since`、`until`、`session_id` 和 `agent`（底层通过 `effective_ts_us` 复合索引和 keyset 分页实现 `O(limit)` 内存查询）。`agent` 严格匹配服务端绑定令牌身份（本地 `agent:<id>`、同步后的远端 `remote:<instance_id>:<source>` 或本地 `tokens.name`），绝不采信客户端自报描述。`get_handoff` 与 `GET /api/projects/{id}` 支持可选 `agent`/`session_id`，显式区分 `session_context` 与 `project_shared`（项目共享摘要、任务与会话列表），无摘要时顶层 `unorganized_turns` 仍准确统计可见未整理原文数。`list_agent_conversations` 与 `GET /api/projects/{id}/sessions` 支持查项目全部会话、指定 `agent` 会话或跨 Agent 按 `session_id` 查询历史。
- **项目匹配与管理**：`POST /api/projects/resolve` 与 `resolve_entity` 按优先级匹配：（1）精确 `project_id`；（2）归一化 Git 仓库指纹（跨设备/目录/分支）；（3）同 `device_id` 归一化工作区路径；（4）已确认别名（无仓库冲突）。不同仓库的同名项目绝不误合并。支持项目重命名、手动绑定、事务性合并与撤销（`POST /api/projects/merges/{id}/undo`）。
- **语义 / 混合检索与项目整理**：`GET /api/memories/search?q=...&hybrid=true`（支持 `since`、`until`、`date`、`cursor`）在 `semantic` 启用且就绪时用 RRF 融合 FTS5 与向量结果并返回 `search_mode: "hybrid" | "fts5" | "like"`，关闭或低功耗暂停时自动卸载模型并回退 FTS5/LIKE。`PUT /api/admin/plugins/semantic/config` 的可选 `api_key` / `clear_api_key` 仅写入 `.secrets/` 隔离文件，不落入 SQLite。`POST /api/projects/{id}/organize` 使用后台 LLM 仅基于原文增量生成 `project_summaries`（不输入结构化待办，按实际发送给模型的 UTF-8 字节批次推进水位线），永不覆盖 `manual_notes` 或原始材料；失败保留旧摘要。删除或恢复已整理材料会直接令受影响的自动摘要失效（保留 `manual_notes`），下次整理从剩余有效原文重新生成；读取时对任何未失效的越权/已删除摘要仍 fail-closed 返回 `summary_status: "restricted_fallback"`。
- **Session 待办归属与预览**：待办版本历史保留创建关联（`created_material_id`）和执行结果关联（`result_material_id`），原 Session 可见自己提出事项的最终状态，执行 Session 可见自己关联的工作，项目进度按待办 ID 去重不重复创建。会话列表返回 `title`、`first_user_preview` 与 `latest_user_preview`。
- **资源包流式下载（`POST /api/admin/resources/download`）**：要求管理员鉴权与 `X-MemoBaton-Admin: 1`。使用 `.part` 暂存文件执行流式 HTTP/HTTPS 下载，支持 `Range`/`206` 断点续传（含 `Content-Range` 偏移校验）、`200 OK` 全量重下、`416` 重置 `.part`、DNS/IP SSRF 防护（回环地址仅由服务端 `MEMOBATON_RESOURCE_ALLOW_LOOPBACK` 环境变量放行）、磁盘空间预检、字节上限、流式 SHA-256 校验、Ed25519 验签与 `active`/`previous` 原子切换，失败时保留上一可用版本。
- **录音音频播放与联动删除**：
  - `GET /api/recordings/{id}/audio`：以 `Content-Type: audio/wav` 与 `Accept-Ranges: bytes` 流式输出录音，支持 RFC 9110 单段 `Range`（`206 Partial Content` / `416`）、`no-store` 与 `nosniff`。仅允许已认证的 owner 和本人管理配对回放。外部 `transcript:read` 只授权转写文本，普通 admin 和项目令牌也无法下载原音（403）。授权后仍校验路径，文件缺失或路径不安全返回 404。
  - `DELETE /api/recordings/{id}`：要求 `X-MemoBaton-Admin: 1`（兼容 `X-Memophin-Admin: 1`），本人来源需 `delete:own`，跨来源需 `admin` + `delete:any`（或 `owner`）。事务性删除关联 `segments`、FTS、向量、队列与 `audio` 记录后安全移除 WAV 文件（音频文件已缺失时优雅处理不留孤儿行），并写入审计日志 `recording.delete`。
- **数据格式与目录边界（`rust-v2`）**：新建库会在 `app_kv` 标记 `core.data_format_version = "rust-v2"`。新版试用请使用独立新数据目录（`--data-dir <new-dir>`）；旧库原地保留、不自动删除。
- **软删除、恢复与修订**：普通记忆、事实与材料支持软删除和恢复（`DELETE /api/memories/{id}`、`POST /api/memories/{id}/restore`、`delete_fact`、`delete_material`、`restore_material`）。已删除记录从接续摘要、检索、证据与项目整理中排除。普通记忆的 `memory_history`、`update_memory` 和 `revert_memory` 限 owner，修改前先读取版本。
- **规则、健康与运维**：通过 `/api/admin/rules` 管理 `project_organize`、`voice_summarize` 与 `mcp_guidance`（乐观版本控制与历史记录，永不扩展令牌权限）。`/api/admin/health` 与 `/api/admin/audit` 提供告警响应（ack/snooze）和审计日志。`/api/admin/listening/pause`、`/api/admin/devices` 和 `/api/admin/voiceprint` 管理监听暂停、设备白名单和声纹状态。
- **连接管理、策略与 OAuth**：`/api/admin/tokens` 支持创建、查看、撤销、更新范围（`PATCH /api/admin/tokens/{id}`）和轮换密钥（`POST /api/admin/tokens/{id}/rotate`，保持范围不变）。`/api/admin/connections/options` 和 `/api/admin/connections/config` 返回无明文令牌的配置模板。管理员通过 `/api/admin/agents/policy` 管理指引规则，支持 `memobaton://policy/zh` 和 `memobaton://instructions/zh` 等 MCP 资源。[MCP OAuth](../docs/RUST_API_CONTRACT.md#mcp-oauth-clients) 支持回环和已公布的 HTTPS 根地址，服务重启后需重新授权。
- **备份与恢复**：备份（`POST /api/admin/backups/create` / `memobaton-server backup`）使用 `VACUUM INTO` 生成一致快照，校验完整性与无明文密钥，不复制 `.secrets/`。恢复（`memobaton-server restore`）只写入全新目录，绝不覆盖现有数据，恢复后需重新授权。
- 手机上传前通过 `GET /api/instance` 核对目标，向 `/api/recordings?client=phone` 提交时带 `X-MemoBaton-Instance-Id`。管理 HTTP 写入要求 `X-MemoBaton-Admin: 1`。历史记录永不授予执行权。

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

## CLI 常用命令

```sh
memobaton-server --data-dir /path/to/data --port 8766 --web-dir /path/to/web-dist --require-token
memobaton-server connect --url http://127.0.0.1:8766/mcp [--client codex] [--transport http]
memobaton-server stdio --url http://127.0.0.1:8766/mcp
# 仅数据库，单独恢复后无法播放原录音
memobaton-server backup --out /path/to/backups
# 数据库及有效录音，缺失或无法核对的录音会阻止备份
memobaton-server backup --include-audio --out /path/to/backups
memobaton-server restore --from /path/to/backups/<file>.sqlite3 --to /path/to/new-dir
memobaton-server doctor [--json]
```

## 本机验证 / Local checks

从仓库根目录进入 Rust 工作区，使用 Cargo、Python 3 和 `uv`。默认验证使用临时数据和本机空闲端口。

```sh
cd rust
cargo test --locked
cargo build --locked
python3 scripts/test_handoff_transports.py
uv run --no-project --with mcp==2.3.0 python scripts/test_mcp_sdk.py
python3 scripts/verify_install_recovery.py --bin target/debug/memobaton-server
python3 scripts/xplat_rust_verify.py --bin target/debug/memobaton-server
```

手动调试也请独立建库并限定回环访问，使用 `--require-token`。不要共用现有数据库或导入真实凭据。本机脚本不能证明跨设备可达、外部客户端接续成功或真机录音已通过。

### Independent organizer rules

The bundled [schema 1 rules](crates/memobaton-core/src/memory_rules.json) are also the template for future updates. Copy the file, increase the edition, edit the text, and run from this directory.

```sh
node scripts/pack-rules.mjs /path/to/next.json /secure/path/ed25519.pem > /path/to/rules.json
```

Run the signer on the publishing machine only. Keep its private Ed25519 PEM outside the repository and clients. The tool prints the raw public key in hex to stderr. Publish the signed file as `rules.json` on the latest GitHub release of `gyf2026/MemoBaton-Rules`. The center verifies SHA-256 and the pinned Ed25519 signature for both downloads and local imports. Administrators can explicitly override `MEMOBATON_RULES_PUBLIC_KEY` (32 bytes in hex) or `MEMOBATON_RULES_URL` (fixed HTTPS file URL without credentials, query, fragment or redirects) before startup.

The owner can request a manual check. Automatic checks share a 24-hour cache within each running center. Checking only previews an update. Applying it requires an explicit owner action. The preceding package and embedded defaults remain available for rollback. Custom rules survive package switches.

Only prompt data can change this way. Output validation, source isolation, authorization, model execution and recording remain code responsibilities. See the [shared contract](../docs/RUST_API_CONTRACT.md#organizer-rule-updates).
