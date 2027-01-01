# Security Policy

## Reporting a Vulnerability

Please **do not** open a public issue for security vulnerabilities.

Use the private **Report a vulnerability** option in the repository Security tab when available. Otherwise request a private contact channel without posting sensitive details. Include:

- A clear description of the vulnerability and affected component (`memobaton-server`, `memobaton-desktop`, `frontend/web`, `frontend/mobile`, or `android/`).
- Minimal reproduction steps using an isolated test instance.
- Impact assessment (e.g. auth bypass, disclosure outside the granted categories or sources, CSRF, secret exposure).

## Security Model

MemoBaton is designed to be self-hosted and fail-closed by default:

- **Loopback default & explicit auth**: The server listens on `127.0.0.1` by default and enforces `--require-token` for non-loopback bindings and token-gated instances.
- **Scoped access & isolation**: Tokens are scoped across four categories (`project`, `commitments`, `activity`, `profile`) with optional server-enforced source filters. Project read access covers all projects and non-project Agent turns within the allowed sources. Project IDs select context and do not provide isolation.
- **CSRF & instance guards**: Admin mutations require `X-MemoBaton-Admin: 1`; recording uploads and sensitive operations verify `X-MemoBaton-Instance-Id` so offline queues never misdeliver clips to a different hub.
- **One-time pairing links**: `#pair=` links are single-use, time-limited, and never store or log plaintext secrets after redemption. Management/browser pairing links grant full owner access and must not be forwarded.
- **Credential storage**: Desktop hosts store tokens in OS Keychain (macOS) or Windows Credential Manager; bootstrap credentials created with `--init` are written to restrictive `.secrets/` files rather than stdout or logs.
- **Safe backups**: `memobaton-server backup` excludes `.secrets/` and credentials; `restore` refuses to overwrite existing directories.
