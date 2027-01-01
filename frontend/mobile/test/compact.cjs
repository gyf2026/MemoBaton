// Run after npm run build. Serve the bundle and fixtures entirely via interception.
const { chromium } = require("../../web/node_modules/playwright-core");
const assert = require("node:assert/strict");
const { join } = require("node:path");
const { mkdirSync } = require("node:fs");
const out = process.env.SHOTS;
if (out) mkdirSync(out, { recursive: true });
async function check(browser, locale, width) {
  const page = await browser.newPage({ locale, viewport: { width, height: 680 }, isMobile: true, hasTouch: true });
  page.setDefaultTimeout(3000);
  const errors = [];
  page.on("pageerror", e => errors.push(e.message));
  // Exercise the native navigation stack without any recording or device APIs.
  await page.addInitScript(() => { window.memobatonAndroid = {}; });
  let watch = true;
  const intake = [
    { name: "recorder-local", local: true, paused: false },
    { name: "demo", label: "Demo", local: false, paused: false },
    { name: "studio", label: "Demo", local: false, paused: false },
  ];
  let devices = [];
  const recorder = { name: "external-mic", via: "pair-link:device_record", scopes: ["transcript:write"] };
  let recorders = [];
  let tips = ["existing"];
  let connected = false;
  let revoked = false;
  let grantsFailed = false;
  const next = new Date();
  next.setMonth(next.getMonth() + 1, 6);
  const due = next.toISOString();
  let complete = false;
  let owner = true;
  let data = false;
  const tools = ["list_todos", "update_todo", "list_project_history", "list_agent_conversations", "get_transcripts"];
  await page.route("**/*", route => {
    const { pathname } = new URL(route.request().url());
    if (!pathname.startsWith("/api/"))
      return route.fulfill({ path: join("dist", pathname === "/" ? "index.html" : pathname) });
    if (pathname === "/api/admin/guided-settings" && route.request().method() === "PUT")
      watch = route.request().postDataJSON().people_scope.watchlist;
    if (grantsFailed && pathname === "/api/admin/tokens")
      return route.fulfill({ status: 500, json: { code: "read_failed" } });
    if (pathname === "/api/admin/listening/sources" && route.request().method() === "POST") {
      const { name, paused } = route.request().postDataJSON();
      intake.find(item => item.name === name).paused = paused;
      return route.fulfill({ json: { paused } });
    }
    const json = {
      "/api/admin/todo-sources": { agent: true, voice: true },
      "/api/admin/listening/sources": { items: intake },
      "/api/admin/plugins/semantic/config": { config: { min_score: 0.5 } },
      "/api/admin/llm": { state: "unset", configured: false, enabled: false },
      "/api/admin/organize": { running: 0, queued: 0, paused: 0, pending: 0, items: [] },
      "/api/admin/plugins": { components: { semantic: { enabled: true, state: "missing_runtime" } } },
      "/api/admin/rules": { update_configured: true, rules: {
        version: 1, package: { edition: 3 }, customized_keys: [], project_organize: "Demo",
        voice_summarize: "Example", mcp_guidance: { zh: "", en: "" },
      }, history: [] },
      "/api/admin/rules/check": { payload: JSON.stringify({ edition: 4 }) },
      "/api/admin/devices": { items: devices },
      "/api/admin/watchlist": { items: tips.map(id => ({ id, title: id, created_at: due, kind: "memory" })) },
      "/api/admin/guided-settings": { item_wait_minutes: 10, voice_silence_secs: 180, audio_retention_days: 30, people_scope: { watchlist: watch } },
      "/api/admin/tokens": { tokens: [
        ...recorders,
        { name: "desktop-console", scopes: ["owner"], client: "desktop-console", via: "pair-local" },
        { name: "recorder-local", scopes: ["transcript:write"], client: "recorder", via: "pair-local" },
        { name: "phone", scopes: ["memory:read"], via: "pair-link:mobile_client" },
        { id: 5, name: "demo", scopes: ["memory:read", "agent:shared"], via: "agent-preset-v1",
          revoked_at: revoked ? "2026-10-01T00:00:00Z" : null },
      ] },
      "/api/admin/agents/activity": { agents: [
        { token_id: 5, authorized: !revoked, connection_seen: connected },
      ] },
      "/api/admin/resources/jobs": { jobs: [{ feature: "recording", resource_id: "asr.local", status: complete ? "succeeded" : "queued" }] },
      "/api/admin/resources/catalog": { models: [
        { id: "asr.sensevoice-small-int8", kind: "asr" },
        { id: "voiceprint.3dspeaker-campplus", kind: "voiceprint" },
        { id: "voiceprint.pyannote-segmentation-3", kind: "segmentation" },
      ], free_bytes: 1000000 },
      "/api/admin/settings": { listening: { paused: false } },
      "/api/instance": { instance_id: "test" },
      "/api/core/status": { instance_id: "test" },
      "/api/admin/connections/options": { clients: [] },
      "/api/context/get_my_permissions": { source: "demo", scopes: owner ? ["owner"] : ["memory:read"], allowed_tools: tools },
      "/api/context/list_agent_conversations": { items: data ? [{
        agent: "Demo", session_id: "demo", title: "Photo trip", occurred_at: new Date().toISOString(), turn_count: 3,
      }] : [] },
      "/api/todos": { items: data ? [
        { id: "1", title: "Pack camera", status: "open", source: "local", version: 1, due },
        { id: "2", title: "Buy camera", status: "done", source: "local", version: 1, due },
      ] : [] },
    }[pathname] || { items: [], tokens: [], people_scope: { watchlist: true }, components: {} };
    return route.fulfill({ json });
  });
  const shot = async name => {
    if (out) await page.screenshot({ path: join(out, locale + "-" + width + "-" + name + ".png") });
  };
  await page.goto("http://127.0.0.1/");
  await page.locator(".home .start button").waitFor();

  const zh = locale === "zh-CN";
  const nav = page.locator(".phoneNav");
  const links = page.locator(".todayLinks button");
  const back = () => page.evaluate(() => !window.dispatchEvent(new Event("memobaton:back", { cancelable: true })));
  const narrow = async () => assert(await page.locator("main").evaluate(el => el.scrollWidth <= el.clientWidth + 1));
  const today = async () => {
    await nav.locator("[data-a=today]").tap();
    await page.locator(".home").waitFor();
  };
  const pageSettings = async expectedCount => {
    await nav.locator(".allButton").tap();
    const menu = page.locator(".mobileMenu");
    await menu.waitFor();
    assert.equal(await page.locator(".body > .scopeNote, .moduleRow").count(), 0);
    assert.match(await menu.locator(":scope > :first-child").innerText(), /记忆中心|Memory hub/);
    assert.equal(await menu.locator(":scope > :last-child").getAttribute("data-a"), "manage");
    await menu.locator("[data-a=devices] small").filter({
      hasText: expectedCount ? new RegExp("^" + expectedCount + "$") : /仅本机|This device only/,
    }).waitFor();
    await page.getByRole("button", { name: zh ? "页面设置" : "Page settings", exact: true }).tap();
    await page.locator(".moduleRow").first().waitFor();
  };
  const toggle = k => page.locator(".moduleRow").filter({ has: page.locator('[data-a=' + k + ']') }).locator(".dockCheck").tap();
  assert.match(await page.locator(".home > section:first-child .guide").innerText(), /这里显示|Tasks from/);
  assert.equal(await nav.locator("a,button").count(), 5);
  const welcome = page.locator(".home .agentWelcome");
  assert.equal(await welcome.locator("img").count(), 4);
  assert.equal(await welcome.locator('[title="WorkBuddy"],[title="DeepSeek Harness"]').count(), 2);
  assert.equal(await welcome.getByRole("img", { name: zh ? "更多" : "More" }).innerText(), "…");
  const both = zh ? ["值得留意", "时间线"] : ["Highlights", "Timeline"];
  const verify = async expected => {
    await page.locator(".mobileTop .todayLinks button").nth(expected.length - 1).waitFor();
    assert.deepEqual(await links.allTextContents(), expected);
    await narrow();
  };
  await verify(both);
  await links.locator("svg.lucide-lightbulb").waitFor();
  await links.locator("svg.lucide-clock").waitFor();
  await page.waitForFunction(() => Object.keys(localStorage).some(k => k.startsWith("memobaton.highlights.seen.")));
  tips = ["new", "existing"];
  await page.reload();
  const badge = links.locator(".highlightIcon > span").filter({ hasText: /^1$/ });
  await badge.waitFor();
  assert((await badge.boundingBox()).width >= 15);
  await narrow();
  await links.first().tap();
  await page.locator(".note").first().waitFor();
  assert(await back());
  await verify(both);
  for (const [i, key] of ["watch", "time"].entries()) {
    await links.nth(i).tap();
    await page.locator('#app[data-page=' + key + ']').waitFor();
    if (i) await page.locator(".top .backArrow").tap();
    else assert(await back());
    await verify(both);
    assert.equal(await back(), false);
  }
  await pageSettings(0);
  await today();
  recorders = [recorder];
  await nav.locator(".allButton").tap();
  const devicesLink = page.locator(".mobileMenu [data-a=devices]");
  await devicesLink.locator("small").filter({ hasText: /^1$/ }).waitFor();
  await devicesLink.tap();
  const entries = page.locator(".deviceTypes button");
  await entries.first().waitFor();
  const tops = await entries.evaluateAll(buttons => buttons.map(button => button.getBoundingClientRect().top));
  assert.equal(tops.length, 3);
  assert.equal(new Set(tops).size, 1);
  const summary = page.locator(".deviceSettings summary", {
    hasText: zh ? "高级 · 多后端同步对端" : "Advanced · Sync peers",
  });
  assert.equal(await summary.evaluate(el => el.parentElement.open), false);
  await summary.tap();
  assert.equal(await summary.evaluate(el => el.parentElement.open), true);
  await summary.tap();
  const row = page.locator(".deviceSettings article").filter({ hasText: recorder.name });
  await row.getByRole("button", { name: zh ? "撤销授权" : "Revoke access" }).waitFor();
  await narrow();
  await today();
  devices = [{ id: "pair:1", source_name: "phone", status: "active" }, { id: "pair:2", status: "removed" }];
  await pageSettings(2);
  await today();
  devices.push({ id: "mic", source_name: recorder.name, status: "active" });
  await pageSettings(2);
  await today();
  devices.pop();
  recorders = [{ ...recorder, revoked_at: "2026-10-01T00:00:00Z" }];
  for (const expected of [false, true]) {
    await pageSettings(1);
    const control = page.locator(".moduleRow:has([data-a=watch]) [role=switch]");
    await control.tap();
    await page.locator('.moduleRow:has([data-a=watch]) [aria-checked=' + expected + '][role=switch]:enabled').waitFor();
    await today();
    await verify(expected ? both : both.slice(1));
  }
  data = true;
  await page.locator(".home .box .more").first().tap();
  await page.locator(".top .agendaTools .square").tap();
  await page.locator("dialog .calendar").waitFor();
  await shot("calendar");
  await page.locator(".calHead button").last().tap();
  await page.locator(".calendar [aria-pressed]").nth(5).tap();
  await page.locator(".focusedDay[data-date$='-06']").waitFor();
  await page.locator(".agendaTools .filters button").nth(1).tap();
  const tasks = page.locator(".agenda .tasktext");
  assert.equal(await tasks.count(), 1);
  assert.match(await tasks.innerText(), /Pack camera/);
  await narrow();
  await shot("tasks");
  await page.locator(".agendaTools .filters button").last().tap();
  assert.match(await tasks.innerText(), /Buy camera/);
  await page.locator(".agendaTools .filters button").first().tap();
  assert.equal(await tasks.count(), 2);
  await page.locator(".agendaTools .square").tap();
  await page.locator(".calHead button").last().tap();
  assert(await back());
  assert.equal(await tasks.count(), 2);
  data = false;
  await page.getByRole("button", { name: zh ? "待办与日程设置" : "Agenda settings" }).tap();
  await page.locator(".settings [role=switch]").nth(1).waitFor();
  assert.equal(await page.locator(".settings [role=switch]").count(), 2);
  await narrow();
  assert(await back());
  await page.locator("#app[data-page=tasks]").waitFor();
  await nav.locator(".allButton").tap();
  await page.locator(".mobileMenu [data-a=manage]").tap();
  await page.getByRole("button", { name: zh ? "智能整理设置" : "Organization settings" }).tap();
  await page.getByRole("heading", { name: zh ? "智能整理设置" : "Organization settings", exact: true }).first().waitFor();
  const settings = page.locator(".organizationList");
  await settings.getByText(zh ? "有新版 v4" : "Update v4", { exact: false }).waitFor();
  assert.equal(await settings.getByRole("switch").count(), 2);
  assert.match(await settings.innerText(), /未配置|Not configured/);
  assert.match(await settings.innerText(), /暂无任务|No tasks/);
  assert.match(await settings.innerText(), /缺少向量模型|Model missing/);
  assert.match(await settings.innerText(), /v3/);
  assert(await page.locator("main").evaluate(el => el.scrollHeight <= el.clientHeight));
  await shot("organization");
  const inlineNumber = async input => assert(await input.evaluate(el =>
    el.offsetWidth < 110 && el.getBoundingClientRect().left > el.parentElement.getBoundingClientRect().left + 80));
  const more = settings.locator("section > details > summary").filter({ hasText: /更多|More/ }).first();
  await more.tap();
  for (const field of await settings.locator("input[type=number]:visible").all()) await inlineNumber(field);
  await shot("schedule");
  await more.tap();
  const panels = settings.locator(".details-box > summary");
  assert.equal(await panels.count(), 4);
  for (const panel of await panels.all()) {
    await panel.tap();
    assert(await settings.locator("details[open]").count());
    if (await settings.locator(".rulePackage").isVisible()) {
      const version = await settings.locator(".rulePackage b").boundingBox();
      const update = await settings.locator(".rulePackage button").first().boundingBox();
      assert(version.y >= update.y && version.y < update.y + update.height);
      assert.equal(await settings.locator(".rulePreview .tag").count(), 2);
      await settings.locator(".rulePreview").last().scrollIntoViewIfNeeded();
      await shot("rules");
    }
    assert.equal(await settings.locator("input[type=number]").count(), 1);
    assert.doesNotMatch(await settings.innerText(), /相似度阈值|Similarity threshold|录音上传后等待|Wait after last upload/);
    assert.doesNotMatch(await settings.innerText(), /仍可查阅原文|Original text is still available/);
    await narrow();
    await panel.tap();
    assert.equal(await settings.locator("details[open]").count(), 0);
  }
  assert(await back());
  await page.locator("#app[data-page=manage]").waitFor();
  await today();
  for (const key of ["today", "library"]) {
    await nav.locator("[data-a=" + key + "]").tap();
    await page.locator(".agentWelcome button").waitFor();
    assert.equal(await page.locator(".agentWelcome button, .connectBtn:visible").count(), 1);
    assert.equal(await page.locator(".agentWelcome h2").innerText(), zh ? "接入第一个 Agent" : "Connect your first agent");
    assert.equal(await page.locator(".agentWelcome p").count(), 0);
    await shot(key);
    await page.locator(".agentWelcome button").tap();
    await page.locator("dialog .filters").waitFor();
    connected = key === "library";
    assert(await back());
    await page.locator('#app[data-page=' + key + ']').waitFor();
  }
  await page.locator(".chat-filters[data-ready=true]").waitFor();
  assert.equal(await page.locator(".agentWelcome").count(), 0);
  await today();
  await page.locator(".homeAI .empty:not([role])").waitFor();
  assert.equal(await page.locator(".agentWelcome").count(), 0);
  await shot("connected");
  revoked = true;
  await page.evaluate(() => window.dispatchEvent(new Event("pageshow")));
  await page.locator(".homeAI .agentWelcome").waitFor();
  revoked = false;
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await page.locator(".homeAI .empty:not([role])").waitFor();
  assert.equal(await page.locator(".agentWelcome").count(), 0);
  connected = false;
  grantsFailed = true;
  await page.reload();
  await page.locator(".homeAI .empty:not([role])").waitFor();
  assert.equal(await page.locator(".agentWelcome").count(), 0);
  grantsFailed = false;
  await pageSettings(1);
  await toggle("tasks");
  await toggle("library");
  await toggle("time");
  await toggle("watch");
  await today();
  await verify(both);
  await links.last().tap();
  await page.locator("#app[data-page=time]").waitFor();
  assert(await back());
  await verify(both);
  data = true;
  await page.reload();
  await page.locator(".home .task").waitFor();
  await page.locator(".homeAI").filter({ hasText: "Photo trip" }).waitFor();
  await page.locator(".homeAI .agentWelcome").waitFor();
  await shot("history");
  await nav.locator("[data-a=audio]").tap();
  await page.getByRole("button", { name: zh ? "声音设置" : "Voice settings", exact: true }).tap();
  const rows = page.locator(".speech-settings .model-progress");
  await rows.filter({ hasText: /排队中|Queued/ }).waitFor();
  assert.equal(await rows.count(), 1);
  complete = true;
  await page.locator(".speech-settings h2 button").first().tap();
  await rows.waitFor({ state: "detached" });
  assert.equal(await page.locator(".speech-settings details").count(), 0);
  await shot("sound");
  const speech = page.locator(".speech-settings");
  await inlineNumber(speech.locator("input[type=number]"));
  const cloud = speech.getByRole("button", { name: /配置云端语音识别|Configure cloud transcription/ });
  assert.match(await cloud.innerText(), /未配置|Not configured/);
  await cloud.tap();
  await page.locator("dialog input[type=url]").fill("https://example.invalid/v1");
  await page.locator("dialog button[type=submit]").tap();
  assert.match(await cloud.innerText(), /已配置|Configured/);
  await cloud.tap();
  await page.getByRole("button", { name: /清除配置|Clear settings/ }).tap();
  assert.match(await cloud.innerText(), /未配置|Not configured/);
  await speech.getByRole("button", { name: /已授权录音设备 3|Authorized recording devices 3/ }).tap();
  await speech.getByText("studio", { exact: true }).waitFor();
  await speech.getByText("demo", { exact: true }).waitFor();
  assert.equal(await speech.getByRole("button", { name: /暂停接收|恢复接收|Pause intake|Resume intake/ }).count(), 0);
  intake[2].paused = true;
  await page.evaluate(() => window.dispatchEvent(new Event("pageshow")));
  const resume = speech.getByRole("button", { name: /恢复接收 · Demo · studio|Resume intake · Demo · studio/ });
  await resume.waitFor();
  assert.equal(intake[0].paused, false);
  assert.equal(intake[1].paused, false);
  assert.equal(intake[2].paused, true);
  await shot("sources");
  await resume.tap();
  await resume.waitFor({ state: "hidden" });
  assert.equal(intake[2].paused, false);
  intake[2].paused = true;
  await page.evaluate(() => window.dispatchEvent(new Event("pageshow")));
  await resume.waitFor();
  await narrow();
  data = false;
  owner = false;
  await page.reload();
  await page.locator(".home .box .more").first().waitFor();
  assert.equal(await page.locator(".home > section:first-child .box .guide, .home .agentWelcome").count(), 0);
  assert.deepEqual(await links.allTextContents(), [zh ? "时间线" : "Timeline"]);
  tools.pop();
  await page.evaluate(() => window.dispatchEvent(new Event("pageshow")));
  await page.locator(".todayLinks").waitFor({ state: "detached" });
  assert.equal(await nav.locator("[data-a=time]").count(), 0);
  owner = true;
  tools.splice(tools.indexOf("list_project_history"), 1);
  await page.reload();
  await page.locator(".home > section:first-child .guide").waitFor();
  assert.equal(await page.locator(".homeAI").count(), 0);
  await narrow();
  assert.deepEqual(errors, []);
  console.log(locale, width, "passed");
  await page.close();
}
(async () => {
  const browser = await chromium.launch();
  try {
    for (const locale of ["zh-CN", "en-US"]) for (const width of [320, 390]) await check(browser, locale, width);
  } finally { await browser.close(); }
})();
