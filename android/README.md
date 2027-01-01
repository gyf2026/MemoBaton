# MemoBaton Android (`rustOnly`)

Turn an ARM64 Android phone into a **standalone MemoBaton hub**, or pair it as a **remote client and background recorder** with offline queuing. The APK bundles both the [mobile UI](../frontend/mobile) and the full [desktop Web UI](../frontend/web), backed by the native Rust `memobaton-server` and [shared SDK](../frontend/shared).

Download the APK from [GitHub Releases](https://github.com/gyf2026/MemoBaton/releases/latest) or build from source below.

## UI vs. Backend

The WebView always loads the bundled mobile interface. When connected to a remote hub, permissions, microphone capture, offline queues, and lifecycle remain handled by the Android host. The embedded Rust server serves desktop Web at `/` (`--web-dir`) and mobile Web at `/mobile/` (`--mobile-dir`), listening only on phone loopback by default.

[nativeBridge.ts](../frontend/mobile/src/bridge/nativeBridge.ts) falls back to same-origin HTTP when opened in a regular mobile browser without the native bridge.

## Connecting from other devices

Select your local phone hub, then open **More → Network Management** (「更多 → 网络管理」). External access is off by default and resets if you switch to a remote hub or recreate the host service. Changing listeners or hostnames briefly restarts the local server.

- **LAN (trusted Wi-Fi only):** Binds all IPv4 interfaces on port `8766` (`18766` for isolated builds) over plaintext HTTP. Only displays validated private Wi-Fi addresses and turns off automatically if the private address changes. Disable before leaving trusted Wi-Fi.
- **Tailscale / Funnel (built-in `tsnet`):** Sign in to join your private tailnet. Public **Funnel** starts only after explicit confirmation. The URL appears once TLS is provisioned and accepted by the local server.
- **Custom public HTTPS:** Enter an existing reverse proxy or tunnel URL pointing to this hub (no Tailscale login required). Saving publishes the address only; it does not create a tunnel. Use **Remove** beside the address to replace a typo.

Open the displayed address from another device (desktop UI at `/` or mobile at `/mobile/`) and complete one-time pairing before verifying reads/writes. Local host checks cannot verify router isolation, tailnet ACLs, or public reachability.

## Package contents (`rustOnly`)

Configured in [app/build.gradle](app/build.gradle):

- `assets/mobile` — Mobile frontend build (`frontend/mobile/dist`)
- `assets/web` — Desktop Web build (`frontend/web/dist`), extracted to `filesDir/memobaton-rust-core/web` on startup (version & SHA-256 stamped)
- `lib/arm64-v8a/libmemobaton_rust_server.so` — ARM64 Rust Memo Core server (zero glibc / `libgcc` / `libstdc++` dependencies)
- Sherpa ONNX, ONNX Runtime, and `tsnet` native bridge libraries

`rustOnly` excludes optional `assets/models` weights and contains **zero Chaquopy / Python runtime**. Bundling native libraries does not mean a model is downloaded, mic permission is granted, or transcription has run.

## Pairing & deep links

- Local bootstrapping runs `pair-local`, keeping `loopback_url` separate from `advertised_urls` and failing closed when unpaired.
- Supports `memobaton://pair` `ACTION_VIEW` deep links (`singleTop`, legacy `memophin://pair` accepted): validates scheme/host/origin, refuses sending credentials to non-active hubs, and redacts `#pair=`, `pair=`, `token=`, `code=`, `secret=`, and `lk_*` in logs.
- Queued recording clips remain pinned to their original hub instance and identity even after switching targets.

## Offline queue & voice samples

- **[RecordingQueue.java](app/src/main/java/org/memobaton/android/RecordingQueue.java):** Rolling offline queue up to 12 hours (bounded by free disk space).
- **[RecordingRetryJob.java](app/src/main/java/org/memobaton/android/RecordingRetryJob.java):** Resolves each clip’s original target, instance ID, and credential fingerprint — even after switching back to local mode. Shared budget across hubs: 8 clips / 20s soft limit per run, requesting a follow-up batch after ≥5s when progress is made and items remain. Retries network/`408`/`429`/`5xx` with exponential backoff starting at 30s; pauses auth/credential failures without busy-looping. Manual pause/stop sends a tail clip or empty boundary marker using the same idempotent ID.
- **Voice sample capture:** 16 kHz mono PCM16, 3–120s. Unsubmitted samples stay in host memory and clear on close or target switch. Uploads go to `/api/recordings/voice-sample` with instance and credential verification, then await confirmation in the console.

See [docs/RECORDING.md](../docs/RECORDING.md) ([中文](../docs/RECORDING.zh-CN.md)) for transcription, organization, and segment replay.

## Isolated network diagnostics

Only debuggable `isolated` builds expose `tsnet_startup` via:

```sh
adb shell dumpsys activity service org.memobaton.android.isolated/org.memobaton.android.MemoBatonHostService tsnet
```

Reading this never starts Go or a tunnel and cannot prove external reachability. Release builds omit this endpoint.

## Build & unit tests

See [docs/BUILD.zh-CN.md](../docs/BUILD.zh-CN.md) for full clean-build prerequisites (JDK 17/21, Android SDK Platform 36, NDK `27.2.12479018`, Rust `aarch64-linux-android`, and frontend build tools).

```sh
# From repository root
bash android/scripts/build_android_apk.sh --flavor rustOnly --build-type debug
# Options: --flavor <rustOnly> --build-type <debug|isolated|release> --skip-frontend --skip-rust

# Side-by-side isolated test APK (org.memobaton.android.isolated, port 18766, memobaton-isolated://pair)
bash android/scripts/build_android_apk.sh --build-type isolated

# JVM unit tests
cd android
./gradlew :app:testDebugUnitTest :app:testIsolatedUnitTest
```

Outputs are written to `android/app/build/outputs/memobaton-rustOnly-<build-type>.apk`. Sign release APKs externally with `apksigner` (or via CI signing secrets).
