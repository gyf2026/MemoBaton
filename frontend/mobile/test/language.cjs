// Uses the isolated Rust fixture in frontend/web/test/mobile.cjs.
const assert = require("node:assert/strict");

module.exports = async function language(browser, base, post, owner) {
  const options = { locale: "fr-FR", viewport: { width: 320, height: 600 }, isMobile: true, hasTouch: true };
  const invite = await post("admin/pairing-links", {
    base_url: base, purpose: "mobile_client", management: true, name: "test-lang",
  });
  const page = await browser.newPage(options);
  page.setDefaultTimeout(5000);
  await page.goto(invite.url);
  await page.getByRole("button", { name: "Confirm pairing" }).tap();
  await page.locator(".mobileBrand").waitFor();
  assert.equal(await page.locator("html").getAttribute("lang"), "en");
  assert.equal(await page.locator("dialog[open]").count(), 0);
  await page.getByText("桌面端发来的需求", { exact: true }).first().waitFor();
  await checkErrors(page, false);
  await page.close();

  const { instance_id } = await fetch(base + "/api/instance").then(r => r.json());
  for (const mode of ["remote", "local"]) {
    const phone = await browser.newPage({ ...options, locale: "zh-CN" });
    phone.setDefaultTimeout(5000);
    await phone.addInitScript(({ base, owner, mode, instance_id }) => {
      if (location.origin !== base) return;
      const target = { id: mode, mode, baseUrl: base, label: "原名", runtime: mode === "local" ? "rust" : "remote" };
      window.calls = [];
      const pair = { ...target, mode: "remote", runtime: "remote", label: "Same hub" };
      const targets = mode === "local" ? [target, { ...pair, id: "one" }, { ...pair, id: "two" }] : [target];
      const queue = mode === "local" ? [
        { handle: "old", time: 1766660000000, target: "two", group: 1, current: false, busy: false },
      ] : [];
      window.removed = [];
      window.host = { instance_id, available: true, lan_urls: [], lan_state: "off", tailscale_mode: "off", tailscale_state: "off" };
      window.memobatonAndroid = {
        getNetworkState: () => JSON.stringify(window.host),
        setNetwork(action) {
          if (mode !== "local") throw Error("Native network action on remote hub");
          if (action === "funnel") Object.assign(window.host, {
            tailscale_mode: "funnel", tailscale_state: "needs_login", can_login: true,
          });
          return JSON.stringify(window.host);
        },
        getSystemLanguage: () => localStorage.getItem("testLanguage") || "en",
        setStatusBarColor: color => window.calls.push(color),
        openBackgroundSettings(page) {
          if (this !== window.memobatonAndroid) throw Error("Missing bridge receiver");
          window.calls.push(page);
        },
        getState: () => JSON.stringify({ mode, loopback_url: base, local_host_running: true, local_auth_ready: true,
          recording_queue_count: queue.length, recording_queue_current: 0,
          recording_queue_targets: queue.length ? { two: 1 } : {} }),
        pendingRecordings() {
          if (this !== window.memobatonAndroid) throw Error("Missing receiver");
          return JSON.stringify(queue);
        },
        discardPendingRecording(handle) {
          if (this !== window.memobatonAndroid || handle !== "old") throw Error("Unexpected deletion");
          window.removed.push(handle);
          if (window.removed.length === 1) return false; // Upload won the lease.
          queue.pop();
          return true;
        },
        triggerQueueDrain: () => window.removed.push("unexpected retry"),
        loadTargetsConfig: () => JSON.stringify({ activeTargetId: mode, targets }),
        getTargetToken: () => owner,
        proxyRequestAsync: async (id, payload) => {
          const { url, method, headers, body } = JSON.parse(payload);
          if (new URL(url).origin !== base) throw Error("Unexpected destination");
          let result;
          try {
            const r = await fetch(url, { method, headers, body, redirect: "error" });
            result = JSON.stringify({ status: r.status, headers: Object.fromEntries(r.headers), body: await r.text() });
          } catch {
            result = JSON.stringify({ status: 0, error: "network_error" });
          }
          dispatchEvent(new CustomEvent("memobaton:proxy", { detail: { id, result } }));
        },
      };
    }, { base, owner, mode, instance_id });
    await phone.goto(base + "/mobile/");
    await phone.locator(".mobileBrand").waitFor();
    const guide = phone.getByRole("dialog", { name: "Keep the local hub running" });
    if (mode === "local") {
      await guide.waitFor();
      assert.equal(await guide.locator("li").count(), 3);
      assert(await guide.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
      await guide.getByText("Open app info").tap();
      await guide.getByText("Open battery optimization").tap();
      await guide.getByText("Skip").tap();
      assert.deepEqual(await phone.evaluate(() => window.calls), ["#EAF1FB", "#C6D9FC", "app", "battery"]);
    }
    assert.equal(await guide.count(), 0);
    await checkErrors(phone, false);
    await phone.getByRole("heading", { name: "Agenda", exact: true }).waitFor();
    assert.equal(await phone.evaluate(() => window.calls.at(-1)), "#D6E9E5");
    await phone.getByRole("button", { name: "More", exact: true }).tap();
    await phone.locator(".mobileMenu").first().waitFor();
    assert(await phone.locator("main").evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    if (mode === "local") await checkQueue(phone, false);
    await checkPages(phone, false);
    await require("./public-access.cjs")(phone, mode, false);
    await phone.evaluate(() => localStorage.setItem("testLanguage", "zh"));
    await phone.reload();
    await phone.getByRole("button", { name: /切换记忆中心/ }).first().waitFor();
    assert.equal(await phone.locator("dialog[open]").count(), 0);
    await checkErrors(phone, true);
    if (mode === "local") {
      await phone.getByRole("button", { name: "更多", exact: true }).tap();
      await checkQueue(phone, true);
    }
    await checkPages(phone, true);
    await phone.locator(".mobileBrand").tap();
    const reopen = phone.getByRole("button", { name: "保持本机中心运行" });
    assert.equal(await reopen.count(), mode === "local" ? 1 : 0);
    if (mode === "local") {
      await reopen.tap();
      await phone.getByRole("button", { name: "完成", exact: true }).tap();
    }
    await phone.reload();
    await require("./public-access.cjs")(phone, mode, true);
    await phone.close();
  }
  console.log("PASS mobile languages, narrow pairing, local-only guide, reload, connection failures, recovery and HTTP errors");
};

async function checkErrors(page, zh) {
  const path = "**/api/todos*";
  let status = 0;
  const intercept = route => status
    ? route.fulfill({ status, json: { code: "test_failure" } })
    : route.abort("connectionrefused");
  await page.route(path, intercept);
  await page.locator(".phoneNav a[data-a=tasks]").tap();
  const alert = page.getByRole("alert").filter({ has: page.getByRole("button", { name: zh ? "重新读取" : "Reload" }) });
  await alert.filter({ hasText: zh ? "未连接到后端" : "Not connected to the backend" }).waitFor();
  for (const [code, message] of [
    [403, zh ? "权限不足" : "insufficient access"],
    [409, zh ? "记录已变化" : "Record changed"],
    [422, zh ? "请求失败" : "Request failed"],
  ]) {
    status = code;
    await alert.getByRole("button").tap();
    await alert.filter({ hasText: message }).waitFor();
  }
  await page.unroute(path, intercept);
  await alert.getByRole("button").tap();
  await page.getByText("手机回读待办", { exact: true }).first().waitFor();
  assert.equal(await alert.count(), 0);
}

async function checkPages(page, zh) {
  await page.locator(".mobileTop button").last().tap();
  await page.locator("input[name=query]").fill("手机回读待办");
  await page.getByText("手机回读待办", { exact: true }).first().waitFor();
  for (const section of ["library", "audio", "people", "devices", "system", "manage"]) {
    await page.locator(".phoneNav .allButton").tap();
    if (["library", "audio", "people"].includes(section)) await page.getByRole("button", { name: zh ? "页面设置" : "Page settings", exact: true }).tap();
    await page.locator(`.mobileMenu [data-a=${section}]`).tap();
    await page.locator(".mobileMenu").first().waitFor({ state: "detached" });
    assert(await page.locator("main").evaluate(el => el.scrollWidth <= el.clientWidth + 1), section);
  }
  await page.getByRole("button", { name: zh ? "智能整理设置" : "Organization settings" }).tap();
  await page.locator(".organizationList > details > summary").first().tap();
  await page.getByLabel(zh ? "选择接入点" : "Choose endpoint").waitFor();
  // The model status card is optional and Organization has no sticky scope note.
  const edge = await page.locator(".slots").evaluate(el => {
    return Math.floor(el.getBoundingClientRect().top - el.closest("main").getBoundingClientRect().top);
  });
  for (const y of [edge - 32, edge - 18, edge - 17, edge - 16, edge]) {
    await page.locator("main").evaluate((el, top) => el.scrollTop = top, y);
    for (const index of [1, 0]) {
      const button = page.locator(".slots button").nth(index);
      const box = await button.boundingBox();
      assert.equal(await page.locator("main").evaluate(el => el.scrollTop), y);
      assert(box.y >= (await page.locator("main").boundingBox()).y, "endpoint outside viewport at " + y);
      await page.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2);
      assert.equal(await button.getAttribute("aria-pressed"), "true");
    }
  }
  assert(await page.locator("main").evaluate(el => el.scrollWidth <= el.clientWidth + 1));
}

async function checkQueue(page, zh) {
  const open = page.getByRole("button", {name: zh ? /待补传录音 · 1/ : /Pending uploads · 1/});
  await open.tap();
  const panel = page.getByRole("dialog", {name: zh ? "待补传录音" : "Pending uploads"});
  await panel.getByText(zh ? "本设备待补传 1 · 当前绑定 0" : "Pending on this device 1 · Current pairing 0").waitFor();
  assert.equal(await panel.getByText(zh ? "立即补传" : "Retry upload").count(), 0);
  assert.equal(await page.locator(".voiceTimeline").count(), 0);
  const select = panel.locator("select");
  assert.equal(await select.isVisible(), false);
  await panel.locator("summary").tap();
  await select.selectOption("old");
  const selected = panel.locator("p").filter({hasText: "Same hub"});
  assert.match(await selected.innerText(), zh ? /配对 2/ : /Pairing 2/);
  assert(!/https?:|127\.0/.test(await panel.innerText()));
  assert(await panel.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
  const remove = panel.getByRole("button", {name: zh ? "删除本地待补传副本" : "Delete local pending copy"});
  page.once("dialog", d => d.dismiss());
  await remove.tap();
  assert.deepEqual(await page.evaluate(() => window.removed), []);
  if (zh) {
    page.once("dialog", d => d.accept());
    await remove.tap();
    await panel.getByText(/未删除。/).waitFor();
    await select.selectOption("old");
    page.once("dialog", d => d.accept());
    await remove.tap();
    await panel.getByText("本设备待补传 0 · 当前绑定 0").waitFor();
    assert.deepEqual(await page.evaluate(() => window.removed), ["old", "old"]);
  }
  await panel.getByRole("button", {name: zh ? "关闭" : "Close"}).tap();
  assert.equal(await open.count(), zh ? 0 : 1);
  await page.locator(".phoneNav [data-a=audio]").tap();
  await page.locator(".voiceTimeline").waitFor();
  assert.equal(await page.locator("dialog[open]").count(), 0);
  await page.getByRole("button", { name: zh ? "更多" : "More", exact: true }).tap();
}
