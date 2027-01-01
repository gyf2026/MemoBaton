// Offline Activity + Transcript integration, using both shells' real styles and mocked reads.
import { chromium } from "playwright-core";
import { build } from "vite";
import assert from "node:assert/strict";
import { resolve } from "node:path";
const browser = await chromium.launch({ executablePath: process.env.CHROME });
try {
  for (const mobile of [false, true]) {
    const root = resolve(import.meta.dirname, mobile ? "../../mobile" : "..");
    const { output } = await build({
      root,
      logLevel: "error",
      build: {
        write: false,
        rollupOptions: { input: "/scene.jsx", output: { manualChunks: () => undefined } },
      },
      plugins: [
        {
          name: "scene",
          resolveId(id) {
            if (id === "/scene.jsx") return root + id;
          },
          load(id) {
            if (id !== root + "/scene.jsx") return;
            return `
        import {createRoot} from "react-dom/client";
        import "../shared/ui/base.css";
        import {Activity} from "../shared/ui/Activity";
        ${mobile ? 'import "./src/mobile.css";import "./src/index.css";import "./src/voice/voice.css";' : 'import "./src/shell.css";'}
        const time=new Date().toISOString();
        const recordings=["办公电脑","随身手机"].map((source,i)=>({source,segment_id:i+1,audio_id:i+1,time}));
        const client={sessionSignal:new AbortController().signal,onAccessHold:()=>()=>{},
          getMemories:async q=>{if(q.audio_id)return {items:[]};window.kind=q.kind;window.device=q.device;return {devices:recordings.map(c=>c.source),items:[{id:"m:1",kind:"summary",source:"办公电脑",time,
            title:"蓝盒发货安排",text:"周四交给小陈",details:{combined_body:"货号七的蓝盒定于周四发货，由小陈接收。",recordings}}]}},
          getRecordingSegments:async id=>({audio_started_at:time,audio_duration_s:4,items:[{id,audio_id:id,
            source:recordings[id-1].source,started_at:time,ended_at:time,has_audio:true,text:id===1?"蓝盒周四发，货号七":"蓝盒周四发，交给小陈"}]}),
          listTokens:async()=>({tokens:[]}),getTranscriptionFailures:async()=>({items:[]})
        };
        const s={onAccessHold:()=>()=>{},client,mobile:${mobile},canReadSegments:true,canPlaySpeech:true,canCorrectSpeech:true,canListTokens:true,target:{},lifetime:new AbortController().signal};
        const root=createRoot(document.getElementById("root"));
        window.show=page=>root.render(<div id="app" className="A">{!s.mobile && <aside/>}<main><div className="body">
          <Activity key={page} s={s} hidden={new Set()} page={page} audioHint="" /></div></main></div>);
      `;
          },
        },
      ],
    });
    const width = mobile ? 390 : 1200;
    const page = await browser.newPage({ locale: "zh-CN", viewport: { width, height: 820 } });
    page.setDefaultTimeout(3500);
    const errors = [];
    page.on("pageerror", (e) => {
      console.error(e);
      errors.push(e.message);
    });
    await page.route("**/*", (r) => r.abort());
    await page.setContent('<html lang="zh"><body><div id="root"></div></body></html>');
    for (const file of output.filter((f) => f.fileName.endsWith(".css")))
      await page.addStyleTag({ content: file.source });
    await page.addScriptTag({ type: "module", content: output.find((f) => f.isEntry).code });
    await page.waitForFunction(() => typeof window.show === "function");
    const shot = async (name) => {
      if (process.env.SHOTS)
        await page.screenshot({ path: resolve(process.env.SHOTS, width + "-" + name + ".png") });
    };
    for (const [name, kind] of [
      ["我的时间线", "timeline"],
      ["语音整理", "voice_timeline"],
    ]) {
      await page.evaluate((name) => window.show(name), name);
      await page.waitForFunction((k) => window.kind === k, kind);
      const row = page.locator(".event .line");
      await row.waitFor();
      assert.equal(await page.evaluate(() => window.kind), kind);
      assert.equal(await row.count(), 1);
      await shot(kind);
      if (!mobile || kind === "timeline") {
        for (const device of ["随身手机", "办公电脑", "录音", "全部"]) {
          await page.locator(".filters").getByRole("button", { name: device, exact: true }).click();
          await row.waitFor();
          const expected = ["录音", "全部"].includes(device) ? undefined : device;
          assert.equal(await page.evaluate(() => window.device), expected);
          assert.equal(await row.count(), 1);
        }
      }
      await row.click();
      const dialog = page.locator("dialog");
      await dialog.getByText(/货号七的蓝盒/).waitFor();
      assert.equal(await dialog.locator(".speech-transcript").count(), 0);
      await shot("body");
      await dialog.getByText("查看原始录音").click();
      await dialog.getByText(/蓝盒周四发，货号七/).waitFor();
      await shot("desk");
      await dialog.locator(".capture-tags button").nth(1).click();
      await dialog.getByText(/蓝盒周四发，交给小陈/).waitFor();
      assert.equal(await dialog.getByText(/蓝盒周四发，货号七/).count(), 0);
      assert.ok(await dialog.evaluate((d) => d.scrollWidth <= d.clientWidth + 1));
      await shot("phone");
      await page.keyboard.press("Escape");
    }
    assert.deepEqual(errors, []);
    await page.close();
  }
} finally {
  await browser.close();
}
