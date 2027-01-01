// Only Android device state is simulated. The browser never receives Core credentials.
(() => {
  localStorage.setItem("memobaton.mobile.backgroundGuide", "1");
  const instance_id = "INSTANCE";
  const target = { id: "local", instanceId: instance_id, mode: "local", baseUrl: location.origin, label: "本机演示", runtime: "rust" };
  const network = { instance_id, available: true, lan_urls: ["http://192.168.254.254:8766"],
    lan_state: "running", lan_enabled: true, tailscale_mode: "off", tailscale_state: "off" };
  window.memobatonAndroid = {
    getSystemLanguage: () => "zh-CN",
    getNetworkState: () => JSON.stringify(network),
    setNetwork: action => JSON.stringify(action === "refresh" ? network : { ...network, error: "预览中禁止更改网络" }),
    getState: () => JSON.stringify({ mode: "local", loopback_url: location.origin, local_host_running: true,
      local_auth_ready: true, recording_state: "idle", recording_queue_count: 0, recording_queue_current: 0 }),
    loadTargetsConfig: () => JSON.stringify({ activeTargetId: target.id, targets: [target] }),
    getTargetToken: () => "demo-only",
    pendingRecordings: () => "[]",
    voiceSample(action) {
      if (!["status", "discard"].includes(action)) throw Error("Preview only");
      return JSON.stringify({ state: "idle", elapsed_ms: 0 });
    },
    checkMicPermission: () => "denied",
    async proxyRequestAsync(id, payload) {
      let result;
      try {
        const { url, method, body } = JSON.parse(payload);
        const u = new URL(url);
        if (u.origin !== location.origin || !u.pathname.startsWith("/api/")) throw Error();
        const response = await fetch("/core", { method: "POST", headers: { "X-Review": "1", "Content-Type": "application/json" },
          body: JSON.stringify({ path: u.pathname + u.search, method, body }) });
        result = JSON.stringify({ status: response.status, headers: { "content-type": "application/json" }, body: await response.text() });
      } catch {
        result = JSON.stringify({ status: 0, error: "network_error" });
      }
      dispatchEvent(new CustomEvent("memobaton:proxy", { detail: { id, result } }));
    },
  };
  addEventListener("click", e => { if (e.target.closest("a[href]")) e.preventDefault(); }, true);
})();

