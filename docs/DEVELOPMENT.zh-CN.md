# 架构与插件开发指南

[English](DEVELOPMENT.md) · [文档中心](README.zh-CN.md) · [贡献指南](../CONTRIBUTING.md) · [API 接口契约](RUST_API_CONTRACT.md)

## 整体架构

```mermaid
flowchart TB
  Clients["AI 客户端\n（MCP HTTP · stdio · OAuth · Skill）"] --> Server["memobaton-server\n（axum HTTP · 权限策略 · 工具集）"]
  Web["frontend/web（桌面网页）"] --> Server
  Mobile["frontend/mobile（移动网页与 WebView）"] --> Server
  Server --> Core["memobaton-core\n（SQLite · 接力 · 检索 · 整理 · 插件）"]
  DesktopHost["rust/desktop\n（macOS / Windows 宿主与采集）"] --> Server
  AndroidHost["android\n（ARM64 宿主、tsnet 与离线队列）"] --> Server
```

| 目录 | 职责 |
|---|---|
| `rust/` | 主 Cargo 工作区：`memobaton-core` 与 `memobaton-server`（[README](../rust/README.md)） |
| `rust/desktop/` | 独立 Cargo 工作区：macOS 与 Windows 桌面伴侣（[README](../rust/desktop/README.md)） |
| `frontend/shared/` | 共享 TypeScript SDK（`@memobaton/shared`）、适配层与公共 UI |
| `frontend/web/` | 正式桌面 Web 控制台（[README](../frontend/web/README.md)） |
| `frontend/mobile/` | 正式移动 Web 界面（浏览器与 Android WebView 共用） |
| `android/` | 纯 Rust ARM64 Android 宿主（`rustOnly`，[README](../android/README.md)） |
| `firmware/` | 实验性 ESP32 采集固件参考 |
| `skills/` | 可移植的 MCP 与 HTTP Agent Skill |
| `website/` | 产品静态官网（[README](../website/README.md)） |

## 一次接力在代码里怎么流转

1. 助手通过 Streamable HTTP MCP、[stdio 桥接](../rust/crates/memobaton-server/src/stdio.rs)或 HTTP Skill 发起连接。[配置生成器](../rust/crates/memobaton-server/src/connect.rs)负责输出不含明文令牌的模板。
2. [服务端](../rust/crates/memobaton-server/src/api.rs)校验调用方身份，[工具处理](../rust/crates/memobaton-server/src/tools.rs)与[权限策略](../rust/crates/memobaton-server/src/policy.rs)执行类目与来源范围限制。
3. `report` 上报获准的用户原话、公开答复与稳定的会话 / 消息 ID。[项目匹配](../rust/crates/memobaton-core/src/projects.rs)归一化仓库与工作区，[核心库](../rust/crates/memobaton-core/src/)幂等写入 SQLite。
4. 下一位助手调用 `get_handoff`，由[接力模块](../rust/crates/memobaton-core/src/handoff.rs)返回受控的历史原话采样、需求与进展，并附分页游标用于补查。上报回执本身不会修改正式待办状态。

## 扩展内置能力与插件

内置插件在 [plugin_contract.rs](../rust/crates/memobaton-core/src/plugin_contract.rs) 与 [plugins.rs](../rust/crates/memobaton-core/src/plugins.rs) 中注册（随 Core 编译）：

1. 优先确认现有组件能否复用。新增能力时声明 ID、依赖、权限与执行位置（可参考 `transcription` 或 `semantic`）。
2. 系统差异通过 [host.rs](../rust/crates/memobaton-core/src/host.rs) 适配，模型资源通过 [resources.rs](../rust/crates/memobaton-core/src/resources.rs) 管理。保证无麦克风、无模型、无外部服务时基础接力仍可用。
3. 独立追踪 **enabled**、**installed**、**loaded** 和 **running_workers**，通过 `effective_state` 与 `last_error` 暴露故障。覆盖缺依赖、低功耗、停用重开与重启场景。
4. 所有授权判断留在服务端。公开接口变动时同步更新 [RUST_API_CONTRACT.md](RUST_API_CONTRACT.md)、共享 SDK 和双端前端。

## 运行验证与测试

执行安装恢复检查前请先构建双端前端。在 `rust/` 目录运行：

```sh
export MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD=1
cargo test --locked
cargo build --locked
python3 scripts/test_handoff_transports.py
uv run --no-project --with mcp==2.3.0 python scripts/test_mcp_sdk.py
python3 scripts/xplat_rust_verify.py --bin target/debug/memobaton-server
```

macOS 上可另跑 `python3 scripts/verify_install_recovery.py --bin target/debug/memobaton-server`；Linux 上按 [test.yml](../.github/workflows/test.yml) 先准备运行库。前端、桌面和 Android 测试命令见[贡献指南](../CONTRIBUTING.md)。

## 发布工作流

- [release.yml](../.github/workflows/release.yml)：自动构建多平台服务端包（Linux x86_64、macOS arm64/x64、Windows x64）、桌面伴侣（macOS arm64/x64、Windows x64）与 Android ARM64 APK。手动留空 `tag` 仅构建不发布；推送 `v*` 标签或填写标签会发布带 `SHA256SUMS.txt` 的 GitHub Release。
- [web-package.yml](../.github/workflows/web-package.yml)：构建带版本的桌面网页资源包。
- [website.yml](../.github/workflows/website.yml)：构建并校验文档与官网；推送到 GitHub Pages 需在 `main` 分支手动勾选发布。

分发二进制产物前请核对许可证、签名与校验和。未配置 `MACOS_SIGN_IDENTITY` 时 macOS 使用临时签名；未配置 Android 签名密钥时生成未签名 release APK。
