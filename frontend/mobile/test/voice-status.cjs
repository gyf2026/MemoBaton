// Uses the isolated mobile.cjs server. The Android bridge maps the LAN target to loopback.
const assert = require("node:assert/strict");

module.exports = async function voiceStatus(browser, base, owner) {
  for (const mode of ["local", "remote"]) {
    const page = await browser.newPage({ locale: "zh-CN", viewport: { width: 390, height: 660 }, isMobile: true, hasTouch: true });
    page.setDefaultTimeout(5000);
    await page.addInitScript(({ mode, base, owner }) => {
      if (location.origin !== base) return;
      localStorage.setItem("memobaton:recorder:float", "no");
      const baseUrl = mode === "local" ? base : "http://192.168.7.22:19433";
      const target = { id: mode, mode, baseUrl, label: "Test", runtime: mode === "local" ? "rust" : "remote" };
      const state = { mode, loopback_url: base, local_host_running: true, local_auth_ready: true,
        recording_state: "recording", recording_clips: 0, recording_elapsed_ms: 1000 };
      window.updateRecorder = patch => {
        Object.assign(state, patch);
        window.dispatchEvent(new CustomEvent("memobaton:native-state", { detail: { reason: "recording_state" } }));
      };
      window.memobatonAndroid = {
        getState: () => JSON.stringify(state),
        getSystemLanguage: () => "zh",
        loadTargetsConfig: () => JSON.stringify({ activeTargetId: mode, targets: [target] }),
        getTargetToken: () => owner,
        async proxyRequestAsync(id, payload) {
          const { url, method, headers, body } = JSON.parse(payload);
          if (new URL(url).origin !== baseUrl) throw Error("Unexpected destination");
          const response = await fetch(base + url.slice(baseUrl.length), { method, headers, body, redirect: "error" });
          const result = JSON.stringify({ status: response.status, headers: Object.fromEntries(response.headers), body: await response.text() });
          dispatchEvent(new CustomEvent("memobaton:proxy", { detail: { id, result } }));
        },
      };
    }, { mode, base, owner });
    let reads = 0, pending = 1, hold, failed = false;
    await page.route("**/api/status", async route => {
      reads++;
      await hold;
      if (failed) return route.fulfill({ status: 503, json: { code: "offline" } });
      await route.fulfill({ json: { counts: { audio: pending, audio_transcription_queue: pending } } });
    });
    await page.goto(base + "/mobile/");
    const update = patch => page.evaluate(p => window.updateRecorder(p), patch);
    const progress = page.locator(".voiceProgress").first();
    await progress.getByText("待转写 1 段").waitFor();
    for (const selector of [".homeActivity .clips", ".voiceTimeline", "dialog .recControls"]) {
      if (selector === ".voiceTimeline") await page.locator(".phoneNav a[data-a=audio]").tap();
      if (selector.startsWith("dialog")) await page.locator(".recorderBar").tap();
      const anchor = page.locator(selector);
      await anchor.waitFor();
      await progress.getByText("待转写 " + pending + " 段").waitFor();
      const before = reads;
      const top = async () => Math.round((await anchor.boundingBox()).y);
      const y = await top();
      await update({ recording_queue_count: 1, recording_queue_current: 1, recording_uploading: 1 });
      if (selector.startsWith("dialog")) await page.locator(".streamLine").getByText(/正在上传/).waitFor();
      await update({ recording_uploading: 0, recording_error: "上传未完成", recording_elapsed_ms: 3000 });
      await page.locator(".recorderBar").getByText(/00:03/).waitFor();
      if (selector.startsWith("dialog")) await page.locator("dialog [role=alert]").getByText("上传未完成").waitFor();
      assert.equal(reads, before);
      assert.equal(await top(), y);
      let release;
      hold = new Promise(resolve => { release = resolve; });
      const request = page.waitForRequest("**/api/status");
      await update({ recording_queue_count: 0, recording_queue_current: 0, recording_error: "",
        recording_clips: pending, recording_elapsed_ms: 1000 });
      await request;
      assert.match(await progress.innerText(), new RegExp("待转写 " + pending + " 段"));
      assert.equal(await top(), y);
      pending++;
      release();
      await progress.getByText("待转写 " + pending + " 段").waitFor();
      assert.equal(reads, before + 1);
      assert.equal(await top(), y);
    }
    failed = true;
    await update({ recording_clips: pending });
    const dialog = page.getByRole("dialog");
    await dialog.getByText(/暂时无法核对中心处理状态/).waitFor();
    failed = false;
    await dialog.getByRole("button", { name: "刷新", exact: true }).tap();
    await dialog.getByText("待转写 " + pending + " 段").waitFor();
    await page.close();
  }
};
