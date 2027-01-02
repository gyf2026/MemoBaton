import { ui } from "../../shared/src/ui.ts";
import { useWarmTabs } from "../../shared/ui/warmTabs";
import { Fragment, Suspense, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Clock, EyeOff } from "lucide-react";
import { Agents, Network, type NetworkDone, type NetworkSetup, type AgentHint } from "../../shared/ui/Access";
import { routes, type Route } from "../../shared/ui/AgentSetup";
import { lazy } from "react";
const Devices = lazy(() => import("../../shared/ui/Devices").then((m) => ({ default: m.Devices })));
import { VoiceSettings } from "../../shared/ui/VoiceSettings";
import { Models, Management } from "../../shared/ui/Settings";
import { PeopleView, PeopleSettings, VoiceprintIntake } from "../../shared/ui/People";
import { TodoSources } from "../../shared/ui/TodoSources";
import { Agenda } from "../../shared/ui/Agenda";
import { ConversationContent, useAgentDirectory } from "../../shared/ui/Conversations";
import { Rail } from "./Rail";
import { contents, sectionFor, sections, type Section } from "../../shared/ui/sections";
import { PendingList } from "../../shared/ui/PendingVoiceprints";
import { Modal } from "../../shared/ui/Modal";
import { Icon } from "../../shared/ui/Visual";
import { useAction, useRead, useSnapshot } from "../../shared/ui/hooks";
import { summarizeVoiceStatus } from "../../shared/ui/domain";
import type { Session } from "../../shared/ui/session";
import { Activity, Search, Highlights, HighlightIcon } from "../../shared/ui/Activity";

const agentSetup = ui("Agent 接入", "Agent connections");
const organization = ui("智能整理设置", "Organization settings");
const activities = ui("其他现实活动", "Other activities");
const hiddenTitle = ui("已隐藏的内容", "Hidden items");
const hiddenTask = ui("待办（暂无可见标题）", "Task (title unavailable)");
const itemCount = (count: number) => count + ui(" 项", count === 1 ? " item" : " items");
const settings: Partial<Record<Section, string>> = {
  today: ui("首页设置", "Home settings"),
  library: ui("Agent 管理", "Manage agents"),
  audio: ui("声音设置", "Voice settings"),
  tasks: ui("待办与日程设置", "Agenda settings"),
  people: ui("人物设置", "People settings"),
};
const fromHash = () =>
  Object.hasOwn(sections, location.hash.slice(1))
    ? sections[location.hash.slice(1) as Section][0]
    : sections.today[0];
