// Same isolated test harness and synthetic speech inputs as the Web regression tests.
const assert = require("node:assert/strict");
const { DatabaseSync } = require("node:sqlite");

module.exports = async function checkVoice(page, { base, owner, device, dbPath, screenshot }) {
  const { instance_id } = await fetch(base + "/api/instance").then((r) => r.json());
  const pcm = Buffer.alloc(4 * 32000);
  for (let i = 0; i < pcm.length / 2; i++)
    pcm.writeInt16LE(Math.round(1800 * Math.sin((2 * Math.PI * 220 * i) / 16000)), 2 * i);
  // Keep recognition off. This tests real audio storage/playback, not ASR accuracy.
  const disable = await fetch(base + "/api/admin/plugins/transcription/disable", {
    method: "POST",
    headers: {
      Authorization: "Bearer " + owner,
      "X-MemoBaton-Admin": "1",
      "Content-Type": "application/json",
    },
    body: "{}",
  });
  assert.equal(disable.status, 200);
  const time = new Date().toISOString();
  const audio = await fetch(base + "/api/recordings?client=phone", {
    method: "POST",
    headers: {
      Authorization: "Bearer " + device,
      "Content-Type": "application/octet-stream",
      "X-MemoBaton-Instance-Id": instance_id,
      "Recording-Id": "ab".repeat(12),
      "Recorded-At-Ms": String(Date.now()),
    },
    body: pcm,
  });
  assert.equal(audio.status, 204);
  const db = new DatabaseSync(dbPath);
  let audioId;
  try {
    const row = db.prepare("SELECT id,source_id FROM audio ORDER BY id DESC LIMIT 1").get();
    audioId = row.id;
    db.prepare(
      "INSERT INTO segments(id,source_id,audio_id,started_at,ended_at,text,speaker_label,speaker_confirmed) VALUES(101,?,?,?,?,?,'说话人 1',0)",
    ).run(row.source_id, row.id, time, time, "测试转写");
  } finally {
    db.close();
  }
  const result = await fetch(base + "/api/recordings/voice-sample", {
    method: "POST",
    headers: {
      Authorization: "Bearer " + device,
      "Content-Type": "application/octet-stream",
      "X-MemoBaton-Instance-Id": instance_id,
    },
    body: pcm,
  });
  assert.equal(result.status, 200);
  const receipt = await result.json();
  assert(receipt.pending_id);
  await page.locator(".phoneNav").getByText("语音", { exact: true }).tap();
  const main = page.locator("main");
  const clip = main.locator(".event .line").filter({ hasText: "测试转写" });
  await clip.waitFor();
  assert.equal(await main.getByText("用本机录音").count(), 0);
  const alerts = page.getByLabel("语音提醒 1 条");
  await alerts.waitFor();
  assert.equal(await main.getByText(/中心已收到/).count(), 0);
  await main.getByText(/语音识别已关闭/).waitFor();
  await screenshot("voice-timeline");
  await clip.tap();
  const dialog = page.getByRole("dialog");
  await dialog.getByText("说话人 1", { exact: true }).waitFor();
  assert.equal(await dialog.getByText("自动识别", { exact: true }).count(), 0);
  await dialog.getByText("播放录音").tap();
  await page.locator("dialog audio").evaluate(async (el) => {
    el.muted = true;
    await el.play();
  });
  await page.waitForFunction(() => document.querySelector("dialog audio")?.currentTime > 0.1);
  assert.equal(await page.locator("dialog audio").evaluate((el) => el.duration), 4);
  await screenshot("voice-play");
  await dialog.getByText("收起音频").tap();
  await require("../../shared/test/longRecording.cjs")(page,dbPath,audioId,true);
  await dialog.getByText("校对转写").tap();
  await dialog.getByLabel("确认本段说话人").fill("我");
  await dialog.getByLabel("校对转写").fill("已校对片段");
  await screenshot("voice-edit");
  await dialog.getByRole("button", { name: "保存", exact: true }).tap();
  await main.locator(".event .line").filter({ hasText: "已校对片段" }).waitFor();
  const read = async (path) =>
    fetch(base + "/api/" + path, { headers: { Authorization: "Bearer " + owner } }).then((r) => r.json());
  const corrected = (await read("segments?audio_id=" + audioId)).items[0];
  assert.equal(corrected.text, "已校对片段");
  assert.equal(corrected.speaker_label, "我");
  assert.equal(corrected.speaker_confirmed, true);
  assert.equal(corrected.text_corrected, true);
  assert.equal(corrected.original_text, "测试转写");
  await main.locator(".event .line").filter({ hasText: "已校对片段" }).tap();
  await dialog.getByText("查看原文", { exact: true }).tap();
  await dialog.getByText("测试转写", { exact: true }).waitFor();
  await screenshot("voice-original");
  await dialog.getByRole("button", { name: "关闭", exact: true }).tap();
  await alerts.tap();
  await page.locator(".pending-entry").tap();
  await page.getByText("试听并确认").tap();
  await page.locator("dialog audio").evaluate(async (el) => {
    el.muted = true;
    await el.play();
  });
  await page.waitForFunction(() => document.querySelector("dialog audio")?.currentTime > 0.1);
  assert.equal(await page.locator("dialog audio").evaluate((el) => el.duration), 4);
  for (const [width, height] of [
    [320, 640],
    [390, 844],
    [844, 390],
    [820, 1180],
  ]) {
    await page.setViewportSize({ width, height });
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
    );
    await screenshot("voice-pending-" + width);
    const overlap = await page
      .locator("dialog[open]")
      .last()
      .evaluate((e) => e.scrollWidth - e.clientWidth);
    assert(overlap <= 1, "Voice sample overflow at " + width + " by " + overlap);
  }
  await page.setViewportSize({ width: 390, height: 844 });
  assert.equal((await read("admin/voiceprint/pending")).items[0].id, receipt.pending_id);
  await page.getByRole("dialog", { name: "待确认声纹" }).getByRole("button", { name: "关闭" }).tap();
  await page.getByRole("dialog", { name: "语音提醒" }).getByRole("button", { name: "关闭" }).tap();
  await page.getByRole("button", { name: "声音设置", exact: true }).tap();
  const toggle = page.getByRole("switch", { name: "语音识别", exact: true });
  await toggle.waitFor();
  assert.equal(await page.getByRole("switch", { name: "说话人区分" }).count(), 0);
  const initial = (await read("admin/plugins")).components;
  for (const enabled of [true, false]) {
    await toggle.tap();
    await page.locator('.speech-settings [aria-label="语音识别"][aria-checked="' + enabled + '"]').waitFor();
    const plugins = (await read("admin/plugins")).components;
    assert.equal(plugins.transcription.enabled, enabled);
    assert.equal(plugins.voiceprint.enabled, enabled);
    assert.equal(plugins.mic.enabled, initial.mic.enabled);
    if (enabled) await screenshot("voice-settings");
  }
  console.log("Voice review, playback, correction, speaker confirmation and unified speech controls passed.");
  // Only the device bridge is simulated. The isolated server decides actual scopes,
  // returns the prompt and rejects access outside the recorder credential.
  await page.addInitScript(
    ({ device, instance_id, origin }) => {
      if (location.origin !== origin) return;
      const target = {
        id: "record-test",
        instanceId: instance_id,
        mode: "remote",
        runtime: "remote",
        baseUrl: origin,
        label: "录音端",
      };
      const state = { active_target_id: target.id, recording_state: "idle", recording_elapsed_ms: 0 };
      window.voiceRequests = [];
      window.micAsks = 0;
      let granted = false;
      Object.assign(state, {
        recording_queue_count: 2,
        recording_queue_targets: { other: 1, [target.id]: 1 },
        recording_queue_current: 1,
      });
      window.memobatonAndroid = {
        getState: () => JSON.stringify(state),
        getTargetToken: () => device,
        loadTargetsConfig: () => JSON.stringify({ activeTargetId: target.id, targets: [target] }),
        requestMicPermission: () => {
          window.micAsks++;
          setTimeout(() => {
            granted = true;
            dispatchEvent(new CustomEvent("memobaton:native-state", { detail: { reason: "permission" } }));
          }, 100);
          return "pending";
        },
        checkMicPermission: () => (granted ? "granted" : "prompt"),
        startLocalHost: () => {
          throw Error("Remote mode started local Core");
        },
        startRecording: () => {
          state.recording_state = "recording";
          state.recording_elapsed_ms = 4400;
        },
        pauseRecording: () => {
          state.recording_state = "paused";
        },
        resumeRecording: () => {
          state.recording_state = "recording";
        },
        stopRecording: () => {
          state.recording_state = "idle";
        },
        voiceSample: (action, id, instance) => {
          if (id !== target.id || instance !== instance_id) throw Error("Wrong target");
          return JSON.stringify({ state: "idle", elapsed_ms: 0 });
        },
        proxyRequestAsync: async (id, payload) => {
          const { url, method, headers, body } = JSON.parse(payload);
          if (new URL(url).origin !== origin) throw Error("Off-origin request");
          window.voiceRequests.push(new URL(url).pathname);
          const res = await fetch(url, { method, headers, body, redirect: "error" });
          const result = JSON.stringify({
            status: res.status,
            headers: Object.fromEntries(res.headers),
            body: await res.text(),
          });
          dispatchEvent(new CustomEvent("memobaton:proxy", { detail: { id, result } }));
        },
      };
    },
    { device, instance_id, origin: new URL(page.url()).origin },
  );
  await page.reload();
  await page.locator(".onlyMic").waitFor();
  const tap = (label) => page.getByRole("button", { name: label, exact: true }).tap();
  await screenshot("voice-bridge-only");
  assert.equal(await page.evaluate(() => window.micAsks), 0);
  await page.getByText(/远程录音会自动补传/).waitFor();
  assert.equal(await page.getByText("立即补传").count(), 0);
  await tap("立即录音");
  assert.equal(await page.evaluate(() => window.micAsks), 1);
  await page.getByText("00:04", { exact: true }).waitFor();
  await tap("停止录音");
  await page.getByRole("button", { name: /录入声纹/ }).tap();
  await page.getByText(/清晨的风吹过街角/).waitFor();
  await screenshot("voice-bridge-prompt");
  await tap("关闭");
  await tap("切换记忆中心");
  await tap("返回");
  await page.locator(".onlyMic").waitFor();
  assert.equal(await page.locator(".phoneNav").count(), 0);
  assert.equal(await page.getByText("退出仅录音").count(), 0);
  const requested = await page.evaluate(() => window.voiceRequests);
  assert(!requested.some((path) => /^\/api\/(admin|memories|todos|projects)/.test(path)));
  console.log("Recorder-only permissions on real Core with simulated Android bridge passed.");
};
