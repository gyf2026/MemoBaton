# Changes and verification / 版本与验证

See [recording behavior](docs/RECORDING.md) ([中文](docs/RECORDING.zh-CN.md)), [API](docs/RUST_API_CONTRACT.md) and [build steps](docs/BUILD.zh-CN.md).

## v1.1.0

- Join existing memory centers with a one-time invitation, sync memories and manage Agent access across centers. Standalone and remote-only use remain available.
- Browse recordings across devices, play back audio from its source and delegate transcription to another device. Pending recordings resume when the transcription component returns.
- Organize continuous recordings by topic and scene. New material can extend a chapter, start a chapter or do both while retaining unchanged decisions and tasks.
- Reuse saved model credentials when editing or testing an endpoint. Organization retries malformed responses and temporary failures, with an optional backup endpoint.

## v1.0.0

- **One-Click Release Updates (`1.0.0`)**: Added Ed25519-signed `update-manifest.json` verification, independent desktop/mobile web bundle updates with zero-restart rollback, macOS/Windows desktop one-click upgrades (including Windows `runtime-reuse` delta packages), Android signed APK in-app cover installs, and recording-safe deferred installation.
- **Desktop App (macOS / Windows)**: Added foreground GUI panel (`panel.html`) with system tray residency, live remote hub reachability probing (`online` / `offline` / `unauthorized`), and in-panel one-time pairing link entry.
- **Auth & Automatic MCP Policy Delivery**: Unified 4-category permissions (`project` / `commitments` / `activity` / `profile`), automatic policy & sync-guidance delivery on MCP `initialize` and stateless calls, optional `known_policy_version` on `ack_sync_status`, and concise redaction-first reporting guidance.
- **Projects & Conversations**: Non-LLM project auto-matching/registration via `repo`, `workspace_path`, and `project_name`; `session_title` persisted on `agent_materials`; expandable project/non-project groups; permanent owner-only Agent session deletion with long-press multi-select.
- **Voice, People & Timeline**: Unified voiceprint & people editing with fuzzy matching, people context fed into smart organization, matched person tags (including self `我` / `Me`) on Voice, Timeline, Today, and detail titles, cross-month continuous timeline without race truncation, mobile bottom clearance, and multi-device voice icon fix.
- **Device Onboarding**: 3-button entry (`Client` / `Recorder` / `Browser access`) reusing one-time `#pair=` links with `Mobile browser link` (`/mobile/#pair=`) and `Desktop browser link` (`/#pair=`) tabs.
- **Open-Source Readiness**: Fixed `TokenSyncPolicy` type export and strict frontend typechecks (`web` & `mobile`), sanitized personal names and tailnet identifiers in unit test fixtures, updated `README.md` / `README.zh-CN.md` / `rust/desktop/README.md`, and added `CONTRIBUTING.md` and `SECURITY.md`.
- **Distribution**: Both server installers include desktop and mobile Web assets. The Android tsnet bridge is rebuilt with trimmed paths.

## Verification / 验证范围

Run the [source checks](CONTRIBUTING.md) for the revision you plan to use. Desktop capture, Android background recording and external connectivity require checks on the target device.

请按[构建指南](docs/BUILD.zh-CN.md)复核所用版本。桌面录音、Android 后台任务和外网连接需在目标设备上另行验证。
