import { ui } from "../../shared/src/ui.ts";
import { useRef, useState } from "react";
import { backendAddressKind, isAgentGrant, oauthScopesAllowed } from "@memobaton/shared";
import type { ConnectionOptions, RegisterOAuthClientResult, TokenRecord } from "@memobaton/shared";
import { advertised, formatAllowedSources } from "./domain";
import type { Session } from "./session";
import { useAction, useRead } from "./hooks";
import { CopyButton } from "./AccessControls";

export function supportsIssuer(options: ConnectionOptions, issuer: string) {
  return options.mcp_http === true && Array.isArray(options.oauth_issuers) &&
    options.oauth_issuers.includes(issuer);
}

export function localIssuer(options: ConnectionOptions) {
  return options.oauth_issuers?.find(url => url.startsWith("http://") && backendAddressKind(url) === "loopback");
}

function validRedirect(value: string) {
  try {
    const url = new URL(value);
    return url.href === value && !url.username && !url.password && !/[?#]/.test(value) &&
      (url.protocol === "https:" || (url.protocol === "http:" && backendAddressKind(value) === "loopback"));
  } catch {
    return false;
  }
}

type OAuthProps = {
  paused?: boolean;
  s: Session;
  tokens: TokenRecord[];
  issuer?: string;
  action: ReturnType<typeof useAction>;
};

export function OAuthClientsPanel(props: OAuthProps) {
  const { issuer, action } = props;
  const remote = issuer?.startsWith("https:");
  const [manual, setManual] = useState(false);
  const endpoint = issuer && issuer + "/mcp";
  return <div className="oauthSetup">
    {endpoint && <>
      <div className="split">
        <b>Streamable HTTP · MCP</b>
        <CopyButton text={endpoint} label={ui("复制接入点", "Copy endpoint")} />
      </div>
      <pre>{endpoint}</pre>
    </>}
    {remote && <>
      <p>{ui("在支持 OAuth 动态注册的客户端填入此地址并连接，在浏览器登录中心、核对权限并确认。", "Enter this URL in a client that supports OAuth dynamic registration. Connect, then sign in to the hub in your browser and review access.")}</p>
      <button className="link" disabled={action.busy} aria-expanded={manual}
        onClick={() => { action.clear(); setManual(!manual); }}>
        {manual ? ui("收起手动登记", "Hide manual registration") : ui("手动登记与客户端管理", "Manual registration and clients")}
      </button>
    </>}
    {(!remote || manual) && <ManualOAuth {...props} />}
  </div>;
}

function canLink(t: TokenRecord) {
  return isAgentGrant(t) && t.client !== "oauth" && !t.revoked_at && oauthScopesAllowed(t.scopes);
}

function ManualOAuth({ s, tokens, issuer, action, paused }: OAuthProps) {
  const oauth = useRead((a) => s.client.listOAuthClients(a));
  const [tokenId, setTokenId] = useState("");
  const [redirectUri, setRedirectUri] = useState("");
  const [registration, setRegistration] = useState<RegisterOAuthClientResult>();
  const [visible, reveal] = useState(false);
  const form = useRef<HTMLFieldSetElement>(null);
  const grants = tokens.filter(canLink);
  const selected = grants.find(t => String(t.id) === tokenId);
  const redirect = redirectUri.trim();
  // Dynamic clients have their own Agent row. Manual clients share an existing grant.
  const clients = Array.isArray(oauth.data?.clients) ? oauth.data.clients.filter(cl =>
    (!issuer || cl.issuer === issuer) && !tokens.some(t => t.id === cl.token_id && t.client === "oauth")
  ) : [];
  const endpoint = issuer && issuer + "/mcp";
  async function register() {
    if (!selected || !validRedirect(redirect)) return;
    const [current, auth, core] = await Promise.all([
      s.client.getConnectionOptions(), s.client.listTokens(), s.network(),
    ]);
    if (!form.current) return;
    const grant = auth.tokens.find(t => t.id === selected.id);
    if (!grant || !canLink(grant) || grant.name !== selected.name ||
        JSON.stringify([grant.scopes, grant.allowed_sources]) !== JSON.stringify([selected.scopes, selected.allowed_sources]))
      return ui("授权已变化，请重新打开接入面板核对权限。", "Grant changed. Reopen setup to review permissions.");
    const supported = issuer ? supportsIssuer(current, issuer) : current.oauth === true && !current.oauth_issuers;
    const stale = endpoint && issuer?.startsWith("https:") && (
      !core.external_access || !s.addresses.includes(endpoint) ||
      !advertised(core.advertised_urls || []).includes(endpoint) || s.probes.get(endpoint) === ui("实例不匹配", "Hub mismatch")
    );
    if (!supported || stale)
      return ui("OAuth 地址或服务已变化，请重新选择接入方式。", "OAuth settings changed. Select the connection method again.");
    const res = await s.client.registerOAuthClient({
      token_id: selected.id, redirect_uri: redirect, ...(issuer && { issuer }),
    }, issuer === location.origin ? true : undefined);
    oauth.reload();
    if (issuer && res.issuer !== issuer)
      return ui("登记返回的地址不一致，请撤销并检查中心。", "Issuer mismatch. Revoke this registration and check the hub.");
    reveal(false);
    setRegistration(res);
    return ui("OAuth 客户端已登记", "OAuth client registered");
  }
  return (
    <div>
      {!paused && <>
      <p>{ui("客户端须支持预设 Client ID、PKCE S256 和 resource。请原样粘贴客户端提供的回调地址。", "Use a client that accepts a preset Client ID, PKCE S256 and resource. Paste its exact callback URL.")}</p>
      <small>{ui("认证方式选 none，scope 留空。无需 Client Secret。中心重启后用原 Client ID 重新授权。", "Choose authentication method none and leave scope empty. No Client Secret is issued. After a restart, authorize again with the same Client ID.")}</small>
      {grants.length ? <fieldset ref={form} disabled={action.busy || !!registration}>
        <label>
          {ui("绑定现有 Agent 授权", "Link an existing agent grant")}
          <select value={tokenId} onChange={e => setTokenId(e.target.value)}>
            <option value="">{ui("选择授权", "Choose a grant")}</option>
            {grants.map(t => <option key={t.id} value={String(t.id)}>
              {t.display_name || t.name} (#{t.id})
            </option>)}
          </select>
        </label>
        {selected && <small>{selected.scopes.join(" · ")} · {formatAllowedSources(selected.allowed_sources)}</small>}
        <label>
          {ui("OAuth 回调地址", "OAuth callback URL")}
          <input type="url" autoComplete="off" value={redirectUri} maxLength={2048}
            onChange={e => setRedirectUri(e.target.value)} placeholder="https://example.org/callback" />
        </label>
        {redirect && !validRedirect(redirect) && <small role="alert">{ui("使用 HTTPS 或本机回环 HTTP，移除账号、参数和片段。", "Use HTTPS or loopback HTTP without credentials, query or fragment.")}</small>}
        <button className="primary" disabled={!selected || !validRedirect(redirect)} onClick={() => action.run(register)}>
          {ui("登记 OAuth 客户端", "Register OAuth client")}
        </button>
      </fieldset> : <p>{ui("请先通过普通 MCP 接入创建非管理员 Agent 授权，再回来绑定。", "Create a non-admin agent grant through Standard MCP first, then return to link it.")}</p>}
      </>}
      <output role="status">{action.message}</output>
      {registration && <div className="secret-box">
        <div className="split">
          <b>Client ID</b>
          <CopyButton text={registration.client_id} label={ui("复制 Client ID", "Copy Client ID")} />
        </div>
        <pre>{registration.client_id}</pre>
        {registration.approval_secret ? <>
          <p>{ui("将 Client ID 填入客户端并发起连接。仅在中心授权页输入一次性审批密钥，切勿交给客户端。", "Enter the Client ID in the client and connect. Use the one-time approval key only on the hub consent page. Keep it out of the client.")}</p>
          {visible && <pre>{registration.approval_secret}</pre>}
          <div className="row">
            <button onClick={() => reveal(!visible)}>{visible ? ui("隐藏审批密钥", "Hide approval key") : ui("显示审批密钥", "Show approval key")}</button>
            <CopyButton text={registration.approval_secret} label={ui("复制审批密钥", "Copy approval key")} />
          </div>
        </> : <p>{ui("将 Client ID 填入客户端并连接，在中心核对身份和权限后确认。", "Enter the Client ID in the client and connect. Review the linked identity and permissions in your browser.")}</p>}
        <small>{ui("审批有效期（秒）", "Approval window (seconds)")} · {registration.expires_in}</small>
        <button onClick={() => { setRegistration(undefined); reveal(false); action.clear(); oauth.reload(); }}>
          {registration.approval_secret ? ui("完成并清除密钥", "Done and clear key") : ui("完成", "Done")}
        </button>
      </div>}
      <div className="split">
        <b>{ui("手动登记的客户端", "Manually registered clients")}</b>
        <button disabled={action.busy} onClick={oauth.reload}>{ui("刷新", "Refresh")}</button>
      </div>
      {oauth.error && <p role="alert">{oauth.error}</p>}
      {clients.map(cl => (
        <article key={cl.client_id} className="split">
          <div>
            <b>{cl.client_id}</b>
            <small>#{cl.token_id} · {cl.issuer} · {cl.redirect_uri} · {cl.authorized ? ui("已授权", "Authorized") : ui("待授权", "Pending approval")}</small>
          </div>
          {!paused && oauth.data?.manual_registrations === "persistent" && cl.issuer && cl.issuer !== location.origin && grants.some(t => t.id === cl.token_id) &&
            <button disabled={action.busy || !!registration} onClick={() => action.run(async () => {
              const res = await s.client.registerOAuthClient({
                client_id: cl.client_id, issuer: cl.issuer, redirect_uri: cl.redirect_uri, token_id: cl.token_id,
              }, false);
              if (res.client_id !== cl.client_id || res.issuer !== cl.issuer || !res.approval_secret) throw Error();
              reveal(false);
              setRegistration(res);
            })}>{ui("无 Web 时重发一次码", "New code without Web")}</button>}
          <button disabled={action.busy} onClick={() => action.run(async () => {
            if (!confirm(ui("仅撤销此客户端，保留共享身份？", "Revoke this client and keep the shared identity?") + "\n" + cl.client_id)) return;
            if (!(await s.client.deleteOAuthClient(cl.client_id)).revoked) throw Error();
            if (registration?.client_id === cl.client_id) setRegistration(undefined);
            oauth.reload();
            return ui("已撤销 OAuth 客户端", "OAuth client revoked");
          })}>{ui("撤销", "Revoke")}</button>
        </article>
      ))}
    </div>
  );
}

export function LocalOAuth({ s, tokens, issuer, paused }: { paused?: boolean; s: Session; tokens: TokenRecord[]; issuer?: string }) {
  const action = useAction();
  const [open, setOpen] = useState(false);
  return <details className="details-box" onToggle={e => setOpen(e.currentTarget.open)}>
    <summary>{paused ? ui("OAuth 客户端管理", "Manage OAuth clients") : ui("本机 OAuth 登记与客户端管理", "Local OAuth registration and client management")}</summary>
    {open && paused && <ManualOAuth s={s} tokens={tokens} action={action} paused />}
    {open && !paused && <OAuthClientsPanel s={s} tokens={tokens} issuer={issuer} action={action} />}
  </details>;
}
