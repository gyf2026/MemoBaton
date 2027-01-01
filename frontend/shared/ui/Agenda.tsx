import { ui } from "../../shared/src/ui.ts";
import { createPortal } from "react-dom";
import { Modal } from "./Modal";
import { VoiceSuggestion } from "./VoiceSuggestion";
import { Fragment, useEffect, useLayoutEffect, useRef, useState } from "react";
import {
  isEndpointUnavailable,
  isPermissionDenied,
  isSessionRequired,
  isTokenRequired,
  type CommitmentReview,
  type CommitmentReviewsResponse,
  type ProjectRecord,
  type ProjectTurnItem,
  type RecentFocusResponse,
  type TodoItem,
  type TodoListResponse,
  type TokenRecord,
} from "@memobaton/shared";
import { localClockTime, localDayKey, shortDayLabel, sourceLabel } from "./domain";
import { useTabState, useAction, useRead, useSnapshot, useSourceLabels } from "./hooks";
import type { Session } from "./session";
import { Icon } from "./Visual";
import "./agenda.css";
import "./speech.css";

type Scope = {
  s: Session;
  hidden: ReadonlySet<string>;
  hide: (key: string, label: string) => void;
};
type AgendaProps = Scope & {
  tools?: HTMLElement | null;
  openId?: string;
  page: string;
  go: (page: string) => void;
  onCount: (count: number) => void;
};
type Edit = { todo?: TodoItem; day?: string };
type Evidence = Partial<ProjectTurnItem> & { items?: { statement?: string; text?: string }[] };

function EvidenceView({
  s,
  projectId,
  id,
  tokens,
}: {
  s: Session;
  projectId?: string;
  id: string;
  tokens: TokenRecord[];
}) {
  const { data, error, reload } = useRead(
    (signal) =>
      s.client.context<Evidence>("get_evidence", { project_id: projectId, material_id: id }, signal),
    id,
  );
  if (error)
    return (
      <p role="alert">
        {error}
        <button type="button" onClick={reload}>
          {ui("重试", "Retry")}
        </button>
      </p>
    );
  if (!data) return <p role="status">{ui("读取中…", "Loading…")}</p>;
  return (
    <article>
      <small>
        {sourceLabel(data.source, tokens)}　{data.session_id || ui("独立记录", "Standalone record")}
      </small>
      {data.turn ? (
        <>
          <p>
            {data.turn.source === "paraphrase" ? ui("用户转述", "User paraphrase") : ui("用户原文", "Original message")}
            <br />
            {data.turn.user}
          </p>
          {data.turn.reply && (
            <p>
              {ui("公开回复", "Public reply")}
              <br />
              {data.turn.reply}
            </p>
          )}
        </>
      ) : (
        data.items?.map((item, i) => <p key={i}>{item.statement || item.text}</p>)
      )}
    </article>
  );
}

