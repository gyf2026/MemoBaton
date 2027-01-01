<p align="center">
  <img src="docs/assets/banner.svg" width="100%" alt="MemoBaton">
</p>

<p align="center">
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/AGENTS_GUIDE.md">Connect an assistant</a> ·
  <a href="docs/README.md">Documentation</a> ·
  <a href="website/README.md">Local site preview</a> ·
  <a href="LICENSE">Apache 2.0</a>
</p>

# Your choice of AI. Your memory.

**MemoBaton — A simple, self-hosted memory and context hub that puts you in control.**

Switching AI assistants often means explaining the same thing twice.

On your phone, tell one assistant, “The demo moved to Thursday. There’s no Wi-Fi at the venue, so we need a dry run.” Ask it to save that in MemoBaton. Back at your desk, ask another authorized assistant, “What’s left to do before Thursday?” It can look up your original message and remind you to test offline.

You can also search conversations, review meeting decisions and check off tasks yourself. Basic handoffs need no extra model or microphone.

**Android · Windows · macOS · Docker · Linux**

- **Choose where your records live.** Run the hub on Android, Windows, macOS or Linux, or deploy with Docker. Connect your other devices to the same hub.
- **Bring spoken decisions into context.** Record a meeting on your phone and send it to your remote hub for transcription and summarization. Once configured, you can let an agent use the summary. Verbatim transcripts need separate permission.
- **Decide what each assistant can do.** For example, let Muse add tasks and Dots read them. If you want Dots to plan around your writing schedule, grant access to the relevant profile sources too.

