# MemoBaton Core & Server (`rust/`)

This workspace contains the cross-platform Memo Core (`memobaton-core`) and `memobaton-server` — the single lightweight Rust + SQLite backend shared by macOS, Windows, Linux, Docker, and Android.

- Full HTTP / MCP / Skill / SDK contract: [docs/RUST_API_CONTRACT.md](../docs/RUST_API_CONTRACT.md)
- User guides: [Getting Started](../docs/GETTING_STARTED.md) · [Connect AI](../docs/AGENTS_GUIDE.md) · [Voice & Hardware](../docs/RECORDING.md) ([中文](../docs/RECORDING.zh-CN.md))
- Build & release notes: [docs/BUILD.zh-CN.md](../docs/BUILD.zh-CN.md) · [CHANGELOG.md](../CHANGELOG.md)

Use a dedicated `--data-dir` and an unused port (default `8766`; avoid `8765`). Legacy `memophin.sqlite3` files, `MEMOPHIN_*` env vars, and `X-Memophin-*` headers remain supported as compatibility fallbacks.

## Runtime entry points

- **Standalone installers:** [scripts/install-rust.sh](scripts/install-rust.sh) (macOS / Linux) and [scripts/install-rust.ps1](scripts/install-rust.ps1) (Windows). Runtime requires zero dev tools; upgrades preserve data.
- **Bundled Web UIs:** `--web-dir` / `MEMOBATON_WEB_DIR` serves the desktop console at `/`; `--mobile-dir` / `MEMOBATON_MOBILE_DIR` (or adjacent `mobile-dist/`) serves mobile Web at `/mobile/`. Missing mobile assets return `404`.
- **Docker:** [Dockerfile](Dockerfile) and [docker-compose.yml](docker-compose.yml) (build context must be the repository root `.`). Initialize credentials before binding `0.0.0.0`.
- **Local bootstrap:** `pair-local` prepares console and recording credentials for a trusted local host without issuing cross-device invite links.

## Key capabilities & boundaries

### Cross-agent handoffs (original words first)

- **Protocols:** Streamable HTTP MCP (`/mcp`), local `stdio` bridge (`memobaton-server stdio --url <URL>` reading `MEMOBATON_TOKEN`), HTTP Skill (`/api/skill/tools/{name}`, `/api/skill/call`), and SDK context routes (`POST /api/context/{tool_name}`). Config templates come from `memobaton-server connect` (supports `codex`, `claude_desktop`, `claude_code`, `cursor`, `kiro`, `windsurf`, `openclaw`, `skill_http` — never embeds live tokens).
- **Plain-turn reporting:** `report` accepts `turn.user` and public `turn.reply` (up to 100,000 Unicode chars each, no chain-of-thought/secrets/raw files) with stable `session_id` and `message_id`. Structured `items` and `topic_key` are optional. Missing `occurred_at` falls back to `received_at`.
- **Bounded recall & identity-scoped queries:** `recall(mode="recent"|"dialogue"|"user_inputs")` uses `effective_ts_us` keyset pagination (`O(limit)` memory). `agent` filters match server-bound token identity, never self-reported strings. `get_handoff` separates `session_context` from `project_shared` and accurately reports `unorganized_turns`.
- **Todos & previews:** Todos retain `created_material_id` and `result_material_id` across versions without duplicating progress items. Session lists return `title`, `first_user_preview`, and `latest_user_preview`.

### Project matching, search & organization

- **Non-LLM project matching:** `POST /api/projects/resolve` / `resolve_entity` matches by (1) exact `project_id`, (2) normalized Git repo fingerprint, (3) normalized workspace path on the same `device_id`, (4) confirmed alias (never merges conflicting repos). Supports rename, manual binding, transactional merge, and undo (`POST /api/projects/merges/{id}/undo`).
- **Hybrid search:** `GET /api/memories/search?q=...&hybrid=true` fuses FTS5 and vectors via RRF when `semantic` is ready, returning `search_mode: "hybrid" | "fts5" | "like"` and gracefully falling back when disabled or low power. Optional API keys for `semantic` are stored under `.secrets/`, never SQLite.
- **Incremental project organizer:** `POST /api/projects/{id}/organize` updates `project_summaries` from raw turns only (never overwrites `manual_notes` or original turns). Deleting/restoring organized turns invalidates affected auto-summaries; reads fail closed with `summary_status: "restricted_fallback"`.
- **Soft delete & revisions:** Ordinary memories, facts, and materials support soft delete and restore; `memory_history`, `update_memory`, and `revert_memory` are owner-only.

