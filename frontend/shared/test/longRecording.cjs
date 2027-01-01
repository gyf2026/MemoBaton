// Only called from fixtures backed by the harness's disposable SQLite database.
const assert = require("node:assert/strict");
const { DatabaseSync } = require("node:sqlite");
const { dirname, join } = require("node:path");
const fs = require("node:fs");

module.exports = async function longRecording(page, dbPath, id, touch) {
  const db = new DatabaseSync(dbPath);
  const file = "range-fixture.wav";
  const path = join(dirname(dbPath), "audio", file);
  const previous = db.prepare("SELECT path,source_id,started_at FROM audio WHERE id=?").get(id);
  const total = 1800 * 32000 + 44;
  const header = Buffer.alloc(44);
  header.write("RIFF");
  header.writeUInt32LE(total - 8, 4);
  header.write("WAVEfmt ", 8);
  header.writeUInt32LE(16, 16);
  header.writeUInt16LE(1, 20);
  header.writeUInt16LE(1, 22);
  header.writeUInt32LE(16000, 24);
  header.writeUInt32LE(32000, 28);
  header.writeUInt16LE(2, 32);
  header.writeUInt16LE(16, 34);
  header.write("data", 36);
  header.writeUInt32LE(total - 44, 40);
  fs.writeFileSync(path, header, { flag: "wx" });
  fs.truncateSync(path, total);
  const update = db.prepare("UPDATE audio SET path=? WHERE id=?");
  update.run(file, id);
  // Use the real segment endpoint, 15 minutes into the recording.
  const origin = Date.parse(previous.started_at);
  const at = (second) => new Date(origin + second * 1000).toISOString();
  const segment = db.prepare(
    "INSERT INTO segments(source_id,audio_id,started_at,ended_at,text) VALUES(?,?,?,?,?)"
  ).run(previous.source_id, id, at(900), at(940), "长录音900").lastInsertRowid;
  const dialog = page.getByRole("dialog");
  const press = (el) => (touch ? el.tap() : el.click());
  const segments = "**/api/segments?*";
  const audio = "**/api/segments/" + segment + "/audio";
  const responses = [];
  const measure = (res) => {
    if (res.url().endsWith("/segments/" + segment + "/audio") && res.status() === 206)
      responses.push(res);
  };
  const rows = (route) =>
    route.fulfill({
      json: {
        audio_started_at: at(0),
        has_more: false,
        items: [{id:segment, audio_id:id, has_audio:true, started_at:at(900), ended_at:at(940), text:"长录音900"}],
      },
    });
  const noRange = (route) => route.fulfill({
    status: 200, contentType: "audio/wav", body: Buffer.alloc(512 * 1024 + 1),
  });
  const denied = (route) => route.fulfill({ status: 403, json: { code: "permission_denied" } });
  try {
    await page.route(segments, rows);
    // Earlier scenarios can fill Chromium’s resource timing buffer before the four ranges.
    await page.evaluate(() => performance.clearResourceTimings());
    page.on("response", measure);
    await press(dialog.getByText("刷新转写"));
    const player = dialog.locator(".speech-transcript audio");
    const play = () => press(dialog.locator(".utter").filter({ hasText: "长录音900" }).getByText("回听本段"));
    await play();
    for (const cue of [0, 3, 6]) {
      if (cue) {
        const seek = dialog.locator("details").filter({has: page.locator('input[name="second"]')});
        if (!(await seek.evaluate(el => el.open))) await press(seek.locator("summary"));
        await seek.locator("input").fill(String(cue));
        await press(seek.getByText("跳转", {exact:true}));
      }
      await page.waitForFunction((sec) => {
        const el = document.querySelector(".speech-transcript audio");
        return el && el.duration > 16 && el.currentTime >= sec && el.currentTime < sec + 2;
      }, cue);
      assert.equal(await player.count(), 1);
      await player.evaluate((el) => el.pause());
    }
    // Measure completed transfers in the page. Chromium can evict the response
    // body from DevTools before an asynchronous response listener reads it.
    assert.equal(responses.length, 4);
    for (const res of responses) {
      const headers = await res.request().allHeaders();
      assert(headers.authorization);
      assert.match(headers.range, /^bytes=\d+-\d+$/);
    }
    const bytes = await page.evaluate(
      (url) => performance.getEntriesByName(url).slice(-4).map((entry) => entry.encodedBodySize),
      responses[0].url(),
    );
    assert.deepEqual(bytes, [4096, 524244, 4096, 4096]);
    assert.equal(await player.evaluate((el) => el.src.startsWith("blob:")), true);
    const transferred = bytes.reduce((a, b) => a + b, 0);
    // Finish this window and make sure the next request starts at the exact next sample.
    const continued = page.waitForRequest(
      (req) =>
        req.url().endsWith("/segments/" + segment + "/audio") &&
        req.headers().range?.startsWith("bytes=" + (44 + 524244) + "-"),
    );
    await player.evaluate((el) => el.dispatchEvent(new Event("ended")));
    await continued;
    await dialog.getByText(/本段从第 16 秒开始/).waitFor();
    const close = () => press(dialog.getByText("收起回听", {exact:true}));
    await close();
    await page.route(audio, noRange);
    await play();
    await dialog.getByText(/无法安全分段播放/).waitFor();
    assert.equal(await player.count(), 0);
    await page.unroute(audio, noRange);
    await close();
    await play();
    await player.waitFor();
    await close();
    await page.route(audio, denied);
    await play();
    await dialog.getByText(/原音仅限所有者/).waitFor();
    assert(await dialog.evaluate((el) => el.matches(":modal")), "Playback denial must keep the transcript modal");
    assert.equal(await player.count(), 0);
    console.log(
      "PASS",
      touch ? "touch" : "desktop",
      "3 cues",
      transferred,
      "/",
      total,
      "bytes, 403 cleared player, oversized 200 blocked",
    );
  } finally {
    page.off("response", measure);
    await page.unroute(segments, rows);
    await page.unroute(audio, noRange);
    await page.unroute(audio, denied);
    db.prepare("DELETE FROM segments WHERE id=?").run(segment);
    update.run(previous.path, id);
    db.close();
    fs.unlinkSync(path);
    await press(dialog.getByText("刷新转写"));
    await dialog.getByText("长录音900").waitFor({ state: "hidden" });
  }
};
