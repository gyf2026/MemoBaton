import { useEffect, useMemo, useState } from "react";
import { ApiError, mergeKnownPeople, type PersonNote, type RecordingSegment } from "@memobaton/shared";
import { PersonNameInput } from "./PersonNameInput";
import { VoiceHistory, selfLabel } from "./VoiceHistory";
import { ui } from "../src/ui.ts";
import { arrayBufferToBase64 } from "./domain";
import { useAction, useRead } from "./hooks";
import type { Session } from "./session";

export function SegmentSample({
  s,
  row,
  origin,
  saved,
  historyClose,
}: {
  historyClose: React.RefObject<(() => void) | null>;
  s: Session;
  row: RecordingSegment;
  origin: string;
  saved: () => void;
}) {
  const sample = useRead(async (signal) => {
    const start = (Date.parse(row.started_at) - Date.parse(origin)) / 1000;
    const end = (Date.parse(row.ended_at) - Date.parse(origin)) / 1000;
    return s.client.recordingWindow(row.audio_id, signal, start, undefined, Math.min(start + 15, end));
  }, String(row.id));
  const action = useAction();
  const profiles = useRead(signal => s.client.getVoiceprintStatus(signal), String(s.viewId));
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
    () => mergeKnownPeople(peopleNotes.data ?? [], profiles.data?.profiles ?? []),
    [peopleNotes.data, profiles.data],
  );
  const [person, select] = useState("");
  const selected = profiles.data?.profiles?.find(p => p.id === person);
  const [history, offer] = useState(false);
  const [bound] = useState(() => ({
    instance: s.target.instanceId,
    principal: s.client.getCurrentPrincipalKey(),
    session: s.client.sessionSignal,
    controller: new AbortController(),
  }));
  useEffect(() => {
    bound.controller = new AbortController();
    return () => bound.controller.abort();
  }, [bound]);
  const [url, setUrl] = useState("");
  const [heard, listen] = useState(false);
  const [name, rename] = useState("");
  const [consent, agree] = useState(false);
  function changeTarget(id: string, label: string) {
    select(id);
    rename(label);
    agree(false);
    action.clear();
  }
  useEffect(() => {
    if (!sample.data) return;
    const src = URL.createObjectURL(sample.data.blob);
    setUrl(src);
    return () => URL.revokeObjectURL(src);
  }, [sample.data]);
  if (history) return <VoiceHistory s={s} done={saved} historyClose={historyClose} />;
  if (sample.error)
    return (
      <p role="alert">
        {ui(
          "无法取得本段音频，请核对时间或单独录制声纹。",
          "Cannot isolate this clip. Check timing or record a separate sample.",
        )}
      </p>
    );
  if (!url) return <p role="status">{ui("读取中…", "Loading…")}</p>;
  return (
    <form
      className="enroll-person"
      onSubmit={(e) => {
        e.preventDefault();
        const clip = sample.data;
        const label = person ? selected?.label : name.trim();
        if (!clip || !label || !heard || !consent) return;
        void action.run(async () => {
          const wav_base64 = arrayBufferToBase64(await clip.blob.arrayBuffer());
          const current = await s.client.getVoiceprintStatus(bound.controller.signal);
          if (
            bound.controller.signal.aborted || bound.session.aborted ||
            bound.instance !== s.target.instanceId ||
            bound.principal !== s.client.getCurrentPrincipalKey()
          )
            return ui("中心或身份已变化，请重新打开录音。", "Hub or access changed. Reopen the recording.");
          const same = current.profiles?.find(p => p.label === label);
          if (person && (same?.id !== person || same.updated_at !== selected?.updated_at))
            return ui("档案已变化，请重新打开本段。", "Profile changed. Reopen this clip.");
          if (!person && same)
            return ui("已有同名声纹，请选择已有档案后追加。", "Select the existing profile to add a sample.");
          if (!current.available) return ui("声纹模型尚未就绪。", "Voiceprint model not ready.");
          const result = await s.client.enrollVoiceprint({
            label, wav_base64, create_only: true, append_profile_id: person || undefined,
          }).catch(error => {
            if (error instanceof ApiError && error.code === "duplicate_clip") return null;
            throw error;
          });
          if (!result) return ui("该档案已收录此片段。", "This clip is already in the profile.");
          if (result.ok) offer(true);
          else return ui("声纹未登记，请检查音频。", "Enrollment failed. Check audio.");
        });
      }}
    >
      <p>
        {ui(
          "试听开头最多 15 秒，确认只有目标人物的声音。样本将保存在当前中心，不会修改转写。",
          "Listen to the first 15 seconds or less. Check that only the intended person is audible. The hub saves the clip without changing the transcript.",
        )}
      </p>
      <audio controls src={url} aria-label={ui("试听声纹", "Preview voiceprint")} onPlaying={() => listen(true)} />
      {!!profiles.data?.profiles?.length && <label>
        {ui("选择人物", "Choose person")}
        <select disabled={action.busy} value={person} onChange={e => changeTarget(e.target.value, "")}>
          <option value="">{ui("新人物", "New person")}</option>
          {profiles.data.profiles.map(p => <option key={p.id} value={p.id}>{p.label}</option>)}
        </select>
      </label>}
      {!person && (
        <PersonNameInput
          label={ui("姓名", "Name")}
          name="name"
          value={name}
          knownPeople={knownPeople}
          disabled={action.busy}
          showSelfButton
          selfLabel={selfLabel}
          isSelfActive={name === selfLabel}
          allowNewHint={s.canListTokens}
          onSelfClick={() =>
            changeTarget(profiles.data?.profiles?.find((p) => p.label === selfLabel)?.id ?? "", selfLabel)
          }
          onChange={(nextValue, linked) => {
            if (linked?.voiceprintId) changeTarget(linked.voiceprintId, "");
            else changeTarget("", nextValue);
          }}
        />
      )}
      <label className="check-item">
        <input type="checkbox" disabled={action.busy} checked={consent} onChange={(e) => agree(e.target.checked)} />
        {ui("仅含此人声音，登记他人声纹已得到本人同意。", "Only this person is audible and I have their consent.")}
      </label>
      <button className="primary" disabled={action.busy || !heard || !(selected || name.trim()) || !consent}>
        {selected ? ui("确认追加样本 · ", "Confirm adding sample · ") + selected.label : ui("确认登记声纹", "Confirm enrollment")}
      </button>
      <output>{action.message}</output>
    </form>
  );
}
