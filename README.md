<p align="center">
  <img src="docs/assets/banner.svg" width="100%" alt="MemoBaton">
</p>

<p align="center">
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="docs/AGENTS_GUIDE.md">Connect AI</a> ·
  <a href="docs/RECORDING.md">Voice &amp; Hardware</a> ·
  <a href="docs/README.md">Docs</a> ·
  <a href="https://github.com/gyf2026/MemoBaton/releases/latest">Releases</a> ·
  <a href="LICENSE">Apache 2.0</a>
</p>

# Pass the baton across every AI — without starting over.

**MemoBaton is a self-hosted memory and context hub for your AI assistants and real-world voice.** Keep decisions, corrections, tasks, and meeting context on hardware you own. Switch apps, devices, or models while staying on the same page.

**Android · macOS · Windows · Docker · Linux · ESP32**

```mermaid
flowchart LR
  subgraph AI["AI Assistants (Opt-in)"]
    A1["Claude · Codex · Cursor"]
    A2["Windsurf · Kiro · OpenClaw"]
    A3["Muse · Dots (Remote MCP / OAuth)"]
  end

  subgraph Voice["Real-World Voice (Optional)"]
    V1["Android · macOS · Windows"]
    V2["ESP32 Firmware (Experimental)"]
  end

  subgraph Hub["Your MemoBaton Hub (Rust + SQLite)"]
    H["One lightweight binary\nPhone · Desktop · Server · Docker"]
  end

  subgraph UI["Your Interfaces"]
    U["Desktop Console & Mobile Web"]
  end

  AI <-->|"Scoped MCP / OAuth / Skill"| Hub
  Voice -->|"Offline queue & audio"| Hub
  Hub <-->|"One-time QR pairing"| UI
```

## See a handoff in 30 seconds

Imagine building **Field Notes**, a travel journal app. You started with Claude asking for PDF export, then changed your mind:

> “Use Markdown instead of PDF. Keep all photos on this device.”

1. **Claude saves your correction.** You authorize it to record your turn and public reply under **Field Notes**.
2. **Codex picks up the baton.** In a fresh session, Codex retrieves the project history, sees that Markdown replaced PDF while keeping the local-photo rule, runs the tests, and reports the result back.
3. **Claude checks the outcome.** Next time you ask, it reads Codex’s test results right alongside your original words — and you can open the hub anytime to verify everything yourself.

![Field Notes demo showing the request, correction and reported outcome in MemoBaton](docs/assets/demo/handoff.gif)

## Why MemoBaton?

