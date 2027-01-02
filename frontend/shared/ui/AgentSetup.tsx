import { ui } from "../../shared/src/ui.ts";
import { useRef, useState, type ReactNode } from "react";
import {
  backendAddressKind,
  buildAgentSetupUrl,
  filterGroupCenterAddresses,
  type ConnectionOptions,
  type GroupAgentRecord,
  type GroupCenterEndpoint,
  type RenderedClientConfig,
  type TokenRecord,
  type TokenSyncPolicy,
} from "@memobaton/shared";
import { Logo } from "./Logo";
import { Icon } from "./Visual";
import { LAN_WARNING, advertised, isLocalHubTarget } from "./domain";
import type { Session } from "./session";
import { useAction, useRead } from "./hooks";
import { AccessDialog } from "./AccessControls";
import { confirmedNetwork, publicCandidate, type NetworkDone, type NetworkSetup, type NetworkResult, type AgentHint } from "./AccessNetwork";
import {
  CategoryMatrix,
  DEFAULT_TOKEN_SYNC_POLICY,
  SyncPolicyEditor,
  Usage,
  agentPresets,
  describeSyncPolicy,
} from "./AgentPermissions";
import { OAuthClientsPanel, supportsIssuer, localIssuer } from "./OAuthSetup";
import { IssuedSetup, ConfigPreview, skillId } from "./ClientConfig";

export const routes = [ui("本机", "Local"), ui("非本地", "Remote"), ui("云端个人助理", "Cloud assistant")] as const;
export type Route = (typeof routes)[number];
type PendingClient = { id: string; label: string };
export const mobileRoutes = [routes[2], routes[1]];
export function availableRoutes(s: Session): readonly Route[] {
  if (s.mobile) return mobileRoutes;
  return isLocalHubTarget(s.target, false) ? routes : [routes[1], routes[2]];
}
export function allowsLocalAgent(s: Session): boolean {
  return availableRoutes(s).includes(routes[0]);
}
export const routeLabel = (r: Route, mobile: boolean) =>
  mobile && r === routes[1] ? ui("其他终端 Agent", "Agents on other devices") : r;
const labels: Record<string, string> = {
  codex: "Codex",
  cursor: "Cursor",
  claude_code: "Claude Code",
  claude_desktop: "Claude Desktop",
  kiro: "Kiro",
  windsurf: "Windsurf",
  openclaw: "OpenClaw",
  skill_http: ui("仅支持 Skill 的 Agent", "Skill-only agent"),
  mcp: ui("其他 MCP 客户端", "Other MCP clients"),
};
export const clientLabel = (id: string) => (Object.hasOwn(labels, id) ? labels[id] : id);

