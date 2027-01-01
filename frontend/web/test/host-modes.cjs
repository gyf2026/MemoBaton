// Run after building both apps. All UI files and API replies are served in memory by Playwright.
const { chromium } = require("playwright-core");
const assert = require("node:assert/strict");
const path = require("node:path");
const origin = "http://127.0.0.1:19001";
const url = "https://phone.example.ts.net";
const instance = "offline-hub";
const shots = process.env.TEST_NETWORK_SHOTS;
async function test(browser, mobile) {
  const page = await browser.newPage({ locale: "zh-CN", viewport: mobile ? { width: 320, height: 720 } : { width: 1280, height: 900 },
    hasTouch: mobile, isMobile: mobile, serviceWorkers: "block" });
  page.setDefaultTimeout(4000);
  const errors = [];
  page.on("pageerror", e => { errors.push(e.message); console.log(e.message); });
  const button = name => page.getByRole("button", {name, exact:true}).first();
  const shot = async name => { if (shots) await page.screenshot({path:path.join(shots, name + ".png")}); };
  await page.route("**/*", async route => {
    const u = new URL(route.request().url());
    if (u.origin !== origin) { errors.push(u.origin); return route.abort(); }
    if (!u.pathname.startsWith("/api/")) {
      const file = u.pathname === "/" ? "index.html" : u.pathname.slice(1);
      return route.fulfill({path:path.resolve(__dirname, mobile ? "../../mobile/dist" : "../dist", file)});
    }
    const json = {
      "/api/instance": {instance_id:instance},
      "/api/context/get_my_permissions": {source:"fixture", scopes:["owner"], allowed_tools:["list_todos","list_project_history"]},
      "/api/core/status": {instance_id:instance, external_access:true, advertised_urls:[url, url + "/"]},
      "/api/admin/network/status": {require_token:true, lan_ipv4s:[], bind_host:"127.0.0.1", bind_port:19001,
        advertised_urls:mobile ? [] : [url], tailscale:{logged_in:true, tailnet_ips:[], funnel_enabled:false, funnel_urls:[], serve_urls:[url]}},
    }[u.pathname] || {people_scope:{watchlist:false}, items:[], tokens:[], plugins:[], total:0};
    return route.fulfill({json});
  });
  if (mobile) await page.addInitScript(({instance, origin}) => {
    const target = {id:"local", mode:"local", runtime:"rust", baseUrl:origin, label:"模拟中心"};
    window.actions = [];
    window.host = {instance_id:instance, available:true, lan_urls:[], lan_state:"off", tailscale_mode:"off", tailscale_state:"off"};
    window.memobatonAndroid = {
      getState: () => JSON.stringify({mode:"local", loopback_url:origin, local_host_running:true, local_auth_ready:true}),
      loadTargetsConfig: () => JSON.stringify({activeTargetId:"local", targets:[target]}),
      getTargetToken: () => "fixture",
      getNetworkState: () => JSON.stringify(window.host),
      setNetwork(action, id) {
        if (id !== instance) throw Error("wrong instance");
        window.actions.push(action);
        if (action !== "refresh") Object.assign(window.host, {tailscale_mode:action,
          tailscale_state:action === "off" ? "off" : "starting", tailscale_error:""});
        return JSON.stringify(window.host);
      },
      async proxyRequestAsync(id, payload) {
        const {url, method, body, headers} = JSON.parse(payload);
        const res = await fetch(url, {method, body, headers});
        const result = JSON.stringify({status:res.status, headers:Object.fromEntries(res.headers), body:await res.text()});
        dispatchEvent(new CustomEvent("memobaton:proxy", {detail:{id, result}}));
      },
    };
  }, {instance, origin});
  try {
    await page.goto(origin);
    if (mobile) {
      await page.locator(".phoneNav .allButton").click();
      await page.locator(".mobileMenu [data-a=network]").click();
      await page.locator(".tunnelModes").waitFor();
      const modes = page.locator(".tunnelModes");
      const actions = () => page.evaluate(() => window.actions.filter(a => a !== "refresh"));
      const update = patch => page.evaluate(p => Object.assign(window.host, p), patch);
      const refresh = async patch => {
        await update(patch);
        await button("刷新状态").evaluate(el => el.click());
      };
      const risk = accept => page.once("dialog", async d => {
        assert.match(d.message(), /互联网.*中断/);
        await (accept ? d.accept() : d.dismiss());
      });
      async function check(label, state, name) {
        await page.locator(".hostAccess [role=status]").first().filter({hasText:state}).waitFor();
        assert.deepEqual(await modes.locator("button").allTextContents(), ["关闭","Tailscale 私网","Funnel 公网"]);
        assert.deepEqual(await modes.locator("[aria-pressed=true]").allTextContents(), [label]);
        assert(await page.locator("main").evaluate(el => el.scrollWidth <= el.clientWidth + 1));
        if (name) await shot(name);
      }
      await check("关闭","已关闭","off");
      assert.deepEqual(await actions(), []);
      await button("Tailscale 私网").click();
      await check("Tailscale 私网","正在开启");
      const running = {tailscale_state:"running", tailscale_url:url};
      await refresh(running);
      await check("Tailscale 私网","本机已就绪","private");
      risk(false);
      await button("Funnel 公网").click();
      await check("Tailscale 私网","本机已就绪");
      assert.deepEqual(await actions(), ["serve"]);
      risk(true);
      await button("Funnel 公网").click();
      await check("Funnel 公网","正在开启","starting");
      assert.equal(await page.getByText(url, {exact:false}).count(), 0);
      await refresh({tailscale_state:"error", tailscale_error:"证书申请失败"});
      await check("Funnel 公网","启动失败","failure");
      assert.equal(await page.getByText(url, {exact:false}).count(), 0);
      await button("Tailscale 私网").click();
      await refresh(running);
      risk(true);
      await button("Funnel 公网").click();
      await refresh({tailscale_state:"running", tailscale_url:""});
      await check("Funnel 公网","尚未确认就绪");
      await refresh(running);
      await check("Funnel 公网","本机已就绪","public");
      await button("Tailscale 私网").click();
      await refresh(running);
      await check("Tailscale 私网","本机已就绪");
      await button("关闭").click();
      await check("关闭","已关闭");
      assert.deepEqual(await actions(), ["serve","funnel","serve","funnel","serve","off"]);

      await update({...running, tailscale_mode:"serve"});
      await page.locator(".phoneNav .allButton").click();
      await page.locator(".mobileMenu [data-a=devices]").click();
      const pairing = page.locator("dialog[open]");
      const methods = pairing.getByLabel("接入方式", {exact:true});
      async function verifyMethod(label) {
        await pairing.locator(".pairingAddress").filter({hasText:url}).waitFor();
        assert.deepEqual(await methods.locator("option").allTextContents(), [label]);
      }
      await button("客户端").click();
      await verifyMethod("Tailscale 私网");
      await pairing.getByLabel("关闭",{exact:true}).click();
      await update({tailscale_mode:"funnel"});
      await button("客户端").click();
      await verifyMethod("Tailscale Funnel");
      await shot("pair");
      await button("前往网络管理").click();
      await modes.waitFor();
      await update({tailscale_mode:"serve"});
      await page.locator('#app[data-page=network] .backArrow').first().click();
      await verifyMethod("Tailscale 私网");
      await pairing.getByLabel("关闭",{exact:true}).click();
      // Return automatically only after the requested mode is ready and Core confirms the address.
      await button("客户端").click();
      await verifyMethod("Tailscale 私网");
      await button("前往网络管理").click();
      risk(true);
      await button("Funnel 公网").click();
      await check("Funnel 公网", "正在开启");
      await refresh({tailscale_state:"error", tailscale_error:"证书申请失败"});
      await check("Funnel 公网", "启动失败");
      await button("关闭").click();
      risk(true);
      await button("Funnel 公网").click();
      await refresh(running);
      await verifyMethod("Tailscale Funnel");
      await pairing.getByLabel("关闭",{exact:true}).click();
      await update({instance_id:"another-hub"});
      await button("客户端").click();
      await pairing.getByRole("alert").waitFor();
      assert.equal(await pairing.locator(".pairingAddress").count(), 0);
      assert(await methods.isDisabled());
    } else {
      await page.locator('[name=token]').fill("fixture");
      await button("连接").click();
      await page.getByText("网络管理",{exact:true}).first().click();
      await page.locator(".netConsent").waitFor(); await shot("web");
      assert.equal(await page.locator(".tunnelModes").count(), 0);
      assert(await button("开启 Tailscale Funnel").isDisabled());
      await page.getByText("检测到 Serve",{exact:true}).waitFor();
      await page.getByText("已连接设备",{exact:true}).first().click();
      await button("客户端").click();
      const dialog = page.locator("dialog[open]");
      await dialog.locator(".pairingAddress").filter({hasText:url}).waitFor();
      assert.deepEqual(await dialog.getByLabel("接入方式",{exact:true}).locator("option").allTextContents(), ["Tailscale 私网"]);
      await shot("web-pair");
    }
  } catch (e) {
    console.log(await page.locator("body").innerText());
    throw e;
  }
  assert.deepEqual(errors, []);
  await page.close();
}
(async () => {
  const browser = await chromium.launch({channel:"chrome", args:["--disable-background-networking"]});
  try {
    await Promise.all([test(browser, true), test(browser, false)]);
    console.log("PASS offline native mode switching, pairing refresh, hub isolation and web controls");
  }
  finally { await browser.close(); }
})();
