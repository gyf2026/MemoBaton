import { useWarmTabs } from "../../shared/ui/warmTabs";
import { Fragment, Suspense, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { Clock, EyeOff } from "lucide-react";
import { Agents, Network, type NetworkDone, type NetworkSetup, type AgentHint } from "../../shared/ui/Access";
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

const settings: Partial<Record<Section, string>> = {
  today: "首页设置",
  library: "Agent 管理",
  audio: "声音设置",
  tasks: "待办与日程设置",
  people: "人物设置",
};
const fromHash = () =>
  Object.hasOwn(sections, location.hash.slice(1))
    ? sections[location.hash.slice(1) as Section][0]
    : "今天";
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
  const [requestedPage, setPage] = useState<string>(() => sample === undefined ? fromHash() : "语音整理");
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
  const source = s.transcriptOnly ? "语音整理" : requested && !available(requested) ? "今天" : requestedPage;
  const page = visiting ? sections.network[0] : source;
  const [agendaTools, setAgendaTools] = useState<HTMLDivElement | null>(null);
  const [count, onCount] = useState(0);
  const [modal, open] = useState("");
  const [direct, connect] = useState(false);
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
  const [returnPage, remember] = useState("今天");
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
      return <small>{(k === "watch" ? guided : plugins).error ? "读取失败" : "—"}</small>;
    return (
      <button
        className="toggle"
        role="switch"
        aria-label={k === "audio" ? "语音识别" : "启用" + sections[k][0]}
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
            if (!result.ok) return "未能更改语音识别，请重试。";
            if ("ready" in result && !result.ready)
              return result.next_step === "low_power_paused"
                ? "低功耗模式下暂停识别。"
                : "识别模型尚未就绪，可在声音设置中查看进度。";
          })
        }
      />
    );
  }
  const voice = components ? summarizeVoiceStatus(components, plugins.data?.low_power) : undefined;
  const audioHint = voice?.needsSetup
    ? voice.tone === "off"
      ? "待开启"
      : voice.paused
        ? "已暂停"
        : voice.asrReady
          ? "分人待处理"
          : "待配置"
    : "";
  const hints = {
    tasks: count,
    library: directory?.needsSetup ? "待接入" : "",
    audio: audioHint,
    watch: guided.data?.people_scope.watchlist === false ? "待开启" : "",
  };
  const shown = order.filter((k) => available(k) && !collapsed.has(k));
  const homeAudio = s.canReadActivity && !collapsed.has("voiceColumn");
  const columns = Number(s.hasAgenda) + Number(s.canReadChats) + Number(homeAudio);
  function store(key: string, values: Iterable<string>) {
    try {
      localStorage.setItem(prefix + key, JSON.stringify([...values]));
    } catch {
      notice("浏览器未允许保存，刷新后这些显示设置会重置。");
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
    if (dest === "Agent 接入") {
      connect(true);
      return;
    }
    visit(false);
    connect(false);
    if (dest.startsWith("todo:")) {
      refresh((v) => v + 1);
      edit(dest.slice(5));
      dest = "待办与日程";
    }
    if (dest === "设备与同步") dest = "已连接设备";
    const key = sectionFor(dest);
    if (key) {
      if (location.hash !== "#" + key) history.pushState(null, "", "#" + key);
      remember(dest);
    } else if (sectionFor(page)) remember(page);
    setPage(dest);
  }
  useLayoutEffect(() => {
    document.documentElement.dataset.module = active;
    document.title = "续记 MemoBaton · " + (detail ? "AI 交互汇总" : page);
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
        open("搜索记忆");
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
    if (!s.canReadTodos || (modal !== "已隐藏" && modal !== "全部已隐藏")) return new Map<string,string>();
    const relevant = modal === "全部已隐藏" ? [...hidden] : keys;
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
      case "今天":
        return (
          <div className={columns === 3 ? "home three" : "home"} style={columns < 2 ? { gridTemplateColumns: "1fr" } : undefined}>
            {!columns && <p className="empty">暂无可见内容</p>}
            {s.hasAgenda && agenda}
            {s.canReadChats && <section>
              <h2>
                <a data-a="library" href="#library">
                  <Icon name="messages-square" size={20} />
                  AI 交互汇总
                  <Icon name="chevron-right" />
                </a>
                <small>最近 24 小时</small>
              </h2>
              <div className="activityFeed">
                <ConversationContent {...p} directory={directory} />
              </div>
            </section>}
            {homeAudio && (
              <section>
                <h2>
                  <Icon name="audio-lines" size={20} />
                  其他现实活动
                  <a href="#audio" className="link" data-a="audio">
                    全部
                    <Icon name="chevron-right" />
                  </a>
                </h2>
                <div className="box clips">{activity}</div>
              </section>
            )}
          </div>
        );
      case "待办与日程":
        return agenda;
      case "我的时间线":
        return activity;
      case "语音整理":
        return (
          <>
            {!preview && sample === null && <p role="alert">请用原中心所有者身份核对待确认声纹。</p>}
            {!preview && sample && <PendingList s={s} receipt={sample} close={() => review(undefined)} />}
            {s.canListTokens && <VoiceprintIntake key={sample} s={s} go={go} />}
            {!s.canPlaySpeech && <p role="status">当前身份只能查看授权来源的转写文字，不能回听原音。</p>}
            {activity}
          </>
        );
      case "值得留意":
        return <Highlights {...shared} opened={!preview} />;
      case "首页设置":
        return (
          <section className="box settings">
            <h2>首页显示</h2>
            <div className="line">
              其他现实活动
              <Toggle
                label="其他现实活动"
                value={!collapsed.has("voiceColumn")}
                change={() => toggle("voiceColumn")}
              />
            </div>
          </section>
        );
      case "功能管理":
        return (
          <>
            <section className="box settings">
              <h2>
                <Icon name="blocks" size={19} />
                内容与功能
              </h2>
              <div className="grid labels">
                <span>功能</span>
                <span>显示在侧栏</span>
                <span>启用</span>
              </div>
              {order.map((k) => (
                <div className="grid" key={k}>
                  <button onClick={() => go(sections[k][0])}>
                    <Icon name={sections[k][1]} />
                    {sections[k][0]}
                  </button>
                  <Toggle
                    label={"显示" + sections[k][0]}
                    value={!collapsed.has(k)}
                    change={() => toggle(k)}
                  />
                  {featureSwitch(k)}
                </div>
              ))}
              <output>{changeFeature.message}</output>
              <p className="empty">拖动侧栏入口或按 Option / Alt + ↑ ↓ 排序。隐藏只影响侧栏。</p>
            </section>
            <section className="box settings">
              <h2>
                <Icon name="sliders-horizontal" size={19} />
                共享设置
              </h2>
              <button className="line" onClick={() => go("Agent 管理")}>
                Agent 管理
                <Icon name="chevron-right" />
              </button>
              <button className="line" onClick={() => go("智能整理设置")}>
                智能整理设置
                <Icon name="chevron-right" />
              </button>
              <button className="line" onClick={() => open("全部已隐藏")}>
                已隐藏的内容
                <small>{hidden.size} 项</small>
                <Icon name="chevron-right" />
              </button>
            </section>
          </>
        );
      case "Agent 管理":
        return <Agents s={s} manage {...navigation} />;
      case "系统设置":
        return (
          <div className="systemLayout">
            <Versions s={s} go={go} core={core.data?.status?.version} />
            <section className="box settings">
              <h2>显示与隐藏</h2>
              <button className="line" onClick={() => open("全部已隐藏")}>
                <div>
                  已隐藏的内容
                  <small>{hidden.size} 项（可随时恢复）</small>
                </div>
                <Icon name="chevron-right" />
              </button>
            </section>
            <div className="legacy">
              <Management s={s} />
            </div>
          </div>
        );
      case "人物":
        return <PeopleView {...shared} />;
      case sections.devices[0]:
        return (
          <Suspense fallback={<p role="status">读取设备中…</p>}>
            <Devices s={s} {...navigation} />
          </Suspense>
        );
      case sections.network[0]:
        return networkPanel();
      case "声音设置":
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
      case "人物设置":
        return <PeopleSettings s={s} go={go} />;
      case "待办与日程设置":
        return s.canListTokens ? <TodoSources s={s} /> : null;
      case "值得留意设置":
        return (
          <section className="box settings">
            <h2>
              <Icon name="sparkles" size={19} />
              自动整理
            </h2>
            <div className="line">
              <div>
                值得留意
                <small>查看待办、近期记忆和运行告警中的提醒。</small>
              </div>
              <button className="link" onClick={() => go("智能整理设置")}>
                智能整理设置
                <Icon name="chevron-right" />
              </button>
              {featureSwitch("watch")}
            </div>
            <output>{changeFeature.message}</output>
          </section>
        );
      case "智能整理设置":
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
        跳到内容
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
          status={core.error ? "连接异常" : core.data ? "已连接" : "正在验证…"}
          switchTarget={switchTarget}
          preview={(key) => <Fragment key={key}>{content(sections[key][0], true)}</Fragment>}
        />
        <main ref={main} tabIndex={-1} id="content">
          <div className="body">
            <div className="top">
              {visiting && (
                <button className="backArrow" aria-label={"返回 " + (direct ? "Agent 接入" : source)} onClick={back}>
                  <Icon name="arrow-left" size={21} />
                </button>
              )}
              {!standard && !detail && (
                <button className="backArrow" aria-label="返回" onClick={() => go(returnPage)}>
                  <Icon name="arrow-left" size={21} />
                </button>
              )}
              {!detail && (
                <h1>
                  {page}
                  {page === "今天" && (
                    <small>
                      {new Date()
                        .toLocaleDateString("zh-CN", { month: "long", day: "numeric", weekday: "long" })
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
                    <HighlightIcon s={s} hidden={hidden} />值得留意
                  </button>
                )}
                {standard === "today" && s.canViewTimeline && (
                  <button className="gear todayShortcut" onClick={() => go(sections.time[0])}>
                    <Clock size={19} aria-hidden="true" />时间线
                  </button>
                )}
                {cats[active] && (standard || detail) && (
                  <button className="gear hiddenLink" onClick={() => open("已隐藏")}>
                    <EyeOff size={17} />
                    已隐藏{keys.length ? " " + keys.length : ""}
                  </button>
                )}
                {page === "AI 交互汇总" && s.canListTokens && (
                  <button className="primary connectAgent" onClick={() => go("Agent 接入")}>
                    <Icon name="plus" />
                    接入 Agent
                  </button>
                )}
                <button className="search" onClick={() => open("搜索记忆")}>
                  <Icon name="search" />
                  搜索记忆<kbd>⌘ K</kbd>
                </button>
                {s.canListTokens && standard && settings[standard] && (
                  <button
                    className="gear"
                    title={settings[standard]}
                    onClick={() => go(settings[standard]!)}
                  >
                    <Icon name="settings-2" />
                    设置
                  </button>
                )}
              </div>
            </div>
            {message && <p role="status">{message}</p>}
            {core.error ? (
              <p role="alert">
                {core.error}
                <button className="link" onClick={() => core.reload()}>
                  重试
                </button>
              </p>
            ) : (
              <div className="pageContent" key={current}>
                {!(visiting && direct) && content(source)}
                {direct && (
                  <Agents s={s} {...navigation} onClose={() => {
                    connect(false);
                    refresh((v) => v + 1);
                  }} />
                )}
              </div>
            )}
          </div>
        </main>
      </div>
      {modal === "搜索记忆" && <Search {...shared} close={() => open("")} />}
      {modal === "全部已隐藏" && (
        <Modal title="已隐藏的内容" close={() => open("")}>
          <p>
            隐藏只影响列表和搜索，不会删除记录或修改 Agent 权限。需要永久清除请使用多选删除。
          </p>
          {hidden.size > 0 && (
            <button className="link" onClick={() => restoreAll([...hidden])}>
              恢复全部（{hidden.size} 项）
            </button>
          )}
          <div className="hiddenRows">
            {[...hidden].map((k) => (
              <div className="line" key={k}>
                <div>{k.startsWith("task:") ? hiddenTasks.data?.get(k) || labels.get(k) || "待办（暂无可见标题）" : labels.get(k) || k}</div>
                <button className="link" onClick={() => restore(k)}>
                  恢复
                </button>
              </div>
            ))}
          </div>
          {!hidden.size && <p className="empty">还没有隐藏记录。</p>}
        </Modal>
      )}
      {modal === "已隐藏" && (
        <Modal title={"已隐藏 · " + sections[active][0]} close={() => open("")}>
          <p>
            隐藏只影响列表和搜索，不会删除记录或修改 Agent
            权限。恢复项目时，单独隐藏的对话仍会保留在这里。
          </p>
          <div className="hiddenRows">
            {keys.map((k) => (
              <div className="line" key={k}>
                <div>{k.startsWith("task:") ? hiddenTasks.data?.get(k) || "待办（暂无可见标题）" : labels.get(k) || k}</div>
                <button className="link" onClick={() => restore(k)}>
                  恢复
                </button>
              </div>
            ))}
          </div>
          {!keys.length && <p className="empty">这个页面还没有隐藏记录。</p>}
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
      <h2>版本与更新</h2>
      <div className="line">
        <div>
          续记 MemoBaton · {s.label}
          <small>当前实例已安装的版本</small>
        </div>
      </div>
      <div className="line">
        记忆内核<small>{core ? "v" + core : "正在读取…"}</small>
      </div>
      <div className="line">
        桌面 Web<small>v{__WEB_VERSION__}</small>
      </div>
      {s.canListTokens && <button className="line" onClick={() => go("智能整理设置")}>
        <div>
          智能整理规则
          <small>{rules.error || (rules.data ? "v" + rules.data.rules.package.edition : "正在读取…")}</small>
        </div>
        <Icon name="chevron-right" />
      </button>}
    </section>
  );
}
declare const __WEB_VERSION__: string;
