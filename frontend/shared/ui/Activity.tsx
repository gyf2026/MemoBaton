import "./speech.css";
import { ui } from "../../shared/src/ui.ts";
import { useEffect, useState, useRef, Fragment } from "react";
import { Lightbulb } from "lucide-react";
import {
  ApiError,
  matchMemoryPeople,
  mergeKnownPeople,
  speechReviewNotice,
  type KnownPerson,
  type MemoryItem,
  type TokenRecord,
} from "@memobaton/shared";
import { AgendaCalendar } from "./Agenda";
import { chatKey, chatPath, useConversations } from "./Conversations";
import { SceneShare } from "./SceneShare";
import { Modal } from "./Modal";
import { Logo } from "./Logo";
import { Icon } from "./Visual";
import { useVoiceRefresh } from "./VoiceHistory";
import { Transcript } from "./Transcript";
import { RecordingControls } from "./Journal";
import { errorText, useAction, useRead, useSnapshot, usePagePrefix, useSourceLabels } from "./hooks";
import {
  isOrganizeModelReady,
  sceneLabel,
  sourceLabel,
  sessionTitle,
  localDayKey,
  localClockTime,
  fullDayHeading,
  speakerDisplay,
  recordingCaption,
  formatLocalTime,
} from "./domain";
import type { Session } from "./session";

type Props = {
  s: Session;
  hidden: ReadonlySet<string>;
  go: (page: string) => void;
  hide: (key: string, label: string) => void;
};
function title(m: MemoryItem) {
  if (m.kind !== "segment") return m.display_title || m.title || ui("记忆", "Memory");
  const speaker = speakerDisplay(m);
  return [speaker.name, speaker.state].filter(Boolean).join(" · ");
}

function useKnownPeople(s: Session): KnownPerson[] {
  const res = useSnapshot(s, "knownPeople", async (signal) => {
    const [notesRes, vpRes] = await Promise.all([
      s.canListTokens ? s.client.listPeople(signal).catch(() => ({ items: [] })) : Promise.resolve({ items: [] }),
      s.client.getVoiceprintStatus(signal).catch(() => ({ profiles: [] })),
    ]);
    return mergeKnownPeople(notesRes.items, vpRes.profiles ?? []);
  });
  return res.data ?? [];
}

function PersonTags({ people, selfLabel = ui("我", "Me") }: { people?: string[]; selfLabel?: string }) {
  if (!people?.length) return null;
  const shown = people.slice(0, 3);
  const rest = people.length - shown.length;
  return (
    <>
      {shown.map((name) => (
        <span key={name} className={"person-tag" + (name === selfLabel ? " is-self" : "")}>
          {name}
        </span>
      ))}
      {rest > 0 && <span className="person-tag">+{rest}</span>}
    </>
  );
}
const clipKey = (m: MemoryItem) => "clip:" + m.id;

const sceneFields = {
  decisions: ui("决定", "Decisions"),
  next: ui("下一步", "Next steps"),
  my_todos: ui("我的待办", "My tasks"),
  their_commitments: ui("对方承诺", "Their commitments"),
  times: ui("时间", "Time"),
  people: ui("人物", "People"),
  topics: ui("主题", "Topic"),
  keywords: ui("关键词", "Keywords"),
};

function SceneResult({ s, m, reload }: { s: Session; m: MemoryItem; reload: () => void }) {
  const [draft, setDraft] = useState<{
    version: number; text: string; initial: string; current: string; review: boolean; evidence: string[];
  }>();
  const [stale, setStale] = useState(false);
  const notice = speechReviewNotice(m);
  const review = m.needs_refresh || m.details?.transcript_changed === true;
  const action = useAction();
  function handleReviewError(error: unknown): never {
    if (error instanceof ApiError) {
      if (error.status === 409 && draft) {
        setStale(true);
        setDraft({ ...draft, evidence: [] });
      } else if ([401, 403, 404].includes(error.status)) {
        setStale(false);
        setDraft(undefined);
      }
    }
    throw error;
  }
  function openDraft() {
    void action.run(async () => {
      // For a pending review both personal clients read the same versioned snapshot.
      // Ordinary owner edits still use history and may discover a new invalidation.
      const history = !review && s.canListTokens
        ? await s.client.getMemoryHistory(m.id).catch(handleReviewError)
        : undefined;
      const current = history?.current as { text?: string; details?: Record<string, unknown> } | undefined;
      const pending = !history || current?.details?.transcript_changed === true
        ? await s.client.getVoiceReview(m.id).catch(handleReviewError)
        : undefined;
      const version = pending?.version ?? history?.version;
      const text = pending?.text ?? current?.text;
      if (typeof version !== "number" || typeof text !== "string")
        return ui("无法读取当前摘要版本。", "Cannot read summary version.");
      const changed = !!pending;
      const evidence: string[] = [];
      if (changed || stale) {
        const context = await s.client.getMemory(m.id).catch(handleReviewError);
        for (const row of context.segments) {
          if (typeof row.text === "string") evidence.push([row.speaker_label, row.text].filter(Boolean).join(" · "));
        }
        if (changed && !evidence.length) return ui("无法读取关联转写，请检查来源权限后再核对。", "Cannot read linked transcript. Check source access.");
      }
      const initial = changed && text === "转写已更正，请查看原文" ? "" : text;
      setDraft({
        version,
        initial,
        review: changed,
        current: text,
        evidence,
        text: draft?.text ?? initial,
      });
      setStale(false);
    });
  }
  return (
    <section className="scene-result">
      {notice && <p role="status">{notice}</p>}
      <p className="memoryBody">{m.text || m.body}</p>
      {Object.entries(sceneFields).map(([key, label]) => {
        const list = m.details?.[key];
        const values = Array.isArray(list)
          ? list.filter((v): v is string => typeof v === "string" && !!v.trim())
          : [];
        return values.length ? (
          <section key={key}>
            <b>{label}</b>
            <p className="memoryBody">{values.join(" · ")}</p>
          </section>
        ) : null;
      })}
      {(s.canListTokens || (review && s.canCorrectSpeech)) && Array.isArray(m.details?.segment_ids) &&
        /^m:\d+$/.test(m.id) &&
        (draft ? (
          <form
            data-unsaved={draft.text !== draft.initial}
            onSubmit={(e) => {
              e.preventDefault();
              if (stale || !draft.text.trim()) return;
              void action.run(async () => {
                try {
                  if (!s.canListTokens) {
                    await s.client.reviewVoiceSummary(m.id, {
                      version: draft.version, text: draft.text.trim(), reviewed_transcript: true,
                    });
                  } else await s.client.updateMemory(m.id, {
                    version: draft.version,
                    text: draft.text.trim(),
                    reviewed_transcript: draft.review ? true : undefined,
                    reason: draft.review ? ui("已核对当前转写与摘要", "Transcript and summary reviewed") : ui("人工校对语音摘要", "Review voice summary"),
                  });
                } catch (error) {
                  handleReviewError(error);
                }
                reload();
              });
            }}
          >
            {draft.current !== m.text && <p>{ui("最新摘要", "Latest summary")}　{draft.current}</p>}
            {draft.evidence.length > 0 && (
              <div className="reviewEvidence">
                <b>{ui("核对依据 · 版本", "Review source · Version")} {draft.version}</b>
                {draft.evidence.map((line, i) => <p key={i}>{line}</p>)}
              </div>
            )}
            {draft.review && <small>{ui("请对照当前转写核对摘要。确认后仅解除本条记忆的提示，已确认待办需单独核对。", "Check the summary against the current transcript. Confirming clears only this notice. Review confirmed tasks separately.")}</small>}
            <textarea
              disabled={action.busy}
              aria-label={ui("摘要正文", "Summary")}
              placeholder={ui("请对照转写填写摘要", "Summarize using the transcript")}
              value={draft.text}
              onChange={(e) => setDraft({ ...draft, text: e.target.value })}
            />
            <button className="primary" disabled={stale || action.busy || !draft.text.trim() || (!draft.review && draft.text.trim() === draft.current)}>
              {draft.review ? ui("确认已核对并保存摘要", "Confirm review and save") : ui("保存摘要", "Save summary")}
            </button>
            <button type="button" disabled={action.busy} onClick={() => { setStale(false); setDraft(undefined); }}>
              {ui("取消", "Cancel")}
            </button>
          </form>
        ) : (
          <div className={s.canListTokens ? "row" : "personalReview"}>
            <button
              className="link"
              disabled={action.busy || stale}
              onClick={openDraft}
            >
              {review ? ui("核对摘要", "Review summary") : ui("编辑摘要", "Edit summary")}
            </button>
            {!s.canListTokens ? null : m.edited ? (
              <small>{ui("已人工校对", "Manually reviewed")}</small>
            ) : (
              <button
                className="link"
                disabled={action.busy}
                onClick={() =>
                  void action.run(async () => {
                    const llm = await s.client.getLlmStatus();
                    if (!isOrganizeModelReady(llm)) return ui("请先设置并授权整理模型。", "Configure and authorize a model first.");
                    const result = await s.client.triggerOrganize({ memory_id: Number(m.id.slice(2)) });
                    if (!result.ok) return ui("未完成整理，已保留原有内容。", "Organization incomplete. Original content kept.");
                    reload();
                  })
                }
              >
                {action.busy ? ui("整理中…", "Organizing…") : ui("重新整理本场景", "Reorganize scene")}
              </button>
            )}
          </div>
        ))}
      {s.canListTokens && s.target.instanceId && !draft && !review && !action.busy &&
        Array.isArray(m.details?.segment_ids) && /^m:\d+$/.test(m.id) && m.text &&
        <SceneShare key={JSON.stringify([s.viewId, s.target.instanceId, m.id, m.text])}
          s={s} id={m.id} summary={m.text} />}
      {stale && <p role="alert">
        {ui("内容已变化，草稿仍保留。请重新核对最新转写后再保存。", "Content changed. Draft saved. Review the latest transcript before saving.")}
        <button className="link" disabled={action.busy} onClick={openDraft}>{ui("读取最新版并保留草稿", "Load latest and keep draft")}</button>
      </p>}
      <output>{action.message}</output>
    </section>
  );
}

