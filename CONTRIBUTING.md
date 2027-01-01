# Contributing to MemoBaton

Thank you for helping improve MemoBaton!

## Repository Layout

- `rust/` — Memo Core (`memobaton-core`) and HTTP/MCP/Skill server (`memobaton-server`).
- `rust/desktop/` — Independent Cargo workspace for the macOS and Windows desktop companion (`memobaton-desktop`).
- `frontend/shared/` — Shared TypeScript SDK (`@memobaton/shared`) and UI components.
- `frontend/web/` — Official Desktop Web console.
- `frontend/mobile/` — Official Mobile Web UI (used in browsers and Android WebView).
- `android/` — Pure Rust Android host (`rustOnly`).
- `skills/` — Portable Agent Skills for MCP and HTTP integrations.

## Development Rules

- **Use isolated instances**: Always test against a temporary/empty `--data-dir` and an unused loopback port (default `8766`; avoid `8765`).
- **Protect secrets and personal data**: Never commit bearer tokens, `.secrets/`, `.env` files, SQLite databases, WAV recordings, build artifacts (`.apk`, `.zip`), real personal names, or private tailnet hostnames.
- **Keep bilingual docs accurate**: When changing user-facing behavior or API contracts, update `README.md`, `README.zh-CN.md`, and `docs/RUST_API_CONTRACT.md` as appropriate, documenting only implemented and verified behavior.

## Verification Commands

Run the checks relevant to your change:

```bash
# Shared SDK, Web, and Mobile
npm --prefix frontend/web ci
npm --prefix frontend/mobile ci
npm --prefix frontend/shared test
npm --prefix frontend/shared run typecheck
npm --prefix frontend/web run typecheck && npm --prefix frontend/web test && npm --prefix frontend/web run build
npm --prefix frontend/mobile run typecheck && npm --prefix frontend/mobile test && npm --prefix frontend/mobile run build

# Memo Core & Server
cargo test --locked --manifest-path rust/Cargo.toml

# Native Desktop Host
cargo test --locked --manifest-path rust/desktop/Cargo.toml

# Android rustOnly JVM tests
python3 android/scripts/check_package.py android/app/libs/memophin-tsnet.aar
(cd android && ./gradlew :app:testDebugUnitTest :app:testIsolatedUnitTest)
```

## Third-party notices

When a dependency changes, compare both Cargo lockfiles, npm runtime packages, Gradle release dependencies and the Go modules from `go version -m` on the extracted `libgojni.so` with [THIRD_PARTY.txt](THIRD_PARTY.txt). Retain upstream notices for each runtime version. Recheck the packaged archives after rebuilding.

## Pull Requests

- Keep changes focused and reuse existing shared modules where possible.
- Include the verification commands you ran and their outcomes in your PR description.
- Clearly note any platform paths that could not be tested locally (e.g. Windows WASAPI hardware or real device scheduling).
