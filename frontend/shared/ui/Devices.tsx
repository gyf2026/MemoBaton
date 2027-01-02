import { useConnectedDevices } from "./connectedDevices";
import { ui, english } from "../../shared/src/ui.ts";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  backendAddressKind,
  MemoBatonClient,
  MemoryCredentialStore,
  FetchRequestAdapter,
  matchesPreview,
  parsePairingLink,
  type PairingLinkCreateResult,
  type PairingPreviewResult,
} from "@memobaton/shared";
import {
  browserTargets,
  formatPairingUrl,
  pairingApiPurpose,
  PairingOptions,
  PairingPurposeFields,
  PairingWarning,
  purposes,
  type BrowserTarget,
  type Purpose,
} from "./PairingOptions";
import { confirmedNetwork, publicCandidate, type NetworkSetup, type NetworkDone } from "./Access";
import { CentersPanel } from "./CentersPanel";
import { Modal } from "./Modal";
import { Icon } from "./Visual";
import { advertised, formatLocalTime, fullLocalTime, LAN_WARNING } from "./domain";
import { useAction, useRead } from "./hooks";
import { encodeQrMatrix, qrSvgPath } from "./qr";
import type { Session } from "./session";

function purposeLabel(purpose: string): string {
  if (purpose === "desktop_recorder") purpose = "device_record";
  return purposes.find((p) => p.id === purpose)?.label || purpose;
}

function CopyText({ text, label = ui("复制", "Copy") }: { text: string; label?: string }) {
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      onClick={async () => {
        try {
          await navigator.clipboard.writeText(text);
          setCopied(true);
          setTimeout(() => setCopied(false), 1800);
        } catch {
          setCopied(false);
        }
      }}
    >
      {copied ? ui("已复制", "Copied") : label}
    </button>
  );
}

function OfflineQrSvg({ value }: { value: string }) {
  const rendered = useMemo(() => {
    try {
      const matrix = encodeQrMatrix(value);
      return qrSvgPath(matrix, 4);
    } catch (err) {
      return { error: err instanceof Error ? err.message : ui("无法生成二维码", "Cannot generate QR code") };
    }
  }, [value]);

  if ("error" in rendered) {
    return <small className="warn-text">{ui("二维码生成失败：", "QR code failed: ")}{rendered.error}</small>;
  }
  return (
    <svg
      className="qr-svg"
      viewBox={`0 0 ${rendered.viewBoxSize} ${rendered.viewBoxSize}`}
      role="img"
      aria-label={ui("一次性配对二维码（本地离线生成）", "One-time pairing QR code (generated offline)")}
      shapeRendering="crispEdges"
      data-testid="pairing-qr-svg"
    >
      <rect width={rendered.viewBoxSize} height={rendered.viewBoxSize} fill="#ffffff" />
      <path d={rendered.path} fill="#12302b" />
    </svg>
  );
}

const methodLabels = {
  local: ui("本机", "This computer"),
  private: ui("Tailscale 私网", "Private Tailscale"),
  unknown: ui("HTTPS（网络未确认）", "HTTPS (network unknown)"),
  lan: ui("局域网", "LAN"),
  funnel: "Tailscale Funnel",
  https: ui("其他公网 HTTPS", "Other public HTTPS"),
};
const recorderMethods = ["lan", "funnel", "https"] as const;
type RecorderMethod = typeof recorderMethods[number];
type Method = keyof typeof methodLabels;