function TodoEditor({
  s,
  todo,
  day,
  projectId,
  projects,
  tokens,
  onClose,
  onSaved,
}: Edit & {
  s: Session;
  projectId?: string;
  projects: ProjectRecord[];
  tokens: TokenRecord[];
  onClose: (reload?: boolean) => void;
  onSaved: (due?: string | null) => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const save = useAction();
  const [messageId] = useState(() => crypto.getRandomValues(new Uint32Array(4)).join("-"));
  const [evidence, showEvidence] = useState("");
  const date = todo ? localDayKey(todo.due) : day;
  const time = todo ? localClockTime(todo.due) : "17:00";
  const initial = date && time ? date + "T" + time : "";
  const project = todo?.project_id ?? projectId ?? "";
  const source = sourceLabel(todo?.source, tokens);
  useEffect(() => {
    const node = dialog.current!;
    node.showModal();
    node.querySelector<HTMLInputElement>('[name="task"]')?.focus();
    return () => node.close();
  }, []);
  return (
    <dialog
      ref={dialog}
      aria-labelledby="agenda-dialog"
      className="todo-editor"
      onCancel={(e) => {
        e.preventDefault();
        if (!save.busy) onClose(!!save.message);
      }}
    >
      <div className="flex">
        <h2 id="agenda-dialog">{todo ? ui("编辑待办", "Edit task") : ui("添加待办", "Add task")}</h2>
        <button
          className="square"
          aria-label={ui("关闭", "Close")}
          disabled={save.busy}
          onClick={() => onClose(!!save.message)}
        >
          <Icon name="x" />
        </button>
      </div>
      <form
        onSubmit={(e) => {
          e.preventDefault();
          const form = new FormData(e.currentTarget);
          const name = e.currentTarget.elements.namedItem("task") as HTMLInputElement;
          const title = name.value.trim();
          if (!title) {
            name.setCustomValidity(ui("请输入事项", "Enter a task"));
            name.reportValidity();
            return;
          }
          const value = String(form.get("date") || "");
          const notes = String(form.get("notes") || "");
          // Preserve date-only, offset, second-precision or free-form due strings on unrelated edits.
          const due = todo && value === initial && !form.has("clear") ? todo.due : value || null;
          if (todo && !todo.voice_review_required && title === todo.title && due === todo.due && notes === (todo.notes || "")) {
            onClose(true);
            return;
          }
          void save.run(async () => {
            if (todo) {
              await s.client.updateTodo(todo.id, {
                project_id: todo.project_id || undefined,
                version: todo.version!,
                title,
                due: due === todo.due ? undefined : due,
                notes: notes === (todo.notes || "") ? undefined : notes,
              });
            } else {
              await s.client.createTodo({
                title,
                project_id: String(form.get("project") || project || "") || undefined,
                due: due || undefined,
                notes: notes || undefined,
                message_id: messageId,
              });
            }
            onSaved(due);
          });
        }}
      >
        <fieldset disabled={save.busy}>
          {todo?.voice_review_required && (
            <p role="status">{ui("录音依据已变化，请核对标题。", "Recording changed. Review the title.")}{project && ui("项目成员可见修改后的标题。", "Project members can see the updated title.")}{ui("保存后解除待核对标记。", "Save to clear the review flag.")}</p>
          )}
          <label>
            {ui("事项", "Task")}
            <input
              name="task"
              required
              maxLength={500}
              autoComplete="off"
              onChange={(e) => e.currentTarget.setCustomValidity("")}
              defaultValue={todo?.title}
              placeholder={s.mobile ? undefined : ui("例如，核对照片顺序…", "e.g. Check photo order…")}
            />
          </label>
          <label>
            {ui("日期和时间", "Date and time")}
            <input type="datetime-local" autoComplete="off" name="date" defaultValue={initial} />
          </label>
          {todo?.due && !initial && (
            <label className="clear-date">
              <input type="checkbox" name="clear" />
              {ui("清除原截止日期（", "Remove due date (")}{todo.due}{ui("）", ")")}
            </label>
          )}
          <details open={!!todo?.notes}>
            <summary>{ui("项目与来源", "Project and source")}</summary>
            <label>
              {ui("所属项目", "Project")}
              <select
                name="project"
                autoComplete="off"
                defaultValue={project}
                disabled={!!todo || !!projectId}
              >
                <option value="">{ui("无项目", "No project")}</option>
                {project && !projects.some((p) => p.id === project) && (
                  <option value={project}>{project}</option>
                )}
                {projects.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.display_name || p.id}
                  </option>
                ))}
              </select>
            </label>
            {source && (
              <small>
                {todo?.version === 1 ? ui("来源", "Source") : ui("最近更新", "Last updated")}　{source}
              </small>
            )}
            <label>
              {ui("备注", "Notes")}
              <textarea name="notes" defaultValue={todo?.notes || ""} />
            </label>
          </details>
          {todo?.created_material_id && (
            <button
              type="button"
              className="link"
              aria-expanded={evidence === todo.created_material_id}
              onClick={() =>
                showEvidence(evidence === todo.created_material_id ? "" : todo.created_material_id!)
              }
            >
              {ui("查看原文", "View original")}
            </button>
          )}
          {todo?.result_material_id && (
            <button
              type="button"
              className="link"
              aria-expanded={evidence === todo.result_material_id}
              onClick={() =>
                showEvidence(evidence === todo.result_material_id ? "" : todo.result_material_id!)
              }
            >
              {ui("查看结果", "View result")}
            </button>
          )}
          {evidence && (
            <EvidenceView s={s} projectId={project || undefined} id={evidence} tokens={tokens} />
          )}
          {save.message && <p role="alert">{save.message}</p>}
          <footer>
            <button type="button" onClick={() => onClose(!!save.message)}>
              {ui("取消", "Cancel")}
            </button>
            <button className="primary" disabled={!!todo && todo.version == null}>
              {save.busy ? ui("保存中…", "Saving…") : todo?.voice_review_required ? ui("核对并保存", "Review and save") : ui("保存", "Save")}
            </button>
          </footer>
        </fieldset>
      </form>
    </dialog>
  );
}

