import { ui } from "../../../shared/src/ui.ts";
import { useEffect, useRef, useState } from "react";
import type { ProjectSessionItem as Chat, ProjectTurnItem } from "@memobaton/shared";
import {
  Conversations as ConversationViews,
  chatKey,
  chatPath,
  useConversations,
} from "../../../shared/ui/Conversations";
import { formatLocalTime, sessionTitle, sourceLabel } from "../../../shared/ui/domain";
import { useRead } from "../../../shared/ui/hooks";
import { Icon } from "../../../shared/ui/Visual";
import { Logo } from "../../../shared/ui/Logo";
import type { MobileSession } from "../session";
import { Back } from "../navigation";
import "./conversations.css";
import { canEditProject } from "./visibility";

type Props = {
  s: MobileSession;
  admin: boolean;
  page: string;
  go: (page: string) => void;
  hidden: ReadonlySet<string>;
  hide: (key: string, label: string) => void;
};
const library = ui("AI 交互汇总", "AI conversations");
const projectOf = (r: Chat) => (typeof r.project_id === "string" ? r.project_id : "");
function useLabels({ s, admin }: Props) {
  const projects = useRead((a) => s.client.listProjects({}, a), s.preferenceKey);
  const sources = useRead(
    (a) => (admin ? s.client.listTokens(a) : Promise.resolve({ tokens: [] })),
    s.preferenceKey,
  );
  const names = new Map(projects.data?.items.map((p) => [p.id, p.display_name]));
  const name = (id: string) => (id ? names.get(id) || id : ui("独立对话", "Standalone conversation"));
  const agent = (r: Chat) => sourceLabel(r.agent, sources.data?.tokens);
  return {
    name,
    agent,
    names,
    projects,
  };
}

export function HomeAI(props: Props) {
  return (
    <section className="homeAI">
      <h2>
        <a
          href="#library"
          data-a="library"
          onClick={(e) => {
            e.preventDefault();
            props.go("library");
          }}
        >
          <Icon name="messages-square" size={20} />
          {ui("AI 交互汇总", "AI chats")}
          <Icon name="chevron-right" size={16} />
        </a>
        <small>{ui("最近 24 小时", "Last 24 hours")}</small>
      </h2>
      <div className="activityFeed">
        <ConversationViews {...props} page={ui("今天", "Today")} />
      </div>
    </section>
  );
}

// Keep the selected phrase in this session only, never in history or the URL.
const selection = new WeakMap<MobileSession, { path: string; query: string }>();
export function SearchAI(props: Props & { query: string; showEmpty?: boolean }) {
  const { s, hidden, query, go } = props;
  const { name, names, agent, projects: catalog } = useLabels(props);
  const result = useConversations(s, hidden, undefined, query);
  const [source, filter] = useState("");
  const sources = new Map(result.rows.map((r) => [r.agent, agent(r)]));
  const selected = sources.has(source) ? source : "";
  const projects = [...names].filter(
    ([id, label]) =>
      !selected &&
      !hidden.has("project:" + id) &&
      (label + " " + id).toLowerCase().includes(query.toLowerCase()),
  );
  return (
    <>
      {sources.size > 1 && (
        <div className="filters" aria-label={ui("筛选 Agent", "Filter agents")}>
          {[["", ui("全部", "All")], ...sources].map(([id, label]) => (
            <button
              key={id}
              aria-pressed={selected === id}
              className={selected === id ? "active" : ""}
              onClick={() => filter(id)}
            >
              {label}
            </button>
          ))}
        </div>
      )}
      {projects.map(([id, label]) => (
        <button key={id} className="hit" onClick={() => go("project:" + id)}>
          <strong>{label}</strong>
          <small>{ui("项目", "Projects")}</small>
        </button>
      ))}
      {result.rows
        .filter((r) => !selected || selected === r.agent)
        .map((r) => {
          const id = projectOf(r),
            material = r.material_id || r.latest_material_id;
          const path =
            query && material
              ? "read:" + JSON.stringify([id, r.agent, r.session_id || "", material, "match"])
              : chatPath(r, "library");
          const preview = r.latest_user_preview;
          return (
            <button
              key={chatKey(r)}
              className="hit"
              onClick={() => {
                selection.set(s, { path, query });
                go(path);
              }}
            >
              <strong>{sessionTitle(r)}</strong>
              <small>
                {name(id)} · {agent(r)} · {formatLocalTime(r.occurred_at || r.received_at)}
              </small>
              {preview && preview !== sessionTitle(r) && preview.toLowerCase().includes(query.toLowerCase())
                ? preview
                : ui("查看原文", "View original")}
            </button>
          );
        })}
      {result.more}
      {catalog.error && (
        <p role="alert">
          {catalog.error}
          <button className="link" onClick={catalog.reload}>
            {ui("重试", "Retry")}
          </button>
        </p>
      )}
      {props.showEmpty && result.loaded && catalog.data && !result.rows.length && !projects.length && (
        <p className="empty">{ui("暂无匹配的对话。", "No matching conversations.")}</p>
      )}
    </>
  );
}

function Highlight({ value, query }: { value: string; query: string }) {
  const start = query ? value.toLowerCase().indexOf(query.toLowerCase()) : -1;
  return start < 0 ? (
    value
  ) : (
    <>
      {value.slice(0, start)}
      <mark>{value.slice(start, start + query.length)}</mark>
      {value.slice(start + query.length)}
    </>
  );
}

