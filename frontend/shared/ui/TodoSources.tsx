import { ui } from "../src/ui.ts";
import { useAction, useRead } from "./hooks";
import type { Session } from "./session";

export function TodoSources({ s }: { s: Session }) {
  const settings = useRead((signal) => s.client.getTodoSources(signal), String(s.viewId), true);
  const action = useAction();
  const data = settings.data;
  return (
    <section className="box settings">
      <h2>{ui("待办来源", "Task sources")}</h2>
      {settings.error && (
        <p role="alert">
          {settings.error} <button onClick={settings.reload}>{ui("重试", "Retry")}</button>
        </p>
      )}
      {!settings.data && settings.pending && <p role="status">{ui("读取中…", "Loading…")}</p>}
      {data &&
        (
          [
            [
              "agent",
              ui("Agent 推送（智能去重）", "Agent submissions (smart deduplication)"),
              ui(
                "允许 Agent 新建待办。有读取权限的 Agent 按意图核对已有待办。",
                "Allow Agents to create tasks. Agents with read access check existing tasks for the same intent.",
              ),
            ],
            [
              "voice",
              ui("语音整理来源", "Voice summaries"),
              ui(
                "显示录音整理出的建议，确认后才添加。关闭后仍会保留录音和整理结果。",
                "Review suggestions from recordings before adding them. Recordings and summaries are kept when off.",
              ),
            ],
          ] as const
        ).map(([source, label, detail]) => (
          <div key={source} className="line">
            <div>
              {label}
              <small>{detail}</small>
            </div>
            <button
              className="toggle"
              role="switch"
              aria-label={label}
              aria-checked={data[source]}
              disabled={action.busy || settings.pending}
              onClick={() =>
                void action.run(async () => {
                  await s.client.updateTodoSource(source, !data[source]);
                  settings.reload();
                })
              }
            />
          </div>
        ))}
      <output>{action.message}</output>
    </section>
  );
}