function readList(key: string) {
  try {
    const list = JSON.parse(localStorage.getItem(key) || "[]");
    return Array.isArray(list) ? list.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}
function Toggle({ label, value, change }: { label: string; value: boolean; change: () => void }) {
  return (
    <button className="toggle" role="switch" aria-checked={value} aria-label={label} onClick={change} />
  );
}

export default function Desktop({ s, switchTarget }: { s: Session; switchTarget: () => void }) {
  const prefix = "memobaton.web.v13." + s.preferenceKey + ".";
  const [sample, review] = useState(() => {
    const params = new URLSearchParams(location.hash.slice(1));
    if (!params.get("sample")) return;
    return s.canListTokens && params.get("instance") === s.target.instanceId &&
      new URL(s.target.baseUrl).origin === location.origin ? params.get("sample") : null;
  });
  const [requestedPage, setPage] = useState<string>(() => sample === undefined ? fromHash() : sections.audio[0]);
  useLayoutEffect(() => {
    if (sample !== undefined) history.replaceState(null, "", "#audio");
  }, [sample]);
  // Keep the caller mounted while it renders the shared network settings.
  const deviceScroll = useRef(0);
  const [visiting, visit] = useState(false);
  // Hash navigation and hover previews must use the same capabilities as the rail.
  function available(key: Section) {
    if (key === "today") return true;
    if (key === "tasks") return s.hasAgenda;
    if (key === "library" || key === "time") return s.canReadChats;
    if (key === "audio") return s.canReadActivity;
    return s.canListTokens;
  }
  const requested = sectionFor(requestedPage);
  const source = s.transcriptOnly ? sections.audio[0] : requested && !available(requested) ? sections.today[0] : requestedPage;
  const page = visiting ? sections.network[0] : source;
  const [agendaTools, setAgendaTools] = useState<HTMLDivElement | null>(null);
  const [count, onCount] = useState(0);
  const [modal, open] = useState<"" | "search" | "hidden" | "allHidden">("");
  const [direct, connect] = useState(false);
  const [pendingAgentIntent, setPendingAgentIntent] = useState<{ route?: Route; agentId?: string } | null>(null);
  useEffect(() => {
    if (!s.canListTokens) return;
    try {
      const raw = sessionStorage.getItem("memobaton.pending_agent_setup");
      if (!raw) return;
      sessionStorage.removeItem("memobaton.pending_agent_setup");
      const obj = JSON.parse(raw) as { route?: string; agentId?: string };
      if (obj.route === "cloud" || obj.route === "remote") {
        setPendingAgentIntent({
          route: obj.route === "cloud" ? routes[2] : routes[1],
          agentId: obj.agentId?.trim() || undefined,
        });
        connect(true);
      }
    } catch {}
  }, [s.viewId, s.canListTokens]);
  const [message, notice] = useState("");
  const [revision, refresh] = useState(0);
  const [hidden, setHidden] = useState(() => new Set(readList(prefix + "hidden")));
  const [labels] = useState<Map<string, string>>(() => {
    try {
      const raw = localStorage.getItem(prefix + "hiddenLabels");
      const parsed = raw ? JSON.parse(raw) : [];
      return new Map<string, string>(Array.isArray(parsed) ? parsed : []);
    } catch {
      return new Map<string, string>();
    }
  });
  const [collapsed, collapse] = useState(() => new Set(readList(prefix + "collapsed")));
  useWarmTabs(s, !collapsed.has("voiceColumn"));
  const positions = useRef(new Map<string, number>());
  const [order, reorder] = useState(() => {
    const saved = readList(prefix + "order");
    return saved.length === contents.length && contents.every((k) => saved.includes(k))
      ? (saved as Section[])
      : contents;
  });
  const [openId, edit] = useState<string>();
  const [returnPage, remember] = useState<string>(sections.today[0]);
  const main = useRef<HTMLElement>(null);
  const detail = /^(read:|p:|projects)/.test(page);
  const active =
    sectionFor(page) ?? (detail ? "library" : (contents.find((k) => settings[k] === page) ?? "manage"));
  const current = JSON.stringify([source, revision]);
  const dashboard = ["today", "tasks", "library", "audio"].includes(sectionFor(source) ?? "") ? s : null;
  const plugins = useSnapshot(dashboard, "plugins", (a) => s.canListTokens ? s.client.getPlugins(a, { independent: true }) : Promise.resolve(undefined), current);
  const directory = useAgentDirectory(s, source, current);
  const core = useSnapshot(dashboard, "core", (a) => s.network(a), current);
  const guided = useSnapshot(dashboard, "guided", (a) => s.canListTokens ? s.client.getGuidedSettings(a) : Promise.resolve(undefined), current);
  const changeFeature = useAction();
  const components = plugins.data?.components;
  function featureSwitch(k: Section) {
    if (k !== "audio" && k !== "watch") return <small>—</small>;
    const enabled =
      k === "watch" ? guided.data?.people_scope.watchlist : components?.transcription?.enabled;
    if (enabled == null)
      return <small>{(k === "watch" ? guided : plugins).error ? ui("读取失败", "Failed") : "—"}</small>;
    return (
      <button
        className="toggle"
        role="switch"
        aria-label={k === "audio" ? ui("语音识别", "Speech recognition") : ui("启用", "Enable ") + sections[k][0]}
        aria-checked={enabled}
        disabled={changeFeature.busy}
        onClick={() =>
          void changeFeature.run(async () => {
            if (k === "watch") {
              const latest = await s.client.getGuidedSettings();
              if (latest.people_scope.watchlist === enabled) {
                await s.client.updateGuidedSettings({
                  ...latest,
                  people_scope: { ...latest.people_scope, watchlist: !enabled },
                });
              }
              guided.reload();
              return;
            }
            const result = await s.client.setSpeechRecognition(!enabled);
            plugins.reload();
            if (!result.ok) return ui("未能更改语音识别，请重试。", "Could not change speech recognition. Try again.");
            if ("ready" in result && !result.ready)
              return result.next_step === "low_power_paused"
                ? ui("低功耗模式下暂停识别。", "Speech recognition is paused in low power mode.")
                : ui("识别模型尚未就绪，可在声音设置中查看进度。", "The speech model is not ready yet. Check progress in Voice settings.");
          })
        }
      />
    );
  }
  const voice = components ? summarizeVoiceStatus(components, plugins.data?.low_power) : undefined;
  const audioHint = voice?.needsSetup
    ? voice.tone === "off"
      ? ui("待开启", "Off")
      : voice.paused
        ? ui("已暂停", "Paused")
        : voice.asrReady
          ? ui("分人待处理", "Speakers pending")
          : ui("待配置", "Setup needed")
    : "";
  const hints = {
    tasks: count,
    library: directory?.needsSetup ? ui("待接入", "Connect") : "",
    audio: audioHint,
    watch: guided.data?.people_scope.watchlist === false ? ui("待开启", "Off") : "",
  };
  const shown = order.filter((k) => available(k) && !collapsed.has(k));
  const homeAudio = s.canReadActivity && !collapsed.has("voiceColumn");
  const columns = Number(s.hasAgenda) + Number(s.canReadChats) + Number(homeAudio);
  function store(key: string, values: Iterable<string>) {
    try {
      localStorage.setItem(prefix + key, JSON.stringify([...values]));
    } catch {
      notice(ui("浏览器未允许保存，刷新后这些显示设置会重置。", "Browser storage is unavailable. These display settings will reset on reload."));
    }
  }
  function move(item: Section, target: Section) {
    const next = order.filter((k) => k !== item);
    next.splice(order.indexOf(target), 0, item);
    reorder(next);
    store("order", next);
  }
  function toggle(key: string) {
    const next = new Set(collapsed);
    if (!next.delete(key)) next.add(key);
    collapse(next);
    store("collapsed", next);
  }
  function persistLabels() {
    try {
      localStorage.setItem(prefix + "hiddenLabels", JSON.stringify([...labels.entries()]));
    } catch {
      // Optional display metadata.
    }
  }
  function hide(key: string, label: string) {
    labels.set(key, label);
    persistLabels();
    setHidden((prev) => {
      const next = new Set(prev).add(key);
      store("hidden", next);
      return next;
    });
  }
  function restore(key: string) {
    labels.delete(key);
    persistLabels();
    setHidden((prev) => {
      const next = new Set(prev);
      next.delete(key);
      store("hidden", next);
      return next;
    });
  }
  function restoreAll(targetKeys: string[]) {
    for (const key of targetKeys) labels.delete(key);
    persistLabels();
    setHidden((prev) => {
      const next = new Set(prev);
      for (const key of targetKeys) next.delete(key);
      store("hidden", next);
      return next;
    });
  }
  function go(dest: string) {
    if (dashboard?.remoteSnapshots) positions.current.set(source, main.current?.scrollTop ?? 0);
    if (dashboard && dest === source) s.remoteSnapshots?.invalidate();
    open("");
    edit(undefined);
    if (dest === agentSetup) {
      connect(true);
      return;
    }
    visit(false);
    connect(false);
    if (dest.startsWith("todo:")) {
      refresh((v) => v + 1);
      edit(dest.slice(5));
      dest = sections.tasks[0];
    }
    if (dest === ui("设备与同步", "Devices and sync")) dest = sections.devices[0];
    const key = sectionFor(dest);
    if (key) {
      if (location.hash !== "#" + key) history.pushState(null, "", "#" + key);
      remember(dest);
    } else if (sectionFor(page)) remember(page);
    setPage(dest);
  }
  useLayoutEffect(() => {
    document.documentElement.dataset.module = active;
    document.title = ui("续记 MemoBaton · ", "MemoBaton · ") + (detail ? sections.library[0] : page);
    main.current?.scrollTo(0, page === sections.devices[0] ? deviceScroll.current : positions.current.get(page) ?? 0);
    if (!visiting) deviceScroll.current = 0;
  }, [page, active, detail]);
  useEffect(() => {
    const navigate = () => {
      open("");
      connect(false);
      visit(false);
      edit(undefined);
      setPage(fromHash());
    };
    const key = (e: KeyboardEvent) => {
      if (
        (e.metaKey || e.ctrlKey) &&
        e.key.toLowerCase() === "k" &&
        !document.querySelector("dialog[open],.overlay")
      ) {
        e.preventDefault();
        open("search");
      }
    };
    window.addEventListener("hashchange", navigate);
    window.addEventListener("keydown", key);
    return () => {
      window.removeEventListener("hashchange", navigate);
      window.removeEventListener("keydown", key);
    };
  }, []);
  const cats: Partial<Record<Section, string[]>> = {
    today: ["project", "chat", "task", "clip"],
    tasks: ["task"],
    library: ["project", "chat", ...(detail ? ["task"] : [])],
    time: ["project", "chat", "clip"],
    audio: ["clip"],
    watch: ["tip"],
    people: ["person"],
  };
  const keys = [...hidden].filter((k) => cats[active]?.includes(k.split(":")[0]));
  const hiddenTasks = useRead(async signal => {
    if (!s.canReadTodos || (modal !== "hidden" && modal !== "allHidden")) return new Map<string,string>();
    const relevant = modal === "allHidden" ? [...hidden] : keys;
    if (!relevant.some(k => k.startsWith("task:"))) return new Map<string,string>();
    const result = await s.client.listTodos({},signal);
    return new Map(result.items.map(t=>["task:"+t.id, t.title]));
  }, JSON.stringify([modal,active,revision]));
  const shared = { s, go, hidden, hide };
  function content(name: string, preview = false): ReactNode {
    const p = { ...shared, page: name };
    const agenda = (
      <Agenda {...p} tools={preview ? null : agendaTools} openId={preview ? undefined : openId} onCount={preview ? ignore : onCount} />
    );
    const activity = <Activity {...p} audioHint={audioHint} />;
    switch (name) {
      case sections.today[0]:
        return (
          <div className={columns === 3 ? "home three" : "home"} style={columns < 2 ? { gridTemplateColumns: "1fr" } : undefined}>
            {!columns && <p className="empty">{ui("暂无可见内容", "Nothing to show yet")}</p>}
            {s.hasAgenda && agenda}
            {s.canReadChats && <section>
              <h2>
                <a data-a="library" href="#library">
                  <Icon name="messages-square" size={20} />
                  {sections.library[0]}
                  <Icon name="chevron-right" />
                </a>
                <small>{ui("最近 24 小时", "Last 24 hours")}</small>
              </h2>
              <div className="activityFeed">
                <ConversationContent {...p} directory={directory} />
              </div>
            </section>}
            {homeAudio && (
              <section>
                <h2>
                  <Icon name="audio-lines" size={20} />
                  {activities}
                  <a href="#audio" className="link" data-a="audio">
                    {ui("全部", "View all")}
                    <Icon name="chevron-right" />
                  </a>
                </h2>
                <div className="box clips">{activity}</div>
              </section>
            )}
          </div>
        );
      case sections.tasks[0]:
        return agenda;
      case sections.time[0]:
        return activity;
      case sections.audio[0]:
        return (
          <>
            {!preview && sample === null && <p role="alert">{ui("请用原中心所有者身份核对待确认声纹。", "Sign in as the owner of the original hub to review pending voiceprints.")}</p>}
            {!preview && sample && <PendingList s={s} receipt={sample} close={() => review(undefined)} />}
            {s.canListTokens && <VoiceprintIntake key={sample} s={s} go={go} />}
            {!s.canPlaySpeech && <p role="status">{ui("当前身份只能查看授权来源的转写文字，不能回听原音。", "You can read transcripts from authorized sources. Audio playback is unavailable for this account.")}</p>}
            {activity}
          </>
        );
      case sections.watch[0]:
        return <Highlights {...shared} opened={!preview} />;
      case settings.today:
        return (
          <section className="box settings">
            <h2>{ui("首页显示", "Home layout")}</h2>
            <div className="line">
              {activities}
              <Toggle
                label={activities}
                value={!collapsed.has("voiceColumn")}
                change={() => toggle("voiceColumn")}
              />
            </div>
          </section>
        );
      case sections.manage[0]:
        return (
          <>
            <section className="box settings">
              <h2>
                <Icon name="blocks" size={19} />
                {ui("内容与功能", "Content and features")}
              </h2>
              <div className="grid labels">
                <span>{ui("功能", "Feature")}</span>
                <span>{ui("显示在侧栏", "Show in sidebar")}</span>
                <span>{ui("启用", "Enabled")}</span>
              </div>
              {order.map((k) => (
                <div className="grid" key={k}>
                  <button onClick={() => go(sections[k][0])}>
                    <Icon name={sections[k][1]} />
                    {sections[k][0]}
                  </button>
                  <Toggle
                    label={ui("显示", "Show ") + sections[k][0]}
                    value={!collapsed.has(k)}
                    change={() => toggle(k)}
                  />
                  {featureSwitch(k)}
                </div>
              ))}
              <output>{changeFeature.message}</output>
              <p className="empty">{ui("拖动侧栏入口或按 Option / Alt + ↑ ↓ 排序。隐藏只影响侧栏。", "Drag a sidebar item or press Option / Alt + ↑ or ↓ to reorder. Hiding an item only removes it from the sidebar.")}</p>
            </section>
            <section className="box settings">
              <h2>
                <Icon name="sliders-horizontal" size={19} />
                {ui("共享设置", "Shared settings")}
              </h2>
              <button className="line" onClick={() => go(settings.library!)}>
                {settings.library}
                <Icon name="chevron-right" />
              </button>
              <button className="line" onClick={() => go(organization)}>
                {organization}
                <Icon name="chevron-right" />
              </button>
              <button className="line" onClick={() => open("allHidden")}>
                {hiddenTitle}
                <small>{itemCount(hidden.size)}</small>
                <Icon name="chevron-right" />
              </button>
            </section>
          </>
        );
      case settings.library:
        return <Agents s={s} manage {...navigation} />;
      case sections.system[0]:
        return (
          <div className="systemLayout">
            <Versions s={s} go={go} core={core.data?.status?.version} />
            <section className="box settings">
              <h2>{ui("显示与隐藏", "Visibility")}</h2>
              <button className="line" onClick={() => open("allHidden")}>
                <div>
                  {hiddenTitle}
                  <small>{itemCount(hidden.size)} {ui("（可随时恢复）", "(restore anytime)")}</small>
                </div>
                <Icon name="chevron-right" />
              </button>
            </section>
            <div className="legacy">
              <Management s={s} />
            </div>
          </div>
        );
      case sections.people[0]:
        return <PeopleView {...shared} />;
      case sections.devices[0]:
        return (
          <Suspense fallback={<p role="status">{ui("读取设备中…", "Loading devices…")}</p>}>
            <Devices s={s} {...navigation} />
          </Suspense>
        );
      case sections.network[0]:
        return networkPanel();
      case settings.audio:
        return (
          <VoiceSettings
            s={s}
            go={go}
            plugins={plugins.data}
            pluginsPending={plugins.pending}
            pluginError={plugins.error}
            changed={plugins.reload}
          />
        );
      case settings.people:
        return <PeopleSettings s={s} go={go} />;
      case settings.tasks:
        return s.canListTokens ? <TodoSources s={s} /> : null;
      case ui("值得留意设置", "Highlights settings"):
        return (
          <section className="box settings">
            <h2>
              <Icon name="sparkles" size={19} />
              {ui("自动整理", "Automatic organization")}
            </h2>
            <div className="line">
              <div>
                {sections.watch[0]}
                <small>{ui("查看待办、近期记忆和运行告警中的提醒。", "See reminders from tasks, recent memories and system alerts.")}</small>
              </div>
              <button className="link" onClick={() => go(organization)}>
                {organization}
                <Icon name="chevron-right" />
              </button>
              {featureSwitch("watch")}
            </div>
            <output>{changeFeature.message}</output>
          </section>
        );
      case organization:
        return (
          <div className="legacy">
            <Models s={s} />
          </div>
        );
      default:
        return <ConversationContent {...p} directory={directory} />;
    }
  }
  function network() {
    if (source === sections.devices[0]) deviceScroll.current = main.current?.scrollTop || 0;
    visit(true);
  }
  function back() {
    visit(false);
  }
  function networkPanel(done?: NetworkDone, setup?: NetworkSetup, hint?: AgentHint) {
    return <Network s={s} setup={setup} hint={hint} onConfigured={done} />;
  }
  const navigation = { network, networkPanel, networkBack: visiting ? back : undefined };
  const standard = sectionFor(page);
  return (
    <>
      <a
        className="skip"
        href="#content"
        onClick={(e) => {
          e.preventDefault();
          main.current?.focus();
        }}
      >
        {ui("跳到内容", "Skip to content")}
      </a>
      <div className="A" data-page={standard || "detail"}>
        <Rail
          go={go}
          order={s.transcriptOnly ? ["audio"] : shown}
          manage={s.canListTokens}
          move={move}
          active={active}
          hints={hints}
          label={s.label}
          status={core.error ? ui("连接异常", "Connection error") : core.data ? ui("已连接", "Connected") : ui("正在验证…", "Checking…")}
          switchTarget={switchTarget}
          preview={(key) => <Fragment key={key}>{content(sections[key][0], true)}</Fragment>}
        />
        <main ref={main} tabIndex={-1} id="content">
          <div className="body">
            <div className="top">
              {visiting && (
                <button className="backArrow" aria-label={ui("返回 ", "Back to ") + (direct ? agentSetup : source)} onClick={back}>
                  <Icon name="arrow-left" size={21} />
                </button>
              )}
              {!standard && !detail && (
                <button className="backArrow" aria-label={ui("返回", "Back")} onClick={() => go(returnPage)}>
                  <Icon name="arrow-left" size={21} />
                </button>
              )}
              {!detail && (
                <h1>
                  {page}
                  {page === sections.today[0] && (
                    <small>
                      {new Date()
                        .toLocaleDateString(ui("zh-CN", "en-US"), { month: "long", day: "numeric", weekday: "long" })
                        .replace(/(\d+)月(\d+)日/, "$1 月 $2 日　")}
                    </small>
                  )}
                </h1>
              )}
              {standard === "tasks" && <div className="agendaTools" ref={setAgendaTools} />}
              <div className="tools">
                {standard === "audio" && !s.transcriptOnly && shown.includes("people") && (
                  <button className="gear todayShortcut" onClick={() => go(sections.people[0])}>
                    <Icon name="users" />{sections.people[0]}
                  </button>
                )}
                {standard === "today" && guided.data?.people_scope.watchlist && (
                  <button className="gear todayShortcut" onClick={() => go(sections.watch[0])}>
                    <HighlightIcon s={s} hidden={hidden} />{sections.watch[0]}
                  </button>
                )}
                {standard === "today" && s.canViewTimeline && (
                  <button className="gear todayShortcut" onClick={() => go(sections.time[0])}>
                    <Clock size={19} aria-hidden="true" />{ui("时间线", "Timeline")}
                  </button>
                )}
                {cats[active] && (standard || detail) && (
                  <button className="gear hiddenLink" onClick={() => open("hidden")}>
                    <EyeOff size={17} />
                    {ui("已隐藏", "Hidden")}{keys.length ? " " + keys.length : ""}
                  </button>
                )}
                {page === sections.library[0] && s.canListTokens && (
                  <button className="primary connectAgent" onClick={() => go(agentSetup)}>
                    <Icon name="plus" />
                    {ui("接入 Agent", "Connect agent")}
                  </button>
                )}
                <button className="search" onClick={() => open("search")}>
                  <Icon name="search" />
                  {ui("搜索记忆", "Search memories")}<kbd>⌘ K</kbd>
                </button>
                {s.canListTokens && standard && settings[standard] && (
                  <button
                    className="gear"
                    title={settings[standard]}
                    onClick={() => go(settings[standard]!)}
                  >
                    <Icon name="settings-2" />
                    {ui("设置", "Settings")}
                  </button>
                )}
              </div>
            </div>
            {message && <p role="status">{message}</p>}
            {core.error ? (
              <p role="alert">
                {core.error}
                <button className="link" onClick={() => core.reload()}>
                  {ui("重试", "Retry")}
                </button>
              </p>
            ) : (
              <div className="pageContent" key={current}>
                {!(visiting && direct) && content(source)}
                {direct && (
                  <Agents
                    s={s}
                    {...navigation}
                    initialRoute={pendingAgentIntent?.route}
                    initialAgentId={pendingAgentIntent?.agentId}
                    onClose={() => {
                      connect(false);
                      setPendingAgentIntent(null);
                      refresh((v) => v + 1);
                    }}
                  />
                )}
              </div>
            )}
          </div>
        </main>
      </div>
      {modal === "search" && <Search {...shared} close={() => open("")} />}
      {modal === "allHidden" && (
        <Modal title={hiddenTitle} close={() => open("")}>
          <p>
            {ui("隐藏只影响列表和搜索，不会删除记录或修改 Agent 权限。需要永久清除请使用多选删除。", "Hidden items stay in storage and keep their agent permissions. To delete them permanently, select the items and choose Delete.")}
          </p>
          {hidden.size > 0 && (
            <button className="link" onClick={() => restoreAll([...hidden])}>
              {ui("恢复全部（", "Restore all (")}{itemCount(hidden.size)}{ui("）", ")")}
            </button>
          )}
          <div className="hiddenRows">
            {[...hidden].map((k) => (
              <div className="line" key={k}>
                <div>{k.startsWith("task:") ? hiddenTasks.data?.get(k) || labels.get(k) || hiddenTask : labels.get(k) || k}</div>
                <button className="link" onClick={() => restore(k)}>
                  {ui("恢复", "Restore")}
                </button>
              </div>
            ))}
          </div>
          {!hidden.size && <p className="empty">{ui("还没有隐藏记录。", "No hidden items yet.")}</p>}
        </Modal>
      )}
      {modal === "hidden" && (
        <Modal title={ui("已隐藏 · ", "Hidden · ") + sections[active][0]} close={() => open("")}>
          <p>
            {ui("隐藏只影响列表和搜索，不会删除记录或修改 Agent 权限。恢复项目时，单独隐藏的对话仍会保留在这里。", "Hiding items removes them from lists and search without deleting records or changing agent access. Conversations hidden separately stay hidden when you restore a project.")}
          </p>
          <div className="hiddenRows">
            {keys.map((k) => (
              <div className="line" key={k}>
                <div>{k.startsWith("task:") ? hiddenTasks.data?.get(k) || hiddenTask : labels.get(k) || k}</div>
                <button className="link" onClick={() => restore(k)}>
                  {ui("恢复", "Restore")}
                </button>
              </div>
            ))}
          </div>
          {!keys.length && <p className="empty">{ui("这个页面还没有隐藏记录。", "No hidden items on this page.")}</p>}
        </Modal>
      )}
    </>
  );
}
function ignore() {}

function Versions({ s, core, go }: { s: Session; core?: string; go: (name: string) => void }) {
  const rules = useRead((a) => s.canListTokens ? s.client.getRules({}, a) : Promise.resolve(undefined));
  return (
    <section className="box settings">
      <h2>{ui("版本与更新", "Versions and updates")}</h2>
      <div className="line">
        <div>
          {ui("续记 MemoBaton", "MemoBaton")} · {s.label}
          <small>{ui("当前实例已安装的版本", "Installed on this hub")}</small>
        </div>
      </div>
      <div className="line">
        {ui("记忆内核", "Memo Core")}<small>{core ? "v" + core : ui("正在读取…", "Loading…")}</small>
      </div>
      <div className="line">
        {ui("桌面 Web", "Desktop Web")}<small>v{__WEB_VERSION__}</small>
      </div>
      {s.canListTokens && <button className="line" onClick={() => go(organization)}>
        <div>
          {ui("智能整理规则", "Organization rules")}
          <small>{rules.error || (rules.data ? "v" + rules.data.rules.package.edition : ui("正在读取…", "Loading…"))}</small>
        </div>
        <Icon name="chevron-right" />
      </button>}
    </section>
  );
}
