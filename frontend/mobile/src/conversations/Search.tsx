import { ui } from "../../../shared/src/ui.ts";
import { useState } from "react";
import { type MemoryItem } from "@memobaton/shared";
import { useRead } from "../../../shared/ui/hooks";
import { MemoryView } from "../../../shared/ui/Activity";
import { sceneLabel, speakerDisplay } from "../../../shared/ui/domain";
import { SearchAI } from "./index";
import { visibleData, resultTime } from "./visibility";

type SearchProps = Parameters<typeof SearchAI>[0] & { scope: string };

function title(item: MemoryItem) {
  if (item.kind !== "segment") return item.display_title || item.title || ui("记忆", "Memory");
  const speaker = speakerDisplay(item);
  return [ui("录音", "Recording"), speaker.name, speaker.state].filter(Boolean).join(" · ");
}

// One feed request in “全部”. Show a single empty state after all enabled
// groups have finished. Unavailable categories never enter the request set.
export function SearchResults(props: SearchProps) {
  const { s, hidden, scope, query, go } = props;
  const access = visibleData(s.identity);
  const [selected, select] = useState("");
  const enabled = (key: "ai" | "todo" | "memory" | "segment") => access[key] && (!scope || scope === key);
  const todos = useRead(async (a) => (enabled("todo") ? (await s.client.listTodos({}, a)).items : []));
  const feed = useRead(async (a) => {
    if (!enabled("memory") && !enabled("segment")) return [];
    const data = await s.client.searchMemories(
      query,
      { limit: 50, hybrid: true, kind: enabled("memory") ? undefined : "segment" },
      a,
    );
    return data.items || data.results || data.memories || [];
  });
  const tasks = (todos.data || []).filter(
    (t) =>
      t.status !== "cancelled" &&
      !hidden.has("task:" + t.id) &&
      (t.title + " " + (t.notes || "")).toLocaleLowerCase().includes(query.toLocaleLowerCase()),
  );
  const memories = (feed.data || []).filter(
    (m) => enabled(m.kind === "segment" ? "segment" : "memory") && !hidden.has("clip:" + m.id),
  );
  const detail = memories.find((m) => m.id === selected);
  const error = todos.error || feed.error;
  const ready = !!todos.data && !!feed.data;
  const empty = ready && !error && !tasks.length && !memories.length;
  function reload() {
    select("");
    feed.reload();
  }
  return (
    <div className="box searchResults">
      {enabled("ai") && <SearchAI {...props} showEmpty={empty} />}
      {tasks.map((t) => (
        <button key={t.id} className="hit" onClick={() => go("todo:" + t.id)}>
          <strong>{t.title}</strong>
          <small>{ui("待办 ·", "Tasks ·")} {t.status === "done" ? ui("已完成", "Done") : ui("未完成", "Open")}</small>
        </button>
      ))}
      {memories.map((m) => (
        <button className="hit" key={m.id} onClick={() => select(m.id)}>
          <strong className="eventTitle">
            {title(m)}
            {sceneLabel(m.details?.scene) && <span className="scene-tag">{sceneLabel(m.details?.scene)}</span>}
          </strong>
          <small>
            {m.kind !== "segment" && ui("记忆 · ", "Memory · ")}
            {resultTime(m)}
          </small>
          {m.text.slice(0, 220)}
        </button>
      ))}
      {error ? (
        <p role="alert">
          {ui("部分结果未能读取。", "Some results could not be loaded.")}{error}
          <button
            className="link"
            onClick={() => {
              if (todos.error) todos.reload();
              if (feed.error) feed.reload();
            }}
          >
            {ui("重试", "Retry")}
          </button>
        </p>
      ) : !ready ? (
        <p role="status">{ui("正在检索…", "Searching…")}</p>
      ) : empty && !enabled("ai") ? (
        <p className="empty">{ui("暂无匹配记录", "No matching records")}</p>
      ) : null}
      {detail && (
        <MemoryView
          s={s}
          m={detail}
          hidden={hidden}
          allowDelete={s.canListTokens}
          close={() => select("")}
          changed={reload}
        />
      )}
    </div>
  );
}
