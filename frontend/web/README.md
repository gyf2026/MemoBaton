# MemoBaton Desktop Web (`frontend/web`)

Official desktop Web console built with React, TypeScript, and [`@memobaton/shared`](../shared). Production builds talk to the same-origin Memo Core `/api` and output static assets to `frontend/web/dist`.

Built separately from [mobile Web](../mobile) while sharing the same SDK. For mobile runtime and WebView details, see [android/README.md](../../android/README.md). For voice and timeline behavior, see [docs/RECORDING.md](../../docs/RECORDING.md) ([中文](../../docs/RECORDING.zh-CN.md)) and [docs/remote-snapshots.md](../../docs/remote-snapshots.md).

## Local development

Start one or more isolated Memo Core instances on explicit loopback ports (avoid `8765`), then launch the dev server from this directory:

```sh
npm ci
MEMOBATON_WEB_PORTS=19441,19442 npm run dev
```

Open [http://127.0.0.1:19431/](http://127.0.0.1:19431/). The Vite proxy only allows the explicitly listed loopback ports and rejects `8765`. Tokens, drafts, and check results stay scoped to the active connection.

## Verification

```sh
npm run typecheck
npm test
npm run build
(cd ../../rust && cargo build -p memobaton-server)
npm run test:integration
```

Integration tests use Google Chrome (override with `CHROME_BIN`) against three isolated temporary Memo Core instances on loopback ports. External model authorizations and remote probes are intercepted; loopback model settings exercise real server endpoints.
