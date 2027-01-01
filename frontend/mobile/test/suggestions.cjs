// Exercise both production bundles with real auth, project reads and a controlled voice review API.
const assert = require("node:assert/strict");
module.exports = async function suggestions(browser, base, post, owner) {
  await verify(true, "pair");
  for (const mobile of [true, false]) {
    for (const mode of ["narrow", "switch", "timeout"]) await verify(mobile, mode);
  }
  async function verify(mobile, mode) {
    const page = await browser.newPage({
      locale: "zh-CN",
      viewport: mobile ? { width: 360, height: 760 } : { width: 1400, height: 840 },
      isMobile: mobile,
      hasTouch: mobile,
    });
    const press = (button) => (mobile ? button.tap() : button.click());
    page.setDefaultTimeout(5000);
    const errors = [],
      reviews = [],
      edits = [];
    page.on("pageerror", (e) => errors.push(e.message));
    const item = {
      origin: "voice",
      id: "pending",
      segment_id: 71,
      memory_id: "m:9",
      title: "交接文档",
      quote: "明天记得整理文档",
      source: "phone",
      time: null,
      speaker_label: "我",
      speaker_confirmed: false,
      audio_id: 8,
      has_audio: true,
      start_seconds: 1,
    };
    let release;
    const held = new Promise((resolve) => {
      release = resolve;
    });
    let stage = mode === "narrow" ? 0 : 4,
      narrowed = false,
      audioReads = 0;
    await page.route("**/*", async (route) => {
      const req = route.request(),
        url = new URL(req.url());
      if (url.origin !== base) return route.abort();
      if (narrowed && url.pathname === "/api/context/get_my_permissions") {
        const response = await route.fetch();
        const identity = await response.json();
        await held;
        if (mode === "narrow" || mode === "pair") identity.scopes = ["memory:read", "transcript:write"];
        if (mode === "switch") identity.source += "-other";
        return route.fulfill({ json: identity });
      }
      if (url.pathname === "/api/todos" && req.method() === "GET") {
        const items =
          stage === 3
            ? [{ id: "t", title: "已确认事项", version: 1, status: "open", voice_review_required: true }]
            : [];
        return route.fulfill({
          json: { count: items.length, items, suggestions: stage !== 3 ? [item] : [] },
        });
      }
      if (url.pathname === "/api/recordings/8/audio") {
        audioReads++;
        assert(req.headers().authorization);
        const wav = Buffer.alloc(32044);
        wav.write("RIFF");
        wav.writeUInt32LE(wav.length - 8, 4);
        wav.write("WAVEfmt ", 8);
        wav.writeUInt32LE(16, 16);
        wav.writeUInt16LE(1, 20);
        wav.writeUInt16LE(1, 22);
        wav.writeUInt32LE(8000, 24);
        wav.writeUInt32LE(16000, 28);
        wav.writeUInt16LE(2, 32);
        wav.writeUInt16LE(16, 34);
        wav.write("data", 36);
        wav.writeUInt32LE(32000, 40);
        return route.fulfill({ body: wav, contentType: "audio/wav" });
      }
      if (url.pathname === "/api/todos/suggestions") {
        if (stage === 4) return route.fulfill({ status: 403, json: { code: "not_allowed" } });
        reviews.push(req.postDataJSON());
        stage++;
        if (stage === 2) return route.fulfill({ status: 409, json: { code: "stale" } });
        return route.fulfill({ json: { ok: true, todo_id: "one", project_id: "album" } });
      }
      if (url.pathname === "/api/segments") {
        assert.equal(url.searchParams.get("audio_id"), "8");
        return route.fulfill({
          json: {
            items: [
              { id: 71, audio_id: 8, text: "其他端新转写", speaker_label: "别人", speaker_confirmed: true },
            ],
          },
        });
      }
      if (url.pathname === "/api/segments/71") {
        assert.equal(req.headers()["x-memobaton-admin"], "1");
        if (stage === 4) {
          narrowed = true;
          return route.fulfill({ status: 403, json: { code: "forbidden" } });
        }
        edits.push(req.postDataJSON());
        if (edits.length === 1) return route.fulfill({ status: 409, json: { code: "conflict" } });
        stage++;
        return route.fulfill({ json: { ok: true } });
      }
      if (url.pathname === "/api/todos/t") {
        edits.push(req.postDataJSON());
        stage++;
        return route.fulfill({ json: { ok: true } });
      }
      return route.continue();
    });
    if (mobile) {
      const link = await post("admin/pairing-links", owner, {
        base_url: base,
        purpose: "mobile_client",
        management: true,
        name: "touch-review-" + mode,
      });
      await page.goto(link.url);
      await press(page.getByRole("button", { name: "确认配对", exact: true }));
    } else {
      await page.goto(base);
      await page.locator("[name=token]").fill(owner);
      await press(page.getByRole("button", { name: "连接", exact: true }));
    }
    let replacement, claims = 0;
    if (mode === "pair") {
      replacement = await post("admin/pairing-links", owner, {
        base_url: base,
        purpose: "mobile_client",
        management: true,
        name: "touch-replacement",
      });
      const secret = new URLSearchParams(new URL(replacement.url).hash.slice(1)).get("pair");
      assert(secret);
      page.on("console", (msg) => {
        if (msg.text().includes(secret)) errors.push("pairing secret in console");
      });
      page.on("request", (req) => {
        if (req.url().includes(secret)) errors.push("pairing secret in request URL");
        if (new URL(req.url()).pathname === "/api/pair/claim") claims++;
      });
      await page.locator(".phoneNav [data-a=tasks]").tap();
    }
    const card = page.locator("main .voiceSuggestion").first();
    if (mode === "narrow") {
      await press(card.locator("summary"));
      await press(card.getByText("播放录音"));
      await page.waitForFunction(
        () => document.querySelector("main .voiceSuggestion audio")?.currentTime === 1,
      );
      assert.equal(await card.getByText(/删除录音|云端重新识别/).count(), 0);
      assert(
        await card.evaluate(
          (el) => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth,
        ),
      );
      await card.getByLabel("待办标题").fill("提交文档");
      await card.getByLabel("分享范围").selectOption("album");
      await press(card.getByText("确认并分享标题"));
      await page
        .getByText(/已加入项目「隔离相册」/)
        .first()
        .waitFor();
      assert.deepEqual(reviews[0], {
        id: item.id,
        action: "confirm",
        project_id: "album",
        title: "提交文档",
      });
      await card
        .getByText(/说话人待确认/)
        .first()
        .waitFor();
      await card.getByLabel("待办标题").fill("仍需核对的标题");
      await press(card.getByText("确认为待办"));
      await card.getByText("刷新建议").waitFor();
      assert(await card.getByText("确认为待办").isDisabled());
      assert(await card.getByText("忽略建议").isDisabled());
      assert.equal(await card.getByLabel("待办标题").inputValue(), "仍需核对的标题");
      await press(card.getByText("刷新建议"));
      assert.deepEqual(reviews[1], { id: item.id, action: "confirm", title: "仍需核对的标题" });
      await card.getByText(/最新建议/).waitFor();
      assert.equal(await card.getByLabel("待办标题").inputValue(), "仍需核对的标题");
      if (
        !(await card
          .locator("details")
          .first()
          .evaluate((el) => el.open))
      )
        await press(card.locator("summary"));
      await press(card.getByText("校对转写"));
      assert.equal(await card.getByText("确认为待办").count(), 0);
      await card.getByLabel("校对转写").fill("明天整理相册");
      await card.getByLabel("确认本段说话人").fill("同事");
      await press(card.getByRole("button", { name: "保存" }));
      await card.getByText("刷新本段").waitFor();
      assert(await card.getByRole("button", { name: "保存" }).isDisabled());
      await press(card.getByText("刷新本段"));
      await card.getByText(/最新转写「其他端新转写」/).waitFor();
      assert.equal(await card.getByLabel("校对转写").inputValue(), "明天整理相册");
      assert.equal(await card.getByLabel("确认本段说话人").inputValue(), "同事");
      assert.equal(edits.length, 1);
      await press(card.getByRole("button", { name: "保存" }));
      await page
        .getByText(/旧建议已失效/)
        .first()
        .waitFor();
      assert.deepEqual(edits[0].expected, {
        text: item.quote,
        speaker_label: "我",
        speaker_confirmed: false,
      });
      assert.equal(edits[0].speaker_label, "同事");
      await press(page.locator("main .tasktext").filter({ hasText: "待核对" }).first());
      await press(page.getByText("核对并保存"));
      await page.locator(".todo-editor").waitFor({ state: "hidden" });
      assert.deepEqual(edits[1].expected, {
        text: "其他端新转写",
        speaker_label: "别人",
        speaker_confirmed: true,
      });
      assert.equal(edits[2].title, "已确认事项");
      await card.getByLabel("待办标题").fill("仍有权限的草稿");
      await press(card.getByText("确认为待办"));
      await card.getByText(/身份失效或权限不足/).waitFor();
      assert.equal(await card.getByLabel("待办标题").inputValue(), "仍有权限的草稿");
    }
    await press(card.locator("summary"));
    await press(card.getByText("播放录音"));
    const beforeHide = await card.locator("audio").elementHandle();
    await page.evaluate(() => window.dispatchEvent(new Event("pagehide")));
    await card.locator("audio").waitFor({ state: "detached" });
    assert(await beforeHide.evaluate((el) => el.paused && !el.getAttribute("src")));
    await press(card.getByText("播放录音"));
    const player = await card.locator("audio").elementHandle();
    await player.evaluate(async (el) => {
      el.muted = true;
      el.loop = true;
      await el.play();
      window.oldUrl = el.src;
    });
    const reads = audioReads;
    await press(card.getByText("校对转写"));
    await card.getByLabel("校对转写").fill("受限草稿");
    const checking = page.waitForRequest((req) => narrowed && req.url().endsWith("/get_my_permissions"));
    await press(card.getByRole("button", { name: "保存" }));
    await checking;
    assert.equal(await card.count(), 0);
    assert(await player.evaluate((el) => el.paused && !el.getAttribute("src")));
    if (replacement) {
      await page.waitForTimeout(400);
      await page.evaluate((hash) => {
        location.hash = hash;
      }, new URL(replacement.url).hash);
      await page.waitForTimeout(2000);
      assert.deepEqual(errors, []);
      assert(!new URL(page.url()).hash);
    } else await page.waitForTimeout(1000);
    assert.equal(await page.locator("audio, .voiceSuggestion, .utter").count(), 0);
    assert.deepEqual(await player.evaluate((el) => [el.paused, el.getAttribute("src"), el.readyState]), [
      true,
      null,
      0,
    ]);
    assert.equal(
      await page.evaluate(async () =>
        fetch(window.oldUrl).then(
          () => true,
          () => false,
        ),
      ),
      false,
    );
    const signedOut = page.getByText(/授权已失效或中心已更换|授权已撤销、范围变化/).first();
    if (mode === "timeout") await signedOut.waitFor({ timeout: 10000 });
    release();
    if (replacement) {
      narrowed = false;
      const confirm = page.getByRole("button", { name: "确认配对", exact: true });
      await confirm.waitFor();
      assert.equal(claims, 0);
      assert.equal(await page.locator("audio, .voiceSuggestion, .utter").count(), 0);
      await confirm.tap();
      await page.locator(".phoneNav").waitFor();
      assert.equal(claims, 1);
      assert(!new URL(page.url()).hash);
      assert(await player.evaluate((el) => el.paused && !el.getAttribute("src")));
    } else {
      await signedOut.waitFor();
      assert.equal(await page.locator("audio, .voiceSuggestion, .utter").count(), 0);
    }
    assert.equal(audioReads, reads);
    assert.deepEqual(errors, []);
    await page.close();
    console.log("PASS controlled voice review", mode, mobile ? "360px touch" : "desktop");
  }
};
