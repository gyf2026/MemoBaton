# MemoBaton Documentation

[中文版](README.zh-CN.md) · [Project home](../README.md) · [Releases](https://github.com/gyf2026/MemoBaton/releases/latest)

Start with **one hub** on a device you trust, connect two AI assistants, and run your first handoff. Optional features like voice recording, smart summaries, and remote access can be turned on whenever you are ready.

## Guides for users

| What you want to do | Read |
|---|---|
| Install MemoBaton on macOS, Windows, Android, Docker, or Linux | [Getting Started](GETTING_STARTED.md) |
| Connect Claude, Codex, Cursor, Muse, Dots, or other assistants | [Connect AI Assistants](AGENTS_GUIDE.md) |
| Pair a phone, tablet, or second browser | [Pair Devices](GETTING_STARTED.md#pair-other-devices) |
| Record meetings, enroll voiceprints, or explore ESP32 hardware | [Voice, Voiceprints & Hardware](RECORDING.md) |
| Back up and restore your hub | [Backup & Restore](GETTING_STARTED.md#backup-and-restore) |

## Developer & reference docs

| Topic | Read |
|---|---|
| Architecture, plugins & running tests | [Development Guide](DEVELOPMENT.md) |
| HTTP, MCP, OAuth & SDK contract | [API Contract](RUST_API_CONTRACT.md) |
| Build desktop, Android & server binaries from source | [Build Guide (Chinese)](BUILD.zh-CN.md) |
| Platform hosts & core workspace | [Memo Core & Server](../rust/README.md) · [Desktop Companion](../rust/desktop/README.md) · [Android Host](../android/README.md) |
| Hardware protocol (experimental) | [ESP32 Voice Capture Protocol](esp32-voice-capture-protocol.md) · [ESP32-C3](../firmware/esp32c3-xmini-xx41/README.md) · [ESP32-S3](../firmware/esp32s3-xingzhi-cube-1.54tft-wifi/README.md) |
| Remote session snapshot behavior | [Remote Session Snapshots](remote-snapshots.md) |
| Official product website preview | [Website README](../website/README.md) |

## Privacy

MemoBaton keeps data on your chosen hub and makes permissions explicit:

- **What gets stored:** Authorized assistants submit your original words and their public replies. Never submit secrets, passwords, private chain-of-thought, or raw file dumps.
- **How read scopes work:** `project` read access covers *all* projects and non-project turns within the allowed sources. Project IDs filter context rather than isolating data. Use separate hubs when you need strict isolation. Verify an assistant’s active scope anytime with `get_my_permissions`.
- **When data leaves your hub:** Any connected assistant may send retrieved text to its own model provider. Cloud speech recognition receives audio and external LLM providers receive selected text only if you configure and enable them.
- **How device pairing works:** One-time pairing links act as credentials; management links grant owner access. Check the target hub and device purpose before redeeming. Remove lost devices and separately revoke grants or unused invitations. See the [Security Policy](../SECURITY.md).

## FAQ

**Do I need an extra LLM API key?**  
No. Saving turns, searching with FTS5, matching projects, managing tasks, and cross-AI handoffs work without any extra model subscription. Local semantic search and automatic summaries are optional.

**Why doesn’t a conversation show up in my second assistant?**  
Confirm the first assistant actually called `report` and received `ok: true` with a `material_id`. Then check that both assistants point to the same hub, matching project, and permitted source filter.

**Why can’t my phone reach `http://127.0.0.1:8766`?**  
On a phone, `127.0.0.1` points to the phone itself. Enable LAN access or configure Tailscale / HTTPS on your hub, then create a fresh pairing link pointing to that reachable address.

**Can I run MemoBaton without a microphone?**  
Yes. Recording, transcription, and smart summaries are all optional plugins.

**Can I run multiple hubs?**  
Yes. Each hub keeps its own independent database. Connect devices and assistants that need shared context to the same hub.
