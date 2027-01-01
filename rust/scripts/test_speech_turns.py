"""Opt-in, offline API regression with a real, licensed continuous A/B/A conversation.

Pass a directory of PCM16 mono 16 kHz WAV files: ABA.wav, AB.wav, A.wav
(AB + A must exactly reconstruct ABA), and independent enroll-A.wav.
Set MEMOBATON_SHERPA_LIB_DIR, MEMOBATON_ASR_MODEL_DIR and MEMOBATON_VOICEPRINT_MODEL.
No microphone, default database, browser credentials or remote service is used.
"""
import argparse
import array
import http.client
import json
import os
from pathlib import Path
import secrets
import socket
import shutil
import subprocess
import tempfile
import time
import wave
from datetime import datetime

SERVER = Path(__file__).resolve().parents[1] / "target/debug/memobaton-server"


def read_pcm(path):
    with wave.open(str(path), "rb") as wav:
        assert (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) == (16000, 1, 2)
        return wav.readframes(wav.getnframes())


def run(root, clips, first_change=None, report=None):
    env = {k: os.environ[k] for k in ("PATH", "MEMOBATON_SHERPA_LIB_DIR",
                                       "MEMOBATON_ASR_MODEL_DIR", "MEMOBATON_VOICEPRINT_MODEL")}
    if os.getenv("MEMOBATON_SEGMENTATION_MODEL"):
        env["MEMOBATON_SEGMENTATION_MODEL"] = os.environ["MEMOBATON_SEGMENTATION_MODEL"]
        assert Path(env["MEMOBATON_SEGMENTATION_MODEL"]).is_file()
    env["MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD"] = "1"
    # Install only the local ASR first. Use an isolated path to simulate late
    # arrival of the speaker asset without touching any existing model.
    vp = Path(root) / "speaker.onnx"
    model = env["MEMOBATON_VOICEPRINT_MODEL"]
    env["MEMOBATON_VOICEPRINT_MODEL"] = str(vp)
    command = [SERVER, "--data-dir", root]

    def token(name, scopes):
        return subprocess.check_output(command + ["token", "create", "--name", name, "--scopes",
                                                  scopes, "--client", name], env=env, text=True).strip()

    owner = token("console", "owner")
    recorder = token("recorder", "transcript:write")
    reader = token("viewer", "transcript:read,memory:cross_source")
    isolated = token("isolated", "transcript:read")
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    server = subprocess.Popen(command + ["--require-token", "--port", str(port)], env=env,
                              stdout=subprocess.DEVNULL)
    instance = {}

    def api(path, body=None, key=owner, headers=None, expected=200, method=None):
        binary = isinstance(body, bytes)
        auth = {"Authorization": "Bearer " + key, **instance, **(headers or {})}
        if key == owner:
            auth["X-MemoBaton-Admin"] = "1"
        if body is not None:
            auth["Content-Type"] = "application/octet-stream" if binary else "application/json"
            if not binary:
                body = json.dumps(body)
        con = http.client.HTTPConnection("127.0.0.1", port, timeout=90)
        try:
            con.request(method or ("GET" if body is None else "POST"), "/api/" + path, body, auth)
            response = con.getresponse()
            data = response.read()
            assert response.status == expected, (path, response.status, data[:300])
            return json.loads(data) if data else None
        finally:
            con.close()

    def wait_for(query):
        for _ in range(450):
            assert server.poll() is None
            try:
                result = query()
                if result:
                    return result
            except ConnectionRefusedError:
                pass
            time.sleep(0.2)
        raise AssertionError("Timeout waiting for local server or recognition")

    try:
        instance["X-MemoBaton-Instance-Id"] = wait_for(lambda: api("instance"))["instance_id"]
        prepared = api("admin/features/prepare", {"feature": "recording"})
        assert prepared["asr_ready"] and not prepared["voiceprint_ready"]
        assert not api("admin/voiceprint")["profiles"]
        base = int(time.time() * 1000) - 3600000
        api("recordings", clips["ABA"], recorder, {"recording-id": secrets.token_hex(12),
            "recorded-at-ms": str(base)}, expected=204)
        failure = wait_for(lambda: api("admin/transcription/failures")["items"])[0]
        assert failure["stage"] == "speaker"
        path = "segments?audio_id=" + str(failure["audio_id"])
        original = api(path)["items"]
        assert len(original) == 1 and original[0]["text"] and not original[0]["speaker_label"]
        retry = f"admin/transcription/{failure['audio_id']}/retry"
        assert api(retry, {})["queued"]
        wait_for(lambda: api("admin/transcription/failures")["items"])
        assert api(path)["items"] == original
        shutil.copyfile(model, vp)
        assert api("admin/features/prepare", {"feature": "recording"})["ready"]
        assert api(retry, {})["queued"]
        assert not api(retry, {})["queued"]
        wait_for(lambda: len(api(path)["items"]) == 3)
        assert [r["speaker_label"] for r in api(path)["items"]] == ["说话人 1", "说话人 2", "说话人 1"]
        print("ASR-only fallback, retry without duplicate text, late local speaker model passed", flush=True)
        layouts = [("ABA",), ("AB", "A")]
        if first_change:
            cut = first_change * 32
            clips["first"], clips["BA"] = clips["ABA"][:cut], clips["ABA"][cut:]
            layouts.insert(1, ("first", "BA"))
        if "MEMOBATON_SEGMENTATION_MODEL" in env:
            assert api("admin/voiceprint")["diarization_loaded"], "specialized engine was not loaded"
        history_path = path
        history = api(path)["items"]
        api("segments/" + str(history[0]["id"]), {"text":history[0]["text"], "speaker_label":"手动归属"}, method="PATCH")
        count = 1
        for named in (False, True):
            if named:
                receipt = api("recordings/voice-sample", clips["enroll-A"], recorder)
                api("admin/voiceprint/pending/" + receipt["pending_id"],
                    {"action": "confirm", "speaker_label": "A"})
                assert api(history_path)["items"][-1]["speaker_label"] != "A"
                cursor = None
                while True:
                    cursor = api("admin/voiceprint/history", {"confirm": True, "cursor": cursor})["next"]
                    if not cursor:
                        break
                wait_for(lambda: api(history_path)["items"][-1]["speaker_label"] == "A")
                revised = api(history_path)["items"]
                assert [r["speaker_label"] for r in revised] == ["手动归属", "说话人 2", "A"]
                assert [r["speaker_confirmed"] for r in revised] == [True, False, False]
                assert [(r["id"],r["text"]) for r in revised] == [(r["id"],r["text"]) for r in history]
                print("Historical re-identification preserved manual speaker, B, IDs and texts", flush=True)
            cases = list(layouts)
            if "one" in clips:
                cases.extend([("one",), ("kay",), ("overlap",)])
            for files in cases:
                base += 120000
                ts = base
                for name in files:
                    pcm = clips[name]
                    api("recordings", pcm, recorder, {"recording-id": secrets.token_hex(12),
                        "recorded-at-ms": str(ts)}, expected=204)
                    ts += len(pcm) // 32

                def completed():
                    rows = api("segments?limit=100", key=reader)["items"]
                    assert not api("admin/transcription/failures")["items"]
                    return rows if len(set(r["audio_id"] for r in rows)) >= count + len(files) else None

                rows = wait_for(completed)
                count += len(files)
                ids = sorted({r["audio_id"] for r in rows})[-len(files):]
                current = []
                for aid in ids:
                    path = "segments?audio_id=" + str(aid)
                    chunk = api(path, key=reader)["items"]
                    assert chunk == api(path)["items"]
                    assert api(path, key=isolated)["items"] == []
                    assert all(r["audio_id"] == aid for r in chunk)
                    current.extend(chunk)
                labels = [r["speaker_label"] for r in current]
                times = [round(datetime.fromisoformat(r["started_at"].replace("Z", "+00:00")).timestamp()
                               - base / 1000, 2) for r in current]
                print("enrolled", named, files, labels, times, [len(r["text"]) for r in current], flush=True)
                if report:
                    report.write(json.dumps(dict(enrolled=named, layout=files, turns=[
                        dict(text=r["text"], label=r["speaker_label"]) for r in current
                    ]), ensure_ascii=False) + "\n")
                if files[0] in {"kay", "overlap"}:
                    # A marker is not proof the decoder heard both voices.
                    # Report the second utterance separately from attribution.
                    primary = "A" if named else "说话人 1"
                    assert len(labels)==3 and labels[0]==labels[2]==primary
                    assert labels[1].startswith("说话人待确认")
                    if files[0]=="kay":
                        assert abs(times[1]-6.56)<.35
                        assert "kay" in current[1]["text"].lower()
                    else:
                        assert "重叠" in labels[1] and abs(times[1]-7.9)<.35
                        assert not current[1]["speaker_confirmed"]
                        assert "this year" in current[1]["text"].lower()
                        print("overlap second voice decoded:", any(
                            w.strip(".,!?").lower() == "mm" for w in current[1]["text"].split()), flush=True)
                    assert all(r["text"].strip() for r in current)
                    assert api("admin/voiceprint")["diarization_loaded"]
                    assert api("instance")["instance_id"] == instance["X-MemoBaton-Instance-Id"]
                    continue
                if files == ("one",):
                    primary = "A" if named else "说话人 1"
                    assert labels == [primary, "说话人待确认（重叠）", primary]
                    assert not current[1]["speaker_confirmed"] and "okay" in current[1]["text"].lower()
                    assert abs(times[1] - 4.12) < .35 and abs(times[2] - 5.2) < .35
                    continue
                assert labels == (["A", "说话人 1", "A"] if named else ["说话人 1", "说话人 2", "说话人 1"])
                assert all(not r["speaker_confirmed"] and r["text"].strip() for r in current)
                if first_change:
                    assert abs(times[1] - first_change / 1000) < 0.6
                assert abs(times[2] - len(clips["AB"]) / 32000) < 0.6
                assert len(api("admin/voiceprint")["profiles"]) == int(named)
                if files == ("AB", "A"):
                    retry_id = ids[0]
        aid = retry_id
        path = "segments?audio_id=" + str(aid)
        api(f"recordings/{aid}/retranscribe", {"provider": "local"})
        rows = api(path)["items"]
        assert [r["speaker_label"] for r in rows] == ["A", "说话人 1"]
        api("segments/" + str(rows[0]["id"]), {"text": "manual correction"}, method="PATCH")
        api(f"recordings/{aid}/retranscribe", {"provider": "local"}, expected=409)
        assert api(path)["items"][0]["text"] == "manual correction"
        if "three" in clips:
            for i,name in enumerate(["我","小王","美佳"]):
                receipt = api("recordings/voice-sample", clips[str(i+8)], recorder)
                api("admin/voiceprint/pending/"+receipt["pending_id"],
                    {"action":"confirm", "speaker_label":name})
            newest = max(r["id"] for r in api("segments?limit=100",key=reader)["items"])
            api("recordings", clips["three"], recorder, {"recording-id":secrets.token_hex(12),
                "recorded-at-ms":str(base+120000)},expected=204)
            meeting=wait_for(lambda: [r for r in api("segments?limit=100",key=reader)["items"] if r["id"]>newest])
            meeting.sort(key=lambda r:r["id"])
            assert [r["speaker_label"] for r in meeting]==["我","小王","我","美佳","小王","我"]
            assert "周五" in meeting[2]["text"] and "读书会" in meeting[3]["text"]
            assert "周五" not in meeting[3]["text"]
            print("Three-person meeting, correction belongs to original speaker",flush=True)
        api("admin/plugins/transcription/disable", {})
        for plugin in ("transcription", "voiceprint"):
            info = api("admin/plugins")["components"][plugin]
            assert not info["enabled"] and not info["loaded"] and not info["running_workers"]
        assert not api("recordings/prepare", {}, recorder)["transcription_enabled"]
        assert api(path)["items"][0]["text"] == "manual correction"
        assert len(api("admin/voiceprint")["profiles"]) == (4 if "three" in clips else 1)
        print("Protected edits, resource release and recording-only reconnect passed")
    finally:
        server.terminate()
        server.wait(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("--report", type=argparse.FileType("x", encoding="utf-8"))
    parser.add_argument("--quiet", action="store_true", help="Test at one quarter of the PCM amplitude")
    parser.add_argument("--interruptions", type=Path, help="Directory of AMI one/kay/overlap WAV extracts")
    parser.add_argument("--meeting", type=Path, help="Three-person fixture directory with three.wav and enrollment 8,9,10.wav")
    args = parser.parse_args()
    source = args.source
    clips = {k: read_pcm(source / (k + ".wav")) for k in ("ABA", "A", "AB", "enroll-A")}
    assert clips["AB"] + clips["A"] == clips["ABA"]
    if args.interruptions:
        assert os.getenv("MEMOBATON_SEGMENTATION_MODEL")
        clips.update({name: read_pcm(args.interruptions / (name+".wav")) for name in ("one","kay","overlap")})
    if args.meeting:
        clips.update({key: read_pcm(args.meeting / (key + ".wav")) for key in ("three","8","9","10")})
    if args.quiet:
        clips = {key: array.array("h", (round(x/4) for x in array.array("h", pcm))).tobytes()
                 for key, pcm in clips.items()}
    with tempfile.TemporaryDirectory(prefix="mb-speech-") as root:
        timeline = source / "timeline.json"
        change = None
        if timeline.exists():
            turns = json.loads(timeline.read_text())["ABA.wav"]["turns_ms"]
            change = (turns[0][2] + turns[1][1]) // 2
        run(root, clips, change, args.report)
