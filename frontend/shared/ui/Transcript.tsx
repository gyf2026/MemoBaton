import { ui } from "../../shared/src/ui.ts";
import { useMemo, useRef, useState } from "react";
import { RecordingControls } from "./Journal";
import {
  recordingOffset,
  ApiError,
  mergeKnownPeople,
  type KnownPerson,
  type MemoryItem,
  type RecordingSegment,
} from "@memobaton/shared";
import { sourceLabel, speakerDisplay, parseSegmentNumericId } from "./domain";
import { useAction, useRead, useSourceLabels } from "./hooks";
import type { Session } from "./session";
import { voiceRuns } from "./voiceRuns";
import { Modal } from "./Modal";
import { PersonNameInput } from "./PersonNameInput";
import { SegmentSample } from "./SegmentSample";
import { PendingList } from "./PendingVoiceprints";
import { RecognitionRetry } from "./RecognitionRetry";
import { RevisionText, type RevisionMode } from "./RevisionText";

type Props = { s: Session; focus: MemoryItem; hidden: ReadonlySet<string>; saved: () => void };

function isManuallyEdited(seg: {
  text?: string;
  original_text?: string;
  text_corrected?: boolean;
}): boolean {
  return Boolean(seg.text_corrected || (seg.original_text && seg.original_text !== seg.text));
}

function effectiveText(seg: {
  text: string;
  revised_text?: string | null;
  original_text?: string;
  text_corrected?: boolean;
}): string {
  if (isManuallyEdited(seg)) return seg.text;
  return seg.revised_text ?? seg.text;
}

