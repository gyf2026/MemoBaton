# MemoBaton Memo Core (memobaton-server) + desktop and mobile Web
# Multi-stage Docker image.
#
# Build from the REPOSITORY ROOT (context MUST be `.`):
#   docker build -f rust/Dockerfile -t memobaton-server:rust .
#
# Initialize an owner token BEFORE starting on 0.0.0.0 (fail-closed guard):
#   docker run --rm -v memobaton-rust-data:/data memobaton-server:rust \
#     memobaton-server --data-dir /data pair-local --json
#
# Run server with bundled official Web UI (loopback-only by default):
#   docker run -d --name memobaton-rust \
#     -p 127.0.0.1:8766:8766 \
#     -v memobaton-rust-data:/data \
#     memobaton-server:rust
#
# Backup & restore (isolated, never overwrites existing data):
#   docker run --rm -v memobaton-rust-data:/data -v "$(pwd)/backups:/backups" \
#     memobaton-server:rust memobaton-server --data-dir /data backup --out /backups
#
#   docker run --rm -v memobaton-rust-restored:/restored -v "$(pwd)/backups:/backups:ro" \
#     memobaton-server:rust memobaton-server restore --from /backups/<file>.sqlite3 --to /restored/data
#
# Compatibility notes:
#   - Legacy MEMOPHIN_* environment variables remain supported as fallbacks
#     when the corresponding MEMOBATON_* variable is unset.
#   - Existing memophin.sqlite3 databases inside /data are opened in place
#     without destructive migration or renaming.
#   - reqwest uses rustls-tls and rusqlite uses bundled SQLite, so no OpenSSL
#     or system libsqlite3 dev packages are required in the runtime stage.

FROM node:22-bookworm-slim AS web-builder

WORKDIR /web

# Copy shared SDK and official Web package manifests first for layer caching.
COPY frontend/shared ./frontend/shared
COPY frontend/web/package.json frontend/web/package-lock.json ./frontend/web/

WORKDIR /web/frontend/web
RUN npm ci --no-audit --no-fund

COPY frontend/web/index.html frontend/web/tsconfig.json frontend/web/vite.config.ts ./
COPY frontend/web/src ./src
COPY frontend/web/public ./public
RUN npm run build

WORKDIR /web/frontend/mobile
COPY frontend/mobile/package.json frontend/mobile/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY frontend/mobile/index.html frontend/mobile/tsconfig.json frontend/mobile/vite.config.ts ./
COPY frontend/mobile/src ./src
COPY frontend/mobile/public ./public
RUN npm run build

FROM debian:bookworm-slim AS inference-runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl bzip2
COPY rust/scripts/stage-linux-runtime.sh /tmp/stage-linux-runtime.sh
RUN bash /tmp/stage-linux-runtime.sh /runtime

# Bump builder tag to rust:1-bookworm (Cargo.lock icu_*@2.4.0 requires rustc >= 1.88).
FROM rust:1-bookworm AS rust-builder

WORKDIR /src

# Copy Rust workspace manifests and source
COPY rust/Cargo.toml rust/Cargo.lock ./
COPY rust/crates ./crates

# Build and strip release binary (locked to Cargo.lock for reproducibility)
RUN cargo build --release --locked --bin memobaton-server \
    && strip target/release/memobaton-server

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libstdc++6 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 1000 memobaton \
    && useradd --uid 1000 --gid 1000 --home-dir /data --shell /usr/sbin/nologin --create-home memobaton \
    && mkdir -p /data /usr/local/share/memobaton/web-dist \
    && chown -R memobaton:memobaton /data

COPY LICENSE NOTICE THIRD_PARTY.txt /usr/local/share/memobaton/
COPY --from=rust-builder /src/target/release/memobaton-server /usr/local/bin/memobaton-server
COPY --from=web-builder /web/frontend/web/dist /usr/local/share/memobaton/web-dist

COPY --from=web-builder /web/frontend/mobile/dist /usr/local/share/memobaton/mobile-dist
COPY --from=inference-runtime /runtime/ /usr/local/bin/
RUN test -s /usr/local/share/memobaton/web-dist/index.html \
    && test -s /usr/local/share/memobaton/mobile-dist/index.html \
    && ldd /usr/local/bin/libsherpa-onnx-c-api.so > /tmp/mb-deps \
    && ! grep 'not found' /tmp/mb-deps && rm /tmp/mb-deps

ENV MEMOBATON_DATA_DIR=/data \
    MEMOBATON_WEB_DIR=/usr/local/share/memobaton/web-dist \
    MEMOBATON_MOBILE_DIR=/usr/local/share/memobaton/mobile-dist \
    MEMOBATON_SHERPA_LIB_DIR=/usr/local/bin \
    MEMOBATON_SERVER_HOST=0.0.0.0 \
    MEMOBATON_SERVER_PORT=8766 \
    MEMOBATON_REQUIRE_TOKEN=true \
    MEMOBATON_IN_CONTAINER=1

VOLUME ["/data"]
WORKDIR /data
USER memobaton

EXPOSE 8766

STOPSIGNAL SIGTERM

# Anonymous /api/status returns 401 when MEMOBATON_REQUIRE_TOKEN=true (200 otherwise);
# use bash /dev/tcp so debian:bookworm-slim needs no curl/wget package.
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["bash", "-c", "exec 3<>/dev/tcp/127.0.0.1/${MEMOBATON_SERVER_PORT:-${MEMOPHIN_SERVER_PORT:-8766}} && printf 'GET /api/status HTTP/1.0\\r\\nHost: 127.0.0.1\\r\\n\\r\\n' >&3 && head -n1 <&3 | grep -Eq 'HTTP/1\\.[01] (200|401)'"]

CMD ["memobaton-server"]
