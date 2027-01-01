const assert = require("node:assert/strict");

module.exports = async function rules(page, click, see) {
  const base = require("../../../rust/crates/memobaton-core/src/memory_rules.json");
  const open = page.getByText("整理与 MCP 规则", { exact: true });
  await open.click();
  await see(`规则版本 v${base.edition}`);
  const project = page.locator("label").filter({ hasText: "智能整理规则" }).locator("textarea");
  const voice = page.locator("label").filter({ hasText: "语音整理规则" }).locator("textarea");
  const initial = await voice.inputValue();
  await project.fill("保留我的项目规则");
  await click("保存规则");
  await see("规则已保存");
  await page.getByRole("button", { name: "检查更新" }).waitFor();
  assert.equal(await project.inputValue(), "保留我的项目规则");
  assert.equal(await voice.inputValue(), initial);
  await page.getByText("智能整理已自定义", { exact: true }).click();
  await click("恢复包内智能整理规则");
  await see("智能整理已恢复");
  assert.equal(await project.inputValue(), base.project_organize);
  await open.click();
};
