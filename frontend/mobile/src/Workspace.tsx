import { useWarmTabs } from "../../shared/ui/warmTabs";
import { useDeviceCount } from "../../shared/ui/connectedDevices";
import { ui } from "../../shared/src/ui.ts";
import { backendAddressKind } from "./sdk";
import { device, defaultBar } from "./locale";
import { lazy, Suspense, useEffect, useLayoutEffect, useState, type ReactNode } from "react";
import { TodoSources } from "../../shared/ui/TodoSources";
import { Agenda, AgendaProgress } from "../../shared/ui/Agenda";
import { Clock } from "lucide-react";
import { Activity, Highlights, HighlightIcon } from "../../shared/ui/Activity";
import { contents, sections, type Section } from "../../shared/ui/sections";
import { Modal } from "../../shared/ui/Modal";
import { Icon } from "../../shared/ui/Visual";
import { useTabState, useRead, useSnapshot, useAction } from "../../shared/ui/hooks";
import { Back, ReturnContext, TouchControls, useNavigation } from "./navigation";
import { Conversations, HomeAI, SearchAI } from "./conversations";
import { SearchResults } from "./conversations/Search";
import { Hidden } from "./conversations/Hidden";
import { visibleData } from "./conversations/visibility";
import {
  FloatingOption, hasRecorder, RecorderBar, RecorderFloat, RecordingOptions,
  Voice, VoiceStatus, type VoiceProps,
} from "./voice";
import { permissions, type MobileSession } from "./session";
const Manage = lazy(() => import("./Manage"));
const lower: Section[] = ["devices", "network", "system", "manage"];
const short: Partial<Record<Section, string>> = {
  tasks: ui("待办", "Tasks"),
  library: ui("AI 交互", "AI chats"),
  time: ui("时间线", "Timeline"),
  watch: ui("留意", "Highlights"),
  audio: ui("语音", "Voice"),
};
const organization = ui("智能整理设置", "Organization settings");
const settings: Record<string, string> = {
  today: ui("首页设置", "Home settings"),
  people: ui("人物设置", "People settings"),
  tasks: ui("待办与日程设置", "Agenda settings"),
};
const titles: Record<string, string> = {
  pages: ui("页面设置", "Page settings"),
  directory: ui("更多", "More"),
  hidden: ui("已隐藏的内容", "Hidden items"),
  access: ui("接入 Agent", "Connect agent"),
  search: ui("搜索记忆", "Search memories"),
};
type Props = Pick<VoiceProps, "snapshot" | "controller"> & {
  s: MobileSession;
  initial: string;
  recorderOpen: boolean;
  showRecorder: (open: boolean) => void;
  centers: (page: string) => void;
};
function read(key: string, defaults: string[] = []): string[] {
  try {
    const value = JSON.parse(localStorage.getItem(key) || "null");
    if (Array.isArray(value) && value.every((x) => typeof x === "string")) return [...new Set<string>(value)];
  } catch {}
  return defaults;
}
function save(key: string, value: Iterable<string>) {
  try {
    localStorage.setItem(key, JSON.stringify([...value]));
  } catch {}
}
const dockKey = "memobaton.mobile.dock",
  orderKey = "memobaton.mobile.order";