function when(todo: TodoItem) {
  const date = localDayKey(todo.due);
  if (!date) return todo.due || ui("未定时间", "No time set");
  const label = shortDayLabel(date);
  const clock = localClockTime(todo.due);
  return label === ui("今天", "Today") && clock ? clock : [label, clock].filter(Boolean).join(" ");
}

function isOptionalUnavailable(error: unknown): boolean {
  return (
    isEndpointUnavailable(error) ||
    isPermissionDenied(error) ||
    isSessionRequired(error) ||
    isTokenRequired(error)
  );
}

function matchCommitmentReview(
  todo: TodoItem,
  reviews: CommitmentReview[],
): CommitmentReview | undefined {
  if (todo.status !== "open" || todo.voice_review_required || !reviews.length) return undefined;
  const titleNorm = todo.title.trim().toLowerCase();
  return reviews.find((review) => {
    if (review.status !== "completed" && review.status !== "superseded") return false;
    if (review.item_key === todo.id) return true;
    const rawMem = String(review.memory_id || "");
    const memRef = rawMem.startsWith("m:") ? rawMem : `m:${rawMem}`;
    const sameMemory =
      todo.created_material_id === memRef || todo.material_id === memRef;
    if (!sameMemory) return false;
    const keyNorm = review.item_key.trim().toLowerCase();
    return Boolean(
      keyNorm &&
        (keyNorm === titleNorm ||
          (keyNorm.length >= 4 &&
            titleNorm.includes(keyNorm) &&
            keyNorm.length / Math.max(1, titleNorm.length) >= 0.4)),
    );
  });
}

export async function loadRecentFocus(
  s: Session,
  signal?: AbortSignal,
): Promise<RecentFocusResponse | null> {
  if (!s.canListTokens) return null;
  try {
    return await s.client.getRecentFocus(signal);
  } catch (error) {
    if (isOptionalUnavailable(error)) return null;
    throw error;
  }
}

export async function loadCommitmentReviews(
  s: Session,
  signal?: AbortSignal,
): Promise<CommitmentReviewsResponse | null> {
  if (!s.canListTokens) return null;
  try {
    return await s.client.getCommitmentReviews(signal);
  } catch (error) {
    if (isOptionalUnavailable(error)) return null;
    return null;
  }
}