type Capture = { source: string; audio_id: number | null; segment_id: number; text?: string; time: string; has_audio?: boolean };

function Originals({
  s,
  m,
  hidden,
  reload,
}: Pick<Props, "s" | "hidden"> & { m: MemoryItem; reload: () => void }) {
  const [open, toggle] = useState(false);
  const [device, select] = useState("");
  const tokens = useSourceLabels(s);
  if (!s.canReadSegments || !Array.isArray(m.details?.recordings)) return null;
  const clips = (m.details.recordings as Capture[]).filter(
    (c) =>
      c &&
      typeof c.source === "string" &&
      Number.isSafeInteger(c.segment_id) &&
      !hidden.has("clip:s:" + c.segment_id),
  );
  const sources = Array.from(new Set(clips.map((c) => c.source)));
  const active = sources.includes(device) ? device : sources[0];
  if (!active) return null;
  return (
    <section className="scene-originals">
      <button className="link" aria-expanded={open} onClick={() => toggle(!open)}>
        {open ? ui("收起原始录音", "Hide originals") : ui("查看原始录音", "View original recordings")}
      </button>
      {open && (
        <>
          <div className="capture-tags" role="group" aria-label={ui("录音设备", "Recording device")}>
            {sources.map((name) => (
              <button key={name} aria-pressed={active === name} onClick={() => select(name)}>
                {deviceLabel(name, sources, tokens.data)}
              </button>
            ))}
          </div>
          {clips
            .filter((c) => c.source === active)
            .map((c) => {
              const focus: MemoryItem = {
                id: "s:" + c.segment_id,
                kind: "segment",
                source: c.source,
                source_kind: "device",
                audio_id: c.audio_id ?? undefined,
                time: c.time,
                text: c.text ?? "",
                has_audio: c.audio_id != null || Boolean(c.has_audio),
              };
              return (
                <div key={c.segment_id}>
                  <Transcript s={s} focus={focus} hidden={hidden} saved={reload} controls />
                  {c.audio_id != null && s.canPlaySpeech && (
                    <>
                      {m.details?.combined_body != null && s.canListTokens && (
                        <DeviceSummary s={s} id={c.audio_id} changed={reload} />
                      )}
                    </>
                  )}
                </div>
              );
            })}
        </>
      )}
    </section>
  );
}

function DeviceSummary({ s, id, changed }: { s: Session; id: number; changed: () => void }) {
  const [open, toggle] = useState(false);
  return (
    <details onToggle={(e) => toggle(e.currentTarget.open)}>
      <summary>{ui("校对设备摘要", "Review device summary")}</summary>
      {open && <RecordingScenes s={s} id={id} changed={changed} />}
    </details>
  );
}

function RecordingScenes({ s, id, changed }: { s: Session; id: number; changed?: () => void }) {
  const list = useRead((signal) => s.client.getMemories({ audio_id: id, limit: 100 }, signal), String(id));
  if (list.error) return <p role="alert">{list.error}</p>;
  if (!list.data?.items?.length) return null;
  return (
    <section className="scene-list">
      <h3>{ui("整理结果", "Results")}</h3>
      {list.data.items.map((m) => (
        <div key={m.id}>
          {m.title && <strong>{m.title}</strong>}
          <SceneResult s={s} m={m} reload={changed ?? list.reload} />
        </div>
      ))}
    </section>
  );
}

export function MemoryView({
  s,
  m,
  close,
  changed,
  allowDelete,
  hidden,
}: {
  hidden: Props["hidden"];
  allowDelete?: boolean;
  s: Session;
  m: MemoryItem;
  close: () => void;
  changed: () => void;
}) {
  const action = useAction();
  const tokens = useSourceLabels(s);
  const knownPeople = useKnownPeople(s);
  const selfLabel = ui("我", "Me");
  function reload() {
    changed();
    close();
  }
  return (
    <Modal
      title={m.kind === "segment" && m.audio_id != null ? ui("录音 #", "Recording #") + m.audio_id : title(m)}
      close={close}
    >
      {(m.kind !== "segment" || m.audio_id == null) && (
        <small className="eventTitle">
          {formatLocalTime(m.covers_from || m.time)}
          {m.kind !== "segment" && sceneLabel(m.details?.scene) && (
            <span className="scene-tag">{sceneLabel(m.details?.scene)}</span>
          )}
          <PersonTags people={matchMemoryPeople(m, knownPeople, selfLabel)} selfLabel={selfLabel} />
          {m.kind === "segment" && (
            <>　{m.details?.combined_body ? ui("录音", "Recording") : sourceLabel(m.source, tokens.data)}</>
          )}
        </small>
      )}
      {m.kind === "segment" ? (
        <>
          <Transcript s={s} focus={m} hidden={hidden} saved={reload} />
          {s.canPlaySpeech && m.audio_id != null && <RecordingScenes s={s} id={m.audio_id} />}
        </>
      ) : (
        <>
          {typeof m.details?.combined_body === "string"
            ? <p className="memoryBody">{m.details.combined_body}</p>
            : <SceneResult s={s} m={m} reload={reload} />}
          <div className="memorySourceFooter" aria-label={ui("参与设备", "Participating devices")}>
            {m.sources && m.sources.length > 0 && (m.sources.length > 1 || !!m.details?.combined_body) ? (
              m.sources.map(({ name }) => (
                <span key={name} className="source-tag">
                  {sourceLabel(name, tokens.data)}
                </span>
              ))
            ) : (
              <span className="source-tag">
                {m.details?.combined_body ? ui("录音", "Recording") : sourceLabel(m.source, tokens.data)}
              </span>
            )}
          </div>
          <Originals s={s} m={m} hidden={hidden} reload={reload} />
          {m.original_text && m.original_text !== m.text && (
            <details>
              <summary>{ui("查看原文", "View original")}</summary>
              <p className="memoryBody">{m.original_text}</p>
            </details>
          )}
        </>
      )}
      {m.audio_id != null && (
        <div className="legacy">
          <RecordingControls
            s={s}
            audioId={m.audio_id}
            hasAudio={m.has_audio}
            key={m.audio_id}
            onDeleted={reload}
            onRetranscribed={reload}
          />
        </div>
      )}
      {allowDelete && !m.details?.combined_body && m.kind !== "segment" && (
        <button
          disabled={action.busy}
          className="danger"
          onClick={() =>
            void action.run(async () => {
              if (
                window.confirm(
                  ui(
                    "彻底删除这条记录及关联的原始录音和转写？删除后无法恢复。",
                    "Permanently delete this record and its linked recordings/transcripts? This cannot be undone.",
                  ),
                )
              ) {
                await s.client.deleteMemory(m.id, {
                  permanent: true,
                  reason: ui("用户彻底删除", "Permanently deleted by user"),
                });
                reload();
              }
            })
          }
        >
          {ui("删除记忆", "Delete memory")}
        </button>
      )}
      <output>{action.message}</output>
    </Modal>
  );
}

