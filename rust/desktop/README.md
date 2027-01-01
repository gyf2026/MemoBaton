# MemoBaton Native Desktop Host (`rust/desktop`)

Independent cross-platform Rust desktop workspace shared by **macOS** and **Windows**. Kept in its own Cargo workspace (`rust/desktop/Cargo.toml`) so it never collides with `rust/Cargo.toml`, `rust/Cargo.lock`, or Linux/Docker server builds.

## Install the desktop app

[macOS installer](scripts/install-macos.sh) · [Windows installer](scripts/install-windows.ps1) · [Installation and updates](../../docs/GETTING_STARTED.md#desktop-app) · [中文安装说明](../../docs/GETTING_STARTED.md#桌面版安装)

## Architecture

- **`crates/memobaton-desktop-core/`** — Shared desktop core:
  - `audio.rs`: `16kHz / 16-bit LE / mono PCM` normalization, downmix, linear resampling, WAV encode/decode, chunking with flush-on-stop, monotonic `ClipClock`, pluggable `AudioCaptureSource` trait, and `DeterministicTestSource`.
  - `capture.rs`: Cross-platform `CpalCaptureSource` (`cpal` 0.18: CoreAudio on macOS, WASAPI on Windows) owning the `cpal::Stream` on a dedicated worker thread so `stop()` synchronously drops the stream before returning (immediate OS microphone release). Handles `F32`/`I16`/`U16`/`I32`/`F64` sample conversion, bounded `FrameQueue`, and panic-safe error handling.
  - `queue.rs`: Persistent SQLite-journaled offline recording queue with atomic `.tmp → .partial → .pcm` writes, crash recovery, quota protection, exponential backoff, and strict `(target_url, instance_id, credential_fingerprint, session_id, recorded_at_ms)` binding.
    - Preflights `GET /api/instance` (no credentials, redirects disabled) and sends `X-MemoBaton-Instance-Id`.
    - Mismatch (`GET /api/instance` mismatch or HTTP `409 instance_mismatch`) pauses the queue and preserves clips without misdelivering or moving them to `failed/`.
    - Switching targets never redirects backlogged clips to the new target.
  - `pairing.rs`: Local pairing via `memobaton-server pair-local --json` (reusing valid existing tokens via env vars, never logging secrets) + remote one-time `#pair=` link parser, preview (`GET /api/pair/preview`), and claim (`POST /api/pair/claim`).
  - `server.rs`: Managed `memobaton-server` process locator/lifecycle with automatic `--web-dir` detection.
  - `platform.rs`: Cross-platform traits (`SecretStore`, `AutostartAdapter`, `TrayAdapter`, `DeviceMonitor`, `PermissionsAdapter`), `TrayAction` hooks, `FileSecretStore` (`0o600`), and in-memory test doubles.
  - `controller.rs`: Coordinates all 4 operating modes (`local_server_only`, `remote_recording_only`, `local_server_and_recording`, `browse_only`), independent server & mic toggles, target switching, device/power events, and clean mic handle release on stop/shutdown.
- **`crates/memobaton-desktop/`** — Native desktop host binary (`memobaton-desktop`):
  - `panel.html`: Lightweight native companion GUI window (opens in foreground on launch while keeping tray residency) showing active hub & live remote reachability (`online` / `offline` / `unauthorized`), one-time `#pair=` pairing link input, daily recording toggle, voice sample capture, and one-click Web console launch.
  - `control.rs`: Loopback-only control HTTP server (`127.0.0.1`) with per-process bearer token stored in `0o600` `.control-token` (created with private permissions on Unix), constant-time auth check, strict `url::Url` loopback validation, secret-free `control.json`, live remote hub reachability probing, and endpoints `/control/{status,record,mode,queue/flush,open-web,quit,reload-target,target/select,pair-remote}`.
  - `platform/macos.rs`: Keychain via `/usr/bin/security -i` (secrets via stdin, never argv), LaunchAgent plist autostart, AVFoundation mic permission check, `CpalCaptureSource` (CoreAudio), native AppKit `NSStatusBar` menu bar tray (with main-thread `pending_model` queue and `NSAutoreleasePool`), and `open` browser helper.
  - `platform/windows.rs`: Credential Manager (`CredWriteW`/`CredReadW`/`CredDeleteW`), HKCU `Run` registry autostart, HKCU/HKLM `CapabilityAccessManager\ConsentStore\microphone` consent check, `CpalCaptureSource` (WASAPI), `Shell_NotifyIconW` system tray thread with popup menu, and `ShellExecuteW` browser helper.
  - `web_host.rs`: Loopback-only static host for bundled `web-dist/` (fallback when `memobaton-server` does not expose `--web-dir`), proxying `/api/*` and `/mcp` to the bound local server.
  - `main.rs`: CLI/daemon entry with config-reload safety (`update_config_flag` and `sync_target_from_disk` so pairing while the daemon runs is never overwritten) and graceful non-crash handling when mic permissions are denied or in headless environments.

## CLI Options & Subcommands

Global flags: `--home <DIR>` (`MEMOBATON_DESKTOP_HOME`), `--server-bin <PATH>` (`MEMOBATON_SERVER_BIN`), `--web-dir <DIR>` (`MEMOBATON_WEB_DIR`), `--file-secrets` (legacy `MEMOPHIN_*` env vars remain accepted as fallbacks).

- `memobaton-desktop start [--port 8766] [--web-port 0] [--control-port 0] [--queue-flush-interval-secs 5] [--no-local-server] [--open-browser] [--headless]`
- `memobaton-desktop status [--json]`
- `memobaton-desktop pair-local [--port 8766] [--data-dir <DIR>] [--json]`
- `memobaton-desktop pair-remote <URL> [--preview-only] [--device-name <NAME>] [--json]`
- `memobaton-desktop record <start|pause|resume|stop>`
- `memobaton-desktop mode <local|remote>`
- `memobaton-desktop open-web [--url <URL>]`
- `memobaton-desktop queue <status|flush> [--json]`
- `memobaton-desktop autostart <enable|disable|status>`

## Daily recording and voice samples

- Start the managed local service to use the Web console without recording. Pairing a desktop recorder by link selects the remote target and disables local startup. The tray can reconnect to the last paired remote without redeeming the link again. Stopping the server alone leaves the recording target unchanged.
- Close the browser to leave the host running. Pause releases the mic and keeps a Resume action in the current process. Stop clears recording intent. Quit releases the mic and stops the managed server. An active daily recording is remembered for the next launch, a paused recording is not. Change input devices while stopped or paused. Connection status shows the current input peak and queue counts.
- The host timer can drain queued clips after the mic stops. While a local target is active it also checks **only the last saved remote** if paired, unmanaged and fingerprinted. It cannot replay every historical pairing. Keep the host running and the original credential available. A paused hub returns 503 and the queue backs off. Check global and device pauses independently. Switching targets or changing credentials cannot reassign old clips.
- Manual pause and stop persist a bound tail or an empty boundary event. The hub prioritizes outstanding recognition through that event for this source. Automatic organization still depends on the hub settings and model. The Android batch size and scheduler do not apply to this timer.
- Choose **Record voice sample** in the tray. Read the passage for 3–25 seconds, then finish, cancel or retake. At 25 seconds the host sends automatically. Daily capture resumes only if it was active before sampling. Review, playback, assignment and deletion belong to the Web console.
- Samples use the recording device identity, raw mono PCM16LE at 16 kHz and the dedicated `GET/POST /api/recordings/voice-sample` endpoint. The host checks the instance and credential fingerprint, sends a stable recording ID and capture time, and validates the pending receipt. Failed uploads can be retried from memory against the original binding. Cancel, quit, or switching targets discards the in-memory copy. No voice samples enter the ordinary offline queue.
- The small native prompts use macOS Standard Additions via `osascript` and Windows Forms via Windows PowerShell. The host supplies static scripts and passes dynamic text as data. Permissions or policy that prevent the system prompt from running can block this flow.

During capture, the authenticated local status response includes `snapshot.recording.captured_ms`. This measures normalized PCM from the current session. Silence counts as audio. CPAL discontinuity notifications leave valid packets intact. After three seconds without frames, or when the stream becomes invalid, the daily recorder flushes its tail and attempts one reopen per session. A second interruption pauses capture and sets `capture_error`.

Use a separate absolute `--home` for each test instance. Custom homes have independent system credential names and login entries. The login entry preserves the home and credential mode. macOS applies its LaunchAgent at the next login. For pairing on another device, use a reachable published address from Network Management. The local control port and console launch ticket stay on loopback.

## Verification & Packaging

```sh
cd rust/desktop
MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD=1 cargo test --locked
```

The live integration tests require a debug server built in the adjacent Rust workspace. Without that binary the live cases can return early. The voice test uses a synthetic tone, a temporary database and a loopback port.

An explicit hardware test captures a few seconds from the default microphone. Run it only with permission. Set `MEMOBATON_TEST_SERVER` to the absolute server executable from an unpacked bundle and `MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD=1`, then run `cargo test --locked --test voice hardware_voice_during_daily_capture -- --ignored --exact`. It uses a temporary loopback instance to verify cancellation, resume, pending audio readback, duplicate submission and rejection. The native menu still needs an interactive check.

Follow the [clean build checklist](../../docs/BUILD.zh-CN.md) for dependencies and verification. Build both official frontends before packaging. The server serves `web-dist` at `/` and `mobile-dist` at `/mobile/`. Both packages include the native inference libraries. Model weights download on demand. Verify both HTML entry points and their JS and CSS after extraction, then test model loading with an empty data directory and no developer tools on PATH.

### macOS (`scripts/package-macos.sh`)

Creates self-contained `MemoBaton.app` with `Contents/MacOS/memobaton-desktop`, `Contents/Resources/memobaton-server`, both Web distributions and the Sherpa ONNX and ONNX Runtime libraries in `Contents/Resources/`, performs code signing (ad-hoc `-` by default) + `codesign --verify --deep --strict`, and writes `SHA256SUMS`.

```sh
./scripts/package-macos.sh [--out <dir>] [--skip-build] [--dry-run] [--version <ver>] \
  [--sign-identity <id>] [--zip] [--arch <arch>] \
  [--server-bin <path>] [--desktop-bin <path>] [--web-dist <path>] [--mobile-dist <path>]
```

When `--zip` is passed, produces `MemoBaton-macos-<arch>.zip` alongside `SHA256SUMS`.

### Windows (`scripts/package-windows.ps1`)

Creates portable `MemoBaton-windows-<version>-<arch>.zip` containing `memobaton-desktop.exe`, `memobaton-server.exe`, `web-dist/`, `mobile-dist/`, native DLLs and recursive `SHA256SUMS.txt` (plus `.sha256`).

```powershell
./scripts/package-windows.ps1 [-OutDir <dir>] [-Version <ver>] [-Arch <arch>] `
  [-ServerBin <path>] [-DesktopBin <path>] [-WebDist <path>] [-MobileDist <path>] `
  [-RuntimeDir <dir>] [-SkipBuild] [-DryRun]
```

The x64 script checks Sherpa ONNX 1.12.7 DLL hashes and includes the Microsoft C++ runtime from the build tools. For offline packaging, supply all six x64 DLLs in `-RuntimeDir`. A dry run with an empty default cache validates Web inputs and reports missing runtime downloads.

## Platform Verification Status

- **Shared core + macOS host**: Unit/integration tests pass (`capture.rs`, `control.rs`, config-reload preservation, tray queuing), `package-macos.sh --zip` passes `codesign --verify --deep --strict` and `shasum -a 256 -c SHA256SUMS`, and `--headless` control lifecycle is verified. Verify interactive `NSStatusItem` menu clicks on a real GUI macOS launch prior to release.
- **Windows host (`src/platform/windows.rs` + `package-windows.ps1`)**: Platform-agnostic helpers and `cpal` target check for `x86_64-pc-windows-gnu` pass; native Win32 FFI (`Cred*W`, `Reg*W`, `Shell_NotifyIconW`, `ConsentStore`, `ShellExecuteW`, WASAPI capture, sleep-resume, tray menu) **MUST** be tested on a real isolated Windows machine before release.
- Release workflows default to ad-hoc signing on macOS (override with `MACOS_SIGN_IDENTITY`) and unsigned portable bundles on Windows (no Authenticode signing configured yet).
