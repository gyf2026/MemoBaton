# MemoBaton Desktop Companion (`rust/desktop`)

Native cross-platform desktop companion for **macOS** and **Windows** — bundling `memobaton-server`, both web interfaces, a foreground companion panel, system tray residency, optional local microphone capture, and voice sample enrollment. Kept in its own Cargo workspace (`rust/desktop/Cargo.toml`) so it stays decoupled from Linux/Docker server builds.

## Install

Use the one-line installers or offline packages documented in [Getting Started](../../docs/GETTING_STARTED.md#desktop-app) ([中文安装说明](../../docs/GETTING_STARTED.zh-CN.md#桌面版安装)):

- [scripts/install-macos.sh](scripts/install-macos.sh)
- [scripts/install-windows.ps1](scripts/install-windows.ps1)

## Daily recording & voice samples

- **Flexible operating modes:** Run the managed local hub with or without recording, pair as a remote recorder to another hub, or browse only. Closing the browser leaves the tray host running; quitting releases the microphone and stops the managed server.
- **Pause vs. stop:** Pause releases the mic while keeping a **Resume** action in-process. Stop clears recording intent. Active daily recording is remembered across restarts; paused state is not.
- **Instance-pinned offline queue:** Clips stay bound to `(target_url, instance_id, credential_fingerprint, session_id, recorded_at_ms)`. Switching targets never redirects old clips. While a local target is active, the host also checks the **last saved** unmanaged paired remote target. Paused hubs return `503` and trigger backoff.
- **Voice sample capture:** Choose **Record voice sample** from the tray, read for 3–25s (auto-submits at 25s), and confirm/assign inside the Web console. Samples upload to `POST /api/recordings/voice-sample` with instance and fingerprint validation and never enter the ordinary offline queue. Native prompts use `osascript` on macOS and Windows Forms via PowerShell on Windows.
- **Stream recovery:** Measures normalized `captured_ms` (silence counts as audio). After 3s without frames or on invalid stream errors, flushes the tail and attempts one reopen per session; a second interruption pauses capture and sets `capture_error`.

Use a separate absolute `--home` for each test instance to isolate system credential entries and login items.

## Architecture

- **`crates/memobaton-desktop-core/`** — Shared desktop core:
  - `audio.rs`: 16 kHz / 16-bit LE / mono PCM normalization, resampling, WAV encode/decode, chunking, monotonic `ClipClock`, and `AudioCaptureSource` trait.
  - `capture.rs`: Cross-platform `CpalCaptureSource` (`cpal` 0.18: CoreAudio on macOS, WASAPI on Windows) owning the stream on a dedicated worker thread so `stop()` synchronously releases the OS microphone.
  - `queue.rs`: SQLite-journaled offline queue with atomic `.tmp → .partial → .pcm` writes, crash recovery, quota protection, exponential backoff, `GET /api/instance` preflight, and `X-MemoBaton-Instance-Id` / `409 instance_mismatch` guards.
  - `pairing.rs`: Local `pair-local --json` bootstrap (reusing existing tokens via env vars) plus one-time `#pair=` parser, preview, and claim.
  - `server.rs`: Managed `memobaton-server` locator and lifecycle with `--web-dir` detection.
  - `platform.rs`: Traits for `SecretStore`, `AutostartAdapter`, `TrayAdapter`, `DeviceMonitor`, and `PermissionsAdapter` (`FileSecretStore` `0o600` + test doubles).
  - `controller.rs`: Coordinates all 4 operating modes, independent server/mic toggles, and clean shutdown.
- **`crates/memobaton-desktop/`** — Native binary (`memobaton-desktop`):
  - `panel.html`: Foreground companion window showing hub status, live remote reachability (`online` / `offline` / `unauthorized`), one-time `#pair=` entry, daily recording toggle, voice sample capture, and one-click Web console launch.
  - `control.rs`: Loopback-only HTTP control server (`127.0.0.1`) protected by a `0o600` per-process `.control-token`, constant-time auth check, and endpoints `/control/{status,record,mode,queue/flush,open-web,quit,reload-target,target/select,pair-remote}`.
  - `platform/macos.rs`: Keychain (`/usr/bin/security -i`, secrets via stdin), LaunchAgent autostart, AVFoundation mic permission check, CoreAudio capture, AppKit `NSStatusBar` tray.
  - `platform/windows.rs`: Credential Manager (`Cred*W`), HKCU `Run` autostart, `ConsentStore\microphone` check, WASAPI capture, `Shell_NotifyIconW` tray thread, `ShellExecuteW` browser helper.
  - `web_host.rs`: Loopback static host fallback for bundled `web-dist/`, proxying `/api/*` and `/mcp`.
  - `main.rs`: CLI/daemon entrypoint with config-reload safety (`update_config_flag`, `sync_target_from_disk`).

## CLI reference

Global flags: `--home <DIR>` (`MEMOBATON_DESKTOP_HOME`), `--server-bin <PATH>` (`MEMOBATON_SERVER_BIN`), `--web-dir <DIR>` (`MEMOBATON_WEB_DIR`), `--file-secrets` (legacy `MEMOPHIN_*` env vars remain accepted).

- `memobaton-desktop start [--port 8766] [--web-port 0] [--control-port 0] [--queue-flush-interval-secs 5] [--no-local-server] [--open-browser] [--headless]`
- `memobaton-desktop status [--json]`
- `memobaton-desktop pair-local [--port 8766] [--data-dir <DIR>] [--json]`
- `memobaton-desktop pair-remote <URL> [--preview-only] [--device-name <NAME>] [--json]`
- `memobaton-desktop record <start|pause|resume|stop>`
- `memobaton-desktop mode <local|remote>`
- `memobaton-desktop open-web [--url <URL>]`
- `memobaton-desktop queue <status|flush> [--json]`
- `memobaton-desktop autostart <enable|disable|status>`

## Verification & packaging

```sh
cd rust/desktop
MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD=1 cargo test --locked
```

Live integration tests expect a debug `memobaton-server` in `../target/debug/`. For the explicit hardware microphone test (run only with permission), set `MEMOBATON_TEST_SERVER` to an unpacked bundle’s server path and run:

```sh
MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD=1 cargo test --locked --test voice hardware_voice_during_daily_capture -- --ignored --exact
```

See [docs/BUILD.zh-CN.md](../../docs/BUILD.zh-CN.md) for clean build prerequisites. Both packaging scripts require prebuilt `frontend/web/dist` and `frontend/mobile/dist`:

- **macOS (`scripts/package-macos.sh`):** Builds `MemoBaton.app` (with `memobaton-server`, both Web UIs, Sherpa ONNX + ONNX Runtime), signs (`-` ad-hoc by default, or `--sign-identity <id>`), runs `codesign --verify --deep --strict`, and emits `SHA256SUMS`. Pass `--zip` for `MemoBaton-macos-<arch>.zip`.
- **Windows (`scripts/package-windows.ps1`):** Builds portable `MemoBaton-windows-<version>-<arch>.zip` with both EXEs, both Web UIs, verified Sherpa 1.12.7 + CRT DLLs (or `-RuntimeDir <dir>` offline), recursive `SHA256SUMS.txt`, and `.sha256`.

## Platform verification status

- **Shared core + macOS:** Unit/integration tests, `--zip` packaging, `codesign --verify --deep --strict`, checksum checks, and `--headless` lifecycle pass. Verify interactive `NSStatusItem` menu clicks in a real GUI session before release.
- **Windows:** Platform-agnostic helpers and `x86_64-pc-windows-gnu` check pass; native Win32 FFI (Credential Manager, registry autostart, tray icon/menu, `ConsentStore`, WASAPI capture, sleep-resume) must be verified on an isolated Windows machine before release.
- Release workflows use ad-hoc signing on macOS (unless `MACOS_SIGN_IDENTITY` is set) and unsigned portable bundles on Windows.
