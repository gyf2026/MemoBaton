// Run after building mobile and web. No native calls, microphones or external connections.
const { chromium } = require("../../web/node_modules/playwright-core");
const assert = require("node:assert/strict");
const { join } = require("node:path");
const { mkdirSync } = require("node:fs");
const out = process.env.SHOTS;
if (out) mkdirSync(out, { recursive: true });
const wav = Buffer.alloc(128044);
wav.write("RIFF"); wav.writeUInt32LE(wav.length - 8, 4); wav.write("WAVEfmt ", 8);
wav.writeUInt32LE(16, 16); wav.writeUInt16LE(1, 20); wav.writeUInt16LE(1, 22);
wav.writeUInt32LE(16000, 24); wav.writeUInt32LE(32000, 28);
wav.writeUInt16LE(2, 32); wav.writeUInt16LE(16, 34);
wav.write("data", 36); wav.writeUInt32LE(wav.length - 44, 40);
for (let i = 44; i < wav.length; i += 2) wav.writeInt16LE(Math.round(2000 * Math.sin(i / 11)), i);

async function check(browser, mode, locale, kind) {
  const local = mode === "local", desktop = mode === "desktop", limited = kind === "limited";
  const zh = locale === "zh-CN";
  const page = await browser.newPage({ locale, viewport: desktop ? {width:1200,height:840} : {width:kind==="self"?320:390,height:844} });
  page.setDefaultTimeout(3500);
  const errors = [], paths = [], writes = [];
  page.on("pageerror", e => errors.push(e.message));
  const shot = async name => {
    if (out) await page.screenshot({ path: join(out, [locale, mode, kind, name].join("-") + ".png") });
  };
  const scopes = limited ? ["transcript:write"] : local || desktop ? ["owner"] : ["admin","device:management","transcript:write"];
  const instance = "fixture-" + mode;
  const profiles = kind === "existing" ? [{id:"existing", label:"Alex"}] : kind==="self" ? [{id:"me",label:"我"}] : kind==="missing" ? [{id:"other",label:"Other"}] : [];
  const mine = { id:"pvp_mine", source:"fixture", device_kind:"mobile", status:"pending", duration_ms:4000, created_at:"2026-01-01T00:00:00Z" };
  const pending = "/api/admin/voiceprint/pending";
  let paused = true, fail = true;
  await page.route("**/*", route => {
    const request = route.request(), { pathname, searchParams } = new URL(request.url());
    if (!pathname.startsWith("/api/"))
      return route.fulfill({path: join(__dirname,desktop ? "../../web/dist" : "../dist",pathname === "/" ? "index.html" : pathname)});
    paths.push(pathname);
    if(pathname==="/api/admin/voiceprint/history") {
      assert.equal(request.postDataJSON().confirm,true);
      return route.fulfill({json:{matched:2,next:null}});
    }
    if (pathname === "/api/recordings/status" && paused)
      return route.fulfill({status:503,json:{code:"recording_paused"}});
    if (pathname === pending + "/pvp_mine/audio")
      return route.fulfill({body:wav, contentType:"audio/wav"});
    if (pathname === pending + "/pvp_mine") {
      writes.push(request.postDataJSON());
      if (fail) {
        fail = false;
        return route.fulfill({status:424,json:{code:"missing_dependency"}});
      }
      mine.status = "confirmed";
      mine.resolved_label = writes.at(-1).speaker_label;
      return route.fulfill({json:{...mine,duplicate_clip:kind==="self"}});
    }
    if (kind === "unknown" && pathname.endsWith("/profiles")) return route.fulfill({status:503,json:{}});
    const json = {
      "/api/instance": {instance_id:instance},
      "/api/auth/console-launch": {token:"fixture"},
      "/api/core/status": {instance_id:instance},
      "/api/status": {instance_id:instance,counts:{audio:7,segments:7}},
      "/api/context/get_my_permissions": {source:"fixture",scopes,allowed_tools:["list_todos","list_project_history","list_agent_conversations","get_transcripts"]},
      "/api/recordings/status": {ready:true},
      "/api/recordings/voice-sample": {sample_text:zh?"清晨的风吹过街角。":"A breeze swept around the corner."},
      "/api/recordings/voice-sample/profiles": {profiles,available:true},
      "/api/admin/voiceprint": {profiles,available:true,history_available:true},
      [pending]: {items:[{...mine,id:"pvp_other"},...(kind === "missing" ? [] : [mine])]},
    }[pathname] || { items:[], tokens:[], components:{}, jobs:[], people_scope:{watchlist:true} };
    if (pathname === pending && searchParams.get("sample_id") !== mine.id) errors.push("Unbound queue");
    return route.fulfill({json});
  });
  if (!desktop) await page.addInitScript(({local, mode, instance, locale}) => {
    const target = {id:local?"local-rust":"phone", instanceId:instance,mode,runtime:local?"rust":"remote",
      baseUrl:local?"http://127.0.0.1:8766":"https://hub.test",label:"Test"};
    const state = {active_target_id:target.id,recording_state:"idle", recording_clips:2,
      local_host_running:local, local_host_runtime:"rust", local_auth_ready:local,
      rust_server_available:true,local_runtime:"rust",instance_id:instance};
    let sample = "idle", attempts = 0;
    window.memobatonAndroid = {
      getSystemLanguage:()=>locale, getTargetToken:()=>"fixture", getState:()=>JSON.stringify(state),
      loadTargetsConfig:()=>JSON.stringify({activeTargetId:target.id,targets:[target]}),
      checkMicPermission:()=>"granted", requestMicPermission:()=>"granted",
      startRecording:()=>{state.recording_state="recording";},
      stopRecording:()=>{state.recording_state="idle";},
      voiceSample(action,id,hub) {
        if (id !== target.id || hub !== instance) throw Error("Wrong target");
        if (action==="start") sample="recording";
        if (action==="stop") sample="ready";
        if (action==="discard") sample="idle";
        if (action==="upload" && ++attempts > 1) sample="submitted";
        return JSON.stringify({state:sample,elapsed_ms:sample==="idle"?0:4000,
          error:attempts===1?"Simulated timeout":"",pending_id:sample==="submitted"?"pvp_mine":undefined});
      },
      async proxyRequestAsync(id,payload) {
        const {url,method,headers,body}=JSON.parse(payload);
        if (!url.startsWith(target.baseUrl+"/")) throw Error("Wrong origin");
        const urlObj = new URL(url);
        const res = await fetch(location.origin + urlObj.pathname + urlObj.search,{method,headers,body});
        const binary = url.endsWith("/audio");
        const result = JSON.stringify({status:res.status,headers:Object.fromEntries(res.headers),bodyBase64:binary,
          body:binary?btoa(Array.from(new Uint8Array(await res.arrayBuffer()),x=>String.fromCharCode(x)).join("")):await res.text()});
        dispatchEvent(new CustomEvent("memobaton:proxy",{detail:{id,result}}));
      },
    };
  }, {local,mode,instance,locale});
  try {
    await page.goto("http://127.0.0.1/" + (desktop ? "#launch=fixture&sample=pvp_mine&instance="+(kind==="wrong"?"different":instance) : ""));
    if (kind==="wrong") {
      await page.getByText("请用原中心所有者身份核对待确认声纹。").waitFor();
      assert(!paths.some(p=>p.startsWith(pending)));
      return;
    }
    if (!desktop) {
      if (!limited) {
        await page.locator(".phoneNav [data-a=audio]").click();
        await page.locator(".captureRow button").first().click();
      }
      const enroll=page.locator(".enrollButton");
      await enroll.waitFor();
      assert.doesNotMatch(await page.locator(".capture").innerText(), /本机保存|本机累计|中心已收到|Hub received|Submitted from/);
      if (kind==="new") {
        await page.locator(".enrollHint").waitFor();
        await shot("tip");
        await page.locator(".enrollHint button").click();
        await page.locator(".capture").locator("..").locator(":scope > .flex .square").click();
        await page.locator(".captureRow button").first().click();
        await enroll.waitFor();
      }
      assert.equal(await page.locator(".enrollHint").count(),0);
      if (kind==="unknown") {
        await page.locator(".startRec").click();
        await page.locator(".endRec").waitFor();
        assert.equal(await page.locator(".enrollHint").count(),0);
        return;
      }
      await shot("recorder");
      await enroll.click();
      if (limited) {
        await page.getByText(/中心已暂停接收|Intake paused/).waitFor();
        await shot("paused");
        paused=false;
        await page.getByRole("button",{name:zh?"重试":"Retry"}).click();
      }
      const click = (name)=>page.getByRole("button",{name,exact:true}).click();
      await click(zh?"开始朗读":"Start reading");
      await click(zh?"结束朗读":"Finish reading");
      const submit=()=>click(zh?"提交至中心":"Submit to hub");
      await submit();
      await page.getByText("Simulated timeout").waitFor();
      await submit();
      if (limited) {
        await page.getByText(/等待中心确认|submitted for hub review/).waitFor();
        assert(!paths.some(p=>p.startsWith("/api/admin/") || p.endsWith("/profiles")));
        return;
      }
    }
    if (kind==="missing") {
      await page.getByText(/未找到本次|no longer pending/).waitFor();
      assert.equal(await page.locator("audio").count(),0);
      return;
    }
    const form=page.locator(".pending-list form");
    await form.waitFor();
    if (kind==="existing") {
      await form.locator("[name=ownerName]").fill("Alex");
      await form.locator("[name=approved]").check();
      assert(await form.locator("button.primary").isDisabled());
      await form.locator("select").selectOption("existing");
      assert(!await form.locator("[name=approved]").isChecked());
    }
    else if(local || desktop) {
      await form.getByRole("button",{name:zh?"我":"Me",exact:true}).click();
      if(kind==="self") assert.equal(await form.locator("select").inputValue(),"me");
      else assert.equal(await form.locator("[name=ownerName]").inputValue(),"我");
      assert(await form.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
    }
    else await form.locator("[name=ownerName]").fill(zh?"小林":"Sam");
    await form.locator("[name=approved]").check();
    await shot("confirm");
    await form.locator("button.primary").click();
    await page.getByText(/声纹模型尚未就绪|Voiceprint model not ready/).waitFor();
    await shot("retry");
    const history=()=>paths.filter(p=>p.endsWith("/voiceprint/history")).length;
    assert.equal(history(),0);
    if (kind==="existing") {
      await form.getByText("Review later").click();
      await page.getByText("Review last voiceprint").click();
      await form.locator("select").selectOption("existing");
      await form.locator("[name=approved]").check();
    }
    await form.locator("button.primary").click();
    if(kind==="self") {
      await page.getByText(/Clip already in this profile/).waitFor();
      assert.equal(writes[1].append_profile_id,"me");
      assert.equal(await page.locator(".voice-history").count(),0);
      assert.equal(history(),0);
      await shot("duplicate");
      return;
    }
    await page.getByText(/已登记声纹 · |Voiceprint saved · /).waitFor();
    await shot("saved");
    assert.equal(history(),0);
    if(local || desktop) {
      assert.equal(writes[1].speaker_label,"我");
      if(desktop) {
        await page.getByText("跳过",{exact:true}).click();
        assert.equal(history(),0);
      } else {
        await page.getByText(zh?"重新识别":"Identify speakers",{exact:true}).click();
        await page.getByText(/已匹配 2|Matched 2/).waitFor();
        assert.equal(history(),1);
        await shot("history");
      }
    } else assert.equal(await page.locator(".voice-history").count(),0);
    assert.equal(writes.length,2);
    assert.equal(writes[1].action,kind==="existing"||kind==="self"?"append":"confirm");
    if(kind==="existing") assert.equal(writes[1].append_profile_id,"existing");
    assert(!paths.some(p=>p.includes("pvp_other")));
    assert(paths.filter(p=>p===pending).length>=2);
  } catch(e) {
    console.error(mode,kind,errors,paths.slice(-12),await page.locator("body").innerText());
    throw e;
  } finally { await page.close(); }
  assert.deepEqual(errors,[]);
}
(async()=>{
  const browser=await chromium.launch({args:["--disable-background-networking"]});
  try {
    for (const args of [["local","zh-CN","new"],["local","en","self"],["remote","en","existing"],["remote","en","new"],["remote","zh-CN","limited"],["remote","en","missing"],["remote","en","unknown"],["desktop","zh-CN","new"],["desktop","zh-CN","wrong"]]) {
      await check(browser,...args);
      console.log("Passed",...args);
    }
  } finally { await browser.close(); }
})().catch(e=>{ console.error(e);process.exitCode=1; });