[Connect and authorize each assistant separately](docs/AGENTS_GUIDE.md#grant-access). Only records submitted by connected clients reach the hub. It does not automatically import your entire chat history.

## See a handoff

Imagine you’re adding an export button to a travel journal called **Field Notes**. You originally asked for PDF. Then you changed your mind.

> Use Markdown instead of PDF. Keep all photos on this device.

1. **Claude records the correction.** You authorize it to save your request and its public reply under Field Notes.
2. **Codex picks it up.** It retrieves the project history, keeps the local-photo requirement and tests Markdown export. It reports the result.
3. **Claude checks the outcome.** It can read the test result alongside your original words. You decide whether to accept the change.

![Field Notes demo showing the request, correction and reported outcome in MemoBaton](docs/assets/demo/handoff.gif)

The demo runs in the English desktop console. Conversations and test counts are fictional. Each assistant needs a connection and must actually use the tools. MemoBaton cannot see a conversation that a client has never shared.

## Quick start

**You can self-host MemoBaton today.** Start with [Docker Compose](#docker-compose), [build from source](docs/GETTING_STARTED.md#standalone-server) or run the hub on an [ARM64 Android phone](android/README.md). Desktop installers haven’t been published on GitHub yet.

Open the console to browse your records and manage tasks.

- **Want to connect an assistant?** If it supports OAuth dynamic registration, enter the hub’s HTTPS MCP URL and approve access in your browser. Otherwise use **Connect agent** to generate a configuration. [Connect an assistant](docs/AGENTS_GUIDE.md#grant-access)
- **Using another device?** Make sure it can reach the hub. Under **Connected devices**, create a one-time link. Scan the QR code on Android or paste the link on your other device to [pair it](docs/GETTING_STARTED.md#devices).

Switch between **简体中文** and **English** on the sign-in page or in the desktop sidebar. Your browser remembers the choice.

<details>
<summary>One-command installation for Mac and Windows (available after the first release)</summary>

Once the first public desktop release is available, run the command for your platform from any directory. It downloads and runs the installer from GitHub. Open MemoBaton in Applications on macOS or use the desktop shortcut on Windows.

**macOS Terminal**

```sh
(installer=$(curl -fsSL https://github.com/gyf2026/MemoBaton/releases/latest/download/install-macos.sh) && /bin/bash -c "$installer")
```

**Windows PowerShell**

```powershell
& ([scriptblock]::Create((Invoke-RestMethod -UseBasicParsing -ErrorAction Stop https://github.com/gyf2026/MemoBaton/releases/latest/download/install-windows.ps1)))
```

[Review the installers, install offline or update](docs/GETTING_STARTED.md#desktop-app)

</details>

### Docker Compose

If you need the source, [download the ZIP](https://github.com/gyf2026/MemoBaton/archive/refs/heads/main.zip) and extract it. With Docker Compose and Linux containers, run these commands from the repository root on a **fresh installation**. The first build downloads dependencies. The second command prints private credentials. Use a private terminal, save the credentials securely and never paste them into a chat or issue.

```sh
docker compose -f rust/docker-compose.yml build
docker compose -f rust/docker-compose.yml run --rm memobaton-rust memobaton-server --data-dir /data pair-local --json
docker compose -f rust/docker-compose.yml up -d --wait
```

Open [the console](http://127.0.0.1:8766/) on the Docker host. Sign in with the `console_token` value. The [mobile interface](http://127.0.0.1:8766/mobile/) uses the same hub. For later starts, run only the last command.

[Try a first handoff](docs/AGENTS_GUIDE.md#try-a-real-handoff) when you’re ready to use a second assistant.

> **Before granting access** · Project read access covers all projects and non-project assistant conversations within the allowed sources. A project ID selects context. Use a separate hub when you need separate data boundaries. Keep owner credentials out of assistant configurations.

### Choose your setup

| I want to… | Start here |
|---|---|
| Host a hub on a computer or server | [Docker and standalone installation](docs/GETTING_STARTED.md) · [macOS/Linux installer](rust/scripts/install-rust.sh) · [Windows installer](rust/scripts/install-rust.ps1) |
| Use a tray app with optional recording | [macOS and Windows desktop companion](rust/desktop/README.md) |
| Use a phone as the hub or connect it to another device | [Android ARM64 host](android/README.md) · [Mobile Web and pairing](docs/GETTING_STARTED.md#devices) |
| Connect Codex, Claude, Cursor or another client | [MCP, stdio, OAuth and HTTP templates](docs/AGENTS_GUIDE.md) |

## One hub across devices

<table>
<tr>
<td width="73%" valign="top"><img src="docs/assets/demo/desktop.png" alt="Desktop console in English"></td>
<td width="27%" valign="top"><img src="docs/assets/demo/mobile.png" alt="MemoBaton mobile interface with sample data"><br><sub>Mobile · English</sub></td>
</tr>
</table>

- **Trace a decision.** Search earlier turns, inspect the evidence behind a task and see which assistant reported a result. A task retains its status until explicitly updated.
- **Bring in real-world context.** Optional desktop and Android recording can queue clips offline. With the relevant components configured, you can transcribe audio, label speakers and review a timeline.
- **Control what leaves your device.** Choose permissions for projects, commitments, activity and profiles. Connected assistants and external model providers can receive data you share with them. [Review privacy and pairing](docs/README.md#privacy).
- **Keep a recoverable copy.** Back up SQLite and plan separately for credentials and original audio. [Backup and restore](docs/GETTING_STARTED.md#backup).

Connect your phone and computer to the same hub to see the same records. If each device runs its own hub, the two collections stay separate. Independent hubs don’t sync automatically.

## Build and contribute

[Architecture and plugins](docs/DEVELOPMENT.md) · [API contract](docs/RUST_API_CONTRACT.md) · [Tests](.github/workflows/test.yml) · [Changes](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)

[Open an issue](https://github.com/gyf2026/MemoBaton/issues/new/choose) with your device, version, what you tried and what happened. Remove private conversations, tokens and pairing links first. [Report security issues privately](SECURITY.md).

MemoBaton grew out of Locket and was previously called Memophin. [Apache License 2.0](LICENSE) · [Attribution](NOTICE) · [Third-party notices](THIRD_PARTY.txt)
