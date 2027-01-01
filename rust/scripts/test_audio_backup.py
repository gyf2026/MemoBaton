#!/usr/bin/env python3
"""H4 regression. Exercise a running server and restore without the original audio directory."""

import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import sqlite3
import tempfile
import time
import wave
from contextlib import closing

from verify_install_recovery import (
    ServerHandle,
    http_json,
    http_request,
    make_synthetic_pcm,
    pick_unused_port,
    resolve_default_binary,
    run_cli,
    verify_backup_no_secrets,
)


def pair(binary, data):
    result = run_cli(binary, ["--data-dir", str(data), "pair-local", "--json"])
    return json.loads(result.stdout)


def upload(url, identity, recording, expected=204):
    receipt, recorded_at, pcm = recording
    status, _, _ = http_request(
        url + "/api/recordings?client=phone", method="POST",
        headers={
            "Authorization": "Bearer " + identity["recording_token"],
            "X-MemoBaton-Instance-Id": identity["instance_id"],
            "Recording-Id": receipt,
            "Recorded-At-Ms": str(recorded_at),
            "Device-Now-Ms": str(recorded_at + 9000),
            "Content-Type": "application/octet-stream",
        },
        body=pcm,
    )
    assert status == expected, f"upload expected {expected}, got {status}"


def play(url, token, audio_id, expected=200, **extra):
    status, _, data = http_request(
        f"{url}/api/recordings/{audio_id}/audio",
        headers={"Authorization": "Bearer " + token, **extra},
    )
    assert status == expected, f"playback expected {expected}, got {status}"
    return data