export function Utterance({
  s,
  focus,
  saved,
  row,
  editing,
  conflict,
  playback,
  origin,
  reviewing,
  quick,
  viewMode,
}: {
  reviewing?: boolean;
  quick?: RecordingSegment;
  origin?: string | null;
  row?: RecordingSegment;
  playback?: { active: boolean; toggle: () => void };
  editing?: (active: boolean) => void;
  conflict?: () => void;
  viewMode?: RevisionMode;
} & Omit<Props, "hidden">) {
  const id = row?.id ?? parseSegmentNumericId(focus.id);
  const [latest, update] = useState<RecordingSegment>();
  const [stale, invalidate] = useState(false);
  const original = latest ?? row ?? focus;
  const text = original.text;
  const revisedText =
    !isManuallyEdited(original) && "revised_text" in original
      ? original.revised_text ?? undefined
      : undefined;
  const editSeed = revisedText ?? text;
  const speaker = speakerDisplay(original);
  const historyClose = useRef<(() => void) | null>(null);
  function closeSample() {
    if (historyClose.current) return historyClose.current();
    add(false);
    mark(false);
  }
  const [adding, add] = useState(false);
  const [marking, mark] = useState(false);
  const [name, rename] = useState<string>();
  const [draft, edit] = useState<string>();
  const action = useAction();
  const knownPeopleRead = useRead<KnownPerson[]>(
    async (signal) => {
      if (draft == null || !s.canListTokens) return [];
      const [notesRes, vpRes] = await Promise.all([
        s.client.listPeople(signal).catch(() => ({ items: [] })),
        s.client.getVoiceprintStatus(signal).catch(() => ({ profiles: [] })),
      ]);
      return mergeKnownPeople(notesRes.items, vpRes.profiles ?? []);
    },
    `${s.viewId}:${draft != null ? "open" : "closed"}`,
  );
  const knownPeople = useMemo(() => knownPeopleRead.data ?? [], [knownPeopleRead.data]);
  function refreshDraft() {
    void action.run(async () => {
      const audio = original.audio_id;
      if (audio != null) {
        let offset = 0;
        for (;;) {
          const page = await s.client.getRecordingSegments(audio, { offset, limit: 100 });
          const current = page.items.find((segment) => segment.id === id);
          if (current) {
            update(current);
            invalidate(false);
            return;
          }
          if (!page.has_more || !page.next_offset || page.next_offset <= offset) break;
          offset = page.next_offset;
        }
      }
      return ui("原片段已不可用。请复制草稿后重新查看转写。", "Segment unavailable. Copy your draft and reopen the transcript.");
    });
  }
  const selected = id === parseSegmentNumericId(focus.id);
  const originalText =
    latest?.original_text ?? row?.original_text ?? (selected ? focus.original_text : undefined);
  const time = new Date(row?.started_at ?? focus.time);
  return (
    <article className="utter" aria-current={selected}>
      <div>
        <b>{speaker.name}</b>
        {quick && !latest && origin && s.canListTokens && s.canPlaySpeech && <>
          <button type="button" className="voice-add" aria-label={ui("快速添加声纹", "Add voiceprint")}
            disabled={reviewing} onClick={() => add(true)}>＋</button>
          {adding && <Modal title={ui("添加声纹", "Add voiceprint")} close={closeSample}>
            <SegmentSample historyClose={historyClose} key={[quick.audio_id,quick.started_at,quick.ended_at,s.viewId].join("/")}
              s={s} row={quick} origin={origin} saved={() => { add(false); saved(); }} />
          </Modal>}
        </>}
        {original.speaker_confirmed && <small>{speaker.state}</small>}
        <small>
          {Number.isFinite(time.valueOf()) && time.toLocaleTimeString(ui("zh-CN", "en"), { hour12: false })}
        </small>
      </div>
      <div className="segmentActions">
        {playback && (
          <button className="link" aria-expanded={playback.active} onClick={playback.toggle}>
            {playback.active ? ui("收起回听", "Hide playback") : ui("回听本段", "Play segment")}
          </button>
        )}
        {s.canCorrectSpeech && id != null && draft == null && (
          <button
            className="link"
            onClick={() => {
              rename(undefined);
              editing?.(true);
              edit(editSeed);
            }}
          >
            {ui("校对转写", "Edit transcript")}
          </button>
        )}
        {row && s.canListTokens && (
          <button className="link" disabled={reviewing} onClick={() => mark(true)}>
            {ui("标记声纹", "Review voiceprint")}
          </button>
        )}
      </div>
      {marking && row && (
        <PendingList s={s} close={closeSample} segmentId={row.id} resolved={() => {
          window.dispatchEvent(new CustomEvent("memobaton:voice-review", { detail: s.viewId }));
          saved();
        }}>
          {origin && row.has_audio && s.canPlaySpeech ?
            <SegmentSample historyClose={historyClose} s={s} row={row} origin={origin} saved={() => { mark(false); saved(); }} /> : null}
        </PendingList>
      )}
      {draft == null ? (
        revisedText ? (
          <RevisionText
            raw={text}
            revised={revisedText}
            mode={viewMode ?? "revision"}
            className="memoryBody"
          />
        ) : (
          <p className="memoryBody">{text}</p>
        )
      ) : (
        <form
          data-unsaved={draft !== editSeed || !!name}
          onSubmit={(e) => {
            e.preventDefault();
            if (stale || id == null || !draft.trim()) return;
            void action.run(async () => {
              await s.client
                .editSegment(id, {
                  text: draft.trim(),
                  speaker_label: name?.trim() || undefined,
                  expected: {
                    text,
                    speaker_label: original.speaker_label,
                    speaker_confirmed: !!original.speaker_confirmed,
                  },
                  reason: name?.trim() ? ui("手动校对发言归属", "Correct speaker") : ui("手动校对转写", "Correct transcript"),
                })
                .catch((error) => {
                  if (error instanceof ApiError && [404, 409].includes(error.status)) {
                    invalidate(true);
                    conflict?.();
                  }
                  throw error;
                });
              editing?.(false);
              saved();
            });
          }}
        >
          {stale && (
            <p role="alert">
              {ui("转写已过期，草稿已保留。", "Transcript outdated. Draft saved.")}
              <button type="button" disabled={action.busy} onClick={refreshDraft}>
                {ui("刷新本段", "Refresh segment")}
              </button>
            </p>
          )}
          {latest && !stale && <p role="status">{ui("最新转写「", "Latest transcript “")}{text}{ui("」。请核对说话人和草稿后再保存。", "”. Check speaker and draft before saving.")}</p>}
          <small>{ui("保存会使旧的整理建议失效。已确认的待办需另行核对。", "Saving invalidates old suggestions. Review confirmed tasks separately.")}</small>
          <PersonNameInput
            label={ui("确认本段说话人", "Confirm speaker")}
            name="speakerName"
            required={false}
            allowNewHint={false}
            value={name ?? ""}
            knownPeople={knownPeople}
            onChange={(nextValue) => rename(nextValue)}
            placeholder={ui("留空保留当前归属，本人填「我」", "Leave blank to keep speaker. Enter “我” for yourself.")}
          />
          <textarea autoFocus aria-label={ui("校对转写", "Edit transcript")} value={draft} onChange={(e) => edit(e.target.value)} />
          <button className="primary" disabled={stale || action.busy || !draft.trim()}>
            {ui("保存", "Save")}
          </button>
          <button
            type="button"
            disabled={action.busy}
            onClick={() => {
              editing?.(false);
              edit(undefined);
            }}
          >
            {ui("取消", "Cancel")}
          </button>
          <output>{action.message}</output>
        </form>
      )}
      {originalText && originalText !== text && (
        <details>
          <summary>{ui("查看原文", "View original")}</summary>
          <p className="memoryBody">{originalText}</p>
        </details>
      )}
    </article>
  );
}

