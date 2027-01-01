// Run from frontend/web after building the Rust server. All identities, data
// and both loopback ports are private to this run.
const { chromium } = require("playwright-core");
const { spawn, execFileSync } = require("node:child_process");
const { mkdtempSync, rmSync, existsSync } = require("node:fs");
const { tmpdir } = require("node:os");
const { join } = require("node:path");
const assert = require("node:assert/strict");
const { createServer } = require("node:net");
const { once } = require("node:events");
const { setTimeout: wait } = require("node:timers/promises");
const dir = mkdtempSync(join(tmpdir(), "mb-conversations-"));
const bin = ["debug", "release"]
  .map((p) => "../../rust/target/" + p + "/memobaton-server")
  .find(existsSync);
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
  const recorder = token("test-recorder", "transcript:write");
  const secondRecorder = token("test-phone", "transcript:write");
  const users = ["Codex", "Muse"].map((name) =>
    token(name, "memory:read,memory:write,commitments:read,commitments:write,project:album"),
  );
  const runtime = { MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD: "1" };
  if (process.env.TEST_VOICE_MODEL && process.env.TEST_SHERPA_DIR) {
    runtime.MEMOBATON_VOICEPRINT_MODEL = process.env.TEST_VOICE_MODEL;
    runtime.MEMOBATON_SHERPA_LIB_DIR = process.env.TEST_SHERPA_DIR;
  }
  const { base, port } = await start(bin, [...data, "--require-token"], runtime, "/api/instance");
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
    { MEMOBATON_WEB_PORTS: String(port) },
    "/",
  );
  browser = await chromium.launch({ executablePath: process.env.CHROME_BIN });
  const page = await browser.newPage({ locale: "en-US", viewport: { width: 1470, height: 795 } });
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
  const main = page.locator(".A > main");
  const open = async (text) => main.locator(".entry").filter({ hasText: text }).first().click();
  const expectTurn = async (text) => main.locator(".turn p").filter({ hasText: text }).first().waitFor();
  const back = () => main.locator(".back").click();
  const screenshot = async (name) => {
    if (process.env.SHOT_DIR) await page.screenshot({ path: join(process.env.SHOT_DIR, name + ".png") });
  };
  async function switchLanguage(button, lang) {
    await Promise.all([
      page.waitForEvent("load"),
      page.getByRole("button", { name: button, exact: true }).click(),
    ]);
    assert.equal(await page.locator("html").getAttribute("lang"), lang);
  }
  await page.goto(app.base);
  await page.getByRole("button", { name: "Connect", exact: true }).waitFor();
  await switchLanguage("简体中文", "zh-CN");
  assert.equal(await page.title(), "续记 · MemoBaton");
  await page.locator("[name=token]").fill(owner);
  await page.getByRole("button", { name: "连接", exact: true }).click();
  await main.locator(".projectlink").filter({ hasText: "隔离相册" }).waitFor();
  await screenshot("conversation-home");

  await page.locator('nav a[data-a="library"]').click();
  await main.locator(".bundle").waitFor();
  // Switching keeps the active route, saved hub and original project text.
  await switchLanguage("English", "en");
  await page.locator('nav a.active[data-a="library"]').filter({ hasText: "AI conversations" }).waitFor();
  await main.locator(".bundle").filter({ hasText: "隔离相册" }).waitFor();
  await page.reload();
  await main.locator(".bundle").waitFor();
  assert.equal(await page.locator("html").getAttribute("lang"), "en");
  assert.equal(await page.title(), "MemoBaton · AI conversations");
  await switchLanguage("简体中文", "zh-CN");
  await main.locator(".bundle").waitFor();
  await screenshot("conversation-library");
  await main.locator(".bundle .chat-tag").click();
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
  assert.equal(await main.locator("h1").textContent(), "本地导出");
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
  await main.locator(".bundle .chat-tag").click();
  await main.locator("summary").filter({ hasText: "编辑项目与绑定" }).click();
  await main.getByLabel("项目名称").fill("隔离相册 2");
  await main.getByRole("button", { name: "保存项目信息" }).click();
  await main.locator("h1").filter({ hasText: "隔离相册 2" }).waitFor();
  await main.getByLabel("绑定类型").selectOption("alias");
  await main.getByLabel("绑定值").fill("相册别名");
  await main.getByRole("button", { name: "添加绑定" }).click();
  await main.getByText("相册别名", { exact: false }).first().waitFor();
  await back();
  await main.locator(".bundle .chat-tag").filter({ hasText: "隔离相册 2" }).click();
  await main.locator("summary").filter({ hasText: "编辑项目与绑定" }).click();
  await main.getByText("相册别名", { exact: false }).first().waitFor();
  page.once("dialog", (d) => d.accept());
  await main.getByRole("button", { name: "移除", exact: true }).click();
  await main.getByText("绑定已移除").waitFor();
  await back();
  const bundle = main.locator(".bundle").filter({ hasText: "隔离相册 2" });
  const topChat = bundle.locator(".chat-row").first();
  await bundle.locator(".link").first().click();
  await bundle.getByText("已置顶").waitFor();
  await topChat.hover();
  await topChat.locator(".hideItem").click();
  await bundle.locator(".entry").filter({ hasText: "另一会话" }).waitFor();
  await bundle.locator(".flex").first().hover();
  await bundle.getByRole("button", { name: "隐藏项目" }).click();
  await main.locator(".hiddenLink").filter({ hasText: "2" }).waitFor();
  await page.reload();
  await main.locator(".hiddenLink").filter({ hasText: "2" }).click();
  const restore = page.getByRole("dialog").getByRole("button", { name: "恢复" });
  await restore.last().click();
  await page.getByRole("dialog").getByRole("button", { name: "关闭" }).click();
  await bundle.getByText("已置顶").waitFor();
  assert.equal(await bundle.locator(".chat-row").count(), 2);
  assert.equal(await bundle.getByText("本地导出").count(), 0);
  await main.locator(".search").click();
  await page.getByRole("searchbox").fill("改成仅预览");
  await page.getByText("暂无匹配记录").waitFor();
  await page.getByRole("dialog").getByRole("button", { name: "关闭" }).click();
  await main.locator(".hiddenLink").click();
  await restore.click();
  await page.getByRole("dialog").getByRole("button", { name: "关闭" }).click();
  await bundle.getByText("本地导出").waitFor();
  await main.locator(".search").click();
  await page.getByRole("searchbox").fill("回复-改成仅预览");
  await page.locator("dialog .hit").filter({ hasText: "本地导出" }).click();
  await expectTurn("回复-改成仅预览");
  await back();
  // Exercise both session and raw-turn cursors without changing grants.
  for (let k = 0; k < 29; k++) await report(users[0], "分页对话 " + k, "pages-" + k, "album");
  for (let k = 0; k < 21; k++) await report(users[0], "分页原文 " + k, "long", "album");
  await page.reload();
  await main.getByRole("button", { name: "加载更多项目对话" }).click();
  await bundle.locator(".bundle-count").filter({ hasText: "33 个会话" }).waitFor();
  assert.equal(await bundle.locator(".chat-row").count(), 33);
  await open("分页原文");
  await main.getByRole("button", { name: "查看更早的原文" }).click();
  await expectTurn("回复-分页原文 0");
  assert.equal(await main.locator(".turn").count(), 21);
  await back();
  // Read and complete a request without a model. Both clients deliberately
  // use "same", and Codex has an unrelated session in the same project.
  const project = { project_id: "album" };
  const { todo } = await post("todos", users[0], {
    ...project,
    title: "接续验证",
    material_id: original.material_id,
  });
  const retrieved = await post("skill/tools/recall", users[1], {
    ...project,
    agent: "Codex",
    session_id: "same",
    mode: "recent",
    recent_turns: 2,
  });
  assert.deepEqual(
    retrieved.items.map((x) => x.turn.user),
    ["改成仅预览", "本地导出"],
  );
  const result = await post("skill/tools/report", users[1], {
    ...project,
    session_id: "same",
    message_id: "completed",
    turn: { user: "继续", reply: "已按纠正完成本地预览" },
  });
  await post("skill/tools/update_todo", users[1], {
    ...project,
    id: todo.id,
    version: todo.version,
    status: "done",
    message_id: "close",
    material_id: result.material_id,
  });
  const readback = await post("context/get_handoff", users[0], project);
  const done = readback.progress.done_todos.find((t) => t.id === todo.id);
  assert.equal(done.result_material_id, result.material_id);
  assert.equal(done.created_material_id, original.material_id);
  await page.locator("nav [data-a=tasks]").click();
  await page.reload();
  await main.locator(".done .tasktext").filter({ hasText: "接续验证" }).click();
  const editor = page.getByRole("dialog");
  await editor.getByText("查看原文").click();
  await editor.getByText("用户原文本地导出", { exact: true }).waitFor();
  await editor.getByText("查看结果").click();
  await editor.getByText("公开回复已按纠正完成本地预览", { exact: true }).waitFor();
  await editor.getByText("取消", { exact: true }).click();
  await page.locator("nav [data-a=library]").click();
  await require("./voice-sample.cjs")(
    page,
    base,
    recorder,
    screenshot,
    !!runtime.MEMOBATON_VOICEPRINT_MODEL,
    secondRecorder,
  );
  await page.locator("nav [data-a=library]").click();
  await require("./access.cjs")(page, base);
  await require("./agent-presets.cjs")(base, owner);
  assert.deepEqual(errors, []);
  console.log("Conversation isolation, original turns and recent filters passed.");
}
main()
  .catch((e) => {
    console.error(e.message.slice(0, 400));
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
