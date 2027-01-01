import { ui } from "../src/ui";
import { useAction, useRead } from "./hooks";
import type { Session } from "./session";

const label = ui("允许 Agent 接入", "Allow agent access");

export function useAgentAccess(s: Session, manage: boolean) {
  return useRead(signal => manage && s.canListTokens
    ? s.client.getAgentAccess(signal)
    : Promise.resolve(undefined), JSON.stringify([s.viewId, manage, s.canListTokens]));
}

export function AgentAccess({ s, access, refresh }: {
  s: Session;
  access: ReturnType<typeof useAgentAccess>;
  refresh: () => void;
}) {
  const action = useAction();
  if (!s.canListTokens) return null;
  const enabled = access.data?.enabled;
  function change() {
    if (enabled === undefined || access.pending || action.busy) return;
    if (enabled && !confirm(ui(
      "关闭后，所有已接入的 Agent 将无法再访问此记忆中心。\n已有授权会保留，重新开启后仍有效的授权可继续使用。",
      "All connected agents will lose access to this memory hub.\nGrants are kept. Valid grants will work again when you turn access back on.",
    ))) return;
    void action.run(async () => {
      try {
        await s.client.setAgentAccess(!enabled);
      } finally {
        // A lost response can also mean the server committed the change.
        refresh();
      }
    });
  }
  return <section className="box settings agentAccess">
    <div className="line">
      <div>{label}</div>
      {access.error ? <button className="link" onClick={refresh}>{ui("重试", "Retry")}</button>
        : enabled === undefined ? <small>…</small>
        : <button className="toggle" role="switch" aria-label={label} aria-checked={enabled}
            disabled={action.busy || access.pending} onClick={change} />}
    </div>
    {(access.error || action.message) && <p role="alert">{access.error || action.message}</p>}
  </section>;
}