export function Search(props: Props & { close: () => void }) {
  const [query, type] = useState(""),
    [q, search] = useState(""),
    [scope, filter] = useState(props.s.transcriptOnly ? "segment" : "");
  const tokens = useRead((a) => props.s.canListTokens ? props.s.client.listTokens(a) : Promise.resolve(undefined));
  useEffect(() => {
    const id = setTimeout(() => search(query.trim()), 250);
    return () => clearTimeout(id);
  }, [query]);
  return (
    <Modal title={ui("搜索记忆", "Search memories")} close={props.close}>
      <div className="find">
        <input
          autoFocus
          type="search"
          aria-label={ui("搜索对话、项目、录音或待办", "Search conversations, projects, recordings or tasks")}
          name="query"
          autoComplete="off"
          placeholder={props.s.transcriptOnly ? ui("搜索转写文字…", "Search transcripts…") : ui("搜索对话、项目、录音或待办…", "Search conversations, projects, recordings or tasks…")}
          value={query}
          onChange={(e) => type(e.target.value)}
        />
        {!props.s.transcriptOnly && <select aria-label={ui("搜索来源", "Search sources")} value={scope} onChange={(e) => filter(e.target.value)}>
          <option value="">{ui("全部", "All")}</option>
          {props.s.canReadSegments && <option value="segment">{ui("录音", "Recording")}</option>}
          {props.s.canReadTodos && <option value="todo">{ui("待办", "Tasks")}</option>}
          {tokens.data?.tokens
            .filter((t) => !t.scopes.includes("owner"))
            .map((t) => (
              <option key={t.id} value={"agent:" + t.id}>
                {sourceLabel("agent:" + t.id, tokens.data?.tokens)}
              </option>
            ))}
        </select>}
      </div>
      {q && q === query.trim() && (
        <Hits
          {...props}
          key={JSON.stringify([scope, q])}
          q={q}
          scope={scope}
          tokens={tokens.data?.tokens || []}
        />
      )}
    </Modal>
  );
}
export function Hits({
  s,
  go,
  hidden,
  q,
  scope,
  tokens,
  hybrid = true,
}: Props & { hybrid?: boolean; q: string; scope: string; tokens: TokenRecord[] }) {
  const agent = scope.startsWith("agent:");
  const [chatEmpty, setChatEmpty] = useState(false);
  const matches = (t: string) => t.toLocaleLowerCase().includes(q.toLocaleLowerCase());
  const todos = useRead(async (a) =>
    !s.canReadTodos || (scope && scope !== "todo")
      ? []
      : (await s.client.listTodos({}, a)).items.filter(
          (t) =>
            t.status !== "cancelled" &&
            !hidden.has("task:" + t.id) &&
            matches(t.title + " " + (t.notes || "")),
        ),
  );
  const projects = useRead(async (a) =>
    scope || !s.canReadChats
      ? []
      : (await s.client.listProjects({}, a)).items.filter(
          (p) => !hidden.has("project:" + p.id) && matches(p.display_name + " " + p.id),
        ),
  );
  const memories = useRead(async (a) =>
    scope === "todo" ||
    agent ||
    (scope === "segment" ? !s.canReadSegments : !s.canReadActivity)
      ? null
      : s.client.searchMemories(q, { hybrid, kind: scope || undefined, limit: 50 }, a),
  );
  const [reading, read] = useState<MemoryItem>();
  const res = memories.data;
  const rows = (res?.items || res?.results || res?.memories || []).filter((m) => !hidden.has(clipKey(m)));
  const errors = [todos.error, projects.error, memories.error].filter(Boolean);
  return (
    <div id="hits">
      {errors.length > 0 && <p role="alert">{ui("部分结果未能读取。", "Some results could not be loaded.")}{errors[0]}</p>}
      {projects.data?.map((p) => (
        <button className="hit" key={p.id} onClick={() => go("p:" + p.id)}>
          <strong>{p.display_name}</strong>
          <small>{ui("项目", "Projects")}</small>
        </button>
      ))}
      {todos.data?.map((t) => (
        <button className="hit" key={t.id} onClick={() => go("todo:" + t.id)}>
          <strong>{t.title}</strong>
          <small>{ui("待办 ·", "Tasks ·")} {t.status === "done" ? ui("已完成", "Done") : ui("未完成", "Open")}</small>
        </button>
      ))}
      {s.canReadChats && (!scope || agent) && <ChatHits onEmpty={setChatEmpty} s={s} hidden={hidden} q={q} go={go} scope={scope} tokens={tokens} />}
      {res?.search_mode && (
        <small>
          {ui("记忆检索 ·", "Memory search ·")}{" "}
          {res.search_mode === "hybrid" ? ui("混合检索", "Hybrid search") : res.search_mode === "fts5" ? ui("全文检索", "Full-text search") : ui("关键词匹配", "Keyword match")}
        </small>
      )}
      {rows.map((m) => {
        const scene = sceneLabel(m.details?.scene);
        const src = m.sources?.length
          ? m.sources.map(({ name }) => sourceLabel(name, tokens)).join(" · ")
          : sourceLabel(m.source, tokens);
        return (
          <button key={m.id} className="hit" onClick={() => read(m)}>
            <strong className="eventTitle">
              {title(m)}
              {scene && <span className="scene-tag">{scene}</span>}
            </strong>
            <small>{m.covers_from ? ui("发生于 ", "Occurred ") : ""}{formatLocalTime(m.covers_from || m.time)}</small>
            {(m.display_summary || m.text).slice(0, 220)}{src ? ` · ${src}` : ""}
          </button>
        );
      })}
      {todos.data &&
        projects.data &&
        memories.data !== undefined &&
        !rows.length &&
        !todos.data.length &&
        !projects.data.length &&
        !agent && (scope || !s.canReadChats || chatEmpty) && <p className="empty">{ui("暂无匹配记录", "No matching records")}</p>}
      {reading && (
        <MemoryView
          hidden={hidden}
          s={s}
          m={reading}
          close={() => read(undefined)}
          changed={memories.reload}
        />
      )}
    </div>
  );
}
function ChatHits({
  onEmpty,
  s,
  hidden,
  q,
  go,
  scope,
  tokens,
}: Pick<Props, "s" | "hidden" | "go"> & { onEmpty: (empty: boolean) => void; q: string; scope: string; tokens: TokenRecord[] }) {
  const result = useConversations(s, hidden, undefined, q);
  const rows = result.rows.filter((r) => !scope || scope === r.agent);
  useEffect(() => onEmpty(result.loaded && !rows.length), [result.loaded, rows.length, onEmpty]);
  return (
    <>
      {rows.map((r) => (
        <button key={chatKey(r)} className="hit" onClick={() => go(chatPath(r, ui("AI 交互汇总", "AI conversations")))}>
          <strong>{sessionTitle(r)}</strong>
          <small>
            {sourceLabel(r.agent, tokens)} · {formatLocalTime(r.occurred_at || r.received_at || "")}
          </small>
          {r.latest_user_preview}
        </button>
      ))}
      {scope && result.loaded && !rows.length && <p className="empty">{ui("暂无匹配的对话。", "No matching conversations.")}</p>}
      {result.more}
    </>
  );
}

function useHighlights({ s, hidden }: Pick<Props, "s" | "hidden">, opened: boolean) {
  const key = "memobaton.highlights.seen." + s.preferenceKey;
  const list = useSnapshot(s, "watchlist", (a) => s.client.getWatchlist(5, a), key);
  const items = list.data?.items.filter(
    (i) => !hidden.has("tip:" + i.id) && !(i.kind === "todo" && hidden.has("task:" + i.source_ref)),
  );
  const [count, setCount] = useState(0);
  useEffect(() => {
    if (!items) return;
    try {
      // No server read receipt. Baseline the first snapshot, then acknowledge only on successful display.
      const saved = localStorage.getItem(key);
      const seen = new Set<string>(saved ? JSON.parse(saved) : []);
      if (opened || !saved) {
        for (const item of items) seen.add(item.id);
        localStorage.setItem(key, JSON.stringify([...seen].slice(-500)));
      } else {
        setCount(items.filter(item => !seen.has(item.id)).length);
      }
    } catch { /* Storage unavailable. Leave the shortcut unbadged. */ }
  }, [list.data, hidden, key, opened]);
  return { list, items, count };
}

export function HighlightIcon(props: Pick<Props, "s" | "hidden">) {
  const { count } = useHighlights(props, false);
  return (
    <span className="highlightIcon">
      <Lightbulb size={19} aria-hidden="true" />
      {count > 0 && <span aria-label={ui(count + " 条新增", count + " new")}>{count}</span>}
    </span>
  );
}

