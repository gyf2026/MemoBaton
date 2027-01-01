import { it } from "node:test";
import assert from "node:assert/strict";
import { AndroidWebViewBridge, BrowserMockBridge } from "../src/bridge/nativeBridge.ts";

it("keeps host time across pause, interruption and WebView recreation", async () => {
  for (const status of ["recording", "paused", "interrupted", "idle"]) {
    const bridge = new AndroidWebViewBridge({
      getState: () => JSON.stringify({ recording_state: status, recording_elapsed_ms: 78012 }),
    });
    assert.equal((await bridge.device.recorder.getState()).elapsedSeconds, status === "idle" ? 0 : 78);
  }
});

it("binds sample commands to the selected instance and requires a review receipt", () => {
  const calls: string[][] = [];
  const bridge = new AndroidWebViewBridge({
    voiceSample(...args) {
      calls.push(args);
      return JSON.stringify({
        state: "submitted",
        elapsed_ms: 5000,
        pending_id: calls.length > 1 ? "pending" : "",
      });
    },
  });
  const sample = bridge.device.voiceSample!;
  assert.throws(() => sample("start", "id", ""), /未验证/);
  assert.throws(() => sample("upload", "id", "A"), /无法验证/);
  assert.equal(sample("status", "id", "A").pending_id, "pending");
  assert.deepEqual(calls, [
    ["upload", "id", "A"],
    ["status", "id", "A"],
  ]);
  assert.equal(new AndroidWebViewBridge({}).device.voiceSample, undefined);
});
it("reports the recording's original destination and queue losses after a target change", async () => {
  const bridge = new AndroidWebViewBridge({
    getState: () =>
      JSON.stringify({
        recording_state: "interrupted",
        active_target_id: "new",
        recording_target_id: "old",
        recording_target_url: "https://original.invalid",
        recording_evicted: 9,
        recording_disk_evicted: 3,
        recording_clips: 7,
      }),
  });
  const state = await bridge.device.recorder.getState();
  assert.equal(state.boundTargetId, "old");
  assert.equal(state.boundTargetUrl, "https://original.invalid");
  assert.equal(state.evictedClips, 9);
  assert.equal(state.diskEvictions, 3);
  assert.equal(state.uploadedClips, 7);
});

import { processingStatus } from "../src/voice/status.ts";
import type { ResourceJob } from "../src/sdk/index.ts";

it("separates receipt, queue and missing recognition dependencies", () => {
  const counts = { audio: 7, segments: 0, audio_transcription_queue: 7 };
  const plugins = { components: { transcription: { enabled: true, selected: true, installed: false } } };
  const failed = {
    feature: "recording",
    resource_id: "asr",
    updated_at: "2026-01-01",
    error: "libsherpa-onnx-c-api.dylib not found",
    status: "failed",
  } as ResourceJob;
  const status = processingStatus(counts, plugins, [failed]);
  assert.match(status!.backlog, /^待转写 7/);
  assert.match(status!.message, /缺少语音运行库/);
  assert.doesNotMatch(
    processingStatus(counts, plugins, [failed, { ...failed, updated_at: "2026-01-02", status: "running" }])!
      .message,
    /缺少/,
  );
  assert.equal(processingStatus(counts)?.message, "");
  assert.equal(processingStatus({ audio: 0 }), null);
});

it("keeps local pending recordings unavailable to browsers and older bridges", () => {
  for (const bridge of [new BrowserMockBridge({ initialQueuedClips: 1 }), new AndroidWebViewBridge({})]) {
    assert.equal(bridge.device.recorder.pendingRecordings, undefined);
    assert.equal(bridge.device.recorder.discardPendingRecording, undefined);
  }
});

it("forwards each manual recording action once to the native capture owner", async () => {
  const actions: string[] = [];
  const bridge = new AndroidWebViewBridge({
    getState: () => JSON.stringify({ recording_state: "recording" }),
    pauseRecording: () => { actions.push("pause"); return ""; },
    resumeRecording: () => { actions.push("resume"); return ""; },
    stopRecording: () => { actions.push("stop"); return ""; },
    triggerQueueDrain: () => { throw new Error("the native tail owns delivery"); },
  });
  await bridge.device.recorder.pause();
  await bridge.device.recorder.resume();
  await bridge.device.recorder.stop();
  assert.deepEqual(actions, ["pause", "resume", "stop"]);
});
