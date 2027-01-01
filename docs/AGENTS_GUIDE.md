# Connect AI Assistants

[中文版](AGENTS_GUIDE.zh-CN.md) · [Documentation](README.md) · [Getting Started](GETTING_STARTED.md)

Each AI assistant connects with its own identity, credentials, and fine-grained permissions. Keep your owner `console_token` strictly for managing the hub.

## Understand the 4 permission categories

Grant only what each assistant needs, filtered by **source** if desired:

| Category | What it covers | Notes |
|---|---|---|
| `project` (`read` / `write`) | Project and non-project assistant turns across allowed sources | Project IDs filter queries; they do not isolate projects. Use a separate hub for strict separation. |
| `commitments` (`read` / `write`) | Tasks and commitments | Grant write separately if an assistant should create or close tasks. |
| `activity` (`read` / `write`) | Meeting and voice timeline summaries | Does **not** include verbatim transcripts or audio. |
| `transcript:read` | Verbatim speech transcript text | Separate opt-in toggle alongside `activity`. **Raw audio is never exposed to AI agents.** |
| `profile` (`read` / `write`) | User preferences and profile facts | Filterable by source even without an LLM. |

## Choose how to connect

### Option 1: OAuth dynamic registration (Recommended for remote/cloud clients)

Best for clients like **Muse**, **Dots**, or any MCP client supporting OAuth 2.0 dynamic client registration:

1. Enter your hub’s reachable HTTPS MCP URL in the client (for example `https://hub.example.org/mcp`).
2. Approve the requested categories and sources in the browser consent screen.
3. Want the assistant to read verbatim speech transcripts? Toggle **Include transcript text** on that same consent page (off by default).
4. Reconnect anytime to adjust permissions.

> For self-hosted reverse proxies, publish an explicit non-loopback HTTPS origin without a path, preserve the original `Host` header (including port), and proxy `/mcp`, `/.well-known/*`, `/oauth/*`, and `/api/*` on the same origin as the web console and `/oauth-consent`. Reauthorize clients after a hub restart. Details: [MCP OAuth contract](RUST_API_CONTRACT.md#mcp-oauth-clients).

### Option 2: Console "Connect agent" (Local & desktop clients)

1. Sign in to the desktop console. If agent access is disabled, open **Manage agents → Allow agent access**.
2. Click **Connect agent**, pick your client and protocol, and enter a reachable endpoint (use `http://127.0.0.1:8766/mcp` when the client runs on the same machine as the hub).
3. Give the connection a clear name, review its categories and allowed sources, and click **Authorize and generate**.
4. Apply the generated snippet in your client’s private configuration.
5. Ask the assistant to call `get_my_permissions` to verify its active identity, sources, and `allowed_tools`.

### Option 3: HTTP Skill

For lightweight clients or scripts that can send authenticated HTTP POST requests, use the bundled [HTTP Skill](../skills/memobaton-http/SKILL.md) with `/api/skill/`. For MCP clients, see the [MCP Skill](../skills/memobaton/SKILL.md).

## Client templates

`memobaton-server connect` prints a ready-to-paste configuration template **without** reading or embedding any live token:

```sh
memobaton-server connect --url http://127.0.0.1:8766/mcp --client codex --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client claude_code --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client claude_desktop --transport stdio
memobaton-server connect --url http://127.0.0.1:8766/mcp --client cursor --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client kiro --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client windsurf --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client openclaw --transport http
memobaton-server connect --url http://127.0.0.1:8766/mcp --client skill_http --transport http
```

- **Streamable HTTP (`/mcp`):** Best for modern MCP clients. Keep bearer tokens in your client’s private config, never inside a shared repository.
- **Local `stdio` bridge:** The client spawns `memobaton-server stdio --url http://127.0.0.1:8766/mcp` and injects `MEMOBATON_TOKEN`. Even if your hub runs in Docker, the client machine needs the local `memobaton-server` executable.

## Try a real handoff (2 minutes)

Connect assistant A (`project:write`) and assistant B (`project:read`) to the same hub.

**1. In assistant A**

> For Field Notes, export Markdown instead of PDF. Keep photos on this device. Save this request and your public reply in MemoBaton and confirm whether it was saved.

Look for a `report` receipt with `ok=true` and a `material_id`. (A receipt confirms the turn was saved; tasks are updated separately with `create_todo` / `update_todo`.)

**2. In a fresh session with assistant B**

> Resume Field Notes from MemoBaton. What export format did I choose, what must stay local, and what is still unverified? Check original words if needed. Do not change any files yet.

Assistant B calls `get_handoff`, reads Markdown and local photos from your original words, and asks before making changes. When a sample is incomplete, it can fetch missing turns with `get_evidence` or `recall`.

## Cloud agents & meeting context

- **Sharing tasks between cloud assistants:** Give Muse `commitments:write` and Dots `commitments:read` (including Muse’s source). Ask Muse to save a task, then ask Dots to list it.
- **Adding meeting context:** Pair a recorder, enable transcription and summarization, confirm a summary exists, then grant `activity:read` for that source. Default project presets intentionally exclude `activity` and `profile`.

## Troubleshooting

| Symptom | What to check |
|---|---|
| No tools appear | Confirm **Allow agent access** is enabled, check transport and URL, and verify the client reloaded its config. |
| `401 Unauthorized` | Check the hub URL and token. Reauthorize OAuth clients after a hub restart. |
| `403 Forbidden` | Call `get_my_permissions` to compare categories, source filters, and `allowed_tools` with the intended grant. |
| Missing conversation | Confirm assistant A got a `report` receipt, both assistants share the same hub/project/source, and check pagination if `history_sample.incomplete` is true. |