function RecentFocusCard({ s, onReviewed }: { s: Session; onReviewed?: () => void }) {
  const focus = useSnapshot(s, "recent-focus", (signal) => loadRecentFocus(s, signal));
  const action = useAction();

  if (!s.canListTokens) return null;
  if (focus.data === null) return null;
  if (focus.error) return null;
  if (!focus.data) return null;

  return (
    <section className="box focus-card" aria-label={ui("近期关注", "Recent focus")}>
      <div className="focus-card-head">
        <h3>
          <Icon name="sparkles" size={15} />
          {ui("近期关注", "Recent focus")}
        </h3>
        {s.canListTokens && (
          <button
            type="button"
            className="link"
            disabled={action.busy}
            onClick={() =>
              void action.run(async () => {
                const llm = await s.client.getLlmStatus().catch(() => undefined);
                if (llm && !llm.enabled) {
                  return ui("请先在「智能整理设置」中配置并启用语言模型", "Configure and enable an LLM in Organization settings first");
                }
                await s.client.triggerOrganizeReview();
                focus.reload();
                onReviewed?.();
              })
            }
          >
            <Icon name="refresh-cw" size={13} />
            {action.busy ? ui("分析中…", "Reviewing…") : ui("刷新分析", "Refresh review")}
          </button>
        )}
      </div>
      {focus.data.items.length ? (
        <ul className="focus-card-list">
          {focus.data.items.map((item, idx) => (
            <li key={idx}>
              {(item.title || item.topic) && <strong>{item.title || item.topic}</strong>}
              <span>{item.summary}</span>
            </li>
          ))}
        </ul>
      ) : (
        <small>{ui("暂无近期关注重点，点击刷新分析可汇总最近记录。", "No active focus items yet. Refresh review to synthesize recent records.")}</small>
      )}
      {action.message && <p role="alert">{action.message}</p>}
    </section>
  );
}

