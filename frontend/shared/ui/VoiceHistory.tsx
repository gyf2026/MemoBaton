import { useEffect, useLayoutEffect, useState } from "react";
import { ui } from "../src/ui.ts";
import { errorText, useAction, useRead } from "./hooks";
import type { Session } from "./session";

// The hub's canonical self label is independent of the interface language.
export const selfLabel = "我";

export function useVoiceRefresh(s: Session, reload: () => void) {
  useEffect(() => {
    const changed = (event: Event) => {
      if ((event as CustomEvent).detail === s.viewId) reload();
    };
    window.addEventListener("memobaton:voice-history", changed);
    return () => window.removeEventListener("memobaton:voice-history", changed);
  }, [s, reload]);
}

export function VoiceHistory({ s, done, historyClose }: {
  s: Session;
  done: () => void;
  historyClose?: React.RefObject<(() => void) | null>;
}) {
  const action = useAction();
  const status = useRead(signal => s.client.getVoiceprintStatus(signal), String(s.viewId));
  const [count, setCount] = useState(0);
  const [stopping, stop] = useState(false);
  const [finished, finish] = useState(false);
  const [bound] = useState(() => ({
    principal: s.client.getCurrentPrincipalKey(), session: s.client.sessionSignal,
    hub: s.target.instanceId, running: false, closing: false, mounted: true,
  }));
  const current = () => !bound.session.aborted && s.target.instanceId === bound.hub &&
    s.client.getCurrentPrincipalKey() === bound.principal && s.canListTokens;
  useLayoutEffect(() => {
    bound.mounted = true;
    if (historyClose) historyClose.current = () => {
      if (!bound.running) return done();
      // Wait for the already submitted batch before refreshing the parent.
      bound.closing = true;
      stop(true);
    };
    return () => {
      bound.mounted = false;
      if (historyClose) historyClose.current = null;
    };
  }, [historyClose, bound, done]);
  function run() {
    void action.run(async () => {
      let cursor = null, total = 0;
      bound.running = true;
      try {
        do {
          if (!current()) throw new Error();
          const batch = await s.client.matchVoiceHistory(cursor, bound.session);
          if (!bound.mounted || bound.closing) return;
          if (!current()) throw new Error();
          total += batch.matched;
          setCount(total);
          cursor = batch.next;
        } while (cursor);
      } catch (error) {
        return ui("历史识别未完成。", "History scan incomplete. ") + errorText(error);
      } finally {
        bound.running = false;
        if (bound.mounted) finish(true);
        if (current()) {
          window.dispatchEvent(new CustomEvent("memobaton:voice-history", { detail: s.viewId }));
          if (bound.mounted && bound.closing) done();
        }
      }
    });
  }
  return <section className="voice-history">
    <strong>{ui("已保存声纹", "Voiceprint saved")}</strong>
    {status.pending ? <p role="status">{ui("正在核对中心状态…", "Checking hub…")}</p>
    : !status.data?.history_available ? <>
      <p>{ui("当前中心暂时无法重新识别历史说话人。", "History matching is currently unavailable on this hub.")}</p>
      <button type="button" onClick={done}>{ui("完成", "Done")}</button>
    </> : !finished && !action.busy ? <>
      <p>{ui("是否重新识别历史说话人？当前中心将用本地声纹匹配未标记片段，保留人工校对和原音。", "Identify past speakers? This hub will match unlabeled clips locally and keep edits and recordings intact.")}</p>
      <button type="button" onClick={done}>{ui("跳过", "Skip")}</button>
      <button type="button" className="primary" onClick={run}>{ui("重新识别", "Identify speakers")}</button>
    </> : <>
      <p role="status">{action.busy && ui("正在识别… ", "Scanning… ")}{ui("已匹配 ", "Matched ")}{count}{ui(" 个片段", " clips")}</p>
      {action.busy && <p>{stopping ? ui("正在等待当前批次结束，不再继续扫描。", "Waiting for the current batch. No further batches will run.") : ui("关闭将停止后续批次。已处理和正在处理的结果可能保留。", "Closing stops future batches. Completed and in-flight results may be kept.")}</p>}
      {action.message && <p role="alert">{action.message}</p>}
      {finished && <button type="button" onClick={done}>{ui("完成", "Done")}</button>}
    </>}
  </section>;
}
