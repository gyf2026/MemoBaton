const { chromium } = require("playwright-core");
const { spawn, execFileSync } = require("node:child_process");
const fs = require("node:fs"),
  assert = require("node:assert/strict"),
  net = require("node:net");
const env = Object.fromEntries(
  Object.entries(process.env).filter(([k]) => !k.startsWith("MEMOPHIN_") && !k.startsWith("MEMOBATON_")),
);
const bin = ["debug", "release"]
  .map((mode) => "../../rust/target/" + mode + "/memobaton-server")
  .find(fs.existsSync);
env.MEMOBATON_DISABLE_AUTO_MODEL_DOWNLOAD = "1";
const kids = [],
  root = fs.mkdtempSync("../.test-web-");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function port() {
  const server = net.createServer();
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const p = server.address().port;
  await new Promise((r) => server.close(r));
  return p;
}
async function start(file, args, env, url) {
  const child = spawn(file, args, { env, stdio: "ignore" });
  kids.push(child);
  for (let i = 0; i < 100; i++) {
    if (child.exitCode != null) throw Error("server exited");
    try {
      if ((await fetch(url)).ok) return;
    } catch {}
    await sleep(50);
  }
  throw Error("start timed out");
}
async function backend(empty = false) {
  const p = await port(),
    url = "http://127.0.0.1:" + p,
    base = ["--data-dir", root + "/" + p];
  function token(name, scopes) {
    return execFileSync(
      bin,
      [...base, "token", "create", "--name", name, "--scopes", scopes, "--client", name],
      { env, encoding: "utf8" },
    ).trim();
  }
  const recorder =
    empty && process.env.TEST_SPEECH_WAV ? () => token("recorder", "transcript:write") : null;
  const owner = token("console", "owner"),
    agents = empty
      ? []
      : [
          token("Codex", "memory:read,memory:write,project:demo,project:unreg-proj"),
          token("Muse", "memory:read,memory:write,project:demo"),
        ];
  await start(
    bin,
    [...base, "--port", String(p), "--require-token"],
    {
      ...env,
      ...(recorder
        ? {
            MEMOBATON_ASR_MODEL_DIR: process.env.TEST_ASR_MODEL_DIR,
            MEMOBATON_SHERPA_LIB_DIR: process.env.TEST_SHERPA_LIB_DIR,
            MEMOBATON_VOICEPRINT_MODEL: process.env.TEST_SPEAKER_MODEL,
            MEMOBATON_SEGMENTATION_MODEL: process.env.TEST_SEGMENTATION_MODEL,
          }
        : {}),
      MEMOBATON_ADVERTISED_URLS: "https://demo.invalid",
    },
    url + "/api/instance",
  );
  async function post(path, token, body, extra = {}) {
    const r = await fetch(url + "/api/" + path, {
      method: "POST",
      headers: {
        Authorization: "Bearer " + token,
        "X-MemoBaton-Admin": "1",
        "Content-Type": "application/json",
        ...extra,
      },
      body: JSON.stringify(body),
    });
    if (!r.ok && r.status !== 409) throw Error(path + " " + r.status + " " + (await r.json()).code);
    return r;
  }
  if (empty) return { p, owner, recorder, dbPath: root + "/" + p + "/memobaton.sqlite3" };
  assert.equal((await post("projects", owner, { id: "demo", display_name: "隔离项目" })).ok, true);
  assert.equal(
    (await post("admin/tokens/revoke", owner, { name: "Codex" }, { "X-MemoBaton-Instance-Id": "other" }))
      .status,
    409,
  );
  // Seed non-project sessionless records and an unregistered project BEFORE demo
  // turns so demo stays in the Home top-5 recent activity list.
  const earlier = new Date(Date.now() - 3600 * 1000).toISOString();
  await post("context/report", agents[0], {
    message_id: "np-a",
    occurred_at: earlier,
    turn: { user: "非项目独立A", reply: "非项目回复A" },
  });
  await post("context/report", agents[0], {
    message_id: "np-b",
    occurred_at: earlier,
    turn: { user: "非项目独立B", reply: "非项目回复B" },
  });
  await post("context/report", agents[0], {
    project_id: "unreg-proj",
    message_id: "solo-a",
    occurred_at: earlier,
    turn: { user: "独立项目记录A", reply: "独立项目回复A" },
  });
  await post("context/report", agents[0], {
    project_id: "unreg-proj",
    message_id: "solo-b",
    occurred_at: earlier,
    turn: { user: "独立项目记录B", reply: "独立项目回复B" },
  });
  for (let i = 0; i < agents.length; i++)
    await post("context/report", agents[i], {
      project_id: "demo",
      session_id: "same",
      message_id: "test" + i,
      turn: { user: "来源" + i, reply: "回复" + i },
    });
  await post("todos", owner, { title: "更新文档", project_id: "demo" });
  await post("todos", owner, { title: "更新文档" });
  return { p, owner, post };
}
let browser, page;
async function main() {
  const a = await backend(),
    b = await backend(),
    empty = await backend(true),
    web = await port(),
    url = "http://127.0.0.1:" + web;
  await start(
    process.execPath,
    ["node_modules/vite/bin/vite.js", "--port", String(web)],
    { ...env, MEMOBATON_WEB_PORTS: [a.p, b.p, empty.p].join(",") },
    url,
  );
  browser = await chromium.launch({
    executablePath: process.env.CHROME_BIN,
    args: ["--disable-background-networking"],
  });
  // Client links grant owner access. Show the warning before claiming in either language.
  for (const locale of ["zh-CN", "en-US"]) {
    const zh = locale === "zh-CN";
    const invite = await (await a.post("admin/pairing-links", a.owner, {
      base_url: "http://127.0.0.1:" + a.p, purpose: "mobile_client",
    })).json();
    const tab = await browser.newPage({ locale });
    tab.setDefaultTimeout(6000);
    await tab.route("**/*", (r) => r.request().url().startsWith(url + "/") ? r.continue() : r.abort());
    let claims = 0;
    tab.on("request", (r) => { if (r.url().endsWith("/api/pair/claim")) claims++; });
    await tab.goto(url + "/" + new URL(invite.url).hash);
    const confirm = tab.getByRole("button", { name: zh ? "确认配对并连接" : "Confirm pairing and connect" });
    await confirm.waitFor();
    assert.equal(await tab.getByText(zh ? /完整所有者权限/ : /full owner access/).count(), 1);
    assert(!new URL(tab.url()).hash);
    assert.equal(claims, 0);
    const received = tab.waitForResponse((r) => r.url().endsWith("/api/context/get_my_permissions"));
    await confirm.click();
    const identity = await (await received).json();
    assert.deepEqual(identity.scopes, ["owner"]);
    assert.equal(claims, 1);
    await tab.locator('nav [data-a="today"]').waitFor();
    assert.equal(await tab.locator("nav [data-a=system]").count(), 1);
    if (zh) {
      await tab.locator("nav [data-a=manage]").click();
      await tab.getByRole("button", { name: "Agent 管理", exact: true }).click();
      await tab.locator(".agentAccess [role=switch]").waitFor();
    }
    await tab.close();
  }
  console.log("PASS desktop Web bilingual paired owner grants, explicit claim and Agent settings");
  page = await browser.newPage({ locale: "zh-CN" });
  page.setDefaultTimeout(4200);
  const errors = [];
  page.on("pageerror", (e) => errors.push(e.name));
  page.on("response", (r) => {
    if (r.status() >= 400) console.log(r.status(), new URL(r.url()).pathname);
  });
  await page.route("**/*", (r) =>
    r
      .request()
      .url()
      .startsWith(url + "/")
      ? r.continue()
      : r.abort(),
  );
  const nav = (key) => page.locator('nav [data-a="' + key + '"]').click();
  await page.goto(url);
  const click = (label) => page.getByRole("button", { name: label, exact: true }).first().click();
  const see = (t) => page.getByText(t, { exact: false }).first().waitFor();
  async function login(i, t) {
    await page.locator("select").selectOption(String(i));
    await page.locator("[name=token]").fill(t.owner);
    await click("连接");
    await nav("today");
    await see("隔离项目");
  }
  await page.locator("select").selectOption("2");
  await page.locator("[name=token]").fill(empty.owner);
  await click("连接");
  await page.locator(".home .agentWelcome button").waitFor();
  await nav("manage");
  await click("Agent 管理");
  const agentAccess = page.locator(".agentAccess [role=switch]");
  page.once("dialog", d => d.accept());
  await agentAccess.click();
  await page.locator(".agentAccess [aria-checked=false]").waitFor();
  for (const hub of [a, b, empty]) {
    const response = await fetch("http://127.0.0.1:" + hub.p + "/api/admin/agents/access", {
      headers: { Authorization: "Bearer " + hub.owner },
    });
    assert.equal((await response.json()).enabled, hub !== empty);
  }
  await agentAccess.click();
  await page.locator(".agentAccess [aria-checked=true]").waitFor();
  console.log("PASS Agent access changes only the selected hub");
  await require("./network.cjs")(page, nav, click, see);
  await nav("today");
  await see("其他现实活动");
  const rail = page.locator("#sort .move a");
  await rail.nth(1).hover();
  await page.locator("#navPeek .agenda").waitFor();
  assert.equal(
    await page
      .locator("#content h1")
      .innerText()
      .then((x) => x.startsWith("今天")),
    true,
  );
  await page.mouse.move(1, 1);
  await rail.first().dragTo(rail.nth(1));
  await page.reload();
  assert.equal(await rail.first().getAttribute("data-a"), "tasks");
  await rail.first().press("Alt+ArrowDown");
  await rail.nth(1).press("Alt+ArrowUp");
  await page.reload();
  assert.equal(await rail.first().getAttribute("data-a"), "tasks");
  await rail.first().press("Alt+ArrowDown");
  await page.locator("main .gear[title=首页设置]").click();
  await page.getByRole("switch", { name: "其他现实活动" }).click();
  await nav("today");
  await page.locator(".home .agentWelcome button").waitFor();
  assert.equal(await page.locator(".home > section").count(), 2);
  await page.locator("main .gear[title=首页设置]").click();
  await page.getByRole("switch", { name: "其他现实活动" }).click();
  await nav("today");
  await require("./agenda.cjs")(page);
  await nav("audio");
  await click("设置");
  await page.getByRole("button", { name: /已授权录音设备/ }).click();
  assert.equal(await page.getByRole("button", { name: /暂停接收|恢复接收/ }).count(), 0);
  const pause = await fetch("http://127.0.0.1:" + empty.p + "/api/admin/listening/pause", {
    method: "POST",
    headers: { Authorization: "Bearer " + empty.owner, "X-MemoBaton-Admin": "1", "Content-Type": "application/json" },
    body: JSON.stringify({ paused: true }),
  });
  assert.equal(pause.status, 200);
  await nav("today");
  await nav("audio");
  await click("设置");
  await page.getByRole("button", { name: /已授权录音设备/ }).click();
  await see("中心已暂停接收");
  await click("恢复接收");
  await page.getByText("中心已暂停接收").waitFor({ state: "hidden" });
  await require("./speech.cjs")(page, empty, nav);
  await nav("network");
  await see("demo.invalid");
  await page.route("https://demo.invalid/api/instance", async (route) => {
    const headers = route.request().headers();
    assert(!headers.authorization && !headers.cookie);
    await route.fulfill({
      headers: { "access-control-allow-origin": "*" },
      json: { instance_id: "different" },
    });
  });
  await click("检测实例（不发送凭据）");
  await see("实例不匹配");
  await nav("library");
  await click("接入 Agent");
  await click("非本地");
  await see("实例不匹配");
  await click("Codex");
  assert(await page.getByRole("button", { name: "授权并生成配置" }).isDisabled());
  await page.keyboard.press("Escape");
  await nav("manage");
  await click("智能整理设置");
  await see("当前生效模型");
  const semanticUrl = "http://127.0.0.1:" + empty.p + "/api/admin/plugins/semantic/config";
  const headers = { Authorization: "Bearer " + empty.owner, "X-MemoBaton-Admin": "1", "Content-Type": "application/json" };
  assert((await fetch(semanticUrl, { method: "PUT", headers, body: JSON.stringify({ min_score: 0.65 }) })).ok);
  assert.equal(await page.getByText(/仍可回查原文|相似度阈值|录音上传后等待/).count(), 0);
  const index = page.getByText("语义检索索引", { exact: true });
  await index.click();
  await page.getByRole("button", { name: "重建索引", exact: true }).waitFor();
  await index.click();
  await require("./rules.cjs")(page, click, see);
  const writes = [];
  await page.route("**/api/admin/llm", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    const data = route.request().postDataJSON();
    writes.push(data);
    await route.fulfill({ json: { ok: true, configured: true } });
  });
  const save = async (host) => {
    await page.getByPlaceholder("完整 API 地址").fill("https://" + host + ".invalid/v1");
    await page.getByPlaceholder("模型名称").fill("model");
    await click("保存接入点");
    await see("已保存到本次会话");
  };
  await save("primary");
  assert.equal(writes.length, 0);
  let unexpectedDialogs = 0;
  const rejectDialog = (d) => {
    unexpectedDialogs++;
    return d.dismiss();
  };
  page.on("dialog", rejectDialog);
  await click("启用此接入点");
  await see("已应用 model");
  await click("启用此接入点");
  await see("已应用 model");
  assert.equal(unexpectedDialogs, 0);
  await click("备用接入点");
  await save("backup");
  await click("启用此接入点");
  await see("已应用 model");
  assert.equal(unexpectedDialogs, 0);
  assert(writes.every((x) => x.consent));
  assert.equal(writes.length, 3);
  page.off("dialog", rejectDialog);
  // Real Rust backend loopback local LLM lifecycle: configure -> verify masked secret -> relogin persistence -> disable
  await page.unroute("**/api/admin/llm");
  const fakeKey = "sk-fake-secret-never-display";
  await page.getByRole("button", { name: "主接入点", exact: true }).click();
  await page.getByLabel("选择接入点").selectOption("Ollama 本机");
  await page.getByPlaceholder("完整 API 地址").fill("http://127.0.0.1:11434");
  await page.getByPlaceholder("模型名称").fill("qwen2.5-local");
  await click("保存接入点");
  await see("已保存到本次会话");
  await page.getByPlaceholder("API 密钥（按需输入）").fill(fakeKey);
  await click("启用此接入点");
  await see("已应用 qwen2.5-local");
  await see("已启用（本机处理）");
  await see("qwen2.5-local");
  await see("http://127.0.0.1:11434");
  await see("已保存（不显示明文）");
  await see("仅本机处理，无需外发");
  assert(!(await page.content()).includes(fakeKey), "plaintext api key leaked in DOM");
  // Disconnect and relogin to the same empty backend to confirm server persistence
  await page.locator(".instance").click();
  await click("断开当前连接并返回登录页");
  await page.locator("select").selectOption("2");
  await page.locator("[name=token]").fill(empty.owner);
  await click("连接");
  await nav("manage");
  await click("智能整理设置");
  await see("已启用（本机处理）");
  await see("qwen2.5-local");
  await see("已保存（不显示明文）");
  assert.equal(await page.getByPlaceholder("完整 API 地址").inputValue(), "http://127.0.0.1:11434");
  assert.equal(await page.getByPlaceholder("模型名称").inputValue(), "qwen2.5-local");
  assert.equal(await page.locator(".endpointFields [type=password]").getAttribute("placeholder"), "未修改");
  assert(!(await page.content()).includes(fakeKey), "plaintext api key leaked after relogin");
  assert.equal(await page.getByLabel(/相似度阈值/).count(), 0);
  const { config } = await (await fetch(semanticUrl, { headers })).json();
  assert(Math.abs(config.min_score - 0.65) < 0.00001);
  await click("停用后端模型");
  await see("已停用");
  await nav("system");
  await see("运行状态");
  await page.locator(".backupRow summary").click();
  await see("暂无备份记录");
  if(!empty.recorder) {
    // The failure fixture has two database records with no WAV files.
    const failed = page.waitForResponse(r=>r.url().endsWith("/admin/backups/create"));
    await click("创建备份");
    assert.equal((await failed).status(),500);
    await page.getByRole("checkbox",{name:"包含原始录音"}).uncheck();
  }
  await click("创建备份");
  await see("已创建备份");
  // P1 Resource Pack Lifecycle panel
  await page.locator('[data-testid="resources-panel"]').waitFor();
  await page.locator('[data-testid="resources-panel"] > summary').click();
  await see("宿主环境");
  await page.locator('[data-testid="resources-panel"] summary').filter({ hasText: "校验清单" }).click();
  await page
    .locator('[data-testid="resources-panel"] textarea')
    .first()
    .fill(
      JSON.stringify({
        id: "semantic-test",
        version: "1.0.0",
        kind: "semantic",
        sha256: "a".repeat(64),
        key_id: "unknown",
        signature: "fake-not-valid-ed25519",
      }),
    );
  await click("校验清单");
  await see("未通过 / 待验证");
  await nav("network");
  const identity = await (await fetch("http://127.0.0.1:" + empty.p + "/api/instance")).json();
  await page.route("https://demo.invalid/api/instance", (route) =>
    route.fulfill({headers: {"access-control-allow-origin":"*"},json:{instance_id:identity.instance_id}}));
  await click("检测实例（不发送凭据）");
  await see("当前浏览器可达 · 实例一致");
  // P1 One-Time Pairing Link + Offline SVG QR + Preview (non-consuming) + Claim
  await nav("devices");
  await click("客户端");
  await see("一次性跨设备配对链接");
  const purposes = page.getByRole("group", { name: "配对用途" }).getByRole("button");
  assert.deepEqual(await purposes.allTextContents(), ["客户端", "录音设备", "浏览器访问"]);
  const note = page.getByLabel("设备备注（必填）");
  await note.fill(" 　");
  assert(await page.getByRole("button", { name: "生成一次性配对链接" }).isDisabled());
  await note.fill("  书房设备  ");
  for (const [index, purpose, scopes] of [
    [1, "device_record", ["transcript:write"]],
    [2, "mobile_client", ["owner"]],
  ]) {
    await purposes.nth(index).click();
    assert.equal(await page.getByLabel("客户端权限").count(), 0);
    const created = page.waitForResponse(r => r.url().endsWith("/api/admin/pairing-links") && r.request().method() === "POST");
    await click("生成一次性配对链接");
    const response = await created;
    const request = response.request().postDataJSON();
    assert.equal(request.ttl_secs, 600);
    assert.equal(request.display_name, "书房设备");
    assert.equal(request.management, purpose === "mobile_client" ? true : undefined);
    const grant = await response.json();
    assert.equal(Date.parse(grant.expires_at) - Date.parse(grant.created_at), 600000);
    assert.equal(grant.purpose, purpose);
    assert.deepEqual(grant.scopes, scopes);
    if (purpose === "device_record") {
      const details = page.locator("details summary").filter({ hasText: "粘贴 #pair= 配对链接" });
      await details.click();
      await page.getByPlaceholder("https://.../#pair=... 或 #pair=...").fill(new URL(grant.url).hash);
      await click("预览链接");
      await see("请在电脑托盘或兼容的录音设备上兑换");
      assert.equal(await page.getByRole("button", { name: "立即兑换" }).count(), 0);
      await details.click();
    }
    const claim = () => fetch("http://127.0.0.1:" + empty.p + "/api/pair/claim", {
      method: "POST", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ secret: grant.secret, expected_purpose: purpose, expected_instance_id: grant.instance_id }),
    });
    assert.deepEqual((await (await claim()).json()).scopes, scopes);
    assert.equal((await claim()).status, 409);
  }
  const issued = page.locator('[data-testid="issued-pairing-card"]');
  await issued.getByText(/权限：owner/).waitFor();
  const mobileUrl = (await issued.locator("pre").innerText()).trim();
  assert(mobileUrl.startsWith("https://demo.invalid/mobile/#pair="));
  await click("电脑浏览器链接");
  assert((await issued.locator("pre").innerText()).trim() === mobileUrl.replace("/mobile/", "/"));
  await purposes.first().click();
  await see("此链接授予完整所有者权限");
  assert.equal(await issued.count(), 0);
  await click("生成一次性配对链接");
  await page.locator('[data-testid="issued-pairing-card"]').waitFor();
  await page.locator('[data-testid="pairing-qr-svg"]').waitFor();
  const issuedUrl = (await page.locator('[data-testid="issued-pairing-card"] pre').innerText()).trim();
  assert(issuedUrl.includes("#pair="), "expected #pair= fragment in issued URL");
  const pairFragment = "#" + issuedUrl.split("#")[1];
  await page
    .locator('[data-testid="issued-pairing-card"]')
    .getByRole("button", { name: "隐藏" })
    .click();
  assert.equal(await page.locator('[data-testid="issued-pairing-card"]').count(), 0);
  // Preview does NOT consume; claim succeeds once and updates status to 已兑换
  await page.locator("details summary").filter({ hasText: "粘贴 #pair= 配对链接" }).click();
  await page.getByPlaceholder("https://.../#pair=... 或 #pair=...").fill(pairFragment);
  await click("预览链接");
  await see("预览成功（未消耗凭证）");
  await click("立即兑换");
  await see("配对兑换成功");
  await see("已兑换");
  await page.getByRole("button", { name: "隐藏" }).first().click();
  await page.keyboard.press("Escape");
  await page.locator(".instance").click();
  await click("断开当前连接并返回登录页");
  await login(0, a);
  await page.screenshot({ path: "node_modules/home.png" });
  // Same-title todos in different projects display distinct project tags
  const dupTodos = page.locator(".home .task").filter({ hasText: "更新文档" });
  await dupTodos.nth(1).waitFor();
  assert.equal(await dupTodos.count(), 2);
  assert.equal(await dupTodos.filter({ hasText: "隔离项目" }).count(), 1);
  await nav("library");
  await see("unreg-proj");
  for (const suffix of ["A", "B"]) {
    await page
      .locator(".entry")
      .filter({ hasText: "非项目独立" + suffix })
      .click();
    await see("非项目回复" + suffix);
    await click("返回");
    await page.locator(".bundle .chat-tag").filter({ hasText: "unreg-proj" }).click();
    await page
      .locator(".entry")
      .filter({ hasText: "独立项目记录" + suffix })
      .click();
    await see("独立项目回复" + suffix);
    await click("返回");
    await click("返回");
  }
  await page.locator(".bundle").filter({ hasText: "隔离项目" }).locator(".flex").first().hover();
  await page.locator(".bundle").filter({ hasText: "隔离项目" }).getByText("隐藏项目").click();
  await see("已隐藏 1");
  await page.locator(".instance").click();
  await click("断开当前连接并返回登录页");
  await login(1, b);
  await nav("library");
  await see("隔离项目");
  assert.equal(await page.getByText("已隐藏 1").count(), 0);
  await page.setViewportSize({ width: 390, height: 844 });
  assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  assert.equal(await page.getByText(/已撤权/).count(), 0);
  assert.deepEqual(errors, []);
  console.log(
    "PASS three isolated Rust instances, empty state, todos, plugin dependencies, intercepted model consent, unregistered projects, sessionless material, isolation",
  );
}
main()
  .catch(async (e) => {
    console.error(e.stack.slice(0, 420));
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    for (const p of kids) p.kill();
    fs.rmSync(root, { recursive: true, force: true });
  });