function useTodos({ s, hidden, hide }: Scope, projectId?: string) {
  const read = useSnapshot<TodoListResponse>(s, JSON.stringify(["todos", projectId]), async signal =>
    s.canReadTodos ? s.client.listTodos({ project_id: projectId }, signal) : { count: 0, items: [] }, projectId);
  const reviews = useSnapshot(s, "commitment-reviews", (signal) => loadCommitmentReviews(s, signal));
  const projects = useSnapshot(s, "projects", async signal =>
    !s.remoteSnapshots || s.allowedTools.has("list_project_history") ? s.client.listProjects({}, signal) : { items: [] });
  const tokens = useSourceLabels(s);
  const [editing, edit] = useState<Edit>();
  const action = useAction();
  const [dismissed, dismiss] = useState(false);
  const visible = (read.data?.items || [])
    .filter((t) => !hidden.has("task:" + t.id))
    .sort(
      (a, b) =>
        Number(!!b.voice_review_required) - Number(!!a.voice_review_required) ||
        Number(a.status === "done") - Number(b.status === "done") ||
        (localDayKey(a.due) || "").localeCompare(localDayKey(b.due) || "") ||
        localClockTime(a.due).localeCompare(localClockTime(b.due)),
    );

  const projectNames = new Map(projects.data?.items.map((p) => [p.id, p.display_name]));
  const reviewItems = reviews.data?.items ?? [];
  function row(t: TodoItem, mode: "home" | "project" | "agenda") {
    const project = t.project_id && (projectNames.get(t.project_id) || t.project_id);
    const source = sourceLabel(t.source, tokens.data);
    const done = t.status === "done";
    const review = matchCommitmentReview(t, reviewItems);
    return (
      <div key={t.id} className={done ? "task done" : "task"}>
        <input
          aria-label={t.title}
          type="checkbox"
          checked={done}
          disabled={action.busy || t.version == null}
          onChange={() =>
            action.run(async () => {
              dismiss(false);
              await s.client.updateTodo(t.id, {
                project_id: t.project_id || undefined,
                status: done ? "open" : "done",
                version: t.version!,
              });
              read.reload();
            })
          }
        />
        <button className="tasktext" onClick={() => edit({ todo: t })} title={t.title}>
          {mode === "home" && <small>{when(t)}</small>}
          <span>
            {t.voice_review_required && <b>{ui("录音已变化 · 待核对", "Recording changed · Review")}　</b>}
            {t.title}
            {review && (
              <span
                className={review.status === "superseded" ? "review-badge is-superseded" : "review-badge"}
                title={review.reason || undefined}
              >
                {review.status === "superseded"
                  ? ui("已替代", "Superseded")
                  : ui("已由新记录核销", "Verified done")}
              </span>
            )}
            {review?.reason && <small className="review-reason">{review.reason}</small>}
          </span>
          {mode === "home" ? (
            <em>{project || source}</em>
          ) : mode === "project" ? (
            <small>
              {when(t)}
              {source && <em> · {source}</em>}
            </small>
          ) : (
            <small>{[source, project, !localDayKey(t.due) && t.due].filter(Boolean).join(" · ")}</small>
          )}
        </button>
        <button
          className="hideItem"
          aria-label={ui("隐藏待办「", "Hide task “") + t.title + ui("」", "”")}
          onClick={() => hide("task:" + t.id, t.title)}
        >
          {ui("隐藏", "Hide")}
        </button>
      </div>
    );
  }
  function editor(onSave?: (due?: string | null) => void) {
    return (
      editing && (
        <TodoEditor
          {...editing}
          s={s}
          projectId={projectId}
          projects={projects.data?.items || []}
          tokens={tokens.data || []}
          onClose={(reload) => {
            edit(undefined);
            if (reload) read.reload();
          }}
          onSaved={(due) => {
            edit(undefined);
            read.reload();
            onSave?.(due);
          }}
        />
      )
    );
  }
  const [notice, setNotice] = useState("");
  const error = read.error || (!dismissed && action.message);
  const status = error ? (
    <p role="alert">
      {error}
      <button
        className="link"
        onClick={() => {
          read.reload();
          dismiss(true);
        }}
      >
        {ui("重新读取", "Reload")}
      </button>
    </p>
  ) : !read.data ? (
    <p className="empty" role="status">
      {ui("读取中…", "Loading…")}
    </p>
  ) : notice ? <p role="status">{notice}</p> : null;
  const suggestions = s.canPlaySpeech ? read.data?.suggestions?.filter((item) =>
    !hidden.has("clip:s:" + item.segment_id) && !hidden.has("clip:" + item.memory_id)
  ).map((item) => (
    <VoiceSuggestion key={item.id} s={s} item={item}
      projects={projects.data?.items.filter((p) => p.status === "active" && !hidden.has("project:" + p.id)) ?? []}
      retry={projects.error ? projects.reload : undefined}
      saved={(notice) => {
        setNotice(notice);
        read.reload();
      }}
    />
  )) : undefined;
  return { visible, row, editor, edit, status, suggestions, total: read.data?.items.length, reloadReviews: reviews.reload };
}

function todayKey() {
  return localDayKey(new Date().toISOString())!;
}

export function AgendaProgress(props: Scope & { projectId: string }) {
  const { row, edit, visible, editor, status } = useTodos(props, props.projectId);
  return (
    <section className="progress">
      <h2>
        {ui("项目进度", "Project progress")}
        <button className="square" aria-label={ui("添加待办", "Add task")} onClick={() => edit({ day: todayKey() })}>
          <Icon name="plus" size={19} />
        </button>
      </h2>
      {status}
      {visible.length
        ? visible.map((t) => row(t, "project"))
        : !status && <p className="empty">{props.s.mobile ? ui("暂无待办", "No tasks") : ui("暂无待办，可用加号添加。", "No tasks yet. Tap + to add one.")}</p>}
      {editor()}
    </section>
  );
}

function dateLabel(day: string) {
  return Number(day.slice(5, 7)) + ui(" 月 ", "/") + Number(day.slice(8)) + ui(" 日", "");
}