type Evidence = Partial<ProjectTurnItem> & {
  project_id?: string | null;
  items?: { statement?: string; state?: string }[];
};
function Match(props: Props & { chat: Chat }) {
  const { chat, s, page, go } = props;
  const id = projectOf(chat);
  const { name, agent } = useLabels(props);
  const { data, error, reload } = useRead(
    (a) =>
      s.client.context<Evidence>(
        "get_evidence",
        { material_id: chat.material_id, project_id: id || undefined },
        a,
      ),
    page,
  );
  const picked = selection.get(s);
  const query = picked?.path === page ? picked.query : "";
  const article = useRef<HTMLElement>(null);
  useEffect(() => {
    article.current?.querySelector("mark")?.scrollIntoView({ block: "center" });
  }, [data]);
  if (error)
    return (
      <p role="alert">
        {error}
        <button className="link" onClick={reload}>
          {ui("重新读取", "Reload")}
        </button>
      </p>
    );
  if (!data) return <p role="status">{ui("正在读取…", "Loading…")}</p>;
  if (
    data.source !== chat.agent ||
    data.session_id !== chat.session_id ||
    (data.project_id || "") !== id ||
    data.material_id !== chat.material_id
  )
    return <p role="alert">{ui("原文与所选会话不符，请重新搜索。", "Source does not match this session. Search again.")}</p>;
  const label = agent(chat);
  const statements = data.items?.filter(
    (i) => i.state !== "retracted" && i.statement?.toLowerCase().includes(query.toLowerCase()),
  );
  return (
    <>
      <h1>{ui("命中原文", "Matching text")}</h1>
      {id && (
        <button className="source" onClick={() => go("project:" + id)}>
          <span className="tag chat-tag">
            <Icon name="folder" size={14} />
            <span>{name(id)}</span>
          </span>
        </button>
      )}
      <article ref={article} className="chat-detail">
        <div className="author">
          <Logo name={label} />
          <b>{label}</b>
          {chat.session_id || ui("独立记录", "Standalone record")} · {formatLocalTime(data.occurred_at || data.received_at)}
        </div>
        {chat.session_id && (
          <button className="link" onClick={() => go(chatPath(chat, "library"))}>
            {ui("查看完整会话", "View full session")}
            <Icon name="chevron-right" />
          </button>
        )}
        <div className="turn">
          <div>
            {data.turn?.user && (
              <>
                <b>{data.turn.source === "paraphrase" ? ui("转述", "Paraphrase") : ui("我", "Me")}</b>
                <p>
                  <Highlight value={data.turn.user} query={query} />
                </p>
              </>
            )}
            {data.turn?.reply && (
              <>
                <b>{label}</b>
                <p>
                  <Highlight value={data.turn.reply} query={query} />
                </p>
              </>
            )}
            {!!statements?.length && (
              <>
                <b>{ui("关联记录", "Related records")}</b>
                <p>
                  <Highlight value={statements.map((i) => i.statement).join("\n")} query={query} />
                </p>
              </>
            )}
          </div>
        </div>
      </article>
    </>
  );
}

function readChat(page: string) {
  try {
    const path: unknown = JSON.parse(page.slice(5));
    if (!Array.isArray(path) || path.some((v) => typeof v !== "string") || !path[1] || (!path[2] && !path[3]))
      return;
    const [project_id, agent, session_id, material_id, origin] = path;
    return { chat: { project_id, agent, session_id, material_id }, origin };
  } catch {
    return;
  }
}

export function Conversations(props: Props) {
  const { page, go, admin, hidden } = props;
  const project = page.startsWith("project:") ? page.slice(8) : "";
  const read = page.startsWith("read:") ? readChat(page) : undefined;
  const unavailable =
    (page.startsWith("read:") && !read) ||
    (read && (hidden.has(chatKey(read.chat)) || hidden.has("project:" + projectOf(read.chat)))) ||
    (project && hidden.has("project:" + project));
  const list = page === "library";
  const { scopes } = props.s.identity;
  const canEdit = canEditProject(scopes, project);
  return (
    <>
      <div className="top">
        <Back />
        {list && <h1>{ui("AI 交互汇总", "AI chats")}</h1>}
        <div className="tools">
          {list && admin && (
            <button className="primary connectBtn" aria-label={ui("接入 Agent", "Connect agent")} onClick={() => go("access")}>
              <Icon name="plus" />
              <span>{ui("接入", "Connect")}</span>
            </button>
          )}
          <button className="search" onClick={() => go("search")}>
            <Icon name="search" />
            {ui("搜索记忆", "Search memories")}
          </button>
          {list && admin && (
            <button className="gear" aria-label={ui("Agent 管理", "Manage agents")} onClick={() => go(ui("Agent 管理", "Manage agents"))}>
              <Icon name="settings-2" />
              {ui("设置", "Settings")}
            </button>
          )}
        </div>
      </div>
      {unavailable ? (
        <p className="empty">{ui("没有可见的对话", "No visible conversations")}</p>
      ) : read?.origin === "match" ? (
        <Match {...props} chat={read.chat} key={page} />
      ) : (
        <div className="mobile-chats" data-admin={admin} data-edit={canEdit}>
          <ConversationViews {...props} key={page} page={list ? library : project ? "p:" + project : page} />
        </div>
      )}
    </>
  );
}
