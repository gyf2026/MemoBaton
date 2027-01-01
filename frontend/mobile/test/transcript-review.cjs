// Set TEST_TRANSCRIPT_REVIEW=1 when running conversations.cjs against a Core with versioned voice reviews.
const assert = require("node:assert/strict");
const { DatabaseSync } = require("node:sqlite");

module.exports = async function transcriptReview({ page, desktop, dir, base, owner, post }) {
  const db = new DatabaseSync(dir + "/memobaton.sqlite3");
  const at = new Date(Date.now() - 10000).toISOString();
  try {
    db.exec("INSERT INTO sources(id,name,kind) VALUES(998,'test-speech','file')");
    db.prepare("INSERT INTO audio(id,source_id,path,started_at,duration_s) VALUES(998,998,'',?,2)").run(at);
    db.prepare(
      "INSERT INTO segments(id,source_id,audio_id,started_at,ended_at,text,speaker_label) VALUES(998,998,998,?,?,'最早的原话','我')",
    ).run(at, at);
    db.prepare(
      "INSERT INTO memories(id,source_id,created_at,kind,text,covers_from,covers_to,details) VALUES(998,998,?,'conversation','人工正文',?,?,?)",
    ).run(at, at, at, JSON.stringify({ segment_ids: [998], manual: { text: true } }));
    db.exec(
      "INSERT INTO voice_evidence VALUES(998,998); UPDATE segments SET text='已更正的原话' WHERE id=998",
    );
  } finally {
    db.close();
  }
  await page.locator(".phoneNav [data-a=audio]").tap();
  await desktop.locator('nav [data-a="audio"]').first().click();
  const entry = ".event .line";
  await desktop.locator(entry).filter({ hasText: "已更正的原话" }).first().click();
  await desktop.getByText("核对摘要", { exact: true }).click();
  const area = desktop.getByLabel("摘要正文");
  await area.fill("待复核的新稿");
  await page.locator(entry).filter({ hasText: "已更正的原话" }).first().tap();
  await page.getByRole("button", { name: "校对转写" }).tap();
  await page.getByLabel("校对转写").fill("再次更正的原话");
  const saveCorrection = page.getByRole("button", { name: "保存", exact: true });
  await page.getByLabel("确认本段说话人").fill("我");
  const competing = await fetch(base + "/api/segments/998", {
    method: "PATCH",
    headers: {
      Authorization: "Bearer " + owner, "Content-Type": "application/json", "X-MemoBaton-Admin": "1",
    },
    body: JSON.stringify({
      text: "其他端已更正", speaker_label: "同事",
      expected: { text: "已更正的原话", speaker_label: "我", speaker_confirmed: false },
    }),
  });
  assert.equal(competing.status, 200);
  const correction = async (status) => {
    const pending = page.waitForResponse(
      (r) => r.request().method() === "PATCH" && r.url().endsWith("/segments/998"),
    );
    await saveCorrection.tap();
    const result = await pending;
    assert.equal(result.status(), status);
    return result.request().postDataJSON().expected;
  };
  await correction(409);
  assert(await saveCorrection.isDisabled());
  await page.getByText("刷新本段").tap();
  await page.getByText(/最新转写「其他端已更正」/).waitFor();
  assert.equal(await page.getByLabel("校对转写").inputValue(), "再次更正的原话");
  assert.equal(await page.getByLabel("确认本段说话人").inputValue(), "我");
  assert.deepEqual(await correction(200), {
    text: "其他端已更正", speaker_label: "同事", speaker_confirmed: true,
  });
  await page.locator(entry).filter({ hasText: "再次更正的原话" }).first().waitFor();

  const save = desktop.getByText("确认已核对并保存摘要");
  async function submit(status) {
    const response = desktop.waitForResponse(
      (r) => r.request().method() === "PATCH" && r.url().includes("/memories/"),
    );
    await save.click();
    const result = await response;
    assert.equal(result.status(), status);
    const body = result.request().postDataJSON();
    assert.equal(body.reviewed_transcript, true);
    assert.equal(body.text, "待复核的新稿");
    assert(body.reason);
    return body.version;
  }
  const old = await submit(409);
  const refresh = desktop.getByText("读取最新版并保留草稿");
  await refresh.waitFor();
  assert(await save.isDisabled());
  assert.equal(await area.inputValue(), "待复核的新稿");
  await refresh.click();
  await desktop
    .locator(".reviewEvidence")
    .getByText(/再次更正的原话/)
    .waitFor();
  assert((await submit(200)) > old);
  const result = await fetch(base + "/api/memories/m:998", { headers: { Authorization: "Bearer " + owner } });
  const { memory } = await result.json();
  assert.equal(memory.text, "待复核的新稿");
  assert(!memory.needs_refresh && !memory.details.inferences_invalidated);
  console.log("PASS cross-device correction, stale draft and versioned review");

  const paired = await page.context().browser().newPage({
    locale: "zh-CN",
    viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true,
  });
  paired.setDefaultTimeout(6000);
  const change = (text) => {
    const db = new DatabaseSync(dir + "/memobaton.sqlite3");
    try { db.prepare("UPDATE segments SET text=? WHERE id=998").run(text); }
    finally { db.close(); }
  };
  change("管理手机核对依据");
  const link = await post("admin/pairing-links", owner, {
    base_url: base, purpose: "mobile_client", management: true, name: "personal-review",
  });
  await paired.goto(link.url);
  await paired.getByRole("button", { name: "确认配对", exact: true }).tap();
  await paired.locator(".phoneNav [data-a=audio]").tap();
  await paired.locator(entry).filter({ hasText: "管理手机核对依据" }).first().tap();
  await paired.getByText("核对摘要", { exact: true }).tap();
  const body = paired.getByLabel("摘要正文");
  await body.fill("管理手机核对后的摘要");
  change("管理手机最新依据");
  const confirm = paired.getByText("确认已核对并保存摘要");
  async function savePhone(status) {
    const response = paired.waitForResponse(
      (r) => r.request().method() === "PATCH" && r.url().includes("/memories/"),
    );
    await confirm.tap();
    const result = await response;
    assert.equal(result.status(), status);
    assert.deepEqual(Object.keys(result.request().postDataJSON()).sort(), ["reason", "reviewed_transcript", "text", "version"]);
  }
  await savePhone(409);
  await paired.getByText("读取最新版并保留草稿").tap();
  await paired.locator(".reviewEvidence").getByText(/管理手机最新依据/).waitFor();
  assert.equal(await body.inputValue(), "管理手机核对后的摘要");
  await savePhone(200);
  await paired.getByText("管理手机核对后的摘要", { exact: true }).first().waitFor();
  await paired.close();
  console.log("PASS management pairing reviewed the latest transcript as an independent owner");
};
