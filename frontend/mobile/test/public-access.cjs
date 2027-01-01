const assert = require("node:assert/strict");

// Same owner and disposable hub, with both Funnel implementations simulated.
module.exports = async function checkAccess(page, mode, zh) {
  const local = mode === "local";
  const button = name => page.getByRole("button", { name, exact: true }).first();
  const dialog = page.locator("dialog.agentDialog[open]");
  const checkWidth = async () => assert(await page.locator("main").evaluate(el => el.scrollWidth <= el.clientWidth + 1));
  const proxy = "https://proxy.example.org/hub";
  const funnel = "https://phone.example.ts.net";
  let enabled = false, stale = true, writes = 0, issued = 0;
  let reads = 0;
  const initial = ["https://existing.example.org"];
  let urls = initial;
  const intercept = async route => {
    const req = route.request(), path = new URL(req.url()).pathname;
    if (path === "/api/admin/network/funnel") {
      assert(!local && req.postDataJSON().public_access_consent);
      enabled = true;
      return route.fulfill({ json: { ok: true, enabled, funnel_url: funnel } });
    }
    if (path === "/api/admin/network/status")
      return route.fulfill({ json: {
        advertised_urls: urls, require_token: true, lan_ipv4s: [], bind_host: "127.0.0.1",
        tailscale: { logged_in: true, tailnet_ips: [], funnel_enabled: enabled, funnel_urls: enabled ? [funnel] : [] },
      } });
    if (path === "/api/admin/network/advertised") {
      writes++;
      if (writes === 1) return route.fulfill({ json: { ok: false, advertised_urls: urls } });
      urls = req.postDataJSON().urls;
      return route.fulfill({ json: { ok: true, advertised_urls: urls } });
    }
    if (path === "/api/core/status") {
      reads++;
      if (zh && local && reads === 1)
        return route.fulfill({ status: 503, json: { code: "test_unavailable" } });
      const response = await route.fetch();
      const json = await response.json();
      json.external_access = !local;
      json.advertised_urls = stale ? [] : [...urls, ...(enabled ? [funnel] : [])];
      return route.fulfill({ response, json });
    }
    if (["/api/admin/tokens", "/api/admin/pairing-links"].includes(path) && req.method() === "POST") {
      issued++;
      return route.abort();
    }
    return route.continue();
  };
  await page.route("**/api/**", intercept);
  const visit = async section => {
    await page.locator(".phoneNav .allButton").tap();
    if (section === "library") await page.getByRole("button", { name: zh ? "页面设置" : "Page settings", exact: true }).tap();
    await page.locator(".mobileMenu [data-a=" + section + "]").tap();
  };
  const network = page.locator('#app[data-page="network"]');
  const input = network.locator(".otherAddresses input");
  const checkOrder = async () => {
    const headings = network.locator(local ? ".hostAccess > section > h2" : ".networkLayout > div:first-child > section > h2");
    assert.deepEqual(await headings.allTextContents(), ["Tailscale", zh ? "其他公网 HTTPS" : "Other public HTTPS", zh ? "局域网" : "LAN"]);
    const tops = await headings.evaluateAll(items => items.map(el => el.getBoundingClientRect().top));
    assert(tops[0] < tops[1] && tops[1] < tops[2]);
    assert.equal(await input.count(), 1);
  };
  const save = button(zh ? "保存接入地址" : "Save address");
  const shot = async label => {
    if (process.env.TEST_MOBILE_SHOTS)
      await page.screenshot({path: process.env.TEST_MOBILE_SHOTS + "/" + label + "-" + mode + "-" + (zh ? "zh" : "en") + ".png"});
  };
  // The Chinese pass starts immediately after reload, before any Agent or network visit.
  if (zh) {
    stale = false;
    urls = [...initial, proxy];
    await visit("devices");
    assert.equal(reads, 0);
    const endpoint = page.getByLabel("接入方式", {exact: true});
    for (const entry of ["客户端", "管理与兑换配对链接"]) {
      await button(entry).tap();
      if (local && entry === "客户端") {
        const error = page.getByRole("alert").filter({hasText: "test_unavailable"});
        await error.getByRole("button", { name: "重试" }).tap();
      }
      const address = page.getByRole("button", { name: proxy, exact: true });
      await address.waitFor();
      assert.equal(await endpoint.inputValue(), initial[0]);
      await address.tap();
      await page.getByRole("dialog").getByRole("button", { name: "录音设备", exact: true }).tap();
      assert.deepEqual(await endpoint.locator("option").allTextContents(), ["局域网", "Tailscale Funnel", "其他公网 HTTPS"]);
      assert.equal(await endpoint.inputValue(), "https");
      assert.equal(await address.getAttribute("aria-pressed"), "true");
      await button("关闭").tap();
    }
    assert.equal(reads, local ? 3 : 2);
    const main = page.locator("#content");
    const types = page.locator(".deviceTypes button");
    const tops = await types.evaluateAll(items => items.map(el => el.getBoundingClientRect().top));
    assert.equal(tops.length, 3);
    assert.equal(new Set(tops).size, 1);
    await main.evaluate(el => el.scrollTop = 334.5);
    await types.nth(1).tap();
    const y = await main.evaluate(el => el.scrollTop);
    const pairing = page.locator("dialog[open]");
    assert.equal(await pairing.evaluate(el => el.scrollTop), 0);
    await endpoint.selectOption("funnel");
    await pairing.getByLabel("设备备注（必填）").fill("草稿");
    await button("去配置").tap();
    await network.locator(".backArrow").first().tap();
    await pairing.waitFor();
    assert.equal(await endpoint.inputValue(), "funnel");
    assert.equal(await pairing.getByLabel("设备备注（必填）").inputValue(), "草稿");
    assert.equal(await pairing.evaluate(el => el.scrollTop), 0);
    await button("关闭").tap();
    assert.equal(await main.evaluate(el => el.scrollTop), y);
    assert.equal(issued, 0);
    urls = initial;
    stale = true;
  }
  if (local) {
    // The native listener belongs to core status only, never the editable URL list.
    enabled = true;
    stale = false;
    await visit("network");
    await input.waitFor();
    await network.locator("h2").filter({ hasText: "Tailscale" }).waitFor();
    await network.getByRole("switch").waitFor();
    await checkWidth();
    await checkOrder();
    await shot("direct");
    await page.evaluate(() => Object.assign(window.host, {
      lan_state: "running", lan_enabled: true, lan_urls: ["http://192.168.7.22:8766"],
    }));
    const host = network.locator(".hostAccess");
    const purposes = host.locator(".pairingOptions button");
    await purposes.first().waitFor();
    assert.deepEqual(await purposes.allTextContents(), zh
      ? ["客户端", "录音设备", "其他记忆中心"] : ["Client", "Recorder", "Other hubs"]);
    const permissions = host.getByLabel(zh ? "客户端权限" : "Client permissions", {exact: true});
    assert.equal(await permissions.inputValue(), "management");
    await permissions.selectOption("basic");
    for (const index of [1, 2, 0]) {
      await purposes.nth(index).tap();
      assert.equal(await permissions.count(), index === 0 ? 1 : 0);
      await checkWidth();
    }
    assert.equal(await permissions.inputValue(), "basic");
    await page.evaluate(() => Object.assign(window.host, { lan_state: "off", lan_enabled: false, lan_urls: [] }));
    await purposes.first().waitFor({state: "detached"});
    for (const original of [initial, []]) {
      urls = original;
      writes = 1;
      await input.fill(proxy);
      await save.tap();
      const row = network.locator(".otherAddresses .line").filter({hasText: proxy});
      await row.waitFor();
      assert.deepEqual(urls, [...original, proxy]);
      page.once("dialog", d => d.accept());
      await row.getByRole("button").tap();
      await row.waitFor({state: "detached"});
      assert.deepEqual(urls, original);
      await input.waitFor();
    }
    enabled = false;
    await visit("devices");
    const deviceLink = button(zh ? "网络管理" : "Network");
    await deviceLink.tap();
    stale = false;
    await input.fill(proxy);
    await save.tap();
    await deviceLink.waitFor();
    assert.equal(await network.count(), 0);
    await button(zh ? "客户端" : "Client").tap();
    const method = page.getByLabel(zh ? "接入方式" : "Connection method", { exact: true });
    await method.and(page.locator("select:enabled")).waitFor();
    assert.equal(await method.inputValue(), proxy);
    await button(zh ? "关闭" : "Close").tap();
    urls = initial;
    writes = 0;
    stale = true;
  }
  if (zh) {
    await visit("manage");
    await button("Agent 管理").tap();
    await page.locator(".agentManager .line").filter({hasText: "云端个人助理"}).tap();
  } else {
    await visit("library");
    await page.locator(".agentWelcome").getByRole("button", { name: "Connect agent", exact: true }).tap();
  }
  const method = dialog.getByLabel(zh ? "远程地址" : "Remote address");
  await method.waitFor();
  assert.equal(await dialog.locator(".agentHint").count(), 0);
  const tabs = dialog.locator(".filters button");
  const methods = dialog.locator(".pick");
  assert.deepEqual(await tabs.allTextContents(), zh
    ? ["云端个人助理", "其他终端 Agent"] : ["Cloud assistant", "Agents on other devices"]);
  for (const index of [1, 0]) {
    await tabs.nth(index).tap();
    assert.equal(await methods.count(), 3);
    assert.match(await methods.first().innerText(), index ? /Codex/ : /Muse/);
    assert.match(await methods.nth(1).innerText(), index ? /Claude Code/ : /小豆|Bean/);
    assert.match(await methods.last().innerText(), /OAuth/);
    assert.match(await methods.first().innerText(), /示例|Examples/);
    await methods.last().tap();
    assert.equal(await methods.last().getAttribute("aria-expanded"), "true");
    assert.equal(await dialog.locator(".oauthSetup input").count(), 0);
    await methods.last().tap();
    assert.equal(issued, 0);
    assert(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
  }
  await methods.first().tap();
  await input.waitFor();
  await network.locator(".backArrow").tap();
  await method.waitFor();
  assert.equal(await dialog.locator(".grantFields").count(), 0);
  assert.equal(issued, 0);
  await method.selectOption("setup:funnel");
  await network.locator(local ? ".hostAccess" : ".netConsent").waitFor();
  await network.locator(".backArrow").tap();
  await dialog.locator(".pick").filter({ hasText: "Muse" }).tap();
  await input.waitFor();
  assert.equal(await dialog.count(), 0);
  await checkWidth();
  await checkOrder();
  await shot("guided");
  await input.fill(proxy + "/");
  await save.tap();
  await network.getByText(/未能保存该地址|URL not saved/).waitFor();
  await save.tap();
  await network.getByText(/中心尚未确认|Hub has not confirmed/).waitFor();
  assert.deepEqual(urls, [...initial, proxy + "/"]);
  stale = false;
  await save.tap();
  const grant = dialog.locator(".grantSide");
  await grant.getByText(proxy + "/mcp", { exact: false }).first().waitFor();
  assert.equal(writes, 3);
  const name = dialog.getByPlaceholder(zh ? "授权名称" : "Grant name");
  assert.match(await name.inputValue(), /MCP/);
  await name.fill("My draft");
  const preset = dialog.locator(".roles button").nth(1);
  await preset.tap();
  await button(zh ? "去配置网络接入" : "Configure network").tap();
  await input.waitFor();
  await network.locator(".backArrow").tap();
  assert.equal(await name.inputValue(), "My draft");
  await button(zh ? "去配置网络接入" : "Configure network").tap();
  await input.waitFor();
  if (local) {
    page.once("dialog", d => d.accept());
    await button(zh ? "Funnel 公网" : "Public Funnel").tap();
    await button(zh ? "登录 Tailscale" : "Sign in to Tailscale").tap();
    assert.equal(await network.count(), 1);
    enabled = true;
    await page.evaluate(url => Object.assign(window.host, {
      tailscale_state: "running", can_login: false, tailscale_url: url,
    }), funnel);
  } else {
    await network.locator(".netConsent input").check();
    await button(zh ? "开启 Tailscale Funnel" : "Enable Tailscale Funnel").tap();
  }
  await grant.getByText(funnel + "/mcp", { exact: false }).first().waitFor();
  await grant.getByText(/去配置网络接入|Configure network/).waitFor({state: "detached"});
  assert.equal(await name.inputValue(), "My draft");
  assert.equal(await preset.getAttribute("aria-pressed"), "true");
  await button(zh ? "生成配置预览" : "Preview configuration").tap();
  await dialog.locator(".preview-box pre").filter({ hasText: funnel + "/mcp" }).first().waitFor();
  assert.equal(issued, 0);
  assert(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
  await checkWidth();
  await page.unroute("**/api/**", intercept);
  console.log("PASS public HTTPS setup", mode, zh ? "zh" : "en");
};