function recordingRange(start?: string | null, seconds?: number | null) {
  if (!start) return "";
  const from = new Date(start);
  if (!Number.isFinite(from.valueOf())) return "";
  const date = (d: Date) => d.toLocaleDateString(ui("zh-CN", "en"));
  const clock = (d: Date) => d.toLocaleTimeString(ui("zh-CN", "en"), { hourCycle: "h23" });
  const label = date(from) + " " + clock(from);
  const end = new Date(from.valueOf() + (seconds ?? 0) * 1000);
  if (!seconds || seconds <= 0 || !Number.isFinite(end.valueOf())) return ui("开始 ", "Started ") + label;
  return label + " – " + (date(from) === date(end) ? "" : date(end) + " ") + clock(end);
}

export function Transcript(props: Props & { controls?: boolean }) {
  const { s, focus, hidden } = props;
  const audioId = focus.audio_id;
  const [prior, setPrior] = useState<{ items: RecordingSegment[]; offset: number }>({
    items: [],
    offset: 0,
  });
  const [drafts, track] = useState<Set<number>>(new Set());
  const [listening, listen] = useState<number>();
  const [notice, setNotice] = useState("");
  const [viewMode, setViewMode] = useState<RevisionMode>("revision");
  const page = useRead(
    async (signal) =>
      audioId == null
        ? null
        : s.client.getRecordingSegments(audioId, { offset: prior.offset, limit: 100 }, signal),
    `${audioId ?? ""}:${prior.offset}`,
  );
  const failures = useRead(async (signal) =>
    audioId == null || !s.canListTokens ? null : s.client.getTranscriptionFailures(signal),
  );
  const tokens = useSourceLabels(s);
  if (audioId == null) {
    const segId = parseSegmentNumericId(focus.id);
    const active = segId != null && listening === segId;
    const canPlayRemote = s.canPlaySpeech && Boolean(focus.has_audio) && segId != null;
    return (
      <>
        {active && canPlayRemote && (
          <RecordingControls s={s} hasAudio playbackOnly={{ inline: true, segmentId: segId }} />
        )}
        <Utterance
          {...props}
          playback={
            canPlayRemote
              ? {
                  active,
                  toggle: () => listen(active ? undefined : segId),
                }
              : undefined
          }
        />
      </>
    );
  }
  const failure = failures.data?.items.find((item) => item.audio_id === audioId);
  const items = [
    ...new Map([...prior.items, ...(page.data?.items ?? [])].map((row) => [row.id, row])).values(),
  ];
  const runs = voiceRuns(items, hidden, audioId, page.data?.audio_started_at, page.data?.has_more);
  const visible = items.filter(
    (row) => !hidden.has("clip:s:" + row.id) && !row.skipped && effectiveText(row).trim().length > 0,
  );
  const hasRevisions = visible.some(
    (row) => !isManuallyEdited(row) && !!row.revised_text?.trim(),
  );
  const current = visible.find((row) => row.id === listening && row.has_audio);
  const cue = current && recordingOffset(current.started_at, page.data?.audio_started_at);
  function refresh() {
    setPrior({ items: [], offset: 0 });
    page.reload();
    failures.reload();
  }
  return (
    <>
      <small className="recordingRange">{recordingRange(page.data?.audio_started_at, page.data?.audio_duration_s)} <span>{sourceLabel(focus.source, tokens.data)}</span></small>
      <section className="speech-transcript">
        {focus.needs_refresh && <p role="status">{ui("转写已修改，相关整理结果待更新。请以校对后的原文为准。", "Transcript changed. Results pending. Refer to the corrected text.")}</p>}
        <div className="transcript-toolbar">
          <button
            className="link"
            disabled={drafts.size > 0}
            onClick={() => {
              setNotice("");
              refresh();
            }}
          >
            {ui("刷新转写", "Refresh transcript")}
          </button>
          {hasRevisions && (
            <div className="transcript-modes" role="group" aria-label={ui("转写视图", "Transcript view")}>
              {(
                [
                  ["revision", ui("修订", "Tracked")],
                  ["clean", ui("纯净", "Clean")],
                  ["raw", ui("原文", "Original")],
                ] as const
              ).map(([mode, label]) => (
                <button
                  key={mode}
                  type="button"
                  aria-pressed={viewMode === mode}
                  onClick={() => setViewMode(mode)}
                >
                  {label}
                </button>
              ))}
            </div>
          )}
        </div>
        {failure && !drafts.size && (
          <div className="recognition-state">
            <strong>{failure.stage === "speaker" ? ui("说话人区分失败", "Speaker detection failed") : ui("转写失败", "Transcription failed")}</strong>
            <small>{ui("重试在当前记忆中心本地执行，不会外发。人工修订后不能重试。", "Retry runs locally on the hub. Unavailable after manual edits.")}</small>
            <RecognitionRetry
              s={s}
              id={audioId}
              changed={() => {
                setNotice(ui("已加入本地识别队列，稍后刷新查看结果。", "Queued locally. Refresh later for results."));
                refresh();
              }}
            />
          </div>
        )}
        {notice && <p role="status">{notice}</p>}
        {page.error ? (
          <p role="alert">{page.error}</p>
        ) : (
          <>
            {cue != null && current && s.canPlaySpeech && (
              <RecordingControls s={s} audioId={audioId} hasAudio playbackOnly={{ start: cue, inline: true, segmentId: current.id }} />
            )}
            {visible.map((row) => {
              const start = recordingOffset(row.started_at, page.data?.audio_started_at);
              const active = listening === row.id;
              return (
                <Utterance
                  key={row.id}
                  {...props}
                  row={row}
                  quick={runs.get(row.id)}
                  origin={page.data?.audio_started_at}
                  reviewing={drafts.size > 0}
                  viewMode={viewMode}
                  editing={(open) =>
                    track((ids) => {
                      const next = new Set(ids);
                      if (open) next.add(row.id);
                      else next.delete(row.id);
                      return next;
                    })
                  }
                  playback={
                    s.canPlaySpeech && row.has_audio && start != null
                      ? {
                          active,
                          toggle: () => listen(active ? undefined : row.id),
                        }
                      : undefined
                  }
                />
              );
            })}
            {!page.data ? <p>{ui("读取中…", "Loading…")}</p> : !visible.length && <p>{ui("暂无可见片段。", "No visible segments.")}</p>}
            {page.data?.has_more && (
              <button
                className="link"
                onClick={() => setPrior({ items, offset: page.data?.next_offset ?? prior.offset + 100 })}
              >
                {ui("加载更多片段", "Load more segments")}
              </button>
            )}
          </>
        )}
      </section>
      {props.controls && s.canPlaySpeech && visible.length > 0 && (
        <div className="legacy">
          <RecordingControls s={s} audioId={audioId} hasAudio={visible.some(row => row.has_audio)}
            onDeleted={props.saved} onRetranscribed={props.saved} />
        </div>
      )}
    </>
  );
}
