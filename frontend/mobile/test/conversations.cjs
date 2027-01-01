// Run from frontend/mobile after building the Rust server and frontend/web. All identities, data
// and both loopback ports are private to this run.
const { chromium } = require("../../web/node_modules/playwright-core");
const { spawn, execFileSync } = require("node:child_process");
const { mkdtempSync, rmSync, existsSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const assert = require("node:assert/strict");
const { createServer } = require("node:net");
const { once } = require("node:events");
const { setTimeout: wait } = require("node:timers/promises");
const dir = mkdtempSync(join(tmpdir(), "mb-conversations-"));
const bin = ["debug", "release"].map((p) => "../../rust/target/" + p + "/memobaton-server").find(existsSync);
const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => !/^MEMO(PHIN|BATON)_/.test(k)));
const children = [];
let browser;
async function start(command, args, extra, path) {
  const socket = createServer().listen(0, "127.0.0.1");
  await once(socket, "listening");
  const port = socket.address().port;
  socket.close();
  await once(socket, "close");
  const proc = spawn(command, [...args, "--port", String(port)], {
    env: { ...env, ...extra },
    stdio: "ignore",
  });
  children.push(proc);
  const base = "http://127.0.0.1:" + port;
  for (let i = 0; i < 120 && proc.exitCode === null; i++) {
    if ((await fetch(base + path).catch(() => null))?.ok) return { base, port };
    await wait(75);
  }
  throw Error("Could not start " + command);
}
async function main() {
  assert(bin, "Build memobaton-server first");
  const data = ["--data-dir", dir];
  const token = (name, scopes) =>
    execFileSync(bin, [...data, "token", "create", "--name", name, "--scopes", scopes, "--client", name], {
      env,
      encoding: "utf8",
    }).trim();
  const owner = token("console", "owner");
  const reader = token("projectreader", "memory:read,project:album");
  const device = token("test-recorder", "transcript:write");
  const users = ["Codex", "Muse"].map((name) =>
    token(name, "memory:read,memory:write,commitments:read,commitments:write,project:album"),
  );
  const runtime = { MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD: "1" };
  assert(existsSync("../web/dist/index.html"), "Build the desktop Web UI first");
  assert(existsSync("dist/index.html"), "Build the mobile Web UI first");
  const { base, port } = await start(
    bin,
    [...data, "--require-token", "--web-dir", "../web/dist", "--mobile-dir", "dist"],
    runtime,
    "/api/instance",
  );
  async function post(path, key, body) {
    const r = await fetch(base + "/api/" + path, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-MemoBaton-Admin": "1",
        Authorization: "Bearer " + key,
      },
      body: JSON.stringify(body),
    });
    assert(r.ok, path + " " + r.status);
    return r.json();
  }
  await post("projects", owner, { id: "album", display_name: "隔离相册" });
  let i = 0;
  async function report(key, user, session_id, project_id) {
    return post("context/report", key, {
      session_id,
      project_id,
      message_id: "msg" + ++i,
      occurred_at: new Date(Date.now() - 60000 + i * 1000).toISOString(),
      turn: { user, reply: "回复-" + user },
    });
  }
  const original = await report(users[0], "本地导出", "same", "album");
  await report(users[1], "另一客户端", "same", "album");
  await report(users[0], "另一会话", "different", "album");
  await report(users[0], "改成仅预览", "same", "album");
  await report(users[0], "独立一");
  await report(users[0], "独立二");
  await report(users[0], "非项目同名", "same");
  const app = await start(
    process.execPath,
    ["node_modules/vite/bin/vite.js"],
    { MEMOBATON_MOBILE_API_PORT: String(port) },
    "/",
  );
  browser = await chromium.launch({ channel: "chrome" });
  if (!process.env.TEST_VOICE) await require("./pairing.cjs")(browser, base, post, owner);
  if (!process.env.TEST_VOICE) await require("./suggestions.cjs")(browser, base, post, owner);
  const page = await browser.newPage({
    locale: "zh-CN",
    viewport: { width: 390, height: 844 },
    isMobile: true,
    hasTouch: true,
  });
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.route("**/*", (r) =>
    r
      .request()
      .url()
      .startsWith(app.base + "/")
      ? r.continue()
      : r.abort(),
  );
  const main = page.locator("#app main");
  const open = async (text) => main.locator(".entry").filter({ hasText: text }).first().click();
  const expectTurn = async (text) => main.locator(".turn p").filter({ hasText: text }).first().waitFor();
  const back = () => main.locator(".backArrow").click();
  const screenshot = async (name) => {
    if (process.env.SHOT_DIR) await page.screenshot({ path: join(process.env.SHOT_DIR, name + ".png") });
  };
  await page.goto(app.base);
  await page.locator("[name=token]").fill(owner);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  await main.locator(".projectlink").filter({ hasText: "隔离相册" }).waitFor();
  await screenshot("conversation-home");
  if (process.env.TEST_VOICE) {
    await require("./voice.cjs")(page, {
      base,
      owner,
      device,
      dbPath: join(dir, "memobaton.sqlite3"),
      screenshot,
    });
    assert.deepEqual(errors, []);
    return;
  }

  await main.locator(".activityFeed .contextBtn").tap();
  await page.getByRole("dialog").getByText("隐藏项目").tap();
  assert.equal(await main.locator(".projectlink").count(), 0);
  await page.getByText("撤销", { exact: true }).tap();
  await main.locator(".projectlink").waitFor();
  const library = page.locator(".phoneNav").getByText("AI 交互", { exact: true });
  await library.tap();
  await main.locator(".bundle").waitFor();
  await main.getByText("Muse", { exact: true }).first().waitFor();
  await screenshot("conversation-library");
  const bundle = main.locator(".bundle");
  await bundle.locator(".chat-tag").tap();
  await main.locator(".chat-row").nth(2).waitFor();
  assert.equal(await main.locator(".chat-row").count(), 3);
  await screenshot("conversation-project");
  await main.getByLabel("筛选 Agent").selectOption({ label: "Muse" });
  assert.equal(await main.locator(".chat-row").count(), 1);
  await main.getByLabel("筛选 Agent").selectOption({ index: 0 });
  await open("本地导出");
  await expectTurn("回复-改成仅预览");
  assert.deepEqual(await main.locator(".turn p").allTextContents(), [
    "本地导出",
    "回复-本地导出",
    "改成仅预览",
    "回复-改成仅预览",
  ]);
  await screenshot("conversation-reader");
  await main.getByLabel("显示轮次").selectOption("1");
  assert.deepEqual(await main.locator(".turn p").allTextContents(), ["改成仅预览", "回复-改成仅预览"]);
  await back();
  await open("另一客户端");
  await expectTurn("回复-另一客户端");
  assert.equal(await main.locator(".turn").count(), 1);
  await back();
  await open("另一会话");
  await expectTurn("回复-另一会话");
  assert.equal(await main.locator(".turn").count(), 1);
  await back();
  await back();
  for (const text of ["非项目同名", "独立一", "独立二"]) {
    await open(text);
    await expectTurn("回复-" + text);
    assert.equal(await main.locator(".turn").count(), 1);
    await back();
  }
  await bundle.getByText("置顶", { exact: true }).tap();
  await bundle.getByText("已置顶", { exact: true }).waitFor();
  for (const [width, height] of [
    [320, 640],
    [844, 390],
    [820, 1180],
    [1194, 834],
  ]) {
    await page.setViewportSize({ width, height });
    await page.waitForFunction((w) => innerWidth === w, width);
    await page.evaluate(
      () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))),
    );
    await screenshot("conversation-library-" + width);
    assert(await main.evaluate((el) => el.scrollWidth <= el.clientWidth + 1), "Overflow at " + width);
  }
  await page.setViewportSize({ width: 390, height: 844 });
  for (let k = 0; k < 23; k++) await report(users[0], "更晚的轮次 " + k, "same", "album");
  await main.locator(".mobileTop").getByLabel("搜索记忆").tap();
  await page.locator("[name=query]").fill("回复-本地导出");
  await page.locator(".hit").filter({ hasText: "本地导出" }).first().tap();
  await main.locator(".turn mark").filter({ hasText: "回复-本地导出" }).waitFor();
  assert.equal(await main.locator(".turn").count(), 1);
  await screenshot("conversation-match");
  await main.getByText("查看完整会话").tap();
  await expectTurn("回复-更晚的轮次 22");
  assert.equal(await main.locator(".turn").count(), 20);
  await main.getByText("查看更早的原文").tap();
  await expectTurn("回复-本地导出");
  assert.equal(await main.locator(".turn").count(), 25);

  // An old hit must disappear when that chat is hidden, but sibling sessions remain visible.
  await library.tap();
  const first = bundle.locator(".entry").filter({ hasText: "本地导出" }).first();
  await first.click({ delay: 680 });
  await bundle.locator(".entry").filter({ hasText: "另一会话" }).first().waitFor();
  await main.locator(".mobileTop").getByLabel("搜索记忆").tap();
  await main.getByText("暂无匹配的对话。").waitFor();
  assert.equal(await main.locator(".hit").filter({ hasText: "本地导出" }).count(), 0);
  await page.locator(".phoneNav").getByText("更多").tap();
  await screenshot("conversation-menu");
  await page.locator(".undo").waitFor({ state: "hidden", timeout: 7000 });
  await page.locator(".mobileMenu [data-a=manage]").tap();
  await main.getByText("已隐藏的内容", { exact: false }).first().tap();
  await main.getByText("恢复", { exact: true }).tap();
  await library.tap();
  await first.waitFor();
  const long = "长正文" + "Q".repeat(8000) + "长文本命中";
  await report(users[0], long, "wide-".repeat(15));
  await page.setViewportSize({ width: 320, height: 640 });
  await main.locator(".mobileTop").getByLabel("搜索记忆").tap();
  await page.locator("[name=query]").fill("长文本命中");
  await main.locator(".hit").filter({ hasText: "长正文" }).first().tap();
  await main.locator(".turn mark").first().waitFor();
  assert(await main.evaluate((el) => el.scrollWidth <= el.clientWidth + 1), "Long text overflow");
  await screenshot("conversation-long");
  assert.equal(await main.locator(".turn p").first().textContent(), long);
  // Read the same data through the desktop bundle hosted by Rust. Separate
  // contexts and origins ensure the two UIs cannot share local state.
  const project = { project_id: "album" };
  const { todo: manual } = await post("todos", users[0], {
    ...project,
    title: "检查手机预览",
    material_id: original.material_id,
  });
  const { todo: linked } = await post("todos", users[0], {
    ...project,
    title: "查看校对结果",
    material_id: original.material_id,
  });
  const recalled = await post("skill/tools/recall", users[1], {
    ...project,
    agent: "Codex",
    session_id: "same",
    mode: "dialogue",
    order: "desc",
    query: "改成仅预览",
  });
  assert.deepEqual(
    recalled.items.map((row) => row.turn.user),
    ["改成仅预览"],
  );
  const result = await post("skill/tools/report", users[1], {
    ...project,
    session_id: "same",
    message_id: "completed-reply",
    turn: { user: "继续", reply: "已按纠正完成本地预览" },
  });
  await post("skill/tools/update_todo", users[1], {
    ...project,
    id: linked.id,
    status: "done",
    version: linked.version,
    material_id: result.material_id,
    message_id: "completed",
  });
  const desktop = await browser.newPage({ viewport: { width: 1420, height: 820 } });
  desktop.setDefaultTimeout(6000);
  desktop.on("pageerror", (e) => errors.push(e.message));
  await desktop.route("**/*", (r) =>
    r
      .request()
      .url()
      .startsWith(base + "/")
      ? r.continue()
      : r.abort(),
  );
  await desktop.goto(base);
  await desktop.locator("[name=token]").fill(owner);
  await desktop.getByRole("button", { name: "连接", exact: true }).click();
  await desktop.locator('nav [data-a="tasks"]').click();
  const desktopTodo = desktop.locator("main .task").filter({ hasText: manual.title });
  await desktopTodo.waitFor();
  assert.equal(await desktopTodo.locator("input").isChecked(), false);

  await page.setViewportSize({ width: 390, height: 844 });
  await page.locator(".phoneNav [data-a=tasks]").tap();
  await main.locator(".done .tasktext").filter({ hasText: linked.title }).tap();
  const editor = page.getByRole("dialog");
  await editor.getByText("查看原文").tap();
  await editor.getByText("用户原文本地导出", { exact: true }).waitFor();
  await editor.getByText("查看结果").tap();
  await editor.getByText("公开回复已按纠正完成本地预览", { exact: true }).waitFor();
  await screenshot("conversation-result");
  await editor.getByText("取消", { exact: true }).tap();
  await main.getByRole("checkbox", { name: manual.title }).tap();
  await main.locator(".done .tasktext").filter({ hasText: manual.title }).waitFor();
  await desktop.reload();
  await desktop.locator("main .done .tasktext").filter({ hasText: manual.title }).waitFor();
  assert.equal(await desktopTodo.locator("input").isChecked(), true);
  if (process.env.SHOT_DIR)
    await desktop.screenshot({ path: join(process.env.SHOT_DIR, "conversation-desktop.png") });
  const readback = await post("context/get_handoff", users[0], project);
  const done = readback.progress.done_todos;
  assert.equal(done.find((t) => t.id === linked.id).result_material_id, result.material_id);
  assert.equal(done.find((t) => t.id === manual.id).created_material_id, original.material_id);
  assert(!done.find((t) => t.id === manual.id).result_material_id);
  if (process.env.TEST_TRANSCRIPT_REVIEW)
    await require("./transcript-review.cjs")({ page, desktop, dir, base, owner, post });
  await desktop.close();

  const scoped = await browser.newPage({
    locale: "zh-CN",
    viewport: { width: 390, height: 844 },
    isMobile: true,
    hasTouch: true,
  });
  scoped.setDefaultTimeout(5000);
  scoped.on("pageerror", (e) => errors.push(e.message));
  await scoped.route("**/*", (r) =>
    r
      .request()
      .url()
      .startsWith(app.base + "/")
      ? r.continue()
      : r.abort(),
  );
  await scoped.goto(app.base);
  await scoped.locator("[name=token]").fill(reader);
  await scoped.getByRole("button", { name: "连接", exact: true }).tap();
  await scoped.locator(".phoneNav [data-a=library]").tap();
  await scoped.locator(".bundle .entry").filter({ hasText: "另一客户端" }).waitFor();
  await scoped.getByText("没有匹配的会话", { exact: true }).waitFor();
  assert.equal(await scoped.getByLabel("接入 Agent").count(), 0);
  assert.equal(await scoped.getByText("非项目同名").count(), 0);
  await post("admin/tokens/revoke", owner, { name: "projectreader" });
  await scoped.locator(".bundle .entry").first().tap();
  await scoped.locator("[name=token]").waitFor();
  assert.equal(await scoped.getByText("另一客户端").count(), 0);
  await scoped.reload();
  await scoped.locator("[name=token]").waitFor();
  assert.equal(await scoped.locator(".entry").count(), 0);
  assert.deepEqual(errors, []);
  console.log(
    "Mobile session isolation, filters, pinning, hiding, search, desktop handoff and revocation passed.",
  );
}
main()
  .catch((e) => {
    console.error(e.message.slice(0, 1200));
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    await Promise.all(
      children.map((p) => {
        if (p.exitCode !== null) return;
        const closed = once(p, "exit");
        p.kill();
        return closed;
      }),
    );
    rmSync(dir, { recursive: true, force: true });
  });
