#!/usr/bin/env python3
"""Cross-platform Round 3 verification script for MemoBaton Rust Core (memobaton-server).

Self-contained Python 3 stdlib ONLY (no third-party packages).
Runs on macOS, Linux, and Windows. Never prints raw `lk_` token secrets.

Usage:
    python3 rust/scripts/xplat_rust_verify.py --bin ./rust/target/release/memobaton-server
    python3 rust/scripts/xplat_rust_verify.py --bin ./memobaton-server.exe --sherpa-lib ... --model-dir ... --wav sample.wav
"""

from __future__ import annotations

import argparse
import ctypes
import http.server
import io
import json
import os
import re
import shutil
import signal
import socket
import sqlite3
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import wave
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

TOKEN_RE = re.compile(r"lk_[A-Za-z0-9_-]+")
VERIFY_MARKER = "XPLATVERIFY2026"
MOCK_MEM_MARKER = "XPLATMEM2026"
MAX_RECORDING_BYTES = 16_000 * 2 * 60


def mask_secrets(text: str) -> str:
    """Replace any raw `lk_...` token with `lk_***`."""
    return TOKEN_RE.sub("lk_***", text)


def pick_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def wait_port(host: str, port: int, proc: subprocess.Popen[str] | None = None, timeout: float = 20.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc is not None and proc.poll() is not None:
            out, err = proc.communicate(timeout=2)
            raise RuntimeError(
                f"memobaton-server exited early (code={proc.returncode}): "
                f"stdout={mask_secrets(out[-400:])!r} stderr={mask_secrets(err[-400:])!r}"
            )
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.settimeout(0.25)
            if s.connect_ex((host, port)) == 0:
                return
        time.sleep(0.1)
    raise RuntimeError(f"Timed out waiting for {host}:{port}")


def get_process_rss_mb(pid: int) -> float | None:
    """Best-effort cross-platform RSS lookup in MiB. Never raises."""
    try:
        if sys.platform.startswith("linux"):
            status_path = Path(f"/proc/{pid}/status")
            if status_path.exists():
                for line in status_path.read_text(encoding="utf-8", errors="replace").splitlines():
                    if line.startswith("VmRSS:"):
                        parts = line.split()
                        if len(parts) >= 2:
                            return float(parts[1]) / 1024.0
        elif sys.platform == "darwin":
            res = subprocess.run(
                ["ps", "-o", "rss=", "-p", str(pid)],
                capture_output=True,
                text=True,
                timeout=3,
            )
            if res.returncode == 0 and res.stdout.strip():
                return float(res.stdout.strip()) / 1024.0
        elif os.name == "nt":
            PROCESS_QUERY_LIMITED_INFORMATION = 0x1000

            class PROCESS_MEMORY_COUNTERS(ctypes.Structure):
                _fields_ = [
                    ("cb", ctypes.c_ulong),
                    ("PageFaultCount", ctypes.c_ulong),
                    ("PeakWorkingSetSize", ctypes.c_size_t),
                    ("WorkingSetSize", ctypes.c_size_t),
                    ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                    ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
                    ("PagefileUsage", ctypes.c_size_t),
                    ("PeakPagefileUsage", ctypes.c_size_t),
                ]

            kernel32 = ctypes.windll.kernel32  # type: ignore[attr-defined]
            psapi = ctypes.windll.psapi  # type: ignore[attr-defined]
            handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
            if handle:
                try:
                    counters = PROCESS_MEMORY_COUNTERS()
                    counters.cb = ctypes.sizeof(counters)
                    if psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters), counters.cb):
                        return float(counters.WorkingSetSize) / (1024.0 * 1024.0)
                finally:
                    kernel32.CloseHandle(handle)
    except Exception:
        return None
    return None


