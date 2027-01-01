import { ui } from "../../shared/src/ui.ts";
import { useState } from "react";
import { backendAddressKind, oauthScopesAllowed } from "@memobaton/shared";
import { useAction, useRead } from "../../shared/ui/hooks";
import { CategoryMatrix } from "../../shared/ui/AgentPermissions";
import type { Session } from "../../shared/ui/session";

export function OAuthConsent({ s, handle }: { s: Session; handle: string }) {
  const action = useAction();
  const [submitted, setSubmitted] = useState(false);
  const [selectedScopes, setSelectedScopes] = useState<string[] | null>(null);
  const consent = useRead(async signal => {
    const data = await s.client.getOAuthConsent(handle, signal);
    const kind = backendAddressKind(data.redirect_uri);
    if (data.issuer !== location.origin || !(data.expires_in > 0) ||
        (kind !== "https" && kind !== "loopback") || !oauthScopesAllowed(data.scopes)) throw Error();
    setSelectedScopes((prev) => prev ?? [...data.scopes]);
    return { ...data, callback: new URL(data.redirect_uri) };
  });
  const data = consent.data;
  const effectiveScopes = selectedScopes ?? data?.scopes ?? [];

  const sources = data?.linked_grant ? data.linked_grant.allowed_sources : data?.allowed_sources;

  function decide(choice: "approve" | "deny") {
    if (!data || submitted) return;
    if (choice === "approve" && !data.linked_grant && !effectiveScopes.length) return;
    action.run(async () => {
      setSubmitted(true);
      const { redirect_uri } = await s.client.decideOAuthConsent(
        handle,
        choice,
        choice === "approve" && !data.linked_grant ? effectiveScopes : undefined,
      );
      const destination = new URL(redirect_uri);
      if (destination.origin !== data.callback.origin || destination.pathname !== data.callback.pathname ||
          destination.username || destination.password || destination.hash) throw Error();
      location.replace(redirect_uri);
    });
  }

  if (!data) return <p role="status">{consent.error
    ? ui("授权请求已失效或无法读取，请从客户端重新连接。", "Request expired or unavailable. Reconnect from the client.")
    : ui("正在读取授权请求…", "Loading request…")}</p>;
  return <>
    <h1>{ui("允许此客户端接入续记？", "Allow this client to access MemoBaton?")}</h1>
    <div>
      <small>{data.linked_grant
        ? ui("绑定的 Agent 授权", "Linked agent grant") + " #" + data.linked_grant.token_id
        : ui("请求方自报名称，未经验证", "Client name (unverified)")}</small>
      <p><bdi>{data.client_name || data.client_id}</bdi></p>
      {data.client_name && <small dir="ltr">{ui("客户端 ID", "Client ID")} · {data.client_id}</small>}
    </div>
    <div>
      <small>{ui("授权结果将返回", "Return authorization to")}</small>
      <p><strong dir="ltr">{data.callback.host}</strong></p>
      <small dir="ltr">{data.redirect_uri}</small>
    </div>
    <div>
      {data.linked_grant ? <>
        <b>{ui("授权范围", "Permissions")}</b>
        <p>{data.scopes.join(" · ")}</p>
      </> : <>
        <b>{ui("选择开放的类目权限", "Choose category permissions")}</b>
        <p>
          <small>{ui("默认仅开放项目与待办，不包含现实活动、转写文字和记忆画像。", "Defaults to projects and tasks only. Personal activity, transcripts, and profile are off by default.")}</small>
        </p>
        <CategoryMatrix scopes={effectiveScopes} onChange={setSelectedScopes} disabled={submitted} />
      </>}
      {sources !== undefined && <p>{ui("来源", "Sources")} · {sources === null
        ? ui("全部来源", "All sources")
        : sources.join(", ") || ui("无来源", "No sources")}</p>}
    </div>
    <small>{ui("中心", "Hub")} · {data.issuer}</small>
    <div className="consentActions">
      <button type="button" disabled={submitted} onClick={() => decide("deny")}>{ui("拒绝", "Deny")}</button>
      <button
        type="button"
        disabled={submitted || (!data.linked_grant && !effectiveScopes.length)}
        className="primary"
        onClick={() => decide("approve")}
      >
        {ui("允许", "Allow")}
      </button>
    </div>
    {action.message && <p role="alert">{ui("未能完成授权，请从客户端重新连接。", "Authorization failed. Reconnect from the client.")}</p>}
  </>;
}
