import { chromium } from "playwright-core";
import { build } from "vite";
import assert from "node:assert/strict";
import { resolve } from "node:path";

// Run with node test/voice-models.mjs [--mobile] [--en] from frontend/web. No API or device required.
const mobile = process.argv.includes("--mobile");
const lang = process.argv.includes("--en") ? "en" : "zh";
const root = resolve(import.meta.dirname, mobile ? "../../mobile" : "..");
const { output } = await build({
  root,
  build: { write: false, rollupOptions: { input: "/voice-fixture.jsx", output: { manualChunks: () => undefined } } },
  plugins: [{
    name: "voice-fixture",
    resolveId(id) { if (id === "/voice-fixture.jsx") return root + id },
    load(id) {
      if (id !== root + "/voice-fixture.jsx") return;
      const src = "../shared/ui";
      return `
        import { createRoot } from "react-dom/client";
        import { ApiError } from "@memobaton/shared";
        import { useRead } from "${src}/hooks.ts";
        import { VoiceSettings } from "${src}/VoiceSettings.tsx";
        import "${src}/base.css";
        ${mobile ? 'import "/src/mobile.css"; import "/src/index.css";' : ''}
        const models = ["asr.sensevoice-small-int8","voiceprint.3dspeaker-campplus","voiceprint.pyannote-segmentation-3"]
          .map((id,i)=>({id,kind:["asr","voiceprint","segmentation"][i],name:["SenseVoice Small","3D-Speaker CAM++","Pyannote 3.0"][i],source_status:"downloadable",note:"hf-mirror.com"}));
        const MB = 1048576;
        let n = 0, paused = true;
        const client = {
          getResourceCatalog: async()=>{
            if(!window.catalog) await new Promise(r=>setTimeout(r,10000));
            window.catalog=true;
            return {models,platform:"android",arch:"aarch64",free_bytes:9876543210};
          },
          getResourceJobs: async()=>{
            window.poll = ++n;
            if(n===3) {
              window.errorAt=performance.now();
              throw new ApiError(503,{});
            }
            if(n===4) window.recoveredAt=performance.now();
            if((n>1 && n<10) || n===13) await new Promise(r=>window.release=r);
            if(n===11) throw new ApiError(403,{});
            const active = n<5 || n>=10;
            const jobs = models.map(({id},i)=>({id:"job"+i,feature:"recording",resource_id:id,
              updated_at:new Date().toISOString(),status:i ? "succeeded" : active ? "running" : n===6 ? "failed" : "succeeded",
              total_bytes:[228,27,6][i]*MB,downloaded_bytes:[[0,14,37,37,60][n] ?? 90,27,6][i]*MB}));
            // History may contain obsolete retries, also returned on every poll.
            jobs.push({...jobs[0],id:"old",status:"failed",updated_at:"2020-01-01T00:00:00Z"});
            jobs.push({...jobs[1],id:"local",resource_id:"voiceprint.local",status:"skipped",updated_at:"2020-01-02T00:00:00Z"});
            return {jobs};
          },
          listIntakeSources:async()=>({items:[]}),
          listGlossary:async()=>({items:[]}),
          getSettings:async()=>({listening:{paused}}),
          setListeningPaused:async value=>{paused=value},
          getGuidedSettings:async()=>({auto_organize:true}),
          getTranscriptionFailures:async()=>({items:[]}),
          getVoiceprintStatus:async()=>({pending_count:0}),
          getLlmStatus:async()=>({}),
          setSpeechRecognition:async enabled=>{window.retry=enabled;return {ok:true}}
        };
        const components = Object.fromEntries(["transcription","voiceprint","mic","devices","capture_http"].map(k=>[k,{enabled:k!=="mic"}]));
        function Fixture({viewId}) {
          const plugins = useRead(async()=>{
            if(n>=5) await new Promise(r=>setTimeout(r,900));
            const ready=n>=5;
            return {components:{...components,transcription:{enabled:true,installed:ready},voiceprint:{enabled:true,installed:ready && n!==9}}};
          },String(viewId),true);
          const mobile = ${mobile};
          const target = n===8 ? {mode:"remote",baseUrl:"https://example.invalid"}
            : {mode:mobile?"local":"remote",baseUrl:"http://127.0.0.1"};
          return <div id="app" className="A"><header/><main><div className="body">
            <VoiceSettings s={{client,canListTokens:true,label:"Fixture",viewId,mobile,target}} plugins={plugins.data} pluginsPending={plugins.pending} changed={plugins.reload}/>
          </div></main></div>;
        }
        const root = createRoot(document.querySelector("#root"));
        window.hub = viewId=>root.render(viewId && <Fixture key={viewId} viewId={viewId}/>);
        window.hub(1);
      `;
    },
  }],
});
const browser = await chromium.launch();
try {
  const widths = mobile ? [320,390] : [1280];
  const page = await browser.newPage({viewport:{width:widths[0],height:800}});
  page.on("pageerror", console.error);
  page.setDefaultTimeout(7000);
  await page.route("**/*", route => route.abort());
  await page.setContent(`<html lang="${lang}"><body><div id="root"></div></body></html>`);
  for (const file of output.filter(f=>f.fileName.endsWith(".css")))
    await page.addStyleTag({content:file.source});
  await page.addScriptTag({type:"module",content:output.find(f=>f.isEntry).code});
  const panel = page.locator(".speech-settings");
  const rows = panel.locator(".model-progress");
  const status = panel.locator("small[role=status]");
  const ready = /本地模型已就绪|Local model ready/;
  async function shot(state) {
    for (const width of widths) {
      await page.setViewportSize({width,height:1700});
      assert.ok(await page.locator("main").evaluate(el=>el.scrollWidth<=el.clientWidth+1));
      if(process.env.SHOTS) await panel.screenshot({path:`${process.env.SHOTS}/${lang}-${width}-${state}.png`});
    }
    await page.setViewportSize({width:widths[0],height:800});
  }
  await rows.getByText(/14 MB/).waitFor();
  await shot("progress");
  await panel.evaluate(d => {
    window.row = d.querySelector(".model-progress");
    window.switches = [...d.querySelectorAll('[role="switch"]')];
    document.querySelector("main").scrollTop = 80;
    window.before = document.querySelector("main").scrollTop;
    window.position = window.row.getBoundingClientRect().top;
    window.glitches = [];
    window.observer = new MutationObserver(() => {
      if ((window.poll<9 && /重新准备模型|Prepare model again/.test(d.textContent)) ||
          (window.poll<5 && (!window.row.isConnected || !window.row.textContent.includes("MB"))) ||
          window.switches.some((s,i)=>!s.isConnected || s.ariaChecked!==String(i!==0)) ||
          /未下载|Not downloaded|可下载|Downloadable|hf-mirror|asr\.|voiceprint\./.test(d.textContent))
        window.glitches.push(d.textContent);
    });
    window.observer.observe(d,{childList:true,subtree:true,characterData:true,attributes:true});
  });
  assert.equal(await page.getByRole("switch").count(),3);
  assert.equal(await rows.count(),1);
  assert.equal(await panel.locator("details").count(),0);
  for (const [n, expected] of [[2,/37 MB/],[4,/60 MB/],[5,ready]]) {
    if(n===4) {
      await page.waitForFunction(()=>window.poll===3);
      await page.waitForTimeout(500);
      assert.match(await rows.textContent(),/37 MB/);
    }
    await page.waitForFunction(n=>window.poll===n,n);
    if(n===5) {
      await page.waitForFunction(()=>window.catalog);
      const retry=await page.evaluate(()=>window.recoveredAt-window.errorAt);
      assert.ok(retry>=2450 && retry<3500);
    }
    assert.ok(await page.evaluate(()=>window.row.isConnected &&
      window.row.getBoundingClientRect().top===window.position &&
      document.querySelector("main").scrollTop===window.before));
    await page.evaluate(()=>window.release());
    await panel.getByText(expected).waitFor();
  }
  assert.equal(await rows.count(),0);
  await shot("ready");
  await panel.getByRole("button", { name: /已授权录音设备|Authorized recording devices/ }).click();
  const resume = panel.getByRole("button",{name:/恢复接收|Resume intake/});
  await resume.click();
  await resume.waitFor({state:"hidden"});
  assert.equal(await panel.getByRole("button",{name:/暂停接收|Pause intake/}).count(),0);
  await page.waitForTimeout(3000);
  assert.equal(await page.evaluate(()=>window.poll),5);
  assert.equal(await page.evaluate(()=>window.retry),undefined);
  await page.locator(".speech-settings h2 button").first().click();
  await page.waitForFunction(()=>window.poll===6);
  await page.evaluate(()=>window.release());
  await panel.getByRole("button",{name:/重试准备模型|Retry model setup/}).waitFor();
  await shot("failed");
  await panel.getByRole("button",{name:/重试准备模型|Retry model setup/}).click();
  await page.waitForFunction(()=>window.retry && window.poll===7);
  await page.evaluate(()=>window.release());
  await panel.getByText(ready).waitFor();
  for (const n of [8,9]) {
    await page.locator(".speech-settings h2 button").first().click();
    await page.waitForFunction(n=>window.poll===n,n);
    await page.waitForTimeout(300);
    assert.equal(await rows.count(),0);
    await page.evaluate(()=>window.release());
    await panel.getByText(n===8 ? /远端模型已就绪|Remote model ready/ : /说话人区分待处理|speakers pending/).waitFor();
    assert.doesNotMatch(await status.textContent(),ready);
    if(n===8) await shot("remote");
  }
  assert.deepEqual(await page.evaluate(()=>{window.observer.disconnect(); return window.glitches}),[]);
  await page.locator(".speech-settings h2 button").first().click();
  await page.waitForFunction(()=>window.poll===11);
  await page.waitForTimeout(2800);
  assert.equal(await page.evaluate(()=>window.poll),11);
  assert.doesNotMatch(await panel.textContent(),/90 MB|模型已就绪|model ready/);
  await page.evaluate(()=>window.hub(2));
  await panel.getByText(/90 MB/).waitFor();
  await page.evaluate(()=>window.hub(3));
  await page.waitForFunction(()=>window.poll===13);
  await page.waitForTimeout(2800);
  assert.equal(await page.evaluate(()=>window.poll),13);
  assert.doesNotMatch(await panel.textContent(),/90 MB|已就绪|Ready/);
  await page.evaluate(()=>window.release());
  await panel.getByText(/90 MB/).waitFor();
  await page.evaluate(()=>window.hub(null));
  await page.waitForTimeout(2800);
  assert.equal(await page.evaluate(()=>window.poll),13);
  assert.equal(await panel.count(),0);
} finally {
  await browser.close();
}
