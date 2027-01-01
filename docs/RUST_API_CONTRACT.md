# MemoBaton Memo API Contract

Unified HTTP, MCP, Skill, and SDK contract for Web and Mobile UI development against the Memo Core backend (`memobaton-server`, formerly `memophin-server`). All examples use the shared TypeScript client [`@memobaton/shared`](../frontend/shared).

> Scope & compatibility note: Keep test/dev instances on an isolated empty data directory and an unused loopback port with `--require-token`. Legacy `MEMOPHIN_*` environment variables, `X-Memophin-Admin` / `X-Memophin-Instance-Id` headers, and existing `memophin.sqlite3` databases remain accepted as compatibility fallbacks.

**4-Category Agent Permission Model.** Agents are authorized horizontally across 4 independent categories without per-project locking:
1. `project:read` / `project:write`: all projects and non-project Agent conversations (legacy `memory:read` / `memory:write` / `memory:report` map here on read).
2. `commitments:read` / `commitments:write`: all todos and commitments (including `GET /api/commitments/reviews`).
3. `activity:read` / `activity:write` (plus sub-switch `transcript:read`): unified personal voice timeline summaries and `GET /api/memories/recent-focus` (MCP `get_recent_focus`). Raw audio (`/api/recordings/*/audio`, `/api/segments/*/audio`) is owner-only and never exposed to Agents.
4. `profile:read` / `profile:write`: per-source `user_profile_facts` and LLM-synthesized `memories(kind='profile')` via `GET /api/profile?source=`, `POST /api/profile/facts`, `DELETE /api/profile/facts/{id}`, `POST /api/admin/profile/synthesize` (owner-only), and MCP `get_profile` / `upsert_profile`. Raw facts are stored separately per source and remain queryable by `agent`/`source` even when no LLM is configured.

**Local pairing.** `memobaton-server --data-dir <dir> pair-local --json` is for a trusted local host. Its output includes secrets. It does not create a one-time remote invitation. The Web UI and server are separate build artifacts.

## 1. Auth Headers & Security Rules

| Header | Required When | Purpose |
| --- | --- | --- |
| `Authorization: Bearer <token>` | Any authenticated route when `--require-token` is enabled (always for scoped agents and owner admin routes on remote/token-gated instances) | Binds request to server-verified `Principal` (`id`, `scopes`, `allowed_sources`). Never trusted from request body. |
| `X-MemoBaton-Admin: 1` (legacy compat: `X-Memophin-Admin: 1`) | All admin write routes (`/api/admin/*` writes, `/api/core/low_power`, project/todo/memory mutations via `MemoBatonClient`) | CSRF guard for browser-originated mutations. |
| `X-MemoBaton-Instance-Id: <id>` (legacy compat: `X-Memophin-Instance-Id: <id>`) | Required for phone recording uploads. Checked on every route when present. | Discover via `GET /api/instance` without credentials. A target mismatch returns HTTP 409 before mutation. |
| `Accept-Language: zh-CN \| en` | Optional | Preferred response language for localized guidance/messages. |

Key isolation guarantees:
- Secrets (LLM API keys, embedding API keys, sync peer Bearer tokens) are stored exclusively in `0o600` secret files under `<data_dir>/.secrets/` and `<data_dir>/.sync_secrets/`, never in SQLite `app_kv`, backups, or connection template outputs.
- Management scopes (`owner` / `admin`) cannot be combined with `project:*` or `allowed_sources` restrictions.
- Redirects are rejected (`redirect: "error"` in `FetchRequestAdapter`, `Policy::none()` in Rust `reqwest`).
- Soft-deleted memories, facts, and materials are excluded from handoff, recall, search, evidence, and organized summaries.

### Mobile Web delivery and device pairing

