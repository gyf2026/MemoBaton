// node test/conversations.cjs uses that test's private Rust instance.
const assert = require("node:assert/strict");

module.exports = async function checkAccess(page, base) {
  const dialog = page.locator("dialog.agentDialog[open]");
  const button = (name, scope = dialog) =>
    scope.getByRole("button", { name, exact: true });
  const client = page
    .locator("details.agentDetails")
    .filter({ hasText: "test-access" });
  const request = async (key, op = "get_my_permissions", args = {}) =>
    fetch(base + "/api/skill/tools/" + op, {
      method: "POST",
      headers: {
        Authorization: "Bearer " + key,
        "Content-Type": "application/json",
      },
      body: JSON.stringify(args),
    });
  await button("接入 Agent", page.locator("main .top")).click();
  await button("非本地").click();
  await dialog.getByText(/尚未配置可用的远程地址/).waitFor();
  await button("Codex").click();
  assert(await button("授权并生成配置").isDisabled());
  await button("返回选择客户端").click();
  await button("本机").click();
  await button("Codex").click();
  await button("共享待办").click();
  assert.equal(await dialog.locator(".scope-editor details").count(), 0);
  assert.equal(await button("管理").count(), 0);
  await button("项目协作（推荐）").click();
  await dialog.getByText(/可读写全部项目与非项目/).waitFor();
  await button("返回选择客户端").click();
  await button("仅支持 Skill 的 Agent").click();
  assert.equal(await button("项目协作（推荐）").getAttribute("aria-pressed"), "true");
  await dialog.getByPlaceholder("授权名称").fill("test-access");
  await button("生成配置预览").click();
  await dialog
    .locator(".preview-box")
    .getByText(/<MEMOBATON_TOKEN>/)
    .first()
    .waitFor();
  for (const label of ["仅上报", "共享待办", "仅查询", "项目协作（推荐）"]) {
    await button(label).click();
    assert((await dialog.locator(".preview-box").textContent()).includes("3. " + label));
  }
  await button("授权并生成配置").click();
  const prompt = dialog.locator(".issuedSetup");
  const include = prompt.getByRole("checkbox");
  await include.waitFor();
  assert(!(await include.isChecked()));
  await include.check();
  assert.equal(await dialog.locator(".secret-box pre").count(), 1);
  await button("显示令牌").click();
  const token = await dialog.locator(".secret-box pre").last().textContent();
  assert(token && !(await prompt.textContent()).includes(token));
  await include.uncheck();
  assert(!(await dialog.textContent()).includes(token));
  assert((await prompt.textContent()).includes("<MEMOBATON_TOKEN>"));
  await include.check();
  assert(!(await prompt.textContent()).includes("<MEMOBATON_TOKEN>"));
  await button("完成").click();
  await page.locator('main .top [title="Agent 管理"]').click();
  await client.getByText(/等待连接/).waitFor();
  const permissions = await (await request(token)).json();
  assert.equal(permissions.non_project_visibility, "category_all");
  assert(permissions.allowed_tools.includes("report"));
  assert.deepEqual(permissions.categories.project, { read: true, write: true });
  assert.deepEqual(permissions.categories.commitments, { read: true, write: true });
  assert.equal(permissions.categories.activity.read, false);
  assert.equal(permissions.categories.profile.read, false);
  await button("刷新", page.locator(".agentManager")).click();
  await client
    .getByText(/最近连接/)
    .first()
    .waitFor();
  await client.locator("summary.line").click();
  await button("编辑", client).click();
  await client.getByPlaceholder("友好名称").fill("匿名接手");
  await button("仅查询", client).click();
  await button("保存修改", client).click();
  await client
    .locator("summary.line")
    .filter({ hasText: "匿名接手" })
    .waitFor();
  assert.equal(
    (
      await request(token, "report", {
        message_id: "denied",
        turn: { user: "拒绝", reply: "拒绝" },
      })
    ).status,
    403,
  );
  await page.reload();
  await page.locator('main .top [title="Agent 管理"]').click();
  await client.locator("summary.line").filter({ hasText: "匿名接手" }).click();
  page.once("dialog", (d) => d.accept());
  await button("轮换令牌", client).click();
  const rotated = await dialog.locator(".secret-box pre").textContent();
  assert.equal((await request(token)).status, 401);
  assert((await request(rotated)).ok);
  await button("隐藏").click();
  if (!(await client.evaluate(el => el.open))) await client.locator("summary.line").click();
  page.once("dialog", (d) => d.accept());
  await button("撤销授权", client).click();
  await client.waitFor({ state: "detached" });
  await page.reload();
  await page.locator('main .top [title="Agent 管理"]').click();
  await page.locator(".agentManager .agentDetails").first().waitFor();
  assert.equal(await client.count(), 0);
  assert.equal((await request(rotated)).status, 401);
  console.log("Agent setup, policy change, rotation and revocation passed.");
};
