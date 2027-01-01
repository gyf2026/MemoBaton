import { ui } from "../../shared/src/ui.ts";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { backendAddressKind } from "@memobaton/shared";
import { Plugins } from "./Settings";
import { Icon } from "./Visual";
import { LAN_WARNING, advertised, endpoint } from "./domain";
import type { Session } from "./session";
import { useAction, useRead } from "./hooks";
import { AccessDialog } from "./AccessControls";

export type AgentHint = (text: string) => ReactNode;
export type NetworkResult = { method: "custom" | "funnel" | "serve" | "lan"; url: string };
export async function appendAddress(s: Session, existing: string[], raw: string) {
  const [url] = advertised([raw]);
  if (!url) return false;
  const urls = advertised(existing).includes(url) ? existing : [...existing, raw];
  const saved = await s.client.saveAdvertisedUrls(urls);
  return saved.ok && advertised(saved.advertised_urls).includes(url);
}

// A saved list alone cannot establish that this hub is offering the requested endpoint.
export async function confirmedNetwork(s: Session, result: NetworkResult, cloud = false) {
  const { url, method } = result;
  const core = await s.network();
  if (!core.external_access || !advertised(core.advertised_urls || []).includes(url) ||
      !s.addresses.includes(url) || s.probes.get(url) === ui("实例不匹配", "Hub mismatch")) return false;
  if (cloud && !publicCandidate(url, s)) return false;
  if (method === "serve") return url === s.tailscale?.privateAddress;
  if (method === "lan") return backendAddressKind(url) === "lan-http";
  if (!publicCandidate(url, s)) return false;
  if (method !== "funnel") return true;
  if (s.tailscale) return s.tailscale.funnelAddress === url;
  const { tailscale } = await s.client.getNetworkStatus();
  return tailscale.logged_in && tailscale.funnel_enabled && advertised(tailscale.funnel_urls).includes(url);
}