function DeviceCount({ s }: { s: MobileSession }) {
  const count = useDeviceCount(s);
  if (count == null) return null;
  const local = s.device ? s.target.mode === "local" : backendAddressKind(s.target.baseUrl) === "loopback";
  return <small>{local && !count ? ui("（仅本机）", "(This device only)") : count}</small>;
}
function Feature({ s, item }: { s: MobileSession; item: Section }) {
  const data = useRead(async (signal) =>
    item === "watch"
      ? (await s.client.getGuidedSettings(signal)).people_scope.watchlist
      : (await s.client.getPlugins(signal, { independent: true })).components?.transcription?.enabled,
  );
  const action = useAction();
  if (data.error)
    return (
      <button className="link" onClick={data.reload}>
        {ui("重试", "Retry")}
      </button>
    );
  return (
    <>
      <button
        role="switch"
        aria-label={item === "watch" ? ui("启用值得留意", "Enable highlights") : ui("语音识别", "Speech recognition")}
        className="toggle"
        disabled={action.busy || data.data == null}
        aria-checked={!!data.data}
        onClick={() =>
          void action.run(async () => {
            const enabled = !data.data;
            if (item === "watch") {
              const latest = await s.client.getGuidedSettings();
              await s.client.updateGuidedSettings({
                ...latest,
                people_scope: { ...latest.people_scope, watchlist: enabled },
              });
            } else {
              const r = await s.client.setSpeechRecognition(enabled);
              data.reload();
              if (!r.ok) return ui("无法更改语音识别", "Cannot change speech recognition");
              if ("ready" in r && !r.ready) return ui("识别模型尚未就绪，请查看声音设置", "Model not ready. Check voice settings.");
            }
            data.reload();
          })
        }
      />
      {action.message && <output>{action.message}</output>}
    </>
  );
}
function Search({
  query,
  setQuery,
  ...p
}: Parameters<typeof SearchAI>[0] & { setQuery: (q: string) => void }) {
  const [q, set] = useState(query.trim());
  const [scope, filter] = useState("");
  const access = visibleData(p.s.identity);
  useEffect(() => {
    const timer = setTimeout(() => set(query.trim()), 250);
    return () => clearTimeout(timer);
  }, [query]);
  return (
    <>
      <div className="find">
        <input
          name="query"
          autoComplete="off"
          aria-label={ui("搜索对话、项目、录音或待办", "Search conversations, projects, recordings or tasks")}
          type="search"
          value={query}
          placeholder={ui("输入关键词…", "Enter keywords…")}
          onChange={(e) => setQuery(e.target.value)}
        />
        <select aria-label={ui("搜索范围", "Search scope")} value={scope} onChange={(e) => filter(e.target.value)}>
          <option value="">{ui("全部", "All")}</option>
          {access.ai && <option value="ai">{ui("AI 交互", "AI chats")}</option>}
          {access.todo && <option value="todo">{ui("待办", "Tasks")}</option>}
          {access.segment && <option value="segment">{ui("录音", "Recording")}</option>}
          {access.memory && <option value="memory">{ui("记忆", "Memory")}</option>}
        </select>
      </div>
      {q && query.trim() === q && (
        <SearchResults key={JSON.stringify([q, scope])} {...p} query={q} scope={scope} />
      )}
    </>
  );
}