export function AgentSetup({
  s,
  network,
  networkPanel,
  networkBack,
  route,
  changeRoute,
  close,
  options,
  external,
  tokens,
  groupAgents,
  initialAgentId,
  refresh,
}: {
  s: Session;
  network: () => void;
  networkBack?: () => void;
  networkPanel?: (done: NetworkDone, setup: NetworkSetup, hint: AgentHint) => ReactNode;
  route: Route;
  changeRoute: (route: Route) => void;
  close: () => void;
  options: ConnectionOptions;
  external: boolean;
  tokens: TokenRecord[];
  groupAgents?: GroupAgentRecord[];
  initialAgentId?: string;
  refresh: () => void;
}) {
  const activeGroupAgents = (groupAgents || []).filter((g) => g.status !== "revoked");
  const [selectedAgentId, setSelectedAgentId] = useState<string>(() => initialAgentId || "");
  const selectedGroupAgent = activeGroupAgents.find((g) => g.agent_id === selectedAgentId);
  const c = s.client,
    action = useAction();
  const [selectedScopes, setSelectedScopes] = useState<string[]>(() =>
    selectedGroupAgent ? [...selectedGroupAgent.scopes] : [...agentPresets[0].scopes],
  );
  const [syncPolicy, setSyncPolicy] = useState<TokenSyncPolicy>(() =>
    selectedGroupAgent?.sync_policy
      ? {
          ...selectedGroupAgent.sync_policy,
          schedule_times: [...(selectedGroupAgent.sync_policy.schedule_times || [])],
        }
      : {
          ...DEFAULT_TOKEN_SYNC_POLICY,
          schedule_times: [...DEFAULT_TOKEN_SYNC_POLICY.schedule_times],
        },
  );
  const [client, pick] = useState("");
  const [display, setDisplay] = useState("");
  const [transport, via] = useState("");
  const [dismissed, dismiss] = useState(false);
  const hint: AgentHint = text => !dismissed && (
    <span className="agentHint">
      <span role="status">{text}</span>
      <button type="button" aria-label={ui("关闭接入提示", "Dismiss setup hint")} onClick={() => dismiss(true)}>×</button>
    </span>
  );
  const remote = route !== routes[0];
  const cloud = route === routes[2];
  const [configuring, configure] = useState<{ setup: NetworkSetup; pending?: PendingClient }>();
  const visit = useRef<HTMLFieldSetElement>(null);
  const [oauthOpen, setOauthOpen] = useState(false);
  const [capabilities, setCapabilities] = useState(options);
  const oauthAction = useAction();
  function collapseOAuth() {
    setOauthOpen(false);
    oauthAction.clear();
  }
  const [available, setAvailable] = useState(external);
  const [selected, select] = useState("");
  const localInstanceId = s.target.instanceId ?? "";
  const [selectedHubId, setSelectedHubId] = useState<string>(localInstanceId);
  const [selectedRemoteUrl, setSelectedRemoteUrl] = useState<string>("");
  const groupCenters: GroupCenterEndpoint[] = Array.isArray(capabilities.group_centers)
    ? capabilities.group_centers
    : [];
  const chosenOtherHub = remote
    ? groupCenters.find((gc) => !gc.is_local && gc.instance_id === selectedHubId)
    : undefined;
  const otherHubAddrs = chosenOtherHub ? filterGroupCenterAddresses(chosenOtherHub, cloud) : [];
  const otherHubUrl =
    otherHubAddrs.find((a) => a.url === selectedRemoteUrl)?.url || otherHubAddrs[0]?.url || "";
  const usable = (url: string) => !cloud || publicCandidate(url, s);
  const address = s.addresses.includes(selected) && usable(selected) ? selected : s.addresses.find(usable) || "";
  function configureNetwork(setup: NetworkSetup = cloud ? "https" : "network", pending?: PendingClient) {
    if (networkPanel) { action.clear(); configure({ setup, pending }); }
    network();
  }
  function resume(result?: NetworkResult) {
    const panel = visit.current;
    if (!result || !panel || (configuring?.setup === "funnel" && result.method !== "funnel")) return;
    action.run(async () => {
      setAvailable(false);
      if (!(await confirmedNetwork(s, result, cloud)))
        return ui("中心尚未确认该地址或外部接入，请检查网络设置。", "Hub has not confirmed this URL or external access. Check network settings.");
      const updated = await c.getConnectionOptions();
      if (visit.current !== panel) return;
      setCapabilities(updated);
      setAvailable(true);
      select(result.url);
      if (configuring?.pending) selectClient(configuring.pending.id, configuring.pending.label);
      show(undefined);
      networkBack?.();
    });
  }
  const [name, rename] = useState("");
  const [preview, show] = useState<RenderedClientConfig>();
  const [issued, setIssued] = useState<{ name: string; token: string }>();
  const clients = capabilities.clients.filter(
    (x) =>
      (x.id === skillId ? capabilities.skill_http : capabilities.mcp_http) === true &&
      (!remote || x.transports.includes("http")),
  );
  const native = clients.filter((x) => x.id !== skillId);
  const skill = clients.find((x) => x.id === skillId);
  // Generic clients need only the server-validated endpoint, never another client's config.
  const generic = native.find((x) => x.transports.includes("http"));
  const isGeneric = client === "mcp";
  const info = isGeneric ? generic : clients.find((x) => x.id === client);

  const valid = !remote || (s.addresses.includes(address) && s.probes.get(address) !== ui("实例不匹配", "Hub mismatch"));
  const canIssue = valid && (!remote || available);
  const probe = s.probes.get(address);
  const serverTailscale = useRead(async signal => {
    if (!remote || !address || s.tailscale || networkBack || backendAddressKind(address) !== "https") return;
    const { tailscale } = await c.getNetworkStatus(signal);
    if (tailscale.logged_in) return tailscale;
  }, JSON.stringify([route, backendAddressKind(address), !!networkBack]));
  const ts = serverTailscale.data;
  const funnels = ts?.funnel_enabled ? advertised(ts.funnel_urls) : [];
  const isFunnel = (url: string) => url === s.tailscale?.funnelAddress || funnels.includes(url);
  const hasFunnel = available && s.addresses.some(u => usable(u) && isFunnel(u) && s.probes.get(u) !== ui("实例不匹配", "Hub mismatch"));
  // Configuration only. A matching Funnel URL does not prove external reachability.
  const configured = canIssue && !!address && (!probe || probe === ui("当前浏览器可达 · 实例一致", "Reachable · Hub verified")) &&
    (isFunnel(address) || (!cloud && (s.tailscale?.privateAddress === address || advertised(ts?.serve_urls ?? []).includes(address))));
  const method = remote || isGeneric ? "http" : transport || info?.default_transport;
  const selectClient = (id: string, label: string) => {
    setDisplay(label);
    const base = selectedGroupAgent
      ? `${selectedGroupAgent.display_name || selectedGroupAgent.name} · ${routeLabel(route, s.mobile)}`
      : (id === skillId && label === clientLabel(skillId) ? "Skill" : label) + (remote ? " · " + routeLabel(route, s.mobile) : "");
    let next = base;
    for (let i = 2; tokens.some((t) => t.name === next); i++) next = base + " · " + i;
    if (selectedGroupAgent) {
      setSelectedScopes([...selectedGroupAgent.scopes]);
      setSyncPolicy(
        selectedGroupAgent.sync_policy
          ? {
              ...selectedGroupAgent.sync_policy,
              schedule_times: [...(selectedGroupAgent.sync_policy.schedule_times || [])],
            }
          : {
              ...DEFAULT_TOKEN_SYNC_POLICY,
              schedule_times: [...DEFAULT_TOKEN_SYNC_POLICY.schedule_times],
            },
      );
    } else {
      // Returning to the picker starts a separate authorization, never carry
      // over a previous client's administrator or cross-source grant.
      setSelectedScopes([...agentPresets[0].scopes]);
      setSyncPolicy({
        ...DEFAULT_TOKEN_SYNC_POLICY,
        schedule_times: [...DEFAULT_TOKEN_SYNC_POLICY.schedule_times],
      });
    }
    rename(next);
    pick(id);
    via("");
    show(undefined);
  };
  function start(id: string, label: string) {
    collapseOAuth();
    // A cancelled network visit must leave the picker untouched.
    if (cloud && !canIssue && networkPanel) configureNetwork("https", { id, label });
    else selectClient(id, label);
  }
  const choice = (id: string, label = clientLabel(id)) => (
    <button type="button" className="pick" key={label} onClick={() => start(id, label)}>
      <Logo name={label} />
      <span>{label}</span>
      {label !== clientLabel(id) && <small>{id === skillId ? "Skill" : "MCP"}</small>}
      <Icon name="chevron-right" size={16} />
    </button>
  );
  if (networkBack && networkPanel)
    return (
      <fieldset ref={visit} className="networkVisit" disabled={action.busy}>
        {action.message && <output role="status">{action.message}</output>}
        {networkPanel(resume, configuring?.setup || "network", hint)}
      </fieldset>
    );
  const issuer = remote ? (backendAddressKind(address) === "https" ? new URL(address).origin : "") : localIssuer(capabilities);
  const oauthProblem = capabilities.mcp_http !== true
    ? ui("此中心的 MCP 服务不可用。", "MCP is unavailable on this hub.")
    : !issuer || (remote && address !== issuer + "/mcp")
      ? ui("选择 HTTPS 根地址，例如 https://hub.example.org，不能带子路径。", "Select an HTTPS origin such as https://hub.example.org without a path.")
      : !canIssue
        ? ui("请核对中心身份并开启外部访问。", "Verify the hub and enable external access.")
        : !supportsIssuer(capabilities, issuer)
          ? ui("中心未对此地址启用 OAuth。请检查令牌校验及中心公布的 HTTPS 地址。", "OAuth is unavailable here. Check token enforcement and the HTTPS origins published by the hub.")
          : "";
  const oauthRow = <>
    <button type="button" className="pick oauthRow" aria-expanded={oauthOpen}
      disabled={oauthAction.busy} onClick={() => oauthOpen ? collapseOAuth() : setOauthOpen(true)}>
      <span>OAuth MCP
        <small>{oauthProblem || (remote ? ui("复制地址，在浏览器确认授权", "Copy URL and approve in your browser") : ui("手动登记 Client ID · PKCE S256", "Preset Client ID · PKCE S256"))}</small>
      </span>
      <Icon name="chevron-right" size={16} />
    </button>
    {oauthOpen && (oauthProblem ? <div className="oauthSetup">
      <p>{cloud
        ? ui("云端助理需要公网可达的 HTTPS 根地址。", "Cloud assistants need a publicly reachable HTTPS origin.")
        : ui("请使用客户端可访问的 HTTPS 根地址。局域网 HTTP 可用普通 MCP。", "Choose a reachable HTTPS origin. Use Standard MCP for LAN HTTP.")}</p>
      {capabilities.mcp_http === true && <button className="link" onClick={() => configureNetwork("https")}>
        {ui("去配置网络接入", "Configure network")}
      </button>}
    </div> : <OAuthClientsPanel key={JSON.stringify([s.viewId, issuer])} s={s} tokens={tokens} issuer={issuer} action={oauthAction} />)}
  </>;
  if (!info)
    return (
      <AccessDialog picker key="pick" title={ui("接入 Agent", "Connect agent")} busy={action.busy || oauthAction.busy} close={close}>
        <fieldset disabled={oauthAction.busy} className="pickerControls">
        <div className="filters">
          {availableRoutes(s).map((r) => (
            <button
              key={r}
              className={route === r ? "active" : ""}
              aria-pressed={route === r}
              onClick={() => { collapseOAuth(); changeRoute(r); }}
            >
              {routeLabel(r, s.mobile)}
            </button>
          ))}
        </div>
        <h3>
          {ui("当前后端 ·", "Current server ·")} {s.label}{" · "}
          {cloud ? ui("仅限公网 HTTPS / Funnel", "Public HTTPS / Funnel only") : remote ? ui("使用局域网、私网或 HTTPS 接入点", "Use LAN, private, or HTTPS endpoint") : ui("请选择客户端，浏览器无法自动检测本机软件", "Choose a client. Browsers cannot detect installed apps.")}
        </h3>
        {activeGroupAgents.length > 0 && (
          <label>
            {ui("Agent 授权身份", "Agent identity")}
            <select
              aria-label={ui("Agent 授权身份", "Agent identity")}
              value={selectedAgentId}
              onChange={(e) => {
                const nextId = e.target.value;
                setSelectedAgentId(nextId);
                const found = activeGroupAgents.find((g) => g.agent_id === nextId);
                if (found) {
                  setSelectedScopes([...found.scopes]);
                  setSyncPolicy(
                    found.sync_policy
                      ? {
                          ...found.sync_policy,
                          schedule_times: [...(found.sync_policy.schedule_times || [])],
                        }
                      : {
                          ...DEFAULT_TOKEN_SYNC_POLICY,
                          schedule_times: [...DEFAULT_TOKEN_SYNC_POLICY.schedule_times],
                        },
                  );
                } else {
                  setSelectedScopes([...agentPresets[0].scopes]);
                  setSyncPolicy({
                    ...DEFAULT_TOKEN_SYNC_POLICY,
                    schedule_times: [...DEFAULT_TOKEN_SYNC_POLICY.schedule_times],
                  });
                }
              }}
            >
              <option value="">{ui("新建独立 Agent 身份", "Create new Agent identity")}</option>
              {activeGroupAgents.map((g) => (
                <option key={g.agent_id} value={g.agent_id}>
                  {ui("复用已有权限 · ", "Reuse existing grant · ")}{g.display_name || g.name}
                </option>
              ))}
            </select>
          </label>
        )}
        {remote && groupCenters.length > 1 && (
          <label>
            {ui("目标记忆中心", "Target memory hub")}
            <select
              aria-label={ui("目标记忆中心", "Target memory hub")}
              value={selectedHubId}
              onChange={(e) => {
                collapseOAuth();
                setSelectedHubId(e.target.value);
                setSelectedRemoteUrl("");
              }}
            >
              {groupCenters.map((gc) => {
                const addrs = filterGroupCenterAddresses(gc, cloud);
                const statusTag = !gc.online
                  ? ui("离线", "Offline")
                  : addrs.length
                    ? cloud
                      ? ui("支持公网", "Public ready")
                      : ui("在线", "Online")
                    : cloud
                      ? ui("仅私网/局域网", "Private/LAN only")
                      : ui("无远程入口", "No remote endpoint");
                return (
                  <option key={gc.instance_id} value={gc.instance_id}>
                    {(gc.display_name || gc.instance_id.slice(0, 8)) + (gc.is_local ? ui("（当前中心）", " (this hub)") : "") + " · " + statusTag}
                  </option>
                );
              })}
            </select>
          </label>
        )}
        {chosenOtherHub ? (
          <div className="llm-card" style={{ marginTop: 8, display: "grid", gap: 8 }}>
            <b>{ui("前往目标中心完成授权：", "Authorize on target hub: ")}{chosenOtherHub.display_name || chosenOtherHub.instance_id.slice(0, 8)}</b>
            <small>{ui("实例：", "Instance: ")}{chosenOtherHub.instance_id}</small>
            <small>
              {chosenOtherHub.online ? ui("状态：在线", "Status: Online") : ui("状态：离线", "Status: Offline")}
            </small>
            {otherHubAddrs.length > 0 ? (
              <>
                <label>
                  {ui("目标中心入口地址", "Target hub endpoint")}
                  <select
                    aria-label={ui("目标中心入口地址", "Target hub endpoint")}
                    value={otherHubUrl}
                    onChange={(e) => setSelectedRemoteUrl(e.target.value)}
                  >
                    {otherHubAddrs.map((a) => {
                      const lbl =
                        a.kind === "tailscale_funnel"
                          ? "Tailscale Funnel"
                          : a.kind === "tailscale_private"
                            ? ui("Tailscale 私网", "Private Tailscale")
                            : a.kind === "lan_http"
                              ? ui("局域网 HTTP", "LAN HTTP")
                              : "HTTPS";
                      return (
                        <option key={a.url} value={a.url}>
                          {lbl} · {a.url}
                        </option>
                      );
                    })}
                  </select>
                </label>
                <small>
                  {ui(
                    "将在目标中心打开 Agent 接入页面，复用其原有登录、配对与配置生成能力。",
                    "Opens Agent setup on the target hub, reusing its existing sign-in, pairing, and config generation.",
                  )}
                </small>
                <div className="row" style={{ margin: 0, flexWrap: "wrap" }}>
                  <a
                    className="primary"
                    href={buildAgentSetupUrl(otherHubUrl, cloud ? "cloud" : "remote", selectedAgentId || undefined)}
                    target="_blank"
                    rel="noreferrer"
                    style={{ textDecoration: "none", display: "inline-flex", alignItems: "center", justifyContent: "center" }}
                  >
                    {ui("前往目标中心授权并生成配置", "Open target hub to authorize")}
                  </a>
                  <button
                    type="button"
                    onClick={() => {
                      setSelectedHubId(localInstanceId);
                      setSelectedRemoteUrl("");
                    }}
                  >
                    {ui("切回当前中心", "Back to current hub")}
                  </button>
                </div>
              </>
            ) : (
              <>
                <small className="warn-text">
                  {cloud
                    ? ui("该中心暂未开启公网 HTTPS 或 Tailscale Funnel 入口，无法供云端个人助理接入。", "This hub has no public HTTPS or Tailscale Funnel endpoint for cloud assistants.")
                    : ui("该中心暂无可用的非回环入口。", "This hub has no reachable remote endpoint.")}
                </small>
                <button
                  type="button"
                  onClick={() => {
                    setSelectedHubId(localInstanceId);
                    setSelectedRemoteUrl("");
                  }}
                >
                  {ui("切回当前中心", "Back to current hub")}
                </button>
              </>
            )}
          </div>
        ) : (
          <>
            {remote && (
              <>
                <label>
                  {s.mobile ? ui("远程地址", "Remote address") : ui("接入方式", "Connection method")}
                  <select aria-label={ui("远程地址", "Remote address")} value={address} onChange={(e) => {
                    if (e.target.value.startsWith("setup:")) configureNetwork(e.target.value.slice(6) as NetworkSetup);
                    else { collapseOAuth(); select(e.target.value); }
                  }}>
                    {!address && <option value="" disabled>{s.mobile ? ui("请选择地址", "Choose an address") : ui("请选择接入方式", "Choose an access method")}</option>}
                    {s.addresses.filter(u => !cloud || publicCandidate(u, s)).map(u => (
                      <option key={u} value={u} disabled={s.probes.get(u) === ui("实例不匹配", "Hub mismatch")}>
                        {backendAddressKind(u) === "lan-http" ? ui("局域网 HTTP", "LAN HTTP") : cloud && hasFunnel && isFunnel(u) ? "Tailscale Funnel" : u === s.tailscale?.privateAddress ? ui("Tailscale 私网", "Private Tailscale") : "HTTPS"} · {u}
                      </option>
                    ))}
                    {cloud && !hasFunnel &&
                      <option value="setup:funnel">{ui("Tailscale Funnel · 去配置", "Tailscale Funnel · Set up")}</option>}
                    {!cloud && !s.addresses.some(u => backendAddressKind(u) === "lan-http") &&
                      <option value="setup:lan">{ui("局域网 HTTP · 去配置", "LAN HTTP · Set up")}</option>}
                    {!cloud && s.tailscale && !s.tailscale.privateAddress &&
                      <option value="setup:private">{ui("Tailscale 私网 · 去配置", "Private Tailscale · Set up")}</option>}
                    {!cloud && networkPanel && !s.tailscale &&
                      <option value="setup:private">{ui("Tailscale 私网 · 查看状态", "Private Tailscale · View status")}</option>}
                    {(networkPanel || !s.addresses.some(u => publicCandidate(u, s))) &&
                      <option value="setup:https">{ui("公网 HTTPS · 去配置", "Public HTTPS · Set up")}</option>}
                  </select>
                </label>
                {!configured && <p>
                  {backendAddressKind(address) === "lan-http" && <span className="warn-text">{LAN_WARNING} </span>}
                  {cloud && !s.mobile && <strong>{ui("请确认云端助理能从公网访问此地址。", "Verify public reachability from the cloud assistant. ")}</strong>}
                  {!address
                    ? ui("尚未配置可用的远程地址", "No usable remote address configured")
                    : s.probes.get(address) === ui("实例不匹配", "Hub mismatch")
                      ? ui("实例不匹配", "Hub mismatch")
                      : !available
                        ? ui("当前后端未声明外部访问，只能预览配置", "External access unconfirmed. Preview only.")
                        : s.probes.get(address) || ui("尚未验证可达性", "Reachability unverified")}
                  <button type="button" className="link" onClick={() => configureNetwork()}>
                    {ui("去配置网络接入", "Configure network")}
                  </button>
                </p>}
              </>
            )}
            {remote && !cloud && !canIssue && hint(ui("优先选择局域网或私网。如果客户端在公网，再选 HTTPS。", "Choose LAN or private access. Select public HTTPS only if needed."))}
            {s.mobile ? (
              <div className="picks accessMethods">
                <button className="pick" disabled={!generic} onClick={() => start("mcp", "MCP")}>
                  <span>{ui("普通 MCP 接入", "Standard MCP")}
                    <small>{ui("示例 · ", "Examples · ")}{cloud ? "Muse, Dots, Today" : native.map(x => clientLabel(x.id)).join(", ") || "Codex, Cursor"}
                      {" · "}{generic ? ui("需支持 Streamable HTTP 和 Bearer 令牌", "Requires Streamable HTTP and Bearer tokens") : ui("MCP 已停用或不可用", "MCP unavailable")}</small>
                  </span>
                  {generic && <Icon name="chevron-right" size={16} />}
                </button>
                <button className="pick" disabled={!skill} onClick={() => start(skillId, "Skill")}>
                  <span>{ui("Skill 接入", "Skill")}
                    <small>{ui("示例 · ", "Examples · ")}{cloud ? ui("小豆", "Bean") : "Codex, Claude Code"}
                      {" · "}{skill ? ui("需支持 HTTP POST 和 Bearer 令牌", "Requires HTTP POST and Bearer tokens") : ui("Skill 已停用或不可用", "Skill unavailable")}</small>
                  </span>
                  {skill && <Icon name="chevron-right" size={16} />}
                </button>
              </div>
            ) : (
              <>
                <small>{ui("以下为软件示例。HTTP 接入需支持 Bearer 令牌，MCP 使用 Streamable HTTP，Skill 使用 HTTP POST。", "Example clients only. HTTP setup requires Bearer tokens with Streamable HTTP for MCP or HTTP POST for Skill.")}</small>
                <div className="picks">
                  {cloud ? (
                    <>
                      {generic && ["Muse", "Dots", "Today"].map((label) => choice("mcp", label))}
                      {skill && choice(skill.id, ui("小豆", "Bean"))}
                    </>
                  ) : native.map((x) => choice(x.id))}
                </div>
                <div className="generic">
                  {generic && choice("mcp", ui("其他 MCP 客户端", "Other MCP clients"))}
                  {skill && choice(skill.id)}
                </div>
              </>
            )}
          </>
        )}
        </fieldset>
        {!chosenOtherHub && (remote || issuer) && oauthRow}
        {!chosenOtherHub && !clients.length && <p>{ui("此中心暂无可用接入方式。", "No connection methods are available on this hub.")}</p>}
      </AccessDialog>
    );
  const sameScopeSet = (a: string[], b: string[]) => a.length === b.length && a.every((x) => b.includes(x));
  const currentPreset = agentPresets.find((p) => sameScopeSet(selectedScopes, p.scopes))?.id || "custom";
  const range = selectedScopes.join(" · ");
  const guidance = "3. " + [
    agentPresets.find((p) => p.id === currentPreset)?.label || ui("自定义 4 类目权限", "Custom category permissions"),
    range,
    ui("以当前 allowed_tools 和 categories 为准。", "Follow the current allowed_tools and categories."),
    selectedScopes.includes("project:write") && ui("仅上报获准的 turn.user 和公开 turn.reply，不含推理过程。", "Submit only authorized turn.user and public turn.reply without private reasoning."),
  ].filter(Boolean).join(" · ");
  const isSkill = client === skillId;
  const protocol = isSkill ? "Skill · HTTP" : "MCP · " + (method === "stdio" ? "stdio" : "HTTP");
  const loadConfig = () =>
    c.renderConnectionConfig({
      client: info.id,
      transport: method,
      url: remote ? address : undefined,
    });
  const duplicate = tokens.some((t) => t.name === name.trim());
  const finish = () => {
    setIssued(undefined);
    show(undefined);
    close();
    if (issued) refresh();
  };
  if (!issued && cloud && !canIssue)
    return (
      <AccessDialog title={display} close={close} busy={action.busy}>
        <p>{ui("请先配置公网可访问的 HTTPS 地址。", "Set up a publicly reachable HTTPS endpoint first.")}</p>
        {!s.mobile && hint(ui("点「去配置网络接入」，确认地址后返回此处。", "Choose Configure network, confirm the URL and return here."))}
        <button className="primary" onClick={() => configureNetwork()}>{ui("去配置网络接入", "Configure network")}</button>
        <button onClick={() => pick("")}>{s.mobile ? ui("返回选择方式", "Back to methods") : ui("返回选择客户端", "Back to client selection")}</button>
      </AccessDialog>
    );
  if (issued && preview) {
    return (
      <AccessDialog key="issued" title={issued.name + ui(" · 配置客户端", " · Configure client")} busy={false} close={finish}>
        <IssuedSetup guidance={guidance} issued={issued} preview={preview} generic={isGeneric} display={display} />
        <footer>
          <button className="primary" onClick={finish}>
            {ui("完成", "Done")}
          </button>
        </footer>
      </AccessDialog>
    );
  }
  return (
    <AccessDialog key="grant" title={display + ui(" 接入", " setup")} busy={action.busy} close={close} grant>
      <div className="grantLayout">
        <fieldset className="grantFields" disabled={action.busy}>
          {selectedGroupAgent ? (
            <div className="scope-editor" style={{ display: "grid", gap: 6 }}>
              <h3>{ui("沿用的组内授权", "Inherited group grant")}</h3>
              <small>
                {ui("Agent 身份：", "Agent identity: ")}
                <strong>{selectedGroupAgent.display_name || selectedGroupAgent.name}</strong>
              </small>
              <small>
                {ui("权限范围：", "Scopes: ")}
                {selectedGroupAgent.scopes.join(" · ")}
              </small>
              {Array.isArray(selectedGroupAgent.allowed_sources) && (
                <small>
                  {ui("来源限制：", "Sources: ")}
                  {selectedGroupAgent.allowed_sources.length
                    ? selectedGroupAgent.allowed_sources.join("、")
                    : ui("空（不返回任何来源）", "Empty (no sources)")}
                </small>
              )}
              <small>
                {ui("上报策略：", "Sync policy: ")}
                {describeSyncPolicy(selectedGroupAgent.sync_policy ?? undefined, selectedGroupAgent.scopes)}
              </small>
              <small className="inline-muted">
                {ui(
                  "将沿用已有 Agent 的权限与上报策略；如需修改请在 Agent 管理页统一编辑。",
                  "This endpoint inherits the existing Agent's permissions and sync policy. Edit them from Agent management.",
                )}
              </small>
            </div>
          ) : (
            <div className="scope-editor">
              <h3>{ui("使用方式", "Usage")}</h3>
              <Usage
                current={currentPreset}
                choose={(p) => {
                  setSelectedScopes([...p.scopes]);
                }}
              />
              <h3>{ui("按类目权限", "Category permissions")}</h3>
              <CategoryMatrix scopes={selectedScopes} onChange={setSelectedScopes} />
              <SyncPolicyEditor
                scopes={selectedScopes}
                value={syncPolicy}
                onChange={setSyncPolicy}
                disabled={action.busy}
              />
            </div>
          )}
          <h3>{ui("客户端配置", "Client configuration")}</h3>
          <label>
            {ui("连接协议", "Protocol")}
            <select
              value={method}
              onChange={(e) => {
                via(e.target.value);
                show(undefined);
              }}
            >
              {info.transports
                .filter((t) => !(remote || isGeneric) || t === "http")
                .map((t) => (
                  <option key={t} value={t}>
                    {isSkill ? "Skill" : "MCP"} · {t === "http" ? "HTTP" : "stdio"}
                  </option>
                ))}
            </select>
          </label>
          <label>
            {ui("接入名称", "Connection name")}
            <input
              placeholder={ui("授权名称", "Grant name")}
              autoComplete="off"
              value={name}
              maxLength={48}
              onChange={(e) => rename(e.target.value)}
            />
          </label>
          {duplicate && <p role="alert">{ui("接入名称已使用，请换一个名称。", "Connection name taken. Choose another.")}</p>}
          <button
            disabled={!valid}
            className="link"
            onClick={() =>
              action.run(async () => {
                show(await loadConfig());
              })
            }
          >
            {ui("生成配置预览", "Preview configuration")}
          </button>
          {preview && <ConfigPreview guidance={guidance} preview={preview} name={name.trim()} isGeneric={isGeneric} />}
        </fieldset>
        <aside className="grantSide">
          <div className="who">
            <Logo name={display} />
            <b>{display}</b>
          </div>
          <small>
            {s.label} · {routeLabel(route, s.mobile)}
          </small>
          <h3>{ui("本次授权", "This grant")}</h3>
          <div aria-live="polite" data-testid="effective-visibility-banner">
            <small>{ui("使用方式", "Usage")}</small>
            <p>
              {selectedGroupAgent
                ? ui("沿用已有授权", "Inherited grant")
                : agentPresets.find((p) => p.id === currentPreset)?.label ||
                  ui("自定义 4 类目权限", "Custom category permissions")}
            </p>
            <small>{ui("共享范围", "Shared data")}</small>
            <p>{range}</p>
            <small>{ui("上报策略", "Sync policy")}</small>
            <p>{describeSyncPolicy(syncPolicy, selectedScopes)}</p>
            <small>{ui("连接", "Connect")}</small>
            <p>
              {protocol} {ui("· 手动配置", "· Manual setup")}
              {remote && (
                <>
                  <br />
                  {isSkill ? preview?.api_base_url || address.replace(/\/mcp$/, "/api/skill") : address}
                  {backendAddressKind(address) === "lan-http" && <small className="warn-text">{LAN_WARNING}</small>}
                </>
              )}
            </p>
            {remote && !configured && (!canIssue || networkPanel) && (
              <div>
                {canIssue && <small>{probe || ui("请从客户端确认地址可达。", "Verify reachability from your client.")}</small>}
                {!canIssue && hint(ui("先配置客户端可达的地址，私网可用时无需公网。", "Set up a reachable URL. Private MCP does not require public access."))}
                {(!canIssue || cloud) && <button className="link" disabled={action.busy} onClick={() => configureNetwork()}>
                  {ui("去配置网络接入", "Configure network")}
                </button>}
                {!cloud && networkPanel && <button className="link" disabled={action.busy} onClick={() => configureNetwork("https")}>
                  {ui("配置公网 HTTPS", "Set up public HTTPS")}
                </button>}
              </div>
            )}
          </div>
          <output className="error">{action.message}</output>
        </aside>
      </div>
      {remote && canIssue && !action.busy && !duplicate && name.trim() &&
        hint(s.mobile ? ui("授权前请核对地址和权限。", "Check the URL and permissions before authorizing.") : ui("核对地址和权限，再点「授权并生成配置」。", "Check the URL and access, then tap Authorize and generate."))}
      <footer>
        <button className="link" disabled={action.busy} onClick={() => pick("")}>
          {s.mobile ? ui("返回选择方式", "Back to methods") : ui("返回选择客户端", "Back to client selection")}
        </button>
        <button disabled={action.busy} onClick={close}>
          {ui("取消", "Cancel")}
        </button>
        <button
          className="primary"
          disabled={action.busy || !canIssue || !name.trim() || duplicate || !selectedScopes.length}
          onClick={() =>
            action.run(async () => {
              const [config, current] = await Promise.all([loadConfig(), c.getConnectionOptions()]);
              if ((isSkill ? current.skill_http : current.mcp_http) !== true)
                return ui("当前接入协议已停用，请重新选择接入方式。", "Protocol disabled. Choose another connection method.");
              if (remote) {
                const core = await s.network();
                if (
                  !core.external_access ||
                  (cloud && !publicCandidate(address, s)) ||
                  !s.addresses.includes(address) ||
                  s.probes.get(address) === ui("实例不匹配", "Hub mismatch")
                )
                  return ui("远程地址或网络状态已变化，请重新选择接入方式。", "Address or network changed. Select a connection method again.");
              }
              const result = await c.createToken(
                selectedAgentId
                  ? {
                      client,
                      name: name.trim(),
                      scopes: [],
                      agent_id: selectedAgentId,
                    }
                  : {
                      client,
                      name: name.trim(),
                      scopes: selectedScopes,
                      sync_policy: syncPolicy,
                    },
              );
              if (!result.ok || !result.token) throw Error();
              c.invalidateTargetCache(s.target.id);
              show(config);
              setIssued({ name: result.name, token: result.token });
            })
          }
        >
          {action.busy ? ui("处理中…", "Processing…") : ui("授权并生成配置", "Authorize and generate")}
        </button>
      </footer>
    </AccessDialog>
  );
}
