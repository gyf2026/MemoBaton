// Exercise the production build under /mobile/, without Vite or a simulated bridge.
const assert = require("node:assert/strict");
module.exports = async function mobilePairing(browser, base, post, owner) {
  const context = await browser.newContext({
    locale: "zh-CN",
    viewport: { width: 360, height: 760 },
    hasTouch: true,
    isMobile: true,
  });
  const page = await context.newPage();
  page.setDefaultTimeout(5000);
  const outside = [],
    secrets = [],
    errors = [];
  page.on("pageerror", (e) => errors.push(e.message));
  await page.route("**/*", (route) => {
    const req = route.request(),
      u = new URL(req.url());
    if (u.origin !== base) {
      outside.push(u.origin);
      return route.abort();
    }
    if (u.pathname.includes("/pair/") && req.headers().authorization) secrets.push("authenticated pairing");
    if (u.search.includes("pair=") || u.search.includes("token=")) secrets.push("secret in search");
    return route.continue();
  });
  const invite = await post("admin/pairing-links", owner, {
    base_url: base,
    purpose: "mobile_client",
    management: true,
    name: "test-mobile-management",
  });
  assert.equal(new URL(invite.url).pathname, "/mobile/");
  await post("todos", owner, { title: "归到隔离相册", project_id: "album" });
  await post("todos", owner, { title: "未归类的演练" });
  await page.goto(invite.url);
  const claim = page.getByText("确认配对", { exact: true });
  await claim.waitFor();
  assert(!new URL(page.url()).hash);
  let interrupt = true;
  const denied = [];
  page.on("response", (r) => {
    if (r.status() === 403) denied.push(new URL(r.url()).pathname);
  });
  await page.route("**/api/context/get_my_permissions", (route) => {
    if (!interrupt) return route.continue();
    interrupt = false;
    return route.abort("internetdisconnected");
  });
  await claim.tap();
  await page.getByText(/已兑换并保存/).waitFor();
  await page.getByText("重新连接", { exact: true }).tap();
  await page.locator(".phoneNav").waitFor();
  await page.getByText("非项目同名", { exact: true }).first().waitFor();
  assert.equal(await page.locator(".mobileBrand").count(), 1);
  await page.getByText("归到隔离相册", { exact: true }).first().waitFor();
  await page.getByText("未归类的演练", { exact: true }).first().waitFor();
  await page.locator(".phoneNav [data-a=tasks]").tap();
  await page.getByLabel("待办项目筛选").selectOption("album");
  await page.getByText("归到隔离相册", { exact: true }).first().waitFor();
  assert.equal(await page.getByText("未归类的演练", { exact: true }).count(), 0);
  await page.locator(".phoneNav [data-a=today]").tap();
  const task = page.locator(".home .task.canHide").filter({ hasText: "归到隔离相册" }).locator(".tasktext");
  await task.waitFor();
  const box = await task.boundingBox();
  await page.mouse.move(box.x + 10, box.y + box.height / 2);
  await page.mouse.down();
  await page.waitForTimeout(660);
  await page.mouse.up();
  await page.getByText("归到隔离相册", { exact: true }).first().waitFor({ state: "hidden" });
  await page.reload();
  await page.locator(".phoneNav").getByText("更多").tap();
  await page.locator(".mobileMenu [data-a=manage]").tap();
  await page.getByRole("button", { name: /已隐藏的内容/ }).tap();
  const row = page.locator(".hiddenRows .line").filter({ hasText: "归到隔离相册" });
  await row.getByText("恢复").tap();
  await page.locator(".phoneNav [data-a=today]").tap();
  await page.getByText("归到隔离相册", { exact: true }).first().waitFor();
  await page.reload();
  await page.locator(".phoneNav").waitFor();
  await page.locator(".phoneNav [data-a=audio]").tap();
  assert.equal(await page.getByText("用本机录音").count(), 0);
  await page.goBack();
  await page.locator(".home").waitFor();
  assert.deepEqual(denied, []);
  const reopened = await page.context().newPage();
  await reopened.goto(base + "/mobile/");
  await reopened.locator(".phoneNav").waitFor({ timeout: 5000 });
  await reopened.close();
  await page.locator(".mobileBrand").tap();
  await page.getByText("连接详情", { exact: true }).tap();
  await page.getByText("退出登录").tap();
  await page.reload();
  await page.locator("[name=token]").waitFor();
  await page.goto(invite.url);
  await page.getByRole("alert").waitFor();
  assert.match(await page.getByRole("alert").innerText(), /已使用/);
  assert.equal(await claim.count(), 0);
  const blocked = await post("admin/pairing-links", owner, {
    base_url: base,
    purpose: "device_record",
    name: "test-record-only",
  });
  await page.goto(base + "/mobile/#pair=" + encodeURIComponent(blocked.secret));
  await page.getByText(/此用途不适用/).waitFor();
  assert.equal(await claim.count(), 0);
  await page.getByText("连接其他记忆中心", { exact: true }).tap();
  await page.locator("[name=pair]").fill("https://other.invalid/mobile/#pair=blocked123");
  await page.getByText("查看授权").tap();
  await page.getByText(/目标记忆中心的网页/).waitFor();
  assert.deepEqual(outside, []);
  assert.deepEqual(secrets, []);
  assert.deepEqual(errors, []);
  await context.close();
  console.log("Static mobile delivery, single-use pairing, session restore and browser restrictions passed.");
};