function AgendaView(props: Parameters<typeof Agenda>[0] & { s: MobileSession }) {
  const { s, hidden } = props;
  const [project, setProject] = useTabState(s, "tasks:project", "");
  const ai = visibleData(s.identity).ai;
  const list = useSnapshot(ai ? s : null, "projects", async (signal) =>
    ai ? s.client.listProjects({}, signal) : { items: [] },
  );
  const projects = list.data?.items.filter((p) => !hidden.has("project:" + p.id)) || [];
  return (
    <>
      {projects.length > 0 && (
        <select className="projectFilter" aria-label={ui("待办项目筛选", "Filter tasks by project")} value={project} onChange={(e) => setProject(e.target.value)}>
          <option value="">{ui("全部项目与无项目", "All, including no project")}</option>
          {projects.map((p) => (
            <option value={p.id} key={p.id}>
              {p.display_name}
            </option>
          ))}
        </select>
      )}
      {list.error && (
        <p role="alert">
          {ui("项目筛选不可用。", "Project filter unavailable.")}
          <button className="link" onClick={list.reload}>
            {ui("重试", "Retry")}
          </button>
        </p>
      )}
      {project ? <AgendaProgress key={project} {...props} projectId={project} /> : <Agenda {...props} />}
    </>
  );
}
export default function Workspace({ s, controller, snapshot, centers, initial, recorderOpen, showRecorder }: Props) {
  const { admin, canRecord, restricted } = permissions(s.identity);
  const [order, reorder] = useState(() => {
    const sorted = read(orderKey).filter((x): x is Section => contents.includes(x as Section));
    return [...sorted, ...contents.filter((x) => !sorted.includes(x))];
  });
  const [dock, choose] = useState(() =>
    read(dockKey, contents.slice(0, 4))
      .filter((x) => contents.includes(x as Section))
      .slice(0, 4),
  );
  const [arrange, sort] = useState(false);
  const [query, setQuery] = useState("");
  const [count, onCount] = useState(0);
  const [showActivity, display] = useState(() => !read("memobaton.mobile.home").includes("activity"));
  const access = visibleData(s.identity);
  const canActivity = access.memory || access.segment;
  const activity = showActivity && canActivity;
  const searchable = access.ai || access.todo || canActivity;
  const visible = order.filter(
    (k) =>
      ({
        today: true,
        tasks: access.todo,
        library: access.ai,
        time: access.ai && canActivity,
        audio: canActivity,
        watch: admin,
        people: admin,
        manage: admin,
        network: admin,
        devices: admin,
        system: admin,
      })[k],
  );
  const enabledDock = dock.filter((k) => visible.includes(k as Section));
  const { main, page, go: navigate, back, position, source } = useNavigation(
    restricted ? "recorder" : initial,
    enabledDock,
    !!s.remoteSnapshots,
  );
  useWarmTabs(s, activity, restricted);
  const prefix = "memobaton.mobile.hidden." + s.preferenceKey;
  const labelPrefix = "memobaton.mobile.hiddenLabels." + s.preferenceKey;
  const [hidden, setHidden] = useState(() => new Set(read(prefix)));
  const [labels] = useState(() => {
    try {
      const raw = localStorage.getItem(labelPrefix);
      return new Map<string, string>(raw ? JSON.parse(raw) : []);
    } catch {
      return new Map<string, string>();
    }
  });
  function saveLabels() {
    try {
      localStorage.setItem(labelPrefix, JSON.stringify([...labels.entries()]));
    } catch {}
  }
  const [undo, notify] = useState("");
  const [revision, reload] = useState(0);
  const isAI = /^(library$|read:|projects$|project:)/.test(page);
  const key: Section = isAI
    ? "library"
    : page.startsWith("todo:")
      ? "tasks"
      : Object.hasOwn(sections, page)
        ? (page as Section)
        : "manage";
  const title =
    Object.hasOwn(sections, page) || page.startsWith("todo:") ? sections[key][0] : titles[page] || page;
  const only = restricted || page === "recorder";
  useLayoutEffect(() => {
    if (!device?.setStatusBarColor || !main.current) return;
    device.setStatusBarColor(getComputedStyle(main.current).getPropertyValue("--bar").trim().toUpperCase());
  }, [key, only, main]);
  useLayoutEffect(() => () => device?.setStatusBarColor?.(defaultBar), []);
  const nav = visible.filter((k) => enabledDock.includes(k));
  const [agendaTools, setAgendaTools] = useState<HTMLDivElement | null>(null);
  const watch = useSnapshot(page === "today" ? s : null, "watchEnabled", async signal =>
    page === "today" && admin && !restricted && (await s.client.getGuidedSettings(signal)).people_scope.watchlist,
    JSON.stringify([page, admin, restricted, revision]),
  );
  const shortcuts = (["watch", "time"] as const).filter(k => visible.includes(k) && (k === "time" || watch.data));
  function go(dest: string, origin?: "shortcut") {
    notify("");
    if (dest === "centers") {
      centers(page);
      return;
    }
    if (restricted) return;
    // The shared empty state uses the desktop name for the Highlights settings entry.
    if (dest === ui("值得留意设置", "Highlights settings")) dest = organization;
    if (dest === page) {
      if (s.remoteSnapshots && ["today", "tasks", "library", "audio"].includes(page)) s.remoteSnapshots.invalidate();
      else reload((v) => v + 1);
    }
    navigate(dest, origin);
  }
  useLayoutEffect(() => {
    document.documentElement.dataset.module = key;
    document.title = ui("续记 · ", "MemoBaton · ") + (isAI ? ui("AI 交互汇总", "AI conversations") : only ? ui("录音", "Recording") : title);
  }, [key, title, isAI, only]);
  useEffect(() => {
    const v = window.visualViewport;
    function resize() {
      const el = document.documentElement;
      el.style.setProperty("--vh", (v?.height || innerHeight) + "px");
      el.style.setProperty("--vy", (v?.offsetTop || 0) + "px");
    }
    resize();
    v?.addEventListener("resize", resize);
    v?.addEventListener("scroll", resize);
    return () => {
      v?.removeEventListener("resize", resize);
      v?.removeEventListener("scroll", resize);
    };
  }, []);
  useEffect(() => {
    if (!undo) return;
    const t = setTimeout(() => notify(""), 5200);
    return () => clearTimeout(t);
  }, [undo]);
  useLayoutEffect(() => {
    const node = main.current;
    const note = node?.querySelector<HTMLElement>(".body > .scopeNote");
    if (!node || !note) return;
    const observer = new ResizeObserver(() => node.style.setProperty("--scope-height", note.offsetHeight + "px"));
    observer.observe(note);
    return () => observer.disconnect();
  }, [page, revision, position]);
  function hide(id: string, label: string) {
    labels.set(id, label);
    saveLabels();
    setHidden((prev) => {
      const next = new Set(prev).add(id);
      save(prefix, next);
      return next;
    });
    notify(id);
  }
  function restore(id: string) {
    labels.delete(id);
    saveLabels();
    setHidden((prev) => {
      const next = new Set(prev);
      next.delete(id);
      save(prefix, next);
      return next;
    });
    notify("");
  }
  function restoreAll() {
    labels.clear();
    saveLabels();
    setHidden(() => {
      const next = new Set<string>();
      save(prefix, next);
      return next;
    });
    notify("");
  }
  const shared = { s, go, page, admin, hidden, hide };
  const voice = { ...shared, snapshot, controller, only, canRecord, restricted };
  if (only)
    return (
      <ReturnContext.Provider value={back}>
        <div id="app" className="onlyMic">
          <main ref={main}>
            <Voice {...voice} />
          </main>
        </div>
      </ReturnContext.Provider>
    );
  function menuLabel(k: Section) {
    return k === "audio" || k === "library" ? short[k]! : sections[k][0];
  }
  function link(k: Section, phone = false, detail?: ReactNode) {
    return (
      <a
        key={k}
        href={"#" + k}
        data-a={k}
        aria-current={key === k && !titles[page] ? "page" : undefined}
        className={key === k && !titles[page] ? "active" : ""}
        onClick={(e) => {
          e.preventDefault();
          go(k);
        }}
      >
        <Icon name={sections[k][1]} size={phone ? 22 : 19} />
        {(phone && short[k]) || menuLabel(k)}
        {detail}
        {k === "tasks" && !phone && count > 0 && <small>{count}</small>}
      </a>
    );
  }
  const all = (
    <button
      className={"allButton " + (!nav.includes(key) || titles[page] ? "active" : "")}
      onClick={() => go("directory")}
    >
      <Icon name="menu" size={22} />
      {ui("更多", "More")}
    </button>
  );
  const search = (
    <button className="search" onClick={() => go("search")}>
      <Icon name="search" />
      {ui("搜索记忆", "Search memories")}
    </button>
  );
  const heading = (
    <div className="top">
      {(page !== "today" || position > 0) && <Back />}
      <h1>
        {title}
        {page === "today" && (
          <small>
            {new Date()
              .toLocaleDateString(ui("zh-CN", "en"), { month: "long", day: "numeric", weekday: "long" })
              .replace(/(\d+)月(\d+)日/, "$1 月 $2 日　")}
          </small>
        )}
      </h1>
      {key === "tasks" && <div className="agendaTools" ref={setAgendaTools} />}
      <div className="tools">
        {searchable && page !== "search" && search}
        {page === key && settings[key] &&
          (admin || (key === "today" && s.identity.allowed_tools.includes("get_transcripts"))) && (
            <button className="gear" aria-label={settings[key]} onClick={() => go(settings[key])}>
              <Icon name="settings-2" />
              {ui("设置", "Settings")}
            </button>
          )}
      </div>
    </div>
  );
  const AgendaComponent = page === "tasks" ? AgendaView : Agenda;
  const agenda = !access.todo ? (
    <section>
      <h2>
        <Icon name="list-checks" />
        {ui("待办事项", "Tasks")}
      </h2>
      <p className="empty">{ui("当前身份没有待办读取权限", "No task access")}</p>
    </section>
  ) : (
    <AgendaComponent
      {...shared}
      page={page === "today" ? ui("今天", "Today") : ui("待办与日程", "Agenda")}
      onCount={onCount}
      tools={agendaTools}
      openId={page.startsWith("todo:") ? page.slice(5) : undefined}
    />
  );
  const local = page === ui("首页设置", "Home settings") || page === "hidden";
  function content(): ReactNode {
    switch (page) {
      case "today":
        return (
          <div className={activity && access.ai && access.todo ? "home three" : "home"}>
            {access.todo && agenda}
            {access.ai && <HomeAI {...shared} />}
            {!access.todo && !access.ai && !activity && (
              <p className="empty">{ui("暂无可见内容", "No visible content")}</p>
            )}
            {activity && (
              <section className="homeActivity">
                <h2>
                  <Icon name="audio-lines" size={20} />
                  {ui("其他现实活动", "Other activities")}
                  <button className="link" onClick={() => go("audio")}>
                    {ui("全部", "All")}
                    <Icon name="chevron-right" />
                  </button>
                </h2>
                <VoiceStatus {...voice} />
                <div className="box clips">
                  <Activity {...shared} page={ui("今天", "Today")} audioHint="" />
                </div>
              </section>
            )}
          </div>
        );
      case ui("首页设置", "Home settings"):
        return (
          <section className="box settings">
            <div className="line">
              {ui("其他现实活动", "Other activities")}
              <button
                className="toggle"
                aria-label={ui("其他现实活动", "Other activities")}
                role="switch"
                aria-checked={activity}
                onClick={() => {
                  save("memobaton.mobile.home", activity ? ["activity"] : []);
                  display(!activity);
                }}
              />
            </div>
          </section>
        );
      case settings.tasks:
        return admin ? <TodoSources s={s} /> : null;
      case "tasks":
        return agenda;
      case "search":
        return <Search {...shared} query={query} setQuery={setQuery} />;
      case "time":
        return access.segment && access.ai ? (
          <Activity {...shared} page={ui("我的时间线", "Timeline")} audioHint="" />
        ) : (
          <p role="alert">{ui("当前身份无法查看时间线。", "No timeline access.")}</p>
        );
      case "watch":
        return !admin ? <p role="alert">{ui("当前身份没有查看提醒的权限。", "No reminder access.")}</p> : <Highlights {...shared} />;
      case "hidden":
        return <Hidden s={s} hidden={hidden} labels={labels} restore={restore} restoreAll={restoreAll} />;
      case "directory":
        return (
          <div className="moreLayout">
            <section className="box mobileMenu">
              <button onClick={() => centers(page)}>
                <Icon name="monitor-smartphone" />
                {ui("记忆中心", "Memory hub")}<small>{s.label}</small>
                <Icon name="chevron-right" />
              </button>
              <button onClick={() => go("pages")}>
                <Icon name="settings-2" />
                {titles.pages}
                <Icon name="chevron-right" />
              </button>
              <RecordingOptions {...voice} />
              {admin && link("devices", false, <DeviceCount s={s} />)}
              {admin && link("network")}
              {admin && link("system")}
              <button onClick={() => go("hidden")}>
                {ui("已隐藏的内容", "Hidden items")}<small>{hidden.size} {ui("项", " items")}</small>
                <Icon name="chevron-right" />
              </button>
              {admin && link("manage")}
            </section>
          </div>
        );
      case "pages":
        return (
          <div className="moreLayout">
            <section className="box mobileMenu">
              <div className="menuHead">
                <b>{ui("功能", "Feature")}</b>
                <span>{ui("记忆中心启用", "Enable on hub")}</span>
                <span>{ui("客户端显示", "Show in app")}</span>
              </div>
              {visible.map((k) => (
                <div className="moduleRow" key={k}>
                  {link(k)}
                  {k === "audio" || k === "watch" ? (
                    admin ? (
                      <Feature s={s} item={k} />
                    ) : (
                      <small>{ui("受限", "Limited")}</small>
                    )
                  ) : (
                    <small>{ui("常开", "On")}</small>
                  )}
                  <button
                    className="dockCheck"
                    role="checkbox"
                    aria-checked={dock.includes(k)}
                    disabled={!dock.includes(k) && enabledDock.length >= 4}
                    aria-label={ui("客户端显示 · ", "Show in app · ") + menuLabel(k)}
                    onClick={() => {
                      const next = enabledDock.includes(k)
                        ? enabledDock.filter((x) => x !== k)
                        : [...enabledDock, k];
                      choose(next);
                      save(dockKey, next);
                    }}
                  >
                    <Icon name={dock.includes(k) ? "check" : "square-check-big"} />
                  </button>
                </div>
              ))}
              <div className="editFoot">
                <small>{ui("底栏", "Tabs")} {enabledDock.length} / 4</small>
                <button className="link" onClick={() => sort(true)}>
                  {ui("调整顺序", "Reorder")}
                </button>
              </div>
            </section>
            {arrange && (
              <Modal title={ui("调整顺序", "Reorder")} close={() => sort(false)}>
                {visible.map((k, i) => (
                  <div className="line" key={k}>
                    {menuLabel(k)}
                    <div>
                      {[-1, 1].map((d) => (
                        <button
                          key={d}
                          disabled={!visible[i + d]}
                          aria-label={(d === 1 ? ui("下移", "Move down: ") : ui("上移", "Move up: ")) + menuLabel(k)}
                          onClick={() => {
                            const next = [...order];
                            const from = order.indexOf(k),
                              to = order.indexOf(visible[i + d]);
                            [next[from], next[to]] = [next[to], next[from]];
                            save(orderKey, next);
                            reorder(next);
                          }}
                        >
                          <Icon name={d === 1 ? "chevron-down" : "chevron-up"} />
                        </button>
                      ))}
                    </div>
                  </div>
                ))}
                <footer>
                  <button className="primary" onClick={() => sort(false)}>
                    {ui("完成", "Done")}
                  </button>
                </footer>
              </Modal>
            )}
          </div>
        );
      default:
        if (page.startsWith("todo:")) return agenda;
        if (!admin) return <p role="alert">{ui("当前身份没有管理权限。", "No management access.")}</p>;
        return (
          <Suspense fallback={<p className="empty">{ui("正在读取…", "Loading…")}</p>}>
            <Manage {...shared} back={back} source={source} openNetwork={() => navigate("network", "settings")} />
          </Suspense>
        );
    }
  }
  return (
    <ReturnContext.Provider value={back}>
      <a
        href="#content"
        className="skip"
        onClick={(e) => {
          e.preventDefault();
          main.current?.focus();
        }}
      >
        {ui("跳到内容", "Skip to content")}
      </a>
      <div
        className="A"
        id="app"
        data-page={key}
        data-owner={admin}
        data-todo-read={access.todo}
        data-todo-write={s.identity.allowed_tools.includes("update_todo")}
      >
        <header>
          <div className="brand">
            <img alt="" src="./logo.png" width="39" height="39" />
            <span>MemoBaton</span>
            <b>{ui("续记", "")}</b>
          </div>
          {all}
          <nav id="sort" aria-label={ui("内容", "Content")}>
            {visible.map((k) => (
              <div className="move" key={k}>
                {link(k)}
              </div>
            ))}
          </nav>
          {admin && (
            <nav className="lower" aria-label={ui("管理", "Manage")}>
              {lower.map((k) => link(k))}
            </nav>
          )}
          <button className="instance" onClick={() => centers(page)}>
            <Icon name="monitor-smartphone" />
            <div>
              {s.label}
              <small>{ui("切换记忆中心", "Switch hub")}</small>
            </div>
          </button>
        </header>
        <main ref={main} id="content" tabIndex={-1}>
          {hasRecorder(voice) && <RecorderBar {...voice} open={recorderOpen} show={showRecorder} />}
          <div className="mobileTop">
            <button
              className="mobileBrand"
              onClick={() => centers(page)}
              aria-label={ui("切换记忆中心 · ", "Switch hub · ") + s.label}
            >
              <img src="./logo.png" width="30" height="30" alt="" />
              <b>{ui("续记", "MemoBaton")}</b>
              <span>{s.label}</span>
              <Icon name="chevron-down" size={14} />
            </button>
            {page === "today" && shortcuts.length > 0 && (
              <div className="todayLinks">
                {shortcuts.map(k => (
                  <button key={k} onClick={() => go(k, "shortcut")}>
                    {k === "watch" ? <HighlightIcon s={s} hidden={hidden} /> : <Clock size={19} aria-hidden="true" />}
                    {k === "time" ? short.time : sections[k][0]}
                  </button>
                ))}
              </div>
            )}
            {searchable && (
              <button aria-label={ui("搜索记忆", "Search memories")} onClick={() => go("search")}>
                <Icon name="search" size={22} />
              </button>
            )}
          </div>
          {/* Keep the originating settings tree mounted during a network detour. */}
          <div className="body" key={(source ? position - 1 : position) + ":" + revision + ":" + (source || page)}>
            {isAI ? (
              access.ai ? (
                <Conversations {...shared} />
              ) : (
                <>
                  <Back />
                  <p role="alert">{ui("当前身份无法查看对话。", "No conversation access.")}</p>
                </>
              )
            ) : page === "audio" ? (
              access.segment ? (
                <Voice {...voice} />
              ) : (
                <>
                  <Back />
                  <p role="alert">{ui("当前身份无法查看录音。", "No recording access.")}</p>
                </>
              )
            ) : (
              <>
                {heading}
                {page === ui("声音设置", "Voice settings") && hasRecorder(voice) && <FloatingOption />}
                {page !== "directory" && page !== organization && (local || lower.includes(key)) && (
                  <div className={"scopeNote " + (local ? "local" : "remote")}>
                    <Icon name={local ? "monitor-smartphone" : "server"} size={15} />
                    {local
                      ? ui("仅在本机生效", "This device only")
                      : page === "pages"
                        ? ui("记忆中心启用 · ", "Enable on hub · ") + s.label + ui("　/　客户端显示 · 仅本机底栏", " / Show in app · This device’s tab bar only")
                        : ui("生效位置　", "Applies to · ") + s.label}
                  </div>
                )}
                {content()}
              </>
            )}
            <TouchControls />
          </div>
        </main>
        <nav className="phoneNav" aria-label={ui("主导航", "Main navigation")}>
          {nav.map((k) => link(k, true))}
          {all}
        </nav>
        <RecorderFloat {...voice} />
        {undo && (
          <div role="status" className="undo">
            {ui("已隐藏", "Hidden")}<button onClick={() => restore(undo)}>{ui("撤销", "Undo")}</button>
          </div>
        )}
      </div>
    </ReturnContext.Provider>
  );
}