def http_req(
    base: str,
    method: str,
    path: str,
    *,
    headers: dict[str, str] | None = None,
    body: bytes | None = None,
    timeout: float = 30.0,
) -> tuple[int, dict[str, str], bytes]:
    req = urllib.request.Request(
        f"{base}{path}",
        data=body,
        headers=headers or {},
        method=method,
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            return resp.status, {k.lower(): v for k, v in resp.headers.items()}, resp.read()
    except urllib.error.HTTPError as err:
        return err.code, {k.lower(): v for k, v in err.headers.items()}, err.read()


def http_json(
    base: str,
    method: str,
    path: str,
    payload: Any = None,
    *,
    headers: dict[str, str] | None = None,
    timeout: float = 30.0,
) -> tuple[int, dict[str, str], Any, bytes]:
    hdrs = dict(headers or {})
    body: bytes | None = None
    if payload is not None:
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        hdrs.setdefault("Content-Type", "application/json")
    status, resp_headers, raw = http_req(base, method, path, headers=hdrs, body=body, timeout=timeout)
    parsed: Any = None
    if raw:
        try:
            parsed = json.loads(raw.decode("utf-8"))
        except Exception:
            parsed = None
    return status, resp_headers, parsed, raw


def parse_mcp_payload(resp_headers: dict[str, str], raw: bytes) -> Any:
    """Parse Streamable HTTP MCP response supporting both JSON and SSE."""
    if not raw:
        return None
    text = raw.decode("utf-8", errors="replace").strip()
    ctype = resp_headers.get("content-type", "").lower()
    if "text/event-stream" in ctype or text.startswith("event:") or text.startswith("data:"):
        last_data: str | None = None
        for line in text.splitlines():
            if line.startswith("data:"):
                candidate = line[5:].strip()
                if candidate and candidate != "[DONE]":
                    last_data = candidate
        if last_data is not None:
            return json.loads(last_data)
    return json.loads(text)


def extract_tool_text(result_obj: Any) -> str:
    """Flatten MCP/Skill tool call response into searchable text."""
    if result_obj is None:
        return ""
    if isinstance(result_obj, str):
        return result_obj
    try:
        return json.dumps(result_obj, ensure_ascii=False)
    except Exception:
        return str(result_obj)


def make_synthetic_pcm(samples: int = 16_000, amplitude: int = 600) -> bytes:
    """1s 16kHz 16-bit signed LE mono PCM."""
    return b"".join(struct.pack("<h", amplitude if (i // 32) % 2 == 0 else -amplitude) for i in range(samples))


def load_wav_pcm16_mono_16k(path: Path) -> bytes:
    raw = path.read_bytes()
    with wave.open(io.BytesIO(raw), "rb") as wf:
        if wf.getnchannels() != 1:
            raise ValueError(f"WAV must be mono (1 channel), got {wf.getnchannels()}")
        if wf.getframerate() != 16_000:
            raise ValueError(f"WAV must be 16000 Hz, got {wf.getframerate()}")
        if wf.getsampwidth() != 2:
            raise ValueError(f"WAV must be 16-bit PCM (sampwidth=2), got {wf.getsampwidth()}")
        pcm = wf.readframes(wf.getnframes())
    if not pcm or len(pcm) % 2 != 0:
        raise ValueError("WAV PCM payload is empty or misaligned")
    if len(pcm) > MAX_RECORDING_BYTES:
        raise ValueError(f"WAV PCM payload exceeds 60s limit ({len(pcm)} > {MAX_RECORDING_BYTES} bytes)")
    return pcm


def pick_search_term(text: str) -> str:
    """Pick a >=3-char substring safe for SQLite FTS5 trigram search.

    For real Chinese Sherpa-ONNX transcripts (`zh14m` may drop English words),
    prefer a >=3-char CJK substring over Latin tokens unless VERIFY_MARKER is present.
    """
    cleaned = re.sub(r"[\s\r\n\t，。！？、；：,.!?;:\"'`()（）\[\]{}]+", " ", text).strip()
    if VERIFY_MARKER in cleaned:
        return VERIFY_MARKER
    cjk_runs = re.findall(r"[\u4e00-\u9fff]{3,}", cleaned)
    if cjk_runs:
        # Prefer a concise 3-6 char CJK substring from the first meaningful run
        run = max(cjk_runs, key=len)
        return run[:6]
    for token in cleaned.split():
        if len(token) >= 3:
            return token[:12]
    stripped = cleaned.replace(" ", "")
    return stripped[:12] if len(stripped) >= 3 else stripped


def extract_recall_items(obj: Any) -> list[dict[str, Any]]:
    """Extract recall result items list from Skill JSON or MCP JSON-RPC response."""
    if not isinstance(obj, dict):
        return []
    if isinstance(obj.get("items"), list):
        return [it for it in obj["items"] if isinstance(it, dict)]
    result = obj.get("result")
    if isinstance(result, dict):
        sc = result.get("structuredContent")
        if isinstance(sc, dict) and isinstance(sc.get("items"), list):
            return [it for it in sc["items"] if isinstance(it, dict)]
        content = result.get("content")
        if isinstance(content, list):
            for entry in content:
                if isinstance(entry, dict) and isinstance(entry.get("text"), str):
                    try:
                        parsed = json.loads(entry["text"])
                        if isinstance(parsed, dict) and isinstance(parsed.get("items"), list):
                            return [it for it in parsed["items"] if isinstance(it, dict)]
                    except Exception:
                        pass
    return []


def is_mcp_forbidden(status: int, obj: Any) -> bool:
    """Return True if MCP tools/call denied access (HTTP 403 or JSON-RPC isError permission_denied)."""
    if status == 403:
        return True
    if not isinstance(obj, dict):
        return False
    err = obj.get("error")
    if isinstance(err, dict):
        msg = str(err.get("message") or "").lower()
        if err.get("code") in (-32003, 403) or "permission" in msg or "forbidden" in msg or "权限" in msg:
            return True
    result = obj.get("result")
    if isinstance(result, dict) and result.get("isError") is True:
        text = extract_tool_text(result).lower()
        if "permission_denied" in text or "forbidden" in text or "403" in text or "权限" in text:
            return True
    return False


def seed_many_memories(db_path: Path, count: int, marker: str) -> int:
    """Seed `count` identical-kind summary memories in SQLite (trigger populates memories_fts)."""
    base_ts = int(datetime(2026, 12, 24, 0, 0, 0, tzinfo=timezone.utc).timestamp())
    conn = sqlite3.connect(str(db_path), timeout=10.0)
    try:
        conn.execute(
            "INSERT OR IGNORE INTO sources(name, kind) VALUES (?, ?)",
            ("xplat-pag-source", "device"),
        )
        src_id = conn.execute(
            "SELECT id FROM sources WHERE name = ?", ("xplat-pag-source",)
        ).fetchone()[0]
        rows = []
        for idx in range(1, count + 1):
            ts = datetime.fromtimestamp(base_ts + idx, tz=timezone.utc).isoformat(timespec="milliseconds")
            rows.append(
                (
                    src_id,
                    ts,
                    "summary",
                    f"分页验证记忆条目 #{idx:03d} 关键词 {marker}",
                    ts,
                    ts,
                    f"分页摘要 {idx:03d} {marker}",
                )
            )
        conn.executemany(
            "INSERT INTO memories(source_id, created_at, kind, text, covers_from, covers_to, title) "
            "VALUES (?, ?, ?, ?, ?, ?, ?)",
            rows,
        )
        conn.commit()
        return len(rows)
    finally:
        conn.close()


class MockOpenAIServer:
    """Embedded OpenAI-compatible mock server bound to 127.0.0.1:<ephemeral>."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.requests: list[dict[str, Any]] = []
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                return

            def do_POST(self) -> None:  # noqa: N802
                parsed_path = urllib.parse.urlsplit(self.path).path.rstrip("/")
                if parsed_path not in ("/v1/chat/completions", "/chat/completions"):
                    self.send_response(404)
                    self.end_headers()
                    return
                length = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(length) if length > 0 else b"{}"
                try:
                    req_obj = json.loads(raw.decode("utf-8"))
                except Exception:
                    req_obj = {}

                with outer.lock:
                    outer.requests.append(req_obj)
                    req_idx = len(outer.requests)

                messages = req_obj.get("messages") or []
                joined = "\n".join(
                    str(m.get("content", "")) for m in messages if isinstance(m, dict)
                )
                lower = joined.lower()
                model = str(req_obj.get("model") or "mock-xplat-model")

                is_organize = any(
                    kw in lower
                    for kw in (
                        "json",
                        "summary",
                        "my_todos",
                        "keywords",
                        "topics",
                        "polished_transcript",
                    )
                ) or any(kw in joined for kw in ("整理", "摘要", "只输出一个 JSON"))

                if is_organize:
                    content = json.dumps(
                        [
                            {
                                "title": f"跨平台验证摘要 {MOCK_MEM_MARKER}",
                                "text": (
                                    f"本段记录验证了 MemoBaton Rust 核心的转录、记忆整理与检索链路，"
                                    f"标记 {VERIFY_MARKER} 与 {MOCK_MEM_MARKER}。"
                                ),
                                "kind": "summary",
                            }
                        ],
                        ensure_ascii=False,
                    )
                else:
                    content = (
                        f"根据你的记忆记录，这次验证覆盖了 MemoBaton Rust 核心的鉴权、录音上传、整理与检索流程"
                        f"（关键标记：{MOCK_MEM_MARKER} / {VERIFY_MARKER}）。"
                    )

                resp = {
                    "id": f"chatcmpl-mock-{req_idx}",
                    "object": "chat.completion",
                    "created": int(time.time()),
                    "model": model,
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": content},
                            "finish_reason": "stop",
                        }
                    ],
                    "usage": {"prompt_tokens": 24, "completion_tokens": 48, "total_tokens": 72},
                }
                encoded = json.dumps(resp, ensure_ascii=False).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json; charset=utf-8")
                self.send_header("Content-Length", str(len(encoded)))
                self.end_headers()
                self.wfile.write(encoded)

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = int(self._server.server_address[1])
        self.base_url = f"http://127.0.0.1:{self.port}/v1"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def start(self) -> None:
        self._thread.start()

    def stop(self) -> None:
        try:
            self._server.shutdown()
            self._server.server_close()
        except Exception:
            pass


@dataclass
class StepResult:
    step: int
    name: str
    passed: bool
    detail: str


class ServerHandle:
    def __init__(self, bin_path: Path, data_dir: Path, port: int, extra_env: dict[str, str]) -> None:
        self.bin_path = bin_path
        self.data_dir = data_dir
        self.port = port
        self.extra_env = extra_env
        self.proc: subprocess.Popen[str] | None = None
        self.base_url = f"http://127.0.0.1:{port}"
        self.idle_rss_mb: float | None = None
        self.peak_rss_mb: float | None = None

    def start(self, *, require_token: bool = True) -> None:
        cmd = [
            str(self.bin_path),
            "--data-dir",
            str(self.data_dir),
            "--host",
            "127.0.0.1",
            "--port",
            str(self.port),
        ]
        if require_token:
            cmd.append("--require-token")
        env = os.environ.copy()
        env.update(self.extra_env)
        creationflags = 0
        if os.name == "nt":
            creationflags = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
        self.proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            env=env,
            creationflags=creationflags,
        )
        wait_port("127.0.0.1", self.port, proc=self.proc, timeout=20.0)
        self.sample_rss(is_idle=True)

    def sample_rss(self, *, is_idle: bool = False) -> None:
        if self.proc is None or self.proc.poll() is not None:
            return
        rss = get_process_rss_mb(self.proc.pid)
        if rss is None:
            return
        if is_idle and self.idle_rss_mb is None:
            self.idle_rss_mb = rss
        if self.peak_rss_mb is None or rss > self.peak_rss_mb:
            self.peak_rss_mb = rss

    def stop(self) -> None:
        if self.proc is None:
            return
        if self.proc.poll() is None:
            try:
                if os.name == "nt":
                    self.proc.terminate()
                else:
                    self.proc.send_signal(signal.SIGTERM)
                self.proc.wait(timeout=10)
            except Exception:
                try:
                    self.proc.kill()
                    self.proc.wait(timeout=5)
                except Exception:
                    pass
        try:
            if self.proc.stdout:
                self.proc.stdout.close()
            if self.proc.stderr:
                self.proc.stderr.close()
        except Exception:
            pass
        self.proc = None


def seed_synthetic_segment(db_path: Path, text: str) -> int:
    """Seed one synthetic segment directly in SQLite (FTS5 trigger updates segments_fts)."""
    now = datetime.now(timezone.utc)
    now_iso = now.isoformat(timespec="milliseconds")
    conn = sqlite3.connect(str(db_path), timeout=10.0)
    try:
        conn.execute(
            "INSERT OR IGNORE INTO sources(name, kind) VALUES (?, ?)",
            ("xplat-verify-mic", "device"),
        )
        src_id = conn.execute(
            "SELECT id FROM sources WHERE name = ?", ("xplat-verify-mic",)
        ).fetchone()[0]
        cur = conn.execute(
            "INSERT INTO segments(source_id, started_at, ended_at, language, text) VALUES (?, ?, ?, ?, ?)",
            (src_id, now_iso, now_iso, "zh", text),
        )
        conn.commit()
        return int(cur.lastrowid)
    finally:
        conn.close()


def print_results(results: list[StepResult], asr_mode: str, idle_rss: float | None, peak_rss: float | None) -> None:
    print()
    print("=" * 78)
    print(f"MemoBaton Rust Cross-Platform Verification (ASR mode: {asr_mode})")
    print("-" * 78)
    for r in results:
        status = "PASS" if r.passed else "FAIL"
        print(f"[{status}] Step {r.step}: {r.name}")
        if r.detail:
            print(f"       {mask_secrets(r.detail)}")
    print("-" * 78)
    passed_count = sum(1 for r in results if r.passed)
    print(f"Summary: {passed_count}/{len(results)} passed")
    rss_parts: list[str] = []
    if idle_rss is not None:
        rss_parts.append(f"idle={idle_rss:.1f} MiB")
    if peak_rss is not None:
        rss_parts.append(f"peak={peak_rss:.1f} MiB")
    if rss_parts:
        print(f"RSS (best-effort): {', '.join(rss_parts)}")
    else:
        print("RSS (best-effort): unavailable")
    print("=" * 78)


def main() -> int:
    parser = argparse.ArgumentParser(description="Cross-platform Round 3 verification for memobaton-server.")
    parser.add_argument("--bin", required=True, help="Path to memobaton-server binary")
    parser.add_argument("--data-dir", help="Data directory (defaults to temp dir cleaned up on exit)")
    parser.add_argument("--port", type=int, default=0, help="Server port (default: 0 for ephemeral free port)")
    parser.add_argument("--sherpa-lib", help="Optional path to libsherpa-onnx-c-api.{dylib,so,dll}")
    parser.add_argument("--model-dir", help="Optional path to Sherpa-ONNX ASR model directory")
    parser.add_argument("--wav", help="Optional PCM16 mono 16kHz WAV file to upload for real Sherpa-ONNX ASR")
    parser.add_argument("--keep-data", action="store_true", help="Keep temporary data directory after exit")
    args = parser.parse_args()

    bin_path = Path(args.bin).expanduser().resolve()
    if not bin_path.exists():
        print(f"ERROR: binary not found: {bin_path}", file=sys.stderr)
        return 2

    use_real_sherpa = bool(args.sherpa_lib and args.model_dir)
    if bool(args.sherpa_lib) != bool(args.model_dir):
        print("ERROR: --sherpa-lib and --model-dir must be provided together", file=sys.stderr)
        return 2

    sherpa_lib_path: Path | None = None
    model_dir_path: Path | None = None
    if use_real_sherpa:
        sherpa_lib_path = Path(args.sherpa_lib).expanduser().resolve()
        model_dir_path = Path(args.model_dir).expanduser().resolve()
        if not sherpa_lib_path.exists():
            print(f"ERROR: --sherpa-lib not found: {sherpa_lib_path}", file=sys.stderr)
            return 2
        if not model_dir_path.exists():
            print(f"ERROR: --model-dir not found: {model_dir_path}", file=sys.stderr)
            return 2

    if args.wav:
        wav_path = Path(args.wav).expanduser().resolve()
        if not wav_path.exists():
            print(f"ERROR: --wav not found: {wav_path}", file=sys.stderr)
            return 2
        try:
            upload_pcm = load_wav_pcm16_mono_16k(wav_path)
        except Exception as exc:
            print(f"ERROR: invalid --wav {wav_path}: {exc}", file=sys.stderr)
            return 2
    else:
        upload_pcm = make_synthetic_pcm(16_000, 600)

    created_temp = False
    if args.data_dir:
        data_dir = Path(args.data_dir).expanduser().resolve()
        data_dir.mkdir(parents=True, exist_ok=True)
    else:
        data_dir = Path(tempfile.mkdtemp(prefix="memobaton-xplat-verify-"))
        created_temp = True

    port = args.port if args.port > 0 else pick_free_port()
    asr_mode = "real_sherpa" if use_real_sherpa else "synthetic_seed"

    extra_env: dict[str, str] = {
        "MEMOBATON_ORGANIZE_SETTLE_SECS": "1",
    }
    if use_real_sherpa and sherpa_lib_path and model_dir_path:
        extra_env["MEMOBATON_SHERPA_LIB_PATH"] = str(sherpa_lib_path)
        extra_env["MEMOBATON_ASR_MODEL_DIR"] = str(model_dir_path)

    mock_llm = MockOpenAIServer()
    mock_llm.start()
    server = ServerHandle(bin_path, data_dir, port, extra_env)

    results: list[StepResult] = []
    console_token = ""
    recording_token = ""
    agent_token = ""
    instance_id = ""
    seg_search_term = VERIFY_MARKER
    mem_search_term = MOCK_MEM_MARKER

    def record(step: int, name: str, passed: bool, detail: str) -> bool:
        results.append(StepResult(step, name, passed, mask_secrets(detail)))
        server.sample_rss()
        return passed

    try:
        # ------------------------------------------------------------------
        # Step 1: Non-loopback fail-closed check
        # ------------------------------------------------------------------
        try:
            fail_port = pick_free_port()
            fc_res = subprocess.run(
                [
                    str(bin_path),
                    "--data-dir",
                    str(data_dir),
                    "--host",
                    "0.0.0.0",
                    "--port",
                    str(fail_port),
                ],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=10,
            )
            fc_ok = fc_res.returncode != 0
            fc_msg = (fc_res.stderr or fc_res.stdout or "").strip().splitlines()
            fc_tail = fc_msg[-1] if fc_msg else f"exit={fc_res.returncode}"
            record(
                1,
                "Non-loopback fail-closed guard (0.0.0.0 without --require-token)",
                fc_ok,
                f"exit={fc_res.returncode} msg={fc_tail[:180]}",
            )
        except Exception as exc:
            record(1, "Non-loopback fail-closed guard (0.0.0.0 without --require-token)", False, str(exc))

        # ------------------------------------------------------------------
        # Step 2: pair-local --json
        # ------------------------------------------------------------------
        try:
            pair_env = os.environ.copy()
            pair_env.pop("MEMOBATON_EXISTING_CONSOLE_TOKEN", None)
            pair_env.pop("MEMOBATON_EXISTING_RECORDING_TOKEN", None)
            pair_env.pop("MEMOPHIN_EXISTING_CONSOLE_TOKEN", None)
            pair_env.pop("MEMOPHIN_EXISTING_RECORDING_TOKEN", None)
            p_res = subprocess.run(
                [str(bin_path), "--data-dir", str(data_dir), "pair-local", "--json"],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                env=pair_env,
                timeout=15,
            )
            if p_res.returncode != 0:
                raise RuntimeError(f"pair-local exit={p_res.returncode} stderr={p_res.stderr.strip()[:240]}")
            lines = [ln.strip() for ln in p_res.stdout.splitlines() if ln.strip()]
            if not lines:
                raise RuntimeError("pair-local produced empty stdout")
            pair_obj = json.loads(lines[-1])
            instance_id = str(pair_obj.get("instance_id") or "")
            console_token = str(pair_obj.get("console_token") or "")
            recording_token = str(pair_obj.get("recording_token") or "")
            ok = (
                pair_obj.get("ready") is True
                and bool(instance_id)
                and console_token.startswith("lk_")
                and recording_token.startswith("lk_")
            )
            record(
                2,
                "pair-local --json pairing bootstrap",
                ok,
                f"ready={pair_obj.get('ready')} instance_id={instance_id} "
                f"console={mask_secrets(console_token)} recording={mask_secrets(recording_token)}",
            )
            if not ok:
                return 1
        except Exception as exc:
            record(2, "pair-local --json pairing bootstrap", False, str(exc))
            return 1

        # ------------------------------------------------------------------
        # Step 3: Start server with --require-token; verify 401 on anon/invalid
        # ------------------------------------------------------------------
        try:
            server.start(require_token=True)
            base = server.base_url
            checks: list[str] = []
            all_ok = True
            for ep in ("/api/status", "/api/memories", "/api/recordings"):
                method = "POST" if ep == "/api/recordings" else "GET"
                body = upload_pcm[:3200] if method == "POST" else None
                st_anon, _, _ = http_req(base, method, ep, body=body)
                st_bad, _, _ = http_req(
                    base,
                    method,
                    ep,
                    headers={"Authorization": "Bearer lk_invalid_token_000000"},
                    body=body,
                )
                checks.append(f"{ep}(anon={st_anon},bad={st_bad})")
                if st_anon != 401 or st_bad != 401:
                    all_ok = False
            st_ok, _, status_obj, _ = http_json(
                base,
                "GET",
                "/api/status",
                headers={"Authorization": f"Bearer {console_token}"},
            )
            if st_ok != 200 or not isinstance(status_obj, dict):
                all_ok = False
            elif status_obj.get("instance_id") != instance_id or status_obj.get("require_token") is not True:
                all_ok = False
            checks.append(f"authed_status={st_ok}")
            record(
                3,
                "Auth enforcement (--require-token: anon & invalid -> 401)",
                all_ok,
                " ".join(checks),
            )
        except Exception as exc:
            record(3, "Auth enforcement (--require-token: anon & invalid -> 401)", False, str(exc))
            return 1

        # ------------------------------------------------------------------
        # Step 4: Upload recording (204), replay (204), conflict (409)
        # ------------------------------------------------------------------
        try:
            now_ms = int(time.time() * 1000)
            rec_id = "a1b2c3d4e5f60718293a4b5c"
            rec_headers = {
                "Authorization": f"Bearer {recording_token}",
                "Recording-Id": rec_id,
                "Recorded-At-Ms": str(now_ms),
                "Device-Now-Ms": str(now_ms),
                "Content-Type": "application/octet-stream",
            }
            st_up, _, _ = http_req(base, "POST", "/api/recordings", headers=rec_headers, body=upload_pcm)
            st_rep, _, _ = http_req(base, "POST", "/api/recordings", headers=rec_headers, body=upload_pcm)
            conflict_pcm = bytearray(upload_pcm)
            conflict_pcm[0] ^= 0x01
            st_conf, _, _ = http_req(base, "POST", "/api/recordings", headers=rec_headers, body=bytes(conflict_pcm))
            ok = st_up == 204 and st_rep == 204 and st_conf == 409
            record(
                4,
                "Recording upload idempotency & conflict detection",
                ok,
                f"upload={st_up} (exp 204), replay={st_rep} (exp 204), conflict={st_conf} (exp 409), bytes={len(upload_pcm)}",
            )
        except Exception as exc:
            record(4, "Recording upload idempotency & conflict detection", False, str(exc))

        # ------------------------------------------------------------------
        # Step 5: Real Sherpa-ONNX transcription OR synthetic SQLite seed
        # ------------------------------------------------------------------
        try:
            owner_hdr = {"Authorization": f"Bearer {console_token}"}
            if use_real_sherpa:
                deadline = time.monotonic() + 90.0
                segs: list[dict[str, Any]] = []
                while time.monotonic() < deadline:
                    st_s, _, seg_obj, _ = http_json(base, "GET", "/api/segments?limit=20", headers=owner_hdr)
                    if st_s == 200 and isinstance(seg_obj, dict):
                        items = seg_obj.get("items") or []
                        if items:
                            segs = items
                            break
                    time.sleep(0.5)
                if not segs:
                    raise RuntimeError("Timed out waiting for real Sherpa-ONNX segments > 0")
                seg_text = str(segs[0].get("text") or "")
                seg_search_term = pick_search_term(seg_text)
                q = urllib.parse.quote(seg_search_term)
                st_srch, _, srch_obj, _ = http_json(base, "GET", f"/api/memories/search?q={q}", headers=owner_hdr)
                hits = (srch_obj or {}).get("items") or [] if isinstance(srch_obj, dict) else []
                smode = (srch_obj or {}).get("search_mode") if isinstance(srch_obj, dict) else None
                ok = st_srch == 200 and len(hits) > 0
                record(
                    5,
                    f"Transcription & FTS5 search [{asr_mode}]",
                    ok,
                    f"segments={len(segs)} term={seg_search_term!r} search={st_srch} hits={len(hits)} mode={smode}",
                )
            else:
                seed_text = f"今天完成了 Rust 核心跨平台验证与录音测试，标记 {VERIFY_MARKER}。"
                seg_id = seed_synthetic_segment(data_dir / "memobaton.sqlite3", seed_text)
                seg_search_term = VERIFY_MARKER
                st_s, _, seg_obj, _ = http_json(base, "GET", "/api/segments?limit=20", headers=owner_hdr)
                segs = (seg_obj or {}).get("items") or [] if isinstance(seg_obj, dict) else []
                q = urllib.parse.quote(seg_search_term)
                st_srch, _, srch_obj, _ = http_json(base, "GET", f"/api/memories/search?q={q}", headers=owner_hdr)
                hits = (srch_obj or {}).get("items") or [] if isinstance(srch_obj, dict) else []
                smode = (srch_obj or {}).get("search_mode") if isinstance(srch_obj, dict) else None
                ok = st_s == 200 and len(segs) > 0 and st_srch == 200 and len(hits) > 0
                record(
                    5,
                    f"Transcription & FTS5 search [{asr_mode}]",
                    ok,
                    f"seeded_seg_id={seg_id} segments={len(segs)} term={seg_search_term!r} hits={len(hits)} mode={smode}",
                )
        except Exception as exc:
            record(5, f"Transcription & FTS5 search [{asr_mode}]", False, str(exc))

        # ------------------------------------------------------------------
        # Step 6: Cloud consent guard, mock LLM config, organize -> FTS5
        # ------------------------------------------------------------------
        try:
            admin_hdr = {
                "Authorization": f"Bearer {console_token}",
                "X-MemoBaton-Admin": "1",
            }
            st_c, _, c_obj, c_raw = http_json(
                base,
                "POST",
                "/api/admin/llm",
                {
                    "provider": "openai",
                    "model": "gpt-4o-mini",
                    "base_url": "https://example.invalid/v1",
                    "api_key": "sk-dummy",
                    "consent": False,
                },
                headers=admin_hdr,
            )
            consent_ok = st_c == 400 and isinstance(c_obj, dict) and c_obj.get("code") == "consent_required"

            st_llm, _, llm_obj, llm_raw = http_json(
                base,
                "POST",
                "/api/admin/llm",
                {
                    "provider": "openai",
                    "model": "mock-xplat-model",
                    "base_url": mock_llm.base_url,
                    "api_key": "sk-mock-local",
                    "consent": True,
                },
                headers=admin_hdr,
            )
            llm_ok = st_llm == 200 and isinstance(llm_obj, dict) and llm_obj.get("ok") is True

            st_org, _, org_obj, org_raw = http_json(
                base,
                "POST",
                "/api/admin/organize",
                {"async": False},
                headers=admin_hdr,
                timeout=45.0,
            )
            created = int(org_obj.get("created_memories", 0)) if isinstance(org_obj, dict) else 0
            org_ok = st_org == 200 and isinstance(org_obj, dict) and org_obj.get("ok") is True and created >= 1

            # Verify organized memory exists and is FTS5 searchable
            q_mem = urllib.parse.quote(mem_search_term)
            st_ms, _, ms_obj, _ = http_json(
                base,
                "GET",
                f"/api/memories/search?q={q_mem}",
                headers={"Authorization": f"Bearer {console_token}"},
            )
            mem_hits = [
                it for it in ((ms_obj or {}).get("items") or [] if isinstance(ms_obj, dict) else [])
                if str(it.get("id", "")).startswith("m:")
            ]
            # Fallback: if organizer stored its own summary wording without our mock marker, search seg_search_term
            if not mem_hits:
                q_fb = urllib.parse.quote(seg_search_term)
                st_ms, _, ms_obj, _ = http_json(
                    base,
                    "GET",
                    f"/api/memories/search?q={q_fb}",
                    headers={"Authorization": f"Bearer {console_token}"},
                )
                mem_hits = [
                    it for it in ((ms_obj or {}).get("items") or [] if isinstance(ms_obj, dict) else [])
                    if str(it.get("id", "")).startswith("m:")
                ]
                if mem_hits:
                    mem_search_term = seg_search_term
            smode = (ms_obj or {}).get("search_mode") if isinstance(ms_obj, dict) else None
            fts_ok = st_ms == 200 and len(mem_hits) >= 1

            ok = consent_ok and llm_ok and org_ok and fts_ok
            record(
                6,
                "Cloud consent 400 + mock LLM organize -> FTS5 memory",
                ok,
                f"consent={st_c}/{(c_obj or {}).get('code') if isinstance(c_obj, dict) else None} "
                f"llm={st_llm} organize={st_org}(created={created}) "
                f"fts={st_ms}(mem_hits={len(mem_hits)},mode={smode})",
            )
        except Exception as exc:
            record(6, "Cloud consent 400 + mock LLM organize -> FTS5 memory", False, str(exc))

        # ------------------------------------------------------------------
        # Step 7: POST /api/admin/ask grounded answer with sources
        # ------------------------------------------------------------------
        try:
            admin_hdr = {
                "Authorization": f"Bearer {console_token}",
                "X-MemoBaton-Admin": "1",
            }
            st_ask, _, ask_obj, ask_raw = http_json(
                base,
                "POST",
                "/api/admin/ask",
                {"question": f"请总结关于 {mem_search_term} 的跨平台验证记录"},
                headers=admin_hdr,
                timeout=45.0,
            )
            answer = str(ask_obj.get("answer") or "") if isinstance(ask_obj, dict) else ""
            sources = ask_obj.get("sources") if isinstance(ask_obj, dict) else None
            used_llm = ask_obj.get("used_llm") if isinstance(ask_obj, dict) else None
            ok = (
                st_ask == 200
                and bool(answer.strip())
                and isinstance(sources, list)
                and len(sources) >= 1
                and used_llm is True
            )
            record(
                7,
                "POST /api/admin/ask grounded answer with sources",
                ok,
                f"status={st_ask} used_llm={used_llm} sources={len(sources) if isinstance(sources, list) else None} "
                f"answer_len={len(answer)}",
            )
        except Exception as exc:
            record(7, "POST /api/admin/ask grounded answer with sources", False, str(exc))

        # ------------------------------------------------------------------
        # Step 8: Scoped agent token -> MCP /mcp + Skill /api/skill/* + 403 + revoke -> 401
        # ------------------------------------------------------------------
        try:
            admin_hdr = {
                "Authorization": f"Bearer {console_token}",
                "X-MemoBaton-Admin": "1",
            }
            st_tok, _, tok_obj, _ = http_json(
                base,
                "POST",
                "/api/admin/tokens",
                {
                    "name": "xplat-agent",
                    "scopes": ["project:read", "activity:read", "transcript:read"],
                    "client": "agent",
                    "display_name": "XPlat Verify Agent",
                },
                headers=admin_hdr,
            )
            agent_token = str((tok_obj or {}).get("token") or "") if isinstance(tok_obj, dict) else ""
            tok_ok = st_tok in (200, 201) and (tok_obj or {}).get("ok") is True and agent_token.startswith("lk_")

            # MCP Streamable HTTP
            mcp_hdr = {
                "Authorization": f"Bearer {agent_token}",
                "Content-Type": "application/json",
                "Accept": "application/json, text/event-stream",
            }
            st_init, init_hdrs, init_raw = http_req(
                base,
                "POST",
                "/mcp",
                headers=mcp_hdr,
                body=json.dumps(
                    {
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "initialize",
                        "params": {
                            "protocolVersion": "2025-03-26",
                            "capabilities": {},
                            "clientInfo": {"name": "xplat-verify", "version": "1.0"},
                        },
                    }
                ).encode("utf-8"),
            )
            session_id = init_hdrs.get("mcp-session-id", "")
            init_obj = parse_mcp_payload(init_hdrs, init_raw) if st_init == 200 else None
            if session_id:
                mcp_hdr["Mcp-Session-Id"] = session_id

            st_notif, _, _ = http_req(
                base,
                "POST",
                "/mcp",
                headers=mcp_hdr,
                body=json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}).encode("utf-8"),
            )
            st_ping, ping_hdrs, ping_raw = http_req(
                base,
                "POST",
                "/mcp",
                headers=mcp_hdr,
                body=json.dumps({"jsonrpc": "2.0", "id": 2, "method": "ping"}).encode("utf-8"),
            )
            st_list, list_hdrs, list_raw = http_req(
                base,
                "POST",
                "/mcp",
                headers=mcp_hdr,
                body=json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}).encode("utf-8"),
            )
            list_obj = parse_mcp_payload(list_hdrs, list_raw) if st_list == 200 else None
            mcp_tools = [
                t.get("name")
                for t in (((list_obj or {}).get("result") or {}).get("tools") or [])
                if isinstance(t, dict)
            ]
            st_call, call_hdrs, call_raw = http_req(
                base,
                "POST",
                "/mcp",
                headers=mcp_hdr,
                body=json.dumps(
                    {
                        "jsonrpc": "2.0",
                        "id": 4,
                        "method": "tools/call",
                        "params": {"name": "recall", "arguments": {"query": mem_search_term}},
                    }
                ).encode("utf-8"),
            )
            call_obj = parse_mcp_payload(call_hdrs, call_raw) if st_call == 200 else None
            call_text = extract_tool_text((call_obj or {}).get("result"))
            mcp_ok = (
                st_init == 200
                and bool(session_id)
                and isinstance(init_obj, dict)
                and st_notif == 202
                and st_ping == 200
                and "recall" in mcp_tools
                and st_call == 200
                and (mem_search_term in call_text or seg_search_term in call_text)
            )

            # Skill API
            agent_hdr = {"Authorization": f"Bearer {agent_token}"}
            st_sk_tools, _, sk_tools_obj, _ = http_json(base, "GET", "/api/skill/tools", headers=agent_hdr)
            sk_tool_names = [
                t.get("name")
                for t in ((sk_tools_obj or {}).get("tools") or [])
                if isinstance(t, dict)
            ]
            st_sk_recall, _, sk_recall_obj, _ = http_json(
                base,
                "POST",
                "/api/skill/tools/recall",
                {"query": mem_search_term},
                headers=agent_hdr,
            )
            sk_recall_text = extract_tool_text(sk_recall_obj)
            st_sk_forbid, _, _, _ = http_json(
                base,
                "POST",
                "/api/skill/tools/report",
                {"text": "should be denied"},
                headers=agent_hdr,
            )
            skill_ok = (
                st_sk_tools == 200
                and "recall" in sk_tool_names
                and st_sk_recall == 200
                and (mem_search_term in sk_recall_text or seg_search_term in sk_recall_text)
                and st_sk_forbid == 403
            )

            # Revoke token -> 401
            st_rev, _, rev_obj, _ = http_json(
                base,
                "POST",
                "/api/admin/tokens/revoke",
                {"name": "xplat-agent"},
                headers=admin_hdr,
            )
            st_after_rev, _, _, _ = http_json(base, "GET", "/api/skill/tools", headers=agent_hdr)
            rev_ok = (
                st_rev == 200
                and isinstance(rev_obj, dict)
                and rev_obj.get("ok") is True
                and st_after_rev == 401
            )

            ok = tok_ok and mcp_ok and skill_ok and rev_ok
            record(
                8,
                "Scoped token: MCP + Skill recall + 403 guard + revoke -> 401",
                ok,
                f"tok={st_tok} mcp(init={st_init},sid={bool(session_id)},notif={st_notif},ping={st_ping},"
                f"list={st_list},call={st_call}) skill(tools={st_sk_tools},recall={st_sk_recall},"
                f"report={st_sk_forbid}) revoke={st_rev}(after={st_after_rev})",
            )
        except Exception as exc:
            record(8, "Scoped token: MCP + Skill recall + 403 guard + revoke -> 401", False, str(exc))

        # ------------------------------------------------------------------
        # Step 9: Stop & restart server on same DB; verify persistence
        # ------------------------------------------------------------------
        try:
            server.stop()
            server.start(require_token=True)
            base = server.base_url
            owner_hdr = {"Authorization": f"Bearer {console_token}"}

            st_stat2, _, stat2, _ = http_json(base, "GET", "/api/status", headers=owner_hdr)
            id_match = isinstance(stat2, dict) and stat2.get("instance_id") == instance_id
            mc = (stat2 or {}).get("model_configured") if isinstance(stat2, dict) else None
            llm_persisted = isinstance(mc, dict) and all(bool(mc.get(k)) for k in ("ask", "organize", "summary"))

            st_rev2, _, _, _ = http_json(
                base, "GET", "/api/skill/tools", headers={"Authorization": f"Bearer {agent_token}"}
            ) if agent_token else (0, {}, None, b"")
            tokens_persisted = st_stat2 == 200 and st_rev2 == 401

            st_seg2, _, seg2, _ = http_json(base, "GET", "/api/segments?limit=20", headers=owner_hdr)
            seg_count2 = len(((seg2 or {}).get("items") or [])) if isinstance(seg2, dict) else 0

            st_mem2, _, mem2, _ = http_json(base, "GET", "/api/memories?limit=50", headers=owner_hdr)
            mem_items2 = [
                it for it in (((mem2 or {}).get("items") or []) if isinstance(mem2, dict) else [])
                if str(it.get("id", "")).startswith("m:")
            ]

            ok = (
                st_stat2 == 200
                and id_match
                and tokens_persisted
                and seg_count2 >= 1
                and len(mem_items2) >= 1
                and llm_persisted
            )
            record(
                9,
                "Restart persistence (instance_id, tokens, segments, memories, LLM)",
                ok,
                f"status={st_stat2} instance_match={id_match} revoked_still_401={st_rev2 == 401} "
                f"segments={seg_count2} memories={len(mem_items2)} model_configured={mc}",
            )
        except Exception as exc:
            record(9, "Restart persistence (instance_id, tokens, segments, memories, LLM)", False, str(exc))

        # ------------------------------------------------------------------
        # Step 10: P0-1 Category & Source Permissions
        # ------------------------------------------------------------------
        step10_tokens: list[str] = []
        admin_hdr = {
            "Authorization": f"Bearer {console_token}",
            "X-MemoBaton-Admin": "1",
        }
        try:
            def mint_temp_token(name: str, scopes: list[str], sources: list[str] | None = None) -> str:
                body: dict[str, Any] = {
                    "name": name,
                    "scopes": scopes,
                    "client": "agent",
                    "display_name": f"XPlat {name}",
                }
                if sources is not None:
                    body["sources"] = sources
                st, _, obj, _ = http_json(base, "POST", "/api/admin/tokens", body, headers=admin_hdr)
                tok = str((obj or {}).get("token") or "") if isinstance(obj, dict) else ""
                if st not in (200, 201) or not tok.startswith("lk_"):
                    raise RuntimeError(f"Failed to create token {name}: status={st}")
                step10_tokens.append(name)
                return tok

            # 10.0: positive control using full owner scope and the exact same neutral question
            neutral_question = "请总结关于 跨平台验证摘要 的记录"
            with mock_llm.lock:
                req_before_pos = len(mock_llm.requests)
            st_pos_ask, _, pos_ask_obj, _ = http_json(
                base,
                "POST",
                "/api/admin/ask",
                {"question": neutral_question},
                headers=admin_hdr,
                timeout=45.0,
            )
            with mock_llm.lock:
                pos_llm_reqs = list(mock_llm.requests[req_before_pos:])
            pos_sources = (pos_ask_obj or {}).get("sources") if isinstance(pos_ask_obj, dict) else []
            pos_src_blob = json.dumps(pos_sources or [], ensure_ascii=False)
            pos_llm_blob = json.dumps(pos_llm_reqs, ensure_ascii=False)
            pos_ok = (
                st_pos_ask == 200
                and len(pos_llm_reqs) >= 1
                and MOCK_MEM_MARKER in pos_src_blob
                and MOCK_MEM_MARKER in pos_llm_blob
            )

            # 10a: system:read-only token
            sys_tok = mint_temp_token("xplat-sysonly", ["system:read"])
            sys_hdr = {"Authorization": f"Bearer {sys_tok}"}
            sys_admin_hdr = {"Authorization": f"Bearer {sys_tok}", "X-MemoBaton-Admin": "1"}
            st_sys_mem, _, _, _ = http_json(base, "GET", "/api/memories", headers=sys_hdr)
            st_sys_seg, _, _, _ = http_json(base, "GET", "/api/segments", headers=sys_hdr)
            st_sys_ask, _, _, _ = http_json(
                base,
                "POST",
                "/api/admin/ask",
                {"question": "system only should be denied"},
                headers=sys_admin_hdr,
            )
            st_sys_mcp, sys_mcp_hdrs, sys_mcp_raw = http_req(
                base,
                "POST",
                "/mcp",
                headers={
                    "Authorization": f"Bearer {sys_tok}",
                    "Content-Type": "application/json",
                    "Accept": "application/json, text/event-stream",
                },
                body=json.dumps(
                    {
                        "jsonrpc": "2.0",
                        "id": 101,
                        "method": "tools/call",
                        "params": {"name": "recall", "arguments": {"query": mem_search_term}},
                    }
                ).encode("utf-8"),
            )
            sys_mcp_obj = parse_mcp_payload(sys_mcp_hdrs, sys_mcp_raw) if st_sys_mcp in (200, 403) and sys_mcp_raw else None
            sys_mcp_denied = is_mcp_forbidden(st_sys_mcp, sys_mcp_obj)
            st_sys_stat, _, sys_stat_obj, _ = http_json(base, "GET", "/api/status", headers=sys_hdr)
            sys_counts = (sys_stat_obj or {}).get("counts") if isinstance(sys_stat_obj, dict) else {}
            sys_masked = (
                st_sys_stat == 200
                and isinstance(sys_counts, dict)
                and int(sys_counts.get("memories", 0) or 0) == 0
                and int(sys_counts.get("segments", 0) or 0) == 0
            )
            sys_ok = (
                st_sys_mem == 403
                and st_sys_seg == 403
                and st_sys_ask == 403
                and sys_mcp_denied
                and sys_masked
            )

            # 10b: transcript:read-only token
            tr_tok = mint_temp_token("xplat-transcriptonly", ["transcript:read"])
            tr_hdr = {"Authorization": f"Bearer {tr_tok}"}
            tr_admin_hdr = {"Authorization": f"Bearer {tr_tok}", "X-MemoBaton-Admin": "1"}
            st_tr_mem, _, tr_mem_obj, _ = http_json(base, "GET", "/api/memories?limit=50", headers=tr_hdr)
            tr_mem_items = ((tr_mem_obj or {}).get("items") or []) if isinstance(tr_mem_obj, dict) else []
            tr_no_mem_http = st_tr_mem == 200 and not any(str(it.get("id", "")).startswith("m:") for it in tr_mem_items)

            st_tr_kind, _, _, _ = http_json(base, "GET", "/api/memories?kind=summary", headers=tr_hdr)

            st_tr_mcp, tr_mcp_hdrs, tr_mcp_raw = http_req(
                base,
                "POST",
                "/mcp",
                headers={
                    "Authorization": f"Bearer {tr_tok}",
                    "Content-Type": "application/json",
                    "Accept": "application/json, text/event-stream",
                },
                body=json.dumps(
                    {
                        "jsonrpc": "2.0",
                        "id": 102,
                        "method": "tools/call",
                        "params": {"name": "recall", "arguments": {"query": mem_search_term}},
                    }
                ).encode("utf-8"),
            )
            tr_mcp_obj = parse_mcp_payload(tr_mcp_hdrs, tr_mcp_raw) if st_tr_mcp == 200 and tr_mcp_raw else None
            tr_mcp_items = extract_recall_items(tr_mcp_obj)
            tr_no_mem_mcp = st_tr_mcp == 200 and not any(str(it.get("id", "")).startswith("m:") for it in tr_mcp_items)

            with mock_llm.lock:
                req_before_tr = len(mock_llm.requests)
            st_tr_ask, _, tr_ask_obj, _ = http_json(
                base,
                "POST",
                "/api/admin/ask",
                {"question": neutral_question},
                headers=tr_admin_hdr,
                timeout=45.0,
            )
            with mock_llm.lock:
                tr_llm_reqs = list(mock_llm.requests[req_before_tr:])
            tr_sources = (tr_ask_obj or {}).get("sources") if isinstance(tr_ask_obj, dict) else []
            tr_src_blob = json.dumps(tr_sources or [], ensure_ascii=False)
            tr_llm_blob = json.dumps(tr_llm_reqs, ensure_ascii=False)
            tr_ask_ok = (
                st_tr_ask == 403
                and not tr_llm_reqs
                and MOCK_MEM_MARKER not in tr_src_blob
                and MOCK_MEM_MARKER not in tr_llm_blob
            )
            tr_ok = tr_no_mem_http and st_tr_kind == 403 and tr_no_mem_mcp and tr_ask_ok

            # 10c: source-restricted token
            src_tok = mint_temp_token(
                "xplat-srconly",
                ["project:read", "activity:read", "transcript:read"],
                sources=["nonexistent-only-source"],
            )
            src_hdr = {"Authorization": f"Bearer {src_tok}"}
            src_admin_hdr = {"Authorization": f"Bearer {src_tok}", "X-MemoBaton-Admin": "1"}
            st_src_mem, _, src_mem_obj, _ = http_json(base, "GET", "/api/memories?limit=50", headers=src_hdr)
            src_mem_items = ((src_mem_obj or {}).get("items") or []) if isinstance(src_mem_obj, dict) else []
            st_src_seg, _, src_seg_obj, _ = http_json(base, "GET", "/api/segments?limit=50", headers=src_hdr)
            src_seg_items = ((src_seg_obj or {}).get("items") or []) if isinstance(src_seg_obj, dict) else []
            st_src_sk, _, src_sk_obj, _ = http_json(
                base,
                "POST",
                "/api/skill/tools/recall",
                {"query": mem_search_term},
                headers=src_hdr,
            )
            src_sk_items = extract_recall_items(src_sk_obj)
            st_src_mcp, src_mcp_hdrs, src_mcp_raw = http_req(
                base,
                "POST",
                "/mcp",
                headers={
                    "Authorization": f"Bearer {src_tok}",
                    "Content-Type": "application/json",
                    "Accept": "application/json, text/event-stream",
                },
                body=json.dumps(
                    {
                        "jsonrpc": "2.0",
                        "id": 103,
                        "method": "tools/call",
                        "params": {"name": "recall", "arguments": {"query": mem_search_term}},
                    }
                ).encode("utf-8"),
            )
            src_mcp_obj = parse_mcp_payload(src_mcp_hdrs, src_mcp_raw) if st_src_mcp == 200 and src_mcp_raw else None
            src_mcp_items = extract_recall_items(src_mcp_obj)
            with mock_llm.lock:
                req_before_src = len(mock_llm.requests)
            st_src_ask, _, src_ask_obj, _ = http_json(
                base,
                "POST",
                "/api/admin/ask",
                {"question": neutral_question},
                headers=src_admin_hdr,
                timeout=45.0,
            )
            with mock_llm.lock:
                src_llm_reqs = list(mock_llm.requests[req_before_src:])
            src_ask_sources = (src_ask_obj or {}).get("sources") if isinstance(src_ask_obj, dict) else []
            src_llm_blob = json.dumps(src_llm_reqs, ensure_ascii=False)
            src_ok = (
                st_src_mem == 200
                and len(src_mem_items) == 0
                and st_src_seg == 200
                and len(src_seg_items) == 0
                and st_src_sk == 200
                and len(src_sk_items) == 0
                and st_src_mcp == 200
                and len(src_mcp_items) == 0
                and st_src_ask == 403
                and not src_llm_reqs
                and len(src_ask_sources or []) == 0
                and MOCK_MEM_MARKER not in src_llm_blob
            )

            ok10 = pos_ok and sys_ok and tr_ok and src_ok
            record(
                10,
                "P0-1 Category & source permissions (system:read, transcript:read, sources)",
                ok10,
                f"pos(st={st_pos_ask},llm_reqs={len(pos_llm_reqs)},hit_src={MOCK_MEM_MARKER in pos_src_blob},hit_llm={MOCK_MEM_MARKER in pos_llm_blob}) "
                f"sys(mem={st_sys_mem},seg={st_sys_seg},ask={st_sys_ask},mcp_denied={sys_mcp_denied},masked={sys_masked}) "
                f"tr(no_mem_http={tr_no_mem_http},kind_summary={st_tr_kind},no_mem_mcp={tr_no_mem_mcp},llm_reqs={len(tr_llm_reqs)},ask_clean={tr_ask_ok}) "
                f"src(mem={len(src_mem_items)},seg={len(src_seg_items)},skill={len(src_sk_items)},mcp={len(src_mcp_items)},llm_reqs={len(src_llm_reqs)},ask_src={len(src_ask_sources or [])})",
            )
        except Exception as exc:
            record(10, "P0-1 Category & source permissions (system:read, transcript:read, sources)", False, str(exc))
        finally:
            for tok_name in step10_tokens:
                try:
                    http_json(
                        base,
                        "POST",
                        "/api/admin/tokens/revoke",
                        {"name": tok_name},
                        headers=admin_hdr,
                    )
                except Exception:
                    pass

        # ------------------------------------------------------------------
        # Step 11: P0-3 Pagination >100 in isolated sub-DB
        # ------------------------------------------------------------------
        pag_dir = Path(tempfile.mkdtemp(prefix="memobaton-xplat-pag-"))
        pag_server = ServerHandle(bin_path, pag_dir, pick_free_port(), {"MEMOBATON_ORGANIZE_SETTLE_SECS": "60"})
        try:
            pair_env = os.environ.copy()
            pair_env.pop("MEMOBATON_EXISTING_CONSOLE_TOKEN", None)
            pair_env.pop("MEMOBATON_EXISTING_RECORDING_TOKEN", None)
            pair_env.pop("MEMOPHIN_EXISTING_CONSOLE_TOKEN", None)
            pair_env.pop("MEMOPHIN_EXISTING_RECORDING_TOKEN", None)
            p_res = subprocess.run(
                [str(bin_path), "--data-dir", str(pag_dir), "pair-local", "--json"],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                env=pair_env,
                timeout=15,
            )
            if p_res.returncode != 0:
                raise RuntimeError(f"sub-DB pair-local exit={p_res.returncode}")
            p_lines = [ln.strip() for ln in p_res.stdout.splitlines() if ln.strip()]
            pag_pair = json.loads(p_lines[-1])
            pag_token = str(pag_pair.get("console_token") or "")
            if not pag_token.startswith("lk_"):
                raise RuntimeError("sub-DB pair-local missing console_token")

            pag_marker = "PAGINATE2026"
            seeded = seed_many_memories(pag_dir / "memobaton.sqlite3", 125, pag_marker)
            pag_server.start(require_token=True)
            pag_base = pag_server.base_url
            pag_hdr = {"Authorization": f"Bearer {pag_token}"}

            def check_pages(path_prefix: str) -> tuple[bool, int, list[int], list[bool]]:
                seen_ids: set[str] = set()
                sizes: list[int] = []
                flags: list[bool] = []
                offsets = [0, 20, 40, 60, 80, 100, 120]
                for idx, off in enumerate(offsets):
                    sep = "&" if "?" in path_prefix else "?"
                    st, _, obj, _ = http_json(
                        pag_base,
                        "GET",
                        f"{path_prefix}{sep}limit=20&offset={off}",
                        headers=pag_hdr,
                    )
                    if st != 200 or not isinstance(obj, dict):
                        return False, len(seen_ids), sizes, flags
                    items = obj.get("items") or []
                    sizes.append(len(items))
                    flags.append(bool(obj.get("has_more")))
                    for it in items:
                        if isinstance(it, dict) and it.get("id") is not None:
                            seen_ids.add(str(it["id"]))
                    exp_more = idx < len(offsets) - 1
                    if bool(obj.get("has_more")) != exp_more:
                        return False, len(seen_ids), sizes, flags
                ok_sizes = sizes == [20, 20, 20, 20, 20, 20, 5]
                return (ok_sizes and len(seen_ids) == 125), len(seen_ids), sizes, flags

            list_ok, list_unique, list_sizes, list_flags = check_pages("/api/memories")
            srch_ok, srch_unique, srch_sizes, srch_flags = check_pages(f"/api/memories/search?q={pag_marker}")
            ok11 = seeded == 125 and list_ok and srch_ok
            record(
                11,
                "P0-3 Unified SQLite pagination >100 items (isolated sub-DB)",
                ok11,
                f"seeded={seeded} list(unique={list_unique},sizes={list_sizes},has_more={list_flags}) "
                f"search(unique={srch_unique},sizes={srch_sizes},has_more={srch_flags})",
            )
        except Exception as exc:
            record(11, "P0-3 Unified SQLite pagination >100 items (isolated sub-DB)", False, str(exc))
        finally:
            pag_server.stop()
            shutil.rmtree(pag_dir, ignore_errors=True)

    finally:
        server.stop()
        mock_llm.stop()
        if created_temp and not args.keep_data:
            shutil.rmtree(data_dir, ignore_errors=True)
        print_results(results, asr_mode, server.idle_rss_mb, server.peak_rss_mb)

    all_passed = len(results) == 11 and all(r.passed for r in results)
    return 0 if all_passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
