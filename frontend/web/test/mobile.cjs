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
let browser;
async function test() {
  const p = await port(),
    url = "http://127.0.0.1:" + p,
    lan = "http://192.168.7.22:" + p,
    base = ["--data-dir", root];
  const owner = execFileSync(
    bin,
    [...base, "token", "create", "--name", "desktop", "--scopes", "owner", "--client", "console"],
    { env, encoding: "utf8" },
  ).trim();
  await start(
    bin,
    [
      ...base,
      "--port",
      String(p),
      "--require-token",
      "--web-dir",
      "dist",
      "--mobile-dir",
      process.env.TEST_MOBILE_DIST || "../mobile/dist",
    ],
    {...env,MEMOBATON_EXTERNAL_ACCESS:"1"},
    url + "/api/instance",
  );
  const post = async (path, body) => {
    const r = await fetch(url + "/api/" + path, {
      method: "POST",
      body: JSON.stringify(body),
      headers: {
        authorization: "Bearer " + owner,
        "X-MemoBaton-Admin": "1",
        "content-type": "application/json",
      },
    });
    assert.equal(r.status, 200, path);
    return r.json();
  };
  browser = await chromium.launch({ args: ["--disable-background-networking"] });
  await require("./cloud-speech.cjs")(browser, url, owner);
  await require("../../mobile/test/settings.cjs")(browser, url, owner);
  await require("./management.cjs")(browser, url, owner, post);
  await post("todos", { title: "手机回读待办" });
  await post("context/report", {
    message_id: "test1",
    session_id: "alpha",
    turn: { user: "桌面端发来的需求", reply: "已收到材料" },
  });
  const page = await browser.newPage({
    locale: "zh-CN",
    viewport: { width: 390, height: 844 },
    isMobile: true,
    hasTouch: true,
  });
  page.setDefaultTimeout(6500);
  // Exercise the LAN origin in Chromium without exposing this fixture on a real interface.
  await page.route("**/*", async r => {
    const target = r.request().url();
    if (!target.startsWith(lan + "/")) return r.abort();
    const headers = r.request().headers();
    headers.host = new URL(lan).host;
    const response = await r.fetch({url:url + target.slice(lan.length), headers, maxRedirects:0});
    if (response.status() >= 400) console.log(response.status(),new URL(target).pathname);
    return r.fulfill({response});
  });
  page.on("pageerror", (e) => console.log(e.name));

  const desktop = await browser.newPage({ locale: "zh-CN", viewport: { width: 1400, height: 820 } });
  desktop.setDefaultTimeout(6000);
  await desktop.route("**/*", (r) =>
    r
      .request()
      .url()
      .startsWith(url + "/")
      ? r.continue()
      : r.abort(),
  );
  const ticket = await post("admin/console-launch-ticket", {});
  await desktop.goto(url + "/#launch=" + ticket.ticket);
  await desktop.locator("nav [data-a=devices]").click();
  await desktop.getByRole("button", { name: "客户端", exact: true }).click();
  await desktop.getByLabel("客户端权限").selectOption("management");
  assert(await desktop.getByRole("button", { name: "生成一次性配对链接" }).isDisabled());
  await desktop.getByRole("dialog").getByRole("button", {name:"关闭",exact:true}).click();
  await desktop.locator("nav [data-a=network]").click();
  await desktop.getByRole("button",{name:"配置地址",exact:true}).click();
  const draft = desktop.getByRole("dialog").locator("textarea");
  await draft.fill("http://example.org");
  await desktop.getByText("保存接入地址",{exact:true}).click();
  await desktop.getByText(/请填写 HTTPS 地址或局域网/).waitFor();
  await draft.fill(lan);
  await desktop.getByText("保存接入地址",{exact:true}).click();
  await desktop.getByText(lan + "/mcp",{exact:true}).waitFor();
  await desktop.reload();
  await desktop.locator("nav [data-a=devices]").click();
  await desktop.getByRole("button",{name:"客户端",exact:true}).click();
  await desktop.getByLabel("接入方式",{exact:true}).and(desktop.locator("select:enabled")).waitFor();
  assert.equal(await desktop.getByLabel("接入方式",{exact:true}).inputValue(),lan);
  await desktop.getByRole("dialog").getByText(/HTTP 会明文/).waitFor();
  if (process.env.TEST_MOBILE_SHOTS)
    await desktop.screenshot({path:process.env.TEST_MOBILE_SHOTS + "/lan-address.png"});
  await desktop.getByLabel("设备备注（必填）").fill("手机");
  await desktop.getByRole("button",{name:"生成一次性配对链接"}).click();
  const link = await desktop.locator('[data-testid="issued-pairing-card"] pre').innerText();
  assert(link.startsWith(lan+"/mobile/#pair="));
  await desktop.getByRole("button",{name:"隐藏", exact:true}).first().click();
  const deniedReads = [];
  page.on("response",r=>{
    if(r.status()===403) deniedReads.push(new URL(r.url()).pathname);
  });
  await page.goto(link);
  await page.getByText(/完整所有者权限/).waitFor();
  await page.getByRole("button", { name: "确认配对", exact: true }).waitFor();
  const claim = page.waitForResponse((r) => r.url().endsWith("/api/pair/claim"));
  await page.getByRole("button", { name: "确认配对", exact: true }).click();
  assert.equal((await claim).status(), 200);
  assert(!new URL(page.url()).hash);
  await page.getByText("桌面端发来的需求", { exact: true }).first().waitFor();
  const checkbox = page.getByRole("checkbox", { name: "手机回读待办" });
  await checkbox.waitFor();
  const shot = async (p, name) => {
    if (process.env.TEST_MOBILE_SHOTS)
      await p.screenshot({ path: process.env.TEST_MOBILE_SHOTS + "/" + name + ".png" });
  };
  await shot(page, "paired");
  const change = page.waitForResponse(
    (r) => r.url().includes("/api/todos/") && r.request().method() === "PATCH",
  );
  await checkbox.click();
  assert.equal((await change).status(), 200);
  await page.reload();
  await page.getByText("今天的待办已全部完成").waitFor();
  const list = await fetch(url + "/api/todos", { headers: { authorization: "Bearer " + owner } }).then((r) =>
    r.json(),
  );
  assert.equal(list.items[0].status, "done");
  await page.locator(".phoneNav .allButton").click();
  await page.locator(".mobileMenu [data-a=system]").waitFor();
  await page.locator(".mobileMenu [data-a=manage]").click();
  await page.getByRole("button", { name: "Agent 管理", exact: true }).click();
  await page.locator(".agentAccess [role=switch]").waitFor();
  assert.deepEqual(deniedReads,[]);
  await desktop.getByRole("dialog").getByRole("button", { name: "关闭", exact: true }).click();
  const device = desktop.locator("article").filter({ hasText: "管理设备" });
  await device.waitFor();
  await shot(desktop, "connected");
  desktop.once("dialog", (d) => d.accept());
  const remove = desktop.waitForResponse(
    (r) => r.request().method() === "DELETE" && r.url().includes("/api/admin/devices/"),
  );
  await device.getByRole("button", { name: "移除" }).click();
  assert.equal((await remove).status(), 200);
  await device.waitFor({ state: "detached" });
  const denied = page.waitForResponse((r) => r.url().endsWith("/api/context/get_my_permissions"));
  await page.reload();
  assert.equal((await denied).status(), 401);
  await desktop.locator("nav [data-a=library]").click();
  const button = name => desktop.getByRole("button",{name,exact:true}).first();
  await desktop.getByRole("button",{name:/接入(第一个)? Agent/}).first().click();
  await button("非本地").click();
  const dialog = desktop.locator("dialog.agentDialog[open]");
  assert.equal(await dialog.getByLabel("远程地址").inputValue(),lan+"/mcp");
  for(const [name,path] of [["Codex","/mcp"],["仅支持 Skill 的 Agent","/api/skill"]]) {
    await dialog.getByRole("button",{name,exact:true}).click();
    await dialog.getByRole("button",{name:"生成配置预览"}).click();
    await dialog.locator(".preview-box").filter({hasText:lan+path}).waitFor();
    assert(await dialog.getByRole("button",{name:"授权并生成配置"}).isEnabled());
    await dialog.getByRole("button",{name:"返回选择客户端"}).click();
  }
  await require("../../mobile/test/language.cjs")(browser, url, post, owner);
  await require("../../mobile/test/voice-status.cjs")(browser, url, owner);
  console.log("PASS LAN MCP and Skill configuration previews");
  console.log(
    "PASS LAN management link through loopback fixture, paired owner settings and Agent access, separate browser sessions, dialogue, todo change, refresh, revoke",
  );
}
test()
  .catch((e) => {
    console.log(
      e.name,
      e.stack
        .split("\n")
        .filter((s) => s.includes("mobile.cjs"))
        .map((s) => s.slice(-28)),
    );
    process.exitCode = 1;
  })
  .finally(async () => {
    await browser?.close();
    kids.forEach((k) => k.kill());
    fs.rmSync(root, { recursive: true, force: true });
  });
