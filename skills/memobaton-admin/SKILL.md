---
name: memobaton-admin
description: Manage a user-authorized MemoBaton Memo Core server over HTTPS. Inspect runtime health and plugins, manage tokens/pairing/devices/voiceprints, configure models and guided settings, prepare resources, and manage network/Tailscale Funnel access.
license: Apache-2.0
---

# MemoBaton administration (Memo Server)

Use the owner's configured HTTPS (or loopback HTTP) origin and Bearer token from the client's credential store. All paths below are relative to `/api/admin` unless prefixed with `/api/`.

- Send `Authorization: Bearer <MEMOBATON_TOKEN>` on every request.
- For all write requests (`POST`, `PUT`, `PATCH`, `DELETE`), send `X-MemoBaton-Admin: 1` (legacy `X-Memophin-Admin: 1` is accepted for backward compatibility) and `Content-Type: application/json`.
- Never paste tokens in URLs, prompts, logs, or memory reports.
- `401` means missing/invalid/revoked token. `403` means insufficient scope, missing admin header, or missing explicit consent (`cloud_consent` / `public_access_consent`). `409` indicates conflict (e.g. `last_owner_token`).

## Diagnostics & Health

- `GET /api/core/status`, `GET /api/core/runtime`, `GET /api/status` — instance identity, dynamic host capabilities, plugin states, counts.
- `GET /health` — active alerts and operational health.
- `POST /health/{id}/respond` — acknowledge or snooze an alert (`version`, `action`: `"ack" | "snooze"`, optional `snooze_minutes`).
- `GET /audit` — admin audit log.
- `GET /transcription/failures` and `POST /transcription/{id}/retry` — inspect and requeue failed audio transcriptions.
- `GET /organize` and `POST /organize` — inspect or trigger background organization.

## Settings, Rules & Guided Configuration

- `GET /settings` and `PUT /settings` — runtime settings (`low_power`, `organize_settle_secs`, `listening_paused`, `listening_paused_reason`, `semantic`).
- `GET /guided-settings` and `PUT /guided-settings` — `auto_organize`, `item_wait_minutes`, `voice_silence_secs`, `audio_retention_days`, `people_scope` (`todos`, `voice_organize`, `watchlist`).
- `GET /watchlist` and `POST /watchlist/{id}/dismiss` — real sticky-note items derived from active alerts, open todos, and observation memories.
- `GET /rules` and `PUT /rules` — organization rules (`project_organize`, `voice_summarize`, `mcp_guidance`) with optimistic versioning.
- `GET /llm`, `POST /llm`, `POST /llm/disable`, `POST /llm/test` — LLM endpoint configuration and connectivity test (API keys stored isolated in `.secrets/`).
- `POST /semantic/reindex` — run incremental vector indexing.

## Plugins & Resources

- `GET /plugins`, `POST /plugins/plan`, `GET/PUT /plugins/{id}/config`, `POST /plugins/{id}/{action}` (`enable | disable | uninstall | update`).
- `GET /resources` — installed packs, pointers, refs, and discovered local reusable models.
- `GET /resources/catalog?lang=zh|en` — recommended ASR/voiceprint/semantic models matched to OS/arch/language.
- `GET /resources/jobs` — background download/preparation job progress.
- `POST /features/prepare` — body `{"feature": "recording" | "semantic" | "organize", ...}`; reuses compatible local resources, auto-enables dependencies, and starts background preparation when a signed source is provided.
- `POST /resources/check`, `POST /resources/install` (`local_dir` is owner-only), `POST /resources/download`, `POST /resources/{id}/rollback`, `DELETE /resources/{id}/{version}`.

## Tokens, Pairing, OAuth & Access

- `GET /tokens`, `POST /tokens`, `PATCH /tokens/{id}` (cannot strip `owner` from last active owner token when `require_token` is enabled), `POST /tokens/{id}/rotate`, `POST /tokens/revoke`.
- `POST /access/require_token` — toggle persistent token authentication (`require_token`).
- `GET /connections/options`, `POST /connections/config` — generate token-free client MCP/Skill templates.
- `GET /pairing-links`, `POST /pairing-links`, `DELETE /pairing-links/{id}` — one-time `#pair=` links (consumed via `GET /api/pair/preview` and `POST /api/pair/claim`).
- `GET /oauth/clients`, `POST /oauth/clients`, `DELETE /oauth/clients/{id}`.

## Devices, Voiceprint & Recordings

- `GET /devices`, `POST /devices`, `DELETE /devices/{id}`, `POST /listening/pause`.
- `GET /voiceprint`, `POST /voiceprint/enroll` (`label` + `wav_base64` or `recording_id`), `POST /voiceprint/forget`, `GET /voiceprint/pending`, `POST /voiceprint/pending/{id}`.
- `POST /api/recordings/{id}/retranscribe` — local Sherpa or optional OpenAI-compatible cloud ASR (`provider: "cloud"` strictly requires `cloud_consent: true`).
- `PATCH /api/segments/{id}` — edit transcript segment text (records edit history, updates FTS, invalidates cached segment embedding).

## Network & Tailscale / Funnel

- `GET /network/status` — bind host/port, detected LAN IPv4s, saved `advertised_urls`, read-only local `tailscale` CLI status.
- `POST /network/advertised` — save `{"urls": ["https://..."]}` (allowed in Host boundary check when `require_token` is enabled).
- `POST /network/funnel` — body `{"enabled": true|false, "public_access_consent": true|false}`. Enabling strictly requires BOTH `public_access_consent: true` AND `require_token: true`.

## Backups & Sync

- `GET /backups`, `POST /backups/create`, `POST /backups/verify` (backups default to `memobaton-backup-*.sqlite3`; restore accepts both `memobaton-backup-*.sqlite3` and legacy `memophin-backup-*.sqlite3`).
- `GET /sync/peers`, `POST /sync/peers`, `DELETE /sync/peers/{id}`, `POST /sync/peers/{id}/run`.

Never restore a backup over live data. For owner-only actions (API key entry, cloud consent, public Funnel consent, `local_dir` installs, token revocation), obtain explicit user confirmation first.
