const assert = require("node:assert/strict");
const fs = require("node:fs");

module.exports = async function speech(page, { p, owner, recorder, dbPath }, nav) {
  const base = "http://127.0.0.1:" + p + "/api";
  const read = async (path) => {
    const r = await fetch(base + path, { headers: { Authorization: "Bearer " + owner } });
    assert.equal(r.status, 200);
    return r.json();
  };
  const shot = async (key) => {
    if (process.env.TEST_SPEECH_SCREENSHOTS)
      await page.screenshot({ path: process.env.TEST_SPEECH_SCREENSHOTS + "/" + key + ".png" });
  };
  const state = async (on, mic) => {
    for (const [name, value] of [
      ["语音识别", on],
      ["录音", mic],
    ]) {
      await page
        .locator('.speech-settings [aria-label="' + name + '"][aria-checked=' + value + "]")
        .waitFor();
    }
    const { components } = await read("/admin/plugins");
    assert.equal(components.transcription.enabled, on);
    assert.equal(components.voiceprint.enabled, on);
    assert.equal(components.mic.enabled, mic);
  };
  const toggle = (name) => page.getByRole("switch", { name, exact: true }).click();
  const initial = (await read("/admin/plugins")).components;
  assert.equal(initial.transcription.enabled, false);
  assert.equal(initial.voiceprint.enabled, false);
  const mic = initial.mic.enabled;
  await state(false, mic);
  await toggle("语音识别");
  await state(true, mic);
  await shot("enabled");
  await page.getByRole("button", { name: "配置云端语音识别" }).click();
  const parameters = page.getByRole("dialog", { name: "配置云端语音识别" });
  await parameters.getByLabel("云端 API 地址").fill("https://example.invalid/v1");
  await parameters.getByLabel("模型名称").fill("test-asr");
  await parameters.getByRole("button", { name: "保存" }).click();
  if (recorder) {
    const wav = fs.readFileSync(process.env.TEST_SPEECH_WAV);
    const data = wav.indexOf("data");
    assert(data >= 36);
    const { instance_id } = await read("/instance");
    const response = await fetch(base + "/recordings?client=desktop", {
      method: "POST",
      headers: {
        Authorization: "Bearer " + recorder(),
        "X-MemoBaton-Instance-Id": instance_id,
        "Recording-Id": "a".repeat(24),
        "Recorded-At-Ms": String(Date.now() - 30000),
        "Content-Type": "application/octet-stream",
      },
      body: wav.subarray(data + 8, data + 8 + wav.readUInt32LE(data + 4)),
    });
    assert.equal(response.status, 204);
    let rows = [];
    for (let i = 0; i < 90 && !rows.length; i++) {
      await new Promise((r) => setTimeout(r, 500));
      rows = (await read("/segments?audio_id=1")).items;
    }
    console.log(
      "Speech result",
      rows.map((row) => row.speaker_label),
    );
    await nav("audio");
    await page.locator(".event .line").first().click();
    const dialog = page.getByRole("dialog");
    await dialog.locator(".utter").first().waitFor();
    await shot("utterances");
    await dialog.getByText("云端重新识别", { exact: true }).click();
    const consent = dialog.getByRole("checkbox");
    assert.equal(await dialog.getByLabel("模型名称").inputValue(), "test-asr");
    assert(!(await consent.isChecked()));
    await consent.check();
    await dialog.getByPlaceholder(/模型名称/).fill("other-model");
    assert(!(await consent.isChecked()));
    await dialog.getByText("取消", { exact: true }).click();

    const names = await dialog.locator(".utter b").allTextContents();
    assert.deepEqual(
      names,
      rows.map((row) => row.speaker_label),
    );
    assert.deepEqual(
      names.filter((name, i) => name !== names[i - 1]),
      ["说话人 1", "说话人 2", "说话人 1"],
    );
    assert.equal(await dialog.getByText("自动识别", { exact: true }).count(), 0);
    await dialog.getByRole("button", { name: "关闭" }).click();
    await page.getByRole("button", { name: "设置", exact: true }).first().click();
  }
  await toggle("语音识别");
  await state(false, mic);
  if (mic) {
    await toggle("录音");
    await state(false, false);
  }
  await toggle("录音");
  await state(true, true);
  await toggle("语音识别");
  await state(false, true);
  await nav("today");
  await nav("audio");
  await page.getByRole("button", { name: "设置", exact: true }).first().click();
  await state(false, true);
  if (!recorder) {
    // Deterministic failure and correction fixtures live only in the new temporary instance.
    const { DatabaseSync } = require("node:sqlite");
    const db = new DatabaseSync(dbPath);
    try {
      db.exec("INSERT INTO sources(id,name,kind) VALUES(98,'test-speech','file')");
      for (const id of [101, 102]) {
        const at = new Date(Date.now() - id * 1000).toISOString();
        db.prepare("INSERT INTO audio(id,source_id,path,started_at,duration_s) VALUES(?,98,'',?,1)").run(
          id,
          at,
        );
        db.prepare(
          "INSERT INTO segments(id,source_id,audio_id,started_at,ended_at,text,speaker_label,speaker_confirmed) VALUES(?,98,?,?,?,?,?,?)",
        ).run(id, id, at, at, "测试转写" + id, id === 101 ? null : "001", id === 101 ? 0 : 1);
        db.prepare("INSERT INTO transcription_failures(audio_id,failed_at,stage) VALUES(?,?,'speaker')").run(
          id,
          at,
        );
      }
    } finally {
      db.close();
    }
    await nav("today");
    await nav("audio");
    const dialog = page.getByRole("dialog");
    const open = async (id) => {
      const group = page.locator(".unorganizedToggle");
      await group.waitFor();
      if (await group.getAttribute("aria-expanded") === "false") await group.click();
      await page
        .locator(".unorganizedItems .event .line")
        .filter({ hasText: "测试转写" + id })
        .click();
      await dialog.getByText("说话人区分失败", { exact: true }).waitFor();
    };
    await open(102);
    await dialog.getByText("001", { exact: true }).waitFor();
    await dialog.getByText("人工确认", { exact: true }).waitFor();
    await dialog.getByText("重试", { exact: true }).click();
    await dialog.getByText(/未覆盖已有内容/).waitFor();
    await dialog.getByRole("button", { name: "关闭" }).click();
    await open(101);
    await dialog.getByText("说话人待处理", { exact: true }).waitFor();
    await dialog.getByText("重试", { exact: true }).click();
    await dialog
      .getByText(/已加入本地识别队列/)
      .first()
      .waitFor();
    assert.deepEqual(
      (await read("/admin/transcription/failures")).items.map((item) => item.audio_id),
      [102],
    );
    await require("../../shared/test/longRecording.cjs")(page,dbPath,101,false);
    await dialog.getByText("校对转写").click();
    await dialog.getByLabel("确认本段说话人").fill("我");
    await dialog.getByLabel("校对转写").fill("已校对片段");
    await dialog.getByRole("button", { name: "保存", exact: true }).click();
    await page.locator(".unorganizedItems .event .line").filter({ hasText: "已校对片段" }).waitFor();
    const corrected = (await read("/segments?audio_id=101")).items[0];
    assert.equal(corrected.text, "已校对片段");
    assert.equal(corrected.speaker_label, "我");
    assert.equal(corrected.speaker_confirmed, true);
    assert.equal(corrected.text_corrected, true);
    assert.equal(corrected.original_text, "测试转写101");
    // A controlled provider tests attribution, refresh, edits and readback.
    // It cannot measure natural-language extraction quality.
    const calls = [];
    const systems = [];
    const polishing = [];
    const model = require("node:http").createServer(async (req, res) => {
      let raw = "";
      for await (const part of req) raw += part;
      const messages = JSON.parse(raw).messages;
      const user = messages.at(-1).content;
      if (user.includes("待校对转写：")) {
        polishing.push(user);
        const content = JSON.stringify({ paragraphs: [{ start_line: 1, end_line: 1, text: "测试转写102" }], skipped_lines: [] });
        res.writeHead(200, { "content-type": "application/json" });
        res.end(JSON.stringify({ choices: [{ message: { content } }] }));
        return;
      }
      systems.push(messages[0].content);
      calls.push(user);
      const mine = user.indexOf("已校对片段") < user.indexOf("测试转写102") ? 1 : 2;
      const content = JSON.stringify({
        items: [
          {
            lines: [1, 2],
            summary: calls.length === 1 ? "分工已确认" : "复核完成",
            title: "联调分工",
            decisions: ["周五联调"],
            my_todos: ["参加联调"],
            my_todo_lines: [mine],
            their_commitments: ["建仓库"],
            their_commitment_lines: [3 - mine],
          },
        ],
      });
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ choices: [{ message: { content } }] }));
    });
    await new Promise((resolve) => model.listen(0, "127.0.0.1", resolve));
    const post = async (path, body, method = "POST") => {
      const r = await fetch(base + "/admin/" + path, {
        method,
        headers: {
          "X-MemoBaton-Admin": "1",
          Authorization: "Bearer " + owner,
          "Content-Type": "application/json",
        },
        body: JSON.stringify(body),
      });
      assert.equal(r.status, 200, path);
      return r.json();
    };
    try {
      // Exercise the manual queue without a background run consuming this fixture.
      const settings = await read("/admin/guided-settings");
      assert.equal(settings.auto_organize, true);
      await post("guided-settings", { ...settings, auto_organize: false }, "PUT");
      await post("llm", {
        provider: "openai",
        base_url: "http://127.0.0.1:" + model.address().port,
        model: "offline-fixture",
      });
      assert.equal((await read("/admin/organize")).enabled, false);
      assert.equal((await post("organize", {})).created_memories, 1);
      assert.equal(polishing.length, 1);
      assert.match(polishing[0], /测试转写102/);
      assert.doesNotMatch(polishing[0], /已校对片段/);
      assert.equal(calls.length, 1);
      assert(systems[0].includes(require("../../../rust/crates/memobaton-core/src/memory_rules.json").local_voice));
      assert(calls[0].includes("人工校对") && calls[0].includes("test-speech"));
      const scene = (await read("/memories?audio_id=101")).items[0];
      assert.deepEqual(scene.details.my_todos, ["参加联调"]);
      assert.deepEqual(scene.details.their_commitments, ["建仓库"]);
      assert.equal((await read("/memories?audio_id=999")).items.length, 0);
      await page.locator(".unorganizedItems .event .line").filter({ hasText: "已校对片段" }).click();
      await dialog.getByText("分工已确认").waitFor();
      await dialog.getByText("查看原文",{exact:true}).click();
      await dialog.getByText("测试转写101",{exact:true}).waitFor();
      assert.equal((await read("/todos")).suggestions.length,1);
      await dialog.getByText("重新整理本场景").click();
      await dialog.getByText("复核完成").waitFor();
      await shot("scene");
      await dialog.getByRole("button", { name: "关闭" }).click();
      await nav("today");
      const card = page.locator("article.voiceSuggestion").filter({hasText:"参加联调"}).first();
      await card.getByText("查看发言依据").click();
      await card.getByText("已校对片段").waitFor();
      await shot("suggestion");
      const receipt = page.waitForResponse(r=>r.url().endsWith("/api/todos/suggestions"));
      await card.getByText("确认为待办").click();
      assert.equal((await receipt).status(),200);
      const after = await read("/todos");
      assert.equal(after.suggestions.length,0);
      assert.equal(after.items.filter(t=>t.title==="参加联调").length,1);
      await nav("audio");
      await page.locator(".event .line").filter({hasText: /联调分工|复核完成/}).click();
      await dialog.getByText("复核完成").waitFor();
      await dialog.getByText("编辑摘要").click();
      await dialog.getByLabel("摘要正文").fill("手动确认完成");
      await dialog.getByText("保存摘要").click();
      await dialog.getByText("手动确认完成").waitFor();
      await post("organize", { rebuild_voice: true });
      assert.equal(calls.length, 2);
      assert.equal((await read("/memories?audio_id=102")).items[0].text, "手动确认完成");
      // The refreshed timeline can dismiss the detail panel after saving.
      if (await dialog.isVisible()) await page.keyboard.press("Escape");
      await dialog.waitFor({ state: "hidden" });
      await page.locator(".event .line").filter({ hasText: "手动确认完成" }).waitFor();
    } finally {
      await post("llm/disable", {});
      model.close();
    }
  }
};
