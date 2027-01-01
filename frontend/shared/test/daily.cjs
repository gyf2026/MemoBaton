// Disposable hub with a long transcript, one pending speaker and a registered profile.
const assert = require("node:assert/strict");
async function verify(page, { mobile, btn, nav, shot }) {
  const gear = page.locator(".top button:has(svg)").filter({ hasText: /^设置$/ });
  await nav("watch");
  await page.getByRole("button", { name: "值得留意设置", exact: true }).waitFor();
  await shot("01-watch");
  assert.equal(await gear.count(), 0);
  await btn("值得留意设置");
  await page
    .getByRole("heading", { name: mobile ? "智能整理设置" : "值得留意设置", exact: true })
    .first()
    .waitFor();
  await nav("time");
  await page.locator(".event .line").first().waitFor();
  await shot("02-time");
  assert.equal(await gear.count(), 0);
  const width = async () => (await page.locator(".journal .agenda").boundingBox()).width;
  const before = await width();
  await btn("录音");
  if (mobile) await page.locator(".calToggle").click();
  await shot("03-calendar");
  const grid = page.locator(".calendar > div:not(.calHead)");
  assert.equal(await grid.evaluate((e) => getComputedStyle(e).gridTemplateColumns.split(" ").length), 7);
  assert.equal(await width(), before);
  await btn("上个月");
  await btn("下个月");
  await page.getByLabel("切换年份").selectOption("2028");
  await page.getByLabel("切换月份").selectOption("2");
  assert.equal(await grid.locator("button").count(), 29);
  await grid.locator("button").last().click();
  await page.locator('[data-date="2028-02-29"]').waitFor();
  if (mobile) await page.locator(".calToggle").click();
  await btn("回到今天");
  if (mobile) await page.locator(".calToggle").click();
  await btn("全部日期");
  assert.equal(await page.locator(".toolbar .filters .active").innerText(), "录音");
  await nav("tasks");
  await shot("04-tasks");
  const date = await page.locator(".agendaTools .square").boundingBox();
  const settings = await gear.last().boundingBox();
  assert(settings.x > date.x && Math.abs(date.y - settings.y) < 12);
  await btn("选择日期");
  await btn("回到今天");
  await gear.last().click();
  const switches = page.locator(".settings [role=switch]");
  await switches.nth(1).waitFor();
  await shot("05-sources");
  for (const i of [0, 1, 0, 1]) {
    const toggle = switches.nth(i);
    const next = (await toggle.getAttribute("aria-checked")) !== "true";
    await toggle.click();
    await page.waitForFunction(
      ([i, next]) =>
        document.querySelectorAll(".settings [role=switch]")[i]?.getAttribute("aria-checked") === String(next),
      [i, next],
    );
  }
  await nav("people");
  await page.locator(".personCard").waitFor();
  await shot("06-people");
  await page.locator(".personCard .uses button").click();
  await btn("关闭");
  await nav("audio");
  if (mobile) await page.locator(".issueBubble").waitFor();
  await shot("07-voice");
  if (mobile) {
    await page.locator(".issueBubble").click();
    await page.locator("dialog .pending-entry").waitFor();
    await btn("关闭");
  }
  await page.locator(".event .line").first().click();
  const dialog = page.locator("dialog").first();
  await dialog.locator(".utter").first().waitFor();
  await shot("08-recording");
  const plus = dialog.getByRole("button", {name:"快速添加声纹"});
  assert.equal(await plus.count(),1);
  await plus.click();
  const quick = page.getByLabel("试听声纹");
  await quick.evaluate(async a => { a.muted = true; await a.play(); });
  assert(Math.abs(await quick.evaluate(a=>a.duration) - 15)<0.002);
  await btn("我");
  assert.equal(await page.locator(".enroll-person select").inputValue(), "test");
  assert(await page.getByRole("button",{name:"确认追加样本 · 我"}).isDisabled());
  await shot("08-quick");
  await page.keyboard.press("Escape");
  assert.match(await dialog.locator(".recordingRange").innerText(), /\d\d:\d\d:\d\d – \d\d:\d\d:\d\d/);
  assert(await dialog.locator(".speech-transcript").evaluate((e) => e.scrollHeight > e.clientHeight));
  for (const selector of [".segmentActions", ".legacy .recording-controls > .row"]) {
    const tops = await dialog
      .locator(selector)
      .first()
      .locator("button")
      .evaluateAll((bs) => bs.map((b) => b.getBoundingClientRect().top));
    assert.equal(tops.length, 3);
    assert(Math.max(...tops) - Math.min(...tops) < 2);
  }
  await btn("回听本段");
  await dialog.locator("audio").waitFor();
  await btn("收起回听");
  await btn("校对转写");
  await dialog.locator("textarea").waitFor();
  await btn("取消");
  await btn("标记声纹");
  await btn("核对说话人");
  await page.getByRole("button", { name: "确认说话人", exact: true }).waitFor();
  await page.keyboard.press("Escape");
  await dialog.getByText("标记声纹", { exact: true }).last().click();
  const preview = page.getByLabel("试听声纹");
  await preview.evaluate(async (a) => {
    a.muted = true;
    await a.play();
  });
  assert(Math.abs((await preview.evaluate((a) => a.duration)) - 1) < 0.002);
  const submit = page.getByRole("button", { name: "确认登记声纹" });
  await page.getByLabel("姓名", { exact: true }).fill("我");
  assert(await submit.isDisabled());
  await page.locator(".enroll-person input[type=checkbox]").check();
  await submit.click();
  await page.getByText(/已有同名声纹/).waitFor();
  await page.keyboard.press("Escape");
  await btn("播放录音");
  await dialog.locator("audio").waitFor();
  await btn("收起音频");
  await btn("云端重新识别");
  assert.equal(await dialog.getByRole("checkbox").isChecked(), false);
  await btn("取消");
  let message;
  page.once("dialog", (d) => {
    message = d.message();
    return d.dismiss();
  });
  await btn("删除录音与转写");
  assert.match(message, /录音.*转写/);
  await dialog.locator(".speech-transcript").evaluate((el) => (el.scrollTop = el.scrollHeight));
  assert(await dialog.locator(".speech-transcript").evaluate((el) => el.scrollTop > 0));
  await shot("08-scrolled");
}

