import { ui } from "../../../shared/src/ui.ts";
import { useEffect } from "react";
import { useStoredSnapshot } from "../../../shared/ui/hooks";
import type { VoiceProps } from "./index";
import { processingStatus } from "./status";

export function VoiceStatus(props: VoiceProps & { detail?: boolean }) {
  const { s, restricted, snapshot } = props;
  if (restricted)
    return snapshot?.recordingAuthMessage ? (
      <small role="status">{snapshot.recordingAuthMessage}</small>
    ) : null;
  const manage = props.admin || s.identity.scopes.includes("admin");
  return <Processing {...props} manage={!!manage} />;
}

function Processing({
  s,
  detail,
  admin,
  go,
  manage,
}: VoiceProps & { detail?: boolean; manage: boolean }) {
  // Queue counts are local. App invalidates this session's store on delivery.
  const store = s.voiceSnapshots;
  const key = JSON.stringify(["voiceStatus", manage]);
  const query = useStoredSnapshot(
    store,
    key,
    async (signal) => {
      const status = await s.client.getStatus(signal);
      const counts = status.counts as Parameters<typeof processingStatus>[0];
      if (!counts?.audio || !manage) return processingStatus(counts);
      const [plugins, jobs] = await Promise.all([
        s.client.getPlugins(signal, { independent: true }).catch(() => undefined),
        s.client.getResourceJobs(signal).catch(() => undefined),
      ]);
      return processingStatus(counts, plugins, jobs?.jobs);
    },
  );
  const result = query.data;
  useEffect(() => {
    if (!result?.refresh) return;
    const id = window.setTimeout(() => {
      if (!document.hidden && !store.get(key).pending) store.read(key, true);
    }, 15000);
    return () => clearTimeout(id);
  }, [store, key, result]);
  if (query.error && detail)
    return (
      <small role="status">
        {ui("暂时无法核对中心处理状态。", "Cannot check hub processing status.")}
        <button className="link" onClick={query.reload}>
          {ui("刷新", "Refresh")}
        </button>
      </small>
    );
  if (!result?.needsAttention) return null;
  return (
    <div className="voiceProgress" role="status">
      {result.backlog && <b>{result.backlog}</b>}
      {result.message && <small>{result.message}</small>}
      {result.needsAttention && (
        <>
          <button className="link" onClick={query.reload}>
            {ui("刷新状态", "Refresh status")}
          </button>
          {admin && !detail && (
            <button className="link" onClick={() => go(ui("声音设置", "Voice settings"))}>
              {ui("查看识别设置", "Recognition settings")}
            </button>
          )}
        </>
      )}
    </div>
  );
}