export function AgendaCalendar({
  month,
  selected,
  choose,
  change,
  counts,
}: {
  month: string;
  selected: string;
  choose: (key: string) => void;
  change: (key: string) => void;
  counts: ReadonlyMap<string, number>;
}) {
  const activeDay = selected || todayKey();
  const [year, mon] = month.split("-").map(Number);
  const offset = (new Date(year, mon - 1, 1).getDay() + 6) % 7;
  const days = new Date(year, mon, 0).getDate();
  const move = (y: number, m: number) =>
    change(localDayKey(new Date(y, m - 1, 1, 12).toISOString())!.slice(0, 7));
  return (
    <aside className="box calendar" aria-label={ui("日历", "Calendar")}>
      <div className="calHead">
        <button aria-label={ui("上个月", "Previous month")} onClick={() => move(year, mon - 1)}>
          <Icon name="chevron-left" />
        </button>
        <select aria-label={ui("切换年份", "Change year")} value={year} onChange={(e) => move(+e.target.value, mon)}>
          {Array.from({ length: 21 }, (_, i) => year - 10 + i).map((y) => (
            <option key={y} value={y}>
              {y} {ui("年", "")}
            </option>
          ))}
        </select>
        <select aria-label={ui("切换月份", "Change month")} value={mon} onChange={(e) => move(year, +e.target.value)}>
          {Array.from({ length: 12 }, (_, i) => (
            <option key={i} value={i + 1}>
              {i + 1} {ui("月", "")}
            </option>
          ))}
        </select>
        <button aria-label={ui("下个月", "Next month")} onClick={() => move(year, mon + 1)}>
          <Icon name="chevron-right" />
        </button>
      </div>
      <div>
        {[...ui("一二三四五六日", "MTWTFSS")].map((d, i) => (
          <small key={"weekday-" + i}>{d}</small>
        ))}
        {Array.from({ length: offset }, (_, i) => (
          <span key={i} />
        ))}
        {Array.from({ length: days }, (_, i) => {
          const key = month + "-" + String(i + 1).padStart(2, "0");
          const count = counts.get(key) || 0;
          const active = key === activeDay;
          return (
            <button
              key={key}
              className={active ? "active" : ""}
              aria-pressed={active}
              aria-label={dateLabel(key) + ui("，", ", ") + count + ui(" 条", " items")}
              onClick={() => choose(key)}
            >
              {i + 1}
              <small>{count || ""}</small>
            </button>
          );
        })}
      </div>
      <button className="jumpToday" onClick={() => choose(todayKey())}>
        {ui("回到今天", "Today")}
      </button>
      <button className="link" onClick={() => choose("")}>
        {ui("全部日期", "All dates")}
      </button>
    </aside>
  );
}

