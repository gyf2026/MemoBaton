// Run from frontend/web with node --test test/rule-updates.cjs. No server or feed.
const test = require("node:test");
const assert = require("node:assert/strict");
const { chromium } = require("playwright-core");
const { buildSync } = require("esbuild");
const { resolve } = require("node:path");

const script = buildSync({
  stdin: {
    loader: "tsx", resolveDir: process.cwd(),
    contents: `
      import { createRoot } from "react-dom/client";
      import { RulesEditor } from "../shared/ui/Settings";
      import { RuleUpdates } from "../shared/ui/RuleUpdates";
      const root = createRoot(document.querySelector(".legacy"));
      let id = 0;
      window.calls = [];
      window.enter = (mode, mobile) => {
        let rules = { version: 8, package: { edition: 2 }, builtin_edition: 1,
          project_organize: "custom", voice_summarize: "original",
          customized_keys: ["project_organize"], mcp_guidance: {zh:"", en:""} };
        const s = { scopes: mode === "guest" ? ["admin"] : ["owner"], mobile, client: {
          async getRules() {
            calls.push("get");
            return { update_configured: mode !== "offline", rules };
          },
          async checkAutomaticRuleUpdate() {
            calls.push("automatic");
            if (mode === "slow") return new Promise(resolve => window.finish = () => resolve(file));
            if (mode === "fail") throw Error();
            return mode === "new" ? file : null;
          },
          async checkOfficialRuleUpdate() {
            calls.push("official");
            if (window.fail) throw Error();
            return window.file;
          },
          async updateRules(input) {
            calls.push(input);
            if (window.fail) throw Error();
            const edition = input.package ? 3 : input.restore_package === "previous" ? 2 : 1;
            rules = {...rules, version: rules.version + 1, package: {edition},
              previous_edition: rules.package.edition, voice_summarize: edition === 3 ? "updated" : "original"};
            return rules;
          }
        }};
        root.render(<RuleUpdates key={++id} s={s}><RulesEditor s={s} mobile={mobile}/></RuleUpdates>);
      };
    `,
  },
  bundle: true, write: false, jsx: "automatic",
  nodePaths: [resolve("node_modules")],
  alias: { "@memobaton/shared": resolve("../shared/src/index.ts") },
}).outputFiles[0].text;

for (const mobile of [false, true]) test(mobile ? "mobile rules" : "web rules", async t => {
  const browser = await chromium.launch({ channel: "chrome" });
  t.after(() => browser.close());
  const page = await browser.newPage({ viewport: { width: 320, height: 640 } });
  page.setDefaultTimeout(2500);
  await page.route("**/*", route => route.abort());
  await page.setContent('<div class="A"><main><div class="body"><div class="legacy"></div></div></main></div>');
  for (const path of ["../shared/ui/layout.css", "../shared/ui/legacy.css", "../shared/ui/controls.css", ...(mobile ? ["../mobile/src/mobile.css"] : [])])
    await page.addStyleTag({ path });
  await page.addScriptTag({ content: script });
  const file = { payload: ' { "edition": 3, "guidance": {"zh":"示例"} } ', sha256: "digest", signature: "signed" };
  await page.evaluate(f => window.file = f, file);
  const enter = async mode => {
    await page.evaluate(args => window.enter(...args), [mode, mobile]);
    await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
    if (mode !== "guest") await page.locator("summary").first().click();
  };
  const calls = () => page.evaluate(() => window.calls);
  const click = name => page.getByRole("button", { name, exact: true }).click();
  const see = text => page.getByText(text, { exact: true }).first().waitFor();
  await enter("guest");
  assert.deepEqual(await calls(), []);
  await enter("offline");
  await see("在线更新暂不可用");
  assert(!(await calls()).includes("automatic"));
  await enter("slow");
  await page.waitForFunction(() => !!window.finish);
  await enter("fail");
  await page.evaluate(() => window.finish());
  await see("规则版本 v2");
  assert.equal(await page.locator("output").innerText(), "");
  assert.equal(await page.getByText("更新至 v3").count(), 0);
  await page.evaluate(() => window.fail = true);
  await click("检查更新");
  await see("检查失败，请稍后重试。当前规则未变。");
  await page.evaluate(() => window.fail = false);
  await click("检查更新");
  await see("更新至 v3");
  assert.equal((await calls()).filter(c => c === "official").length, 2);
  await enter("new");
  await see("更新至 v3");
  assert(!(await calls()).some(c => typeof c === "object"));
  assert(await page.locator(".llm-card").evaluate(el => el.scrollWidth <= el.clientWidth && el.getBoundingClientRect().right <= innerWidth));
  if (!mobile) {
    await page.locator("textarea").first().fill("unsaved");
    assert(await page.getByRole("button", { name: "更新至 v3" }).isDisabled());
    await click("撤销草稿修改");
  }
  await page.evaluate(() => window.fail = true);
  await click("更新至 v3");
  await page.locator("output").filter({hasText:"无法完成请求"}).waitFor();
  await see("规则版本 v2");
  await page.evaluate(() => window.fail = false);
  await click("更新至 v3");
  await see("规则版本 v3");
  await click("切换至上一版 v2");
  await see("规则版本 v2");
  await click("恢复内置规则包");
  await see("规则版本 v1");
  assert.deepEqual((await calls()).filter(c => typeof c === "object"), [
    { expected_version: 8, package: file }, { expected_version: 8, package: file },
    { expected_version: 9, restore_package: "previous" },
    { expected_version: 10, restore_package: "builtin" },
  ]);
  if (mobile) await see("custom");
  else assert.equal(await page.locator("textarea").first().inputValue(), "custom");
  await enter("current");
  await page.evaluate(() => window.file.payload = '{"edition":2}');
  await click("检查更新");
  await see("已是最新版本");
  assert.equal(await page.getByText(/更新至 v/).count(), 0);
});
