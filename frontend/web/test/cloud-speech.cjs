// Uses the disposable local hub from mobile.cjs and an independent provider.
const assert = require("node:assert/strict");
const { createServer } = require("node:http");
const { once } = require("node:events");
const { readFileSync } = require("node:fs");

module.exports = async function cloudSpeech(browser, url, owner) {
  const sample = readFileSync("../../rust/crates/memobaton-server/assets/one-two-three.wav");
  let uploads = 0;
  const provider = createServer(async (req, res) => {
    const reply = (body, status = 200) => {
      res.writeHead(status, { "content-type": "application/json" });
      res.end(JSON.stringify(body));
    };
    if (req.url === "/anonymous/models") {
      assert(!req.headers.authorization);
      return reply({ data: [{ id: "anonymous" }] });
    }
    if (req.headers.authorization !== "Bearer synthetic-only") return reply({ error: "bad key" }, 401);
    if (req.method === "GET" && req.url === "/custom/models")
      return reply({ data: [{ id: "chat" }, { id: "m42" }, { id: "synthetic-only" }] });
    if (req.method !== "POST") return reply({}, 404);
    assert.match(req.url, /^\/(custom|manual)\/audio\/transcriptions$/);
    const parts = await new Response(req, { headers: req.headers }).formData();
    assert.equal(parts.get("response_format"), "verbose_json");
    assert.deepEqual([...parts.keys()].sort(), ["file", "model", "response_format"]);
    assert.equal(parts.get("file").type, "audio/wav");
    assert(Buffer.from(await parts.get("file").arrayBuffer()).equals(sample));
    uploads++;
    switch (parts.get("model")) {
      case "chat": return reply({ error: { message: "synthetic-only" }, text: "ignored" });
      case "empty": return res.end();
      case "silent": return reply({ text: "  " });
      case "slow": return;
      case "m42": return reply({ segments: [{ text: "One two three!" }] });
      default: return reply({}, 400);
    }
  }).listen(0, "127.0.0.1");
  await once(provider, "listening");
  const base = "http://127.0.0.1:" + provider.address().port;
  try {
    for (const width of [320, 390, 1366]) {
      const mobile = width < 600;
      const page = await browser.newPage({
        locale: width === 390 ? "en-US" : "zh-CN", isMobile: mobile, hasTouch: mobile,
        viewport: { width, height: width === 320 ? 640 : 844 },
      });
      page.setDefaultTimeout(6000);
      await page.route("**/*", r => r.request().url().startsWith(url + "/") ? r.continue() : r.abort());
      await page.goto(url + (mobile ? "/mobile/" : "/"));
      await page.locator("[name=token]").fill(owner);
      const click = name => page.getByRole("button", { name }).filter({visible:true}).first().click();
      await click(/^连接$|^Connect$/);
      await page.locator((mobile ? ".phoneNav" : "nav") + " [data-a=audio]").click();
      await click(mobile ? /^声音设置$|^Voice settings$/ : /^设置$/);
      const open = () => click(/配置云端语音识别|Configure cloud transcription/);
      await open();
      const dialog = page.locator("dialog").filter({has:page.locator(".cloudTrial")});
      const address = dialog.locator("input[type=url]");
      const key = dialog.locator("input[type=password]");
      const model = dialog.getByLabel(/模型名称|Model ID/);
      const test = () => click(/^测试识别$|^Test speech$/);
      const list = () => click(/^获取模型$|^Get models$/);
      const before = uploads;
      await address.fill(base + "/custom/audio/transcriptions");
      await key.fill("synthetic-only");
      await list();
      await dialog.locator("select").selectOption("m42");
      assert.equal(await dialog.locator("option").count(), 3);
      assert.equal(uploads, before);
      await test();
      await dialog.getByText(/One two three!/).waitFor();
      assert.equal(uploads, before + 1);
      assert(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth + 1));
      if (process.env.SHOTS) await page.screenshot({path: process.env.SHOTS + "/cloud-" + width + ".png"});
      await dialog.locator("button[type=submit]").click();
      await open();
      assert.equal(await model.inputValue(), "m42");
      await key.fill("wrong");
      await test();
      await dialog.getByText(/识别失败|Test failed/).waitFor();
      await address.fill(base + "/anonymous");
      await list();
      await dialog.locator("option[value=anonymous]").waitFor({ state: "attached" });
      await address.fill(base + "/manual");
      assert.equal(await key.inputValue(), "");
      await key.fill("synthetic-only");
      await list();
      await dialog.getByText(/未获取到列表|No list available/).waitFor();
      await test();
      await dialog.getByText(/One two three!/).waitFor();
      for (const [id, message] of [
        ["chat", /识别失败|Test failed/],
        ["empty", /识别失败|Test failed/],
        ["silent", /没有识别|No speech/],
      ]) {
        await model.fill(id);
        assert.equal(await dialog.getByText(/One two three!/).count(), 0);
        await test();
        await dialog.getByText(message).waitFor();
      }
      await model.fill("slow");
      const pending = page.waitForRequest(r => r.url().endsWith("/cloud-speech/test"));
      await test();
      await pending;
      if (!mobile) await dialog.getByText(/识别超时/).waitFor({timeout:25000});
      await page.keyboard.press("Escape");
      await open();
      assert.equal(await model.inputValue(), "m42");
      assert.equal(await address.inputValue(), base + "/custom/audio/transcriptions");
      assert(!await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]).includes("synthetic-only")));
      await click(/清除配置|Clear settings/);
      await open();
      assert.equal(await key.inputValue(), "");
      await page.close();
      console.log("Cloud speech passed", width);
    }
  } finally {
    provider.close();
    provider.closeAllConnections();
  }
};