export function Highlights({ s, hidden, hide, go, opened = true }: Props & { opened?: boolean }) {
  const { list, items } = useHighlights({ s, hidden }, opened);
  const dismiss = useAction();
  if (list.error)
    return (
      <p role="alert">
        {list.error}
        <button onClick={list.reload}>{ui("重试", "Retry")}</button>
      </p>
    );
  if (!items) return <p role="status">{ui("正在读取…", "Loading…")}</p>;
  if (!items.length)
    return (
      <section className="start">
        {s.mobile ? <p>{ui("暂无可见提醒", "No visible reminders")}</p> : (
          <>
            <Icon name="sparkles" size={38} />
            <h2>{ui("从每天的记录里发现容易遗漏的事", "Find things you might miss in daily records")}</h2>
            <p>{ui("暂无可见提醒。可在设置中查看智能整理状态。", "No visible reminders. Check organization status in Settings.")}</p>
          </>
        )}
        <button className="primary" onClick={() => go(ui("值得留意设置", "Highlights settings"))}>
          {ui("值得留意设置", "Highlights settings")}
        </button>
      </section>
    );
  return (
    <>
      <output>{dismiss.message}</output>
      <div className="notes">
        {items.map((i) => (
          <div key={i.id} className="hideRow">
            <button
              className="note"
              onClick={() =>
                go(
                  i.kind === "todo" ? "todo:" + i.source_ref : i.kind === "alert" ? ui("系统设置", "System settings") : ui("我的时间线", "Timeline"),
                )
              }
            >
              <strong>{i.title}</strong>
              <p>{i.summary}</p>
              <small>
                {formatLocalTime(i.created_at)}
                <Icon name="chevron-right" />
              </small>
            </button>
            <button
              className="hideItem dismissTip"
              disabled={dismiss.busy}
              onClick={() =>
                void dismiss.run(async () => {
                  if (window.confirm(ui("在记忆中心忽略这条提醒？其他设备也将不再显示。", "Dismiss this reminder on the hub and all devices?"))) {
                    await s.client.dismissWatchlistItem(i.id);
                    list.reload();
                  }
                })
              }
            >
              {ui("忽略", "Dismiss")}
            </button>
            <button className="hideItem" onClick={() => hide("tip:" + i.id, i.title)}>
              {ui("隐藏", "Hide")}
            </button>
          </div>
        ))}
      </div>
    </>
  );
}

type EventRow = {
  key: string;
  selectId?: string;
  memoryId?: string;
  audioId?: number;
  chatDelete?: {
    project_id?: string;
    agent: string;
    session_id?: string;
    material_id?: string;
  };
  when: string;
  ended?: string;
  hiddenTitle?: string;
  recording?: boolean;
  title: string;
  text: string;
  source: string;
  open: () => void;
  project?: string;
  unorganized?: boolean;
  scene?: string;
  people?: string[];
};

type DayEntry =
  | { kind: "row"; row: EventRow }
  | { kind: "unorganized"; key: string; rows: EventRow[] };
function deviceLabel(name: string, devices: string[], tokens: TokenRecord[] = []) {
  const label = sourceLabel(name, tokens);
  return devices.some(other => other !== name && sourceLabel(other, tokens) === label)
    || [ui("录音", "Recording"), ui("全部", "All"), ui("项目", "Projects")].includes(label)
    ? `${label} (${name})` : label;
}

export function activityQuery(s: Session, home: boolean, voice: boolean, device?: string) {
  const limit = home ? 5 : 50;
  return async (signal: AbortSignal, cursor?: string) => {
    const offset = Number(cursor ?? 0);
    const result = await s.client.getMemories({ limit, offset, device, kind: home || voice ? "voice_timeline" : "timeline" }, signal);
    const meta = result.devices ?? [];
    return {
      meta,
      items: result.items || result.memories || [],
      next: result.has_more ? String(result.next_offset ?? offset + limit) : undefined,
    };
  };
}

type ActivityProps = Props & { page: string; audioHint: string };
export function Activity(props: ActivityProps) {
  return <ActivityPage key={JSON.stringify([props.s.viewId, props.page])} {...props} />;
}

