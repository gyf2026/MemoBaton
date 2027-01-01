import { ui } from "../../shared/src/ui.ts";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { isAgentGrant } from "@memobaton/shared";
import type {
  ProjectSessionItem as Chat,
  ProjectSessionsResponse,
  ProjectTurnItem,
  ProjectTurnsResponse,
  ProjectRecord,
  TokenRecord,
} from "@memobaton/shared";
import {
  groupProjectSessions,
  loadPinnedProjects,
  localClockTime,
  localDayKey,
  progressLines,
  recentRows,
  savePinnedProjects,
  sessionTitle,
  shortDayLabel,
  sourceLabel,
  summarizeAgentStatus,
  type Activity,
  timeTooltip,
} from "./domain";
import { useTabState, useAction, useRead, useSnapshot, usePagePrefix, useSourceLabels } from "./hooks";
import type { Session } from "./session";
import { Logo } from "./Logo";
import { Icon } from "./Visual";
import { AgendaProgress } from "./Agenda";
import "./conversations.css";

type Props = {
  s: Session;
  go: (page: string) => void;
  page: string;
  hidden: ReadonlySet<string>;
  hide: (key: string, label: string) => void;
};
type ListProps = Props & { tokens: TokenRecord[] };
const library = ui("AI 交互汇总", "AI conversations");
const projectOf = (r: Chat) => (typeof r.project_id === "string" ? r.project_id : "");
const evidenceId = (r: Chat) => (r.session_id ? "" : r.material_id || r.latest_material_id || "");
// A sessionless report is its own record, even when two came from the same token.
export function chatPath(r: Chat, page: string) {
  return "read:" + JSON.stringify([projectOf(r), r.agent, r.session_id || "", evidenceId(r), page]);
}
export function chatKey(r: Chat) {
  const ids = [projectOf(r), r.agent, r.session_id || ""];
  if (!r.session_id) ids.push(evidenceId(r));
  return "chat:" + JSON.stringify(ids);
}
function visible(r: Chat, hidden: ReadonlySet<string>) {
  const pid = projectOf(r);
  return (!pid || !hidden.has("project:" + pid)) && !hidden.has(chatKey(r));
}
function accent(id: string) {
  let hash = 0;
  for (let i = 0; i < id.length; i++) hash = (hash * 31 + id.charCodeAt(i)) | 0;
  return { "--c": ["#1664c5", "#087765", "#a55821", "#96508f"][Math.abs(hash) % 4] } as CSSProperties;
}

function ProjectTag({
  id,
  name,
  go,
  className,
}: {
  id: string;
  name: string;
  go: Props["go"];
  className?: string;
}) {
  return (
    <button className={className} title={name} onClick={() => go("p:" + id)}>
      <span className="tag chat-tag" style={accent(id)}>
        <Icon name="folder" size={14} />
        <span>{name}</span>
      </span>
    </button>
  );
}

function chatDeletePayload(r: Chat) {
  const projectId = projectOf(r);
  return {
    project_id: projectId || undefined,
    agent: r.agent,
    session_id: r.session_id || undefined,
    material_id: r.material_id || r.latest_material_id || undefined,
  };
}

