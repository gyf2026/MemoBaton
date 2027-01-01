import { AgentAccess, useAgentAccess } from "./AgentAccess";
import { ui, english } from "../../shared/src/ui.ts";
import { useState, type ReactNode } from "react";
import { isAgentGrant } from "@memobaton/shared";
import { Logo } from "./Logo";
import { Icon } from "./Visual";
import { accessState, describeTokenVisibility, formatLocalTime, fullLocalTime, type Activity } from "./domain";
import type { Session } from "./session";
import { useAction, useRead } from "./hooks";
import { AccessDialog, CopyButton } from "./AccessControls";
import { type NetworkDone, type NetworkSetup, type AgentHint } from "./AccessNetwork";
import { AgentSetup, routes, availableRoutes, allowsLocalAgent, routeLabel, clientLabel, type Route } from "./AgentSetup";
import { TokenEditPanel, describeSyncPolicy, hasWriteScope } from "./AgentPermissions";
import { localIssuer, LocalOAuth } from "./OAuthSetup";
import { ProfileView } from "./ProfileView";

import "./access.css";
export * from "./AccessNetwork";

export function Agents({
  s,
  network,
  networkPanel,
  networkBack,
  initialRemote = false,
  manage = false,
  onClose,
}: {
  s: Session;
  network: () => void;
  networkBack?: () => void;
  networkPanel?: (done: NetworkDone, setup: NetworkSetup, hint: AgentHint) => ReactNode;
  initialRemote?: boolean;
  manage?: boolean;
  onClose?: () => void;
}) {
  const c = s.client,
    action = useAction();
  const access = useAgentAccess(s, manage);
  const options = useRead(async (a) => {
    const [core, options, projects] = await Promise.all([
      s.network(a),
      c.getConnectionOptions(a),
      manage ? c.listProjects({}, a) : { items: [] },
    ]);
    return { core, options, projects: projects.items };
  }, String(s.viewId));
  const auth = useRead(async (a) => {
    const [tokens, activity] = await Promise.all([c.listTokens(a), c.getAgentActivity(a)]);
    const clients = (manage || !onClose) && tokens.oauth_labels
      ? await c.listOAuthClients(a).catch(() => undefined)
      : undefined;
    return { tokens: tokens.tokens, labels: tokens.oauth_labels, rows: activity.agents as Activity[], clients: clients?.clients };
  }, String(s.viewId), true);
  const routeList = availableRoutes(s);
  const canLocal = allowsLocalAgent(s);
  const defaultRoute = s.mobile
    ? routes[2]
    : !canLocal || initialRemote
      ? routes[networkPanel ? 2 : 1]
      : routes[0];
  const [route, setRoute] = useState<Route | null>(manage && !initialRemote ? null : defaultRoute);
  const [editingId, setEditingId] = useState<number | null>(null);
  const [secret, reveal] = useState(""),
    [secretLabel, setSecretLabel] = useState("");
  const projectList = options.data?.projects || [];
  const opts = options.data?.options;
  const paused = access.data?.enabled === false || opts?.agent_access === false;
  const [revoked, setRevoked] = useState<number[]>([]);
  function refresh() {
    access.reload();
    options.reload();
    auth.reload();
  }
  const resume = ui("Agent 接入已关闭。请到「Agent 管理」开启「允许 Agent 接入」。",
    "Agent access is off. Turn on Allow agent access in Manage agents.");
  const agents = auth.data?.tokens.filter(t => !t.revoked_at && !revoked.includes(t.id) && isAgentGrant(t)) || [];
  const close = () => {
    setRoute(null);
    if (!manage) onClose?.();
    if (manage || !onClose) options.reload();
  };
  return (
    <>
      {!networkBack && (manage || !onClose) && (
        <div className="duo agentManager">
          {manage && <AgentAccess key={s.viewId} s={s} access={access} refresh={refresh} />}
          {auth.error && <p role="alert">{auth.error} <button onClick={refresh}>{ui("重试", "Retry")}</button></p>}
          {!auth.data && !auth.error && <p>{ui("正在读取授权…", "Loading grants…")}</p>}
          {agents.length > 0 && <section className="box settings">
              <h2>
                <Icon name="messages-square" size={19} />
                {ui("已接入的 Agent", "Connected agents")}
                <button className="link" onClick={refresh}>
                  {ui("刷新", "Refresh")}
                </button>
              </h2>
              <small>{s.mobile
                ? ui("仅统计本次服务启动后的记录。", "History since the service last started.")
                : ui("连接与上报记录只覆盖当前服务进程。", "Connection and submission history covers this server process only.")}</small>
              {agents.map((t) => {
                const state = accessState(t, auth.data!.rows);
                const label = t.client === "oauth" && auth.data!.labels?.[t.id];
                const registration = label && auth.data!.clients?.find(cl => cl.token_id === t.id);
                const alias = t.display_name && t.display_name !== t.name ? t.display_name : "";
                const titleLabel = label ? [alias, `OAuth #${t.id}`].filter(Boolean).join(" · ")
                  : alias ? `${alias} (${t.name})` : t.name;
                const reported = label && (label.client_name.replace(/[\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/g, "") || ui("未提供", "Not provided"));
                const reportedLabel = ui("客户端自报", "Self-reported client");
                const callbackLabel = ui("回调域名", "Callback host");
                const revokePrompt = ui("撤销「", "Revoke access for “") + (label ? titleLabel : t.name)
                  + ui("」在当前中心的授权？", "” on this hub?")
                  + (label ? `\n${callbackLabel} · ${label.callback_host}\n${reportedLabel} · \u2068${reported}\u2069\n` : "")
                  + ui("原令牌将无法继续读取或上报。历史记录和已复制的内容会保留。", " The old token loses read and write access. History and copied data remain.");
                const isEditing = editingId === t.id;
                const tokenVis = describeTokenVisibility({
                  scopes: t.scopes,
                  allowedSources: t.allowed_sources,
                  projects: projectList,
                  tokenId: t.id,
                });
                return (
                  <details key={t.id} className="agentDetails">
                    <summary className="line">
                      <Logo name={clientLabel(t.client)} />
                      <div>
                        {titleLabel}
                        {label && <>
                          <small>{reportedLabel} · <bdi>{reported}</bdi></small>
                          <small>{callbackLabel} · <bdi dir="ltr">{label.callback_host}</bdi></small>
                        </>}
                        <small>
                          {!label && `${clientLabel(t.client)} · `}
                          {state.authorized ? ui("已授权", "Authorized") : ui("未确认授权", "Grant unconfirmed")}
                        </small>
                      </div>
                      {state.last
                        ? ui("最近连接 ", "Last connected ") + formatLocalTime(state.last)
                        : ui("等待连接", "Waiting for connection")}
                      <Icon name="chevron-right" size={16} />
                    </summary>
                    <article>
                      <div className="split">
                        <b>{titleLabel}</b>
                        <span
                          className={`tag status-badge ${
                            state.authorized ? "is-active" : "is-off"
                          }`}
                        >
                          {state.authorized ? ui("已授权", "Authorized") : ui("未确认授权", "Grant unconfirmed")}
                        </span>
                      </div>
                      {registration && <small>
                        Client ID · {registration.client_id} · {registration.issuer} · {registration.redirect_uri} · {registration.authorized ? ui("已授权", "Authorized") : ui("待授权", "Pending approval")}
                      </small>}
                      <div className={`visibility-banner ${tokenVis.tone}`} style={{ margin: "8px 0" }}>
                        <div>
                          <strong>
                            {ui("当前对话范围", "Current scope")}：{tokenVis.title}
                          </strong>
                          {t.non_project_visibility && (
                            <small className="inline-muted"> ({t.non_project_visibility})</small>
                          )}
                        </div>
                        <small>{tokenVis.detail}</small>
                      </div>
                      <p title={fullLocalTime(state.last)}>
                        {state.last ? ui("最近连接 ", "Last connected ") + formatLocalTime(state.last) : ui("未观察到连接", "No connection observed")}
                      </p>
                      <small>{t.scopes.join(" · ")}</small>
                      <small>
                        {ui("上报策略：", "Sync policy: ")}
                        {describeSyncPolicy(t.sync_policy, t.scopes)}
                        {hasWriteScope(t.scopes) &&
                          (t.sync_policy?.backfill_pending || t.sync_policy?.schedule_pending) && (
                            <span className="inline-muted">
                              {" · "}
                              {ui("待 Agent 下次连接确认", "pending ack")}
                            </span>
                          )}
                      </small>
                      {Array.isArray(t.allowed_sources) && (
                        <small>
                          {ui("来源限制：", "Sources: ")}
                          {t.allowed_sources.length ? t.allowed_sources.join("、") : ui("空（不返回任何来源）", "Empty (no sources)")}
                        </small>
                      )}
                      {state.observed?.last_report_persisted && (
                        <small title={fullLocalTime(state.observed.last_report_persisted)}>
                          {ui("上报已持久化 ·", "Submission saved ·")} {formatLocalTime(state.observed.last_report_persisted)}
                        </small>
                      )}
                      {state.observed?.last_search_hit && (
                        <small title={fullLocalTime(state.observed.last_search_hit)}>
                          {ui("检索命中 ·", "Search hit ·")} {formatLocalTime(state.observed.last_search_hit)}
                        </small>
                      )}
                      {state.observed?.last_context_returned && (
                        <small title={fullLocalTime(state.observed.last_context_returned)}>
                          {ui("已返回上下文 ·", "Context returned ·")} {formatLocalTime(state.observed.last_context_returned)}
                        </small>
                      )}
                      {state.observed?.client_acknowledged_policy && (
                        <small>{ui("已确认策略 ·", "Policy confirmed ·")} {state.observed.client_acknowledged_policy}</small>
                      )}
                      {!isEditing && (
                        <div className="row">
                          <button
                            onClick={() => setEditingId(t.id)}
                            disabled={!options.data || action.busy}
                          >
                            {ui("编辑", "Edit")}
                          </button>
                          {t.client !== "oauth" && <button
                            disabled={action.busy}
                            onClick={() => {
                              if (confirm((english ? `Rotate the token for ${t.name}? The old token expires immediately.` : `轮换「${t.name}」的访问令牌？旧令牌将立即失效。`)))
                                action.run(async () => {
                                  const res = await c.rotateToken(t.id);
                                  c.invalidateTargetCache(s.target.id);
                                  reveal(res.new_token);
                                  setSecretLabel((english ? `New token generated for ${t.name}. Old token invalidated.` : `「${t.name}」的新令牌已生成，旧令牌已立即失效`));
                                  auth.reload();
                                  return ui("令牌已轮换，请立即保存新令牌", "Token rotated. Save it now.");
                                });
                            }}
                          >
                            {ui("轮换令牌", "Rotate token")}
                          </button>}
                          <button
                            disabled={action.busy}
                            onClick={() => {
                              if (confirm(revokePrompt))
                                action.run(async () => {
                                  if (registration) {
                                    if (!(await c.deleteOAuthClient(registration.client_id)).revoked) throw Error();
                                  } else if (!(await c.revokeToken(t.name)).ok) throw Error();
                                  c.invalidateTargetCache(s.target.id);
                                  setRevoked(ids => [...ids, t.id]);
                                  reveal("");
                                  setSecretLabel("");
                                  auth.reload();
                                  return ui("已撤销「", "Revoked access for “") + t.name + ui("」的授权。可在该客户端移除旧配置。", "”. Remove the old client configuration.");
                                });
                            }}
                          >
                            {ui("撤销授权", "Revoke access")}
                          </button>
                        </div>
                      )}
                      {isEditing && (
                        <TokenEditPanel
                          mobile={s.mobile}
                          token={t}
                          projects={projectList}
                          busy={action.busy}
                          onCancel={() => setEditingId(null)}
                          onSave={async (displayName, scopes, allowedSources, syncPolicy) => {
                            await action.run(async () => {
                              await c.updateToken(t.id, {
                                display_name: displayName || undefined,
                                scopes,
                                ...(allowedSources !== undefined ? { allowed_sources: allowedSources } : {}),
                                sync_policy: syncPolicy,
                              });
                              c.invalidateTargetCache(s.target.id);
                              setEditingId(null);
                              auth.reload();
                              return (english ? `Updated ${t.name}` : `已更新「${t.name}」`);
                            });
                          }}
                        />
                      )}
                    </article>
                  </details>
                );
              })}
              <output aria-live="polite">{action.message}</output>
          </section>}
          {!agents.length && action.message && <output aria-live="polite">{action.message}</output>}
          {paused ? <section className="box settings">
            <p>{ui("Agent 接入已关闭", "Agent access is off")}</p>
            {!route && <LocalOAuth s={s} tokens={agents} paused />}
          </section> : (!manage || access.data?.enabled) && <section className="box settings">
              <h2>
                <Icon name="plus" size={19} />
                {ui("接入新 Agent", "Connect agent")}
              </h2>
              {options.error ? <p role="alert">{options.error} <button onClick={options.reload}>{ui("重试", "Retry")}</button></p>
                : !opts ? <p>{ui("正在读取接入方式…", "Loading connection options…")}</p>
                : routeList.map((r) => (
                <button key={r} className="line" onClick={() => setRoute(r)}>
                  <div>
                    {routeLabel(r, s.mobile)}
                    <small>
                      {
                        [
                          ui("与当前后端在同一台设备上", "On the server device"),
                          ui("其他电脑或私网内的客户端", "Another computer or private client"),
                          ui("需公网 HTTPS", "Requires public HTTPS"),
                        ][routes.indexOf(r)]
                      }
                    </small>
                  </div>
                  <Icon name="chevron-right" size={16} />
                </button>
              ))}
              {!route && canLocal && opts?.oauth === true && (!opts.oauth_issuers || localIssuer(opts)) &&
                <LocalOAuth s={s} tokens={agents} issuer={localIssuer(opts)} />}
          </section>}
          {manage && <ProfileView s={s} />}
        </div>
      )}
      {secret && (
        <AccessDialog title={ui("新令牌", "New token")} busy={false} close={() => reveal("")}>
          <Secret value={secret} label={secretLabel} hide={() => reveal("")} />
        </AccessDialog>
      )}
      {route &&
        (paused || !options.data || !auth.data ? (
          <AccessDialog picker title={ui("接入 Agent", "Connect agent")} busy={false} close={close}>
            {paused ? <p>{resume}</p> : options.error || auth.error ? (
              <p role="alert">
                {options.error || auth.error}
                <button
                  onClick={() => {
                    auth.reload();
                    options.reload();
                  }}
                >
                  {ui("重试", "Retry")}
                </button>
              </p>
            ) : (
              <p>{ui("正在读取接入方式…", "Loading connection options…")}</p>
            )}
          </AccessDialog>
        ) : (
          <AgentSetup
            s={s}
            network={network}
            networkPanel={networkPanel}
            networkBack={networkBack}
            route={route}
            changeRoute={setRoute}
            close={close}
            options={options.data.options}
            external={!!options.data.core.external_access}
            tokens={auth.data.tokens}
            refresh={auth.reload}
          />
        ))}
    </>
  );
}

function Secret({ value, label, hide }: { value: string; label: string; hide: () => void }) {
  return (
    <div className="secret-box">
      <p>{label}{ui("。请保存到客户端的凭据管理器，关闭后无法再次查看。", ". Save in your client’s credential manager. You cannot view it again after closing.")}</p>
      <pre>{value}</pre>
      <CopyButton text={value} label={ui("复制令牌", "Copy token")} />
      <button onClick={hide}>{ui("隐藏", "Hide")}</button>
    </div>
  );
}
