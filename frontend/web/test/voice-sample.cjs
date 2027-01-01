const assert = require("node:assert/strict");

module.exports = async function reviewVoiceSample(page, base, device, screenshot, model, secondDevice) {
  const { instance_id } = await fetch(base + "/api/instance").then((r) => r.json());
  const pcm = Buffer.alloc(4 * 32000);
  for (let i = 0; i < pcm.length / 2; i++)
    pcm.writeInt16LE(Math.round(1800 * Math.sin((2 * Math.PI * 220 * i) / 16000)), 2 * i);
  const upload = (token = device) =>
    fetch(base + "/api/recordings/voice-sample", {
      method: "POST",
      headers: {
        Authorization: "Bearer " + token,
        "Content-Type": "application/octet-stream",
        "X-MemoBaton-Instance-Id": instance_id,
        "source-name": "forged",
      },
      body: pcm,
    });
  const uploaded = await upload();
  assert.equal(uploaded.status, 200);
  const row = await uploaded.json();
  assert.equal(row.source, "test-recorder");
  assert.equal(row.duration_ms, 4000);
  const dialog = page.getByRole("dialog");
  await page.locator("nav [data-a=people]").click();
  const main = page.locator("main");
  await main.getByText(/暂无已登记声纹/).waitFor();
  assert.equal(await main.locator(".pending-entry").count(), 0);
  assert.equal(await main.getByRole("button", { name: "登记声纹" }).count(), 0);
  const view = async () => {
    await page.locator("nav [data-a=audio]").click();
    await page.locator("main .pending-entry").click();
  };
  await page.locator("nav [data-a=audio]").click();
  await main.locator(".pending-entry").filter({ hasText: "1 条" }).waitFor();
  await screenshot("voice-intake");
  await main.getByRole("button", { name: "登记声纹" }).click();
  await dialog.getByRole("button", { name: "关闭" }).click();
  await view();
  await dialog.getByText(/test-recorder/).waitFor();
  await dialog.getByText("试听并确认").click();
  const audio = dialog.locator("audio");
  await audio.waitFor();
  await audio.evaluate(async (el) => {
    el.muted = true;
    await el.play();
  });
  await page.waitForFunction(() => document.querySelector("dialog audio")?.currentTime > 0.1);
  assert.equal(await audio.evaluate((el) => el.duration), 4);
  if (!model) await dialog.getByText(/声纹模型尚未就绪/).waitFor();
  await dialog.locator("[name=ownerName]").fill("测试");
  await dialog.locator("[name=approved]").check();
  await screenshot(model ? "voice-ready" : "voice-sample");
  if (model) {
    await dialog.getByText("保存声纹").click();
    await dialog.getByText("已保存声纹").waitFor({ timeout: 15000 });
    await page.reload();
    await page.locator("nav [data-a=people]").click();
    await main.getByText("声纹管理", { exact: true }).click();
    assert.equal(await main.locator(".pending-entry").count(), 0);
    await audio.waitFor();
    await audio.evaluate(async (el) => {
      el.muted = true;
      await el.play();
    });
    assert.equal(await audio.evaluate((el) => el.duration), 4);
    await screenshot("voice-profile");
    await dialog.getByRole("button", { name: "关闭" }).click();
    for (const choice of ["追加样本", "确认替换"]) {
      // A second device must supply distinct PCM for a new sample.
      if (choice === "追加样本") pcm[0] ^= 1;
      assert.equal((await upload(choice === "追加样本" ? secondDevice : device)).status, 200);
      await view();
      await dialog.getByText("试听并确认").click();
      await dialog.locator("[name=ownerName]").fill("测试");
      await dialog.locator("[name=approved]").check();
      await dialog.getByText("保存声纹").click();
      await dialog.getByText("追加样本", { exact: true }).waitFor();
      await screenshot("voice-append");
      await dialog.getByText(choice, { exact: true }).click();
      await dialog.getByText("已保存声纹").waitFor({ timeout: 15000 });
      await dialog.getByRole("button", { name: "关闭" }).click();
    }
    await page.reload();
    await page.locator("nav [data-a=people]").click();
    await main.getByText("声纹管理", { exact: true }).click();
    const picker = dialog.getByRole("combobox", { name: "试听样本" });
    await picker.waitFor();
    assert.equal(await picker.locator("option").count(), 2);
    assert.match(await picker.locator("option").nth(1).innerText(), /test-phone/);
    await picker.selectOption({ index: 1 });
    await page.waitForFunction(() => document.querySelector("dialog audio")?.duration === 4);
    await screenshot("voice-additional");
    await dialog.getByText("删除此样本").click();
    await dialog.getByText("确认删除", { exact: true }).click();
    await dialog.waitFor({ state: "hidden" });
    await page.reload();
    await page.locator("nav [data-a=people]").click();
    await main.getByText("声纹管理", { exact: true }).click();
    await audio.waitFor();
    assert.equal(await picker.count(), 0);
    await dialog.getByText("删除声纹", { exact: true }).click();
    await dialog.getByText("确认删除", { exact: true }).click();
    await page
      .locator("main")
      .getByText(/暂无已登记声纹/)
      .waitFor();
    assert.equal((await upload()).status, 200);
  } else {
    assert(await dialog.getByText("保存声纹").isDisabled());
  }
  await page.reload();
  await view();
  await dialog.getByText("删除", { exact: true }).click();
  await dialog.getByText("确认删除", { exact: true }).click();
  await dialog.getByText("没有待确认的声纹。").waitFor();
  await page.reload();
  await view();
  await dialog.getByText("没有待确认的声纹。").waitFor();
  await dialog.getByRole("button", { name: "关闭" }).click();
};
