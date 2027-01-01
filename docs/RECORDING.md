# Voice, Voiceprints & Hardware

[中文版](RECORDING.zh-CN.md) · [Documentation](README.md) · [Getting Started](GETTING_STARTED.md)

Bring spoken decisions from meetings and daily conversations straight into your MemoBaton timeline — with offline queues, local transcription, speaker diarization, voiceprints, and click-to-replay audio.

Recording is completely **optional**. Your hub works normally without a microphone or speech model.

## Capture devices

| Device | Capabilities | Guide |
|---|---|---|
| **Android app** | Background recording, up to 12h rolling offline queue, automatic retry, and independent voice sample capture | [android/README.md](../android/README.md) |
| **macOS & Windows desktop companion** | Daily tray recording (CoreAudio / WASAPI), persistent offline queue, and 3–25s voice sample capture | [rust/desktop/README.md](../rust/desktop/README.md) |
| **ESP32 hardware (experimental)** | Reference firmware & voice-sample protocol for DIY pocket recorders | See [below](#esp32-hardware-experimental) |

## How the 4-stage pipeline works

Each stage runs independently — receiving audio does not guarantee a transcript or summary yet, so you can inspect and retry each stage on its own:

```mermaid
flowchart LR
  C["1. Capture & Offline Queue\n(Phone / Desktop / ESP32)"] --> T["2. Local / Opt-in Transcription\n(Sherpa ONNX or Cloud)"]
  T --> S["3. Speaker Diarization\n& Voiceprints"]
  S --> O["4. Optional Organization\n& Multi-Device Deduplication"]
```

1. **Capture & queue:** Clips are bound to the target hub and credential fingerprint. If you go offline or switch hubs, queued clips stay bound to their original hub and upload automatically once reachable.
2. **Transcription:** The hub processes queued audio with local Sherpa ONNX models (or an explicitly authorized cloud provider). Cloud re-transcription requires explicit consent each time.
3. **Speaker diarization & voiceprints:** Speech is segmented by speaker. Automatic labels can change between clips, so enroll a voiceprint when you want MemoBaton to recognize **Me** or a named person.
4. **Optional organization & timeline:** When a summary model is configured, MemoBaton groups transcripts into timeline chapters. Multiple devices recording the same time window are compared against original evidence before being deduplicated; uncertain matches remain side by side.

## Three-tier voice privacy

| Tier | Who can access it | How to enable |
|---|---|---|
| **Activity summaries** | Authorized assistants & paired clients | Grant `activity:read` for the relevant source |
| **Verbatim transcripts** | Only explicitly authorized assistants & owners | Toggle `transcript:read` (or **Include transcript text** in OAuth) |
| **Original audio playback** | **Owner and personal management devices only** | Click any transcript line → **Play segment** (never exposed to AI agents) |

## Voiceprints & segment replay

- **Register a voiceprint:** Open **Voice & people** in the console (or record a sample from Android / the desktop tray). Assign it explicitly to **Me** or another person. Identical PCM samples are deduplicated automatically.
- **Retrospective matching:** Once ready, the owner can confirm scanning historical unassigned segments; manually edited, confirmed, or pending-review segments are always protected.
- **Replay original audio:** In the Timeline or Voice view, select a device filter to inspect chapters it participated in, switch original-audio tabs per device, and click a segment to hear the exact recording.

## ESP32 hardware (experimental)

MemoBaton includes **reference source code and protocol documentation** for DIY ESP32 voice recorders (no prebuilt flashable firmware images are distributed in this repo):

- **[ESP32-C3 (xmini-c3 / ES8311)](../firmware/esp32c3-xmini-xx41/README.md):** Test firmware for onboard capture checks and press-and-hold voice sample uploads over USB/Wi-Fi.
- **[ESP32-S3 (xingzhi-cube 1.54 TFT)](../firmware/esp32s3-xingzhi-cube-1.54tft-wifi/README.md):** Porting reference patches, SD card offline caching, and `recover_clock.py` clock-recovery tool.
- **[ESP32 Voice Capture Protocol](esp32-voice-capture-protocol.md):** Raw 16 kHz mono PCM16 upload format (`POST /xiaozhi/recording/voice-sample`), auth headers, limits, and console confirmation flow.

> Note: Check the target board, partition table, and current [Rust API Contract](RUST_API_CONTRACT.md) before flashing or integrating custom hardware.

## Why hasn't my recording appeared yet?

1. **Check hub reception:** New hubs accept HTTP capture by default. Check **Sound settings** for global pause and per-device pause (both apply independently).
2. **Check the offline queue:** Keep the capture app running and its original pairing credential valid. Switching hubs does not redirect old queued clips. Do not clear app data while clips are waiting.
3. **Check transcription:** Verify the speech model is installed/ready and not paused by low power. Admins can retry failed items; owners can re-transcribe individual clips without overwriting manual edits.
4. **Check organization:** Confirm automatic organization is enabled, a model is configured, and the device isn’t paused. Without a generation model, you can still read all authorized transcripts directly.

<details>
<summary>Advanced reference: queue budgets, timeouts & multi-device reconciliation</summary>

| Stage | Current behavior |
|---|---|
| **Android background retry** | Shared budget of 8 clips / 20s soft limit per run across hubs. Requests a follow-up batch after ≥5s when progress is made and items remain (OS controls exact wakeup). |
| **Hub transcription worker** | Processes 1 job at a time, 2s idle poll, default 120s request budget. Failed items stay queued for retry. |
| **Voice organization** | Up to 12 segments per draft batch (6,000 chars typical; 4,000 for local providers). Default HTTP generation timeout 45s. Failure keeps progress pinned and backs off exponentially from 2s to 300s. |
| **Pause / stop boundary** | Manual pause or stop sends the tail clip (or an empty boundary marker) through the same queue. The hub prioritizes un-transcribed backlog up to that event and retries only failed un-transcribed clips still queued for that event. |
| **Cross-device deduplication** | Overlapping timestamps only nominate candidates. The model must compare original text from both sources and verify they describe the same scene; otherwise chapters stay separate. |
| **Historical voiceprint matching** | Runs only when confirmed by the owner; checks up to 8 candidates (~2s yield budget) per pass and skips manually edited or pending-review turns. |

See [RUST_API_CONTRACT.md](RUST_API_CONTRACT.md#recording-corrections-and-scene-memory) for exact endpoint and retry rules.

</details>