### Voice, audio & resources

- **Streaming audio playback:** `GET /api/recordings/{id}/audio` streams `audio/wav` with RFC 9110 single-range `206`/`416`, `no-store`, and `nosniff`. Restricted strictly to authenticated owners and personal management pairings (`transcript:read`, ordinary admins, and project tokens receive `403`).
- **Cascading delete:** `DELETE /api/recordings/{id}` requires `X-MemoBaton-Admin: 1`, removes linked `segments`, FTS, vectors, queue, and audio rows transactionally, safely removes the WAV file, and writes audit entry `recording.delete`.
- **Verified resource downloads:** `POST /api/admin/resources/download` (admin + `X-MemoBaton-Admin: 1`) streams into `.part` with `Range`/`206` resume, SSRF protection (loopback blocked unless `MEMOBATON_RESOURCE_ALLOW_LOOPBACK` is set), disk-space preflight, SHA-256 + Ed25519 verification, and atomic `active`/`previous` swap.
- **Instance guard:** Recording uploads verify `GET /api/instance` and send `X-MemoBaton-Instance-Id`.

### Permissions, OAuth & data format

- **4-category model:** `project`, `commitments`, `activity` (plus separate `transcript:read`), and `profile` with optional source filters. `project:read` covers all projects and non-project turns within allowed sources. Check effective grants via `get_my_permissions`.
- **Admin & OAuth:** `/api/admin/tokens` manages creation, scoped updates (`PATCH`), rotation (`POST .../rotate`), and revocation. `/api/admin/rules`, `/api/admin/health`, `/api/admin/audit`, `/api/admin/listening/pause`, `/api/admin/devices`, `/api/admin/voiceprint`, and `/api/admin/agents/policy` cover runtime ops. [MCP OAuth](../docs/RUST_API_CONTRACT.md#mcp-oauth-clients) supports manual loopback registration and dynamic registration on explicitly advertised non-loopback HTTPS origins (serving web assets and `/oauth-consent` on the same origin; preserve `Host` header including port; reauthorize after hub restart).
- **Data format:** New databases store `core.data_format_version = "rust-v2"` in `app_kv`. Try new releases in a fresh `--data-dir`.

## CLI commands

```sh
memobaton-server --data-dir /path/to/data --port 8766 --web-dir /path/to/web-dist --require-token
memobaton-server connect --url http://127.0.0.1:8766/mcp [--client codex] [--transport http]
memobaton-server stdio --url http://127.0.0.1:8766/mcp
memobaton-server backup --out /path/to/backups                  # DB only
memobaton-server backup --include-audio --out /path/to/backups  # DB + active recordings
memobaton-server restore --from /path/to/backups/<file>.sqlite3 --to /path/to/new-dir
memobaton-server doctor [--json]
```

## Independent organizer rules

The bundled [memory_rules.json](crates/memobaton-core/src/memory_rules.json) (schema 1) serves as the template for signed prompt updates:

```sh
node scripts/pack-rules.mjs /path/to/next.json /secure/path/ed25519.pem > /path/to/rules.json
```

Keep the Ed25519 private key outside the repo and clients. Publish the signed `rules.json` on the latest release of `gyf2026/MemoBaton-Rules`; hubs verify SHA-256 and Ed25519 signatures on download and local import. Override defaults before startup with `MEMOBATON_RULES_PUBLIC_KEY` (32-byte hex) or `MEMOBATON_RULES_URL` (fixed HTTPS URL). Owners explicitly preview and apply updates; previous packages and defaults remain available for rollback. Only prompt data changes — validation, authorization, and execution stay in code. See [RUST_API_CONTRACT.md](../docs/RUST_API_CONTRACT.md#organizer-rule-updates).

## Local checks

```sh
cd rust
export MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD=1
cargo test --locked
cargo build --locked
python3 scripts/test_handoff_transports.py
uv run --no-project --with mcp==2.3.0 python scripts/test_mcp_sdk.py
python3 scripts/verify_install_recovery.py --bin target/debug/memobaton-server
python3 scripts/xplat_rust_verify.py --bin target/debug/memobaton-server
```

Always test against temporary data directories and loopback ports. Local scripts cannot verify external device reachability, real cloud agents, or target-device audio capture.