module.exports = verify;

// Build both frontends and the release server, then run node frontend/shared/test/daily.cjs.
const { chromium } = require("../../web/node_modules/playwright-core");
const { execFileSync, spawn } = require("node:child_process");
const fs = require("node:fs"),
  net = require("node:net");
const { resolve } = require("node:path");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const bin = process.env.DAILY_SERVER || resolve(__dirname, "../../../rust/target/release/memobaton-server");
const web = process.env.DAILY_WEB || resolve(__dirname, "../../web/dist");
const phone = process.env.DAILY_MOBILE || resolve(__dirname, "../../mobile/dist");
async function run() {
  const root = fs.mkdtempSync(require("node:path").join(require("node:os").tmpdir(), "daily-")),
    env = {
      PATH: "/usr/bin:/bin",
      HOME: root,
      TMPDIR: root,
      MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD: "1",
      MEMOBATON_RULES_URL: "",
    };
  const cli = ["--data-dir", root],
    token = (name, scopes) =>
      execFileSync(bin, [...cli, "token", "create", "--name", name, "--scopes", scopes], {
        env,
        encoding: "utf8",
      }).trim();
  const owner = token("Desktop", "owner"),
    device = token("recorder-local", "transcript:write");
  const srv = net.createServer();
  await new Promise((ok) => srv.listen(0, "127.0.0.1", ok));
  const port = srv.address().port;
  await new Promise((ok) => srv.close(ok));
  const base = "http://127.0.0.1:" + port;
  const server = spawn(
    bin,
    [
      ...cli,
      "--port",
      String(port),
      "--host",
      "127.0.0.1",
      "--require-token",
      "--web-dir",
      web,
      "--mobile-dir",
      phone,
    ],
    { env, cwd: root, stdio: "ignore" },
  );
  let app;
  try {
    for (let i = 0; i < 200; i++) {
      if (server.exitCode != null) throw Error("exit");
      try {
        if ((await fetch(base + "/api/instance")).ok) break;
      } catch {}
      await sleep(75);
    }
    const dbPath = root + "/memobaton.sqlite3",
      { DatabaseSync } = require("node:sqlite");
    const { instance_id } = await fetch(base + "/api/instance").then((r) => r.json());
    const pcm = Buffer.alloc(20 * 32000);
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
    const time = new Date(Date.now() - 1000).toISOString();
    const audio = await fetch(base + "/api/recordings?client=phone", {
      method: "POST",
      headers: {
        Authorization: "Bearer " + device,
        "Content-Type": "application/octet-stream",
        "X-MemoBaton-Instance-Id": instance_id,
        "Recording-Id": "ab".repeat(12),
        "Recorded-At-Ms": String(Date.parse(time) - 1000),
      },
      body: pcm,
    });
    assert.equal(audio.status, 204);
    const db = new DatabaseSync(dbPath);

    try {
      const row = db.prepare("SELECT id,source_id FROM audio ORDER BY id DESC LIMIT 1").get();

      db.prepare(
        "INSERT INTO segments(id,source_id,audio_id,started_at,ended_at,text,speaker_label,speaker_confirmed) VALUES(101,?,?,?,?,?,'说话人 1',0)",
      ).run(
        row.source_id,
        row.id,
        time,
        new Date(Date.parse(time) + 16000).toISOString(),
        "今天核对下周的会议时间，整理讨论记录。",
      );
      db.prepare(
        "INSERT INTO segments(id,source_id,audio_id,started_at,ended_at,text,speaker_label,speaker_confirmed) VALUES(102,?,?,?,?,?,'我',0)",
      ).run(
        row.source_id,
        row.id,
        new Date(Date.parse(time) + 16000).toISOString(),
        new Date(Date.parse(time) + 17000).toISOString(),
        "下一步是清点样品，更新展厅布置清单。".repeat(100),
      );
    } finally {
      db.close();
    }
    const data = new DatabaseSync(dbPath);
    data.prepare("INSERT INTO voiceprint_profiles VALUES('test','我','fixture','[]',?,?)").run(time, time);
    data
      .prepare(
        "INSERT INTO pending_voiceprints(id,segment_id,candidate_label,status,created_at) VALUES('pending',101,'说话人 1','pending',?)",
      )
      .run(time);
    data.close();
    app = await chromium.launch({
      args: [
        "--disable-background-networking",
        "--disable-sync",
        "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
      ],
    });
    for (const width of (process.env.WIDTHS || "320,390,1366").split(",").map(Number)) {
      const mobile = width < 720,
        page = await app.newPage({
          locale: "zh-CN",
          isMobile: mobile,
          hasTouch: mobile,
          viewport: { width, height: width === 320 ? 600 : mobile ? 844 : 820 },
        });
      page.setDefaultTimeout(4000);
      const errors = [];
      page.on("pageerror", (e) => errors.push(e.message));
      await page.route("**/*", (r) =>
        r
          .request()
          .url()
          .startsWith(base + "/")
          ? r.continue()
          : r.abort(),
      );
      const btn = (n) =>
        page.getByRole("button", { name: n, exact: true }).filter({ visible: true }).first().click();
      const nav = async (k) => {
        if (mobile && ["tasks", "audio"].includes(k)) return page.locator(".phoneNav [data-a=" + k + "]").click();
        if (mobile) await page.locator(".phoneNav .allButton").click();
        if (mobile) await btn("页面设置");
        await page.locator((mobile ? ".mobileMenu " : "nav ") + "[data-a=" + k + "]").click();
      };
      const shot = async (n) => {
        await page.mouse.move(0, 0);
        await sleep(220);
        if (process.env.SHOTS) await page.screenshot({ path: process.env.SHOTS + "/" + n + "-" + width + ".png" });
        console.log("shot", n, width);
        assert(
          await page
            .locator("main")
            .first()
            .evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
        );
      };
      try {
        await page.goto(base + (mobile ? "/mobile/" : "/"));
        await page.locator("[name=token]").fill(owner);
        await btn("连接");
        await verify(page, { mobile, btn, nav, shot });
        assert.deepEqual(errors, []);
      } catch (e) {
        console.log((await page.locator("body").innerText()).slice(0, 480));
        throw e;
      }
      await page.close();
    }
  } finally {
    server.kill();
    if (app) await app.close();
    fs.rmSync(root, { force: true, recursive: true });
  }
}
if (require.main === module)
  run().catch((e) => {
    console.error(e);
    process.exitCode = 1;
  });