export type NetworkDone = (result?: NetworkResult) => void;
export type NetworkSetup = "lan" | "private" | "https" | "funnel" | "network";
export function Network({
  hint,
  setup,
  s,
  addresses,
  onConfigured,
}: {
  s: Session;
  hint?: AgentHint;
  setup?: NetworkSetup;
  addresses?: ReactNode;
  onConfigured?: NetworkDone;
}) {
  const { data, error, reload } = useRead(async (signal) => {
    const [core, status] = await Promise.all([s.network(signal), s.client.getNetworkStatus(signal)]);
    return { core, status };
  });
  const action = useAction();
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const [urls, editUrls] = useState<string>();
  const [consent, setConsent] = useState(false);
  const [checking, setChecking] = useState("");
  const [pending, setPending] = useState<NetworkResult>();
  const retry = useRef<HTMLButtonElement>(null);
  const lanRow = useRef<HTMLElement>(null);
  const publicRow = useRef<HTMLElement>(null);
  const funnelRef = useRef<HTMLDivElement>(null);
  const privateRow = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!data) return;
    if (retry.current) retry.current.scrollIntoView({ block: "center" });
    else if (setup === "lan" && !addresses) lanRow.current?.scrollIntoView({ block: "start" });
    else if (setup === "funnel") funnelRef.current?.scrollIntoView({ block: "start" });
    else if (setup === "private") privateRow.current?.scrollIntoView({ block: "start" });
    else if (setup === "https") publicRow.current?.scrollIntoView({ block: "start" });
  }, [data, setup]);
  if (!data)
    return (
      <section className="box settings">
        {error ? (
          <p role="alert">
            {error}
            <button className="link" onClick={reload}>
              {ui("重试", "Retry")}
            </button>
          </p>
        ) : (
          <p>{ui("正在读取网络状态…", "Loading network status…")}</p>
        )}
      </section>
    );
  const { core, status: ns } = data;
  const ts = ns.tailscale;
  const funnels = advertised(ts.funnel_urls);
  const privateUrls = ts.logged_in ? advertised(ts.serve_urls ?? []).filter(url => !funnels.includes(url)) : [];
  const loopback = /^(127\.|localhost$|\[?::1\]?$)/i.test(ns.bind_host);
  // The Core reports interface candidates independently of listener binding.
  const lan = ns.lan_ipv4s.filter(
    (ip) =>
      backendAddressKind("http://" + ip) === "lan-http" && !loopback && (ns.bind_host === "0.0.0.0" || ns.bind_host === ip) && !ts.tailnet_ips.includes(ip),
  );
  const flag = (text: string, ready = false) => (
    <span className={"netFlag" + (ready ? " ready" : "")}>{text}</span>
  );
  const configured = (message: string, result?: NetworkResult) => {
    if (!mounted.current) return;
    if (onConfigured) {
      setPending(result);
      if (result) onConfigured(result);
    }
    reload();
    return message;
  };
  async function probe(url: string) {
    setChecking(url);
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 5000);
    let status = ui("无法确认可达性", "Cannot verify reachability");
    try {
      const r = await fetch(url.slice(0, -4) + "/api/instance", {
        signal: controller.signal,
        credentials: "omit",
        redirect: "error",
        referrerPolicy: "no-referrer",
        cache: "no-store",
      });
      if (!r.ok) status = ui("检测失败", "Check failed") + " · HTTP " + r.status;
      const id = r.ok && (await r.json()).instance_id;
      if (id) status = id === s.target.instanceId ? ui("当前浏览器可达 · 实例一致", "Reachable · Hub verified") : ui("实例不匹配", "Hub mismatch");
    } catch {
      status = ui("无法确认可达性（可能受跨域限制）", "Cannot verify reachability (possibly blocked by CORS)");
    } finally {
      clearTimeout(timer);
      setChecking("");
    }
    // A timeout cannot undo an observed mismatch.
    if (s.probes.get(url) !== ui("实例不匹配", "Hub mismatch") || status === ui("当前浏览器可达 · 实例一致", "Reachable · Hub verified"))
      s.probes.set(url, status);
  }
  async function changeFunnel(enabled: boolean) {
    if (
      !enabled &&
      !confirm(ui("此操作会重置当前后端设备上的全部 Tailscale Funnel 配置，其他服务也可能受影响。确认关闭？", "Reset all Tailscale Funnel settings on the server device? This may affect other services."))
    )
      return;
    const res = await s.client.configureFunnel({
      enabled,
      public_access_consent: !enabled || consent,
    });
    setConsent(false);
    if (!res.ok || res.enabled !== enabled) {
      reload();
      return ui("Funnel 状态未确认，请重新检查。", "Funnel status unknown. Check again.");
    }
    if (enabled && res.funnel_url) {
      try {
        const url = advertised([res.funnel_url])[0];
        if (!url || !publicCandidate(url, s)) throw Error();
        const current = onConfigured ? await s.client.getNetworkStatus() : ns;
        if (onConfigured && (!current.tailscale.funnel_enabled || !advertised(current.tailscale.funnel_urls).includes(url)))
          return ui("未确认 Funnel 地址，请刷新状态。", "Funnel URL unconfirmed. Refresh status.");
        if (!mounted.current) return;
        if (!(await appendAddress(s, current.advertised_urls, res.funnel_url))) throw Error();
        return configured(res.message, { method: "funnel", url });
      } catch {
        reload();
        return ui("Funnel 已开启，但未能保存接入地址。请检查配置，或关闭 Funnel。", "Funnel enabled but address not saved. Check settings or disable Funnel.");
      }
    }
    return configured(enabled ? ui("未确认 Funnel 地址，请刷新状态。", "Funnel URL unconfirmed. Refresh status.") : res.message);
  }
  async function saveUrls() {
    const draft = (urls || "")
      .split(/\r?\n/)
      .map((v) => v.trim())
      .filter(Boolean);
    try {
      for (const url of draft) endpoint(url, true);
    } catch {
      return ui("请填写 HTTPS 地址或局域网私有 IP 的 HTTP 地址，不含凭据、参数或片段。", "Enter HTTPS or a private LAN IP over HTTP without credentials, query or fragment.");
    }
    const previous = advertised(ns.advertised_urls);
    const added = advertised(draft).filter(url => !previous.includes(url));
    if (setup === "https" && added.some(url => !publicCandidate(url, s)))
      return ui("请添加公网可访问的 HTTPS 地址。", "Add a publicly reachable HTTPS URL.");
    if (setup === "lan" && !draft.some(url => backendAddressKind(url) === "lan-http"))
      return ui("请添加局域网私有 IP 的 HTTP 地址。", "Add an HTTP URL with a private LAN IP.");
    const result = await s.client.saveAdvertisedUrls(draft);
    const saved = result.ok ? advertised(result.advertised_urls) : [];
    if (!result.ok || added.some(url => !saved.includes(url)))
      return ui("保存失败，请检查地址并重试。", "Cannot save. Check the address.");
    editUrls(undefined);
    const url = added.length === 1 ? added[0] : undefined;
    const method = url && backendAddressKind(url) === "lan-http" ? "lan" : "custom";
    return configured(
      result.advertised_urls.length ? ui("已保存接入地址", "Address saved") : ui("已清除自定义地址。启动时指定的地址仍可能生效。", "Custom address cleared. Startup addresses may still apply."),
      url && setup ? { method, url } : undefined,
    );
  }
  const funnelRow = (
    <div className="netRow" ref={funnelRef}>
      <div>
        <div className="netName">
          Tailscale Funnel
          {flag(ts.funnel_enabled ? ui("设备已开启", "Enabled on device") : ui("未检测到", "Not detected"), ts.funnel_enabled)}
        </div>
        <small>
          {ts.funnel_enabled
            ? ui("请检查公网地址是否指向当前记忆中心。", "Check that the public URL points to this hub.")
            : !ns.require_token
              ? ui("请先启用令牌鉴权。", "Enable token authentication first.")
              : !ts.logged_in
                ? ui("请先启动并登录 Tailscale。", "Start Tailscale and sign in first.")
                : ui("由 Tailscale 生成公网 HTTPS 地址。", "Tailscale generates a public HTTPS URL.")}
        </small>
        {ts.funnel_urls.map((u) => (
          <code key={u}>{u}</code>
        ))}
        {!ts.funnel_enabled && ns.require_token && ts.logged_in && (
          <label className="netConsent">
            <input
              type="checkbox"
              checked={consent}
              disabled={action.busy}
              onChange={(e) => setConsent(e.target.checked)}
            />
            {ui("允许通过公网 HTTPS 访问当前后端并公布地址。", "Allow public HTTPS access and publish the address.")}
          </label>
        )}
      </div>
      <div className="netOp">
        <button
          className="netButton"
          disabled={
            action.busy || (!ts.funnel_enabled && (!consent || !ts.logged_in || !ns.require_token))
          }
          onClick={() => action.run(() => changeFunnel(!ts.funnel_enabled))}
        >
          {ts.funnel_enabled ? ui("关闭 Funnel", "Disable Funnel") : ui("开启 Tailscale Funnel", "Enable Tailscale Funnel")}
        </button>
      </div>
    </div>
  );
  return (
    <>
      {pending && onConfigured && (
        <button ref={retry} className="netButton netRetry" disabled={action.busy} onClick={() => onConfigured(pending)}>
          {ui("重新确认地址", "Recheck address")} · {pending.url}
        </button>
      )}
      <div className="networkLayout">
        <div>
          <section className="box settings">
            <h2>
              <Icon name="blocks" size={19} />
              Tailscale
            </h2>
            <div className="netRow">
              <div>
                <div className="netName">
                  {s.label}
                  {flag(
                    ts.logged_in ? ui("运行中", "Running") : ts.cli_installed ? ui("未确认登录", "Sign-in unconfirmed") : ui("未检测到 CLI", "CLI not detected"),
                    ts.logged_in,
                  )}
                </div>
                <small>
                  {ts.logged_in
                    ? ui("已登录当前后端设备。", "Signed in on server device.")
                    : ui("使用私网或 Funnel 前，请先在后端设备启动并登录。", "Start and sign in on the server before using private access or Funnel.")}
                </small>
                {ts.tailnet_dns_name && <code>{ts.tailnet_dns_name}</code>}
                {ts.tailnet_ips.map((ip) => (
                  <code key={ip}>{ip}</code>
                ))}
              </div>
              <button className="netButton" onClick={reload} disabled={action.busy}>
                {ui("刷新状态", "Refresh status")}
              </button>
            </div>
            <div className="netRow" ref={privateRow}>
              <div>
                <div className="netName">
                  {ui("Tailscale 私网", "Tailscale network")}
                  {flag(privateUrls.length ? ui("检测到 Serve", "Serve detected") : !ts.logged_in ? ui("未启用", "Disabled") : loopback ? ui("未直接监听", "No direct listener") : ui("待验证", "Unverified"))}
                </div>
                <small>
                  {ui("两端均需运行 Tailscale。", "Run Tailscale on both devices. ")}
                  {setup === "private" && urls === undefined && hint?.(ui("在中心主机配置私网。确认双方已登录，再返回接入。", "Set up private access on the host. Check both devices are signed in, then return to setup."))}
                  {privateUrls.length ? ui("请在中心主机管理 Serve，并核对代理目标。", "Manage Serve on the host and verify its proxy target.") : loopback ? ui("当前后端仅允许本机直接访问。", "Direct access is local only.") : ui("私网登录不会自动开放公网访问。", "Private sign-in does not enable public access.")}
                </small>
                {privateUrls.map(url => <code key={url}>{url.replace(/\/mcp$/, "")}</code>)}
              </div>
            </div>
            {funnelRow}
          </section>
          <div className="legacy">
            <Plugins s={s} ids={["tailscale_tunnel"]} />
          </div>
          {addresses || <section className="box settings" ref={publicRow}>
            <h2><Icon name="server" size={19} />{ui("其他公网 HTTPS", "Other public HTTPS")}</h2>
            <p>{ui("可使用已指向当前中心的反向代理或其他隧道，无需登录 Tailscale。", "Use an existing reverse proxy or tunnel to this hub. No Tailscale sign-in needed.")}</p>
            <div className="netRow">
              <div>
                <div className="netName">
                  {ui("自定义接入地址", "Custom address")}
                  {flag(ns.advertised_urls.length ? ui("已配置地址", "Configured address") : ui("未配置", "Not configured"))}
                </div>
                <small>{ui("可填写局域网 IP 或 HTTPS 地址。保存地址不会开启网络监听。", "Enter a LAN IP or HTTPS URL. Saving does not enable listening.")}</small>
              </div>
              <div className="netOp">
                <button
                  className="netButton"
                  disabled={action.busy}
                  onClick={() => editUrls(ns.advertised_urls.join("\n"))}
                >
                  {ns.advertised_urls.length ? ui("修改地址", "Edit address") : ui("配置地址", "Set address")}
                </button>
              </div>
            </div>
          </section>}
          <section className="box settings" ref={lanRow}>
            <h2>
              <Icon name="monitor" size={19} />
              {ui("局域网", "LAN")}
            </h2>
            <div className="netRow">
              <div>
                <div className="netName">
                  {s.label}
                  {flag(ui("当前浏览器已连接", "Browser connected"), true)}
                </div>
                <small>
                  {ui("监听", "Listening")} {ns.bind_host}:{ns.bind_port} {ui("· 令牌校验", "· Token check")}
                  {ns.require_token ? ui("已开启", "On") : ui("未开启", "Off")}
                </small>
              </div>
            </div>
            <div className="netRow">
              <div>
                <div className="netName">
                  {ui("局域网监听", "LAN listener")}
                  {flag(loopback ? ui("未启用", "Disabled") : lan.length ? ui("已监听", "Listening") : ui("未确认", "Unconfirmed"), !!lan.length)}
                </div>
                <small>
                  {loopback
                    ? ui("当前后端仅监听本机回环地址，其他设备无法通过局域网直接连接。", "Loopback only. Other LAN devices cannot connect directly.")
                    : lan.length
                      ? ui("同一 Wi-Fi 或本地网络，其他设备的可达性尚未验证。", "Same Wi-Fi or LAN. Other devices unverified.")
                      : ui("未确认与监听地址匹配的局域网 IPv4。", "No matching LAN IPv4 confirmed.")}
                </small>
                {!!lan.length && <small className="warn-text">{LAN_WARNING}</small>}
                {lan.map((ip) => (
                  <code key={ip}>
                    http://{ip}:{ns.bind_port}
                  </code>
                ))}
              </div>
              {!addresses && setup !== "https" && <button className="netButton" disabled={action.busy}
                onClick={() => editUrls(ns.advertised_urls.join("\n"))}>
                {ui("配置局域网地址", "Set LAN address")}
              </button>}
            </div>
          </section>
        </div>
        <div>
          <section className="box settings">
            <h2>
              <Icon name="activity" size={19} />
              {ui("连接检查", "Connection check")}
            </h2>
            <p>
              {core.external_access ? ui("后端允许外部接入。", "Server allows external access.") : ui("后端未声明外部访问。", "Server has not announced external access.")}
              {ui("检测仅反映当前浏览器，设备和 Agent 仍需单独授权。", "Check applies to this browser only. Devices and agents need separate grants.")}
            </p>
            {!s.addresses.length && <p>{s.mobile
              ? ui("同机可用本机地址。跨设备需开启可信局域网访问或配置 HTTPS。", "Local agents can use the hub’s local address. Other devices need trusted LAN access or HTTPS.")
              : ui("尚无远程地址。同机 Agent 可使用本机地址。跨设备时，请先启用局域网访问并确认两端在同一可信网络，或配置 HTTPS 地址。", "No remote address. Local agents can use the local address. For other devices, enable LAN access on a trusted shared network or set an HTTPS URL.")}</p>}
            {s.addresses.map((url) => (
              <div className="netRow" key={url}>
                <div>
                  <code>{url}</code>
                  {backendAddressKind(url) === "lan-http" && <small className="warn-text">{LAN_WARNING}</small>}
                  <small role="status">
                    {checking === url ? ui("正在检测…", "Checking…") : s.probes.get(url) || ui("可达性未知", "Reachability unknown")}
                  </small>
                  <button
                    className="netButton"
                    disabled={action.busy}
                    onClick={() => action.run(() => probe(url))}
                  >
                    <Icon name="refresh-cw" size={15} />
                    {ui("检测实例（不发送凭据）", "Check hub without credentials")}
                  </button>
                </div>
              </div>
            ))}
          </section>
          {urls === undefined && <output>{action.message}</output>}
        </div>
      </div>
      {urls !== undefined && (
        <AccessDialog title={ui("配置接入地址", "Set access address")} busy={action.busy} close={() => editUrls(undefined)}>
          <label>
            {setup === "lan" ? ui("添加局域网 HTTP 地址，每行一个", "Add a LAN HTTP URL, one per line") :
              setup === "https" ? ui("添加公网 HTTPS 地址，每行一个", "Add a public HTTPS URL, one per line") :
              ui("局域网 HTTP 或 HTTPS 地址，每行一个", "LAN HTTP or HTTPS URLs, one per line")}
            <textarea
              autoComplete="off"
              spellCheck={false}
              rows={4}
              placeholder={setup === "lan" ? "http://192.168.1.10:8080" : "https://memo.example.com"}
              disabled={action.busy}
              value={urls}
              onChange={(e) => editUrls(e.target.value)}
            />
          </label>
          <p>{ui("请先主动开启局域网监听或配置 HTTPS 代理，再核对实例。", "Enable LAN listening or configure an HTTPS proxy before checking the hub.") + LAN_WARNING}</p>
          {hint?.(ui("核对中心地址，保存后返回接入。", "Check the hub address and save to return to setup."))}
          <output>{action.message}</output>
          <footer>
            <button disabled={action.busy} onClick={() => editUrls(undefined)}>
              {ui("取消", "Cancel")}
            </button>
            <button className="primary" disabled={action.busy} onClick={() => action.run(saveUrls)}>
              {ui("保存接入地址", "Save addresses")}
            </button>
          </footer>
        </AccessDialog>
      )}
    </>
  );
}

// HTTPS alone does not prove internet reachability. Exclude known private endpoints.
export function publicCandidate(url: string, s: Session) {
  if (backendAddressKind(url) !== "https") return false;
  const host = new URL(url).hostname;
  if (s.tailscale?.privateAddress && host === new URL(s.tailscale.privateAddress).hostname) return false;
  return backendAddressKind("http://" + host) !== "lan-http" &&
    !/^(?:100\.(?:6[4-9]|[78]\d|9\d|1[01]\d|12[0-7])\.|169\.254\.|\[fe[89ab])/i.test(host) &&
    !/\.(?:local|lan|internal)\.?$/i.test(host);
}