- Standalone Memo Core serves desktop assets at `/` and the independent mobile build at `/mobile/` (`--mobile-dir <dist>` or `MEMOBATON_MOBILE_DIR`, with `mobile-dist` auto-discovery). Missing mobile builds return 404. Use relative assets. The API remains at `/api`, never `/mobile/api`. No global CORS change or native bridge is required.
- Issue via `POST /api/admin/pairing-links` (SDK `createPairingLink`). For `purpose:"mobile_client"` the URL ends in `/mobile/#pair=<secret>`. Pass the API base as `base_url`, preserving any proxy prefix. Use HTTPS for public endpoints. Private HTTP requires a trusted LAN. Clear the fragment immediately. Use SDK `parsePairingLink` with the full URL for the correct API base. Never route a bare secret to a previously saved, unrelated target.
- Ordinary mobile pairing defaults to `transcript:write` and `memory:read`. Recording-only links use `device_record`. An Agent keeps its explicit project, source and operation restrictions. An Agent with `admin` can read organized non-project memories across sources and has no implicit project access. Raw transcripts, polished transcript blocks and evidence identifiers require an owner, a personal management device or explicit `transcript:read` within the allowed sources. Project-restricted grants cannot access recordings.
- `GET /api/recordings/{id}/audio` requires an authenticated owner or a redeemed personal management pairing. External `transcript:read` grants cover text only. Ordinary admins and project tokens also receive HTTP 403 for full and range requests, before the server looks up the recording.
- Only an authenticated owner may issue “All hub data and management” with `{purpose:"mobile_client",management:true}` and no custom scopes or source filters. This grants **full hub ownership**, including data deletion, system and feature settings, Agent configuration, grants, revocation and issuing further owner pairings. Share the one-time link only with a trusted personal device. Review existing devices before upgrading because this applies to previously redeemed management links too. Desktop invitations exclude loopback and prefer an endpoint verified for this instance. Local console tickets and native host controls remain local.
- Pairing creation, preview and claim keep the original stored scopes (`admin`, `memory:write`, `commitments:write`, `transcript:write`). Preview adds `grants_owner` for disclosure. Never use this field for authorization. On each authentication Core derives `device:management` and `owner` in `get_my_permissions` only for an active mobile credential matching the original unrestricted management claim, instance, issuance channel and redemption timestamp. A matching scope list alone grants no ownership. Each device has its own secret and source. Removing a device revokes that credential immediately. Independently issued credentials and outstanding invitations must be revoked or cancelled separately. Link expiry limits redemption only.
- For owners and personal management devices, `listTodos()` covers all projects and non-project partitions. Passing `project_id` filters to that project. PATCH requires the last read version and write access, preserves the original partition and records the editing source.
- Call `previewPairingLink(secret)` (`GET /api/pair/preview`, secret in `X-MemoBaton-Pair-Secret`), verify validity, instance, purpose and actual scopes. Then `claimPairingLink({secret,expected_instance_id,expected_purpose,device_name})` (`POST /api/pair/claim`). Both expectations are required for management. Use a credential-free SDK client for redemption. Store the returned token per instance and identity. Use the returned instance ID on subsequent requests. A 403 indicates a denied operation, not an empty collection. Revoke claimed credentials through the existing token API. Cancelling a link does not revoke a claimed token.
- A localized `device_name` is accepted for display. The issued source uses a distinct safe identifier. Owner `listDevices()` includes claimed mobile identities as `mobile_client` or `mobile_management`. Pass the opaque ID to `removeDevice(id)` to revoke that paired token. An unrelated device with the same display name is unaffected. Admin and owner may use `getPlugins()` for status. Token listings, device administration, plugin mutations and full voiceprint queue access remain owner-only. A management device can review its own [device samples](#device-voice-samples-desktop-and-mobile) by receipt.
- `GET /api/status` returns the persistent display name `hub_name` (null until set). Keep using `instance_id` to verify the pairing target. Owner-only `GET /api/admin/network/status` distinguishes private `tailscale.serve_urls` from public `tailscale.funnel_urls`. Verify the selected address against the intended instance before issuing a link.

### Trusted LAN service addresses

- The shared SDK exports `backendAddressKind(raw)` from `@memobaton/shared`. Input is an absolute service URL with no userinfo, query or fragment. The result is `loopback`, `lan-http`, `https` or `null`. Parse an invitation with `parsePairingLink` before checking its base URL.
- Private HTTP is limited to IP literals in 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16 and IPv6 fc00::/7. Public addresses and non-localhost DNS names require HTTPS. The service never resolves DNS to decide whether to allow HTTP. Show the plaintext risk before using a LAN address. HTTP exposes tokens and memory content to network interception.
- A user or host must explicitly enable LAN listening with token authentication and an active owner. Saving service URLs using `POST /api/admin/network/advertised` does not enable listening. Status endpoints return the effective addresses. Use the service root for pairing, `/mcp` for MCP and `/api/skill` for Skill. Published HTTPS roots are eligible MCP OAuth issuers under §3.5. Console tickets, models, resource downloads and sync retain their own policies.

### Shared readback and recovery behavior

- Web and mobile check the current grant on connection or hub/identity change. Navigation, idle time and resuming that session do not trigger a separate grant check. Every server request still enforces authorization. A 401 ends the session. Sensitive 403 responses can trigger masking and revalidation. Without a request or denial, cached views may remain stale. See [session tests](remote-snapshots.md).

- With a query, project turns and recall can use the enabled local index alongside text matches. Set `hybrid:false` for text only. `search_mode` indicates `exact` or `hybrid`. Source, project, client and session restrictions still apply. A write-only reporter can obtain its persisted material ID without reading other reports.
- Memory `time` uses `covers_from` when available and falls back to `created_at`. Use `covers_to` for the end of the event. The authorized recording detail query `getRecordingSegments` includes `original_text` when a correction history exists. `prepareRecording` and `prepareFeature` can return `missing_dependency:true` when the execution host lacks a required runtime. Recording upload remains independent.
- Show a combined chapter only after validating its comparison and the caller’s access to the contributing evidence. Matching summaries alone cannot establish a shared scene. The optional `sources` field contains visible recording sources only. Explicit source and recording queries keep separate evidence.
- Open or unfiltered todo queries without a project return voice suggestions to owners and personal management devices only. Each suggestion has an opaque `id`, `origin:"voice"`, `memory_id`, `segment_id`, `title`, `source`, `time`, `quote`, `speaker_label`, `speaker_confirmed`, `has_audio` and nullable `audio_id` and `start_seconds`. Suggestions are excluded from `items` and `count`.
- Confirmation defaults to a personal todo. Only `confirm` accepts a revised `title` and an explicit active `project_id`. Sharing copies only the approved title into the project todo, without a recording or material link. Ignoring only records the decision. On a stale or repeated review (409), refresh the list.
- The owner can explicitly select an active project and confirm a copy of one current voice summary. The console requires `X-MemoBaton-Admin: 1` and `X-MemoBaton-Instance-Id`. A changed project name, stale summary or pending refresh requires reloading (409). The owner may edit or replace the proposed text before confirmation. The trimmed text must be nonempty and meet the normal report limit. Canceling sends no write.
- Only the approved text enters a normal `paraphrase` project turn. The hub uses the expected summary for validation only. The hub attaches no scene identifier, source recording, transcript, speaker, event time or evidence link. Review the text itself for private details before confirming. Normal reporting identity, receipt time and project/source permissions apply. Identical text from the same reporter in the same project reuses the existing material. Later scene edits do not change it. Search works without a model and project organization can run separately. Sharing grants no additional access and creates no task.
- Correcting a scene body or transcript retires derived lists immediately (`details.inferences_invalidated`). Transcript changes mark the scene `needs_refresh` until regenerated or explicitly reviewed. Manual edits stay protected. Existing confirmed tasks retain their content and status. Personal todo lists flag affected tasks with `voice_review_required:true` until the owner or management device saves the reviewed title.
- Database-only backups are the API and CLI default. Use `{include_audio:true}` or `backup --include-audio` to embed all active recording WAVs in the SQLite snapshot. Creation fails if an active file is missing or inconsistent with its receipt. Check `includes_audio` in the manifest, verification and restore reports. Database-only snapshots cannot restore playback on their own. Restore to a new directory, then reauthorize. Protect snapshots as sensitive personal data. Model files and separate secret directories are excluded.

## 2. Error Envelope

Non-2xx JSON responses follow:

```json
{
  "code": "version_conflict",
  "error": "版本冲突，请先重新读取最新记录",
  "params": {},
  "retry": false
}
```

Common HTTP status codes & SDK helpers (`@memobaton/shared`):

| Status | Typical `code` | Helper | Meaning |
| --- | --- | --- | --- |
| `400` | `invalid_input`, `invalid_grant`, `consent_required`, `llm_not_configured` | `isConsentRequired`, `isLlmNotConfigured` | Validation error, missing cloud consent, or unconfigured LLM. |
| `401` | `token_required`, `session_required` | `isTokenRequired`, `isSessionRequired` | Missing/invalid/revoked Bearer token. |
| `403` | `forbidden`, `permission_denied`, `csrf_header_missing` | `isPermissionDenied` | Valid token, insufficient scope or missing `X-MemoBaton-Admin: 1`. |
| `404` / `405` / `501` | `not_found` | `isEndpointUnavailable` | Missing record or unavailable capability/endpoint. |
| `409` | `conflict`, `version_conflict`, `read_only_db` | `isVersionConflict` | Optimistic version mismatch, duplicate key, or read-only database. |
| `502` | `upstream_error` | `isUpstreamFailure` | Remote LLM/embedding/sync upstream failure. |

## 3. HTTP Endpoints

### 3.1 Projects & Progress

| Method & Path | Query / Body | Response | SDK Method |
| --- | --- | --- | --- |
| `GET /api/projects` | `?include_merged=` | `{ items: ProjectRecord[] }` | `listProjects` |
| `POST /api/projects` | `{ id, display_name, status?, manual_notes?, repo?, workspace_path?, device_id? }` | `ProjectRecord` | `createProject` |
| `GET /api/projects/{id}` | `?recent_limit=&agent=&session_id=` | `ProjectDetailResponse` (`project`, `scope_context`, `sessions`, `session_context`, `project_shared`, `progress`, `recent_turns`, `total_turns`, `older_user_inputs`, `history_sample`, `has_more_turns`, `turns_cursor`, `organized_summary`, `summary_status`, `unorganized_turns` (always integer `0+`), `handoff_mode`) | `getProject` |
| `GET /api/projects/{id}/sessions` | `?agent=&session_id=&since=&query=&limit=&cursor=` | `ProjectSessionsResponse` (`items` with `title`, `first_user_preview`, `latest_user_preview`, `turn_count`; `has_more`, `next_cursor`) | `getProjectSessions` |
| `PATCH /api/projects/{id}` | `{ display_name?, status?, manual_notes? }` | `ProjectRecord` | `updateProject` |
| `POST /api/projects/{id}/bindings` | `{ kind: "repo"\|"workspace"\|"alias", value, device_id?, manual? }` | `ProjectBinding` | `addProjectBinding` |
| `DELETE /api/projects/{id}/bindings/{binding_id}` | — | `{ ok, removed }` | `removeProjectBinding` |
| `POST /api/projects/resolve` | `{ project_id?, name?, repo?, workspace_path?, device_id? }` | `ProjectResolution` (`status: "matched"\|"ambiguous"\|"unmatched"`, `match_reason`, `project`, `candidates`) | `resolveProject` |
| `POST /api/projects/merge` | `{ source_project_id, target_project_id }` | `ProjectMergeReceipt` | `mergeProjects` |
| `POST /api/projects/merges/{id}/undo` | — | `ProjectMergeReceipt` | `undoProjectMerge` |
| `GET /api/projects/{id}/turns` | `?limit=&cursor=&order=&agent=&session_id=&since=&until=&q=&hybrid=` | `ProjectTurnsResponse` (`search_mode`, `project_id`, `items`, `turns`, `user_inputs`, `has_more`, `next_cursor`, `order`) | `getProjectTurns` |
| `POST /api/projects/{id}/organize` | `{ force_rebuild? }` | `ProjectOrganizeOutcome` (`status: "organized"\|"skipped_no_new_materials"\|"failed"`) | `organizeProject` |

Project authorization rules:
- Reading (`GET /api/projects`, `POST /api/projects/resolve`): requires `owner` or `memory:read`.
- Mutations (`POST/PATCH /api/projects`, bindings): require `owner` or (`memory:write` + `project:<id>`).
- Merge & undo: require `owner` or unrestricted (`allowed_sources: null`) `memory:write` on both `source_project_id` and `target_project_id`. Merge/undo invalidates stale `project_summaries` (preserving `manual_notes`) and updates `semantic_vectors.scope`.
- Organize (`POST /api/projects/{id}/organize`): requires `owner` or unrestricted (`allowed_sources: null`) `memory:read` + `memory:write` on `project:<id>`.

Project matching priority:
1. Exact `project_id`
2. Normalized Git repo fingerprint (`host/owner/repo`, default ports & `.git` stripped)
3. Same `device_id` normalized workspace path
4. Confirmed alias (without conflicting repo fingerprint)

Identical display names across conflicting repos are **never** merged or auto-matched.

`summary_status` on `GET /api/projects/{id}`:
- `"ready"`: all contributing sources are authorized and no covered material is deleted (`handoff_mode: "organized_and_raw"`).
- `"project_summary_only"`: returned at top-level when scoped to `agent`/`session_id`; the project-wide summary lives in `project_shared.organized_summary` so it is never mistaken for the active session's summary.
- `"restricted_fallback"`: summary references an unauthorized source or deleted material; `organized_summary` is `null` with zero leakage (`handoff_mode: "raw_only"`).
- `"not_organized"`: no summary has been generated yet (`organized_summary: null`, `handoff_mode: "raw_only"`; `unorganized_turns` still counts visible non-deleted raw turns).

### 3.2 Todos (Single Source of Truth with Project Progress)

| Method & Path | Query / Body | Response | SDK Method |
| --- | --- | --- | --- |
| `GET /api/todos` | `?project_id=&status=` | `{ count, items: TodoItem[], suggestions: TodoSuggestion[] }` | `listTodos` |
| `POST /api/todos/suggestions` | `{id, action:"confirm" or "ignore", project_id?, title?}` | `{ok, todo_id: string or null, project_id: string or null}` | `reviewTodoSuggestion` |
| `POST /api/todos` | `{ title, project_id?, due?, notes?, message_id?, material_id? }` | `{ ok, duplicate, todo }` | `createTodo` |
| `PATCH /api/todos/{id}` | `{ status?, title?, due?: string \| null, version, project_id?, notes?, message_id?, material_id? }` (`status` optional when another field is provided; `due: null` or `""` clears due date) | `{ ok, duplicate, todo }` | `updateTodo` |

Updates require the current `version` (optimistic concurrency). Retrying `create_todo` with the same `message_id` and payload is idempotent (`duplicate: true`).

### 3.3 Memories CRUD, Restore & Hybrid Search

| Method & Path | Query / Body | Response | SDK Method |
| --- | --- | --- | --- |
| `GET /api/memories` | `?limit=&offset=&cursor=&source=&kind=&device=&audio_id=&since=&until=&date=` | `MemoryListResponse` | `getMemories` |
| `GET /api/memories/search` | `?q=&hybrid=&limit=&offset=&source=&kind=&since=&until=` | `MemorySearchResponse` (includes `search_mode: "hybrid" \| "fts5" \| "like"`) | `searchMemories` |
| `GET /api/memories/{id}` | — | `{ memory, segments }` | `getMemory` |
| `GET /api/memories/{id}/voice-review` | Personal management pairing or owner, pending voice summary only | Current `{ version, text }` without edit history | `getVoiceReview` |
| `POST /api/memories/{id}/share` | Owner bearer, admin and matching instance headers, exactly `{ project_id, project_name, expected_summary, text, confirmed: true }` | `{ ok, project_id, material_id, duplicate }` | `shareScene` |
| `POST /api/memories/{id}/voice-review` | Only `{ version, text, reviewed_transcript: true }` plus admin header | `{ ok, version }`, 409 on stale or completed review | `reviewVoiceSummary` |
| `PATCH /api/memories/{id}` | `{ version, reason, text?, title?, my_todos?, their_commitments?, decisions?, next_steps?, reviewed_transcript? }` | Updated memory record | `updateMemory` |
| `DELETE /api/memories/{id}` | `{ reason? }` | `{ ok, deleted, id }` | `deleteMemory` |
| `POST /api/memories/{id}/restore` | — | `{ ok, restored, id }` | `restoreMemory` |
| `GET /api/memories/{id}/history` | — | Edit history object | `getMemoryHistory` |
| `POST /api/memories/{id}/revert` | `{ edit_id, version, confirm: true }` | Reverted memory record | `revertMemory` |

When `hybrid=true` and the `semantic` plugin is enabled and loaded, FTS5 hits and vector hits are merged via RRF (`search_mode: "hybrid"`). When disabled, low-power paused, or unconfigured, search falls back silently to FTS5/LIKE while keeping strict `ReadPolicy` source filtering.

### 3.4 Plugins, Low Power, Settings, Rules, Health, Audit, Listening, Devices & Voiceprint

| Method & Path | Query / Body | Response | SDK Method |
| --- | --- | --- | --- |
| `GET /api/core/status` | — | `CoreStatusResponse` with `instance_id`, `status.version`, `status.low_power`, and `advertised_urls` | `getCoreStatus` |
| `GET /api/admin/plugins` | — | `PluginsStatusResponseShape` | `getPlugins` |
| `POST /api/admin/plugins/{id}/enable` | `{ narrators?, ... }` | `PluginLifecycleActionResult` | `enablePlugin` (also enables required plugins from the Core manifest, returns their states in `plugins.components`) |
| `POST /api/admin/plugins/{id}/disable` | `{}` | `PluginLifecycleActionResult` | `disablePlugin` |
| `POST /api/admin/plugins/{id}/uninstall` | `{ dry_run }` | `PluginUninstallResult` (`paths?`, `removed_paths?`, `removed_bytes?`, `reclaimable_bytes`, `preserves`) | `uninstallPlugin` |
| `POST /api/admin/plugins/{id}/update` | `{ check_only?, channel?, version? }` | `PluginUpdateResult` | `updatePlugin` |
| `GET /api/admin/plugins/{id}/config` | — | `{ plugin_id, config, schema }` | `getPluginConfig` |
| `PUT /api/admin/plugins/{id}/config` | Non-secret JSON config object; `semantic` also accepts optional `api_key?: string` / `clear_api_key?: boolean` (routed exclusively to `.secrets/`, never SQLite `app_kv`) | `{ ok, plugin_id, config }` | `setPluginConfig` |
| `POST /api/admin/plugins/plan` | `{ power_preference?: "low_power"\|"balanced"\|"performance", allow_remote_fallback?: boolean, cloud_consent?: boolean, preferred_components?: string[], capability_id?: string }` | `{ selection, candidates }` | `planPlugins` / `planComponents` |
| `POST /api/core/low_power` | `{ low_power: boolean }` | `LowPowerStatus` | `setLowPower` |
| `POST /api/admin/semantic/reindex` | `{}` (requires `semantic` plugin enabled; returns `409`/`503` when disabled) | `IndexBatchReport` | `reindexSemantic` |
| `GET /api/admin/settings` | — | Settings JSON (includes `listening.paused` and `llm`: same snapshot object as `GET /api/admin/llm`) | `getSettings` |
| `POST /api/admin/llm/models` | `LlmConfigInput` (owner, admin header, model optional) | `{ models: string[] }` | `listLlmModels` |
| `GET /api/admin/llm` | — (owner auth) | `{ configured, enabled, state: "saved"\|"env"\|"disabled"\|"unset"\|"corrupt", provider, model, base_url, is_local, requires_consent, consent, has_api_key, used_by: string[], error: string \| null }` (never returns plaintext `api_key`; explicit `disabled` never falls back to `MEMOBATON_LLM_*` / `MEMOPHIN_LLM_*`) | `getLlmStatus` |
| `PUT /api/admin/settings` | Settings patch JSON | Updated settings JSON | `updateSettings` |
| `GET /api/admin/rules` | `?history=&limit=` | `{ rules: RulesBundle, update_configured: boolean, history?: RulesRevision[] }` | `getRules` |
| `POST /api/admin/rules/check` | `{ file: RuleEnvelope }`, `{ configured: {} }` `{ official: {} }` or `{ automatic: {} }` | verified `RuleEnvelope` or automatic `null`, no change | `checkRuleUpdate`, `checkOfficialRuleUpdate` |
| `PUT /api/admin/rules` | `{ expected_version, patch?, reset?, key?, reason?, package?, restore_package? }` | `RulesBundle` | `updateRules` |
| `GET /api/admin/health` | `?include_resolved=` | `{ alerts: HealthAlert[], checks }` | `getHealth` |
| `POST /api/admin/health/{id}/respond` | `{ version, action: "ack"\|"snooze", snooze_minutes? }` | `HealthAlert` | `respondHealth` |
| `GET /api/admin/audit` | `?limit=&offset=` | `{ items: AuditEntry[], limit, offset }` | `getAuditLog` |
| `POST /api/admin/hub-name` | `{ name }` (admin or owner) | `{ hub_name }` | `renameHub` |
| `GET /api/admin/guided-settings` | Owner | `GuidedSettings` | `getGuidedSettings` |
| `PUT /api/admin/guided-settings` | `GuidedSettings` (owner) | Saved `GuidedSettings` | `updateGuidedSettings` |
| `GET /api/admin/listening/sources` | Owner | `{ items: { name: string, label: string, local: boolean, paused: boolean }[] }` | `listIntakeSources` |
| `POST /api/admin/listening/sources` | `{ name, paused: boolean }` (owner) | `{ paused: boolean }` | `setIntakePaused` |
| `POST /api/admin/listening/pause` | `{ paused: boolean, reason? }` (owner) | `ListeningStatus` | `setListeningPaused` |
| `GET /api/admin/devices` | — | `{ items: DeviceRecord[] }` | `listDevices` |
| `POST /api/admin/devices` | `{ id?, name, kind, source_name? }` | `DeviceRecord` | `registerDevice` |
| `DELETE /api/admin/devices/{id}` | — | `{ ok, removed }` | `removeDevice` |
| `GET /api/admin/voiceprint` | — | `VoiceprintStatus` (`available`, `installed`, `loaded`, `provider`, `asset_bytes`, `profiles`, `pending_count`, `diarization_loaded`) | `getVoiceprintStatus` |
| `POST /api/admin/voiceprint/forget` | `{ id_or_label }` | `{ ok, removed }` | `forgetVoiceprint` |
| `GET /api/admin/voiceprint/pending` | `?include_resolved=` or `?sample_id=` | `{ items: PendingVoiceprint[] }` | `listPendingVoiceprints` |
| `POST /api/admin/voiceprint/pending/{id}` | `{ action: "confirm"\|"append"\|"reject", speaker_label?, replace_profile_id?, append_profile_id? }` | `PendingVoiceprint` | `resolvePendingVoiceprint` |

Hub name and recording intake

- The server trims the hub name and rejects empty names, control characters or more than 64 UTF-16 code units with 400 `invalid_hub_name`.
- Sources include active grants eligible to upload to their own source, including personal management phones, plus local capture when tokens are optional. Removed devices are excluded. Use `name` for writes and show it alongside duplicate labels. An unavailable name returns 404 `unknown_source`. A paired owner can list and pause sources on the hub. Ordinary recorder grants cannot.
- New hubs enable `capture_http` by default. Missing global and per-source pause flags mean intake is allowed for authorized sources. Web and mobile voice settings list eligible devices and only offer explicit recovery for existing pauses. Starting recording does not change grants, pause flags or plugin overrides.
- Each row reports its own pause flag. Global pause and source pause are independent. Resuming globally preserves individual pauses. With capture enabled, either pause returns 503 `recording_paused` on `GET /api/recordings/status` and ordinary `POST /api/recordings` for that source. The desktop queue retains the clip and retries with backoff on this 503 even when `retry` is false. Disabled capture returns `recording_disabled`.

#### Manual recording boundary

- On manual pause or stop, use the ordinary bound `POST /api/recordings` with `recording-flush: 1`, `recording-id`, `recorded-at-ms` and `X-MemoBaton-Instance-Id`. Missing instance for a flush returns 409. Send final PCM or an empty body at an exact boundary. The empty marker creates no audio. Normal authorization, target, time and intake checks apply. Preserve the ID, timestamp and body across retries. A 204 acknowledges intake, not processing completion. Retry an interrupted or 503 response with the original binding.
- The source and event ID identify one action. The cutoff is the tail receipt or the latest existing source audio for an empty marker. A new event clears failure markers only for queued recordings through that cutoff without segments. It never reconstructs successful silence, reprocesses existing text or resets another device. Remaining eligible jobs in this range get priority in recording order. When none remain, enabled automatic organization with an available model can drain that source before the normal quiet interval. Pauses and explicit opt-outs still apply.
- Background ASR selects one job at a time with a 120 s request budget. Failed jobs stay out of normal selection until retried. Cloud retranscription uses a 15 s connection timeout and 120 s request timeout. Android upload batches and [desktop replay](../rust/desktop/README.md) run independently.

Lifecycle results and defaults

- The plugin update route currently reports `check_implemented=false` and `updated=false`, even when `ok=true`. Do not report a successful version check or download. The uninstall route records state and reports zero reclaimable bytes. It does not delete the bundled executable.
- Plugin manifests describe capabilities. Verify the selected runtime, required resources, authorization and actual worker state separately.
- `insights` defaults to disabled (`default_enabled: false`).
- Speech recognition coordinates `transcription` and `voiceprint`. Speaker inference is a soft dependency. Core, memory and handoff require neither capture hardware nor a speech runtime.
- Voiceprint enrollment without a working provider returns a dependency error.
- `semantic` uses `UnconfiguredEmbeddingProvider` until configured; disabling or enabling `low_power` immediately unloads runtime resources.
- Rules (`project_organize`, `voice_summarize`, `mcp_guidance`) only affect prompts/guidance and never expand token permissions.

### Model discovery and automatic organization

On explicit request the selected backend sends a GET to the OpenAI-compatible models endpoint beside chat completions. Discovery sends no conversation and saves no configuration. It requires explicit consent for non-loopback addresses and reuses a stored key only for the same provider and canonical base URL. Redirects are blocked. If the service does not list models, allow manual entry.

A missing guided settings record defaults to `auto_organize: true`. A saved false value survives model configuration and feature preparation. Preparing `organize` reports readiness without changing the preference. Background organization requires a configured, authorized model.

Read the full guided settings before saving. PUT applies defaults to omitted visible fields, so omitting `item_wait_minutes` resets it to 5. The SDK deliberately omits `voice_silence_secs` on write. The server preserves this recording delay across saves and restarts (default 120 seconds). An explicit HTTP PUT value must be 10–3600 seconds.

### Organizer rule updates

All three rules endpoints use the existing owner policy. POST and PUT require the admin header and normal instance guards. A paired owner can manage rules. An ordinary admin, project agent or recorder cannot. When the owner opens a center with `update_configured`, POST `{"automatic":{}}` asynchronously. Each center shares one in-memory 24-hour cache across clients, including failures (HTTP 200 with JSON `null`). Restarts clear this cache. Both `{"official":{}}` and `{"configured":{}}` force a manual refresh (502 on failure). The default feed is the latest GitHub release asset `rules.json` from `gyf2026/MemoBaton-Rules`. An explicit server HTTPS feed takes precedence. Clients cannot choose the URL or verification key. The center sends no memory content or client credentials.

- The signed manifest doubles as the package. `RuleEnvelope` contains `payload` (exact JSON string), `sha256` (lowercase hex of UTF-8 payload bytes) and required `signature` (Ed25519 signature over those same bytes, hex). File previews and installation use the same pinned verification key. The envelope limit is 256,000 bytes.
- Compare the verified payload edition with `rules.package.edition`. Offer an update only for a greater edition. Only an explicit owner action sends the installation PUT. Discard previews on center changes.
- Optional `guidance` holds up to 128 trimmed nonblank text values of at most 16 KiB each. Keys match `^(mcp|skill|agent|organize)\.[a-zA-Z0-9_-]{1,96}\.(zh|en)$`. Consumers look up fixed template names with local fallback. This map cannot register tools, grant access or execute code.
- Parse the verified payload for preview. Schema 1 requires a positive u32 `edition` and seven nonblank, trimmed strings up to 16 KiB each. The strings are `project_organize`, `voice_summarize`, `profile`, `recent_focus`, `commitments`, `local_project` and `local_voice`. Extra fields are rejected. The latter two apply to loopback inference. Profile and recent focus guide the current project only. No rule writes profile records or changes manually tracked completion.
- `rules.package` holds active defaults. Top-level project and voice strings include user edits. `customized_keys` identifies overrides. `previous_edition` is nullable and `builtin_edition` identifies the embedded fallback. To install, pass the exact verified envelope as `package` with `expected_version: rules.version`. PUT verifies the envelope again and requires a newer edition. Use `restore_package: "previous"` or `"builtin"` to explicitly switch back. Neither changes user overrides or MCP guidance. A keyed `reset: true` restores that field from the active package.
- Send exactly one of patch, reset, package or restore_package. A stale configuration version returns 409. Read back before retrying. Invalid input, digest, signature, or format and failed downloads leave the current package untouched. The active configuration and revision history change in one transaction. New project requests and new voice units read the current rules. Chunks of one atomic voice unit share a snapshot. Updates never trigger historical reprocessing.

### Speech recognition

Use one switch on every client. Keep capture, automatic organization and enrollment independent. Fresh installs start without a speech worker. Enabling recognition does not open a microphone.

| Action | API | Shared SDK |
|---|---|---|
| Explicitly enable or resume preparation (admin) | `POST /api/admin/features/prepare` with `{"feature":"recording"}` | `setSpeechRecognition(true)` |
| Explicitly stop and release both runtimes (admin) | `POST /api/admin/plugins/transcription/disable` | `setSpeechRecognition(false)` |
| Prepare on first recording (paired recorder) | `POST /api/recordings/prepare` | `prepareRecording()` |
| Read a recording under the caller's existing visibility policy | `GET /api/segments?audio_id={id}&limit=…&offset=…` | `getRecordingSegments(id, {limit, offset})` |
| Review failures and retry locally (admin) | `GET /api/admin/transcription/failures`, `POST /api/admin/transcription/{audio_id}/retry` | `retryTranscription(audioId)` |
| Reprocess one recording (owner) | `POST /api/recordings/{id}/retranscribe` | `retranscribeRecording(id, input)` |

- First recording preparation or upload can trigger default recognition. Explicit disable persists across restart, reconnect and delayed uploads. Recording can continue. Upload-only credentials cannot change the explicit choice, submit model URLs or select an external service.
- The connected backend reuses local resources and queues missing recommended models. Preparation returns `transcription_enabled`, `voiceprint_enabled`, `asr_ready`, `voiceprint_ready` and `preparing`. Recorder responses include `recording_ready`. Admin responses add `jobs`, `ready` (both resources), and `next_step`. Poll plugin and job status. Use `speechRecognitionState(components, lowPower)` to distinguish enabled, paused and ready. Accepted jobs do not imply successful loading.
- With an audio filter, segments are ordered by recording time ascending before pagination. The response includes nullable `audio_started_at` for playback offsets on visible pages. Each has absolute UTC times, text, nullable `speaker_label` and `speaker_confirmed`. Automatic labels, including profile matches, are unconfirmed. Anonymous labels such as `说话人 1` are temporary display values. Never use them as person IDs. Local continuity is best effort for adjacent slices from the same source and model in the same worker (up to 60 seconds apart). Restart, reprocessing and model changes can renumber speakers.
- A speaker failure preserves usable text and the recording. The failure stage is `speaker`. Retry returns `queued`, not a completion result. Re-read segments after processing. Reprocessing protects manual edits and speaker decisions with HTTP 409. Empty replacement text cannot erase an existing transcript.
- Explicit reprocessing defaults to `{"provider":"local"}`. Cloud processing requires `provider:"cloud"`, per-request `cloud_consent:true`, and the selected `base_url` with optional `model`, `api_key` and `language`. No automatic cloud fallback or redirect. Complete remote speaker tracks are mapped to anonymous labels. Without tracks, mixed or ambiguous time ranges remain unassigned. The response includes `segments_count` and `speaker_failed`. Read persisted segments for attribution.

- The backend can prepare an independent local Pyannote segmentation model alongside ASR and speaker embeddings. A local override uses `MEMOBATON_SEGMENTATION_MODEL`. Recognition readiness does not guarantee neural segmentation. Check `GET /api/admin/voiceprint` for `diarization_loaded` (resident now). If unavailable, the backend can still use embedding-based speaker turns, then plain transcription. No implicit remote inference. The standalone Rust server runs the optional neural diarizer in a reusable local child process with piped PCM and numeric time spans. A failed or unavailable helper falls back locally. Embedded hosts without helper registration retain the embedding path.

### Recording corrections and scene memory

- Paired owners have the same history, editing, revert and sharing access as local owners. The dedicated voice-review routes still accept only the reviewed body and its confirmation metadata. Anonymous sessions cannot review or play voiceprint samples. Sample playback requires a verified owner. The external `update_memory` tool accepts only omitted or false `reviewed_transcript`. An assistant cannot confirm on behalf of the user.
- To review a protected scene, the owner reads the current memory history and corresponding transcript, then sends `PATCH /api/memories/{id}` with `{version, reason, text, reviewed_transcript:true}` using the version displayed during review. An unchanged manual body is valid. A successful review clears `needs_refresh` and `details.inferences_invalidated` without reinstating old deductions or clearing separate todo warnings. Ordinary edits and historical reverts cannot acknowledge a pending review. Each further transcript correction advances the version. On HTTP 409, reload and review again before saving.

- Owner or personal management device `PATCH /api/segments/{id}` (SDK `editSegment`) takes `{text, reason?, speaker_label?, expected?: {text, speaker_label?: string|null, speaker_confirmed: boolean}}`. Send the last displayed snapshot in `expected`. On 409 `segment_changed`, reload before editing. Omit the label to edit only text. An explicit speaker correction does not enroll a voiceprint. Read `text_corrected` and `speaker_confirmed` separately. New voice samples can trigger local rechecking of anonymous turns while recognition is enabled. Confirmed speakers are protected.
- `GET /api/memories?audio_id=<id>` (SDK `getMemories`) and text search scope scene results to visible evidence from that recording and source. Use `kind=segment` for raw turns. Scene details are serialized JSON. Depending on evidence they can include `segment_ids`, `participants`, `people`, `scene`, `conversation`, `times`, `topics`, `keywords`, `polished_transcript`, `decisions`, `my_todos`, `their_commitments` and `next`. Only readers with both admin and transcript access may also receive `transcript_corrections` and `speaker_inferences` in scene details. These are private suggestions tied to segment IDs. They do not edit transcripts, confirm identities or assign actions. A single speaker can make a commitment when explicitly classified as a commitment or conversation and supported by the speaker’s own lines. Display polished text separately from the original. Local line numbers are prompt references, not stable IDs.
- Initial drafts use one source, with time ranges, speakers and correction state. Batch limits control input size. The organizer decides semantic boundaries and can continue an eligible existing scene. Drafts use at most 12 segments and 6,000 characters per batch (4,000 for local providers), splitting long input. The default HTTP generation timeout is 45 seconds per request. A failed draft stops that source without advancing its watermark. With work remaining, failed automatic passes back off from 2 to 300 seconds.
- Comparison is separate. The model sees a whole chapter and one overlapping candidate group at a time, including original lines. Only an explicit `same` with the matching group and a validated combined result allows synthesis. A different scene, uncertainty, missing evidence, invalid output or a failed call leaves independent chapters. Never infer a match from time or summary equality. Preserve the original recordings, corrections and confirmed decisions.
- Use `GET /api/memories?kind=timeline&device=NAME` or `kind=voice_timeline` with the source identifier. On offset zero without source/audio filters, `devices` lists authorized identifiers for these timelines. Later pages may return null. Filter by participation after authorization and before pagination. A combined chapter can appear under each participating device. Reset offset when switching. Select original transcripts and playback by that device’s evidence only. Filtering grants no additional access.
- Owner `POST /api/admin/organize` (SDK `triggerOrganize`) accepts `{"memory_id":123}` for one synchronous linked scene or `{"rebuild_voice":true,"async":true}` to queue eligible historical scenes only. Scopes are mutually exclusive. HTTP 202 acknowledges work only. Re-read results. HTTP 409 can indicate unavailable processing, changed evidence, a manually edited or removed summary, or tracked commitments. Historical refresh keeps unrelated incremental work pending. Corrected evidence queues refresh. Automatic processing requires `auto_organize` and an authorized configured provider. Re-transcription preserves evidence links by time overlap and rejects unsafe reassignment across scenes.

### Device voice samples (desktop and mobile)

Use the **current paired backend** and its recording Bearer token (`transcript:write`, own source allowed, no project or desktop-console token). No admin header or owner grant is needed. The server derives source and client kind from the credential. Never put samples in the normal recording queue, retry them as recordings, send them across redirects, or switch destinations after capture.

- `GET /api/recordings/voice-sample` → 200 `{sample_text:string}` (SDK `getVoiceSampleText`). Available while paused.
- `POST /api/recordings/voice-sample` with `X-MemoBaton-Instance-Id` from the selected connection and `Content-Type: application/octet-stream`. Body is raw 16 kHz mono signed PCM16 little endian, **3–120 seconds** (96,000–3,840,000 bytes), no WAV header, multipart or speaker name. SDK `uploadVoiceSample(pcm, instanceId, signal?, recordingId?)`. 200 `{ok:true,pending_id:string,source:string,duration_ms:number}` means awaiting review only. Optional `recording-id` (24 lowercase hex characters) is echoed as `recording_id`. Retrying the same source, ID and PCM returns the same pending ID. Changed audio or an already resolved ID returns 409. Without an ID, do not retry ambiguous responses automatically.
- 400 invalid audio, 401 missing/invalid token, 403 insufficient permission or revoked device, 409 missing/mismatched instance or read-only, 413 too large, 503 capture disabled or paused, 507 insufficient storage. Upload needs no model and triggers no transcription, memory ingestion, organization or enrollment.
- Manual enrollment during global or source pause requires a recording credential with explicit `transcript:write` and owner or personal management privileges, or an owner-authorized upload with the admin header, owner Bearer token and `X-MemoBaton-Recorder: Bearer <recorder-token>`. The recorder supplies the source. Both paths still enforce capture enablement, instance and revocation checks. Ordinary recorder uploads remain subject to pause.
- Owners and personal management devices with `transcript:write` can call `GET /api/recordings/voice-sample/profiles` (SDK `getSampleProfiles`) for `{available, profiles: [{id, label}]}`. Use the upload receipt’s `pending_id` as `sample_id` in `GET /api/admin/voiceprint/pending?sample_id={id}`. Paired and local owners can review the full queue, confirm, append, reject or replace samples and play profile audio. Ordinary recording grants cannot manage the queue.
- Owner review. Device rows in `GET /api/admin/voiceprint/pending` include `source`, `device_kind`, `duration_ms` and null `segment_id`. `GET /api/admin/voiceprint/pending/{id}/audio` returns uncached WAV while pending (SDK `fetchPendingVoiceprintAudio`). The existing resolve POST accepts `reject` to delete audio or `confirm` with a nonempty `speaker_label` to enroll locally. To add a sample from another device, use `action:"append"` with `speaker_label` and matching `append_profile_id`. To replace only the primary sample, use `action:"confirm"` with matching `replace_profile_id`. Never send both IDs. 424 missing model or 409 conflict leaves an unresolved sample intact. Rejection removes audio. Confirmation transfers audio into the active profile. Both retain review metadata.
- Owner direct enrollment `POST /api/admin/voiceprint/enroll` takes `{label, wav_base64 | recording_id}` and bypasses the queue. Profiles expose `has_sample` and optional `source` and `device_kind`. Owner-only `GET /api/admin/voiceprint/profiles/{id}/audio` returns uncached WAV (SDK `fetchVoiceprintProfileAudio`). The `samples` list includes `{id,source?,device_kind?,created_at}`. Use the profile ID for primary playback or the additional sample ID (`vs_…`) for its own audio. Forgetting an additional ID removes just that sample. Forgetting the profile removes all its samples. Samples are stored separately from recordings. Segment review only labels a speaker.

- For an owner-selected clip, use `create_only:true` and `wav_base64`. Appending also requires the selected `append_profile_id` and matching label. Do not supply `recording_id` for this append. Exact PCM already in the profile returns 409 `duplicate_clip` on direct append. Pending review can settle a duplicate without another stored sample.
- Owner-only `POST /api/admin/voiceprint/history` (SDK `matchVoiceHistory`) requires the admin header and `{"confirm":true,"cursor":null}` to start. Check `history_available` and enrolled profiles first. A read-only, low-power or unavailable local engine blocks the pass. Each confirmed batch examines up to eight eligible anonymous turns with a two-second soft budget, skipping edited, confirmed and pending-review turns, and returns `{matched,next}`. Pass the returned `{revision,until}` as cursor until null. Sample changes invalidate the pass. Confirmed speakers remain protected. A cursor alone authorizes no work.

### 3.5 Connections, Tokens, OAuth, Agent Policy & Activity

| Method & Path | Query / Body | Response | SDK Method |
| --- | --- | --- | --- |
| `GET /api/admin/tokens` | — | `{ tokens: TokenRecord[], oauth_labels?: Record<token_id, { client_name, callback_host }> }` | `listTokens` |
| `POST /api/admin/tokens` | `{ name, scopes, client?, display_name?, sources? }` | `TokenCreateResult` | `createToken` |
| `POST /api/admin/tokens/revoke` | `{ name }` | `{ ok, name }` | `revokeToken` |
| `PATCH /api/admin/tokens/{id}` | `{ scopes?, allowed_sources?: string[] \| null, display_name? }` (`null` clears restrictions back to unrestricted; omit to keep current) | `{ token: TokenRecord }` | `updateToken` |
| `POST /api/admin/tokens/{id}/rotate` | — | `{ token: TokenRecord, new_token: string }` | `rotateToken` |
| `GET /api/admin/connections/options` | — | `ConnectionOptions` | `getConnectionOptions` |
| `POST /api/admin/connections/config` | `{ client, url?, transport? }` | `RenderedClientConfig` (never embeds plaintext tokens) | `renderConnectionConfig` |
| `GET /api/admin/oauth/consent/{handle}` | Same-issuer owner Bearer | `{ client_id, client_name, issuer, redirect_uri, expires_in, scopes, linked_grant? }` | Web consent preview |
| `POST /api/admin/oauth/consent/{handle}` | Same owner, exact issuer Origin, `X-MemoBaton-Admin: 1`, JSON `{ action: "approve" or "deny" }` | `{ redirect_uri }` (complete return URL) | Web consent decision |
| `POST /api/admin/oauth/clients` | `{ token_id, redirect_uri, issuer?, client_id? }` (owner, `404` when unavailable) | `{ client_id, approval_secret?, expires_in, issuer }` | `registerOAuthClient` |
| `GET /api/admin/oauth/clients` | — (`404` when OAuth is unavailable) | `{ clients: [{ client_id, token_id, redirect_uri, authorized, issuer }], window: "current_process", dynamic_registrations: "persistent", manual_registrations: "persistent" }` | `listOAuthClients` |
| `DELETE /api/admin/oauth/clients/{id}` | — (`404` when OAuth is unavailable) | `{ ok, revoked }` | `deleteOAuthClient` |
| `GET /api/admin/agents/access` | Owner | `{ enabled: boolean }` | `getAgentAccess` |
| `POST /api/admin/agents/access` | Owner, admin header, `{ enabled: boolean }` | `{ enabled: boolean }` | `setAgentAccess` |
| `GET /api/admin/agents/policy` | — | `AgentPolicy` | `getAgentPolicy` |
| `POST /api/admin/agents/policy` | `AgentPolicy` | `AgentPolicy` | `saveAgentPolicy` |
| `GET /api/admin/agents/activity` | — | Process-local activity summary | `getAgentActivity` |

Supported `client` values for `/api/admin/connections/config`: `codex`, `claude_desktop`, `claude_code`, `cursor`, `kiro`, `windsurf`, `openclaw`, `skill_http`. Generated snippets always reference `${MEMOBATON_TOKEN}` / `bearer_token_env_var = "MEMOBATON_TOKEN"`.

#### Center-wide Agent access

The switch uses the existing owner policy, admin write header and instance guard. The center persists `access.agents` in `app_kv`. An absent key means enabled. An invalid value disables access. Connection options include `agent_access` alongside the independent plugin settings. Clients must check both before offering setup. Changing this switch leaves plugin preferences, policy, rules, MCP instructions and grants intact.

- While disabled, the next request to MCP (including stdio), Skill HTTP, OAuth discovery, registration, authorization, consent, exchange or refresh returns 403 with `agent_access_disabled`. The same applies to connection configuration and POST token creation. The owner can still inspect, edit and revoke grants and list or delete OAuth clients, including when MCP is separately disabled.
- On shared routes such as context, projects, memories, recordings and todos, an Agent bearer fails verification (401), including an Agent with `admin`. The server uses the stored issuance channel. Owner credentials, local and API pairing, redeemed mobile, recorder and sync links, and legacy CLI or unmarked recording-only grants retain their existing permissions. Shared endpoints cannot tell which program holds an owner or device credential. Keep these credentials private.
- Re-enabling access resumes only valid grants. Existing category and source restrictions, revocation, expiry and per-protocol settings still apply. An OAuth registration survives restart under the existing rules. Process-local OAuth sessions still require fresh authorization after restart.

#### MCP OAuth clients

- Connection options expose `oauth_issuers: string[]` and `oauth` (nonempty list). Both MCP HTTP and effective token enforcement are required. The first issuer is the default for registration. A loopback listener contributes its HTTP origin first. Other eligible origins are explicitly advertised non-loopback HTTPS service roots, without a path prefix. Select the exact returned issuer for remote registration.
- The TLS proxy must serve that origin over HTTPS only and preserve its canonical Host including any non-default port. Protect the upstream HTTP connection. Forwarded headers cannot select an issuer. Advertising a URL does not provision TLS or check reachability.
- An unauthenticated `POST /mcp` challenges with `/.well-known/oauth-protected-resource/mcp`. Its resource is `{issuer}/mcp`. Read `/.well-known/oauth-authorization-server` for endpoints. Only advertised HTTPS issuers publish `registration_endpoint`. The dynamic flow needs the updated Web console hosted on the same origin at `/oauth-consent` (including direct navigation to that path). The Memo Core host serves its SPA entry when configured with `--web-dir`. A separate proxy serving Web must route this path to the same app and prevent framing. Existing cross-origin API restrictions remain in force. Static Bearer remains available for clients supporting that header.

**Dynamic registration and browser consent**

1. The client sends JSON to `POST /oauth/register` with 1–32 exact `redirect_uris` (each at most 2048 bytes, canonical HTTPS or loopback HTTP without credentials, query or fragment). Optional fields include `client_name` (unverified, 80 characters), `response_types` (code only), `grant_types` (authorization_code with optional refresh_token, both by default), `scope` (empty or mcp) and `token_endpoint_auth_method` (none or default client_secret_basic). The 201 response contains registration metadata and the client ID. Basic clients receive their generated client secret once. Registration creates no identity or grant. A separate process-wide pool holds up to 64 unapproved registrations for 600 seconds from creation, purged on use. At most 16 new registrations per rolling minute, 429 on either limit, 32 KiB JSON limit.
2. `GET /oauth/authorize` requires `client_id`, exact `redirect_uri`, `response_type=code`, nonempty `state`, `resource={issuer}/mcp`, `code_challenge_method=S256` and `code_challenge`. Optional scope is empty or mcp. Each consent handle binds to one immutable request. A denied request consumes only the handle. The client can start a fresh PKCE request while its registration remains valid. The 303 opens `{issuer}/oauth-consent#{handle}`. This opaque fragment selects the request and grants no access. Preserve it through normal Web login to this origin only. Never include owner credentials in any URL.
3. The Web app previews the request using the owner endpoint above, displays the actual callback and permissions, then submits an explicit decision. The server checks the same owner, issuer, live request and unchanged scopes. Denial creates no identity and returns the callback with `error=access_denied`. Approval creates a dedicated non-admin identity. New clients default to project and task read/write access. The owner can adjust category permissions before approval. Project access covers current and future projects within the permitted sources. Transcript text requires explicit `transcript:read` and never includes audio. Reauthorization updates the same dynamic identity and preserves `allowed_sources` (null for all sources, [] for none). Changes to permissions or sources since preview invalidate approval. Its random static credential is discarded. No existing identity is selected by client name. The Web app navigates to the server-returned URL, which carries `state`, `iss` and either the error or a single-use code. The handle is consumed on either decision.
4. Basic clients use HTTP Basic with the issued ID and secret on both code and refresh exchanges. Public clients send `client_id` in the form. No refresh credential is issued when the client registered only authorization_code. Dynamic registrations persist only after approval. Manual and approved dynamic registrations share a limit of 128 per hub. The hub stores the issuer, registered callbacks, client metadata, dedicated identity ID and a hash for Basic authentication. Authorization codes, consent handles and access and refresh credentials expire on restart. The same client ID may start a fresh PKCE flow and must obtain explicit consent again. A new approval replaces that registration's prior grant using its original identity. Denial preserves the previous grant. Different registrations never share an identity by name or callback.
5. Deleting a dynamic client revokes its dedicated identity, including after restart. Revoking an identity deletes all of its registrations and invalidates pending approvals, authorization codes and active grants. Dedicated identities cannot issue static keys via rotation or be bound manually. Removing a manual registration leaves its underlying shared identity intact. Older process-only registrations lack durable metadata and cannot be recovered from identity names.

**Manual registration and shared token endpoint**

- For manual public clients (token endpoint authentication method `none`, empty scope), register an existing non-admin identity and one exact canonical HTTPS or loopback HTTP redirect URI without credentials, query or fragment. Manual registration inherits the selected identity’s scopes and source limits, including explicit `transcript:read`. OAuth rejects identities with `owner`, `admin`, `device:management`, `all_projects`, `recording:upload`, `audio:upload` or any other `transcript:*` scope, including mixed grants. This applies to registration, code reissue, consent, token exchange and ongoing use. Give the client only its ID and MCP URL. The owner-created registration persists immediately with its original identity, scopes and source restrictions. Each approval request lasts up to 600 seconds. `GET /oauth/authorize` requires `client_id`, `redirect_uri`, `response_type=code`, `state`, `resource`, `code_challenge_method=S256` and `code_challenge`. With a hosted Web console, the owner reviews and approves or denies the request through the same issuer-bound browser flow as dynamic clients, including on loopback HTTP. The preview identifies the bound principal in `client_name` and `linked_grant: { token_id, allowed_sources }`. Approval reuses that identity and checks its original scopes and sources. A fresh approval can replace an active grant. Denial leaves the grant intact.
- Manual registration defaults to browser consent when the server hosts Web. A console hosted by the issuer’s reverse proxy can request `POST /api/admin/oauth/clients?web_consent=true`. Without Web, or with `web_consent=false`, the registration response includes `approval_secret`. The owner enters it once on the same-origin form. The code expires after 600 seconds or on restart. To reissue it, repeat the owner POST with `web_consent=false`, adding the original `client_id` and keeping the issuer, token ID and callback unchanged. This replaces any outstanding code for the form and pending consent handle. Only a new approval replaces an active grant. Approval returns a 303 to the registered URI with `code`, `state` and `iss`.
- Form POST to `/oauth/token` with the registered authentication method and either `grant_type=authorization_code`, `code` (60 seconds), `redirect_uri`, `code_verifier` or `grant_type=refresh_token`, `refresh_token`. Optional `resource` must match. Access lasts up to 900 seconds with rotating refresh credentials within 24 hours. Grants are process-local and bound to the selected issuer and identity. Deleting a client, revoking its identity or removing its effective HTTPS issuer via the advertised URL API retires access. OAuth access is MCP-only and confers no admin or Skill access.

### 3.6 Backups

| Method & Path | Query / Body | Response | SDK Method |
| --- | --- | --- | --- |
| `GET /api/admin/backups` | — | `{ items: BackupManifest[] }` | `listBackups` |
| `POST /api/admin/backups/create` | `{include_audio?: boolean}` | `BackupManifest` (`secrets_included: false`) | `createBackup` |
| `POST /api/admin/backups/verify` | `{ filename?, path? }` (bounded to `backup_dir`) | `BackupVerification` | `verifyBackup` |

## 4. MCP, Skill & `/api/context/*` Parity

All three transports dispatch through the same permission-checked domain layer:
- **MCP HTTP**: `POST /mcp` (`tools/list`, `tools/call`, resources `memobaton://policy/zh`, `memobaton://policy/en`, `memobaton://instructions/zh`, `memobaton://instructions/en`).
- **Skill HTTP**: `GET /api/skill/tools`, `POST /api/skill/tools/{tool_name}`, `POST /api/skill/call`.
- **Direct SDK Context**: `POST /api/context/{operation}` via `client.context(operation, args)` (independent of individual protocol plugins, subject to center-wide Agent access for Agent credentials).

Supported `ContextOperation` names:
- Handoff & reporting: `get_handoff`, `report`, `query_facts`, `get_evidence`, `recall`, `list_changes`, `list_agent_conversations`, `list_project_history`, `resolve_entity`, `link_evidence`, `list_linked_evidence`, `confirm_fact`, `update_fact`, `delete_fact`, `rename_project`, `merge_projects`
- Todos & commitments: `list_todos`, `create_todo`, `update_todo`, `list_commitments`, `set_commitment_done`
- Memories & transcripts: `search_memories`, `search_transcript`, `get_transcripts`, `get_conversation`, `list_sources`, `memory_history`, `update_memory`, `revert_memory`, `delete_memory`, `restore_memory`
- Status, settings & organizer: `get_my_permissions`, `get_status`, `get_settings`, `set_general`, `get_organize_status`, `organize_now`, `get_organization_rules`, `save_organization_rules`, `plan_components`, `ack_sync_status`
- Ops, transcription & devices: `get_health`, `respond_health`, `get_admin_log`, `list_failed_materials`, `retry_material`, `list_devices`, `remove_device`, `pause_listening`, `forget_voiceprint`
- Connections & OAuth: `get_connection_options`, `list_connections`, `list_agent_grants`, `update_connection`, `rotate_connection`, `revoke_connection`, `list_oauth_clients`, `delete_oauth_client`

## 5. Turn Reporting Workflow

Reporting guidance is returned only when `report` is authorized. A successful MCP permission read establishes the current policy version for that principal and transport session. Other successful policy-aware calls without a supplied version may return `_memobaton_update` on first use, after cache eviction or after a policy change. A nonempty `known_policy_version` takes precedence and receives the update only on mismatch. Dialogue `session_id` does not identify the transport session.

With the built-in edition 3 guidance and `sync_on_turn` enabled, report milestones such as new requirements, explicit corrections, key decisions, verified progress and handoffs, or report when requested. Under D6, routine reporting only requires the user's message and the agent's public reply. Agents do **not** need to write handoff summaries, `items`, or `topic_key`.

- `turn.user` and optional `turn.reply` each support up to `100000` Unicode characters.
- Exclude reasoning, thinking blocks, secrets, file contents, and credential-bearing URLs.
- Use stable `session_id` and `message_id` for idempotent retries.
- `occurred_at` should reflect the true event time; fallback uses `received_at` (`time_source: "received_at_fallback"`). Late backfills with older `occurred_at` never displace newer turns. Recent pages compare UTC microseconds. Equal times, including millisecond receipt timestamps, use local insertion order (newest insertion first for descending pages). This tie-breaker does not establish real-world event order. The cursor remains a material ID.
- Filtering `recall` or `/api/projects/{id}/turns` by `agent` matches the server-bound token identity (`agent:<id>` / `tokens.name`), never client-supplied descriptions.

Minimal pure-turn report:

```json
POST /api/context/report
{
  "project_id": "album",
  "session_id": "codex-2026-12-24",
  "message_id": "turn-001",
  "occurred_at": "2026-12-24T12:00:00Z",
  "turn": {
    "user": "先只在本地保存，不要上传云端。",
    "reply": "好的，我将保持仅本地存储，不会配置云端上传。",
    "source": "original"
  }
}
```
(`turn.source` accepts `"original"` or `"paraphrase"` and is optional — omitted values default to `"original"` on the Memo Core backend.)

Resume with raw turns + unified progress + any authorized organized summary:

```json
POST /api/context/get_handoff
{
  "project_id": "album",
  "recent_limit": 20
}
```

For project grants with only memory and commitment read/write scopes, MCP and HTTP Skill discovery advertise up to eight authorized tools: `get_my_permissions`, `get_handoff`, `report`, `recall`, `get_evidence`, `list_todos`, `create_todo` and `update_todo`. Explicit calls still require their existing authorization. First-party `/api/context/get_my_permissions` retains the full authorized list for view visibility.

For explicit project grants, MCP initialization advertises the handoff entry using the authorized tool description from `tools/list`. Check `get_my_permissions.allowed_tools` before calling it. On a clear project match in `get_my_permissions.projects`, call `get_handoff` directly if allowed. Both this tool and `GET /api/projects/{id}` return `total_turns`, `recent_turns`, `older_user_inputs` and `history_sample` after project, source, session and deletion filters. Only explicit user corrections change conflicting conditions. Preserve other requirements.

- Outside the recent page, `older_user_inputs` samples up to the first five visible turns in ascending effective time and insertion order, skipping blank user inputs. Older stores without `effective_ts_us` return no opening excerpts. There is no ranking by content, length or session. Each excerpt includes provenance, `material_id`, `user_offset: 0`, the first 512 Unicode characters of user input and up to the first 256 of the reply. `truncated` flags shortening of either field. Use `get_evidence` for the full turn.
- `history_sample.incomplete` flags omitted turns or truncated excerpts. The sample does not identify corrections. Check the original context for changes, including numeric revisions outside the sample.
- Stop searching once the evidence supports the task. Reuse the target ID and version from `progress.open_todos`. For a relevant gap, prefer `get_evidence` or targeted `recall`. If paging is needed, start with `recall(mode="recent", order="desc", cursor=turns_cursor)` using the same project and source/session filters. Use `next_cursor` only while the gap remains and the cursor is non-null. For `mode="dialogue"` explicitly set `order="desc"` to page backward.

When authorized, use `report` or the shared SDK's `reportProjectTurn` as soon as verifiable public results or progress are available. Check `ok` and `material_id` before claiming persistence. An identical retry can return `duplicate: true`. For authorized formal tasks, pass that material ID to `create_todo` or `update_todo` and verify the returned task ID and version. Check `progress.open_todos`, `progress.done_todos` and linked evidence after restart.

Or pull recent dialogue newest-first with cursor pagination:

```json
POST /api/context/recall
{
  "project_id": "album",
  "mode": "recent",
  "order": "desc",
  "cursor": "<turns_cursor from get_handoff>",
  "recent_turns": 10
}
```

Historical records never grant execution authority; verify the workspace before acting.

## 6. Shared TypeScript SDK (`@memobaton/shared`) Usage

```ts
import {
  FetchRequestAdapter,
  MemoBatonClient,
  MemoryCredentialStore,
  StaleTargetResponseError,
  TargetScopedCache,
} from "@memobaton/shared";

const credentials = new MemoryCredentialStore({ local: process.env.MEMOBATON_TOKEN ?? "" });
const cache = new TargetScopedCache<string, unknown>();

const client = new MemoBatonClient({
  target: {
    id: "local",
    mode: "local",
    runtime: "rust",
    baseUrl: "http://127.0.0.1:18781",
    label: "Local Memo",
    credentialRef: "local",
    status: "online",
  },
  requestAdapter: new FetchRequestAdapter({ baseUrl: "http://127.0.0.1:18781" }),
  credentialStore: credentials,
  cache,
});

// Parallel-safe reads: switching targets aborts in-flight requests and throws StaleTargetResponseError
try {
  const [detail, health, backups] = await Promise.all([
    client.getProject("album", { recent_limit: 20 }),
    client.getHealth({ include_resolved: false }),
    client.listBackups(),
  ]);
  console.log(detail.summary_status, health.alerts.length, backups.items.length);
} catch (err) {
  if (err instanceof StaleTargetResponseError) {
    // Target or credential changed while request was in flight; discard safely.
    return;
  }
  throw err;
}

// Hybrid search with silent FTS5/LIKE fallback
const hits = await client.searchMemories("local only", { hybrid: true, limit: 10 });
console.log(hits.search_mode, hits.items);
```

Switching targets (`client.switchTarget(nextTarget)`) or rotating/changing credentials on the same target (`client.invalidateSession()`) advances the session epoch, aborts all in-flight requests, and isolates cached entries by `(targetId, principalKey)`.

## 7. CLI Commands (`memobaton-server`)

```sh
# Start isolated loopback server with token auth (no `serve` subcommand)
memobaton-server --data-dir /path/to/isolated-data --port 18781 --require-token

# Print client connection templates (never reads or embeds MEMOBATON_TOKEN)
memobaton-server connect --url http://127.0.0.1:18781/mcp
memobaton-server connect --url http://127.0.0.1:18781/mcp --client codex --transport http

# Run local stdio MCP bridge (reads MEMOBATON_TOKEN from host environment)
MEMOBATON_TOKEN=... memobaton-server stdio --url http://127.0.0.1:18781/mcp

# Create consistent SQLite backup (excludes .secrets/ and .sync_secrets/)
memobaton-server backup --out /path/to/backups

# Restore snapshot into a fresh, non-existent directory (never overwrites)
memobaton-server restore --from /path/to/backups/memobaton-backup-xxx.sqlite3 --to /path/to/restored-dir

# Run local health & integrity diagnostics
memobaton-server doctor
memobaton-server doctor --json
```