function ActivityPage(props: ActivityProps) {
  const { s, go, hidden, hide, page, audioHint } = props;
  const home = page === ui("今天", "Today"),
    voice = page === ui("语音整理", "Voice summaries");
  const [reading, read] = useState<MemoryItem>();
  const [filter, setFilter] = useState("");
  const device = filter.startsWith("device:") ? filter.slice(7) : undefined;
  const recordings = filter === "recordings" || !!device;
  // Keep the warm-tab key for the default view. A filtered page must
  // never append to the unfiltered cursor or to another device.
  const key = recordings ? JSON.stringify([page, device]) : page;
  const memories = usePagePrefix(home || voice ? s : null, "activity:" + key,
    activityQuery(s, home, voice || recordings, device));
  const organizeQueue = useRead(
    (signal) =>
      s.canListTokens
        ? s.client.getOrganizeQueue(signal).catch(() => undefined)
        : Promise.resolve(undefined),
    String(s.viewId) + ":" + key,
    true,
  );
  const items = [...new Map((memories.data?.items ?? []).map(m => [m.id, m])).values()];
  const hasMore = Boolean(memories.data?.next);
  const pendingTotal = organizeQueue.data?.pending;
  const queueRunning = (organizeQueue.data?.running ?? 0) > 0;
  const tokens = useSourceLabels(s);
  const knownPeople = useKnownPeople(s);
  const selfLabel = ui("我", "Me");
  const reload = memories.reload;
  useVoiceRefresh(s, reload);
  const clips = items.filter((m) => !hidden.has(clipKey(m)));
  const today = localDayKey(new Date().toISOString())!;
  const recent = clips.filter((m) => localDayKey(m.time) === today);
  const selected = reading && clips.find(m => m.id === reading.id);
  const detail = selected && (
    <MemoryView
      hidden={hidden}
      s={s}
      m={selected}
      close={() => read(undefined)}
      allowDelete={s.canListTokens}
      changed={reload}
    />
  );
  const state = memories.error ? (
    <p role="alert">
      {memories.error}
      <button onClick={memories.reload}>{ui("重试", "Retry")}</button>
    </p>
  ) : !memories.data ? (
    <p className="empty">{ui("正在读取…", "Loading…")}</p>
  ) : null;
  const setup = (
    <button className="link" onClick={() => go(ui("声音设置", "Voice settings"))}>
      {ui("设置语音识别", "Set up speech recognition")}
      <Icon name="chevron-right" />
    </button>
  );
  if (home)
    return (
      <>
        {state ||
          (!recent.length ? (
            <div className="guide">
              {audioHint === ui("待开启", "Off")
                ? ui("尚未开启语音识别。", "Speech recognition is off.")
                : audioHint
                  ? audioHint === ui("待配置", "Setup needed")
                    ? ui("识别模型尚未就绪。", "Speech model not ready.")
                    : ui("语音识别 · ", "Speech recognition · ") + audioHint
                  : ui("今天没有可见的录音。", "No visible recordings today.")}
              <br />
              {audioHint && setup}
            </div>
          ) : (
            (() => {
              const entries: Array<
                | { kind: "item"; item: MemoryItem }
                | { kind: "unorganized"; items: MemoryItem[] }
              > = [];
              for (const m of recent) {
                if (m.kind === "segment") {
                  const prev = entries.at(-1);
                  if (prev?.kind === "unorganized") prev.items.push(m);
                  else entries.push({ kind: "unorganized", items: [m] });
                } else {
                  entries.push({ kind: "item", item: m });
                }
              }
              return entries.map((entry) => {
                if (entry.kind === "unorganized") {
                  const newest = entry.items[0];
                  const oldest = entry.items[entry.items.length - 1];
                  const start = localClockTime(oldest.time);
                  const end = localClockTime(newest.ended || newest.covers_to || newest.time);
                  const range = start && end && start !== end ? `${start}–${end}` : start;
                  return (
                    <button
                      type="button"
                      className="clip unorganizedClip"
                      key={`unorg:${newest.id}`}
                      onClick={() => go(ui("语音整理", "Voice summaries"))}
                    >
                      <small>{ui("今天", "Today")} {range}</small>
                      <strong className="eventTitle">
                        {pendingTotal != null && pendingTotal > entry.items.length
                          ? ui(`未整理语音（${pendingTotal} 段）`, `Pending voice (${pendingTotal})`)
                          : hasMore
                            ? ui(`未整理语音（${entry.items.length}+ 段）`, `Pending voice (${entry.items.length}+)`)
                            : ui(`未整理语音（${entry.items.length} 段）`, `Pending voice (${entry.items.length})`)}
                      </strong>
                      {newest.text.slice(0, 80)}
                    </button>
                  );
                }
                const m = entry.item;
                return (
                  <div className="hideRow" key={m.id}>
                    <button className="clip" onClick={() => read(m)}>
                      <small>{ui("今天", "Today")} {localClockTime(m.time)}</small>
                      <strong className="eventTitle">
                        {title(m)}
                        {sceneLabel(m.details?.scene) && <span className="scene-tag">{sceneLabel(m.details?.scene)}</span>}
                        <PersonTags people={matchMemoryPeople(m, knownPeople, selfLabel)} selfLabel={selfLabel} />
                      </strong>
                      {(m.display_summary || m.text).slice(0, 100)}
                      {(() => {
                        const src = m.sources?.length
                          ? m.sources.map(({ name }) => sourceLabel(name, tokens.data)).join(" · ")
                          : sourceLabel(m.source, tokens.data);
                        return src ? ` · ${src}` : "";
                      })()}
                    </button>
                    <button className="hideItem" onClick={() => hide(clipKey(m), m.kind === "segment" ? recordingCaption(m) : title(m))}>
                      {ui("隐藏", "Hide")}
                    </button>
                  </div>
                );
              });
            })()
          ))}
        {detail}
      </>
    );
  if (voice && !filter && audioHint && memories.data && !clips.length)
    return (
      <section className="start">
        <Icon name="audio-lines" size={38} />
        <h2>{ui("把录音整理成文字", "Turn recordings into text")}</h2>
        <p>{ui("在", "Use ")} {s.label} {ui("整理来自录音设备的音频。", " to process audio from recorders.")}</p>
        {setup}
      </section>
    );
  const devices = memories.data?.meta ?? [];
  const rows: EventRow[] = clips.map((m) => {
    const isMemory = m.kind !== "segment" && m.id.startsWith("m:");
    const isSegment = m.kind === "segment";
    return {
      key: clipKey(m),
      selectId: isMemory || isSegment ? m.id : undefined,
      memoryId: isMemory ? m.id : undefined,
      audioId: isSegment && m.audio_id != null ? m.audio_id : undefined,
      recording: voice || m.kind === "segment" || devices.includes(m.source),
      hiddenTitle: m.kind === "segment" ? recordingCaption(m) : undefined,
      when: m.time,
      ended: m.ended || m.covers_to,
      title: title(m),
      text: m.display_summary || m.text,
      source:
        m.sources && m.sources.length > 1
          ? m.sources.map(({ name }) => sourceLabel(name, tokens.data)).join(" · ")
          : m.kind === "segment" || m.details?.combined_body
            ? ui("录音", "Recording")
            : sourceLabel(m.source, tokens.data),
      open: () => read(m),
      unorganized: isSegment,
      scene: sceneLabel(m.details?.scene) || undefined,
      people: matchMemoryPeople(m, knownPeople, selfLabel),
    };
  });
  const more = memories.data?.next && (
    <button
      className="more link"
      disabled={memories.pending} onClick={memories.more}
    >
      {ui("加载更早记录", "Load earlier")}
    </button>
  );
  const list = {
    ...props,
    rows,
    more,
    filter,
    setFilter,
    devices,
    recordings,
    reload,
    hasMore,
    pendingTotal,
    queueRunning,
    reloadQueue: organizeQueue.reload,
  };
  return (
    <>
      {state}
      {voice ? <Events {...list} voice /> : <Combined {...list} />}
      {detail}
    </>
  );
}
type EventsProps = Props & {
  filter: string;
  setFilter: (key: string) => void;
  devices: string[];
  recordings: boolean;
  voice?: boolean;
  rows: EventRow[];
  more: React.ReactNode;
  reload: () => void;
  hasMore?: boolean;
  pendingTotal?: number;
  queueRunning?: boolean;
  reloadQueue?: () => void;
};
function Combined(props: EventsProps) {
  const { s, hidden, go } = props;
  const tokens = useRead((a) => s.canListTokens ? s.client.listTokens(a) : Promise.resolve(undefined));
  const chats = useConversations(s, hidden);
  const rows = chats.rows.map((r) => {
    const key = chatKey(r);
    const projectId = typeof r.project_id === "string" && r.project_id ? r.project_id : undefined;
    return {
      key,
      selectId: key,
      chatDelete: {
        project_id: projectId,
        agent: r.agent,
        session_id: r.session_id || undefined,
        material_id: r.material_id || r.latest_material_id || undefined,
      },
      when: r.occurred_at || r.received_at || "",
      title: sessionTitle(r),
      text: r.latest_user_preview || "",
      source: sourceLabel(r.agent, tokens.data?.tokens),
      project: projectId,
      open: () => go(chatPath(r, ui("我的时间线", "Timeline"))),
    };
  });
  return (
    <Events
      {...props}
      reload={() => {
        s.remoteSnapshots?.invalidate();
        props.reload();
        chats.reload();
      }}
      rows={props.recordings ? props.rows : [...props.rows, ...rows]}
      more={
        <>
          {!props.recordings && chats.more}
          {props.more}
        </>
      }
    />
  );
}
function Events({
  s,
  rows,
  hide,
  more,
  voice,
  filter,
  setFilter,
  devices,
  reload,
  hasMore,
  pendingTotal,
  queueRunning,
  reloadQueue,
}: EventsProps) {
  const today = localDayKey(new Date().toISOString())!;
  const tokens = useSourceLabels(s);
  const [month, change] = useState(today.slice(0, 7)),
    [monthFilter, setMonthFilter] = useState(false),
    [calendar, browse] = useState(""),
    [selected, choose] = useState(""),
    [axis, toggle] = useState(true);
  const userPickedMonth = useRef(false);
  const [expandedUnorganized, setExpandedUnorganized] = useState<Set<string>>(() => new Set());
  const toggleUnorganized = (key: string) => {
    setExpandedUnorganized((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };
  const [organizingNow, setOrganizingNow] = useState(false);
  const [livePending, setLivePending] = useState<number | undefined>(pendingTotal);
  useEffect(() => {
    setLivePending(pendingTotal);
  }, [pendingTotal]);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);
  const [multiSelect, setMultiSelect] = useState(false);
  const [picked, setPicked] = useState<Set<string>>(() => new Set());
  const [batchBusy, setBatchBusy] = useState(false);
  const [batchStatus, setBatchStatus] = useState("");
  const holdTimer = useRef<number>(0);
  const holdOrigin = useRef<{ x: number; y: number } | null>(null);
  const longPressFired = useRef(false);
  const suppressClickKey = useRef<string | null>(null);
  const suppressUntil = useRef<number>(0);
  const agenda = useRef<HTMLElement>(null);
  const counts = new Map<string, number>();
  const filtered = rows.filter(r => filter === "projects" ? r.project :
    filter.startsWith("label:") ? !r.recording && r.source === filter.slice(6) : true);
  const options = new Map([["", ui("全部", "All")]]);
  if (rows.some(r => r.project)) options.set("projects", ui("项目", "Projects"));
  if (devices.length || rows.some(r => r.recording) || filter === "recordings")
    options.set("recordings", ui("录音", "Recording"));
  for (const name of devices) options.set("device:" + name, deviceLabel(name, devices, tokens.data));
  for (const row of rows) if (!row.recording && row.source) options.set("label:" + row.source, row.source);
  for (const r of filtered) {
    const key = localDayKey(r.when);
    if (key) counts.set(key, (counts.get(key) || 0) + 1);
  }
  const visible = filtered
    .filter((r) => !monthFilter || localDayKey(r.when)?.startsWith(month))
    .sort((a, b) => Date.parse(a.when) - Date.parse(b.when));
  useEffect(() => {
    if (userPickedMonth.current || filtered.length === 0) return;
    let latest = "";
    for (const r of filtered) {
      const m = localDayKey(r.when)?.slice(0, 7) || "";
      if (m > latest) latest = m;
    }
    if (latest && latest !== month) {
      change(latest);
    }
  }, [filtered, month]);
  const visibleSelectableIds = visible
    .map((r) => r.selectId)
    .filter((id): id is string => !!id);
  const selectedRows = visible.filter((r) => r.selectId && picked.has(r.selectId));
  const selectedList = selectedRows.map((r) => r.selectId!);
  const allSelected =
    visibleSelectableIds.length > 0 && selectedList.length === visibleSelectableIds.length;
  const clearHold = () => {
    if (holdTimer.current) {
      window.clearTimeout(holdTimer.current);
      holdTimer.current = 0;
    }
    holdOrigin.current = null;
  };
  const exitMultiSelect = () => {
    if (batchBusy) return;
    clearHold();
    setMultiSelect(false);
    setPicked(new Set());
    setBatchStatus("");
  };
  const togglePick = (selectId: string) => {
    setPicked((prev) => {
      const next = new Set(prev);
      if (next.has(selectId)) next.delete(selectId);
      else next.add(selectId);
      return next;
    });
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
  useEffect(() => {
    if (!s.canListTokens || !queueRunning || organizingNow) return;
    let lastPending: number | undefined = pendingTotal;
    let lastProgressSig = "";
    const sigOf = (items?: Array<{ id?: string; status?: string; detail?: string | null }>) =>
      (items ?? [])
        .slice(0, 6)
        .map((i) => `${i.id ?? ""}:${i.status ?? ""}:${i.detail ?? ""}`)
        .join("|");
    let stopped = false;
    const timer = window.setInterval(() => {
      if (stopped || document.hidden || s.client.sessionSignal.aborted) return;
      void s.client
        .getOrganizeQueue()
        .then((q) => {
          if (stopped || !mountedRef.current || s.client.sessionSignal.aborted) return;
          const nextSig = sigOf(q.items);
          const pendingDecreased =
            typeof q.pending === "number" &&
            typeof lastPending === "number" &&
            q.pending < lastPending;
          setLivePending(q.pending);
          if (pendingDecreased || (lastProgressSig && nextSig !== lastProgressSig)) {
            s.remoteSnapshots?.invalidate();
            reload();
          }
          lastPending = q.pending;
          lastProgressSig = nextSig;
          if (q.running === 0) {
            stopped = true;
            window.clearInterval(timer);
            s.remoteSnapshots?.invalidate();
            reload();
            reloadQueue?.();
          }
        })
        .catch(() => {});
    }, 3000);
    return () => {
      stopped = true;
      window.clearInterval(timer);
    };
  }, [s, queueRunning, organizingNow, reload, reloadQueue, pendingTotal]);
  const runOrganizeNow = async () => {
    if (organizingNow || batchBusy) return;
    setOrganizingNow(true);
    setBatchStatus(ui("已提交整理，正在处理中…", "Organizing…"));
    const sigOf = (items?: Array<{ id?: string; status?: string; detail?: string | null }>) =>
      (items ?? [])
        .slice(0, 6)
        .map((i) => `${i.id ?? ""}:${i.status ?? ""}:${i.detail ?? ""}`)
        .join("|");
    try {
      const res = (await s.client.triggerOrganize({ async: true })) as {
        ok?: boolean;
        error?: string;
        pending?: number;
        status?: {
          pending?: number;
          items?: Array<{ id?: string; status?: string; detail?: string | null; error?: string | null }>;
        };
      };
      if (!mountedRef.current || s.client.sessionSignal.aborted) return;
      if (res && res.ok === false) {
        setBatchStatus(res.error || ui("整理请求未受理，请检查整理队列", "Request rejected. Check queue."));
        return;
      }
      const prevFirstId = res.status?.items?.[0]?.id;
      let lastPending: number | undefined = res.pending ?? res.status?.pending;
      let lastProgressSig = sigOf(res.status?.items);
      if (typeof lastPending === "number") setLivePending(lastPending);
      let sawRunning = false;
      const maxAttempts = 90;
      for (let attempt = 0; attempt < maxAttempts; attempt += 1) {
        const delayMs = attempt === 0 ? 1200 : 2000;
        await new Promise((resolve) => window.setTimeout(resolve, delayMs));
        if (!mountedRef.current || s.client.sessionSignal.aborted) return;
        const q = await s.client.getOrganizeQueue();
        if (!mountedRef.current || s.client.sessionSignal.aborted) return;
        const nextSig = sigOf(q.items);
        const pendingDecreased =
          typeof q.pending === "number" &&
          typeof lastPending === "number" &&
          q.pending < lastPending;
        if (q.running > 0) {
          sawRunning = true;
          setLivePending(q.pending);
          if (nextSig !== lastProgressSig || pendingDecreased) {
            lastProgressSig = nextSig;
            lastPending = q.pending;
            s.remoteSnapshots?.invalidate();
            reload();
          }
          setBatchStatus(
            typeof q.pending === "number" && q.pending > 0
              ? ui(`正在整理，剩余 ${q.pending} 段…`, `Organizing, ${q.pending} left…`)
              : ui("正在整理中…", "Organizing…"),
          );
          continue;
        }
        const latest = q.items?.[0];
        const hasNewItem = !!latest?.id && latest.id !== prevFirstId;
        if (sawRunning || q.pending === 0 || hasNewItem) {
          setLivePending(q.pending);
          reloadQueue?.();
          s.remoteSnapshots?.invalidate();
          reload();
          if (hasNewItem && latest?.status === "failed") {
            setBatchStatus(latest.error || ui("整理失败，请检查模型设置", "Organization failed. Check LLM settings."));
            return;
          }
          setBatchStatus(
            latest?.detail && hasNewItem
              ? ui(`已完成整理 · ${latest.detail}`, `Done · ${latest.detail}`)
              : ui("已完成整理", "Organization complete"),
          );
          return;
        }
      }
      s.remoteSnapshots?.invalidate();
      reload();
      reloadQueue?.();
      setBatchStatus(ui("仍在后台整理中，稍后刷新查看", "Still organizing in background. Refresh later."));
    } catch (err) {
      if (!mountedRef.current || s.client.sessionSignal.aborted) return;
      if (err instanceof ApiError && err.code === "llm_not_configured") {
        setBatchStatus(
          ui("请先在「智能整理设置」配置并启用语言模型", "Configure and enable an LLM in Organization settings first"),
        );
      } else {
        setBatchStatus(errorText(err));
      }
    } finally {
      if (mountedRef.current) setOrganizingNow(false);
    }
  };
  const runBatchReorganize = async () => {
    if (!selectedRows.length || batchBusy) return;
    setBatchBusy(true);
    const failed: string[] = [];
    let okCount = 0;
    let firstError = "";
    const memoryRows = selectedRows.filter((r) => !!r.memoryId);
    const segmentRows = selectedRows.filter((r) => !r.memoryId && !r.chatDelete);
    const totalSteps = memoryRows.length + (segmentRows.length ? 1 : 0);
    let step = 0;
    try {
      const llm = await s.client.getLlmStatus().catch(() => undefined);
      if (llm && !llm.enabled) {
        setBatchStatus(ui("请先在「智能整理设置」中配置并启用语言模型", "Configure and enable an LLM in Organization settings first"));
        return;
      }
      for (const row of memoryRows) {
        if (s.client.sessionSignal.aborted) break;
        const id = row.memoryId!;
        const numericId = Number(id.slice(2));
        step += 1;
        setBatchStatus(
          ui(
            `正在重新整理 ${step}/${totalSteps}…`,
            `Re-organizing ${step}/${totalSteps}…`,
          ),
        );
        if (!Number.isSafeInteger(numericId) || numericId <= 0) {
          failed.push(id);
          if (!firstError) firstError = ui("无效的记忆编号", "Invalid memory ID");
          continue;
        }
        try {
          const res = await s.client.triggerOrganize({ memory_id: numericId, async: false }) as { ok?: boolean; error?: string };
          if (res && res.ok === false) {
            failed.push(id);
            if (!firstError) firstError = res.error || ui("未能重新整理", "Re-organize failed");
          } else {
            okCount += 1;
          }
        } catch (err) {
          failed.push(id);
          if (!firstError) {
            firstError = err instanceof Error ? err.message : ui("未能重新整理", "Re-organize failed");
          }
        }
      }
      if (segmentRows.length && !s.client.sessionSignal.aborted) {
        step += 1;
        setBatchStatus(
          ui(
            `正在整理待处理录音 ${step}/${totalSteps}…`,
            `Organizing pending recordings ${step}/${totalSteps}…`,
          ),
        );
        try {
          const res = await s.client.triggerOrganize({ async: false }) as { ok?: boolean; error?: string };
          if (res && res.ok === false) {
            for (const row of segmentRows) failed.push(row.selectId!);
            if (!firstError) firstError = res.error || ui("未能重新整理", "Re-organize failed");
          } else {
            okCount += segmentRows.length;
          }
        } catch (err) {
          for (const row of segmentRows) failed.push(row.selectId!);
          if (!firstError) {
            firstError = err instanceof Error ? err.message : ui("未能重新整理", "Re-organize failed");
          }
        }
      }
      reload();
      if (!failed.length) {
        setMultiSelect(false);
        setPicked(new Set());
        setBatchStatus(
          ui(`已重新整理 ${okCount} 项`, `Re-organized ${okCount} items`),
        );
      } else {
        setPicked(new Set(failed));
        setBatchStatus(
          ui(
            `成功 ${okCount} 项，失败 ${failed.length} 项${firstError ? "：" + firstError : ""}`,
            `Re-organized ${okCount}, failed ${failed.length}${firstError ? ": " + firstError : ""}`,
          ),
        );
      }
    } finally {
      setBatchBusy(false);
    }
  };
  const runBatchDelete = async () => {
    if (!selectedRows.length || batchBusy) return;
    const memoryRows = selectedRows.filter((r) => !!r.memoryId);
    const chatRows = selectedRows.filter((r) => !!r.chatDelete);
    const audioRows = selectedRows.filter((r) => !r.memoryId && !r.chatDelete && r.audioId != null);
    const audioIds = [...new Set(audioRows.map((r) => r.audioId!))];
    const deletableWithoutAudio = selectedRows.filter(
      (r) => !r.memoryId && !r.chatDelete && r.audioId == null,
    );
    const confirmMsg =
      chatRows.length === selectedRows.length
        ? ui(
            `彻底删除选中的 ${chatRows.length} 条已上报会话？删除后无法恢复。`,
            `Permanently delete ${chatRows.length} selected reported sessions? This cannot be undone.`,
          )
        : ui(
            `彻底删除选中的 ${selectedRows.length} 项（包含关联的录音、转写或已上报会话）？删除后无法恢复。`,
            `Permanently delete ${selectedRows.length} selected items (including linked recordings, transcripts, or reported sessions)? This cannot be undone.`,
          );
    const confirmed = window.confirm(confirmMsg);
    if (!confirmed) return;
    const sessionSignal = s.client.sessionSignal;
    if (sessionSignal.aborted) return;
    setBatchBusy(true);
    let okCount = 0;
    const failed: string[] = [];
    let firstError = "";
    const totalSteps = memoryRows.length + audioIds.length + chatRows.length;
    let step = 0;
    try {
      for (const row of chatRows) {
        if (sessionSignal.aborted) break;
        step += 1;
        setBatchStatus(
          ui(
            `正在删除会话 ${step}/${totalSteps}…`,
            `Deleting session ${step}/${totalSteps}…`,
          ),
        );
        try {
          await s.client.deleteAgentSession(row.chatDelete!);
          okCount += 1;
        } catch (err) {
          if (sessionSignal.aborted) break;
          failed.push(row.selectId!);
          if (!firstError) {
            firstError = err instanceof Error ? err.message : ui("删除失败", "Delete failed");
          }
        }
      }
      for (const row of memoryRows) {
        if (sessionSignal.aborted) break;
        const id = row.memoryId!;
        step += 1;
        setBatchStatus(
          ui(
            `正在删除 ${step}/${totalSteps}…`,
            `Deleting ${step}/${totalSteps}…`,
          ),
        );
        try {
          await s.client.deleteMemory(id, {
            permanent: true,
            reason: ui("用户批量彻底删除", "Permanently deleted in batch"),
          });
          okCount += 1;
        } catch (err) {
          if (sessionSignal.aborted) break;
          failed.push(id);
          if (!firstError) {
            firstError = err instanceof Error ? err.message : ui("删除失败", "Delete failed");
          }
        }
      }
      for (const audioId of audioIds) {
        if (sessionSignal.aborted) break;
        const matchingIds = audioRows.filter((r) => r.audioId === audioId).map((r) => r.selectId!);
        step += 1;
        setBatchStatus(
          ui(
            `正在删除录音 ${step}/${totalSteps}…`,
            `Deleting recording ${step}/${totalSteps}…`,
          ),
        );
        try {
          await s.client.deleteRecording(audioId);
          okCount += matchingIds.length;
        } catch (err) {
          if (sessionSignal.aborted) break;
          // If a selected memory in this same batch already cascade-deleted this clip, treat 404 as done.
          const isCascadeNotFound =
            memoryRows.length > 0 &&
            typeof err === "object" &&
            err !== null &&
            "status" in err &&
            (err as { status?: number }).status === 404;
          if (isCascadeNotFound) {
            okCount += matchingIds.length;
          } else {
            failed.push(...matchingIds);
            if (!firstError) {
              firstError = err instanceof Error ? err.message : ui("删除失败", "Delete failed");
            }
          }
        }
      }
      if (sessionSignal.aborted) return;
      for (const row of deletableWithoutAudio) {
        failed.push(row.selectId!);
        if (!firstError) firstError = ui("该转写没有关联可删除的原始录音", "No recording file available to delete");
      }
      reload();
      if (!failed.length) {
        setMultiSelect(false);
        setPicked(new Set());
        setBatchStatus(
          ui(`已删除 ${okCount} 项`, `Deleted ${okCount} items`),
        );
      } else {
        setPicked(new Set(failed));
        setBatchStatus(
          ui(
            `已删除 ${okCount} 项，失败 ${failed.length} 项${firstError ? "：" + firstError : ""}`,
            `Deleted ${okCount}, failed ${failed.length}${firstError ? ": " + firstError : ""}`,
          ),
        );
      }
    } finally {
      setBatchBusy(false);
    }
  };
  const days = [...counts.keys()].filter(key => !monthFilter || key.startsWith(month));
  if (selected && !counts.has(selected)) days.push(selected);
  const totalLoadedUnorganized = visible.filter((r) => r.unorganized).length;
  const earliestUnorganizedKey = (() => {
    for (const day of [...days].sort()) {
      const firstUnorg = visible.find((r) => localDayKey(r.when) === day && r.unorganized);
      if (firstUnorg) return `unorganized:${day}:${firstUnorg.key}`;
    }
    return undefined;
  })();
  const latestKey = visible.length ? visible[visible.length - 1].key : "";
  useEffect(() => {
    const node = agenda.current;
    if (!node) return;
    const raf = window.requestAnimationFrame(() => {
      const focus = node.querySelector<HTMLElement>(".focusedDay");
      node.scrollTop = focus ? focus.offsetTop - node.offsetTop - 18 : node.scrollHeight;
    });
    return () => window.cancelAnimationFrame(raf);
  }, [selected, month, monthFilter, filter, visible.length, latestKey]);
  function renderDay(day: string) {
    const daily = visible.filter((r) => localDayKey(r.when) === day);
    const groups = new Map<string, EventRow[]>();
    const entries: DayEntry[] = [];
    for (const r of daily) {
      if (r.unorganized) {
        const prev = entries.at(-1);
        if (prev?.kind === "unorganized") prev.rows.push(r);
        else entries.push({ kind: "unorganized", key: `unorganized:${day}:${r.key}`, rows: [r] });
        continue;
      }
      entries.push({ kind: "row", row: r });
      if (!r.project) continue;
      const group = groups.get(r.project) || [];
      group.push(r);
      groups.set(r.project, group);
    }
    const row = (r: EventRow) => {
      const selectable = !!r.selectId;
      const isPicked = !!(selectable && r.selectId && picked.has(r.selectId));
      const rowClass = [
        "event",
        day === selected ? "chosenEvent" : "",
        multiSelect && isPicked ? "selectedEvent" : "",
        multiSelect && !selectable ? "nonSelectable" : "",
      ]
        .filter(Boolean)
        .join(" ");
      return (
        <div
          className={rowClass}
          key={r.key}
          data-event-id={r.key}
          data-multi-select={selectable ? "true" : undefined}
          onContextMenu={selectable ? (e) => e.preventDefault() : undefined}
          onPointerDown={
            selectable
              ? (e) => {
                  if (!e.isPrimary || (e.pointerType === "mouse" && e.button !== 0)) return;
                  if (multiSelect || batchBusy) return;
                  clearHold();
                  holdOrigin.current = { x: e.clientX, y: e.clientY };
                  const targetSelectId = r.selectId!;
                  const targetKey = r.key;
                  holdTimer.current = window.setTimeout(() => {
                    holdTimer.current = 0;
                    holdOrigin.current = null;
                    longPressFired.current = true;
                    suppressClickKey.current = targetKey;
                    suppressUntil.current = Date.now() + 2000;
                    setMultiSelect(true);
                    setPicked(new Set([targetSelectId]));
                    setBatchStatus("");
                    navigator.vibrate?.(15);
                  }, 450);
                }
              : undefined
          }
          onPointerMove={
            selectable
              ? (e) => {
                  if (!holdOrigin.current) return;
                  if (Math.hypot(holdOrigin.current.x - e.clientX, holdOrigin.current.y - e.clientY) > 14) {
                    clearHold();
                  }
                }
              : undefined
          }
          onPointerUp={
            selectable
              ? () => {
                  clearHold();
                  if (longPressFired.current) {
                    longPressFired.current = false;
                    suppressUntil.current = Date.now() + 400;
                  }
                }
              : undefined
          }
          onPointerCancel={selectable ? clearHold : undefined}
          onPointerLeave={
            selectable
              ? (e) => {
                  if (e.pointerType === "mouse") clearHold();
                }
              : undefined
          }
        >
          {axis && <time>{localClockTime(r.when)}</time>}
          <button
            className="line"
            aria-pressed={multiSelect && selectable ? isPicked : undefined}
            onClick={() => {
              if (suppressClickKey.current === r.key && Date.now() <= suppressUntil.current) {
                suppressClickKey.current = null;
                return;
              }
              suppressClickKey.current = null;
              if (multiSelect) {
                if (selectable && r.selectId) togglePick(r.selectId);
                return;
              }
              r.open();
            }}
          >
            {multiSelect && selectable && (
              <span className={"selectMark" + (isPicked ? " checked" : "")} aria-hidden="true">
                {isPicked ? "✓" : ""}
              </span>
            )}
            {r.recording || r.source === ui("录音", "Recording") ? <Icon name="mic" /> : <Logo name={r.source} />}
            <div>
              <span className="eventTitle">
                {r.title}
                {r.scene && <span className="scene-tag">{r.scene}</span>}
                <PersonTags people={r.people?.filter((p) => p !== r.title)} />
              </span>
              <small>
                {r.recording ? (
                  <>
                    {r.text.slice(0, 220)}
                    {r.source ? ` · ${r.source}` : ""}
                  </>
                ) : (
                  <>
                    {r.source} · {r.text.slice(0, 220)}
                  </>
                )}
              </small>
            </div>
            {!multiSelect && <Icon name="chevron-right" />}
          </button>
          {!multiSelect && (
            <button className="hideItem" onClick={() => hide(r.key, r.hiddenTitle || r.title)}>
              {ui("隐藏", "Hide")}
            </button>
          )}
          {!multiSelect && r.project && (
            <button className="hideItem" onClick={() => hide("project:" + r.project, r.project!)}>
              {ui("隐藏项目", "Hide project")}
            </button>
          )}
        </div>
      );
    };
    return entries.map((entry) => {
      if (entry.kind === "unorganized") {
        const run = entry.rows;
        const isExpanded = expandedUnorganized.has(entry.key);
        const firstTime = localClockTime(run[0].when);
        const lastRow = run[run.length - 1];
        const lastTime = localClockTime(lastRow.ended || lastRow.when);
        const hasRange = !!(firstTime && lastTime && firstTime !== lastTime);
        const range = hasRange ? `${firstTime}–${lastTime}` : firstTime;
        const preview = lastRow.text.slice(0, 80);
        const isTruncated = !!hasMore && entry.key === earliestUnorganizedKey;
        const countLabel =
          isTruncated && livePending != null && livePending > totalLoadedUnorganized
            ? totalLoadedUnorganized === run.length
              ? ui(`未整理语音（${livePending} 段）`, `Pending voice (${livePending})`)
              : ui(
                  `未整理语音（${run.length}+ 段，待整理共 ${livePending} 段）`,
                  `Pending voice (${run.length}+, ${livePending} total)`,
                )
            : isTruncated
              ? ui(`未整理语音（${run.length}+ 段）`, `Pending voice (${run.length}+)`)
              : ui(`未整理语音（${run.length} 段）`, `Pending voice (${run.length})`);
        const selfLabel = ui("我", "Me");
        const runPeople: string[] = [];
        for (const item of run) {
          for (const p of item.people ?? []) {
            if (!runPeople.includes(p)) runPeople.push(p);
          }
        }
        const selfIdx = runPeople.indexOf(selfLabel);
        if (selfIdx > 0) {
          runPeople.splice(selfIdx, 1);
          runPeople.unshift(selfLabel);
        }
        return (
          <div className={"unorganizedBlock" + (isExpanded ? " expanded" : "")} key={entry.key}>
            <div className="event unorganizedSummary">
              {axis && (
                <time className="unorganizedTime">
                  <span>{firstTime}</span>
                  {hasRange && <span className="timeEnd">{lastTime}</span>}
                </time>
              )}
              <button
                type="button"
                className="line unorganizedToggle"
                aria-expanded={isExpanded}
                onClick={() => toggleUnorganized(entry.key)}
              >
                <Icon name="history" size={16} />
                <div>
                  <span className="eventTitle">
                    {countLabel}
                    <PersonTags people={runPeople} selfLabel={selfLabel} />
                  </span>
                  <small>{[range, preview].filter(Boolean).join(" · ")}</small>
                </div>
                <span className="unorganizedChevron" aria-hidden="true">
                  <Icon name={isExpanded ? "chevron-down" : "chevron-right"} size={16} />
                </span>
              </button>
              {s.canListTokens && !multiSelect && (
                <button
                  type="button"
                  className="organizeNowBtn"
                  disabled={organizingNow || batchBusy}
                  onClick={() => void runOrganizeNow()}
                >
                  <Icon name="sparkles" size={13} />
                  {organizingNow ? ui("整理中…", "Organizing…") : ui("立即整理", "Organize")}
                </button>
              )}
            </div>
            {isExpanded && <div className="unorganizedItems">{run.map(row)}</div>}
          </div>
        );
      }
      const r = entry.row;
      const group = r.project ? groups.get(r.project) : undefined;
      if (!group || group.length === 1) return row(r);
      if (group.at(-1) !== r) return null;
      return (
        <Fragment key={r.key}>
          <details className="history">
            <summary>{ui("当日共", "Day total: ")} {group.length} {ui("次 · 查看较早记录", " events · View earlier")}</summary>
            {group.slice(0, -1).map(row)}
          </details>
          {row(r)}
        </Fragment>
      );
    });
  }
  const picker = (
    <AgendaCalendar
      month={calendar || month}
      selected={selected}
      counts={counts}
      choose={(date) => {
        if (!date) {
          userPickedMonth.current = false;
          setMonthFilter(false);
          choose("");
          browse("");
          return;
        }
        userPickedMonth.current = true;
        setMonthFilter(true);
        change(date.slice(0, 7) || calendar || month);
        choose(date);
        browse("");
      }}
      change={voice || s.mobile ? browse : (m) => {
        userPickedMonth.current = true;
        setMonthFilter(true);
        change(m);
        choose("");
      }}
    />
  );
  return (
    <>
      <div className="flex toolbar">
        <div className="filters">
          {Array.from(options, ([key, label]) => (
            <button key={key} className={filter === key ? "active" : ""} onClick={() => setFilter(key)}>
              {label}
            </button>
          ))}
        </div>
        {!voice && s.mobile && (
          <button className="calToggle" aria-haspopup="dialog" onClick={() => browse(month)}>
            <Icon name="calendar-days" />
            {monthFilter
              ? `${month.slice(0, 4)} ${ui("年", "/")} ${Number(month.slice(5))} ${ui("月", "")}`
              : ui("全部日期", "All dates")}
            <Icon name="chevron-down" />
          </button>
        )}
        {voice && (
          <button className="square" aria-label={ui("选择日期", "Choose date")} aria-haspopup="dialog" onClick={() => browse(month)}>
            <Icon name="calendar-days" />
          </button>
        )}
        {s.canListTokens && !multiSelect && visibleSelectableIds.length > 0 && (
          <button
            type="button"
            className="axis"
            onClick={() => {
              setMultiSelect(true);
              setPicked(new Set());
              setBatchStatus("");
            }}
          >
            {ui("多选", "Select")}
          </button>
        )}
        <button className="axis" onClick={() => toggle(!axis)}>
          <Icon name="history" />
          {axis ? ui("隐藏", "Hide") : ui("显示", "Show")}{ui("时间轴", "Timeline")}
        </button>
      </div>
      {multiSelect && (
        <div className="voiceBatchBar" role="region" aria-label={ui("批量操作", "Batch actions")}>
          <span className="voiceBatchCount">
            {ui(`已选 ${selectedList.length} 项`, `${selectedList.length} selected`)}
          </span>
          <button
            type="button"
            disabled={batchBusy || !visibleSelectableIds.length}
            onClick={() => {
              setPicked(allSelected ? new Set() : new Set(visibleSelectableIds));
            }}
          >
            {allSelected ? ui("取消全选", "Clear all") : ui("全选", "Select all")}
          </button>
          {s.canListTokens && selectedRows.some((r) => !r.chatDelete) && (
            <button
              type="button"
              disabled={batchBusy || !selectedList.length}
              onClick={() => void runBatchReorganize()}
            >
              {ui("重新智能整理", "Re-organize")}
            </button>
          )}
          <button
            type="button"
            disabled={batchBusy || !selectedRows.length}
            onClick={() => {
              for (const row of selectedRows) {
                hide(row.key, row.hiddenTitle || row.title);
              }
              setMultiSelect(false);
              setPicked(new Set());
              setBatchStatus(
                ui(`已隐藏 ${selectedRows.length} 项`, `Hidden ${selectedRows.length} items`),
              );
            }}
          >
            {ui("隐藏", "Hide")}
          </button>
          {s.canListTokens && (
            <button
              type="button"
              className="danger"
              disabled={batchBusy || !selectedList.length}
              onClick={() => void runBatchDelete()}
            >
              {ui("删除", "Delete")}
            </button>
          )}
          <button type="button" disabled={batchBusy} onClick={exitMultiSelect}>
            {ui("取消", "Cancel")}
          </button>
        </div>
      )}
      {batchStatus && <output className="voiceBatchStatus">{batchStatus}</output>}
      <div className={voice || s.mobile ? "split journal taskJournal" : "split journal"}>
        <section className="box agenda" ref={agenda}>
          {more}
          {days.sort().map((day) => (
            <Fragment key={day}>
              <h3 data-date={day} className={selected === day ? "focusedDay" : ""}>
                {fullDayHeading(day).short}　{fullDayHeading(day).full}
              </h3>
              {!counts.has(day) && <p className="empty">{ui("这一天没有记录。", "No records on this day.")}</p>}
              {renderDay(day)}
            </Fragment>
          ))}
          {!days.length && <p className="empty">{s.mobile ? (filter ? ui("暂无匹配记录", "No matching records") : ui("所选月份暂无记录", "No records for this month")) : ui("这个日期或筛选条件下暂无记录。", "No records for this date or filter.")}</p>}
        </section>
        {!voice && !s.mobile && picker}
      </div>
      {calendar && (
        <Modal title={ui("选择日期", "Choose date")} close={() => browse("")}>
          {picker}
        </Modal>
      )}
    </>
  );
}
