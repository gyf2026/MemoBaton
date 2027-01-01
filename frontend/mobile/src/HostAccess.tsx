import {
  formatPairingUrl,
  pairingApiPurpose,
  PairingPurposeFields,
  purposes,
  type BrowserTarget,
  type Purpose,
} from "../../shared/ui/PairingOptions";
import { DisplayError } from "./displayError.ts";
import { ui } from "../../shared/src/ui.ts";
import type { NetworkSetup, NetworkDone, AgentHint } from "../../shared/ui/Access";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { backendAddressKind, parsePairingLink } from "@memobaton/shared";
import { encodeQrMatrix, qrSvgPath } from "../../shared/ui/qr";
import { errorText } from "../../shared/ui/hooks";
import { readyTunnel, type HostNetwork, type NetworkAction } from "./bridge/nativeBridge";
import type { MobileSession } from "./session";

const status = {
  off: ui("已关闭", "Off"),
  starting: ui("开启中…", "Starting…"),
  running: ui("已运行", "Running"),
  error: ui("启动失败", "Startup failed"),
  stopping: ui("正在关闭…", "Stopping…"),
  needs_login: ui("等待登录", "Sign-in needed"),
};
function Qr({ value }: { value: string }) {
  try {
    const { path, viewBoxSize } = qrSvgPath(encodeQrMatrix(value));
    return (
      <svg
        role="img"
        aria-label={ui("一次性配对二维码", "One-time pairing QR code")}
        viewBox={`0 0 ${viewBoxSize} ${viewBoxSize}`}
        shapeRendering="crispEdges"
      >
        <rect width="100%" height="100%" fill="white" />
        <path d={path} fill="#12302b" />
      </svg>
    );
  } catch {
    return <p>{ui("无法生成二维码，请复制链接。", "Cannot generate QR code. Copy the link.")}</p>;
  }
}
type Props = { s: MobileSession; go: (page: string) => void };
function Address({ s, go, url, mode }: { url: string; mode?: HostNetwork["tailscale_mode"] } & Props) {
  const secure = backendAddressKind(url) === "https";
  const [secret, show] = useState<string>();
  const [copied, copy] = useState(false);
  const [busy, wait] = useState(false);
  const [error, fail] = useState("");
  const owner = s.scopes.includes("owner") || s.scopes.includes("admin");
  const [purpose, select] = useState<Purpose>("mobile_client");
  const [browserTarget, setBrowserTarget] = useState<BrowserTarget>("mobile");
  const [access, setAccess] = useState(owner ? "management" : "basic");
  const [deviceNote, setDeviceNote] = useState("");
  function clearLink() {
    show(undefined);
    fail("");
    copy(false);
  }
  async function issue() {
    wait(true);
    copy(false);
    fail("");
    show(undefined);
    try {
      const host = s.device!.network!(s.target.instanceId!);
      if (
        !host.available ||
        (secure
          ? host.tailscale_mode !== mode || readyTunnel(host)?.origin !== url
          : !host.lan_enabled || host.lan_state !== "running" || !host.lan_urls.includes(url))
      )
        throw new DisplayError(ui("地址已改变，请刷新状态", "Address changed. Refresh status."));
      const note = deviceNote.trim();
      const apiPurpose = pairingApiPurpose(purpose);
      const defaultName = purposes.find((p) => p.id === purpose)?.defaultName || (apiPurpose === "mobile_client" ? "my-client" : "remote-recorder");
      const result = await s.client.createPairingLink({
        purpose: apiPurpose,
        base_url: url,
        ...(note
          ? {
              name: /^[a-zA-Z0-9_-]{1,48}$/.test(note) ? note : defaultName,
              display_name: note,
            }
          : {}),
        ...(apiPurpose === "mobile_client" && owner && (purpose === "browser" || access === "management") ? { management: true } : {}),
        ttl_secs: 600,
      });
      if (result.instance_id !== s.target.instanceId || result.purpose !== apiPurpose || parsePairingLink(result.url)?.baseUrl !== url)
        throw new DisplayError(ui("配对地址与中心不一致", "Pairing address does not match hub"));
      show(result.url);
    } catch (e) {
      fail(e instanceof DisplayError ? e.message : errorText(e));
    } finally {
      wait(false);
    }
  }
  const displayUrl = secret ? formatPairingUrl(secret, purpose, browserTarget) : undefined;
  return (
    <section className="box settings">
      <h2>{ui("接入新设备", "Connect new device")}</h2>
      <p>Web　{url}/</p>
      <p>{ui("移动网页", "Mobile web")}　{url}/mobile/</p>
      <p>MCP　{url}/mcp</p>
      <p>Skill　{url}/api/skill</p>
      <fieldset disabled={busy}>
        <PairingPurposeFields purpose={purpose} change={p => { clearLink(); select(p); }}
          owner={owner} access={access} setAccess={a => { clearLink(); setAccess(a); }}
          browserTarget={browserTarget} setBrowserTarget={t => { copy(false); setBrowserTarget(t); }} />
        <label>
          {ui("设备备注", "Device note")}
          <input
            value={deviceNote}
            maxLength={64}
            placeholder={ui("如 小米 17 Ultra", "e.g. Xiaomi 17 Ultra")}
            onChange={(e) => { clearLink(); setDeviceNote(e.target.value); }}
          />
        </label>
      </fieldset>
      {!displayUrl ? (
        <button disabled={busy} className="primary" onClick={issue}>
          {ui("生成一次性配对链接", "Create one-time pairing link")}
        </button>
      ) : (
        <div className="hostGrant">
          <p>{ui("10 分钟内有效，仅可兑换一次。", "Single use. Expires in 10 minutes.")}</p>
          <Qr value={displayUrl} />
          <textarea aria-label={ui("一次性链接", "One-time link")} readOnly value={displayUrl} onFocus={(e) => e.target.select()} />
          <button
            className="link"
            onClick={async () => {
              try {
                await navigator.clipboard.writeText(displayUrl);
                copy(true);
              } catch {
                fail(ui("请长按上方内容复制", "Hold the text above to copy"));
              }
            }}
          >
            {copied ? ui("已复制", "Copied") : ui("复制链接", "Copy link")}
          </button>
          <button className="link" onClick={() => show(undefined)}>
            {ui("隐藏", "Hide")}
          </button>
        </div>
      )}
      {error && <p role="alert">{error}</p>}
      <button className="line" onClick={() => go("access")}>
        {ui("接入 Agent", "Connect agent")}
      </button>
      <button className="line" onClick={() => go("devices")}>
        {ui("已连接设备与撤销授权", "Devices and access")}
      </button>
    </section>
  );
}
export function HostAccess({ s, go, setup, hint, done, addresses }: Props & { addresses: ReactNode; done?: NetworkDone; setup?: NetworkSetup; hint?: AgentHint }) {
  const tailscale = useRef<HTMLElement>(null);
  const lanSection = useRef<HTMLElement>(null);
  useEffect(() => {
    if (setup === "lan") lanSection.current?.scrollIntoView({ block: "start" });
    if (setup === "private" || setup === "funnel") tailscale.current?.scrollIntoView({ block: "start" });
  }, [setup]);
  const [state, set] = useState<HostNetwork>();
  const [error, fail] = useState("");
  // Only an enable request in this panel can arm automatic return. Login alone never does.
  const pending = useRef<"lan" | "serve" | "funnel" | undefined>(undefined);
  function read(action?: NetworkAction) {
    if (action && action !== "login" && action !== "refresh")
      pending.current = done && (action === "serve" || action === "funnel" || action === "lan_on")
        ? action === "lan_on" ? "lan" : action : undefined;
    try {
      const value = s.device!.network!(s.target.instanceId!, action);
      set(value);
      if (action || value.error) fail(value.error || "");
      const method = pending.current;
      if (!method) return;
      const lan = method === "lan";
      const phase = lan ? value.lan_state : value.tailscale_state;
      if (!value.error && (phase === "starting" || phase === "needs_login")) return;
      pending.current = undefined;
      if (phase !== "running" || !value.available || value.error) return;
      const tunnel = readyTunnel(value);
      const url = lan
        ? value.lan_enabled && !value.lan_error && value.lan_urls.find(u => backendAddressKind(u) === "lan-http")
        : tunnel?.mode === method && tunnel.origin;
      if (url) done?.({ method, url: new URL(url).origin + "/mcp" });
    } catch (e) {
      pending.current = undefined;
      set(undefined);
      fail(e instanceof DisplayError ? e.message : ui("无法读取网络状态", "Cannot read network status"));
    }
  }
  useEffect(() => {
    read();
    const timer = setInterval(() => {
      if (!document.hidden) read();
    }, 2000);
    return () => clearInterval(timer);
  }, [s]);
  const lan = state?.lan_enabled;
  const ts = state?.tailscale_mode;
  const changing = state && ["starting", "stopping"].includes(state.lan_state);
  const urls =
    state?.lan_enabled && state.lan_state === "running"
      ? state.lan_urls.filter((u) => backendAddressKind(u) === "lan-http")
      : [];
  const tunnel = state && readyTunnel(state);
  if (tunnel) urls.unshift(tunnel.origin);
  const phase = state?.tailscale_state;
  const phaseLabel = !phase ? ui("状态未知", "Status unknown")
    : phase === "starting" && ts === "funnel"
      ? ui("开启中（公网 Funnel 生效通常需等待约 1 分钟，本机验证通过后将自动显示已开启成功）", "Starting… (Public Funnel usually takes ~1 min; will show enabled once verified)")
    : phase !== "running" ? status[phase]
    : tunnel ? ui("已开启成功", "Enabled and verified") : ui("尚未确认就绪", "Readiness unconfirmed");
  const modes = [
    { id: "off", label: ui("关闭", "Off") },
    { id: "serve", label: ui("Tailscale 私网", "Private Tailscale") },
    { id: "funnel", label: ui("Funnel 公网", "Public Funnel") },
  ] as const;
  function switchMode(mode: HostNetwork["tailscale_mode"]) {
    if (mode === "funnel" && !window.confirm(ui(
      "开启 Funnel 后，互联网上的任何人都能访问本机中心入口。读取数据仍需凭据。切换会中断现有连接，确认公开？",
      "Funnel exposes this hub to anyone on the internet. Data still requires credentials. Switching interrupts existing connections. Enable public access?",
    ))) return;
    read(mode);
  }
  return (
    <div className="hostAccess">
      <section className="box settings" ref={tailscale}>
        <h2>Tailscale</h2>
        {setup === "https" && ts !== "funnel" && <strong>{ui("Muse 等云端助理需要公网 HTTPS。", "Muse and other cloud assistants require public HTTPS.")}</strong>}
        <div className="tunnelModes" role="group" aria-label={ui("Tailscale 接入方式", "Tailscale access")}>
          {modes.map(({ id, label }) => (
            <button type="button" key={id} aria-pressed={ts === id}
              disabled={!state || changing || phase === "stopping" || ts === id ||
                (id !== "off" && (!state.available || phase === "starting"))}
              onClick={() => switchMode(id)}>
              {label}
            </button>
          ))}
        </div>
        <p role="status" className={phase === "error" ? "warn-text" : undefined}>
          {phaseLabel}
          {state?.tailscale_error && " · " + state.tailscale_error}
        </p>
        <p>{ui("私网仅限同网授权设备。Funnel 允许公网访问。切换会中断现有连接。", "Private access is limited to authorized devices on your tailnet. Funnel allows public access. Switching interrupts connections.")}</p>
        {setup && state?.available && state.can_login && hint?.(ui("登录后返回此页。", "Return here after signing in."))}
        {state?.can_login && phase === "needs_login" && (
          <button className="primary" onClick={() => read("login")}>
            {ui("登录 Tailscale", "Sign in to Tailscale")}
          </button>
        )}
        {error && <p role="alert">{error}</p>}
      </section>
      {addresses}
      <section className="box settings" ref={lanSection}>
        <h2>{ui("局域网", "LAN")}</h2>
        {setup === "network" && state?.available && !urls.length &&
          hint?.(ui("同一可信 Wi-Fi 下可开局域网访问，跨网络可选上方 Tailscale 私网。", "Use LAN on trusted Wi-Fi, or private Tailscale above across networks."))}
        {setup === "lan" && state?.available && !changing && !lan &&
          hint?.(ui("请确认双方连接同一可信 Wi-Fi。", "Use the same trusted Wi-Fi on both devices."))}
        <div className="line">
          {ui("允许其他设备访问", "Allow other devices")}
          <button
            className="toggle"
            role="switch"
            aria-label={ui("允许其他设备访问", "Allow other devices")}
            aria-checked={!!lan}
            disabled={!state || changing || (!lan && !state.available)}
            onClick={() => read(lan ? "lan_off" : "lan_on")}
          />
        </div>
        <p>{ui("仅限可信 Wi-Fi。开启后监听所有 IPv4 网卡，HTTP 明文传输。切换时本机服务会短暂重启。", "Trusted Wi-Fi only. Listens on all IPv4 interfaces over unencrypted HTTP. Switching briefly restarts the local service.")}</p>
        {state && (
          <p>
            {status[state.lan_state]}　{state.lan_error}
          </p>
        )}
        <button className="link" disabled={changing} onClick={() => read("refresh")}>
          {ui("刷新状态", "Refresh status")}
        </button>
      </section>
      {!setup && urls.map(url => <Address key={url + (url.startsWith("https:") ? ts : "")} s={s} go={go} url={url} mode={ts} />)}
    </div>
  );
}