def check_backup(binary, root):
    src, dst = root / "source", root / "restored"
    original = pair(binary, src)
    owner = original["console_token"]
    recorder = original["recording_token"]
    now = int(time.time() * 1000)
    # The device clock is 15 minutes fast. Without correction this upload is rejected.
    keep = ("a" * 24, now + 900_000 - 9000, make_synthetic_pcm(0.5))
    deleted = ("b" * 24, now - 6000, make_synthetic_pcm(0.25))

    with ServerHandle(binary, src, pick_unused_port()) as server:
        url = server.base_url
        for item in (keep, deleted):
            upload(url, original, item)
        with closing(sqlite3.connect(src / "memobaton.sqlite3")) as db:
            ids = dict(db.execute("SELECT recording_id, audio_id FROM recording_receipts"))
        active, removed = ids[keep[0]], ids[deleted[0]]
        source_wav = play(url, owner, active)
        with wave.open(io.BytesIO(source_wav), "rb") as wav:
            assert (wav.getnchannels(), wav.getsampwidth(), wav.getframerate()) == (1, 2, 16000)
            assert wav.readframes(wav.getnframes()) == keep[2]
        play(url, owner, removed)
        status, _ = http_json(f"{url}/api/recordings/{removed}", method="DELETE", token=owner, admin=True)
        assert status == 200
        play(url, owner, removed, 404)

        create = url + "/api/admin/backups/create"
        status, _ = http_json(create, method="POST", token=recorder, admin=True, payload={"include_audio": True})
        assert status == 403
        status, manifest = http_json(create, method="POST", token=owner, admin=True, payload={"include_audio": True})
        assert status == 200, f"full backup failed: {status} {manifest.get('code')}"
        assert manifest["includes_audio"] and not manifest["secrets_included"]
        assert manifest["counts"]["audio"] == 1 and manifest["counts"]["recording_receipts"] == 2
        snapshot = src / "backups" / manifest["filename"]
        assert hashlib.sha256(snapshot.read_bytes()).hexdigest() == manifest["sha256"]
        verify_backup_no_secrets(snapshot, snapshot.with_suffix(".meta.json"), [owner, recorder])
        status, verified = http_json(
            url + "/api/admin/backups/verify", method="POST", token=owner, admin=True,
            payload={"filename": snapshot.name},
        )
        assert status == 200 and verified["includes_audio"] and verified["checksum_matched"]
        print("PASS HTTP full backup and verify after clock correction, recorder denied, 1 WAV and 2 receipts")

        # Simulate an equal-length replacement before a second backup, preserving the WAV header.
        wav_path, = (src / "audio").glob("*.wav")
        silence = source_wav[:44] + bytes(len(keep[2]))
        assert len(silence) == len(source_wav) and silence != source_wav
        wav_path.write_bytes(silence)
        status, failed = http_json(create, method="POST", token=owner, admin=True, payload={"include_audio": True})
        assert status == 500 and failed["code"] == "backup_failed"
        assert list(snapshot.parent.glob("*.sqlite3")) == [snapshot]
        print("PASS replaced PCM refused before backup publication")

        # A recomputed WAV hash alone cannot prove that the audio matches the upload.
        invalid = root / "invalid.sqlite3"
        shutil.copy2(snapshot, invalid)
        with closing(sqlite3.connect(invalid)) as db:
            db.execute("UPDATE backup_wav SET wav = ?, sha256 = ?", (silence, hashlib.sha256(silence).hexdigest()))
            db.commit()
        rejected = root / "rejected"
        result = run_cli(binary, ["restore", "--from", str(invalid), "--to", str(rejected)], check=False)
        assert result.returncode != 0 and not rejected.exists()
        assert "invalid recording or receipt" in result.stderr
        print("PASS replaced PCM refused on restore despite recomputed WAV hash")

    # Transfer only the backup to a new location. A missing source cannot mask a restore failure.
    portable = root / snapshot.name
    shutil.copy2(snapshot, portable)
    shutil.copy2(snapshot.with_suffix(".meta.json"), portable.with_suffix(".meta.json"))
    src.rename(root / "disconnected")
    report = json.loads(run_cli(binary, ["restore", "--from", str(portable), "--to", str(dst)]).stdout)
    assert report["includes_audio"] and report["reauth_required"] and not report["secrets_restored"]
    assert report["instance_id"] == original["instance_id"]
    wav_files = list((dst / "audio").rglob("*.wav"))
    assert len(wav_files) == 1 and wav_files[0].read_bytes() == source_wav
    if os.name == "posix":
        assert wav_files[0].stat().st_mode & 0o077 == 0
    fresh = pair(binary, dst)
    with ServerHandle(binary, dst, pick_unused_port()) as server:
        url = server.base_url
        play(url, owner, active, 401)
        upload(url, original, keep, 401)
        # No upload under the new credentials until playback has succeeded.
        assert play(url, fresh["console_token"], active) == source_wav
        assert play(url, fresh["console_token"], active, 206, Range="bytes=44-107") == source_wav[44:108]
        print(f"PASS CLI restore, both old credentials denied, new owner plays {len(source_wav)} exact WAV bytes and range")
        play(url, fresh["console_token"], removed, 404)
        upload(url, fresh, deleted)
        play(url, fresh["console_token"], removed, 404)
    with ServerHandle(binary, dst, pick_unused_port()) as server:
        assert play(server.base_url, fresh["console_token"], active) == source_wav
        play(server.base_url, fresh["console_token"], removed, 404)
        assert list((dst / "audio").rglob("*.wav")) == wav_files
    print("PASS deleted recording remains absent after replay and restart")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin", type=Path)
    args = parser.parse_args()
    for key in list(os.environ):
        if key.startswith(("MEMOBATON_", "MEMOPHIN_")):
            del os.environ[key]
    os.environ["MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD"] = "1"
    os.environ["NO_PROXY"] = os.environ["no_proxy"] = "localhost,127.0.0.1"
    binary = args.bin.resolve() if args.bin else resolve_default_binary(Path(__file__).resolve().parents[2])
    with tempfile.TemporaryDirectory(prefix="memobaton-h4-") as work:
        check_backup(binary, Path(work))
