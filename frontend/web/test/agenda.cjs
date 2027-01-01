const assert = require("node:assert/strict");

// The caller provides an isolated, signed-in browser on an empty Core.
module.exports = async function verifyAgenda(page, reload = () => page.reload()) {
  const button = (name) => page.getByRole("button", { name, exact: true });
  const title = page.getByRole("dialog").getByLabel("事项", { exact: true });
  const date = page.getByRole("dialog").getByLabel("日期和时间");
  const task = page.locator("#content .tasktext");
  const initial = "待办联调";
  const edited = "待办联调已修改";

  assert.equal(await button("手动添加").count(), 0);
  await button("添加").click();
  await title.fill(initial);
  const today = (await date.inputValue()).slice(0, 10);
  await button("保存").click();
  await task.filter({ hasText: initial }).waitFor();
  await button("查看待办与日程").click();
  await page.locator(".agenda .tasktext").click();
  await title.fill(edited);
  await button("保存").click();
  await task.filter({ hasText: edited }).waitFor();
  await reload();
  await task.filter({ hasText: edited }).waitFor();

  // Opening the same hit twice must bring the editor back both times.
  for (let i = 0; i < 2; i++) {
    await button(/^搜索记忆/).click();
    await page.getByLabel("搜索来源").selectOption("todo");
    await page.getByRole("searchbox").fill(edited);
    await page.locator("#hits .hit").filter({ hasText: edited }).click();
    assert.equal(await title.inputValue(), edited);
    await button("取消").click();
  }

  await button("选择日期").click();
  await button("下个月").click();
  const nextMonth = new Date(today + "T12:00");
  nextMonth.setMonth(nextMonth.getMonth() + 1, 6);
  const month = nextMonth.getMonth() + 1;
  await button(month + " 月 6 日，0 条").click();
  await button("添加 " + month + " 月 6 日的待办").click();
  const prefix = nextMonth.getFullYear() + "-" + String(month).padStart(2, "0");
  assert.equal(await date.inputValue(), prefix + "-06T17:00");
  await button("取消").click();
  await button("选择日期").click();
  await button("回到今天").click();
  await page.locator("#content .chosenEvent .tasktext").waitFor();
  await task.hover();
  await button("隐藏待办「" + edited + "」").click();
  await task.waitFor({ state: "detached" });
  await reload();
  await button("已隐藏 1").click();
  await page.getByRole("dialog").getByText(edited, {exact:true}).waitFor();
  await button("恢复").click();
  await page.getByRole("dialog").getByRole("button", { name: "关闭" }).click();
  await page.getByRole("checkbox", { name: edited }).click();
  await page.locator("#content .done .tasktext").waitFor();
  await button("未完成").click();
  await task.waitFor({ state: "detached" });
  await button("已完成").click();
  await task.filter({ hasText: edited }).waitFor();
  await reload();
  await page.locator("#content .done .tasktext").waitFor();
  await page.locator('nav [data-a="today"]').click();
  await page.getByText("今天的待办已全部完成", { exact: true }).waitFor();
};