function recorderHost(url: string, funnel = false) {
  const host = new URL(url).hostname.replace(/\.$/, "");
  return !/(^|\.)localhost$|^0\.|^\[::/i.test(host) && (funnel || !host.endsWith(".ts.net"));
}

function PairingLinksPanel({
  s,
  initial,
  preferred,
  setEndpoint,
  networkSetup,
  visiting,
}: {
  visiting: boolean;
  networkSetup: (setup?: RecorderMethod) => void;
  preferred: string;
  setEndpoint: (url: string) => void;
  s: Session;
  initial: Purpose;
}) {
  const c = s.client;
  const owner = s.scopes.includes("owner") || s.scopes.includes("admin");
  const links = useRead((a) => c.listPairingLinks(a));
  const network = useRead(async signal => {
    if (visiting) return;
    await s.network(signal);
    if (!s.tailscale && owner) return (await s.client.getNetworkStatus(signal)).tailscale;
  }, `${s.viewId}:${visiting}`);
  const action = useAction();
  const [purpose, setPurpose] = useState<Purpose>(initial);
  const [browserTarget, setBrowserTarget] = useState<BrowserTarget>("mobile");
  const apiPurpose = pairingApiPurpose(purpose);
  const recording = apiPurpose === "device_record";
  const [requested, requestMethod] = useState<RecorderMethod>();
  const interactive = apiPurpose === "mobile_client";
  const management = interactive && owner;
  const ts = network.data;
  const funnels = ts?.logged_in && ts.funnel_enabled ? advertised(ts.funnel_urls) : [];
  const privateUrls = ts?.logged_in ? advertised(ts.serve_urls ?? []) : [];
  function method(url: string): Method {
    const mcp = url + "/mcp";
    const host = new URL(url).hostname;
    if (backendAddressKind(url) === "loopback") return "local";
    if (mcp === s.tailscale?.funnelAddress || funnels.includes(mcp)) return "funnel";
    if (mcp === s.tailscale?.privateAddress || privateUrls.includes(mcp) || (ts?.logged_in &&
        (host === ts.tailnet_dns_name?.replace(/\.$/, "") || ts.tailnet_ips.includes(host))))
      return "private";
    if (publicCandidate(mcp, s) && !host.endsWith(".ts.net")) return "https";
    if (backendAddressKind("http://" + host) === "lan-http" || /\.(local|lan)$/i.test(host))
      return "lan";
    return "unknown";
  }
  const status = (url: string) => s.probes.get(url + "/mcp");
  const mismatch = ui("实例不匹配", "Hub mismatch");
  // A browser origin (including a LAN preview) need not be a published recorder endpoint.
  const loading = visiting || network.pending;
  const published = s.addresses.map(url => url.replace(/\/mcp$/, ""));
  const choices = loading || network.error ? [] : [...new Set(recording ? published : [s.target.baseUrl, ...published])].filter(url => {
    const kind = backendAddressKind(url);
    if (!kind || status(url) === mismatch || ((interactive || recording) && kind === "loopback")) return false;
    if (!recording) return true;
    if (!s.publishedAddresses.includes(url + "/mcp")) return false;
    const key = method(url);
    return recorderMethods.some(id => id === key) && recorderHost(url, key === "funnel");
  });
  const verified = choices.find(url => status(url) === ui("当前浏览器可达 · 实例一致", "Reachable · Hub verified"));
  const fallback = choices.includes(preferred) ? preferred : verified || choices[0];
  const methods = new Map<Method, string[]>();
  for (const url of choices) {
    const key = method(url);
    const group = methods.get(key);
    if (group) group.push(url);
    else methods.set(key, [url]);
  }
  const defaultMethod = fallback ? method(fallback) : "lan";
  const setup = recording ? requested || recorderMethods.find(id => id === defaultMethod) || "lan" : undefined;
  const addresses = methods.get(setup || defaultMethod) || [];
  const endpoint = addresses.includes(fallback) ? fallback : addresses[0] || "";
  const [linkName, setLinkName] = useState("");
  const [issued, setIssued] = useState<PairingLinkCreateResult | null>(null);
  function clearLink() {
    setIssued(null);
    action.clear();
  }

  // Paste/redeem pairing URL on this device
  const [pasteUrl, setPasteUrl] = useState("");
  const [previewInfo, setPreviewInfo] = useState<{
    baseUrl: string;
    secret: string;
    preview: PairingPreviewResult;
  } | null>(null);
  const [claimedResult, setClaimedResult] = useState<{
    displayName: string;
    purpose: string;
    instanceId: string;
    token: string;
    scopes: string[];
  } | null>(null);

  // Clear one-time pairing secret when leaving this page
  useEffect(() => {
    return () => {
      setIssued(null);
      setClaimedResult(null);
      setPreviewInfo(null);
    };
  }, []);

  const selectedPurpose = purposes.find((p) => p.id === purpose) || purposes[0];

  const makeAnonClient = (baseUrl: string) =>
    new MemoBatonClient({
      target: {
        id: `pair-preview:${baseUrl}`,
        credentialRef: `pair-preview:${baseUrl}`,
        mode: "remote",
        runtime: "rust",
        baseUrl,
        label: ui("配对预览", "Pairing preview"),
        status: "connecting",
      },
      requestAdapter: new FetchRequestAdapter({
        fetchImpl: (input, init) => fetch(input, { ...init, cache: "no-store" }),
      }),
      credentialStore: new MemoryCredentialStore(),
    });

  return (
    <section className="pairingForm">
      {!s.mobile && <h2>{ui("一次性跨设备配对链接", "One-time device pairing link")}</h2>}
      <small>{s.mobile
        ? ui("配对后失效，仅发给能访问该地址的目标设备。", "Single use. Share only with the intended device and verify it can reach the address.")
        : ui("配对后链接即失效。请只发给目标设备，使用其他设备可达的地址。", "Expires after pairing. Share only with the intended device and use an address it can reach.")}</small>

      <fieldset disabled={action.busy} onChange={clearLink}>
        <label>
          {ui("接入方式", "Connection method")}
          <select aria-label={ui("接入方式", "Connection method")} value={recording ? setup : endpoint}
            disabled={!recording && !endpoint} onChange={e => {
              if (recording) requestMethod(e.target.value as RecorderMethod);
              else setEndpoint(e.target.value);
            }}>
            {recording && recorderMethods.map(key =>
              <option key={key} value={key}>{methodLabels[key]}</option>)}
            {!recording && !endpoint && <option value="">{loading
              ? ui("正在读取地址…", "Loading addresses…")
              : ui("暂无可用地址", "No address available")}</option>}
            {!recording && [...methods].map(([name, urls]) => <option key={name} value={urls.includes(endpoint) ? endpoint : urls[0]}>
              {methodLabels[name]}
            </option>)}
          </select>
        </label>
        {addresses.length > 1 && <PairingOptions label={ui("接入地址", "Connection address")}
          options={addresses.map(url => ({ id: url, label: url }))}
          value={endpoint} change={url => { clearLink(); setEndpoint(url); }} />}
        {addresses.length === 1 && <div className="pairingAddress">{endpoint}</div>}
        {endpoint && status(endpoint) && <small>{status(endpoint)}</small>}
        {recording && !endpoint && !network.pending && !network.error && <small className="warn-text">
          {owner ? ui("此方式尚未配置，请先设置接入地址。", "Set up an address for this method first.")
            : ui("请联系中心所有者配置接入地址。", "Ask the hub owner to set up an address.")}
        </small>}
        {(!recording || owner) && <button type="button" className="link" onClick={() => {
          clearLink();
          requestMethod(setup);
          networkSetup(setup);
        }}>{recording && !endpoint ? ui("去配置", "Set up") : ui("前往网络管理", "Open network settings")}</button>}
        {backendAddressKind(endpoint) === "lan-http" && <small className="warn-text">{LAN_WARNING}</small>}
        {network.error && <small role="alert" className="warn-text">
          {network.error} <button type="button" className="link" onClick={network.reload}>{ui("重试", "Retry")}</button>
        </small>}
        {!recording && !endpoint && !loading && !network.error && <small className="warn-text">{ui("请先配置目标设备可访问的局域网或 HTTPS 地址并核对实例。", "Set a LAN or HTTPS address reachable from the device and verify the hub.")}</small>}
        <PairingPurposeFields purpose={purpose} owner={owner}
          browserTarget={browserTarget} setBrowserTarget={setBrowserTarget}
          change={next => {
            clearLink();
            if (next !== purpose) requestMethod(undefined);
            setPurpose(next);
          }} />
        <label>
          {ui("设备备注（必填）", "Device note (required)")}
          <input required value={linkName} onChange={e => setLinkName(e.target.value)} />
        </label>
        <small>{ui("链接 10 分钟内有效，仅可兑换一次。", "Single use. The link expires in 10 minutes.")}</small>
        <button
          type="button"
          className="primary"
          style={{ padding: "9px 13px" }}
          disabled={!endpoint || !linkName.trim()}
          onClick={() =>
            action.run(async () => {
              setIssued(null);
              const res = await c.createPairingLink({
                base_url: endpoint,
                ...(management ? { management: true } : {}),
                purpose: apiPurpose,
                name: /^[a-zA-Z0-9_-]{1,48}$/.test(linkName.trim()) ? linkName.trim() : selectedPurpose.defaultName,
                display_name: linkName.trim(),
                ttl_secs: 600,
              });
              if (res.instance_id !== s.target.instanceId || res.purpose !== apiPurpose ||
                  parsePairingLink(res.url)?.baseUrl !== endpoint)
                return ui("配对链接与所选地址或中心不符，请重新检查。", "The link does not match the selected address or hub.");
              setIssued(res);
              links.reload();
              return ui("一次性配对链接已生成，请立即使用或保存", "One-time link created. Use or save now.");
            })
          }
        >
          {ui("生成一次性配对链接", "Create one-time pairing link")}
        </button>
      </fieldset>

      {issued && (() => {
        const displayUrl = formatPairingUrl(issued.url, purpose, browserTarget);
        const browserLabel = purpose === "browser"
          ? browserTargets.find((t) => t.id === browserTarget)?.label
          : undefined;
        return (
          <div className="qr-card" data-testid="issued-pairing-card">
            <OfflineQrSvg value={displayUrl} />
            <div className="qr-meta">
              <b>
                {(() => {
                  const label = browserLabel || purposeLabel(issued.purpose);
                  const disp = issued.display_name || issued.name || "";
                  return disp && disp !== label ? `${label} · ${disp}` : label;
                })()}
              </b>
              <small title={fullLocalTime(issued.expires_at)}>
                {ui("过期时间：", "Expires: ")}{formatLocalTime(issued.expires_at)} {ui("· 仅显示一次，离开后不再展示秘密", "· Shown once. Secret hidden after leaving.")}
              </small>
              <small>{ui("权限：", "Permissions: ")}{issued.scopes.join(" · ")}</small>
              {purpose === "browser" && (
                <small>{ui("配对进入后收藏干净网址即可下次免密访问。", "After pairing, bookmark the clean URL for passwordless access.")}</small>
              )}
              <pre style={{ margin: 0, padding: "8px 10px", fontSize: 12 }}>{displayUrl}</pre>
              <div className="row" style={{ margin: 0 }}>
                <CopyText text={displayUrl} label={browserLabel ? ui(`复制${browserLabel}`, `Copy ${browserLabel}`) : ui("复制配对链接", "Copy pairing link")} />
                <button type="button" onClick={() => setIssued(null)}>
                  {ui("隐藏", "Hide")}
                </button>
              </div>
            </div>
          </div>
        );
      })()}

      <div style={{ marginTop: 14 }}>
        <small>{s.mobile
          ? ui("待兑换与近期链接", "Pending and recent links")
          : ui("待兑换 / 最近配对链接（不含任何秘密或摘要）", "Pending and recent links (no secrets or hashes)")}</small>
        {links.error && <p>{links.error}</p>}
        {links.data?.items.map((item) => {
          const isClaimed = Boolean(item.claimed_at || item.status === "claimed");
          const isCancelled = Boolean(item.cancelled_at || item.status === "cancelled");
          const isExpired =
            item.status === "expired" ||
            (!isClaimed &&
              !isCancelled &&
              Boolean(item.expires_at) &&
              Date.parse(item.expires_at) <= Date.now());
          const canCancel = !isClaimed && !isCancelled && !isExpired;
          const badgeText = isClaimed ? ui("已兑换", "Redeemed") : isCancelled ? ui("已取消", "Canceled") : isExpired ? ui("已过期", "Expired") : ui("待兑换", "Pending");
          const badgeTone = isClaimed ? "is-active" : isCancelled || isExpired ? "is-off" : "is-warn";
          return (
            <article key={item.id} className="device-row pairing-link-row">
              <div className="device-row-info">
                <div>
                  <b>{item.display_name || item.name || purposeLabel(item.purpose)}</b>{" "}
                  <span className={`tag status-badge ${badgeTone}`}>{badgeText}</span>
                </div>
                <small>
                  {purposeLabel(item.purpose)} · {item.scopes.join(" · ")}
                </small>
                <small title={fullLocalTime(item.expires_at)}>{ui("到期：", "Expires: ")}{formatLocalTime(item.expires_at)}</small>
              </div>
              {canCancel && (
                <div className="device-row-actions">
                  <button
                    type="button"
                    disabled={action.busy}
                    onClick={() =>
                      action.run(async () => {
                        await c.cancelPairingLink(item.id);
                        links.reload();
                        return ui("已取消该配对链接", "Pairing link canceled");
                      })
                    }
                  >
                    {ui("取消链接", "Cancel link")}
                  </button>
                </div>
              )}
            </article>
          );
        })}
        {links.data && !links.data.items.length && <small>{ui("暂无配对链接记录", "No pairing links")}</small>}
      </div>

      <details className="details-box" style={{ marginTop: 14 }}>
        <summary>{ui("粘贴 #pair= 配对链接以预览或兑换", "Paste #pair= link to preview or redeem")}</summary>
        <fieldset disabled={action.busy}>
          <input
            className="mono-input"
            placeholder={ui("https://.../#pair=... 或 #pair=...", "https://.../#pair=... or #pair=...")}
            value={pasteUrl}
            onChange={(e) => {
              setPasteUrl(e.target.value);
              setPreviewInfo(null);
              setClaimedResult(null);
            }}
          />
          <div className="row">
            <button
              type="button"
              disabled={!pasteUrl.trim()}
              onClick={() =>
                action.run(async () => {
                  const parsed = parsePairingLink(pasteUrl, s.target.baseUrl);
                  if (!parsed) throw Error(ui("配对链接格式无效", "Invalid link format"));
                  const anon = makeAnonClient(parsed.baseUrl);
                  const preview = await anon.previewPairingLink(parsed.secret);
                  if (!preview.valid) {
                    throw Error(preview.reason || preview.error || ui("配对链接无效、已过期或已使用", "Invalid, expired or used link"));
                  }
                  if (preview.purpose === "device_record" || preview.purpose === "desktop_recorder")
                    return ui("请在电脑托盘或兼容的录音设备上兑换。链接尚未使用。", "Redeem in the desktop tray or on a compatible recorder. The link is unused.");
                  setPreviewInfo({
                    baseUrl: parsed.baseUrl,
                    secret: parsed.secret,
                    preview,
                  });
                  return ui("预览成功（未消耗凭证）", "Preview ready. Link unused.");
                })
              }
            >
              {ui("预览链接", "Preview link")}
            </button>
          </div>
          {previewInfo && (
            <div className="llm-card" style={{ marginBottom: 0 }}>
              <b>{ui("目标实例：", "Destination: ")}{previewInfo.preview.instance_id}</b>
              {backendAddressKind(previewInfo.baseUrl) === "lan-http" && <small className="warn-text">{LAN_WARNING}</small>}
              <small>
                {ui("用途：", "Purpose: ")}{purposeLabel(previewInfo.preview.purpose || "")} {ui("· 名称：", "· Name: ")}
                {previewInfo.preview.display_name || ui("未命名", "Unnamed")}
              </small>
              <small>{ui("权限：", "Permissions: ")}{(previewInfo.preview.scopes || []).join(" · ")}</small>
              <PairingWarning preview={previewInfo.preview} />
              <small title={fullLocalTime(previewInfo.preview.expires_at)}>
                {ui("到期：", "Expires: ")}{formatLocalTime(previewInfo.preview.expires_at)}
              </small>
              <button
                type="button"
                className="primary"
                onClick={() =>
                  action.run(async () => {
                    const anon = makeAnonClient(previewInfo.baseUrl);
                    const claimed = await anon.claimPairingLink({
                      secret: previewInfo.secret,
                      expected_purpose: previewInfo.preview.purpose,
                      expected_instance_id: previewInfo.preview.instance_id,
                    });
                    if (!matchesPreview(previewInfo.preview, claimed)) throw Error(ui("配对信息与预览不符", "Pairing differs from preview"));
                    setPreviewInfo(null);
                    setPasteUrl("");
                    setClaimedResult({
                      displayName: claimed.display_name || claimed.token_name || claimed.name || "",
                      purpose: claimed.purpose,
                      instanceId: claimed.instance_id,
                      token: claimed.token,
                      scopes: claimed.scopes,
                    });
                    links.reload();
                    return ui("配对兑换成功", "Pairing successful");
                  })
                }
              >
                {ui("立即兑换", "Redeem now")}
              </button>
            </div>
          )}
          {claimedResult && (
            <div className="secret-box">
              <small>
                {ui("已兑换：", "Redeemed: ")}{claimedResult.displayName || purposeLabel(claimedResult.purpose)}
                {ui("（仅显示一次，请妥善保存）", " (shown once, save securely)")}
              </small>
              <pre>{claimedResult.token}</pre>
              <div className="row">
                <CopyText text={claimedResult.token} label={ui("复制新令牌", "Copy new token")} />
                <button type="button" onClick={() => setClaimedResult(null)}>
                  {ui("隐藏", "Hide")}
                </button>
              </div>
            </div>
          )}
        </fieldset>
      </details>

      <output>{action.message}</output>
    </section>
  );
}

export function Devices({ s, network, networkPanel, networkBack }: {
  s: Session;
  network: () => void;
  networkPanel: (done: NetworkDone, setup: NetworkSetup) => ReactNode;
  networkBack?: () => void;
}) {
  const action = useAction();
  const visit = useRef<HTMLFieldSetElement>(null);
  // Keep this choice local to the originating Devices page, never reorder session addresses.
  const confirmed = useRef("");
  const [setup, configure] = useState<NetworkSetup>("network");
  const [endpoint, select] = useState("");
  return <>
    <div className="deviceSettings" hidden={!!networkBack}>
      <DeviceSettings visiting={!!networkBack} s={s} preferred={endpoint}
        setEndpoint={url => select(url || confirmed.current)}
        network={method => {
          configure(method || "network");
          action.clear();
          network();
        }} />
    </div>
    {networkBack && <fieldset ref={visit} className="networkVisit" disabled={action.busy}>
      {action.message && <output role="status">{action.message}</output>}
      {networkPanel(result => action.run(async () => {
        const panel = visit.current;
        if (!panel || !result) return;
        const expected = setup === "https" ? "custom" : setup;
        if (setup !== "network" && (result.method !== expected || !recorderHost(result.url, setup === "funnel")))
          return ui("请配置所选接入方式。", "Set up the selected connection method.");
        if (!(await confirmedNetwork(s, result)))
          return ui("中心尚未确认该地址。", "The hub has not confirmed this URL.");
        if (visit.current !== panel) return;
        confirmed.current = result.url.replace(/\/mcp$/, "");
        select(confirmed.current);
        networkBack();
      }), setup)}
    </fieldset>}
  </>;
}

function DeviceSettings({ s, network, preferred, setEndpoint, visiting }: {
  visiting: boolean;
  s: Session;
  network: (method?: RecorderMethod) => void;
  preferred: string;
  setEndpoint: (url: string) => void;
}) {
  const c = s.client;
  const list = useConnectedDevices(s);
  const action = useAction();

  const [pairing, choose] = useState<Purpose>();
  const [editing, setEditing] = useState<
    | { kind: "device"; id: string; value: string }
    | { kind: "recorder"; id: number; name: string; value: string }
    | null
  >(null);
  const activeDevices = list.data?.devices;
  const recorders = list.data?.recorders;
  const incomplete = s.canListTokens && list.data && !recorders;

  return (
    <>
      <div className="duo">
        <section className="box settings">
          <div className="device-card-head">
            <h2>
              <Icon name="monitor-smartphone" size={19} />
              {s.target.mode === "local" || backendAddressKind(s.target.baseUrl) === "loopback"
                ? ui("本机", "This device") : s.label}
            </h2>
            {(list.error || incomplete || !!recorders?.length || !!activeDevices?.length) && (
              <button type="button" className="link" onClick={list.reload}>
                {ui("刷新", "Refresh")}
              </button>
            )}
          </div>
          <div className="device-list">
            {list.error && <p>{list.error}</p>}
            {incomplete && <p>{ui("无法核对录音设备授权，请刷新重试。", "Could not verify recorder access. Refresh to retry.")}</p>}
            {!list.error && !incomplete && list.data && !recorders?.length && !activeDevices?.length && (
              <p className="empty">{ui("暂无其他已连接设备。", "No other connected devices.")}</p>
            )}
            {recorders?.map(({ id, name, label }) => {
              const isEditing = editing?.kind === "recorder" && editing.id === id;
              return (
                <article key={name} className="device-row">
                  {isEditing ? (
                    <form
                      className="device-rename-form"
                      onSubmit={(e) => {
                        e.preventDefault();
                        const trimmed = editing.value.trim();
                        if (!trimmed) return;
                        action.run(async () => {
                          await c.updateToken(id, { display_name: trimmed });
                          setEditing(null);
                          c.invalidateTargetCache(s.target.id);
                          list.reload();
                          return ui(`已重命名为「${trimmed}」`, `Renamed to ${trimmed}`);
                        });
                      }}
                    >
                      <input
                        value={editing.value}
                        maxLength={64}
                        autoFocus
                        aria-label={ui("设备名称", "Device name")}
                        disabled={action.busy}
                        onChange={(e) => setEditing({ ...editing, value: e.target.value })}
                      />
                      <button type="submit" className="primary" disabled={action.busy || !editing.value.trim()}>
                        {ui("保存", "Save")}
                      </button>
                      <button type="button" disabled={action.busy} onClick={() => setEditing(null)}>
                        {ui("取消", "Cancel")}
                      </button>
                    </form>
                  ) : (
                    <>
                      <div className="device-row-info">
                        <b>{label}</b>
                        <small>{ui("录音设备", "Recorder")}{label !== name && " · " + name}</small>
                      </div>
                      <div className="device-row-actions">
                        <button
                          type="button"
                          disabled={action.busy}
                          onClick={() => setEditing({ kind: "recorder", id, name, value: label })}
                        >
                          {ui("改名", "Rename")}
                        </button>
                        <button
                          type="button"
                          disabled={action.busy}
                          onClick={() => {
                            const device = label === name ? name : `${label} (${name})`;
                            if (confirm(english ? `Revoke access for ${device}? Uploaded recordings remain.` : `撤销「${device}」的授权？已上传的录音保留。`))
                              action.run(async () => {
                                if (!(await c.revokeToken(name)).ok) throw Error();
                                c.invalidateTargetCache(s.target.id);
                                list.reload();
                                return english ? `Revoked access for ${device}` : `已撤销「${device}」的授权`;
                              });
                          }}
                        >
                          {ui("撤销授权", "Revoke access")}
                        </button>
                      </div>
                    </>
                  )}
                </article>
              );
            })}
            {activeDevices?.map((item) => {
              const isEditing = editing?.kind === "device" && editing.id === item.id;
              return (
                <article key={item.id} className="device-row">
                  {isEditing ? (
                    <form
                      className="device-rename-form"
                      onSubmit={(e) => {
                        e.preventDefault();
                        const trimmed = editing.value.trim();
                        if (!trimmed) return;
                        action.run(async () => {
                          await c.renameDevice(item.id, trimmed);
                          setEditing(null);
                          c.invalidateTargetCache(s.target.id);
                          list.reload();
                          return ui(`已重命名为「${trimmed}」`, `Renamed to ${trimmed}`);
                        });
                      }}
                    >
                      <input
                        value={editing.value}
                        maxLength={64}
                        autoFocus
                        aria-label={ui("设备名称", "Device name")}
                        disabled={action.busy}
                        onChange={(e) => setEditing({ ...editing, value: e.target.value })}
                      />
                      <button type="submit" className="primary" disabled={action.busy || !editing.value.trim()}>
                        {ui("保存", "Save")}
                      </button>
                      <button type="button" disabled={action.busy} onClick={() => setEditing(null)}>
                        {ui("取消", "Cancel")}
                      </button>
                    </form>
                  ) : (
                    <>
                      <div className="device-row-info">
                        <b>{item.name}</b>
                        <small>
                          {item.kind === "mobile_management"
                            ? ui("管理设备", "Management device")
                            : item.kind === "mobile_client"
                              ? ui("受限客户端", "Limited client")
                              : item.kind}
                          {item.source_name ? ` · ${item.source_name}` : ""}
                          {item.updated_at ? ` · ${formatLocalTime(item.updated_at)}` : ""}
                        </small>
                      </div>
                      <div className="device-row-actions">
                        <button
                          type="button"
                          disabled={action.busy}
                          onClick={() => setEditing({ kind: "device", id: item.id, value: item.name })}
                        >
                          {ui("改名", "Rename")}
                        </button>
                        <button
                          type="button"
                          disabled={action.busy}
                          onClick={() => {
                            const device = item.source_name && item.source_name !== item.name
                              ? `${item.name} (${item.source_name})` : item.name;
                            const paired = item.id.startsWith("pair:");
                            const message = paired
                              ? ui(`解除「${device}」的配对并撤销访问权限？已上传的记录保留，重新接入需要新链接。`, `Unpair ${device} and revoke access? Uploads remain. A new link is needed to reconnect.`)
                              : ui(`移除设备「${device}」？`, `Remove device ${device}?`);
                            const warning = paired && item.kind === "mobile_management" ? ui(
                              "仅撤销本设备的权限。通过它授权的其他设备和 Agent、发出的未兑换邀请仍有效，需分别撤销或取消。",
                              "Only this device loses access. Its grants to other devices and agents and its unused invites remain valid. Revoke or cancel each separately.",
                            ) : "";
                            if (confirm(warning ? `${message}\n\n${warning}` : message))
                              action.run(async () => {
                                if (!(await c.removeDevice(item.id)).removed)
                                  throw Error(ui("设备已变化，请刷新后核对授权", "Device changed. Refresh and verify access."));
                                c.invalidateTargetCache(s.target.id);
                                list.reload();
                                return (english ? `Removed ${item.name}` : `已移除 ${item.name}`);
                              });
                          }}
                        >
                          {ui("移除", "Remove")}
                        </button>
                      </div>
                    </>
                  )}
                </article>
              );
            })}
          </div>
        </section>
        <CentersPanel s={s} />
        <section className="box settings">
          <h2>
            <Icon name="plus" size={19} />
            {ui("接入新设备", "Connect new device")}
          </h2>
          <div className="typeGrid deviceTypes">
            {purposes.map((p, i) => (
              <button key={p.id} className="typeBtn" onClick={() => choose(p.id)}>
                <Icon name={["monitor-smartphone", "mic", "globe"][i]} size={20} />
                {p.label}
              </button>
            ))}
          </div>
          <button className="line" onClick={() => network()}>
            <div>
              {ui("网络管理", "Network")}{!s.mobile && <small>{ui("其他设备需通过可达地址连接", "Other devices need a reachable address")}</small>}
            </div>
            <Icon name="chevron-right" />
          </button>
          <button className="line" onClick={() => choose("mobile_client")}>
            {ui("管理与兑换配对链接", "Manage and redeem links")}
            <Icon name="chevron-right" />
          </button>
        </section>
      </div>
      {pairing && (
        <Modal
          startAtTop
          paused={visiting}
          title={ui("接入设备", "Connect device")}
          close={() => {
            setEndpoint("");
            choose(undefined);
            list.reload();
          }}
        >
          <div className="legacy">
            <PairingLinksPanel networkSetup={network} visiting={visiting} s={s} initial={pairing} preferred={preferred} setEndpoint={setEndpoint} />
          </div>
        </Modal>
      )}
      <div className="legacy">
        <div>
          <output>{action.message}</output>
        </div>
      </div>
    </>
  );
}
