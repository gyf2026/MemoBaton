// Isolated component test. No listener, backend, device, real clipboard or network.
const assert = require("node:assert/strict");
const { chromium } = require("playwright-core");
const { build } = require("esbuild");
const fs = require("node:fs");

async function main() {
  const { outputFiles } = await build({
    stdin: { loader: "tsx", resolveDir: process.cwd(), contents: `
      import { createRoot } from 'react-dom/client';
      import { useState } from 'react';
      import '../shared/ui/base.css';
      import { Agents } from '../shared/ui/Access';
      const issuer = 'https://hub.example.org';
      const client_id = 'client-test';
      const local = 'http://127.0.0.1:1234';
      const options = window.options = {
        clients: ['codex','skill_http'].map(id => ({id, transports:['http'], default_transport:'http'})),
        mcp_http: true, skill_http: true, oauth: true, oauth_issuers: [local,issuer],
      };
      const tokens = window.tokens = ['owner','admin','memory:read','memory:write'].map((scope, id) =>
        ({id, client:'mcp', name: 'Agent ' + id, scopes: [scope], revoked_at: id === 3 ? 'past' : null}));
      const oauth_labels = {};
      for (const id of [4,5]) {
        tokens.push({id,name:"oauth-"+id,display_name:"Alias",client:"oauth",scopes:["memory:read"],revoked_at:null});
        oauth_labels[id] = {client_name:"Same",callback_host:"client.example.org"};
      }
      for (const scope of ["transcript:read","transcript:write","transcript:future","recording:upload","all_projects","device:management"]) {
        tokens.push({id:tokens.length,client:"mcp",name:scope,scopes:["memory:read",scope],revoked_at:null});
      }
      const writes = window.writes = [];
      const client = {
        getConnectionOptions: async () => options,
        getAgentActivity: async () => ({agents:[]}),
        listTokens: async () => ({tokens:structuredClone(tokens),oauth_labels}),
        listProjects: async () => ({items:[]}),
        getAgentPolicy: async () => null,
        getProfile: async () => ({synthesized:null, facts:[]}),
        deleteOAuthClient: async id => { writes.push(id); return {ok:true, revoked:true}; },
        revokeToken: async name => { writes.push(name); return {ok:true}; },
        invalidateTargetCache: () => {},
        listOAuthClients: async () => ({manual_registrations:"persistent", clients:[
          {client_id:"manual-client", issuer, token_id:2, redirect_uri:issuer+"/cb"},
          {client_id:"dynamic-client", issuer, token_id:4, redirect_uri:issuer+"/cb"},
        ]}),
        registerOAuthClient: async input => {
          writes.push(input);
          return {client_id, ...input, approval_secret:window.mobile && !input.client_id ? undefined : 'manual-key', expires_in:600};
        },
        createToken: async () => writes.push('unexpected issuance'),
      };
      const addresses = [issuer+'/mcp',issuer+'/prefix/mcp'];
      const s = {
        mobile: window.mobile, target:{id:"test",mode:window.mobile?"remote":"local"}, viewId:1, client, addresses, probes:new Map(), tailscale:{}, label:'Hub',
        network: async () => ({external_access:true,advertised_urls:addresses}),
      };
      function Fixture(){
        const [visiting,visit] = useState(false);
        return <Agents s={s} manage={window.manage} onClose={()=>{}} network={()=>visit(true)}
          networkBack={visiting ? ()=>visit(false) : undefined}
          networkPanel={done=><><button onClick={()=>visit(false)}>Cancel visit</button>
            <button onClick={()=>done({method:'custom',url:addresses[0]})}>Confirm visit</button></>} />;
      }
      createRoot(document.getElementById('app')).render(<Fixture />);
    ` },
    jsx: "automatic", bundle: true, write: false, outfile: "test.js",
    define: { "process.env.NODE_ENV": '"production"' },
    nodePaths: [require("node:path").resolve("node_modules")],
    alias: { "@memobaton/shared": require("node:path").resolve("../shared/src/index.ts") },
  });
  const browser = await chromium.launch({ executablePath:process.env.CHROME_BIN, args:["--disable-background-networking"] });
  try {
    for (const mobile of [true,false]) for (const lang of ["zh","en"]) {
      const page = await browser.newPage({ viewport: {width:mobile ? 320 : 990,height:640} });
      page.setDefaultTimeout(2500);
      page.on("pageerror", e=>console.error(e.message));
      await page.route("**/*", route=>route.abort());
      await page.setContent('<html lang="'+lang+'"><body><div id="app"></div></body></html>');
      await page.evaluate(m => {
        window.mobile = m;
        Object.defineProperty(navigator,"clipboard",{ value:{writeText: async text => window.copied=text} });
      },mobile);
      await page.addStyleTag({ content: outputFiles.find(f=>f.path.endsWith(".css")).text });
      if (mobile) for (const name of ["mobile","index"])
        await page.addStyleTag({ content:fs.readFileSync("../mobile/src/"+name+".css","utf8").replace(/^@import.*$/gm,"") });
      await page.addScriptTag({ content: outputFiles.find(f=>f.path.endsWith(".js")).text });
      const dialog = page.locator("dialog[open]");
      const tabs = dialog.locator(".filters button");
      const row = dialog.locator(".oauthRow");
      const panel = dialog.locator(".oauthSetup");
      const manual = panel.locator("button[aria-expanded]");
      const grants = panel.locator("select");
      const checkWidth = async () => assert(await dialog.evaluate(el=>el.scrollWidth<=el.clientWidth+1));
      const writes = ()=>page.evaluate(()=>window.writes);
      await tabs.first().waitFor();
      assert.equal(await tabs.count(),mobile ? 2 : 3);
      if (mobile) assert.equal(await dialog.locator(".pick").count(),3);
      else {
        await row.click();
        await panel.locator('input[type=url]').waitFor();
        assert.equal(await manual.count(),0);
        await tabs.last().click();
      }
      await checkWidth();
      const addresses = dialog.locator(".pickerControls select");
      await addresses.selectOption({ index:1 });
      await row.click();
      assert.equal(await panel.locator("input").count(),0);
      await panel.locator("button").click();
      await page.getByText("Cancel visit").click();
      await row.waitFor();
      assert.equal(await grants.count(),0);
      await panel.locator("button").click();
      await page.getByText("Confirm visit").click();
      await manual.waitFor();
      await panel.locator(".split button").first().click();
      assert.equal(await page.evaluate(()=>window.copied),"https://hub.example.org/mcp");
      assert.equal(await panel.locator("input,select").count(),0);
      assert.deepEqual(await writes(),[]);
      await manual.click();
      await panel.getByText("manual-client").waitFor();
      assert.equal(await panel.getByText("dynamic-client").count(),0);
      assert.deepEqual(await grants.locator("option").allTextContents().then(a=>a.slice(1)),["Agent 2 (#2)", "transcript:read (#6)"]);
      const secret = panel.locator(".secret-box");
      const callback = panel.locator("input[type=url]");
      await callback.fill("http://client.example.org/callback");
      await grants.selectOption("2");
      assert(await panel.locator(".primary").isDisabled());
      await callback.fill("https://client.example.org/callback");
      await page.evaluate(()=>window.tokens[2].revoked_at="now");
      await panel.locator(".primary").click();
      assert.deepEqual(await writes(),[]);
      await page.evaluate(()=>window.tokens[2].revoked_at=null);
      await panel.locator(".primary").click();
      await secret.waitFor();
      assert(!(await dialog.textContent()).includes("manual-key"));
      if (mobile) {
        assert.equal(await secret.locator(".row button").count(),0);
        assert.equal(await secret.locator("button").count(),2);
        assert.doesNotMatch(await secret.innerText(),/审批密钥|approval key/i);
      } else {
        await secret.locator(".row button").first().click();
        assert((await secret.textContent()).includes("manual-key"));
        await secret.locator(".row button").nth(1).click();
        assert.equal(await page.evaluate(()=>window.copied),"manual-key");
      }
      await checkWidth();
      assert.deepEqual((await writes())[0],{issuer:"https://hub.example.org",token_id:2,redirect_uri:"https://client.example.org/callback"});
      await secret.locator("button").last().click();
      await panel.getByRole("button",{name:/无 Web 时重发一次码|New code without Web/}).click();
      await secret.getByText("manual-client").waitFor();
      assert(!(await secret.innerText()).includes("manual-key"));
      assert.deepEqual((await writes())[1],{client_id:"manual-client",issuer:"https://hub.example.org",token_id:2,redirect_uri:"https://hub.example.org/cb"});
      await tabs.nth(1).click();
      assert.equal(await secret.count(),0);
      await page.keyboard.press("Escape");
      assert.equal(await dialog.count(),0);
      assert.equal((await writes()).length,2);
      await page.close();
      console.log(mobile?"mobile":"desktop",lang,"passed");
    }
    for (const mobile of [true, false]) {
      const page = await browser.newPage({viewport:{width: mobile ? 320 : 990, height:640}});
      page.setDefaultTimeout(3000);
      await page.route("**/*", route=>route.abort());
      await page.setContent('<html lang="en"><div id="app"></div></html>');
      await page.evaluate(m=>{window.mobile = m;window.manage = true;},mobile);
      await page.addScriptTag({ content:outputFiles.find(f=>f.path.endsWith(".js")).text });
      const same = page.locator(".agentDetails").filter({hasText:"Same"});
      await same.first().waitFor();
      assert.equal(await same.count(),2);
      const selected = same.filter({hasText:"OAuth #4"});
      assert.match(await selected.innerText(),/Alias.*OAuth #4/);
      await selected.locator("summary").click();
      assert.match(await selected.innerText(),/dynamic-client/);
      let prompt;
      page.once("dialog",async d=>{prompt=d.message();await d.accept();});
      await selected.getByRole("button",{name:"Revoke access"}).click();
      assert.match(prompt,/Alias.*OAuth #4[\s\S]*client.example.org[\s\S]*Same/);
      assert.deepEqual(await page.evaluate(()=>window.writes),["dynamic-client"]);
      await page.close();
      console.log(mobile?"mobile":"desktop","same-name revocation passed");
    }
    await checkConsent(browser);
  } finally { await browser.close(); }
}
main().catch(e=>{console.error(e);process.exitCode=1;});

async function checkConsent(browser) {
  const { outputFiles } = await build({
    entryPoints:["src/main.tsx"], jsx:"automatic", bundle:true, write:false, outfile:"app.js",
    define: { "process.env.NODE_ENV": '"production"', __PORTS__:"[]", __WEB_VERSION__:'"test"', __WEB_BUILD__:'"dev"' },
    nodePaths: [require("node:path").resolve("node_modules")],
    alias: { "@memobaton/shared": require("node:path").resolve("../shared/src/index.ts") },
  });
  const defaults = ["project:read","project:write","commitments:read","commitments:write"];
  const unsafe = ["device:management","all_projects","recording:upload","audio:upload","transcript:write","transcript:future"];
  for (const scenario of [...unsafe,"new","transcript","saved","manual","loopback","mismatch","expired","wrong-return"]) {
    const linked = unsafe.includes(scenario) || scenario === "manual" || scenario === "loopback";
    const issuer = scenario === "loopback" ? "http://127.0.0.1:3000" : "https://hub.example.org";
    const callback = linked ? "http://127.0.0.1:4567/cb" : "https://client.example.org/callback";
    const page = await browser.newPage({locale:scenario === "saved" ? "en-US" : "zh-CN", viewport:{width:320,height:660}});
    page.setDefaultTimeout(3000);
    page.on("pageerror", e=>console.error(e.message));
    const saved = scenario !== "new";
    if (saved) await page.addInitScript(() => {
      localStorage.setItem("memobaton:targets:v1", JSON.stringify([{id:"other",label:"Other",url:"https://other.example.org"}]));
      localStorage.setItem("memobaton-admin-token:https://other.example.org","unrelated");
      localStorage.setItem("memobaton-admin-token:"+location.origin,"fixture");
    });
    const writes = [], unexpected = [];
    const action = saved && !linked && scenario !== "transcript" ? "deny" : "approve";
    const result = callback + (action === "deny" ? "?error=access_denied&state=a%2Bb" : "?code=mock&state=a%2Bb");
    await page.route("**/*", async route => {
      const req = route.request(), url = new URL(req.url());
      const json = body=>route.fulfill({json:body});
      if (req.url() === result) return route.fulfill({body:"returned"});
      if (url.origin !== issuer) { unexpected.push(req.url()); return route.abort(); }
      if (url.pathname === "/oauth-consent")
        return route.fulfill({ contentType:"text/html",body:'<html lang="zh-CN"><head><meta name="referrer" content="no-referrer"></head><body><div id="root"></div></body></html>' });
      if (url.pathname === "/logo.png") return route.abort();
      if (url.pathname === "/api/instance") return json({instance_id:"hub"});
      if (req.headers().authorization !== "Bearer fixture") unexpected.push("wrong credential");
      if (url.pathname === "/api/core/status") return json({instance_id:"hub"});
      if (url.pathname === "/api/context/get_my_permissions")
        return json({source:"owner",scopes:["owner"],allowed_tools:[]});
      if (url.pathname === "/api/admin/oauth/consent/fixture-handle") {
        if (req.method() === "GET") return json({
          client_id:"mock",client_name:"unverified",redirect_uri:callback,
          issuer:scenario === "mismatch" ? "https://other.example.org" : issuer,
          expires_in:scenario === "expired" ? 0 : 120,
          allowed_sources:scenario === "transcript" ? ["desk"] : null,
          linked_grant:linked ? {token_id:27,allowed_sources:["only-source"]} : undefined,
          scopes:unsafe.includes(scenario) ? ["memory:read",scenario] : linked ? ["memory:read","transcript:read"] : defaults,
        });
        writes.push([req.method(),req.headers()["x-memobaton-admin"],req.postDataJSON()]);
        return json({redirect_uri:scenario === "wrong-return" ? "https://other.example.org/callback" : result});
      }
      unexpected.push(url.pathname);
      return route.abort();
    });
    await page.goto(issuer+"/oauth-consent#fixture-handle");
    await page.addStyleTag({ content:outputFiles.find(f=>f.path.endsWith(".css")).text });
    await page.addScriptTag({ content:outputFiles.find(f=>f.path.endsWith(".js")).text });
    assert.equal(page.url(),issuer+"/oauth-consent");
    if (!saved) {
      await page.locator("input[name=token]").fill("fixture");
      assert.equal(await page.locator("select").count(),0);
      await page.getByRole("button",{name:"连接",exact:true}).click();
    }
    if (unsafe.includes(scenario) || scenario === "mismatch" || scenario === "expired") {
      await page.getByText(/授权请求已失效/).waitFor();
      assert.equal(await page.locator("button").count(),0);
    } else {
      await page.getByText(new URL(callback).host,{exact:true}).waitFor();
      assert.equal(await page.locator("input:not([type=checkbox])").count(),0);
      assert.equal(await page.locator("button").count(),2);
      if (linked) {
        assert.match(await page.locator("body").innerText(),/#27[\s\S]*memory:read[\s\S]*transcript:read[\s\S]*only-source/);
        assert.doesNotMatch(await page.locator("body").innerText(),/上报与查询/);
      } else {
        const rows = page.locator(".perm-matrix-row");
        assert.equal(await rows.count(),4);
        for (let i=0;i<4;i++) assert.equal(await rows.nth(i).locator("input:checked").count(),i<2 ? 2 : 0);
        assert.equal(await page.locator(".perm-matrix-extras input:checked").count(),0);
        const transcript = page.getByRole("checkbox", {name:/transcript:read/});
        assert(!(await transcript.isChecked()));
        if (scenario === "transcript") {
          await page.getByText(/来源.*desk/).waitFor();
          await transcript.check();
        }
      }
      assert(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1));
      if (!saved) assert.equal(await page.evaluate(()=>localStorage.getItem("memobaton-admin-token:"+location.origin)),null);
      assert.deepEqual(writes,[]);
      await page.getByRole("button",{name:scenario === "saved" ? "Deny" : action === "deny"?"拒绝":"允许"}).click();
      if (scenario === "wrong-return") await page.getByRole("alert").waitFor();
      else await page.waitForURL(result);
      const scopes = scenario === "transcript" ? [...defaults, "transcript:read"] : defaults;
      assert.deepEqual(writes,[["POST","1",!linked && action === "approve" ? {action,scopes} : {action}]]);
    }
    assert.deepEqual(unexpected,[]);
    await page.close();
    console.log("consent",scenario,"passed");
  }
}
