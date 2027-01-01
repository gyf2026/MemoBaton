import { ui } from "../../../shared/src/ui.ts";
import { recordingCaption } from "../../../shared/ui/domain";
import { useRead } from "../../../shared/ui/hooks";
import type { MobileSession } from "../session";
import { hiddenCaptions, visibleData } from "./visibility";

const types = new Map([
  ["task", ui("待办", "Tasks")],
  ["project", ui("项目", "Projects")],
  ["chat", ui("对话", "Conversation")],
  ["tip", ui("提醒", "Reminders")],
  ["clip", ui("记忆", "Memory")],
  ["person", ui("人物", "People")],
]);
type Props = {
  s: MobileSession;
  hidden: ReadonlySet<string>;
  labels: ReadonlyMap<string, string>;
  restore: (id: string) => void;
  restoreAll?: () => void;
};

export function Hidden({ s, hidden, labels, restore, restoreAll }: Props) {
  const ids = Array.from(hidden);
  const access = visibleData(s.identity);
  const hasTask = ids.some((id) => id.startsWith("task:"));
  const tasks = useRead(async (a) => (access.todo && hasTask ? (await s.client.listTodos({}, a)).items : []));
  const projects = useRead(async (a) =>
    access.ai && (hasTask || ids.some((k) => k.startsWith("project:")))
      ? (await s.client.listProjects({}, a)).items
      : [],
  );
  const clips = useRead(async (signal) => {
    const missing = access.segment && ids.some(id => id.startsWith("clip:s:") && !labels.has(id));
    if (!missing) return new Map<string, string>();
    const result = await s.client.getMemories({ kind: "segment", limit: 50 }, signal);
    return new Map((result.items || result.memories || []).map(m => ["clip:" + m.id, recordingCaption(m)]));
  });
  const names = hiddenCaptions(tasks.data || [], projects.data || []);
  const error = tasks.error || projects.error || clips.error;
  return (
    <section className="box settings hiddenRows">
      {ids.length > 0 && (
        <div className="line">
          <p>{ui("仅影响当前身份在本机的显示和搜索。", "Only affects viewing and search for this account on this device.")}</p>
          {restoreAll && (
            <button className="link" onClick={restoreAll}>
              {ui(`恢复全部（${ids.length} 项）`, `Restore all (${ids.length})`)}
            </button>
          )}
        </div>
      )}
      {error && (
        <p role="alert">
          {error}
          <button
            className="link"
            onClick={() => {
              if (tasks.error) tasks.reload();
              if (projects.error) projects.reload();
              if (clips.error) clips.reload();
            }}
          >
            {ui("重试", "Retry")}
          </button>
        </p>
      )}
      {ids.map((id, i) => {
        const kind = id.split(":", 1)[0];
        const segment = id.startsWith("clip:s:");
        const type = types.get(kind) || ui("记录", "Record");
        // Never store a private title alongside the local hiding key. After a
        // restart names come exclusively from the current backend and identity.
        const label = kind === "task" || kind === "project" ? names.get(id) : labels.get(id) ||
          (segment && (clips.data?.get(id) || ui("录音片段 #", "Recording clip #") + id.slice(7)));
        return (
          <div className="line" key={id}>
            <span>
              {type} ·{" "}
              {label || (!error && (!tasks.data || !projects.data) ? ui("读取中…", "Loading…") : ui("已隐藏条目 ", "Hidden items ") + (i + 1))}
            </span>
            <button className="link" onClick={() => restore(id)}>
              {ui("恢复", "Restore")}
            </button>
          </div>
        );
      })}
      {!ids.length && <p className="empty">{ui("没有已隐藏的内容", "No hidden items")}</p>}
    </section>
  );
}
