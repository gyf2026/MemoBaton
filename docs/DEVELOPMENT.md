# Architecture and plugin development

[Documentation](README.md) · [架构与插件](#架构与插件) · [Contribution guide](../CONTRIBUTING.md) · [API contract](RUST_API_CONTRACT.md)

## Follow a handoff through the code

1. An assistant connects through HTTP MCP, the [stdio bridge](../rust/crates/memobaton-server/src/stdio.rs) or HTTP Skill. The [client generator](../rust/crates/memobaton-server/src/connect.rs) produces configuration templates.
2. The [server](../rust/crates/memobaton-server/src/api.rs) authenticates the caller. [Tool handlers](../rust/crates/memobaton-server/src/tools.rs) and [policy](../rust/crates/memobaton-server/src/policy.rs) determine what the caller can discover and do.
3. A `report` carries the approved user turn, public reply and stable session and message IDs. [Project matching](../rust/crates/memobaton-core/src/projects.rs) can use repository and workspace metadata. [Core](../rust/crates/memobaton-core/src/) persists the record in SQLite. A duplicate retry must reuse its identifiers.
4. The next assistant calls `get_handoff`. The [handoff implementation](../rust/crates/memobaton-core/src/handoff.rs) returns a bounded history sample, requirements and progress. Use the advertised cursors to fill material gaps. A report does not change a task's status.

| Layer | Where to work |
|---|---|
| Primary Rust workspace | [Core and server](../rust/README.md) · [recovery](../rust/crates/memobaton-core/src/recovery.rs) |
| Web and mobile | [Shared client](../frontend/shared/src/client.ts), [adapters](../frontend/shared/src/adapters.ts) and [UI](../frontend/shared/ui/) · [Web](../frontend/web/) · [Mobile](../frontend/mobile/) |
| Host integrations | [Independent desktop workspace](../rust/desktop/README.md) · [Android Java and Rust host](../android/README.md) |
| Deployment | [Dockerfile](../rust/Dockerfile) · [Compose](../rust/docker-compose.yml) · [source build guide in Chinese](BUILD.zh-CN.md) |
| Product website | [Local preview and static build](../website/README.md) |

## Extend a built-in capability

Start with the [plugin contract](../rust/crates/memobaton-core/src/plugin_contract.rs) and [registry](../rust/crates/memobaton-core/src/plugins.rs). The registry is compiled into Core. Adding a new implementation currently involves a source change and rebuild.

1. Decide whether an existing component can provide the behavior. For a new capability, define its ID, requirements, permissions and execution location. Compare `transcription` or `semantic` in the registry.
2. Bind platform-specific behavior to the [host capabilities](../rust/crates/memobaton-core/src/host.rs). Keep the hub usable without optional microphones, models or external providers. For model assets, use the [resource manager](../rust/crates/memobaton-core/src/resources.rs).
3. Track **enabled**, **installed**, **loaded** and **running_workers** separately. Check `effective_state` and `last_error` when diagnosing a feature that is enabled but unavailable. Test missing dependencies, low power, disable, re-enable and restart.
4. Keep access decisions on the server. Update the [API contract](RUST_API_CONTRACT.md), shared SDK and both UI entry points when the public behavior changes. Cover denied requests, source filtering, retries and revocation. Never send sample user data to a provider without authorization.

## Run the checks

Use the [contribution checklist](../CONTRIBUTING.md) for frontend, desktop and Android commands. Build both frontends before the recovery check. For server tests, start at the repository root. Use Python 3 and uv for the transport checks.

```sh
cd rust
export MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD=1
cargo test --locked
cargo build --locked
python3 scripts/test_handoff_transports.py
uv run --no-project --with mcp==2.3.0 python scripts/test_mcp_sdk.py
python3 scripts/xplat_rust_verify.py --bin target/debug/memobaton-server
```

On macOS, also run `python3 scripts/verify_install_recovery.py --bin target/debug/memobaton-server` from `rust/`. On Linux, follow the runtime staging step in the [test workflow](../.github/workflows/test.yml) before that command. For local browser development, use an isolated data directory and set an explicit proxy target following the [Web guide](../frontend/web/README.md).

The [release workflow](../.github/workflows/release.yml) builds server archives, desktop packages and Android APKs. Leave the manual tag field empty for a build without publication. A pushed `v*` tag or explicit tag input can publish a release. The [web package workflow](../.github/workflows/web-package.yml) builds versioned desktop Web resources.

Before distributing binaries, check their licenses, signatures and checksums. macOS uses ad-hoc signing unless a signing identity is configured. Android falls back to an unsigned release APK without signing credentials. Verify microphone permissions, background behavior, startup and playback on real hardware.

---

## 架构与插件

一次接续由多个客户端连接同一个中心完成。助手通过 MCP HTTP、stdio 桥或 HTTP Skill 发起请求。[服务端](../rust/crates/memobaton-server/src/api.rs)核对身份与权限，[核心](../rust/crates/memobaton-core/src/)将获准的用户原话、公开答复和来源信息保存在 SQLite。重试要复用会话和消息 ID。后续助手通过 `get_handoff` 读取需求、进展和有限历史，再按需补查。上报回执与正式待办状态分开处理。

[桌面网页](../frontend/web/)和[移动网页](../frontend/mobile/)独立构建，复用[共享 SDK](../frontend/shared/src/)和[界面模块](../frontend/shared/ui/)。[桌面伴侣](../rust/desktop/README.md)使用独立 Cargo 工作区。[Android 宿主](../android/README.md)由 Java 适配设备能力，打包 Rust 服务程序、双端网页和运行库。

### 扩展内置能力

1. 先读[插件契约](../rust/crates/memobaton-core/src/plugin_contract.rs)和[注册表](../rust/crates/memobaton-core/src/plugins.rs)。优先复用现有组件。新增实现要声明依赖、权限和执行位置，修改源码后重新构建。
2. 平台差异交给[宿主](../rust/crates/memobaton-core/src/host.rs)，模型交给[资源管理](../rust/crates/memobaton-core/src/resources.rs)。没有模型、麦克风或外部服务时，中心仍应能接续对话。
3. 分别核对启用、安装、加载和后台执行情况。检查依赖缺失、低电量、停用、重启与恢复。外部处理必须经过用户授权。
4. 权限由服务端决定。公开接口变化时同步更新[契约](RUST_API_CONTRACT.md)、SDK 和双端界面。覆盖来源限制、撤权、拒绝与重复请求。

### 验证与发版

从[源码构建](BUILD.zh-CN.md)和[贡献指南](../CONTRIBUTING.md)开始，再按[测试命令](#run-the-checks)验证跨接口接续、安装与恢复。前端开发使用隔离数据目录和明确的代理地址。手动运行[发布工作流](../.github/workflows/release.yml)时，留空标签可只构建。推送 `v*` 标签或手动填写标签可能发布版本。分发前核对许可、签名和校验和。正式录音、后台调度、开机启动和播放仍应在目标设备验证。