function useChatMultiSelect(
  s: Session,
  selectableRows: Chat[],
  hide: Props["hide"],
  reload: () => void,
) {
  const [multiSelect, setMultiSelect] = useState(false);
  const [picked, setPicked] = useState<Set<string>>(() => new Set());
  const [batchBusy, setBatchBusy] = useState(false);
  const [batchStatus, setBatchStatus] = useState("");
  const holdTimer = useRef<number>(0);
  const holdOrigin = useRef<{ x: number; y: number } | null>(null);
  const longPressFired = useRef(false);
  const suppressClickKey = useRef<string | null>(null);
  const suppressUntil = useRef<number>(0);

  const clearHold = () => {
    if (holdTimer.current) {
      window.clearTimeout(holdTimer.current);
      holdTimer.current = 0;
    }
    holdOrigin.current = null;
  };
  useEffect(() => clearHold, []);
  useEffect(() => {
    if (!multiSelect) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !batchBusy) {
        clearHold();
        setMultiSelect(false);
        setPicked(new Set());
        setBatchStatus("");
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [multiSelect, batchBusy]);

  const enterMultiSelect = () => {
    setMultiSelect(true);
    setPicked(new Set());
    setBatchStatus("");
  };
  const exitMultiSelect = () => {
    if (batchBusy) return;
    clearHold();
    setMultiSelect(false);
    setPicked(new Set());
    setBatchStatus("");
  };
  const togglePick = (key: string) => {
    setPicked((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };
  const selectedRows = selectableRows.filter((r) => picked.has(chatKey(r)));
  const allKeys = selectableRows.map((r) => chatKey(r));
  const allSelected = allKeys.length > 0 && selectedRows.length === allKeys.length;

  const runBatchDelete = async () => {
    if (!selectedRows.length || batchBusy) return;
    const confirmed = window.confirm(
      ui(
        `彻底删除选中的 ${selectedRows.length} 条已上报会话？删除后无法恢复。`,
        `Permanently delete ${selectedRows.length} selected reported sessions? This cannot be undone.`,
      ),
    );
    if (!confirmed) return;
    const sessionSignal = s.client.sessionSignal;
    if (sessionSignal.aborted) return;
    setBatchBusy(true);
    let okCount = 0;
    const failed: string[] = [];
    let firstError = "";
    try {
      for (let i = 0; i < selectedRows.length; i += 1) {
        if (sessionSignal.aborted) break;
        const row = selectedRows[i];
        const key = chatKey(row);
        setBatchStatus(
          ui(`正在删除会话 ${i + 1}/${selectedRows.length}…`, `Deleting session ${i + 1}/${selectedRows.length}…`),
        );
        try {
          await s.client.deleteAgentSession(chatDeletePayload(row));
          okCount += 1;
        } catch (err) {
          if (sessionSignal.aborted) break;
          failed.push(key);
          if (!firstError) {
            firstError = err instanceof Error ? err.message : ui("删除失败", "Delete failed");
          }
        }
      }
      if (sessionSignal.aborted) return;
      s.remoteSnapshots?.invalidate();
      reload();
      if (!failed.length) {
        setMultiSelect(false);
        setPicked(new Set());
        setBatchStatus(ui(`已删除 ${okCount} 条会话`, `Deleted ${okCount} sessions`));
      } else {
        setPicked(new Set(failed));
        setBatchStatus(
          ui(
            `已删除 ${okCount} 条，失败 ${failed.length} 条${firstError ? "：" + firstError : ""}`,
            `Deleted ${okCount}, failed ${failed.length}${firstError ? ": " + firstError : ""}`,
          ),
        );
      }
    } finally {
      setBatchBusy(false);
    }
  };

  const rowSelect = (r: Chat) => {
    if (!s.canListTokens) return undefined;
    const key = chatKey(r);
    return {
      active: multiSelect,
      picked: picked.has(key),
      onToggle: () => togglePick(key),
      suppressClick: () => {
        if (suppressClickKey.current === key && Date.now() <= suppressUntil.current) {
          suppressClickKey.current = null;
          return true;
        }
        suppressClickKey.current = null;
        return false;
      },
      holdProps: {
        onContextMenu: (e: React.MouseEvent) => e.preventDefault(),
        onPointerDown: (e: React.PointerEvent) => {
          if (!e.isPrimary || (e.pointerType === "mouse" && e.button !== 0)) return;
          if (multiSelect || batchBusy) return;
          clearHold();
          holdOrigin.current = { x: e.clientX, y: e.clientY };
          holdTimer.current = window.setTimeout(() => {
            holdTimer.current = 0;
            holdOrigin.current = null;
            longPressFired.current = true;
            suppressClickKey.current = key;
            suppressUntil.current = Date.now() + 2000;
            setMultiSelect(true);
            setPicked(new Set([key]));
            setBatchStatus("");
            navigator.vibrate?.(15);
          }, 450);
        },
        onPointerMove: (e: React.PointerEvent) => {
          if (!holdOrigin.current) return;
          if (Math.hypot(holdOrigin.current.x - e.clientX, holdOrigin.current.y - e.clientY) > 14) {
            clearHold();
          }
        },
        onPointerUp: () => {
          clearHold();
          if (longPressFired.current) {
            longPressFired.current = false;
            suppressUntil.current = Date.now() + 400;
          }
        },
        onPointerCancel: clearHold,
        onPointerLeave: (e: React.PointerEvent) => {
          if (e.pointerType === "mouse") clearHold();
        },
      },
    };
  };

  const batchBar = (
    <>
      {multiSelect && (
        <div className="voiceBatchBar" role="region" aria-label={ui("批量操作", "Batch actions")}>
          <span className="voiceBatchCount">
            {ui(`已选 ${selectedRows.length} 项`, `${selectedRows.length} selected`)}
          </span>
          <button
            type="button"
            disabled={batchBusy || !allKeys.length}
            onClick={() => setPicked(allSelected ? new Set() : new Set(allKeys))}
          >
            {allSelected ? ui("取消全选", "Clear all") : ui("全选", "Select all")}
          </button>
          <button
            type="button"
            disabled={batchBusy || !selectedRows.length}
            onClick={() => {
              for (const row of selectedRows) {
                hide(chatKey(row), sessionTitle(row));
              }
              setMultiSelect(false);
              setPicked(new Set());
              setBatchStatus(ui(`已隐藏 ${selectedRows.length} 项`, `Hidden ${selectedRows.length} items`));
            }}
          >
            {ui("隐藏", "Hide")}
          </button>
          <button
            type="button"
            className="danger"
            disabled={batchBusy || !selectedRows.length}
            onClick={() => void runBatchDelete()}
          >
            {ui("删除", "Delete")}
          </button>
          <button type="button" disabled={batchBusy} onClick={exitMultiSelect}>
            {ui("取消", "Cancel")}
          </button>
        </div>
      )}
      {batchStatus && <output className="voiceBatchStatus">{batchStatus}</output>}
    </>
  );

  return { multiSelect, enterMultiSelect, rowSelect, batchBar };
}

type ChatRowSelect = {
  active: boolean;
  picked: boolean;
  onToggle: () => void;
  suppressClick: () => boolean;
  holdProps: Record<string, unknown>;
};

function ChatRow({
  r,
  go,
  hide,
  tokens,
  page,
  projectName,
  select,
}: { r: Chat; projectName?: string; select?: ChatRowSelect } & Pick<
  ListProps,
  "go" | "hide" | "tokens" | "page"
>) {
  const id = projectOf(r),
    home = page === ui("今天", "Today");
  const agent = sourceLabel(r.agent, tokens);
  const title = sessionTitle(r);
  const when = r.occurred_at || r.received_at;
  const key = chatKey(r);
  const path = chatPath(r, page);
  const cls = ["row", "chat-row", select?.active && select.picked ? "selectedEvent" : ""]
    .filter(Boolean)
    .join(" ");
  return (
    <div
      className={cls}
      data-multi-select={select ? "true" : undefined}
      {...(select?.holdProps || {})}
    >
      <button
        className="entry"
        aria-pressed={select?.active ? select.picked : undefined}
        onClick={() => {
          if (select?.suppressClick()) return;
          if (select?.active) {
            select.onToggle();
            return;
          }
          go(path);
        }}
      >
        {select?.active && (
          <span className={"selectMark" + (select.picked ? " checked" : "")} aria-hidden="true">
            {select.picked ? "✓" : ""}
          </span>
        )}
        <span className="stamp" title={timeTooltip(r.occurred_at, r.received_at)}>
          <Logo name={agent} />
          {localClockTime(when)}
        </span>
        <span className="summary">
          <strong>
            <span>{title}</span>
            <small>{agent}</small>
            <em>{r.session_id ? r.turn_count + ui(" 轮", r.turn_count === 1 ? " turn" : " turns") : ui("独立记录", "Standalone record")}</em>
          </strong>
          {r.latest_user_preview && r.latest_user_preview !== title && (
            <span className="desc">
              <b>{ui("最新记录", "Latest")}</b>
              {r.latest_user_preview}
            </span>
          )}
        </span>
      </button>
      {home ? (
        id ? (
          <ProjectTag id={id} name={projectName || id} go={go} className="projectlink" />
        ) : (
          <span className="tag plain">{ui("独立对话", "Standalone conversation")}</span>
        )
      ) : (
        <small className="date">{shortDayLabel(localDayKey(when) || "")}</small>
      )}
      <button className="hideItem" onClick={() => hide(key, title)}>
        {home && id ? ui("隐藏对话", "Hide conversation") : ui("隐藏", "Hide")}
      </button>
      {home && id && (
        <button className="hideItem" onClick={() => hide("project:" + id, projectName || id)}>
          {ui("隐藏项目", "Hide project")}
        </button>
      )}
    </div>
  );
}

// Cursor chains are scoped to the query and authenticated view. Never keep stale
// material on a failed read (the grant may just have been revoked).
type Page<T> = { items: T[]; has_more: boolean; next_cursor: string | null };
function usePages<T>(fetchPage: (signal: AbortSignal, cursor?: string) => Promise<Page<T>>, scope = "", session: Session | null = null) {
  const result = usePagePrefix(session, scope, async (signal, cursor) => {
    const page = await fetchPage(signal, cursor);
    return { items: page.items, next: page.has_more ? page.next_cursor : null };
  });
  const items = result.data?.items ?? [];
  function more(label: string) {
    if (result.error)
      return (
        <p role="alert">
          {result.error}{" "}
          <button
            className="link"
            onClick={result.reload}
          >
            {ui("重新读取", "Reload")}
          </button>
        </p>
      );
    if (!result.data)
      return (
        <p className="empty" role="status">
          {ui("正在读取…", "Loading…")}
        </p>
      );
    if (result.data.next)
      return (
        <button className="more link" disabled={result.pending} onClick={result.more}>
          {label}
        </button>
      );
    return null;
  }
  return { items, more, loaded: !!result.data, reload: result.reload };
}

function Welcome({ go }: Pick<Props, "go">) {
  return (
    <div className="start agentWelcome">
      <div className="logos">
        {["Codex", "Gemini", "WorkBuddy", "DeepSeek Harness"].map((name) => (
          <span key={name} role="img" aria-label={name === "DeepSeek Harness" ? "DSH · DeepSeek Harness" : name} title={name}>
            <Logo name={name} />
          </span>
        ))}
        <span role="img" aria-label={ui("更多", "More")}>…</span>
      </div>
      <h2>{ui("接入第一个 Agent", "Connect your first agent")}</h2>
      <button className="primary" onClick={() => go(ui("Agent 接入", "Agent connections"))}>
        {ui("接入 Agent", "Connect agent")}
      </button>
    </div>
  );
}

export function conversationQueries(s: Session, home: boolean, since?: string, query?: string) {
  const scope = JSON.stringify([s.preferenceKey, home ? "24h" : since, query, home]);
  const windowStart = () => home ? new Date(Date.now() - 86400000).toISOString() : since;
  const independent = (a: AbortSignal, cursor?: string) =>
    s.client.context<ProjectSessionsResponse>(
      "list_agent_conversations",
      { since: windowStart(), query, cursor, limit: home ? 12 : 50 },
      a,
    );
  // The catalog gives only the latest material per project. Keep its cursor
  // separate from each project’s session cursor while paging the index.
  type Batch = { catalog?: string; projects: Array<{ id: string; cursor?: string }> };
  const groups = async (a: AbortSignal, cursor?: string) => {
    const batch: Batch = cursor ? JSON.parse(cursor) : { projects: [] };
    if (!batch.projects.length) {
      const catalog = await s.client.context<ProjectSessionsResponse>(
        "list_project_history",
        { since: windowStart(), cursor: batch.catalog, limit: home ? 6 : 10 },
        a,
      );
      batch.catalog = catalog.next_cursor || undefined;
      batch.projects = catalog.items.map((r) => ({ id: projectOf(r) }));
    }
    const items = await Promise.all(
      batch.projects.map(async ({ id, cursor }) => {
        const result = await s.client.getProjectSessions(
          id,
          { since: windowStart(), query, cursor, limit: home ? 5 : 30 },
          a,
        );
        return { id, rows: result.items, next: result.next_cursor };
      }),
    );
    batch.projects = items.flatMap((g) => (g.next ? [{ id: g.id, cursor: g.next }] : []));
    const has_more = !!batch.catalog || batch.projects.length > 0;
    return { items, has_more, next_cursor: has_more ? JSON.stringify(batch) : null };
  };
  return { scope, independent, groups };
}

export function useConversations(
  s: Session,
  hidden: ReadonlySet<string>,
  since?: string,
  query?: string,
  home = false,
) {
  const session = query === undefined ? s : null;
  const { scope, independent: chatsPage, groups: projectsPage } = conversationQueries(s, home, since, query);
  const independent = usePages(chatsPage, "independent:" + scope, session);
  const groups = usePages(projectsPage, "groups:" + scope, session);
  const chats = independent.items.filter((r) => visible(r, hidden));
  const byId = new Map<string, Chat[]>();
  for (const group of groups.items) {
    if (hidden.has("project:" + group.id)) continue;
    const rows = byId.get(group.id) || [];
    rows.push(...group.rows.filter((r) => visible(r, hidden)));
    byId.set(group.id, rows);
  }
  const bundles = [...byId].map(([id, rows]) => ({ id, rows }));
  const all = [...bundles.flatMap((g) => g.rows), ...chats];

  const rows = all.sort(
    (a, b) =>
      Date.parse(b.occurred_at || b.received_at || "") - Date.parse(a.occurred_at || a.received_at || ""),
  );
  return {
    rows,
    loaded: groups.loaded && independent.loaded,
    more: (
      <>
        {groups.more(ui("加载更多项目对话", "More project conversations"))}
        {independent.more(ui("加载更多非项目对话", "More conversations outside projects"))}
      </>
    ),
    groups,
    independent,
    bundles,
    chats,
    reload: () => {
      groups.reload();
      independent.reload();
    },
  };
}

function ConversationsIndex(props: ListProps & { needsSetup: boolean }) {
  const { s, page, go, hide, hidden, tokens, needsSetup } = props;
  const home = page === ui("今天", "Today");
  const [selected, filter] = useTabState(s, page + ":agent", "");
  const [scheduled, schedule] = useTabState(s, page + ":scheduled", false);
  const [projectsOpen, setProjectsOpen] = useTabState(s, page + ":projectsOpen", true);
  const [nonProjectOpen, setNonProjectOpen] = useTabState(s, page + ":nonProjectOpen", true);
  const [collapsedProjects, setCollapsedProjects] = useState<Set<string>>(() => new Set());
  const toggleProjectOpen = (id: string) => {
    setCollapsedProjects((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };
  const [pinned, pin] = useState(() => loadPinnedProjects(s.preferenceKey));
  const projects = useSnapshot(s, "projects", (a) => s.client.listProjects({}, a));
  const {
    rows: all,
    groups,
    independent,
    bundles,
    chats,
    reload,
  } = useConversations(s, hidden, undefined, undefined, home);
  const names = new Map(projects.data?.items.map((p) => [p.id, p.display_name]));
  const name = (id: string) => names.get(id) || id;
  const sources = Array.from(new Set(all.map((r) => r.agent)));
  const agent = sources.includes(selected) ? selected : "";
  const matches = (r: Chat) => !agent || r.agent === agent;
  const filtered = chats.filter(matches);
  const clusters = bundles
    .map((g) => ({ ...g, rows: g.rows.filter(matches) }))
    .filter((g) => g.rows.length)
    .sort((a, b) => Number(pinned.includes(b.id)) - Number(pinned.includes(a.id)));
  const visibleProjectRows = projectsOpen
    ? clusters.flatMap((g) => (collapsedProjects.has(g.id) ? [] : g.rows))
    : [];
  const visibleIndependentRows = nonProjectOpen ? filtered : [];
  const selectableRows = home ? [] : [...visibleProjectRows, ...visibleIndependentRows];
  const ms = useChatMultiSelect(s, selectableRows, hide, reload);
  const entry = (r: Chat) => (
    <ChatRow
      {...props}
      r={r}
      projectName={name(projectOf(r))}
      key={chatKey(r)}
      select={home ? undefined : ms.rowSelect(r)}
    />
  );
  const ready = groups.loaded && independent.loaded;
  const welcome = needsSetup && <Welcome go={go} />;
  if (home) {
    const recent = recentRows(
      bundles.flatMap((g) => g.rows.slice(0, 1)),
      chats,
    );
    return (
      <>
        {welcome}
        {recent.map(entry)}
        {!ready && groups.more(ui("更多项目", "More projects"))}
        {!ready && independent.more(ui("更多对话", "More conversations"))}
        {!welcome && ready && !recent.length && <p className="empty">{s.mobile ? ui("暂无可见对话", "No visible conversations") : ui("最近 24 小时没有可见的对话", "No visible conversations in the last 24 hours")}</p>}
        <button className="more link" onClick={() => go(library)}>
          {ui("查看全部交互", "View all activity")}
          <Icon name="chevron-right" size={14} />
        </button>
      </>
    );
  }
  function toggle(id: string) {
    const next = pinned.includes(id) ? pinned.filter((x) => x !== id) : [...pinned, id];
    savePinnedProjects(s.preferenceKey, next);
    pin(next);
  }
  return (
    <>
      <div className="flex chat-filters" data-ready={ready}>
        <div className="filters">
          {[false, true].map((v) => (
            <button
              key={String(v)}
              aria-pressed={scheduled === v}
              className={scheduled === v ? "active" : ""}
              onClick={() => schedule(v)}
            >
              {v ? ui("Agent 定时任务", "Scheduled agent task") : ui("全部对话", "All conversations")}
            </button>
          ))}
        </div>
        <div className="filters">
          {["", ...sources].map((a) => (
            <button
              key={a}
              aria-pressed={a === agent}
              className={agent === a ? "active" : ""}
              onClick={() => filter(a)}
            >
              {a ? sourceLabel(a, tokens) : ui("全部", "All")}
            </button>
          ))}
          {s.canListTokens && !ms.multiSelect && selectableRows.length > 0 && (
            <button type="button" onClick={ms.enterMultiSelect}>
              {ui("多选", "Select")}
            </button>
          )}
        </div>
      </div>
      {ms.batchBar}
      {welcome}
      {scheduled ? (
        <>
          <Runs rows={all.filter(matches)} name={name} {...props} />
          {groups.more(ui("加载更多项目对话", "More project conversations"))}
          {independent.more(ui("加载更多非项目对话", "More conversations outside projects"))}
        </>
      ) : (
        <div className="columns">
          <section>
            <h2 className="chat-section-head">
              <button onClick={() => go("projects")}>
                <Icon name="folders" />
                {ui("项目对话", "Project conversations")}
                {groups.loaded && <small>{clusters.length}</small>}
                <Icon name="chevron-right" size={14} />
              </button>
              <button
                type="button"
                className="chat-collapse-btn"
                aria-expanded={projectsOpen}
                aria-label={projectsOpen ? ui("收起项目对话", "Collapse project conversations") : ui("展开项目对话", "Expand project conversations")}
                onClick={() => setProjectsOpen(!projectsOpen)}
              >
                <Icon name={projectsOpen ? "chevron-down" : "chevron-right"} size={16} />
              </button>
            </h2>
            {projectsOpen && (
              <div className="scroll">
                {clusters.map(({ id, rows }) => {
                  const isOpen = !collapsedProjects.has(id);
                  return (
                    <div className="bundle" key={id} style={accent(id)}>
                      <div className="flex bundle-head">
                        <ProjectTag id={id} name={name(id)} go={go} />
                        <small className="bundle-count">{rows.length} {ui("个会话", rows.length === 1 ? "session" : "sessions")}</small>
                        <button className="hideItem" onClick={() => hide("project:" + id, name(id))}>
                          {ui("隐藏项目", "Hide project")}
                        </button>
                        <button className="link" aria-pressed={pinned.includes(id)} onClick={() => toggle(id)}>
                          <Icon name="pin" size={14} />
                          {pinned.includes(id) ? ui("已置顶", "Pinned") : ui("置顶", "Pin")}
                        </button>
                        <button
                          type="button"
                          className="chat-collapse-btn"
                          aria-expanded={isOpen}
                          aria-label={isOpen ? ui("收起该项目会话", "Collapse project sessions") : ui("展开该项目会话", "Expand project sessions")}
                          onClick={() => toggleProjectOpen(id)}
                        >
                          <Icon name={isOpen ? "chevron-down" : "chevron-right"} size={16} />
                        </button>
                      </div>
                      {isOpen && rows.map(entry)}
                    </div>
                  );
                })}
                {groups.loaded && !clusters.length && <p className="empty">{ui("没有匹配的会话", "No matching sessions")}</p>}
                {groups.more(ui("加载更多项目对话", "More project conversations"))}
                {!clusters.length && (
                  <button className="more link" onClick={() => go("projects")}>
                    {ui("全部项目与新建项目", "Browse or create projects")}
                  </button>
                )}
              </div>
            )}
          </section>
          <section>
            <h2 className="chat-section-head">
              <span className="chat-section-label">
                <Icon name="messages-square" size={19} />
                {ui("非项目对话", "Outside projects")}
                {independent.loaded && <small>{filtered.length}</small>}
              </span>
              <button
                type="button"
                className="chat-collapse-btn"
                aria-expanded={nonProjectOpen}
                aria-label={nonProjectOpen ? ui("收起非项目对话", "Collapse non-project conversations") : ui("展开非项目对话", "Expand non-project conversations")}
                onClick={() => setNonProjectOpen(!nonProjectOpen)}
              >
                <Icon name={nonProjectOpen ? "chevron-down" : "chevron-right"} size={16} />
              </button>
            </h2>
            {nonProjectOpen && (
              <div className="scroll">
                {filtered.map(entry)}
                {independent.loaded && !filtered.length && <p className="empty">{ui("没有匹配的会话", "No matching sessions")}</p>}
                {independent.more(ui("加载更多对话", "Load more conversations"))}
              </div>
            )}
          </section>
        </div>
      )}
    </>
  );
}

function Runs({ rows, name, ...props }: ListProps & { rows: Chat[]; name: (id: string) => string }) {
  const byOrigin = new Map<string, Chat[]>();
  for (const row of rows) {
    const key = JSON.stringify([projectOf(row), row.agent]);
    const group = byOrigin.get(key) || [];
    group.push(row);
    byOrigin.set(key, group);
  }
  const runs = [...byOrigin.entries()].flatMap(([key, chats]) =>
    groupProjectSessions(chats).scheduled.map((g) => ({ ...g, key: JSON.stringify([key, g.group]) })),
  );
  return runs.length ? (
    runs.map((g) => (
      <section key={g.key}>
        <h2>
          {[name(projectOf(g.items[0])), g.group].filter(Boolean).join(" · ")}
          <small>
            {sourceLabel(g.items[0].agent, props.tokens)} · {g.items.length} {ui("次执行", " runs")}
          </small>
        </h2>
        {g.items.map((r) => (
          <ChatRow key={chatKey(r)} r={r} {...props} />
        ))}
      </section>
    ))
  ) : (
    <p className="empty">{ui("所选来源还没有定时任务记录。", "No scheduled runs for this source.")}</p>
  );
}

function Back({ go, to = library }: { go: Props["go"]; to?: string }) {
  return (
    <button className="back" onClick={() => go(to)}>
      <Icon name="arrow-left" />
      {ui("返回", "Back")}
    </button>
  );
}

function Projects({ s, go, hidden, hide }: Props) {
  const projects = useRead((a) => s.client.listProjects({}, a));
  const history = usePages((a, cursor) =>
    s.client.context<ProjectSessionsResponse>("list_project_history", { limit: 100, cursor }, a),
  );
  const names = new Map(projects.data?.items.map((p) => [p.id, p.display_name]));
  for (const r of history.items) if (!names.has(projectOf(r))) names.set(projectOf(r), projectOf(r));
  const action = useAction();
  return (
    <>
      <Back go={go} />
      <h1>{ui("全部项目", "All projects")}</h1>
      <form
        className="chat-create"
        onSubmit={(e) => {
          e.preventDefault();
          const values = new FormData(e.currentTarget);
          const field = (k: string) => String(values.get(k) || "").trim();
          if (field("project"))
            void action.run(async () => {
              const p = await s.client.createProject({
                id: crypto.randomUUID(),
                display_name: field("project"),
                repo: field("repo") || undefined,
                workspace_path: field("workspace") || undefined,
              });
              go("p:" + p.id);
            });
        }}
      >
        <fieldset disabled={action.busy}>
          <input required name="project" aria-label={ui("项目名称", "Project name")} placeholder={ui("项目名称", "Project name")} />
          <button className="primary">{ui("新建项目", "New project")}</button>
          <details>
            <summary>{ui("绑定仓库或工作区路径（可选）", "Link a repository or workspace (optional)")}</summary>
            <input name="repo" aria-label={ui("仓库地址", "Repository URL")} placeholder={ui("仓库地址", "Repository URL")} />
            <input name="workspace" aria-label={ui("本机工作区路径", "Local workspace path")} placeholder={ui("本机工作区路径", "Local workspace path")} />
          </details>
        </fieldset>
        <output>{action.message}</output>
      </form>
      {projects.error && (
        <p role="alert">
          {projects.error}
          <button onClick={projects.reload}>{ui("重新读取", "Reload")}</button>
        </p>
      )}
      {[...names]
        .filter(([id]) => !hidden.has("project:" + id))
        .map(([id, name]) => (
          <div className="hideRow" key={id}>
            <ProjectTag id={id} name={name} go={go} className="line" />
            <button className="hideItem" onClick={() => hide("project:" + id, name)}>
              {ui("隐藏项目", "Hide project")}
            </button>
          </div>
        ))}
      {history.more(ui("加载更多项目", "Load more projects"))}
    </>
  );
}

function ProjectSettings({
  s,
  id,
  project,
  reload,
}: {
  s: Session;
  id: string;
  project: Partial<ProjectRecord> | undefined;
  reload: () => void;
}) {
  const action = useAction();
  const c = s.client;
  const llm = useRead((a) => s.canListTokens ? c.getLlmStatus(a) : Promise.resolve(undefined));
  const [name, rename] = useState<string>(),
    [notes, edit] = useState<string>();
  return (
    <details className="chat-config">
      <summary>{ui("编辑项目与绑定", "Edit project and links")}</summary>
      <fieldset disabled={action.busy || !project}>
        <label>
          {ui("项目名称", "Project name")}
          <input value={name ?? project?.display_name ?? id} onChange={(e) => rename(e.target.value)} />
        </label>
        <label>
          {ui("手动备注", "Manual notes")}
          <textarea
            rows={2}
            value={notes ?? project?.manual_notes ?? ""}
            onChange={(e) => edit(e.target.value)}
          />
        </label>
        <button
          className="primary"
          disabled={(name === undefined && notes === undefined) || name?.trim() === ""}
          onClick={() =>
            action.run(async () => {
              await c.updateProject(id, { display_name: name?.trim(), manual_notes: notes });
              rename(undefined);
              edit(undefined);
              reload();
              return ui("项目信息已更新", "Project updated");
            })
          }
        >
          {ui("保存项目信息", "Save project")}
        </button>
        <h3>{ui("项目绑定", "Project links")}</h3>
        {project?.bindings?.map((b) => (
          <div className="flex" key={b.id}>
            <small>
              {b.kind} · {b.value}
            </small>
            <button
              onClick={() => {
                if (confirm(ui("移除绑定「", "Unlink “") + b.value + ui("」？", "”?")))
                  void action.run(async () => {
                    await c.removeProjectBinding(id, b.id);
                    reload();
                    return ui("绑定已移除", "Link removed");
                  });
              }}
            >
              {ui("移除", "Remove")}
            </button>
          </div>
        ))}
        <form
          onSubmit={(e) => {
            e.preventDefault();
            const form = e.currentTarget,
              values = new FormData(form),
              value = String(values.get("binding")).trim();
            if (value)
              void action.run(async () => {
                await c.addProjectBinding(id, {
                  kind: values.get("kind") as "repo" | "workspace" | "alias",
                  value,
                  manual: true,
                });
                form.reset();
                reload();
                return ui("已添加绑定", "Link added");
              });
          }}
        >
          <select name="kind" aria-label={ui("绑定类型", "Link type")}>
            <option value="repo">{ui("仓库", "Repository")}</option>
            <option value="workspace">{ui("工作区", "Workspace")}</option>
            <option value="alias">{ui("别名", "Alias")}</option>
          </select>
          <input name="binding" aria-label={ui("绑定值", "Link value")} required placeholder={ui("绑定值（如仓库 URL 或路径）", "Repository URL or path")} />
          <button>{ui("添加绑定", "Add link")}</button>
        </form>
        {llm.data?.enabled && (
          <button
            className="link"
            onClick={() =>
              action.run(async () => {
                const result = await c.organizeProject(id);
                reload();
                return result.status === "organized"
                  ? ui("已整理 ", "Organized ") + result.processed_materials + ui(" 条新材料", " new items")
                  : result.status === "skipped_no_new_materials"
                    ? ui("暂无新增材料需要整理", "Nothing new to organize")
                    : result.error || result.status;
              })
            }
          >
            {ui("立即整理项目进度", "Update project progress")}
          </button>
        )}
      </fieldset>
      <output>{action.message}</output>
    </details>
  );
}

function Project(props: ListProps & { id: string }) {
  const { s, id, go, tokens, hidden } = props;
  const detail = useRead((a) => s.client.getProject(id, { recent_limit: 1 }, a));
  const sessions = usePages((a, cursor) => s.client.getProjectSessions(id, { limit: 50, cursor }, a));
  const [selected, filter] = useState("");
  const data = detail.data;
  const project = data?.project as Partial<ProjectRecord> | undefined;
  const rows = sessions.items.filter((r) => visible(r, hidden));
  const agent = rows.some((r) => r.agent === selected) ? selected : "";
  const filtered = rows.filter((r) => !agent || r.agent === agent);
  const ms = useChatMultiSelect(s, filtered, props.hide, () => {
    detail.reload();
    sessions.reload();
  });
  const progress = data?.progress;
  const lines = progressLines(data?.organized_summary?.progress, [
    ...(progress?.open_todos || []),
    ...(progress?.done_todos || []),
  ]);
  return (
    <>
      <Back go={go} />
      <h1 className="chat-title">{project?.display_name || id}</h1>
      {detail.error && (
        <p role="alert">
          {detail.error}
          <button onClick={detail.reload}>{ui("重新读取", "Reload")}</button>
        </p>
      )}
      <div className="split chat-detail">
        <section>
          <h2>
            {ui("项目对话", "Project conversations")} <small>{filtered.length} {ui("个会话", filtered.length === 1 ? "session" : "sessions")}</small>
            <select aria-label={ui("筛选 Agent", "Filter agents")} value={agent} onChange={(e) => filter(e.target.value)}>
              <option value="">{ui("全部 Agent", "All agents")}</option>
              {[...new Set(rows.map((r) => r.agent))].map((a) => (
                <option key={a} value={a}>
                  {sourceLabel(a, tokens)}
                </option>
              ))}
            </select>
            {s.canListTokens && !ms.multiSelect && filtered.length > 0 && (
              <button type="button" className="link" onClick={ms.enterMultiSelect}>
                {ui("多选", "Select")}
              </button>
            )}
          </h2>
          {ms.batchBar}
          {filtered.map((r) => (
            <ChatRow {...props} key={chatKey(r)} r={r} select={ms.rowSelect(r)} />
          ))}
          {sessions.loaded && !filtered.length && <p className="empty">{ui("没有可见的对话", "No visible conversations")}</p>}
          {sessions.more(ui("加载更多会话", "Load more sessions"))}
        </section>
        <aside>
          {s.hasAgenda && <AgendaProgress {...props} projectId={id} />}
          {lines.map((line) => (
            <p key={line}>{line}</p>
          ))}
          {!detail.error && <ProjectSettings id={id} s={s} project={project} reload={detail.reload} />}
        </aside>
      </div>
    </>
  );
}

type Evidence = Omit<ProjectTurnItem, "turn"> & {
  turn?: ProjectTurnItem["turn"] | null;
  items?: { statement?: string; text?: string }[];
};
function Transcript(props: ListProps & { r: Chat; back: string }) {
  const { s, r, go, back, tokens } = props;
  const id = projectOf(r);
  const [axis, toggle] = useState(true);
  const [count, limit] = useState(0);
  const delAction = useAction();
  const projects = useRead((a) => (id ? s.client.listProjects({}, a) : Promise.resolve({ items: [] })));
  const history = usePages<Evidence>(async (a, cursor) => {
    if (!r.session_id) {
      const item = await s.client.context<Evidence>(
        "get_evidence",
        { material_id: evidenceId(r), project_id: id || undefined },
        a,
      );
      return { items: [item], has_more: false, next_cursor: null };
    }
    const query = { agent: r.agent, session_id: r.session_id, order: "desc" as const, limit: 20, cursor };
    return id
      ? s.client.getProjectTurns(id, query, a)
      : s.client.context<ProjectTurnsResponse>("recall", { ...query, mode: "dialogue" }, a);
  });
  const rows = history.items.filter((t) => t.source === r.agent && t.session_id === r.session_id);
  const turns = rows.slice(0, count || undefined).reverse();
  const agent = sourceLabel(r.agent, tokens);
  const explicitTitle = rows.find((t) => t.session_title?.trim())?.session_title?.trim();
  const title =
    explicitTitle ||
    Array.from(rows.at(-1)?.turn?.user?.slice(0, 160) || "")
      .slice(0, 80)
      .join("") ||
    sessionTitle(r);
  return (
    <>
      <Back go={go} to={back} />
      <h1 className="chat-title">{title}</h1>
      <div className="split chat-detail">
        <section>
          {id && (
            <ProjectTag
              id={id}
              name={projects.data?.items.find((p) => p.id === id)?.display_name || id}
              go={go}
              className="source"
            />
          )}
          <article className={axis ? "" : "hiddenTime"}>
            <div className="author">
              <Logo name={agent} />
              <b>{agent}</b>
              <span className="chat-session" title={r.session_id}>
                {r.session_id || ui("独立记录", "Standalone record")}
              </span>
              <span>{rows.length} {ui("轮", rows.length === 1 ? "turn" : "turns")}</span>
              {r.session_id && (
                <select aria-label={ui("显示轮次", "Show turns")} value={count} onChange={(e) => limit(Number(e.target.value))}>
                  <option value={0}>{ui("全部轮次", "All turns")}</option>
                  {[1, 2, 5, 10].map((n) => (
                    <option key={n} value={n}>
                      {ui(`最近 ${n} 轮`, n === 1 ? "Latest turn" : `Last ${n} turns`)}
                    </option>
                  ))}
                </select>
              )}
              <button className="axis" onClick={() => toggle(!axis)}>
                <Icon name="history" />
                {axis ? ui("隐藏时间轴", "Hide timeline") : ui("显示时间轴", "Show timeline")}
              </button>
              {s.canListTokens && (
                <button
                  type="button"
                  className="danger link"
                  disabled={delAction.busy}
                  onClick={() => {
                    if (
                      !window.confirm(
                        ui("彻底删除该已上报会话？删除后无法恢复。", "Permanently delete this reported session? This cannot be undone."),
                      )
                    ) {
                      return;
                    }
                    void delAction.run(async () => {
                      await s.client.deleteAgentSession(chatDeletePayload(r));
                      s.remoteSnapshots?.invalidate();
                      go(back);
                    });
                  }}
                >
                  {ui("删除会话", "Delete session")}
                </button>
              )}
            </div>
            {delAction.message && <p role="alert">{delAction.message}</p>}
            {(!count || !history.loaded || count > rows.length) && history.more(ui("查看更早的原文", "View earlier messages"))}
            {history.loaded && !rows.length && <p className="empty">{ui("没有可见的对话", "No visible conversations")}</p>}
            {turns.map((t) => (
              <div className="turn" key={t.material_id}>
                <time title={timeTooltip(t.occurred_at, t.received_at)}>
                  {shortDayLabel(localDayKey(t.occurred_at || t.received_at) || "")}
                  <br />
                  {localClockTime(t.occurred_at || t.received_at)}
                </time>
                <div>
                  {t.turn?.user && (
                    <>
                      <b>{t.turn.source === "paraphrase" ? ui("转述", "Paraphrase") : ui("我", "Me")}</b>
                      <p>{t.turn.user}</p>
                    </>
                  )}
                  {t.turn?.reply && (
                    <>
                      <b>{agent}</b>
                      <p>{t.turn.reply}</p>
                    </>
                  )}
                  {!t.turn && (
                    <p>
                      {t.items?.map((f) => f.statement || f.text).join("\n") || ui("暂无可显示的正文内容。", "No text to display.")}
                    </p>
                  )}
                </div>
              </div>
            ))}
          </article>
        </section>
        {id && (
          <aside>
            {s.hasAgenda && <AgendaProgress {...props} projectId={id} />}
          </aside>
        )}
      </div>
    </>
  );
}

export function useAgentDirectory(s: Session, page: string, key = page) {
  const index = page === library || page === ui("今天", "Today");
  const directory = useSourceLabels(s, key);
  const tokens = directory.data;
  const showActivity = !s.mobile || index;
  const hasAgent = tokens?.some(t => !t.revoked_at && isAgentGrant(t));
  const enabled = showActivity && hasAgent;
  const activity = useSnapshot(enabled ? s : null, "agentActivity",
    async signal => enabled ? s.client.getAgentActivity(signal) : undefined,
    JSON.stringify([key, enabled]));
  // Grants can change on another device without changing this owner's identity.
  useEffect(() => {
    if (s.remoteSnapshots || !s.canListTokens || !index) return;
    const refresh = () => {
      if (!document.hidden) {
        directory.reload();
        if (enabled) activity.reload();
      }
    };
    window.addEventListener("pageshow", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      window.removeEventListener("pageshow", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [s, index, key, enabled]);
  if (!s.canListTokens || !tokens) return;
  // A failed activity read should not remove labels or imply a first connection.
  const agents = activity.data?.agents;
  const needsSetup = showActivity && (!hasAgent ||
    (Array.isArray(agents) && summarizeAgentStatus(tokens, agents as Activity[]).needsSetup));
  return { tokens, needsSetup };
}

export function Conversations(props: Props) {
  const directory = useAgentDirectory(props.s, props.page);
  return <ConversationContent {...props} directory={directory} />;
}

export function ConversationContent(props: Props & { directory: ReturnType<typeof useAgentDirectory> }) {
  const { page, go, directory } = props;
  const shared = { ...props, tokens: directory?.tokens || [] };
  if (page === "projects") return <Projects {...props} />;
  if (page.startsWith("p:")) return <Project {...shared} key={page} id={page.slice(2)} />;
  if (page.startsWith("read:")) {
    let path: unknown;
    try {
      path = JSON.parse(page.slice(5));
    } catch {
      path = null;
    }
    if (
      !Array.isArray(path) ||
      path.some((x) => typeof x !== "string") ||
      !path[1] ||
      (!path[2] && !path[3])
    )
      return (
        <>
          <Back go={go} />
          <p role="alert">{ui("无法打开这条对话", "Cannot open conversation")}</p>
        </>
      );
    const [project_id, agent, session_id, material_id, back] = path;
    return (
      <Transcript
        key={page}
        {...shared}
        r={{ project_id, agent, session_id, material_id }}
        back={back || library}
      />
    );
  }
  return <ConversationsIndex key={page} {...shared} needsSetup={!!directory?.needsSetup} />;
}
