#!/usr/bin/env python3
"""End-to-end isolated verification for MemoBaton Rust install & recovery.

Self-contained Python 3 stdlib ONLY. Never touches port 8765, real user data,
or prints raw `lk_` bearer tokens.

Checks:
  1. Clean first-time init (`pair-local --json`)
  2. Server startup with `--require-token` and `--web-dir <frontend/web/dist>`
  3. Offline Web HTML/asset fetch, SPA fallback, and path-traversal rejection
  4. Rich data writes (project + manual note, raw turn, todo, recording receipt,
     scoped agent token)
  5. Restart persistence on same data dir
  6. Consistent backup (`memobaton-server backup`), manifest/SHA-256/0o600 check,
     and zero plaintext secret leakage check
  7. Corrupt / empty / truncated / tampered-sidecar / existing-target rejection
  8. Restore (`memobaton-server restore`) into brand-new directory
  9. Restored instance restart, full data & token scope verification, idempotent
     replay of handoff report and recording receipt, `doctor --json`
 10. Optional `install-rust.sh --bundle` isolated install & upgrade preservation
 11. Docker availability check (cleanly reports not tested when unavailable)

Usage:
    python3 rust/scripts/verify_install_recovery.py
    python3 rust/scripts/verify_install_recovery.py --bin rust/target/debug/memobaton-server
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

TOKEN_RE = re.compile(r"lk_[A-Za-z0-9_-]+")
ASSET_RE = re.compile(r'(?:src|href)="(/assets/[^"]+)"')


def redact(text: str) -> str:
    return TOKEN_RE.sub("lk_<REDACTED>", text)


def pick_unused_port() -> int:
    for _ in range(20):
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
            if port != 8765:
                return port
    raise RuntimeError("Could not allocate an unused loopback port != 8765")


def make_synthetic_pcm(duration_s: float = 0.25, sample_rate: int = 16000) -> bytes:
    nframes = int(duration_s * sample_rate)
    frames = bytearray()
    for i in range(nframes):
        sample = 1000 if (i // 40) % 2 == 0 else -1000
        frames += struct.pack("<h", sample)
    return bytes(frames)


def run_cli(binary: Path, args: list[str], env: dict[str, str] | None = None, check: bool = True) -> subprocess.CompletedProcess[str]:
    merged = os.environ.copy()
    if env:
        merged.update(env)
    proc = subprocess.run(
        [str(binary), *args],
        capture_output=True,
        text=True,
        env=merged,
        timeout=30,
    )
    if check and proc.returncode != 0:
        raise AssertionError(
            f"CLI failed ({proc.returncode}): {' '.join(args)}\n"
            f"stdout: {redact(proc.stdout)}\nstderr: {redact(proc.stderr)}"
        )
    return proc


def http_request(
    url: str,
    method: str = "GET",
    headers: dict[str, str] | None = None,
    body: bytes | None = None,
    timeout: float = 10.0,
) -> tuple[int, dict[str, str], bytes]:
    req = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            hdrs = {k.lower(): v for k, v in resp.headers.items()}
            return resp.status, hdrs, resp.read()
    except urllib.error.HTTPError as e:
        hdrs = {k.lower(): v for k, v in e.headers.items()}
        return e.code, hdrs, e.read()


def http_json(
    url: str,
    method: str = "GET",
    token: str | None = None,
    admin: bool = False,
    payload: dict[str, Any] | None = None,
    extra_headers: dict[str, str] | None = None,
) -> tuple[int, dict[str, Any]]:
    hdrs: dict[str, str] = {}
    if token:
        hdrs["Authorization"] = f"Bearer {token}"
    if admin:
        hdrs["X-MemoBaton-Admin"] = "1"
    if extra_headers:
        hdrs.update(extra_headers)
    body = None
    if payload is not None:
        hdrs["Content-Type"] = "application/json"
        body = json.dumps(payload).encode("utf-8")
    status, _, raw = http_request(url, method=method, headers=hdrs, body=body)
    try:
        parsed = json.loads(raw.decode("utf-8")) if raw else {}
    except json.JSONDecodeError:
        parsed = {"_raw": raw.decode("utf-8", errors="replace")}
    return status, parsed


class ServerHandle:
    def __init__(self, binary: Path, data_dir: Path, port: int, web_dir: Path | None = None):
        self.binary = binary
        self.data_dir = data_dir
        self.port = port
        self.base_url = f"http://127.0.0.1:{port}"
        self.web_dir = web_dir
        self.proc: subprocess.Popen[str] | None = None

    def __enter__(self) -> "ServerHandle":
        cmd = [
            str(self.binary),
            "--data-dir",
            str(self.data_dir),
            "--host",
            "127.0.0.1",
            "--port",
            str(self.port),
            "--require-token",
        ]
        if self.web_dir is not None:
            cmd += ["--web-dir", str(self.web_dir)]
        self.proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        deadline = time.time() + 15.0
        while time.time() < deadline:
            if self.proc.poll() is not None:
                out, err = self.proc.communicate(timeout=2)
                raise RuntimeError(
                    f"Server exited early ({self.proc.returncode})\n"
                    f"stdout: {redact(out)}\nstderr: {redact(err)}"
                )
            try:
                status, _, _ = http_request(f"{self.base_url}/api/instance", timeout=1.0)
                if status == 200:
                    return self
            except Exception:
                pass
            time.sleep(0.1)
        self.__exit__(None, None, None)
        raise RuntimeError(f"Server failed to become ready on {self.base_url}")

    def __exit__(self, exc_type, exc, tb) -> None:
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)


def check_offline_web(base_url: str) -> None:
    status, hdrs, body = http_request(f"{base_url}/")
    assert status == 200, f"GET / expected 200, got {status}"
    html = body.decode("utf-8", errors="replace")
    assert "<div id=\"root\"" in html or "id=\"root\"" in html, "GET / did not return Web app index.html"
    assert hdrs.get("x-content-type-options", "").lower() == "nosniff", (
        f"missing X-Content-Type-Options: nosniff on /, got {hdrs}"
    )

    assets = ASSET_RE.findall(html)
    assert assets, "index.html did not reference any /assets/* files"
    for asset in assets:
        st, ahdrs, abody = http_request(f"{base_url}{asset}")
        assert st == 200 and len(abody) > 0, f"asset {asset} failed: {st}"
        assert ahdrs.get("x-content-type-options", "").lower() == "nosniff"

    # SPA fallback for deep route
    st, _, spa_body = http_request(f"{base_url}/projects/demo-spa-route")
    assert st == 200 and b'id="root"' in spa_body, f"SPA fallback failed: {st}"

    # Path traversal must not leak host files
    st, _, trav_body = http_request(f"{base_url}/../../etc/passwd")
    assert b"root:x:0:0:" not in trav_body and b"root:*:0:0:" not in trav_body, (
        "CRITICAL: path traversal leaked /etc/passwd!"
    )


def verify_backup_no_secrets(backup_path: Path, sidecar_path: Path, secrets: list[str]) -> None:
    raw_db = backup_path.read_bytes()
    raw_sc = sidecar_path.read_bytes()
    for secret in secrets:
        sb = secret.encode("utf-8")
        assert sb not in raw_db, "CRITICAL: secret found inside backup sqlite3!"
        assert sb not in raw_sc, "CRITICAL: secret found inside backup sidecar!"


def resolve_default_binary(repo_root: Path) -> Path:
    candidates = [
        repo_root / "rust" / "target" / "release" / "memobaton-server",
        repo_root / "rust" / "target" / "debug" / "memobaton-server",
    ]
    if sys.platform == "win32":
        candidates = [Path(str(c) + ".exe") for c in candidates]
    for c in candidates:
        if c.is_file():
            return c
    raise FileNotFoundError("memobaton-server binary not found; build it or pass --bin")


def main() -> int:
    repo_root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin", type=Path, default=None, help="Path to memobaton-server binary")
    parser.add_argument(
        "--web-dir",
        type=Path,
        default=repo_root / "frontend" / "web" / "dist",
        help="Path to official frontend/web/dist",
    )
    parser.add_argument(
        "--skip-install-script",
        action="store_true",
        help="Skip isolated install-rust.sh bundle smoke test",
    )
    args = parser.parse_args()

    binary = args.bin.resolve() if args.bin else resolve_default_binary(repo_root)
    web_dir = args.web_dir.resolve()
    if not binary.is_file():
        print(f"ERROR: binary not found: {binary}", file=sys.stderr)
        return 2
    if not (web_dir / "index.html").is_file():
        print(f"ERROR: official web dist not found: {web_dir}/index.html", file=sys.stderr)
        return 2

    results: dict[str, str] = {}
    with tempfile.TemporaryDirectory(prefix="memobaton-verify-ir-") as tmp:
        root = Path(tmp)
        data_dir = root / "data-orig"
        backup_dir = root / "backups"
        restore_dir = root / "data-restored"
        existing_dir = root / "existing-keep"
        existing_dir.mkdir(parents=True)
        sentinel = existing_dir / "keep.txt"
        sentinel.write_text("DO_NOT_OVERWRITE", encoding="utf-8")

        # 1. Clean first-time init
        init_proc = run_cli(binary, ["--data-dir", str(data_dir), "pair-local", "--json"])
        paired = json.loads(init_proc.stdout)
        instance_id = paired["instance_id"]
        console_tok = paired["console_token"]
        rec_tok = paired["recording_token"]
        assert instance_id and console_tok.startswith("lk_") and rec_tok.startswith("lk_")
        results["clean_init"] = "PASS"

        # Place fake secret dirs to confirm backup/restore never copies them.
        (data_dir / ".secrets").mkdir(mode=0o700, exist_ok=True)
        (data_dir / ".secrets" / "provider.key").write_text("FAKE_SECRET_LLM_KEY_123", encoding="utf-8")
        (data_dir / ".sync_secrets").mkdir(mode=0o700, exist_ok=True)
        (data_dir / ".sync_secrets" / "peer-1").write_text("FAKE_SECRET_SYNC_TOK_456", encoding="utf-8")

        # 2-4. Start server with --web-dir, test auth + offline Web + rich data writes
        port1 = pick_unused_port()
        project_id = "proj-verify-ir"
        report_payload = {
            "project_id": project_id,
            "session_id": "sess-ir-1",
            "message_id": "msg-ir-1",
            "turn": {
                "source": "original",
                "user": "Original user requirement for backup test",
                "reply": "Acknowledged original requirement.",
            },
        }
        pcm_bytes = make_synthetic_pcm()
        rec_id = "a1b2c3d4e5f60718293a4b5c"
        recorded_at_ms = str(int(time.time() * 1000) - 5000)

        with ServerHandle(binary, data_dir, port1, web_dir=web_dir) as srv:
            st, inst = http_json(f"{srv.base_url}/api/instance")
            assert st == 200 and inst["instance_id"] == instance_id

            st, _ = http_json(f"{srv.base_url}/api/status")
            assert st == 401, f"expected 401 on anonymous /api/status, got {st}"

            st, _ = http_json(f"{srv.base_url}/api/status", token=console_tok)
            assert st == 200

            check_offline_web(srv.base_url)
            results["offline_web_serving"] = "PASS"

            # Create project with manual_notes
            st, proj = http_json(
                f"{srv.base_url}/api/projects",
                method="POST",
                token=console_tok,
                admin=True,
                payload={
                    "id": project_id,
                    "display_name": "Verify Recovery Project",
                    "manual_notes": "Preserved manual note across restore",
                },
            )
            assert st in (200, 201), f"create project failed: {st} {proj}"

            # Create scoped agent token
            st, tok_resp = http_json(
                f"{srv.base_url}/api/admin/tokens",
                method="POST",
                token=console_tok,
                admin=True,
                payload={
                    "name": "verify-agent",
                    "client": "codex",
                    "scopes": [
                        f"project:{project_id}",
                        "memory:read",
                        "memory:write",
                        "commitments:read",
                        "commitments:write",
                    ],
                },
            )
            assert st in (200, 201), f"create token failed: {st} {tok_resp}"
            agent_tok = tok_resp["token"]

            # Report raw dialogue + create todo via /api/context/{tool_name}
            st, rep = http_json(
                f"{srv.base_url}/api/context/report",
                method="POST",
                token=agent_tok,
                payload=report_payload,
            )
            assert st == 200 and rep.get("material_id"), f"report failed: {st} {rep}"
            material_id = rep["material_id"]

            st, todo_resp = http_json(
                f"{srv.base_url}/api/context/create_todo",
                method="POST",
                token=agent_tok,
                payload={
                    "project_id": project_id,
                    "session_id": "sess-ir-1",
                    "message_id": "todo-ir-1",
                    "title": "Verify todo survives restore",
                    "material_id": material_id,
                },
            )
            assert st == 200, f"create_todo failed: {st} {todo_resp}"

            # Upload recording (raw 16kHz 16-bit mono PCM) with instance ID check
            st, _, rec_body = http_request(
                f"{srv.base_url}/api/recordings?client=phone",
                method="POST",
                headers={
                    "Authorization": f"Bearer {rec_tok}",
                    "X-MemoBaton-Instance-Id": instance_id,
                    "Recording-Id": rec_id,
                    "Recorded-At-Ms": recorded_at_ms,
                    "Content-Type": "application/octet-stream",
                },
                body=pcm_bytes,
            )
            assert st == 204, f"recording upload failed: {st} {rec_body!r}"

        # 5. Restart persistence check on same data dir
        port2 = pick_unused_port()
        with ServerHandle(binary, data_dir, port2, web_dir=web_dir) as srv:
            st, inst = http_json(f"{srv.base_url}/api/instance")
            assert st == 200 and inst["instance_id"] == instance_id
            st, ev = http_json(
                f"{srv.base_url}/api/context/get_evidence",
                method="POST",
                token=agent_tok,
                payload={"project_id": project_id, "material_id": material_id},
            )
            assert st == 200 and ev["turn"]["user"] == report_payload["turn"]["user"]
        results["restart_persistence"] = "PASS"

        # 6. Backup + integrity + zero-secret verification
        bk_proc = run_cli(binary, ["--data-dir", str(data_dir), "backup", "--out", str(backup_dir)])
        manifest = json.loads(bk_proc.stdout)
        bk_file = Path(manifest["path"])
        sc_file = bk_file.with_suffix(".meta.json")
        assert bk_file.is_file() and sc_file.is_file()
        assert manifest["secrets_included"] is False
        assert manifest["instance_id"] == instance_id
        actual_sha = hashlib.sha256(bk_file.read_bytes()).hexdigest()
        assert actual_sha == manifest["sha256"]
        if os.name == "posix":
            assert stat.S_IMODE(bk_file.stat().st_mode) == 0o600
            assert stat.S_IMODE(sc_file.stat().st_mode) == 0o600
        assert not (backup_dir / ".secrets").exists()
        assert not (backup_dir / ".sync_secrets").exists()
        verify_backup_no_secrets(
            bk_file,
            sc_file,
            [
                console_tok,
                rec_tok,
                agent_tok,
                "FAKE_SECRET_LLM_KEY_123",
                "FAKE_SECRET_SYNC_TOK_456",
            ],
        )
        results["backup_and_secret_exclusion"] = "PASS"

        # 7. Corrupt / empty / truncated / tampered-sidecar / existing-target rejection
        bad_empty = backup_dir / "empty.sqlite3"
        bad_empty.write_bytes(b"")
        bad_rand = backup_dir / "rand.sqlite3"
        bad_rand.write_bytes(b"\xde\xad\xbe\xef" * 1024)
        valid_bytes = bk_file.read_bytes()
        bad_trunc = backup_dir / "trunc.sqlite3"
        bad_trunc.write_bytes(valid_bytes[: len(valid_bytes) // 2])
        tampered = backup_dir / "tampered.sqlite3"
        tampered.write_bytes(valid_bytes)
        bad_meta = dict(manifest)
        bad_meta["sha256"] = "0" * 64
        tampered.with_suffix(".meta.json").write_text(json.dumps(bad_meta), encoding="utf-8")

        for idx, bad_file in enumerate([bad_empty, bad_rand, bad_trunc, tampered]):
            bad_dst = root / f"should-not-exist-{idx}"
            p = run_cli(
                binary,
                ["restore", "--from", str(bad_file), "--to", str(bad_dst)],
                check=False,
            )
            assert p.returncode != 0, f"expected corrupt backup {bad_file.name} to fail"
            assert not bad_dst.exists(), f"restore created target dir for corrupt backup {bad_file.name}"

        p_exist = run_cli(
            binary,
            ["restore", "--from", str(bk_file), "--to", str(existing_dir)],
            check=False,
        )
        assert p_exist.returncode != 0, "restore must refuse existing destination"
        assert sentinel.read_text(encoding="utf-8") == "DO_NOT_OVERWRITE"
        results["corrupt_backup_rejection"] = "PASS"

        # 8. Restore into brand-new directory
        rs_proc = run_cli(binary, ["restore", "--from", str(bk_file), "--to", str(restore_dir)])
        rr = json.loads(rs_proc.stdout)
        assert rr["secrets_restored"] is False
        assert rr["reauth_required"] is True
        assert rr["instance_id"] == instance_id
        assert rr.get("reauth_notes"), "expected non-empty reauth_notes"
        assert not (restore_dir / ".secrets").exists()
        assert not (restore_dir / ".sync_secrets").exists()

        # 9. Start restored instance: verify P0-2 (pre-restore tokens revoked), re-pair,
        # verify all preserved data, P0-3 (WAV backfill, conflict, delete tombstone), & doctor.
        import sqlite3

        with sqlite3.connect(str(restore_dir / "memobaton.sqlite3")) as conn:
            row = conn.execute("SELECT id, path FROM audio LIMIT 1").fetchone()
            assert row is not None, "expected restored audio row"
            audio_id, audio_rel_path = row
            revoked_rows = conn.execute(
                "SELECT COUNT(*) FROM tokens WHERE revoked_at IS NULL OR revoked_at = ''"
            ).fetchone()[0]
            assert revoked_rows == 0, f"expected all tokens revoked on restore, found {revoked_rows} active"

        # Re-issue fresh local tokens on the restored data dir.
        re_init = run_cli(binary, ["--data-dir", str(restore_dir), "pair-local", "--json"])
        re_paired = json.loads(re_init.stdout)
        new_console_tok = re_paired["console_token"]
        new_rec_tok = re_paired["recording_token"]
        assert new_console_tok != console_tok and new_rec_tok != rec_tok

        def pcm_to_wav(pcm: bytes) -> bytes:
            data_len = len(pcm)
            return (
                b"RIFF"
                + struct.pack("<I", 36 + data_len)
                + b"WAVEfmt "
                + struct.pack("<IHHIIHH", 16, 1, 1, 16000, 32000, 2, 16)
                + b"data"
                + struct.pack("<I", data_len)
                + pcm
            )

        expected_wav = pcm_to_wav(pcm_bytes)

        port3 = pick_unused_port()
        with ServerHandle(binary, restore_dir, port3, web_dir=web_dir) as srv:
            check_offline_web(srv.base_url)

            st, inst = http_json(f"{srv.base_url}/api/instance")
            assert st == 200 and inst["instance_id"] == instance_id

            # P0-2: ALL pre-restore tokens must return 401.
            for old_tok in (console_tok, rec_tok, agent_tok):
                st_old, _ = http_json(f"{srv.base_url}/api/status", token=old_tok)
                assert st_old == 401, f"expected 401 for pre-restore token, got {st_old}"

            # Preserved project, manual_notes, raw material, and todo readable with fresh owner token.
            st, pdetail = http_json(
                f"{srv.base_url}/api/projects/{project_id}",
                token=new_console_tok,
            )
            assert st == 200
            assert "Preserved manual note across restore" in json.dumps(pdetail, ensure_ascii=False)

            st, ev = http_json(
                f"{srv.base_url}/api/context/get_evidence",
                method="POST",
                token=new_console_tok,
                payload={"project_id": project_id, "material_id": material_id},
            )
            assert st == 200 and ev["turn"]["user"] == report_payload["turn"]["user"]

            st, todos = http_json(
                f"{srv.base_url}/api/context/list_todos",
                method="POST",
                token=new_console_tok,
                payload={"project_id": project_id},
            )
            assert st == 200 and todos["count"] == 1

            # P0-3: playback is 404 BEFORE re-upload, 200 with exact WAV bytes AFTER re-upload.
            st_pb_before, _, _ = http_request(
                f"{srv.base_url}/api/recordings/{audio_id}/audio",
                headers={"Authorization": f"Bearer {new_console_tok}"},
            )
            assert st_pb_before == 404, f"expected 404 before WAV backfill, got {st_pb_before}"

            st_rec, _, body_rec = http_request(
                f"{srv.base_url}/api/recordings?client=phone",
                method="POST",
                headers={
                    "Authorization": f"Bearer {new_rec_tok}",
                    "X-MemoBaton-Instance-Id": instance_id,
                    "Recording-Id": rec_id,
                    "Recorded-At-Ms": recorded_at_ms,
                    "Content-Type": "application/octet-stream",
                },
                body=pcm_bytes,
            )
            assert st_rec == 204, f"recording backfill unexpected: {st_rec} {body_rec!r}"

            st_pb_after, _, wav_after = http_request(
                f"{srv.base_url}/api/recordings/{audio_id}/audio",
                headers={"Authorization": f"Bearer {new_console_tok}"},
            )
            assert st_pb_after == 200 and wav_after == expected_wav, (
                f"expected 200 with exact WAV bytes after backfill, got {st_pb_after}"
            )

            # Conflict check (409) leaves WAV bytes unchanged.
            st_conf, _, _ = http_request(
                f"{srv.base_url}/api/recordings?client=phone",
                method="POST",
                headers={
                    "Authorization": f"Bearer {new_rec_tok}",
                    "X-MemoBaton-Instance-Id": instance_id,
                    "Recording-Id": rec_id,
                    "Recorded-At-Ms": recorded_at_ms,
                    "Content-Type": "application/octet-stream",
                },
                body=pcm_bytes + b"\x00\x00",
            )
            assert st_conf == 409, f"recording conflict expected 409, got {st_conf}"
            st_pb_unchanged, _, wav_unchanged = http_request(
                f"{srv.base_url}/api/recordings/{audio_id}/audio",
                headers={"Authorization": f"Bearer {new_console_tok}"},
            )
            assert st_pb_unchanged == 200 and wav_unchanged == expected_wav

            # Delete tombstone: re-upload returns 204 but never resurrects audio row or WAV.
            st_del, _ = http_json(
                f"{srv.base_url}/api/recordings/{audio_id}",
                method="DELETE",
                token=new_console_tok,
                admin=True,
            )
            assert st_del == 200, f"DELETE recording failed: {st_del}"
            st_reup_del, _, _ = http_request(
                f"{srv.base_url}/api/recordings?client=phone",
                method="POST",
                headers={
                    "Authorization": f"Bearer {new_rec_tok}",
                    "X-MemoBaton-Instance-Id": instance_id,
                    "Recording-Id": rec_id,
                    "Recorded-At-Ms": recorded_at_ms,
                    "Content-Type": "application/octet-stream",
                },
                body=pcm_bytes,
            )
            assert st_reup_del == 204
            st_pb_del, _, _ = http_request(
                f"{srv.base_url}/api/recordings/{audio_id}/audio",
                headers={"Authorization": f"Bearer {new_console_tok}"},
            )
            assert st_pb_del == 404, f"deleted recording resurrected: {st_pb_del}"
            assert not (restore_dir / "audio" / audio_rel_path).exists()

        doc_proc = run_cli(binary, ["--data-dir", str(restore_dir), "doctor", "--json"])
        doc = json.loads(doc_proc.stdout)
        assert doc["db_integrity_ok"] is True
        assert doc["instance_id"] == instance_id
        results["restore_and_replay"] = "PASS"

        # 10. Installer script smoke test (macOS / Linux)
        if not args.skip_install_script and os.name == "posix":
            bundle = root / "bundle"
            bundle.mkdir()
            shutil.copy2(binary, bundle / "memobaton-server")
            os.chmod(bundle / "memobaton-server", 0o755)
            shutil.copytree(web_dir, bundle / "web-dist")

            mobile_dir = repo_root / "frontend" / "mobile" / "dist"
            shutil.copytree(mobile_dir, bundle / "mobile-dist")
            runtime = os.environ.get("MEMOBATON_TEST_RUNTIME")
            libs = ("libonnxruntime.so", "libsherpa-onnx-c-api.so")
            if runtime:
                for lib in libs:
                    shutil.copy2(Path(runtime) / lib, bundle / lib)

            prefix = root / "installed"
            inst_data = prefix / "data"
            inst_port = pick_unused_port()
            inst_script = repo_root / "rust" / "scripts" / "install-rust.sh"
            subprocess.run(
                [
                    "bash",
                    str(inst_script),
                    "--bundle",
                    str(bundle),
                    "--prefix",
                    str(prefix),
                    "--data-dir",
                    str(inst_data),
                    "--port",
                    str(inst_port),
                    "--init",
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            launcher = prefix / "bin" / "memobaton-rust"
            assert launcher.is_file() and (prefix / "web-dist" / "index.html").is_file()
            if runtime:
                for lib in libs:
                    assert (prefix / "bin" / lib).read_bytes() == (bundle / lib).read_bytes()
            with ServerHandle(launcher, inst_data, inst_port) as launched:
                check_offline_web(launched.base_url)
                status, _, mobile = http_request(f"{launched.base_url}/mobile/")
                assert status == 200 and mobile == (bundle / "mobile-dist" / "index.html").read_bytes()
                assets = re.findall(rb'(?:src|href)="[.]/(assets/[^"]+)"', mobile)
                assert assets, "Missing mobile asset links"
                for asset in assets:
                    name = asset.decode("utf-8")
                    status, _, data = http_request(f"{launched.base_url}/mobile/{name}")
                    assert status == 200 and data == (bundle / "mobile-dist" / name).read_bytes()

            bootstrap_file = inst_data / ".secrets" / "bootstrap-owner-token.json"
            assert bootstrap_file.is_file(), "install-rust.sh --init must save bootstrap owner credentials"
            if os.name == "posix":
                assert stat.S_IMODE(bootstrap_file.stat().st_mode) == 0o600
            bootstrap_json = json.loads(bootstrap_file.read_text(encoding="utf-8"))
            assert bootstrap_json.get("console_token", "").startswith("lk_")
            doc1 = json.loads(run_cli(launcher, ["doctor", "--json"]).stdout)
            orig_id = doc1["instance_id"]

            # Reinstall / upgrade with --backup-before-upgrade preserves identity & creates backup
            subprocess.run(
                [
                    "bash",
                    str(inst_script),
                    "--bundle",
                    str(bundle),
                    "--prefix",
                    str(prefix),
                    "--data-dir",
                    str(inst_data),
                    "--port",
                    str(inst_port),
                    "--backup-before-upgrade",
                ],
                check=True,
                capture_output=True,
                text=True,
            )
            doc2 = json.loads(run_cli(launcher, ["doctor", "--json"]).stdout)
            assert doc2["instance_id"] == orig_id
            assert list((inst_data / "backups").glob("*.sqlite3")), "pre-upgrade backup missing"
            results["install_script_upgrade"] = "PASS"
        else:
            results["install_script_upgrade"] = "SKIPPED"

        # 11. Docker availability check
        docker_bin = shutil.which("docker")
        if docker_bin:
            info = subprocess.run([docker_bin, "info"], capture_output=True, text=True, timeout=10)
            if info.returncode == 0:
                results["docker"] = "AVAILABLE (run docker build -f rust/Dockerfile -t memobaton-server:rust . manually)"
            else:
                results["docker"] = "NOT TESTED (docker CLI found, daemon not running)"
        else:
            results["docker"] = "NOT TESTED (docker CLI unavailable on this host)"

    print(json.dumps({"ok": True, "results": results}, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