// Extra inspection surface for fields that the mobile app does not render.
window.toggleCatalog = async () => {
  const old = document.querySelector("#reviewCatalog");
  if (old) return old.remove();
  if (document.querySelector("dialog[open]")) return alert("请先关闭手机弹窗");
  const panel = document.createElement("div");
  panel.id = "reviewCatalog";
  panel.style.cssText = "position:fixed;inset:0;z-index:2147483647;overflow:auto;background:#f3f6fa;padding:16px;color:#203752;font:14px/1.6 system-ui";
  document.body.append(panel);
  function add(parent, tag, text, style = "") {
    const el = document.createElement(tag);
    el.textContent = text;
    el.style.cssText = style;
    parent.append(el);
    return el;
  }
  add(panel,"button","返回手机","float:right;padding:6px").onclick = () => panel.remove();
  add(panel,"h2","配置目录 · 开发预览");
  add(panel,"p","来自临时 Core。保存后，已打开的手机设置页需重新进入。");
  async function api(path, method = "GET", value) {
    const r = await fetch("/core", { method: "POST", headers: { "X-Review": "1" },
      body: JSON.stringify({ path: path === "status" ? "/api/status" : "/api/admin/" + path, method, body: JSON.stringify(value) }) });
    if (!r.ok) throw Error();
    return r.json();
  }
  function group(title) {
    const section = add(panel,"details","","background:white;border-radius:12px;padding:12px;margin:10px 0;overflow-wrap:anywhere");
    add(section,"summary",title,"font-weight:600;cursor:pointer");
    return section;
  }
  function field(parent, title, value, save) {
    const row = add(parent,"div","","padding:9px 0;border-top:1px solid #eee");
    const label = add(row,"label",title,"display:block");
    const bool = typeof value === "boolean";
    if (!save) return add(row,"small",bool ? (value ? "是" : "否") : String(value ?? "—"));
    const input = add(label,"input","","margin:4px;width:auto;max-width:95%;border:1px solid #bccbdd");
    input.type = bool ? "checkbox" : typeof value === "number" ? "number" : "text";
    if (bool) input.checked = value;
    else input.value = value ?? "";
    const btn = add(row,"button","保存","padding:5px 12px;background:#214477;color:white;border-radius:8px");
    const output = add(row,"span","");
    btn.onclick = async () => {
      btn.disabled = true;
      try {
        const next = bool ? input.checked : input.type === "number" ? input.valueAsNumber : input.value;
        if (Number.isNaN(next)) throw Error();
        await save(next);
        output.textContent = " 已保存";
      } catch { output.textContent = " 未保存，请检查值或宿主限制"; }
      finally { btn.disabled = false; }
    };
  }
  try {
    const [s, g] = await Promise.all([api("settings"),api("guided-settings")]);
    const runtime = group("运行与接收 · 系统设置");
    const setting = key => value => api("settings","PUT",{ [key]:value });
    field(runtime,"低功耗",s.low_power,setting("low_power"));
    field(runtime,"整理稳定等待（秒）",s.organize_settle_secs);
    field(runtime,"暂停接收",s.listening.paused,setting("listening_paused"));
    field(runtime,"暂停原因",s.listening.reason,async reason => {
      const state = await api("settings");
      await api("settings","PUT",{ listening_paused:state.listening.paused,listening_paused_reason:reason });
    });
    const guided = group("智能整理、声音和人物偏好");
    for (const [key,label] of Object.entries({auto_organize:"自动整理",item_wait_minutes:"事项等待（分钟）",
      audio_retention_days:"音频保留（天）",todos:"人物 · 待办",voice_organize:"人物 · 语音",watchlist:"人物 · 值得留意"})) {
      field(guided,label,key in g ? g[key] : g.people_scope[key],async value => {
        const latest = await api("guided-settings");
        (key in latest ? latest : latest.people_scope)[key] = value;
        delete latest.voice_silence_secs;
        await api("guided-settings","PUT",latest);
      });
    }
    const plugins = group("全部插件 · 功能管理");
    for (const [id,c] of Object.entries(s.plugins.components)) {
      field(plugins,id + " · " + (c.effective_state || c.state),c.enabled,
        id === "tailscale_tunnel" ? null : value => api("plugins/" + id + (value ? "/enable" : "/disable"),"POST",{}));
    }
    for (const key of ["semantic","llm","access","host"]) {
      const section = group({ semantic:"语义检索",llm:"模型状态 · 接入点见智能整理设置",access:"访问权限 · 认证锁定",host:"宿主能力 · 只读" }[key]);
      for (const [name,val] of Object.entries(s[key])) {
        field(section,name,typeof val === "object" ? JSON.stringify(val) : val);
      }
    }
    const hub = group("记忆中心 · 修改名称");
    const status = await api("status");
    field(hub,"记忆中心名称（最多 64 字符）",status.hub_name ?? "",name => api("hub-name","POST",{ name }));
    add(hub,"p","更多 → 记忆中心 → 修改名称。目录改名后请保存批注再刷新手机。");
    add(panel,"p","以下为只读快照。展开查看临时中心配置，按路径进入手机表单。外发、授权、配对、下载、备份及网络变更均已隔离。");
    const groups = [
      ["模型接入点与整理队列","功能管理 → 智能整理设置 → 主用 / 备用、更多、整理队列",["llm","organize"]],
      ["整理规则与 MCP 引导","功能管理 → 智能整理设置 → 整理规则，或 Agent 管理 → MCP 引导",["rules"]],
      ["声音、声纹与重试","功能管理 → 声音设置 → 登记声纹、查看已登记的声纹、识别失败与重试、高级设置。语音整理 → 用本机录音 → 录入声纹",["voiceprint","voiceprint/pending","transcription/failures"]],
      ["Agent 策略、OAuth 与接入","功能管理 → Agent 管理 → 本机 / 非本地 / 云端个人助理、动态接入策略、OAuth 客户端",["agents/policy","oauth/clients","agents/activity","connections/options"]],
      ["网络与 Funnel","功能管理 → Agent 管理 → 云端个人助理 → 远程地址 → Tailscale Funnel · 去配置。也可从更多 → 网络管理查看其他公网 HTTPS、局域网。手机宿主为模拟，以下为 Core 状态。",["network/status"]],
      ["设备、凭据与配对","更多 → 已连接设备 → 登记新设备、管理入口、远程录音、后端同步、配对链接、录音设备令牌",["devices","tokens","pairing-links"]],
      ["多后端同步","更多 → 已连接设备 → 添加同步对端",["sync/peers"]],
      ["健康、审计与备份","更多 → 系统设置 → 运行状态、管理审计日志、存储与备份",["health","audit","backups"]],
      ["资源包与模型版本","更多 → 系统设置 → 功能与模型资源包 → 校验清单 / 导入模型资源包",["resources","resources/catalog","resources/jobs"]],
    ];
    for (const [title,route,paths] of groups) {
      const section = group(title);
      add(section,"p",route);
      section.ontoggle = async () => {
        if (!section.open || section.dataset.loaded) return;
        section.dataset.loaded = "1";
        for (const path of paths) {
          const block = add(section,"details","","margin:8px 0");
          add(block,"summary",path,"cursor:pointer");
          try {
            const data = await api(path);
            add(block,"pre",JSON.stringify(data,null,2),"white-space:pre-wrap;overflow-wrap:anywhere;font-size:12px");
          } catch { add(block,"p","读取失败，请关闭目录后重试。"); }
        }
      };
    }
  } catch { add(panel,"p","读取失败，请关闭后重试。"); }
};
