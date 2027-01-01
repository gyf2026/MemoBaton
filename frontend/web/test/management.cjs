// Use the disposable loopback hub from mobile.cjs and both production bundles.
const assert = require("node:assert/strict");
const { join } = require("node:path");

module.exports = async function management(browser, url, owner, post) {
  for (const [width, height, locale] of [
    [320, 600, "zh-CN"], [320, 600, "en-US"], [390, 844, "zh-CN"], [390, 844, "en-US"], [1366, 820, "zh-CN"],
  ]) {
    const mobile = width < 600;
    const zh = locale === "zh-CN";
    const id = locale + "-" + width;
    const issue = name => post("admin/tokens", { name: name + id, client: "Codex", scopes: ["memory:read"] });
    const reader = await issue("Reader");
    await issue("Offline");
    const errors = [];
    async function login(token) {
      const page = await browser.newPage({ locale, viewport: { width, height }, isMobile: mobile, hasTouch: mobile });
      page.setDefaultTimeout(5000);
      page.on("pageerror", error => errors.push(error.message));
      await page.route("**/*", r => r.request().url().startsWith(url + "/") ? r.continue() : r.abort());
      await page.goto(url + (mobile ? "/mobile/" : "/"));
      await page.locator("[name=token]").fill(token);
      await page.getByRole("button", { name: zh ? "连接" : "Connect", exact: true }).click();
      await page.locator(mobile ? ".phoneNav" : 'nav [data-a="today"]').first().waitFor();
      return page;
    }
    const limited = await login(reader.token);
    if (mobile) await limited.locator(".phoneNav .allButton").click();
    assert.equal(await limited.locator('[data-a="manage"], [data-a="system"], .agentAccess').count(), 0);
    if (!mobile) {
      for (const key of ["manage", "system"]) {
        await limited.goto(url + "/#" + key);
        await limited.reload();
        await limited.locator(".A[data-page=today]").waitFor();
        assert.equal(await limited.locator(".systemSettings, .agentAccess").count(), 0);
      }
    }
    await limited.close();

    const page = await login(owner);
    const shot = async name => {
      if (process.env.SHOTS) await page.screenshot({ path: join(process.env.SHOTS, id + "-" + name + ".png") });
    };
    const narrow = async () => assert(await page.locator("main").first().evaluate(el => el.scrollWidth <= el.clientWidth + 1));
    const visit = async section => {
      if (mobile) await page.locator(".phoneNav .allButton").click();
      await page.locator((mobile ? ".mobileMenu " : "nav ") + "[data-a=" + section + "]").click();
    };
    const button = name => page.getByRole("button", { name, exact: true }).filter({ visible: true }).first();
    const toggle = page.locator(".agentAccess [role=switch]");
    const agents = page.locator(".agentDetails");
    const connected = page.locator(".agentManager h2").filter({ hasText: /已接入的 Agent|Connected agents/ });
    const connect = page.locator(".agentManager h2").filter({ hasText: /接入新 Agent|Connect agent/ });
    async function manage() {
      await visit("manage");
      const link = button(zh ? "Agent 管理" : "Manage agents");
      await link.waitFor();
      assert.equal(await toggle.count(), 0);
      await shot("features");
      await link.click();
      await toggle.waitFor();
    }
    await manage();
    await agents.nth(1).waitFor();
    await connect.waitFor();
    assert.equal(await agents.count(), 2);
    await narrow();
    await shot("before");
    page.once("dialog", d => d.accept());
    await toggle.click();
    await page.locator(".agentAccess [aria-checked=false]").waitFor();
    assert.equal(await connect.count(), 0);
    assert.equal(await agents.count(), 2);
    await shot("paused");
    if (mobile) {
      await page.locator(".backArrow").first().click();
      await button(zh ? "Agent 管理" : "Manage agents").click();
      await page.locator(".agentAccess [aria-checked=false]").waitFor();
      assert.equal(await connect.count(), 0);
    }
    const row = agents.filter({ hasText: "Reader" });
    await row.locator("summary").click();
    const revoke = button(zh ? "撤销授权" : "Revoke access");
    await page.route("**/api/admin/tokens/revoke", r => r.fulfill({ status: 500, json: { code: "revoke_failed" } }), { times: 1 });
    page.once("dialog", d => d.accept());
    await revoke.click();
    await page.getByText(/revoke_failed/).waitFor();
    await shot("failure");
    assert.equal(await agents.count(), 2);
    page.once("dialog", d => d.accept());
    await revoke.click();
    await row.waitFor({ state: "detached" });
    assert.equal(await agents.count(), 1);
    await toggle.click();
    await connect.waitFor();
    await shot("restored");
    await page.reload();
    await manage();
    await agents.filter({ hasText: "Offline" }).waitFor();
    assert.equal(await agents.count(), 1);
    await agents.locator("summary").click();
    page.once("dialog", d => d.accept());
    await revoke.click();
    await connected.waitFor({ state: "detached" });
    await page.reload();
    await manage();
    await connect.waitFor();
    await page.getByText(/正在读取授权|Loading grants/).waitFor({ state: "detached" });
    assert.equal(await connected.count(), 0);
    assert.equal(await agents.count(), 0);
    await shot("empty");

    const path = "/data/user/0/" + "long-directory".repeat(20) + "/model.onnx";
    await page.route("**/api/admin/resources", r => r.fulfill({ json: {
      platform: "android", arch: "arm64", discovered_local: ["asr", "semantic", "speaker"].map(id => ({ id, path })),
    } }));
    await visit("system");
    const panel = page.locator(".systemSettings");
    const power = panel.getByRole("switch");
    const summaries = panel.locator(".systemDetail > summary");
    await summaries.nth(2).filter({ hasText: /本机 3 个|3 local/ }).waitFor();
    assert.equal(await summaries.count(), 4);
    assert.equal(await panel.locator("details[open]").count(), 0);
    assert.equal(await page.getByText(/已隐藏的内容|Hidden items/).count(), 0);
    await narrow();
    await shot("system");
    if (mobile) assert((await panel.boundingBox()).y + (await panel.boundingBox()).height <= (await page.locator(".phoneNav").boundingBox()).y);
    const status = summaries.first();
    const noAlerts = panel.getByText(zh ? "当前没有运行告警" : "No active alerts");
    const alert = panel.locator("article[role=alert]");
    await status.click();
    await noAlerts.waitFor();
    await summaries.nth(1).click();
    await panel.getByRole("checkbox").uncheck();
    let reads = 0;
    page.on("request", r => { if (r.url().endsWith("/api/admin/health")) reads++; });
    await page.route("**/api/core/low_power", r => r.fulfill({ status: 500, json: { code: "power_failed" } }), { times: 1 });
    await power.click();
    await panel.getByText(/power_failed/).waitFor();
    assert.equal(await power.getAttribute("aria-checked"), "false");
    assert.equal(reads, 0);
    for (const on of [true, false]) {
      await power.click();
      await panel.locator(`[aria-checked=${on}]`).waitFor();
      await status.filter({ hasText: on ? /1 条告警|Alerts · 1/ : /无告警|No alerts/ }).waitFor();
      assert.equal(await alert.count(), Number(on));
      assert.equal(await noAlerts.isVisible(), !on);
      assert.equal(await panel.getByRole("checkbox").isChecked(), false);
      assert.equal(reads, on ? 1 : 2);
      await shot(on ? "power-on" : "power-off");
    }
    await page.route("**/api/admin/health", r => r.fulfill({ status: 500, json: { code: "health_failed" } }), { times: 1 });
    await power.click();
    await status.filter({ hasText: /读取失败|Unavailable/ }).waitFor();
    await panel.getByRole("alert").filter({ hasText: "health_failed" }).getByRole("button").click();
    await alert.waitFor();
    await power.click();
    await noAlerts.waitFor();
    await summaries.nth(1).click();
    await status.click();
    for (let index = 0; index < 4; index++) {
      const summary = summaries.nth(index);
      await summary.click();
      await panel.locator(".systemDetail[open]").waitFor();
      if (index === 1) {
        await panel.getByRole("checkbox").uncheck();
        await button(zh ? "刷新备份" : "Refresh backups").click();
      }
      if (index === 2) {
        await panel.getByText(path, { exact: false }).first().waitFor();
        await panel.locator(".details-box summary").click();
        await panel.locator("textarea").first().fill("draft");
        assert(await page.locator("main").first().evaluate(el => el.scrollTop > 0));
      }
      if (index === 3) await panel.getByText(/token.revoke/).first().waitFor();
      await narrow();
      await summary.scrollIntoViewIfNeeded();
      await shot("detail-" + index);
      await summary.click();
      assert.equal(await panel.locator(".systemDetail[open]").count(), 0);
      if (index === 1 || index === 2) {
        await summary.click();
        if (index === 1) assert(!(await panel.getByRole("checkbox").isChecked()));
        else assert.equal(await panel.locator("textarea").first().inputValue(), "draft");
        await summary.click();
      }
    }
    await page.route("**/api/admin/health", r => r.fulfill({ json: { alerts: [
      { id: "fixture", status: "active", version: 1, updated_at: new Date().toISOString(), message: "Health warning" },
    ] } }));
    await visit("manage");
    await visit("system");
    await panel.getByText("Health warning").waitFor();
    await shot("warning");
    assert.deepEqual(errors, []);
    await page.close();
    console.log("PASS management", id);
  }
};
