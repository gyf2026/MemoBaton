const assert = require("node:assert/strict");

// Exercise the desktop shell independently of the Android bridge and mobile routes.
module.exports = async function network(page, nav, click, see) {
  const lan = "http://192.168.1.11:8080", proxy = "https://proxy.example.org/hub";
  const funnel = "https://host.example.ts.net";
  let urls = [], enabled = false, fail = false, stale = false, issued = 0;
  const intercept = async route => {
    const req = route.request(), path = new URL(req.url()).pathname.replace(/^\/rust-\d+/, "");
    if (path === "/api/admin/network/status")
      return route.fulfill({json: {
        advertised_urls: urls, bind_host: "127.0.0.1", bind_port: 8080, require_token: true, lan_ipv4s: [],
        tailscale: {logged_in: true, tailnet_ips: [], funnel_enabled: enabled, funnel_urls: enabled ? [funnel] : [], serve_urls: ["https://private.example.ts.net"]},
      }});
    if (path === "/api/admin/network/funnel") {
      assert(req.postDataJSON().public_access_consent);
      if (fail) return route.fulfill({json: {ok: false, enabled: false}});
      enabled = true;
      return route.fulfill({json: {ok: true, enabled, funnel_url: funnel}});
    }
    if (path === "/api/admin/network/advertised") {
      if (!fail) urls = req.postDataJSON().urls;
      return route.fulfill({json: {ok: !fail, advertised_urls: urls}});
    }
    if (path === "/api/core/status") {
      const response = await route.fetch();
      return route.fulfill({response, json: {...await response.json(), external_access: true, advertised_urls: stale ? [lan] : urls}});
    }
    if (["/api/admin/tokens", "/api/admin/pairing-links"].includes(path) && req.method() === "POST") {
      issued++;
      return route.abort();
    }
    return route.fallback();
  };
  await page.route("**/api/**", intercept);
  const shot = async label => {
    if (process.env.TEST_WEB_SHOTS) await page.screenshot({path: process.env.TEST_WEB_SHOTS + "/" + label + ".png"});
  };
  const dialog = page.locator("dialog.agentDialog[open]");
  const remote = dialog.getByLabel("远程地址");
  const draft = dialog.locator("textarea");
  async function save(address, button = "修改地址") {
    await click(button);
    assert.equal(await draft.count(), 1);
    await draft.fill([...urls, address].join("\n"));
    await click("保存接入地址");
  }
  await nav("library");
  await click("接入 Agent");
  await dialog.locator(".filters .active").filter({hasText:"本机"}).waitFor();
  await click("非本地");
  await remote.selectOption("setup:private");
  await see("在中心主机配置私网");
  const headings = page.locator(".networkLayout > div:first-child > section h2");
  assert.deepEqual(await headings.allTextContents(), ["Tailscale", "其他公网 HTTPS", "局域网"]);
  const tops = await headings.evaluateAll(items => items.map(el => el.getBoundingClientRect().top));
  assert(tops[0] < tops[1] && tops[1] < tops[2]);
  await shot("after-private");
  await click("返回 Agent 接入");
  await remote.selectOption("setup:lan");
  await see("配置局域网地址");
  assert(await page.getByText("配置局域网地址").evaluate(el => el.getBoundingClientRect().bottom <= innerHeight));
  await shot("after-lan");
  await save(lan, "配置局域网地址");
  await remote.waitFor();
  assert.equal(await remote.inputValue(), lan + "/mcp");
  await page.keyboard.press("Escape");

  await click("设置");
  await page.locator(".agentManager .line").filter({hasText:"云端个人助理"}).click();
  await dialog.locator(".pick").filter({hasText:"Muse"}).click();
  await see("其他公网 HTTPS");
  assert(await page.getByText("其他公网 HTTPS", {exact:true}).evaluate(el => el.getBoundingClientRect().bottom <= innerHeight));
  await shot("after-https");
  fail = true;
  await save(proxy);
  await see("保存失败");
  fail = false;
  stale = true;
  await click("保存接入地址");
  await see("中心尚未确认");
  await shot("after-stale");
  stale = false;
  await page.getByRole("button", { name: /重新确认地址/ }).click();
  const grant = dialog.locator(".grantSide");
  await grant.getByText(proxy + "/mcp", {exact:false}).first().waitFor();
  const name = dialog.getByPlaceholder("授权名称");
  assert.match(await name.inputValue(), /Muse/);
  await name.fill("Desktop draft");
  const role = dialog.locator(".roles button").nth(1);
  await role.click();
  await click("去配置网络接入");
  await click("返回 Agent 管理");
  assert.equal(await name.inputValue(), "Desktop draft");
  await click("去配置网络接入");
  fail = true;
  await page.locator(".netConsent input").check();
  await click("开启 Tailscale Funnel");
  await see("Funnel 状态未确认");
  assert.deepEqual(urls, [lan, proxy]);
  fail = false;
  await page.locator(".netConsent input").check();
  await click("开启 Tailscale Funnel");
  await grant.getByText(funnel + "/mcp", {exact:false}).first().waitFor();
  await grant.getByText(/去配置网络接入|Configure network/).waitFor({state: "detached"});
  assert.equal(await name.inputValue(), "Desktop draft");
  assert.equal(await role.getAttribute("aria-pressed"), "true");
  assert.deepEqual(urls, [lan, proxy, funnel]);
  await shot("after-draft");
  const viewport = page.viewportSize();
  await page.setViewportSize({width: 320, height: 568});
  assert(await page.locator(".A > main").evaluate(el => el.scrollWidth <= el.clientWidth));
  assert(await dialog.evaluate(el => {
    const footer = el.querySelector("footer").getBoundingClientRect();
    return footer.bottom <= el.getBoundingClientRect().bottom && el.scrollWidth <= el.clientWidth;
  }), "Remote access hint must not push the authorization button outside the dialog");
  await page.setViewportSize(viewport);
  await page.keyboard.press("Escape");
  await see("允许 Agent 接入");
  assert.equal(await page.getByText("已接入的 Agent").count(), 0);
  // Matching configuration suppresses only the unknown state. A browser
  // failure remains visible even when Funnel is enabled on the host.
  const cloud = page.locator(".agentManager .line").filter({hasText:"云端个人助理"});
  await cloud.click();
  await remote.selectOption(funnel + "/mcp");
  await dialog.getByText(/尚未验证可达性/).waitFor({state: "detached"});
  await remote.selectOption(proxy + "/mcp");
  await dialog.getByText(/尚未验证可达性/).waitFor();
  await page.keyboard.press("Escape");
  const probe = funnel + "/api/instance";
  await page.route(probe, route => route.fulfill({
    status: 503, headers: { "Access-Control-Allow-Origin": "*" }, body: "",
  }));
  await nav("network");
  const row = page.locator(".netRow").filter({hasText:funnel + "/mcp"});
  await row.getByRole("button", {name:/检测实例/}).click();
  await row.getByText(/HTTP 503/).waitFor();
  await page.unroute(probe);
  await nav("library");
  await click("接入 Agent");
  await click("云端个人助理");
  await remote.selectOption(funnel + "/mcp");
  await dialog.getByText(/HTTP 503/).waitFor();
  await dialog.getByRole("button", {name:"去配置网络接入"}).waitFor();
  await page.keyboard.press("Escape");
  const privateUrl = "https://private.example.ts.net";
  urls = [privateUrl];
  enabled = false;
  await click("接入 Agent");
  await click("非本地");
  await remote.selectOption(privateUrl + "/mcp");
  await dialog.getByText(/尚未验证可达性/).waitFor({state: "detached"});
  await click("云端个人助理");
  await dialog.getByText(/尚未验证可达性/).waitFor();
  await page.keyboard.press("Escape");
  // The private status shortcut does not turn a manually added HTTPS URL into Serve.
  urls = [lan];
  enabled = false;
  await nav("library");
  await click("接入 Agent");
  await click("非本地");
  await remote.selectOption("setup:private");
  stale = true;
  await save(proxy);
  await see("中心尚未确认");
  stale = false;
  await page.getByRole("button", { name: /重新确认地址/ }).click();
  await remote.waitFor();
  assert.equal(await remote.inputValue(), proxy + "/mcp");
  assert.match(await remote.locator("option:checked").innerText(), /^HTTPS/);
  await shot("private-custom");
  await page.keyboard.press("Escape");

  urls = [lan];
  await nav("devices");
  const devices = page.locator("button.line").filter({hasText:"其他设备需"});
  assert.equal(await page.getByText("登记新设备", {exact:true}).count(), 0);
  assert.equal(await page.getByText("为录音设备直接签发令牌").count(), 0);
  await click("录音设备");
  const deviceName = page.getByLabel("设备备注（必填）");
  const endpoint = page.getByLabel("接入方式", {exact:true});
  await endpoint.selectOption("https");
  await deviceName.fill("Device draft");
  await click("去配置");
  await click("返回 已连接设备");
  assert.equal(await deviceName.inputValue(), "Device draft");
  assert.equal(await endpoint.inputValue(), "https");
  await click("去配置");
  const deviceUrl = "https://device.example.org/hub";
  fail = true;
  await save(deviceUrl);
  await see("保存失败");
  fail = false;
  stale = true;
  await click("保存接入地址");
  await see("中心尚未确认");
  stale = false;
  await page.getByRole("button", { name: /重新确认地址/ }).click();
  await page.locator(".pairingAddress").filter({hasText:deviceUrl}).waitFor();
  assert.equal(await deviceName.inputValue(), "Device draft");
  assert.deepEqual(urls, [lan, deviceUrl]);
  assert.equal(await endpoint.inputValue(), "https");
  await page.keyboard.press("Escape");
  for (const entry of ["客户端", "管理与兑换配对链接"]) {
    await click(entry);
    await endpoint.and(page.locator("select:enabled")).waitFor();
    assert.equal(await endpoint.inputValue(), deviceUrl);
    await shot("device-" + entry);
    await page.keyboard.press("Escape");
  }
  await devices.click();
  await see("其他公网 HTTPS");
  await nav("network");
  await save("https://direct.example.org");
  await see("已保存接入地址");
  assert.equal(await page.locator(".networkVisit, dialog[open]").count(), 0);
  await nav("devices");
  await click("客户端");
  await endpoint.and(page.locator("select:enabled")).waitFor();
  assert.equal(await endpoint.inputValue(), lan);
  await page.keyboard.press("Escape");
  assert.equal(issued, 0);
  await page.unroute("**/api/**", intercept);
  console.log("PASS desktop network setup, confirmed return, draft, devices and direct visit");
};
