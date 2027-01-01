# Architecture & Plugin Development

[中文版](DEVELOPMENT.zh-CN.md) · [Documentation](README.md) · [Contributing](../CONTRIBUTING.md) · [API Contract](RUST_API_CONTRACT.md)

## Architecture overview

```mermaid
flowchart TB
  Clients["AI Clients\n(MCP HTTP · stdio · OAuth · Skill)"] --> Server["memobaton-server\n(axum HTTP · policy · tools)"]
  Web["frontend/web (Desktop)"] --> Server
  Mobile["frontend/mobile (Web & WebView)"] --> Server
  Server --> Core["memobaton-core\n(SQLite · handoff · search · organizer · plugins)"]
  DesktopHost["rust/desktop\n(macOS / Windows host & capture)"] --> Server
  AndroidHost["android\n(ARM64 host, tsnet & offline queue)"] --> Server
```

| Directory | Purpose |
|---|---|
| `rust/` | Primary Cargo workspace: `memobaton-core` and `memobaton-server` ([README](../rust/README.md)) |
| `rust/desktop/` | Independent Cargo workspace for the macOS & Windows companion ([README](../rust/desktop/README.md)) |
| `frontend/shared/` | Shared TypeScript SDK (`@memobaton/shared`), adapters, and UI primitives |
| `frontend/web/` | Official desktop Web console ([README](../frontend/web/README.md)) |
| `frontend/mobile/` | Official mobile Web UI (browser & Android WebView) |
| `android/` | Pure-Rust ARM64 Android host (`rustOnly`) ([README](../android/README.md)) |
| `firmware/` | Experimental ESP32 capture firmware references |
| `skills/` | Portable MCP and HTTP Agent Skills |
| `website/` | Static product landing page ([README](../website/README.md)) |

## Follow a handoff through the code

1. An assistant connects via Streamable HTTP MCP, the [stdio bridge](../rust/crates/memobaton-server/src/stdio.rs), or HTTP Skill. The [client generator](../rust/crates/memobaton-server/src/connect.rs) emits token-free config templates.
2. The [server](../rust/crates/memobaton-server/src/api.rs) authenticates the caller. [Tool handlers](../rust/crates/memobaton-server/src/tools.rs) and [policy](../rust/crates/memobaton-server/src/policy.rs) enforce category and source permissions.
3. A `report` stores the approved user turn, public reply, and stable session/message IDs. [Project matching](../rust/crates/memobaton-core/src/projects.rs) resolves repos and workspaces. [Core](../rust/crates/memobaton-core/src/) persists records in SQLite with idempotent retries.
4. The next assistant calls `get_handoff`. [Handoff logic](../rust/crates/memobaton-core/src/handoff.rs) returns a bounded sample of original turns, requirements, and progress with cursors for gaps. A report never mutates task status on its own.

## Extend a built-in capability

Capabilities are registered in [plugin_contract.rs](../rust/crates/memobaton-core/src/plugin_contract.rs) and [plugins.rs](../rust/crates/memobaton-core/src/plugins.rs) (compiled into Core):

1. Check if an existing component covers your use case. For a new capability, define its ID, dependencies, permissions, and execution location (compare `transcription` or `semantic`).
2. Bind OS-specific behavior through [host.rs](../rust/crates/memobaton-core/src/host.rs) and model downloads through [resources.rs](../rust/crates/memobaton-core/src/resources.rs). Keep core handoffs working without optional microphones, models, or external APIs.
3. Track **enabled**, **installed**, **loaded**, and **running_workers** independently. Surface errors via `effective_state` and `last_error`. Test missing dependencies, low power, disable/re-enable, and restart.
4. Keep all access decisions on the server. Update [RUST_API_CONTRACT.md](RUST_API_CONTRACT.md), `@memobaton/shared`, and both frontends when public behavior changes.

## Run verification checks

Build both frontends before running install-recovery checks. From `rust/`:

```sh
export MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD=1
cargo test --locked
cargo build --locked
python3 scripts/test_handoff_transports.py
uv run --no-project --with mcp==2.3.0 python scripts/test_mcp_sdk.py
python3 scripts/xplat_rust_verify.py --bin target/debug/memobaton-server
```

On macOS, also run `python3 scripts/verify_install_recovery.py --bin target/debug/memobaton-server`. On Linux, stage the runtime first as shown in [test.yml](../.github/workflows/test.yml). See [CONTRIBUTING.md](../CONTRIBUTING.md) for frontend, desktop, and Android test commands.

## Release workflows

- [release.yml](../.github/workflows/release.yml): Builds server archives (Linux x86_64, macOS arm64/x64, Windows x64), desktop companions (macOS arm64/x64, Windows x64), and the Android ARM64 APK. Leaving the manual `tag` input empty runs a dry build without publishing; pushing a `v*` tag or specifying a tag publishes a GitHub Release with `SHA256SUMS.txt`.
- [web-package.yml](../.github/workflows/web-package.yml): Builds versioned desktop Web assets.
- [website.yml](../.github/workflows/website.yml): Builds and checks docs and the static website; publishing to GitHub Pages requires a manual dispatch on `main`.

Before distributing binaries, verify licenses, signatures, and checksums. macOS uses ad-hoc signing unless `MACOS_SIGN_IDENTITY` is configured; Android produces an unsigned release APK unless signing secrets are configured.
