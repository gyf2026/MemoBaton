import { ui } from "../../shared/src/ui.ts";
import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  ApiError,
  mergeKnownPeople,
  type PendingVoiceprint,
  type PersonNote,
  type TokenRecord,
  type VoiceprintProfile,
} from "@memobaton/shared";
import { Modal } from "./Modal";
import { PersonNameInput } from "./PersonNameInput";
import { Icon } from "./Visual";
import { formatLocalTime, fullLocalTime, sourceLabel } from "./domain";
import { useAction, useRead, useSourceLabels } from "./hooks";
import type { Session } from "./session";
import "./people.css";
import { VoiceHistory, selfLabel } from "./VoiceHistory";

type QueueProps = { s: Session; count?: number; refresh: () => void };

export function PendingVoiceprints({ s, count, refresh }: QueueProps) {
  const [open, setOpen] = useState(false);
  return (
    <>
      <button className="pending-entry" onClick={() => setOpen(true)}>
        <Icon name="audio-lines" />
        {ui("待确认声纹", "Pending voiceprints")}
        {count != null && <small>{count} {ui("条", " items")}</small>}
        <Icon name="chevron-right" />
      </button>
      {open &&
        createPortal(
          <PendingList
            s={s}
            close={() => {
              setOpen(false);
              refresh();
            }}
          />,
          document.body,
        )}
    </>
  );
}

export function voiceprintSource(
  item: { source?: string | null; device_kind?: string | null },
  tokens: TokenRecord[] = [],
) {
  const source = item.source?.trim();
  const raw = item.device_kind?.trim();
  const kind =
    raw === "desktop-recorder"
      ? ui("桌面客户端", "Desktop client")
      : raw === "mobile"
        ? ui("移动客户端", "Mobile client")
        : raw === "recorder"
          ? ui("录音设备", "Recorder")
          : raw;
  const label = sourceLabel(source, tokens);
  return kind && raw !== source && kind !== label ? [kind, label].filter(Boolean).join(" · ") : label;
}

function Source({ item, tokens }: { item: PendingVoiceprint; tokens?: TokenRecord[] }) {
  const details = item.source
    ? [voiceprintSource(item, tokens), item.duration_ms != null && (item.duration_ms / 1000).toFixed(1) + ui(" 秒", " s")]
    : [
        item.segment_id != null && ui("片段 #", "Clip #") + item.segment_id,
        item.candidate_label && ui("可能是 ", "Possibly ") + item.candidate_label,
        item.confidence != null && ui("置信度 ", "Confidence ") + Math.round(item.confidence * 100) + "%",
      ];
  return (
    <div className="pending-source">
      <strong>{item.source ? ui("设备录制的声纹", "Device voiceprint") : ui("转写中的说话人", "Transcript speaker")}</strong>
      <small title={fullLocalTime(item.created_at)}>
        {[...details, formatLocalTime(item.created_at)].filter(Boolean).join(" · ")}
      </small>
    </div>
  );
}

export function Sample({
  s,
  id,
  kind,
  playable,
}: {
  s: Session;
  id: string;
  kind: "pending" | "profile";
  playable?: (ok: boolean) => void;
}) {
  const audio = useRef<HTMLAudioElement>(null);
  const [invalid, setInvalid] = useState(false);
  const sample = useRead(
    (signal) =>
      kind === "pending"
        ? s.client.fetchPendingVoiceprintAudio(id, signal)
        : s.client.fetchVoiceprintProfileAudio(id, signal),
    kind + ":" + id,
  );
  useEffect(() => {
    const node = audio.current;
    if (!node || !sample.data) return;
    const url = URL.createObjectURL(sample.data);
    node.src = url;
    return () => {
      node.pause();
      node.removeAttribute("src");
      node.load();
      URL.revokeObjectURL(url);
    };
  }, [sample.data]);
  return (
    <>
      <audio
        aria-label={ui("试听声纹", "Preview voiceprint")}
        ref={audio}
        controls
        hidden={!sample.data}
        onError={() => {
          setInvalid(true);
          playable?.(false);
        }}
        onLoadedMetadata={() => playable?.(true)}
      />
      {sample.error || invalid ? (
        <p role="alert">
          {sample.error || ui("无法播放声音片段。", "Cannot play clip.")}
          <button
            type="button"
            className="link"
            onClick={() => {
              setInvalid(false);
              sample.reload();
            }}
          >
            {ui("重新读取", "Reload")}
          </button>
        </p>
      ) : (
        !sample.data && <p role="status">{ui("正在读取声音片段…", "Loading clip…")}</p>
      )}
    </>
  );
}

