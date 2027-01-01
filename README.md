# MemoBaton

![MemoBaton](docs/assets/memobaton-icon.png)

Switch assistants. Pick up where you left off. Self-hosted memory and cross-agent context handoff across apps and devices.

[Tests](.github/workflows/test.yml) · [Release workflow](.github/workflows/release.yml) · [Apache-2.0](LICENSE) · [Third-party notices](THIRD_PARTY.txt)

**MemoBaton (formerly Memophin / 记忆豚, derived from Locket) runs as a cross-platform Memo Core + Server (`memobaton-server`) paired with the official React Web UI (`frontend/web`), a native Memo desktop host (`rust/desktop`), a `rustOnly` Android APK (`android/`), and a multi-stage Docker image (`rust/Dockerfile`).**

[中文说明](README.zh-CN.md) · [Memo Core](rust/README.md) · [Native Desktop](rust/desktop/README.md) · [Android Host](android/README.md) · [Desktop Web UI](frontend/web/README.md) · [Memo API Contract](docs/RUST_API_CONTRACT.md)

[Changes](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [Recording guide (中文)](docs/RECORDING.zh-CN.md) · [Clean builds (中文)](docs/BUILD.zh-CN.md) · [Remote sessions (中文)](docs/remote-snapshots.md)

## Architecture

| Component | Path | Purpose |
|---|---|---|
| **Memo Core & Server** | `rust/` (`crates/memobaton-core`, `crates/memobaton-server`) | Single Rust backend + SQLite, 4-category Agent permissions (`project` / `commitments` / `activity` / `profile`), automatic MCP policy & sync-guidance delivery, non-LLM project auto-matching (`repo`, `workspace_path`, `project_name`), `session_title`, permanent Agent session deletion, optional LLM two-stage voice polish & scene organization, per-agent memory profiles, voiceprint & people context, hybrid search, backup/restore, multiple clients per hub, resource packs, MCP HTTP/stdio, and Skill HTTP API |
| **Shared TypeScript SDK** | `frontend/shared/` (`@memobaton/shared`) | Typed client, adapters, pairing helpers, and person matching shared by the official Web and Mobile UIs |
| **Official Desktop Web UI** | `frontend/web/` | React + TypeScript console with cross-month timeline, expandable AI project/non-project conversations with multi-select delete, unified people & voiceprint management with matched person tags on voice/timeline titles, and 3-mode device onboarding (`Client` / `Recorder` / `Browser access` with mobile & desktop one-time pairing links) |
| **Mobile Web UI** | `frontend/mobile/` | Independent React + TypeScript UI bundled for Android WebView and standalone mobile browsers (`/#pair=` and `/mobile/#pair=` support bookmarkable passwordless sessions) |
| **Native Desktop Companion** | `rust/desktop/` | Independent Cargo workspace for macOS and Windows with foreground GUI companion window + system tray residency, live remote hub reachability probing, `cpal` CoreAudio/WASAPI capture, persistent offline SQLite queue, voice sample capture, and OS Keychain / Credential Manager storage |
| **Android Host (`rustOnly`)** | `android/` | Java host bundling `libmemobaton_rust_server.so` (`arm64-v8a`), `assets/mobile`, and `assets/web` with zero Python/Chaquopy runtime, built-in Tailscale (`tsnet`) private/Funnel + LAN access, local & remote recording, and `memobaton://pair` deep-link handling |
| **Docker** | `rust/Dockerfile`, `rust/docker-compose.yml` | Multi-stage image building `memobaton-server` and both `frontend/web/dist` and `frontend/mobile/dist` (context must be repository root `.`) |
| **Agent Skills** | `skills/memobaton/`, `skills/memobaton-http/`, `skills/memobaton-admin/` | Portable Agent Skills for MCP clients, Skill-only HTTP clients, and remote administration |

Multiple clients can connect to one hub. Independent hubs do not synchronize automatically.

## Quick Start

### 1. Memo Server Installer (macOS / Linux / Windows)

Use the isolated Memo Server installer scripts. They require zero dev tools at runtime, preserve existing data directories across upgrades, save `--init` bootstrap credentials to a restrictive `<data-dir>/.secrets/bootstrap-owner-token.json` file (never printed to stdout/logs), and never touch the legacy port `8765` (default port is `8766`).

**macOS / Linux:**

```bash
# From a prebuilt release bundle directory containing memobaton-server, web-dist/, mobile-dist/ and required runtime libraries
./install-rust.sh --bundle . --init

# Or build and install from the source repository root
./rust/scripts/install-rust.sh --build --prefix "$HOME/.local/share/memobaton-rust" --bin-dir "$HOME/.local/bin" --init
```

Useful flags: `--data-dir <DIR>`, `--port <PORT>` (must not be `8765`), `--backup-before-upgrade`, `--init`.

**Windows (PowerShell, `rust/scripts/install-rust.ps1`):**

```powershell
# From a prebuilt release bundle directory containing memobaton-server.exe, web-dist\ and mobile-dist\
.\install-rust.ps1 -BundleDir . -Init

# Or build and install from the source repository root
.\rust\scripts\install-rust.ps1 -Build -Prefix "$env:LOCALAPPDATA\MemoBatonRust" -Init
```

Useful flags: `-DataDir <DIR>`, `-Port <PORT>` (must not be `8765`), `-BackupBeforeUpgrade`, `-Init`.

After installation, start the launcher (`memobaton-rust` on Unix or `run-memobaton-rust.ps1` under `%LOCALAPPDATA%\MemoBatonRust` on Windows) and open `http://127.0.0.1:8766/`.

### 2. Run From Source

```bash
# Build official Web UI
npm --prefix frontend/web ci
npm --prefix frontend/web run build
npm --prefix frontend/mobile ci
npm --prefix frontend/mobile run build

# Build and run Memo Server on an isolated data dir and port
cd rust
cargo build --release --locked --bin memobaton-server
./target/release/memobaton-server --data-dir ./dev-data pair-local --json
./target/release/memobaton-server --data-dir ./dev-data --port 8766 --web-dir ../frontend/web/dist --mobile-dir ../frontend/mobile/dist --require-token
```

> Do not paste, commit, or log raw tokens printed by `pair-local --json`.

### Standalone hub and MCP OAuth

The Mac app and Android hub include Web. For a delivery containing `memobaton-server`, `web/index.html` and `assets/mobile/index.html`, run these commands from that directory. Use the first command only for initial local pairing and keep its token private. The server listens only on loopback.

```sh
./memobaton-server --data-dir ./hub-data pair-local --json
./memobaton-server --data-dir ./hub-data --host 127.0.0.1 --port 8766 --require-token \
  --web-dir ./web --mobile-dir ./assets/mobile
```

Direct navigation to `http://127.0.0.1:8766/oauth-consent` should return HTTP 200. Without a request fragment, the page reports an invalid authorization link. Start authorization from the client. For archives with `web-dist` and `mobile-dist`, substitute those directory names. Enable MCP HTTP and token enforcement for OAuth.

- Loopback HTTP supports manual registration. Only explicitly advertised non-loopback HTTPS origins without a path offer dynamic registration. Enter `https://hub.example.org/mcp` in a compatible remote client, then sign in to the same hub in your browser and review access. Advertising a URL does not configure TLS.
- Preserve the original `Host` including any non-default port at the HTTPS proxy. Protect the upstream connection and forward `/mcp`, `/.well-known/*`, `/oauth/*` and `/api/*` on that origin. Serve the current Web console and its assets there too. Direct navigation to `/oauth-consent` must return the Web entry point and prevent framing. An API-only proxy breaks dynamic consent.
- Without same-origin Web, manually register an existing non-admin identity and use the one-time approval code (`web_consent=false`). This fallback only works for manual registration. Dynamic clients still need Web.

### 3. Docker (Memo Server + Official Web UI)

The Docker build context **must** be the repository root (`.`). Initialize an owner identity on the volume before starting the container on `0.0.0.0` (fail-closed token guard).

```bash
# Build image directly from repository root
docker build -f rust/Dockerfile -t memobaton-server:rust .

# Or use the dedicated Rust Compose file
docker compose -f rust/docker-compose.yml run --rm memobaton-rust \
  memobaton-server --data-dir /data pair-local --json
docker compose -f rust/docker-compose.yml up -d --build
```

Default binding is loopback-only: `http://127.0.0.1:8766/` (override with `MEMOBATON_PORT`; legacy `MEMOPHIN_PORT` is accepted as fallback).

### 4. Native Desktop Host (`rust/desktop`)

```bash
# Build and run tests
npm --prefix frontend/web ci && npm --prefix frontend/web run build
npm --prefix frontend/mobile ci && npm --prefix frontend/mobile run build
cd rust/desktop
cargo test --locked

# Headless CLI / SSH / CI mode
cargo run --bin memobaton-desktop -- start --headless --port 8766 --control-port 0 --queue-flush-interval-secs 5

# Package macOS MemoBaton.app (+ optional ZIP & SHA256SUMS)
./scripts/package-macos.sh --zip --arch arm64 --version 0.1.0

# Package Windows portable ZIP (+ SHA256SUMS.txt)
./scripts/package-windows.ps1 -Arch x64 -Version 0.1.0
```

See [rust/desktop/README.md](rust/desktop/README.md) for all flags (`--sign-identity`, `--headless`, `--control-port`, `--queue-flush-interval-secs`, etc.) and platform notes.

### 5. Android `rustOnly` APK

Requires JDK 17, Android SDK 36/NDK (`27.2.12479018`), Rust target `aarch64-linux-android`, and Node.js.

```bash
bash android/scripts/build_android_apk.sh --flavor rustOnly --build-type debug
# Release APK (unsigned unless signed externally with apksigner)
bash android/scripts/build_android_apk.sh --flavor rustOnly --build-type release
```

The `rustOnly` APK bundles `assets/mobile`, official `assets/web` (extracted and passed via `--web-dir`), and `lib/arm64-v8a/libmemobaton_rust_server.so` with zero Chaquopy/Python runtime and `memobaton://pair` deep-link support. See [android/README.md](android/README.md).

## Key Capabilities

- **Cross-Agent Handoff & Automatic Policy Delivery**:
  - `report` accepts `session_id`, `message_id`, `turn.user` / `turn.reply`, and optional `session_title`, `repo`, `workspace_path`, and `project_name` directly without requiring summaries or structured `items` on every turn.
  - Project resolution matches exact `project_id`, normalized Git repository fingerprint, workspace path per `device_id`, and confirmed aliases — and can auto-register projects without an LLM when metadata is provided.
  - 4-category permissions (`project` / `commitments` / `activity` / `profile`) and reporting/sync policies (`sync_on_turn`, `sync_scheduled`, history backfill) are delivered automatically on MCP `initialize` and refreshed across stateless calls.
  - `recall`, `get_handoff`, `list_agent_conversations`, `query_facts`, `list_todos`, `create_todo`, `update_todo`, and `get_evidence` enforce server-side token identity and project/source isolation; owners can permanently delete reported Agent sessions.
- **Voice, People & Timeline**:
  - Optional two-stage voice processing (single-source smoothing + cross-device scene organization) uses people notes, aliases, and voiceprints as context; matched person tags (including `我` / `Me` for self) appear directly on Voice, Timeline, Today, and detail titles.
  - Cross-month timeline displays records continuously without month-boundary truncation, with long-press multi-select batch actions and per-device original track inspection.
- **3-Mode One-Time Pairing**:
  - Device onboarding provides **Client** (desktop/mobile apps), **Recorder** (upload-only capture), and **Browser access** (single-use `#pair=` links with **Mobile browser link** `/mobile/#pair=` and **Desktop browser link** `/#pair=` tabs; bookmarking the clean URL after redeeming enables passwordless re-entry).
- **MCP & Skill Transports**:
  - Streamable HTTP MCP at `POST /mcp`, stdio bridge via `memobaton-server stdio --url <url>` (token from `MEMOBATON_TOKEN`, with `MEMOPHIN_TOKEN` fallback), and stateless Skill HTTP at `/api/skill/*`.
  - Generate token-free client templates via `memobaton-server connect --url http://127.0.0.1:8766/mcp --client codex --transport http`.
- **Resource Packs, Audio & Backup**:
  - `POST /api/admin/resources/download` supports streaming `.part` downloads with HTTP `Range`/`206` resume, SSRF checks, disk-space precheck, SHA-256 + Ed25519 signature verification, and atomic `active`/`previous` swaps.
  - `GET /api/recordings/{id}/audio` streams WAV audio (`Accept-Ranges: bytes`) for owners and personal management devices only; `DELETE /api/recordings/{id}` atomically removes audio and linked transcripts with `X-MemoBaton-Admin: 1`.
  - `memobaton-server backup` creates verified `VACUUM INTO` SQLite snapshots excluding `.secrets/`, and `restore` writes only into a new directory.

## Current Boundaries & Verification Status

- **[OAuth](docs/RUST_API_CONTRACT.md#mcp-oauth-clients)** access and refresh credentials expire on restart. Reconnect with the same client ID and approve again. For manual clients without Web, the owner can issue another one-time code for that ID.
- **Signing & store distribution**: Release workflows support optional signing secrets (`MACOS_SIGN_IDENTITY` for macOS, defaulting to ad-hoc `-`; `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` for Android, falling back to an unsigned release APK). App store publication and Windows Authenticode signing are not configured.
- **Desktop Windows hardware check**: Native Win32 FFI (`Cred*W`, `Reg*W`, `Shell_NotifyIconW`, `ConsentStore`, `WASAPI` capture) should be verified on a real isolated Windows machine before production release.
- **Optional ML/ASR plugins**: Plugin registry declarations do not guarantee local model weights are installed; `insights` defaults off, `voiceprint` reports `missing_dependency` without models, and `semantic` falls back to FTS5/LIKE when unavailable.

## CI/CD & Verification

GitHub Actions workflows in `.github/workflows/`:
- **`test.yml`**: Runs the Rust cross-platform stack (`rust-core-and-server` on Linux/macOS/Windows, `rust-desktop` on macOS/Windows, `frontend`, `android-pure-rust`, and `docker-smoke`).
- **`release.yml`**: Triggered by `v*` tags or `workflow_dispatch`; builds cross-platform `memobaton-server` archives (Linux `x86_64`, macOS `arm64`/`x64`, Windows `x64`), native `rust/desktop` bundles, Android `rustOnly` release APK, `SHA256SUMS.txt`, and publishes via GitHub Releases for a pushed tag or an explicit tag input. Leave the manual tag input blank to build without publishing.
- **`web-package.yml`**: Packages official `frontend/web/dist` into `memobaton-web-<build>.zip` with `web-package.json`, `index.json`, and `SHA256SUMS.txt`.

Local verification commands:

```bash
# Memo Core & Server
cd rust
cargo test --locked
cargo build --locked
python3 scripts/test_handoff_transports.py
uv run --no-project --with mcp==2.3.0 python scripts/test_mcp_sdk.py
python3 scripts/verify_install_recovery.py --bin target/debug/memobaton-server
python3 scripts/xplat_rust_verify.py --bin target/debug/memobaton-server

# Native Desktop
cd ../rust/desktop && cargo test --locked

# Frontends
cd ../..
npm --prefix frontend/web ci
npm --prefix frontend/mobile ci
npm --prefix frontend/shared test
npm --prefix frontend/web test && npm --prefix frontend/web run typecheck && npm --prefix frontend/web run build
npm --prefix frontend/mobile test && npm --prefix frontend/mobile run typecheck && npm --prefix frontend/mobile run build

# Android rustOnly JVM tests
cd android && ./gradlew :app:testDebugUnitTest
```

## License

[Apache License 2.0](LICENSE) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)