- **Cross-AI handoffs, grounded in original words.** MemoBaton stores what you actually said and tracks corrections over time, rather than relying on lossy black-box summaries. Newer explicit corrections replace only the conflicting condition.
- **Zero extra LLM API keys required.** Basic storage, FTS5 search, Git/workspace project matching, task tracking, and handoffs work out of the box with no separate model subscription. Enable local hybrid vector search or smart summaries only when you want them.
- **Single Rust binary + SQLite — even on an Android phone.** No heavy Postgres or vector database stack. Run MemoBaton natively on an ARM64 Android phone (with built-in LAN and Tailscale access), macOS, Windows, Linux, or Docker.
- **Bring real-world voice & hardware into context.** Record on Android, macOS, Windows, or experimental [ESP32 hardware](docs/RECORDING.md#esp32-hardware-experimental) with offline queues. Transcribe locally with Sherpa ONNX, distinguish speakers with voiceprints, click any line to replay the original audio, and share only meeting summaries with AI unless you explicitly grant transcript access.
- **Fine-grained 4-category permissions.** Control access independently across `project`, `commitments`, `activity` (plus separate `transcript:read`), and `profile`, combined with source filters. Raw audio stays strictly yours.

## Quick start

Pick **one** device to host your hub. You can pair your phone, laptop, and AI assistants to it anytime.

### Desktop App (macOS & Windows)

Includes the server, both web consoles, system tray residency, and optional local recording. Run one command from any terminal to install or update (your hub data is preserved):

**macOS Terminal**

```sh
(installer=$(curl -fsSL https://github.com/gyf2026/MemoBaton/releases/latest/download/install-macos.sh) && /bin/bash -c "$installer")
```

**Windows PowerShell**

```powershell
& ([scriptblock]::Create((Invoke-RestMethod -UseBasicParsing -ErrorAction Stop https://github.com/gyf2026/MemoBaton/releases/latest/download/install-windows.ps1)))
```

Open **MemoBaton** from Applications on macOS or the desktop shortcut on Windows. [Offline installation, checksums & updates](docs/GETTING_STARTED.md#desktop-app)

### Android (ARM64)

Download the APK from [GitHub Releases](https://github.com/gyf2026/MemoBaton/releases/latest) — or [build from source](android/README.md). One app works both as a **standalone on-device hub** (with optional LAN or Tailscale sharing) and as a **remote client + background recorder** paired to another hub.

### Docker Compose

From the repository root (Linux containers, fresh installation):

```sh
docker compose -f rust/docker-compose.yml build
docker compose -f rust/docker-compose.yml run --rm memobaton-rust memobaton-server --data-dir /data pair-local --json
docker compose -f rust/docker-compose.yml up -d --wait
```

Save the private `console_token` printed by step 2, then open [the desktop console](http://127.0.0.1:8766/) or [mobile web](http://127.0.0.1:8766/mobile/). Later restarts only need the last command.

### Linux / Standalone Server

Grab a prebuilt server archive from [Releases](https://github.com/gyf2026/MemoBaton/releases/latest) or build from source using [install-rust.sh](rust/scripts/install-rust.sh) / [install-rust.ps1](rust/scripts/install-rust.ps1). See [Getting Started](docs/GETTING_STARTED.md) for the full comparison table and backup steps.

### Your first 3 steps

1. **Open the console** and switch freely between **English** and **简体中文** on the sign-in screen or sidebar.
2. **Pair another device** under **Connected devices → Add device** with a one-time link or QR code.
3. **Connect an AI assistant** via OAuth or **Connect agent**, then run your [first 2-minute handoff](docs/AGENTS_GUIDE.md#try-a-real-handoff).

## Supported AI clients

Every assistant gets its own identity, credentials, and scoped permissions.

| Client | Recommended transport | Guide |
|---|---|---|
| **Claude Code, Codex, Cursor, Kiro, Windsurf, OpenClaw** | Streamable HTTP MCP (`/mcp`) | [Connect an assistant](docs/AGENTS_GUIDE.md#client-templates) |
| **Claude Desktop** | Local `stdio` bridge (`memobaton-server stdio`) | [Connect an assistant](docs/AGENTS_GUIDE.md#client-templates) |
| **Cloud assistants (e.g., Muse, Dots)** | Remote HTTPS MCP + OAuth dynamic registration | [OAuth setup](docs/AGENTS_GUIDE.md#grant-access) |
| **HTTP-capable agents & scripts** | Authenticated HTTP Skill (`/api/skill/`) | [HTTP Skill](skills/memobaton-http/SKILL.md) |

## One hub across devices

<table>
<tr>
<td width="73%" valign="top"><img src="docs/assets/demo/desktop.png" alt="MemoBaton desktop console in English"></td>
<td width="27%" valign="top"><img src="docs/assets/demo/mobile.png" alt="MemoBaton mobile interface in English"><br><sub>Mobile Web &amp; Android</sub></td>
</tr>
</table>

- **Trace any decision.** Search original turns, verify task evidence, and see which assistant reported each update.
- **Replay meeting moments.** Jump from a transcribed line straight back to the original audio clip (owner & personal management devices only).
- **One-time QR pairing.** Add a phone, tablet, or second computer cleanly without exposing your owner token to assistants.
- **Simple, portable backups.** Back up SQLite (and optionally audio) with one command; credentials stay safely separate. [Backup & restore](docs/GETTING_STARTED.md#backup-and-restore)

## Privacy & boundaries

MemoBaton is built to be transparent about what moves where:

- **Opt-in submission.** Only records explicitly submitted by connected clients reach your hub; MemoBaton does not automatically scrape chat histories across platforms.
- **Four-category scoping.** `project` read access covers all projects and non-project turns within your allowed sources — project IDs filter context rather than creating hard security walls. Use separate hubs for strict isolation.
- **Three-tier voice privacy.** Activity summaries, verbatim transcripts (`transcript:read`), and raw audio (owner-only) are granted separately.
- **Your choice of external services.** External LLM providers and cloud speech services receive data only if you explicitly configure and authorize them.
- **Independent hubs today.** Connect devices to the same hub to share records; separate hubs stay independent and do not auto-sync.

Read the full [Security Policy](SECURITY.md) and [Privacy Guide](docs/README.md#privacy).

## Documentation & community

| Topic | Link |
|---|---|
| Full documentation map & FAQ | [docs/README.md](docs/README.md) · [中文文档](docs/README.zh-CN.md) |
| Installation, pairing & backups | [docs/GETTING_STARTED.md](docs/GETTING_STARTED.md) |
| Connecting AI assistants & OAuth | [docs/AGENTS_GUIDE.md](docs/AGENTS_GUIDE.md) |
| Voice recording, voiceprints & ESP32 | [docs/RECORDING.md](docs/RECORDING.md) |
| Architecture, plugins & testing | [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) · [API Contract](docs/RUST_API_CONTRACT.md) |
| Contributing & changes | [CONTRIBUTING.md](CONTRIBUTING.md) · [CHANGELOG.md](CHANGELOG.md) |

Found a bug or have an idea? [Open an issue](https://github.com/gyf2026/MemoBaton/issues/new/choose) (strip private conversations, tokens, and pairing links first). For security concerns, use [private vulnerability reporting](SECURITY.md).

<sub>MemoBaton grew out of Locket and was previously named Memophin. Licensed under [Apache-2.0](LICENSE) · [NOTICE](NOTICE) · [THIRD_PARTY.txt](THIRD_PARTY.txt)</sub>
