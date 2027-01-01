# Getting Started

[中文版](GETTING_STARTED.zh-CN.md) · [Documentation](README.md) · [Connect AI Assistants](AGENTS_GUIDE.md)

You only need **one hub** — every phone, computer, and AI assistant connects to it. Pick the setup that fits your device below.

## Choose your deployment

| Method | Best for | Includes Web UI? | Optional recording? |
|---|---|---|---|
| **Desktop App** (macOS / Windows) | Everyday personal use with tray residency | Yes (Desktop + Mobile) | Yes |
| **Android APK** (ARM64) | Running a hub right on a phone, or pairing as a pocket recorder | Yes (Desktop + Mobile) | Yes (background queue) |
| **Docker Compose** | Home servers, NAS, VPS, and clean isolated deployments | Yes (Desktop + Mobile) | Connect devices remotely |
| **Standalone Server** | Linux/macOS/Windows servers without Docker | Yes (Desktop + Mobile) | Connect devices remotely |

Default hub port is `8766` (`8765` is reserved by the installers). No extra LLM API key is required for core memory and handoffs.

## Desktop app

The desktop companion bundles `memobaton-server`, both web interfaces, system tray residency, a foreground companion panel, and optional local microphone capture. It can also act purely as a remote recorder paired to another hub.

Run one command from any directory to install or update. Quit MemoBaton before updating — your hub data and settings are preserved.

**macOS Terminal** (Apple Silicon or Intel)

```sh
(installer=$(curl -fsSL https://github.com/gyf2026/MemoBaton/releases/latest/download/install-macos.sh) && /bin/bash -c "$installer")
```

**Windows PowerShell** (x64, PowerShell 5.1+)

```powershell
& ([scriptblock]::Create((Invoke-RestMethod -UseBasicParsing -ErrorAction Stop https://github.com/gyf2026/MemoBaton/releases/latest/download/install-windows.ps1)))
```

- **macOS:** Open **MemoBaton** from **Applications** (falls back to `~/Applications` if needed).
- **Windows:** Launch **MemoBaton** from the desktop shortcut (installed under `%LOCALAPPDATA%\Programs\MemoBaton`).

