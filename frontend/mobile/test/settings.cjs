const assert = require("node:assert/strict");

// Run in the disposable empty server before seeding chats and tasks.
module.exports = async function settings(browser, url, owner) {
  const page = await browser.newPage({
    locale: "zh-CN",
    isMobile: true,
    hasTouch: true,
    viewport: { width: 360, height: 740 },
  });
  page.setDefaultTimeout(6000);
  const button = (name) =>
    page.getByRole("button", { name, exact: true }).filter({ visible: true }).first().click();
  const items = [71, 72].map((id, i) => ({
    id: "s:" + id,
    kind: "segment",
    time: new Date(new Date().setHours(10, 20 + i, 0, 0)).toISOString(),
    text: "private transcript " + id,
    audio_id: id + 100,
    source: "test",
    source_kind: "audio",
  }));
  await page.route("**/api/memories?*", (route) => route.fulfill({ json: { items } }));
  await page.goto(url + "/mobile/");
  await page.locator("[name=token]").fill(owner);
  await button("连接");
  await page.locator(".home .start").waitFor();
  assert(
    await page
      .locator(".home .start button")
      .evaluate(
        (el) =>
          el.getBoundingClientRect().bottom <= document.querySelector(".phoneNav").getBoundingClientRect().top,
      ),
  );
  for (const item of items) {
    const clip = page.locator(".home .clip").filter({ hasText: item.text });
    await clip.click({ delay: 650 });
    await clip.waitFor({ state: "hidden" });
  }
  await button("更多");
  await page.locator(".mobileMenu [data-a=manage]").click();
  await page.getByRole("button", { name: /已隐藏的内容/ }).click();
  const rows = page.locator(".hiddenRows .line");
  assert.equal(await rows.count(), 2);
  assert(!(await page.locator(".hiddenRows").innerText()).includes("private transcript"));
  await page.reload();
  await button("更多");
  await page.locator(".mobileMenu [data-a=manage]").click();
  await page.getByRole("button", { name: /已隐藏的内容/ }).click();
  await rows
    .filter({ hasText: /10:21.*#172/ })
    .getByRole("button")
    .click();
  assert.match(await rows.innerText(), /10:20.*#171/);
  await page.locator(".phoneNav [data-a=today]").tap();
  await page.locator(".home .clip").filter({ hasText: items[1].text }).waitFor();
  await page.locator(".home .start button").click();
  await page.locator("dialog .filters").waitFor();
  await page.locator("dialog .pick").filter({ hasText: "Muse" }).click();
  await page.getByLabel("添加公网 HTTPS 地址", { exact: false }).fill("http://192.168.1.10:8080");
  await button("保存接入地址");
  await page.getByText("请添加公网可访问的 HTTPS 地址。").waitFor();
  await page.locator('#app[data-page="network"] .backArrow').click();
  await page.locator("dialog .accessMethods").waitFor();
  assert.equal(await page.locator("dialog .grantFields").count(), 0);
  await button("关闭");
  await button("更多");
  await page.locator(".mobileMenu [data-a=manage]").click();
  await button("智能整理设置");
  await page.locator(".organizationList > details > summary").first().click();
  await page.getByText("当前生效模型", { exact: false }).first().waitFor();
  const choose = page.getByLabel("选择接入点");
  await choose.selectOption({ label: "OpenRouter" });
  assert.equal(await page.getByPlaceholder("完整 API 地址").inputValue(), "https://openrouter.ai/api/v1");
  const key = page.locator(".endpointFields [type=password]");
  await key.fill("sample-key");
  let requested = 0;
  await page.route("**/api/admin/llm/models", async (r) => {
    requested++;
    assert(r.request().postDataJSON().consent);
    if (requested > 1) return r.fulfill({ status: 502, json: { code: "unavailable" } });
    assert.equal(r.request().postDataJSON().provider, "openrouter");
    await r.fulfill({ json: { models: ["test-one", "test-two"] } });
  });
  page.on("dialog", (d) => {
    throw new Error("unexpected dialog during model configuration: " + d.message());
  });
  await button("获取模型");
  await page.getByLabel("可用模型").selectOption("test-one");
  assert.equal(await key.inputValue(), "sample-key");
  await button("保存接入点");
  await button("备用接入点");
  assert.equal(await key.inputValue(), "");
  await choose.selectOption({ label: "MiniMax" });
  await button("获取模型");
  await page.getByText(/获取失败，请检查地址/).waitFor();
  await page.getByPlaceholder("模型名称").fill("backup");
  await button("主接入点");
  assert.equal(await page.getByPlaceholder("模型名称").inputValue(), "test-one");
  assert.equal(await key.getAttribute("placeholder"), "未修改");
  let testedKey = null;
  await page.route("**/api/admin/llm/test", async (r) => {
    testedKey = r.request().postDataJSON().api_key;
    await r.fulfill({ json: { ok: true, model: "test-one", reply: "OK" } });
  });
  await button("测试连接");
  await page.getByText("连接正常（test-one）：OK").waitFor();
  assert.equal(testedKey, "sample-key");
  page.removeAllListeners("dialog");
  await button("备用接入点");
  assert.equal(await page.getByPlaceholder("模型名称").inputValue(), "backup");
  const auto = page.getByRole("switch", { name: "自动整理" });
  assert.equal(await auto.getAttribute("aria-checked"), "true");
  await auto.click();
  await page.locator("[aria-label=自动整理][aria-checked=false]").waitFor();
  await page.getByText("整理规则", { exact: true }).click();
  await page.getByRole("button", { name: "检查更新" }).waitFor();
  await page.locator(".rulePreview").first().click();
  const edit = page.locator(".ruleText");
  await edit.fill("isolated draft");
  page.once("dialog", (d) => d.dismiss());
  await button("取消");
  assert.equal(await edit.inputValue(), "isolated draft");
  await page.setViewportSize({ width: 320, height: 340 });
  await button("保存规则");
  await edit.waitFor({ state: "hidden" });
  await page.setViewportSize({ width: 360, height: 740 });
  await page.reload();
  await button("更多");
  await page.locator(".mobileMenu [data-a=manage]").click();
  await button("智能整理设置");
  await page.locator("[aria-label=自动整理][aria-checked=false]").waitFor();
  await page.getByText("整理规则", { exact: true }).click();
  await page.getByText("isolated draft", { exact: true }).first().waitFor();
  await button("更多");
  await page.locator(".mobileMenu [data-a=manage]").click();
  const access = page.getByRole("switch", { name: "允许 Agent 接入" });
  assert.equal(await access.count(), 0);
  await button("Agent 管理");
  let writes = 0;
  await page.route("**/api/admin/agents/access", route => {
    if (route.request().method() === "POST" && ++writes === 1)
      return route.fulfill({ status: 500, json: { code: "save_failed" } });
    return route.continue();
  });
  page.once("dialog", d => d.dismiss());
  await access.click();
  assert.equal(writes, 0);
  page.once("dialog", d => d.accept());
  await access.click();
  await page.getByText(/save_failed/).waitFor();
  assert.equal(await access.getAttribute("aria-checked"), "true");
  page.once("dialog", d => {
    assert.match(d.message(), /关闭后，所有已接入的 Agent 将无法再访问此记忆中心。.*[\s\S]*授权会保留/);
    return d.accept();
  });
  await access.click();
  await page.locator("[aria-label='允许 Agent 接入'][aria-checked=false]").waitFor();
  assert.equal(await page.getByText("接入新 Agent").count(), 0);
  await page.getByText(/Agent 接入已关闭/).waitFor();
  assert.equal(await page.getByText(/MCP 引导|动态接入策略|MCP 服务|Skill 接口/).count(), 0);
  await button("更多");
  await page.locator(".mobileMenu [data-a=manage]").click();
  await button("Agent 管理");
  await access.click();
  await page.locator("[aria-label='允许 Agent 接入'][aria-checked=true]").waitFor();
  assert.equal(writes, 3);
  console.log("PASS model selection, consent, organization rules and Agent access");
  await page.close();
};