type Selection = { item: PendingVoiceprint; remove: boolean };
export function PendingList({ s, close, receipt, resolved, segmentId, children }: {
  children?: React.ReactNode;
  segmentId?: number;
  s: Session; close: () => void; receipt?: string; resolved?: () => void;
}) {
  // A recorder receipt must never fall back to the queue, even after another owner resolves it.
  const bound = receipt !== undefined;
  const list = useRead(async (signal) => {
    const { items } = await s.client.listPendingVoiceprints(bound ? { include_resolved: true, sample_id: receipt } : {}, signal);
    if (!bound) return items.filter((p) => p.status === "pending" && (segmentId == null || p.segment_id === segmentId));
    const matches = items.filter((p) => p.id === receipt);
    return matches.length === 1 && matches[0].source && matches[0].segment_id == null ? matches : [];
  }, receipt ?? String(segmentId));
  const status = useRead<{ available?: boolean; profiles?: Pick<VoiceprintProfile, "id" | "label">[] }>(
    (signal) => bound && !s.canListTokens ? s.client.getSampleProfiles(signal) : s.client.getVoiceprintStatus(signal),
  );
  const peopleNotes = useRead<PersonNote[]>(
    async (signal) => {
      if (!s.canListTokens) return [];
      try {
        return (await s.client.listPeople(signal)).items;
      } catch {
        return [];
      }
    },
    String(s.viewId),
  );
  const knownPeople = useMemo(
    () => mergeKnownPeople(peopleNotes.data ?? [], status.data?.profiles ?? []),
    [peopleNotes.data, status.data],
  );
  const tokens = useSourceLabels(s);
  const action = useAction();
  const [history, offer] = useState(false);
  const [selected, select] = useState<Selection>();
  const [message, notify] = useState("");
  const [person, setPerson] = useState("");
  const [speaker, setSpeaker] = useState("");
  const [playable, setPlayable] = useState(false);
  const [attempted, setAttempted] = useState(false);
  const [replace, setReplace] = useState<Pick<VoiceprintProfile, "id" | "label">>();
  const submitted = bound ? list.data?.[0] : undefined;
  const item = bound ? (submitted?.status === "pending" ? submitted : undefined) : selected?.item;
  useEffect(() => {
    if (submitted?.status === "confirmed" || submitted?.status === "rejected") resolved?.();
  }, [submitted]);
  const device = !!item?.source;
  const remove = selected?.remove;
  const ready = !device || !!status.data?.available;
  const label = person ? status.data?.profiles?.find(p => p.id === person)?.label ?? "" : speaker.trim();
  const existing = status.data?.profiles?.find((p) => p.label === label);
  function choose(next?: Selection) {
    select(next);
    setPerson("");
    setPlayable(false);
    setAttempted(false);
    setSpeaker(next?.item.candidate_label || "");
    setReplace(undefined);
    notify("");
  }
  function refresh() {
    choose();
    status.reload();
    list.reload();
  }
  function submit(mode?: "append" | "replace") {
    if (!item || action.busy || (!remove && (!ready || !label))) return;
    if (bound && existing && !person) return;
    if (device && !remove && (!playable || (replace && !mode))) return;
    setAttempted(true);
    void action.run(async () => {
      if (!bound && device && !remove && existing && replace?.id !== existing.id) {
        setReplace(existing);
        return;
      }
      try {
        const result = await s.client.resolvePendingVoiceprint(
          item.id,
          remove
            ? { action: "reject" }
            : bound && existing
              ? { action: "append", speaker_label: label, append_profile_id: existing.id }
              : mode === "append" && replace
                ? { action: "append", speaker_label: label, append_profile_id: replace.id }
                : { action: "confirm", speaker_label: label, replace_profile_id: replace?.id },
        );
        if (result.id !== item.id || result.status !== (remove ? "rejected" : "confirmed")) return ui("处理状态未确认，请刷新后核对。", "Status unknown. Refresh to verify.");
        if (result.duplicate_clip) {
          refresh();
          notify(ui("该档案已收录此片段，未重复追加。本次确认已完成。", "Clip already in this profile. Review complete without adding a duplicate."));
          return;
        }
        if (device && !remove && s.canListTokens) offer(true);
        refresh();
        if (segmentId != null) resolved?.();
        if (bound) return; // Show only the hub’s readback, including an externally resolved name.
        notify(
          remove
            ? device
              ? ui("已删除待确认声纹", "Pending voiceprint deleted")
              : ui("已忽略说话人建议", "Speaker suggestion dismissed")
            : device
              ? ui("已保存声纹", "Voiceprint saved")
              : ui("已确认说话人", "Speaker confirmed"),
        );
      } catch (error) {
        if (error instanceof ApiError) {
          if (error.status === 400 && error.code === "invalid_audio")
            return ui("样本声音不符合要求，请靠近麦克风重录。", "Invalid audio. Move closer to the microphone and record again.");
          if (error.status === 424 || error.code === "missing_dependency")
            return ui("声纹模型尚未就绪。声音片段仍在待确认列表中，请准备模型后刷新重试。", "Voiceprint model not ready. The clip is still pending. Prepare the model and refresh.");
          if (error.status === 409 || error.status === 404) return ui("记录已变化，请刷新后核对。", "Record changed. Refresh to review.");
        }
        throw error;
      }
    });
  }
  return (
    <Modal
      title={segmentId != null ? ui("标记声纹", "Review voiceprint") : bound ? ui("确认声纹", "Confirm voiceprint") : ui("待确认声纹", "Pending voiceprints")}
      close={() => {
        if (!action.busy) close();
      }}
    >
      <div className="pending-list">
        <div className="flex">
          {bound ? <strong>{s.label}</strong> : item ? (
            <button className="link" disabled={action.busy} onClick={() => choose()}>
              <Icon name="arrow-left" />
              {ui("返回列表", "Back to list")}
            </button>
          ) : (
            <small>{list.data && list.data.length + ui(" 条待确认", " pending")}</small>
          )}
          <button className="link" disabled={action.busy} onClick={refresh}>
            <Icon name="refresh-cw" />
            {ui("刷新", "Refresh")}
          </button>
        </div>
        {history && <VoiceHistory s={s} done={close} />}
        {!history && message && <p role="status">{message}</p>}
        {list.error && <p role="alert">{list.error}</p>}
        {status.error && <p role="alert">{ui("无法读取声纹状态。", "Cannot load voiceprint status.")}{status.error}</p>}
        {!list.data && !list.error && <p role="status">{ui("正在读取…", "Loading…")}</p>}
        {bound && !message && list.data && !item && (
          submitted?.status === "confirmed" && submitted.resolved_label
            ? <p role="status">{ui("已登记声纹 · ", "Voiceprint saved · ")}{submitted.resolved_label}</p>
            : <p role="alert">{ui("未找到本次待确认样本，请刷新核对。", "This sample is no longer pending. Refresh to check.")}</p>
        )}
        {!history && !bound && !item && list.data?.length === 0 && (children ?? <p className="empty">{segmentId == null ? ui("没有待确认的声纹。", "No pending voiceprints.") :
          ui("本段没有待确认的声纹。可在「校对转写」中确认说话人，登记新声纹需单独录制。", "No pending voiceprint for this segment. Edit the transcript to confirm a speaker or record a separate voice sample.")}</p>)}
        {!history && !bound && !item &&
          list.data?.map((p) => (
            <div className="line" key={p.id}>
              <Source item={p} tokens={tokens.data} />
              <button className="link" onClick={() => choose({ item: p, remove: false })}>
                {p.source ? ui("试听并确认", "Listen and confirm") : ui("核对说话人", "Review speaker")}
              </button>
              <button className="danger" onClick={() => choose({ item: p, remove: true })}>
                {p.source ? ui("删除", "Delete") : ui("忽略", "Dismiss")}
              </button>
            </div>
          ))}
        {item && (
          <>
            {(!bound || !s.mobile) && <Source item={item} tokens={tokens.data} />}
            {remove ? (
              <section className="personWarning">
                <strong>{device ? ui("删除这条待确认声纹？", "Delete pending voiceprint?") : ui("忽略这条说话人建议？", "Dismiss speaker suggestion?")}</strong>
                <p>{device ? ui("声音片段将一并删除，无法恢复。", "The clip will be permanently deleted.") : ui("原录音和转写将保留。", "Recording and transcript will be kept.")}</p>
                <div>
                  <button disabled={action.busy} onClick={() => choose()}>
                    {ui("取消", "Cancel")}
                  </button>
                  <button disabled={action.busy} className="danger solidDanger" onClick={() => submit()}>
                    {device ? ui("确认删除", "Confirm deletion") : ui("确认忽略", "Confirm dismissal")}
                  </button>
                </div>
              </section>
            ) : (
              <form
                onSubmit={(e) => {
                  e.preventDefault();
                  submit();
                }}
              >
                {device && <Sample kind="pending" s={s} id={item.id} playable={setPlayable} />}
                {bound && !!status.data?.profiles?.length && (
                  <label>
                    {ui("选择人物", "Choose person")}
                    <select disabled={action.busy} value={person} onChange={e => { setPerson(e.target.value); setSpeaker(""); setReplace(undefined); }}>
                      <option value="">{ui("新人物", "New person")}</option>
                      {status.data.profiles.map(p => <option key={p.id} value={p.id}>{p.label}</option>)}
                    </select>
                  </label>
                )}
                {!person && (
                  <PersonNameInput
                    label={device ? ui("声音属于谁", "Whose voice is this?") : ui("说话人姓名", "Speaker name")}
                    name="ownerName"
                    value={speaker}
                    knownPeople={knownPeople}
                    disabled={action.busy}
                    listId={bound ? undefined : "pending-names"}
                    showSelfButton={device}
                    selfLabel={selfLabel}
                    isSelfActive={speaker === selfLabel}
                    allowNewHint={s.canListTokens}
                    onSelfClick={() => {
                      if (bound) setPerson(status.data?.profiles?.find((p) => p.label === selfLabel)?.id ?? "");
                      setSpeaker(selfLabel);
                      setReplace(undefined);
                    }}
                    onChange={(nextValue, linked) => {
                      if (bound && linked?.voiceprintId) {
                        setPerson(linked.voiceprintId);
                        setSpeaker("");
                      } else {
                        setSpeaker(nextValue);
                      }
                      setReplace(undefined);
                    }}
                  />
                )}
                {bound && !person && existing && <p role="alert">{ui("已有同名声纹，请在上方选择已有档案后追加。", "Choose the existing profile above to add a sample.")}</p>}
                {!bound && <datalist id="pending-names">
                  {status.data?.profiles?.map((p) => (
                    <option key={p.id} value={p.label} />
                  ))}
                </datalist>}
                {device && (
                  <label className="inline">
                    <input key={JSON.stringify([person,speaker])} type="checkbox" name="approved" required disabled={action.busy} />
                    {ui("仅含此人声音，登记他人声纹已得到本人同意。", "Only this person is audible. I have consent to register another person’s voice.")}
                  </label>
                )}
                {device && <p>{ui("声音原片将随声纹保存，删除声纹时一并清除。", "Original audio is saved and deleted with the voiceprint.")}</p>}
                {device && status.data && !ready && (
                  <p role="status">{ui("声纹模型尚未就绪。声音片段将保留，请在声音设置中准备模型后刷新。", "Voiceprint model not ready. The clip is kept. Prepare the model in Voice settings and refresh.")}</p>
                )}
                {replace && (
                  <div className="personWarning" role="alert">
                    {ui("已有「", "Voiceprint exists for “")}{replace.label}{ui("」的声纹。追加会保留所有样本。替换会删除原主样本，无法恢复。", "”. Adding keeps all samples. Replacing permanently deletes the primary sample.")}
                    <div>
                      <button
                        className="danger solidDanger"
                        type="button"
                        disabled={action.busy || !playable}
                        onClick={(e) => {
                          if (e.currentTarget.form?.reportValidity()) submit("replace");
                        }}
                      >
                        {ui("确认替换", "Confirm replacement")}
                      </button>
                      <button
                        className="primary"
                        type="button"
                        disabled={action.busy || !playable}
                        onClick={(e) => {
                          if (e.currentTarget.form?.reportValidity()) submit("append");
                        }}
                      >
                        {ui("追加样本", "Add sample")}
                      </button>
                    </div>
                  </div>
                )}
                <footer>
                  <button type="button" disabled={action.busy} onClick={bound ? close : () => choose()}>
                    {bound ? ui("稍后确认", "Review later") : ui("取消", "Cancel")}
                  </button>
                  {!replace && (
                    <button
                      className="primary"
                      disabled={action.busy || !ready || !label || (bound && !!existing && !person) || (device && !playable)}
                    >
                      {action.busy ? ui("处理中…", "Processing…") : bound && person ? ui("追加样本", "Add sample") : device ? ui("保存声纹", "Save voiceprint") : ui("确认说话人", "Confirm speaker")}
                    </button>
                  )}
                </footer>
              </form>
            )}
            {attempted && action.message && <p role="alert">{action.message}</p>}
          </>
        )}
      </div>
    </Modal>
  );
}