Both installers verify the downloaded archive against `SHA256SUMS.txt` from [GitHub Releases](https://github.com/gyf2026/MemoBaton/releases/latest). You can inspect [install-macos.sh](../rust/desktop/scripts/install-macos.sh) and [install-windows.ps1](../rust/desktop/scripts/install-windows.ps1) before running them.

### Offline installation

Download the desktop ZIP and its SHA-256 digest from Releases (or build locally with [BUILD.zh-CN.md](BUILD.zh-CN.md)), then pass them directly to the installer script:

```sh
bash rust/desktop/scripts/install-macos.sh --archive ./MemoBaton-macos-arm64.zip --sha256 EXPECTED_SHA256
```

```powershell
.\rust\desktop\scripts\install-windows.ps1 -Archive .\MemoBaton-windows-0.1.0-x64.zip -Sha256 EXPECTED_SHA256
```

## Android app (ARM64)

Download the ARM64 APK from [GitHub Releases](https://github.com/gyf2026/MemoBaton/releases/latest) (or build from source via [android/README.md](../android/README.md)).

- **Standalone hub mode:** Run the full Rust + SQLite hub right on your phone. Enable LAN access or built-in Tailscale under **More → Network Management** so your laptop can connect.
- **Remote client & recorder mode:** Pair to an existing hub with a one-time QR code to browse records and upload recordings in the background (with offline queuing).

## Docker Compose

Requires Docker with Linux containers and Compose v2+. On a fresh installation, run from the repository root:

```sh
docker compose -f rust/docker-compose.yml build
docker compose -f rust/docker-compose.yml run --rm memobaton-rust memobaton-server --data-dir /data pair-local --json
docker compose -f rust/docker-compose.yml up -d --wait
```

Save the `console_token` printed by the second command in a private password manager (it grants owner access). Open [http://127.0.0.1:8766/](http://127.0.0.1:8766/) on the Docker host.

- **Pause / resume:** `docker compose -f rust/docker-compose.yml stop` / `start`
- **Health check:** `docker compose -f rust/docker-compose.yml exec -T memobaton-rust memobaton-server --data-dir /data doctor --json`
- **Custom port:** Set `MEMOBATON_PORT` (for a completely separate instance, also use a distinct container name and volume instead of `memobaton-rust` and `memobaton-rust-data`).
- **Upgrading:** Pull updates and rebuild; keep the named volume intact (avoid `down -v` unless you want to delete data).

## Standalone server

Download a prebuilt server archive from [GitHub Releases](https://github.com/gyf2026/MemoBaton/releases/latest), verify its checksum, extract it, and run:

- **macOS / Linux:** `./install-rust.sh --bundle . --init`
- **Windows:** `.\install-rust.ps1 -BundleDir . -Init`

Or build directly from source (requires Git, Node.js 24 with npm, stable Rust/Cargo, and a native C/C++ toolchain; Linux also needs Bash, curl, tar, bzip2, and sha256sum):

**macOS or Linux**

```sh
./rust/scripts/install-rust.sh --build --prefix "$HOME/.local/share/memobaton-rust" --init
"$HOME/.local/share/memobaton-rust/bin/memobaton-rust"
```

**Windows PowerShell** (with MSVC build tools)

```powershell
.\rust\scripts\install-rust.ps1 -Build -Prefix "$env:LOCALAPPDATA\MemoBatonRust" -Init
& "$env:LOCALAPPDATA\MemoBatonRust\run-memobaton-rust.ps1"
```

On a fresh install, `--init` / `-Init` writes bootstrap credentials to `<data-dir>/.secrets/bootstrap-owner-token.json`. Read `console_token` privately for your first sign-in. Subsequent starts only need the launcher script.

## Verify your first login

1. Open [the desktop console](http://127.0.0.1:8766/) and sign in with your `console_token` (or open directly via the desktop app).
2. Confirm [the mobile interface](http://127.0.0.1:8766/mobile/) loads from the same hub.
3. Unauthenticated requests to `/api/status` should return `401`.
4. Next, [connect your AI assistants](AGENTS_GUIDE.md) using dedicated agent grants — never share your owner `console_token` with an assistant.

## Pair other devices

To access your hub from a phone, tablet, or second computer:

1. **Make the hub reachable:**
   - Default Docker bindings only listen on `127.0.0.1`. On a trusted home network, expose a LAN interface or set up a reverse proxy / VPN (e.g., Tailscale).
   - Native desktop and Android hosts let you toggle LAN or Tailscale in **Network Management**.
   - Use **HTTPS** for any public or untrusted network.
2. **Create a one-time link:** Open **Connected devices → Add device**, choose **Client**, **Recorder**, or **Browser access** (desktop or mobile), and share the QR code or `#pair=` link directly with your trusted device.
3. **Bookmark the clean URL:** After redeeming the link, bookmark the clean address without the `#pair=` fragment. Management links grant owner access, so issue a new link if one expires or is ever compromised.

## Backup and restore

Default backups capture the SQLite database (with its matching `.meta.json`). Pass `--include-audio` to include active recordings. Credential directories (`.secrets/`) are excluded and should be backed up separately.

**Back up a running Docker hub:**

```sh
docker compose -f rust/docker-compose.yml exec -T memobaton-rust memobaton-server --data-dir /data backup --out /data/backups
docker compose -f rust/docker-compose.yml cp memobaton-rust:/data/backups ../memobaton-backups
```

**Test restoring into a brand-new directory:**

```sh
memobaton-server restore --from /path/to/backup.sqlite3 --to /path/to/new-directory
memobaton-server --data-dir /path/to/new-directory doctor --json
```

`restore` never overwrites an existing directory. Verify the restored data with `doctor` before switching your live hub.
