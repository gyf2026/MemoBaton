// Run from frontend/web with node --test test/scene-share.cjs. No server.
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
      import { SceneShare } from "../shared/ui/SceneShare";
      import { MemoBatonClient, MemoryCredentialStore, FetchRequestAdapter } from "@memobaton/shared";
      const target = { id: "center", mode: "remote", runtime: "rust", status: "online",
        instanceId: "hub", baseUrl: "https://center.invalid", credentialRef: "center" };
      window.writes = [];
      const client = new MemoBatonClient({
        target, credentialStore: new MemoryCredentialStore({ center: "owner" }),
        requestAdapter: new FetchRequestAdapter({ fetchImpl: async (url, init) => {
          window.writes.push(JSON.parse(init.body));
          return Response.json({ ok: true, duplicate: false });
        }}),
      });
      client.listProjects = async () => ({ items: ["A", "B"].map(id =>
        ({ id, display_name: "同名", status: "active" })) });
      window.switchHub = () => client.switchTarget({ ...target, instanceId: "other" });
      createRoot(document.querySelector("main")).render(
        <SceneShare s={{ client, target, canListTokens: true }} id="m:1" summary="周五交付，私人信息" />
      );
    `,
  },
  bundle: true, write: false, jsx: "automatic",
  nodePaths: [resolve("node_modules")],
  alias: { "@memobaton/shared": resolve("../shared/src/index.ts") },
}).outputFiles[0].text;

for (const mobile of [false, true]) test(mobile ? "mobile scene share" : "web scene share", async t => {
  const browser = await chromium.launch({ channel: "chrome" });
  t.after(() => browser.close());
  const page = await browser.newPage({ offline: true, hasTouch: mobile, isMobile: mobile,
    viewport: { width: mobile ? 360 : 1280, height: 800 } });
  page.setDefaultTimeout(5000);
  await page.setContent('<meta name="viewport" content="width=device-width"><main></main>');
  await page.addScriptTag({ content: script });
  const press = name => {
    const button = page.getByRole("button", { name, exact: true });
    return mobile ? button.tap() : button.click();
  };
  const field = page.getByRole("textbox");
  const writes = () => page.evaluate(() => window.writes);
  const open = async () => {
    await press("加入项目");
    assert.equal(await field.inputValue(), "周五交付，私人信息");
    await page.getByRole("combobox").selectOption({ label: "同名 · B" });
  };
  await open();
  await field.fill("取消的草稿");
  await press("取消");
  await open();
  await field.fill("   ");
  assert(await page.getByRole("button", { name: "确认分享摘要" }).isDisabled());
  await field.fill(" 周六交付，补充验收！ ");
  assert.deepEqual(await writes(), []);
  await press("确认分享摘要");
  await page.getByRole("status").waitFor();
  assert.deepEqual(await writes(), [{ project_id: "B", project_name: "同名", confirmed: true,
    expected_summary: "周五交付，私人信息", text: "周六交付，补充验收！" }]);
  await open();
  await field.fill("新草稿");
  await page.evaluate(() => window.switchHub());
  await press("确认分享摘要");
  await page.getByRole("alert").waitFor();
  assert.equal((await writes()).length, 1);
});