export function Agenda(props: AgendaProps) {
  const { page, go, onCount } = props;
  const { visible, row, edit, editor, status, suggestions, total, reloadReviews } = useTodos(props);
  const pending = visible.filter((t) => t.status === "open");
  const today = todayKey();
  const [month, setMonth] = useTabState(props.s, page + ":month", today.slice(0, 7));
  const [selected, select] = useTabState(props.s, page + ":selected", "");
  const [calendar, browse] = useTabState(props.s, page + ":calendar", "");
  const [filter, setFilter] = useTabState(props.s, page + ":filter", "");
  const [axis, setAxis] = useTabState(props.s, page + ":axis", true);
  const [depth, setDepth] = useTabState(props.s, page + ":depth", 0);
  const agenda = useRef<HTMLElement>(null);
  const lastLoad = useRef(0);
  const lastOpened = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (total == null || props.openId === lastOpened.current) return;
    lastOpened.current = props.openId;
    const todo = visible.find((item) => item.id === props.openId);
    if (todo) {
      edit({ todo });
      const date = localDayKey(todo.due) || today;
      setMonth(date.slice(0, 7));
      select(date);
    }
  }, [props.openId, total, visible, edit, today]);
  const previousHeight = useRef(0);
  const savedScroll = useRef(props.s.tabState.get(page + ":agendaScroll"));
  useEffect(() => {
    if (total != null) onCount(pending.length);
  }, [total, pending.length, onCount]);

  useLayoutEffect(() => {
    const list = agenda.current;
    if (!list || total == null) return;
    if (typeof savedScroll.current === "number") {
      list.scrollTop = savedScroll.current;
      savedScroll.current = undefined;
      return;
    }
    if (previousHeight.current) {
      list.scrollTop = list.scrollHeight - previousHeight.current;
      previousHeight.current = 0;
      return;
    }
    const target = list.querySelector<HTMLElement>(".focusedDay");
    if (target)
      list.scrollTop += target.getBoundingClientRect().top - list.getBoundingClientRect().top - 18;
  }, [selected, month, filter, total, depth]);

  if (page === ui("今天", "Today")) {
    const add = () => edit({ day: today });
    return (
      <section>
        <h2>
          <Icon name="list-checks" size={20} />
          {ui("待办事项", "Tasks")}<small>{total == null ? "…" : pending.length + ui(" 项", "")}</small>
          <button className="link" onClick={add}>
            <Icon name="plus" />
            {ui("添加", "Add")}
          </button>
        </h2>
        <div className="box">
          {status}
          {suggestions}
          {pending.length
            ? pending.slice(0, 10).map((t) => row(t, "home"))
            : !status && !suggestions?.length &&
              (total ? (
                <p className="empty">
                  {visible.length < total ? ui("暂无可见的未完成待办", "No open tasks") : ui("今天的待办已全部完成", "All done today")}
                </p>
              ) : !props.s.canListTokens ? (
                <p className="empty">{ui("暂无待办", "No tasks")}</p>
              ) : (
                <div className="guide">
                  {ui("这里显示", "Tasks from ")}
                  <button className="link" onClick={() => go(ui("智能整理设置", "Organization settings"))}>
                    {ui("智能整理", "Smart organization")}
                  </button>
                  {ui("提取的待办和", " and ")}
                  <button className="link" onClick={() => go(ui("Agent 接入", "Agent connections"))}>
                    {ui("接入 Agent", "Connect agent")}
                  </button>
                  {ui("推送的待办。", " appear here.")}
                </div>
              ))}
          <button className="more link" onClick={() => go(ui("待办与日程", "Agenda"))}>
            {ui("查看待办与日程", "View agenda")}
            <Icon name="chevron-right" />
          </button>
        </div>
        {editor()}
      </section>
    );
  }

  const current = today.startsWith(month);
  const anchor = selected || (current ? today : month + "-01");
  const groups = new Map<string, TodoItem[]>([[anchor, []]]);
  const counts = new Map<string, number>();
  for (const t of visible) {
    if (filter && filter !== t.status) continue;
    const day = localDayKey(t.due) || "";
    if (calendar && day.startsWith(calendar)) counts.set(day, (counts.get(day) || 0) + 1);
    if (day ? !day.startsWith(month) : !current) continue;
    const group = groups.get(day) || [];
    group.push(t);
    groups.set(day, group);
  }
  const days = [...groups.keys()].sort();
  const earlier = days.filter((key) => key && current && key < today);
  const shown = Math.max(
    depth,
    selected && selected < today ? earlier.filter((key) => key >= selected).length : 0,
  );
  const more = shown < earlier.length;
  const change = (month: string) => {
    setMonth(month);
    select("");
    setDepth(0);
    if (agenda.current) agenda.current.scrollTop = 0;
  };
  const choose = (date: string) => {
    if (date && !date.startsWith(month)) change(date.slice(0, 7));
    select(date);
    if (!date) setDepth(31);
    else if (date === selected)
      agenda.current?.querySelector(".focusedDay")?.scrollIntoView({ block: "nearest" });
  };
  const controls = (
    <>
      <button className="square" aria-label={ui("选择日期", "Choose date")} aria-haspopup="dialog" onClick={() => browse(month)}>
        <Icon name="calendar-days" />
      </button>
      <div className="filters">
        {[
          ["", ui("全部", "All")],
          ["open", ui("未完成", "Open")],
          ["done", ui("已完成", "Done")],
        ].map(([id, title]) => (
          <button
            key={id}
            className={filter === id ? "active" : ""}
            aria-pressed={id === filter}
            onClick={() => setFilter(id)}
          >
            {title}
          </button>
        ))}
      </div>
      <button className="axis" onClick={() => setAxis(!axis)}>
        <Icon name="history" />
        {axis ? ui("隐藏", "Hide") : ui("显示", "Show")}{ui("时间轴", "Timeline")}
      </button>
    </>
  );
  return (
    <>
      {props.tools ? createPortal(controls, props.tools) : <div className="agendaTools">{controls}</div>}
      <RecentFocusCard s={props.s} onReviewed={reloadReviews} />
      <div className="split journal taskJournal">
        <section
          className="box agenda"
          ref={agenda}
          onScroll={props.s.remoteSnapshots ? e => props.s.tabState.set(page + ":agendaScroll", e.currentTarget.scrollTop) : undefined}
          onWheel={(e) => {
            if (
              more &&
              e.deltaY < 0 &&
              e.currentTarget.scrollTop <= 1 &&
              Date.now() - lastLoad.current > 550
            ) {
              previousHeight.current = e.currentTarget.scrollHeight;
              lastLoad.current = Date.now();
              setDepth(shown + 1);
            }
          }}
        >
          {status}
          {!filter && suggestions}
          {more && (
            <button className="more link" onClick={() => setDepth(shown + 1)}>
              {ui("↑　加载更早记录", "↑ Load earlier")}
            </button>
          )}
          {total != null &&
            days.map((day) => {
              if (more && day && day <= earlier[earlier.length - shown - 1]) return null;
              const items = groups.get(day)!;
              const rel = day && shortDayLabel(day);
              const chosen = day && day === selected;
              return (
                <Fragment key={day}>
                  <h3 data-date={day} className={chosen ? "focusedDay" : ""}>
                    {!day
                      ? ui("未定日期", "No date")
                      : (rel === ui("今天", "Today") || rel === ui("明天", "Tomorrow") ? rel + "　" : "") + dateLabel(day)}
                    {day && (
                      <button
                        className="dayAdd"
                        aria-label={ui("添加 ", "Add task for ") + dateLabel(day) + ui("的待办", "")}
                        onClick={() => edit({ day })}
                      >
                        <Icon name="plus" />
                      </button>
                    )}
                  </h3>
                  {items.length ? (
                    items
                      .sort((a, b) => localClockTime(a.due).localeCompare(localClockTime(b.due)))
                      .map((t) => (
                        <div key={t.id} className={chosen ? "event chosenEvent" : "event"}>
                          {axis && localClockTime(t.due) && <time>{localClockTime(t.due)}</time>}
                          {row(t, "agenda")}
                        </div>
                      ))
                  ) : (
                    <div className={chosen ? "event chosenEvent" : "event"}>
                      <p className="empty">
                        {props.s.mobile ? (filter ? ui("无匹配待办", "No matching tasks") : ui("当天无待办", "No tasks for this day")) :
                          filter ? ui("当天没有符合筛选条件的记录。", "Nothing matches these filters on this day.") : ui("当天没有待办。", "No tasks on this day.")}
                      </p>
                    </div>
                  )}
                </Fragment>
              );
            })}
        </section>
      </div>
      {calendar && (
        <Modal title={ui("选择日期", "Choose date")} close={() => browse("")}>
          <AgendaCalendar
            month={calendar}
            selected={selected}
            choose={date => {
              if (!date) change(calendar);
              choose(date);
              browse("");
            }}
            change={browse}
            counts={counts}
          />
        </Modal>
      )}
      {editor((due) => {
        setFilter("");
        choose(localDayKey(due) || today);
      })}
    </>
  );
}
