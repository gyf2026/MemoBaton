import { ui } from "../../shared/src/ui.ts";
import { PendingVoiceprints, Sample, voiceprintSource } from "./PendingVoiceprints";
import { useMemo, useState, type CSSProperties } from "react";
import {
  isEndpointUnavailable,
  isPermissionDenied,
  isSessionRequired,
  isTokenRequired,
  mergeKnownPeople,
  type KnownPerson,
  type PersonNote,
  type VoiceprintProfile,
} from "@memobaton/shared";
import { Hits } from "./Activity";
import { Modal } from "./Modal";
import { PersonNameInput } from "./PersonNameInput";
import { arrayBufferToBase64, formatLocalTime, fullLocalTime } from "./domain";
import { useAction, useRead, useSnapshot, useSourceLabels } from "./hooks";
import type { Session } from "./session";
import { Icon } from "./Visual";
import { VoiceHistory, useVoiceRefresh } from "./VoiceHistory";
import "./people.css";
import "./speech.css";

type Props = {
  s: Session;
  go: (page: string) => void;
  hidden: ReadonlySet<string>;
  hide: (key: string, label: string) => void;
};
const colors = ["#1664c5", "#087765", "#a55821", "#96508f"];
const uses = [
  ["todos", ui("待办", "Tasks")],
  ["voice_organize", ui("语音整理", "Voice summaries")],
  ["watchlist", ui("值得留意", "Highlights")],
] as const;

function Related({
  person,
  close,
  manage,
  ...props
}: Props & {
  person: VoiceprintProfile;
  close: () => void;
  manage: () => void;
}) {
  const tokens = useRead((a) => props.s.canListTokens ? props.s.client.listTokens(a) : Promise.resolve(undefined));
  return (
    <Modal title={person.label + ui(" · 关联记录", " · Related records")} close={close}>
      <p>{props.s.mobile
        ? ui("姓名匹配不能确认身份。", "A name match does not confirm identity.")
        : ui("按声纹名称查找。提及姓名不代表已确认身份。", "Search by voiceprint name. A mention does not confirm identity.")}</p>
      <button className="line" onClick={manage}>
        <Icon name="audio-lines" />
        {ui("已登记的声纹", "Registered voiceprints")}
        <Icon name="chevron-right" />
      </button>
      <Hits {...props} q={person.label} hybrid={false} scope="" tokens={tokens.data?.tokens || []} />
    </Modal>
  );
}

function VoiceprintEditor({
  s,
  person,
  initialName,
  knownPeople: knownPeopleProp,
  inSettings,
  available,
  close,
  saved,
  go,
}: Pick<Props, "s" | "go"> & {
  person?: VoiceprintProfile;
  initialName?: string;
  knownPeople?: KnownPerson[];
  inSettings?: boolean;
  available: boolean;
  close: () => void;
  saved: () => void;
}) {
  const action = useAction();
  const tokens = useSourceLabels(s);
  const loadedKnown = useRead<KnownPerson[]>(
    async (signal) => {
      if (person || knownPeopleProp || !s.canListTokens) return [];
      const [notesRes, vpRes] = await Promise.all([
        s.client.listPeople(signal).catch(() => ({ items: [] })),
        s.client.getVoiceprintStatus(signal).catch(() => ({ profiles: [] })),
      ]);
      return mergeKnownPeople(notesRes.items, vpRes.profiles ?? []);
    },
    String(s.viewId),
  );
  const knownPeople = knownPeopleProp ?? loadedKnown.data ?? [];
  const [newName, setNewName] = useState(initialName ?? "");
  const [history, offer] = useState(false);
  const [fileMode, chooseFile] = useState(true);
  const [remove, askRemove] = useState<"profile" | "sample">();
  const [selected, select] = useState(person?.id);
  const samples = person?.samples ?? [];
  const extra = samples.find((sample) => sample.id === selected && sample.id !== person?.id);
  const [notice, setNotice] = useState("");
  if (history) return <Modal title={ui("历史说话人", "Past speakers")} close={saved}><VoiceHistory s={s} done={saved} /></Modal>;
  return (
    <Modal
      title={person ? ui("声纹管理", "Manage voiceprints") : ui("登记声纹", "Register voiceprint")}
      close={() => {
        if (!action.busy) close();
      }}
    >
      {person && (
        <div className="line profile-source">
          <div>
            {person.label}
            <small title={fullLocalTime(person.updated_at)}>
              {[
                voiceprintSource(person, tokens.data),
                person.provider === "speaker.sherpa_ffi" ? "Sherpa ONNX" : person.provider,
                ui("更新于 ", "Updated ") + formatLocalTime(person.updated_at),
              ]
                .filter(Boolean)
                .join(" · ")}
            </small>
          </div>
          <button className="danger" disabled={action.busy || !!remove} onClick={() => askRemove("profile")}>
            {ui("删除声纹", "Delete voiceprint")}
          </button>
        </div>
      )}
      {person && !remove && (person.has_sample || samples.length > 0) && (
        <>
          {samples.length > 1 && (
            <div className="line profile-source">
              <label>
                {ui("试听样本", "Listen to sample")}
                <select value={selected} onChange={(e) => select(e.target.value)}>
                  {samples.map((sample, index) => (
                    <option key={sample.id} value={sample.id}>
                      {sample.id === person.id ? ui("主样本", "Primary sample") : ui("样本 ", "Sample ") + (index + 1)}
                      {sample.source ? " · " + voiceprintSource(sample, tokens.data) : ""}
                    </option>
                  ))}
                </select>
              </label>
              {extra && (
                <button className="danger" onClick={() => askRemove("sample")}>
                  {ui("删除此样本", "Delete sample")}
                </button>
              )}
            </div>
          )}
          <Sample key={selected} s={s} kind="profile" id={selected ?? person.id} />
        </>
      )}
      {remove && person ? (
        <section className="personWarning">
          <strong>{ui("删除「", "Delete “")}{person.label}{ui("」的", "” — ")}{remove === "sample" ? ui("这份样本", "this sample") : ui("声纹", "Voiceprint")}{ui("？", "?")}</strong>
          <p>
            {remove === "sample"
              ? ui("将删除此样本和声音原片，其他样本会保留。", "This sample and its audio will be deleted. Other samples remain.")
              : ui("声纹及其全部声音原片将一并删除，无法恢复。", "Voiceprint and all original samples will be permanently deleted.")}
            {ui("其他录音和对话会保留。", "Other recordings and conversations remain.")}
          </p>
          <div>
            <button disabled={action.busy} onClick={() => askRemove(undefined)}>
              {ui("取消", "Cancel")}
            </button>
            <button
              className="danger solidDanger"
              disabled={action.busy}
              onClick={() =>
                action.run(async () => {
                  const profiles = (await s.client.getVoiceprintStatus()).profiles || [];
                  if (
                    !profiles.some((p) => p.id === person.id && p.updated_at === person.updated_at) ||
                    profiles.some((p) => p.id !== person.id && p.label === person.id)
                  )
                    return ui("声纹已变化或标识冲突，请刷新后核对。", "Voiceprint changed or ID conflict. Refresh and check.");
                  const target = remove === "sample" ? extra?.id : person.id;
                  if (!target) return ui("样本已变化，请刷新后核对。", "Sample changed. Refresh and check.");
                  const result = await s.client.forgetVoiceprint(target);
                  if (!result.removed) return ui("未删除，请刷新后核对。", "Deletion failed. Refresh and check.");
                  saved();
                })
              }
            >
              {ui("确认删除", "Confirm deletion")}
            </button>
          </div>
        </section>
      ) : available ? (
        <form
          className="enroll-person"
          onSubmit={(e) => {
            e.preventDefault();
            const data = new FormData(e.currentTarget);
            const label = (person?.label || String(data.get("name") || "")).trim();
            if (!label) return setNotice(ui("请输入姓名。", "Enter a name."));
            const file = data.get("file");
            if (fileMode && (!(file instanceof File) || !file.size))
              return setNotice(ui("请选择有效的 WAV 文件。", "Select a valid WAV file."));
            setNotice("");
            void action.run(async () => {
              const input =
                file instanceof File
                  ? { wav_base64: arrayBufferToBase64(await file.arrayBuffer()) }
                  : { recording_id: Number(data.get("recording")) };
              const current = (await s.client.getVoiceprintStatus()).profiles?.find(
                (p) => p.label === label,
              );
              if (current && !person) return ui("已有同名声纹，请从人物卡片管理。", "Name already registered. Manage it from the person’s card.");
              if (person && (current?.id !== person.id || current.updated_at !== person.updated_at))
                return ui("声纹已变化，请刷新后核对。", "Voiceprint changed. Refresh and check.");
              const result = await s.client.enrollVoiceprint({ label, ...input });
              if (!result.ok) return ui("声纹未登记，请检查音频和模型状态。", "Registration failed. Check audio and model.");
              offer(true);
            });
          }}
        >
          {!person && (
            <PersonNameInput
              label={ui("姓名", "Name")}
              name="name"
              value={newName}
              knownPeople={knownPeople}
              disabled={action.busy}
              allowNewHint={s.canListTokens}
              onChange={(nextValue) => setNewName(nextValue)}
            />
          )}
          <div className="filters">
            <button
              type="button"
              className={fileMode ? "active" : ""}
              aria-pressed={fileMode}
              onClick={() => chooseFile(true)}
            >
              {ui("上传声音片段", "Upload clip")}
            </button>
            <button
              type="button"
              className={!fileMode ? "active" : ""}
              aria-pressed={!fileMode}
              onClick={() => chooseFile(false)}
            >
              {ui("已有录音", "Existing recording")}
            </button>
          </div>
          {fileMode ? (
            <label>
              {ui("16 kHz 单声道 WAV", "16 kHz mono WAV")}
              <input type="file" name="file" accept="audio/wav,.wav" required />
            </label>
          ) : (
            <label>
              {ui("录音 ID", "Recording ID")}
              <input type="number" min={1} name="recording" required />
            </label>
          )}
          <p>
            {fileMode ? ui("音频将发送至", "Send audio to ") : ui("使用", "Use ")}{ui("当前记忆中心「", "hub “")}{s.label}{ui("」", "”")}
            {fileMode ? ui("提取声纹。", " to extract a voiceprint.") : ui("的录音提取声纹。", " recording to extract a voiceprint.")}
            {ui("声音原片将随声纹保存，删除声纹时一并清除。 建议使用至少 8 秒的单人录音。", "Original audio is saved and deleted with the voiceprint. Use at least 8 seconds of a single speaker.")}
            {person && ui("更新会替换主样本及其声音原片，保留追加的样本。", "Updating replaces the primary sample and original audio. Extra samples remain.")}
          </p>
          <footer>
            <button type="button" disabled={action.busy} onClick={close}>
              {ui("取消", "Cancel")}
            </button>
            <button className="primary" disabled={action.busy}>
              {action.busy ? ui("正在登记…", "Registering…") : person ? samples.length > 1 ? ui("替换主样本", "Replace primary sample") : ui("替换声纹", "Replace voiceprint") : ui("登记声纹", "Register voiceprint")}
            </button>
          </footer>
        </form>
      ) : (
        <p>
          {ui("声纹识别引擎尚未就绪。", "Voiceprint engine not ready.")}
          {inSettings ? ui("请先开启语音识别并等待模型就绪。", "Enable speech recognition and wait for the model.") : (
            <button className="link" onClick={() => go(ui("声音设置", "Voice settings"))}>
              {ui("前往声音设置", "Open voice settings")}
            </button>
          )}
        </p>
      )}
      {(notice || action.message) && <p role="alert">{notice || action.message}</p>}
    </Modal>
  );
}

export function VoiceprintIntake({ s, go, statusKey }: Pick<Props, "s" | "go"> & { statusKey?: string }) {
  const vp = useSnapshot(statusKey ? null : s, "voiceprint", (a) => s.client.getVoiceprintStatus(a), statusKey);
  const [registering, register] = useState(false);
  if (vp.error)
    return (
      <p role="alert">
        {ui("声纹管理 ·", "Voiceprints ·")} {vp.error}
        <button className="link" onClick={vp.reload}>
          {ui("重试", "Retry")}
        </button>
      </p>
    );
  if (!vp.data) return null;
  return (
    <section className="flex voice-intake" aria-label={ui("声纹管理", "Manage voiceprints")}>
      <PendingVoiceprints s={s} count={vp.data.pending_count} refresh={vp.reload} />
      <button className="primary" onClick={() => register(true)}>
        <Icon name="plus" size={15} />
        {ui("登记声纹", "Register voiceprint")}
      </button>
      {registering && (
        <VoiceprintEditor
          s={s}
          go={go}
          inSettings={statusKey != null}
          available={!!vp.data.available}
          close={() => register(false)}
          saved={() => {
            register(false);
            vp.reload();
          }}
        />
      )}
    </section>
  );
}

function findMatchedNote(profile: VoiceprintProfile, notes: PersonNote[], usedIds: Set<string>): PersonNote | undefined {
  const key = profile.label.trim().toLowerCase();
  const noteKey = (n: PersonNote) => String(n.id ?? n.name);
  const exact = notes.find((n) => !usedIds.has(noteKey(n)) && n.name.trim().toLowerCase() === key);
  if (exact) return exact;
  return notes.find(
    (n) => !usedIds.has(noteKey(n)) && n.aliases.some((a) => a.trim().toLowerCase() === key),
  );
}

type PeopleDialogState =
  | { type: "detail"; profile?: VoiceprintProfile; note?: PersonNote }
  | { type: "related"; person: VoiceprintProfile }
  | { type: "manage"; person?: VoiceprintProfile; initialName?: string };

export function PeopleView(props: Props) {
  const { s, go, hidden, hide } = props;
  const vp = useRead((a) => s.client.getVoiceprintStatus(a));
  const peopleNotes = useRead<PersonNote[] | null>(async (signal) => {
    if (!s.canListTokens) return null;
    try {
      return (await s.client.listPeople(signal)).items;
    } catch (error) {
      if (isContextUnavailable(error)) return null;
      throw error;
    }
  });
  const refreshAll = () => {
    vp.reload();
    peopleNotes.reload();
  };
  useVoiceRefresh(s, refreshAll);
  const [dialog, open] = useState<PeopleDialogState>();
  const profiles = vp.data?.profiles || [];
  const notes = peopleNotes.data ?? [];
  const knownPeople = useMemo(() => mergeKnownPeople(notes, profiles), [notes, profiles]);
  const usedNoteKeys = new Set<string>();
  const voiceprintRows = profiles
    .filter((p) => !hidden.has("person:" + p.id))
    .map((profile) => {
      const note = findMatchedNote(profile, notes, usedNoteKeys);
      if (note) usedNoteKeys.add(String(note.id ?? note.name));
      return { profile, note };
    });
  // Also mark notes matched to hidden voiceprint profiles so they don't jump into the unvoiced section.
  for (const profile of profiles) {
    if (hidden.has("person:" + profile.id)) {
      const note = findMatchedNote(profile, notes, usedNoteKeys);
      if (note) usedNoteKeys.add(String(note.id ?? note.name));
    }
  }
  const unvoicedNotes = notes.filter((n) => !usedNoteKeys.has(String(n.id ?? n.name)));
  const close = () => open(undefined);
  const manage = (person?: VoiceprintProfile, initialName?: string) =>
    open({ type: "manage", person, initialName });
  const openDetail = (profile?: VoiceprintProfile, note?: PersonNote) =>
    open({ type: "detail", profile, note });

  return (
    <>
      {!s.mobile && (
        <div className="flex personIntro">
          <p>
            {ui(
              "人物资料用于语音整理、待办核对与项目整理等所有智能整理参考。点击人物直接编辑资料。",
              "People notes guide voice summaries, task reviews, and project organization. Tap a person to edit.",
            )}
          </p>
        </div>
      )}

      <section className="people-section" aria-label={ui("已登记声纹的人物", "People with voiceprints")}>
        <div className="people-section-head">
          <div className="people-section-title">
            <h2>
              <Icon name="audio-lines" size={18} />
              {ui("已登记声纹的人物", "People with voiceprints")}
            </h2>
            {voiceprintRows.length > 0 && <small>{voiceprintRows.length}</small>}
          </div>
          {s.canListTokens && (
            <button type="button" className="link" onClick={() => manage(undefined, undefined)}>
              <Icon name="plus" size={14} />
              {ui("添加声纹人物", "Add voiceprint")}
            </button>
          )}
        </div>
        {vp.error ? (
          <p role="alert">
            {vp.error}
            <button className="link" onClick={vp.reload}>
              {ui("重试", "Retry")}
            </button>
          </p>
        ) : !vp.data ? (
          <p role="status">{ui("正在读取…", "Loading…")}</p>
        ) : !voiceprintRows.length ? (
          <p className="empty">
            {profiles.length
              ? ui("全部人物已隐藏", "Everyone is hidden")
              : ui("暂无已登记声纹。", "No registered voiceprints.")}
          </p>
        ) : (
          <div className="cards">
            {voiceprintRows.map(({ profile, note }, i) => {
              const displayName = note?.name || profile.label;
              const aliases = note?.aliases ?? [];
              const sampleCount = profile.samples?.length || (profile.has_sample ? 1 : 0);
              return (
                <article
                  key={profile.id}
                  className="personCard"
                  style={{ "--pc": colors[i % 4] } as CSSProperties}
                >
                  <button
                    type="button"
                    className="cardSurface"
                    aria-label={ui("查看或编辑 ", "Edit ") + displayName}
                    onClick={() => openDetail(profile, note)}
                  />
                  <button
                    type="button"
                    className="initial"
                    aria-label={ui("查看或编辑 ", "Edit ") + displayName}
                    onClick={() => openDetail(profile, note)}
                  >
                    {displayName}
                  </button>
                  <div className="personInfo">
                    <div className="personMeta">
                      <strong>{displayName}</strong>
                      {aliases.length > 0 && (
                        <small>{ui("别名：", "Aliases: ")}{aliases.join("、")}</small>
                      )}
                      {note?.note ? (
                        <small className="personMetaNote">{note.note}</small>
                      ) : (
                        <small className="personMetaEmpty">
                          {ui("点击补充称谓与备注", "Tap to add aliases & note")}
                        </small>
                      )}
                    </div>
                    <div className="uses">
                      <button
                        type="button"
                        onClick={(e) => {
                          e.stopPropagation();
                          manage(profile);
                        }}
                      >
                        <Icon name="audio-lines" size={14} />
                        {ui("声纹管理", "Manage voiceprints")}
                        {sampleCount > 1 ? ` (${sampleCount})` : ""}
                      </button>
                    </div>
                  </div>
                  <button
                    type="button"
                    className="hideItem"
                    aria-label={ui("隐藏人物「", "Hide person “") + displayName + ui("」", "”")}
                    onClick={() => hide("person:" + profile.id, displayName)}
                  >
                    {ui("隐藏", "Hide")}
                  </button>
                </article>
              );
            })}
          </div>
        )}
      </section>

      {s.canListTokens && peopleNotes.data !== null && (
        <section
          className="box settings context-section people-section"
          aria-label={ui("未登记声纹的人物", "People without voiceprints")}
        >
          <div className="context-header">
            <h2>
              <Icon name="users" />
              {ui("未登记声纹的人物", "People without voiceprints")}
            </h2>
            {peopleNotes.data && (
              <button type="button" className="link" onClick={() => openDetail(undefined, undefined)}>
                <Icon name="plus" size={14} />
                {ui("添加人物", "Add person")}
              </button>
            )}
          </div>
          <p>
            {ui(
              "为语音整理、待办核对和项目整理提供称谓、别名和背景备注。",
              "Provide names, aliases, and background notes for voice, task, and project organization.",
            )}
          </p>
          {peopleNotes.error && (
            <p role="alert">
              {peopleNotes.error}
              <button type="button" className="link" onClick={peopleNotes.reload}>
                {ui("重试", "Retry")}
              </button>
            </p>
          )}
          {!peopleNotes.data && !peopleNotes.error && <p role="status">{ui("读取中…", "Loading…")}</p>}
          {peopleNotes.data && !unvoicedNotes.length && (
            <p className="empty">{ui("暂无未登记声纹的人物。", "No people without voiceprints.")}</p>
          )}
          {unvoicedNotes.map((item) => (
            <button
              key={item.id ?? item.name}
              type="button"
              className="person-row"
              onClick={() => openDetail(undefined, item)}
            >
              <div>
                <strong>{item.name}</strong>
                {item.aliases.length > 0 && (
                  <small>{ui("别名：", "Aliases: ")}{item.aliases.join("、")}</small>
                )}
                {item.note && <small>{item.note}</small>}
              </div>
              <Icon name="chevron-right" size={16} />
            </button>
          ))}
        </section>
      )}

      {dialog?.type === "detail" && (
        <PersonDetailModal
          s={s}
          profile={dialog.profile}
          note={dialog.note}
          close={close}
          saved={() => {
            close();
            refreshAll();
          }}
          openVoiceprint={() =>
            dialog.profile
              ? manage(dialog.profile)
              : manage(undefined, dialog.note?.name)
          }
          openRelated={dialog.profile ? () => open({ type: "related", person: dialog.profile! }) : undefined}
        />
      )}
      {dialog?.type === "related" && (
        <Related {...props} person={dialog.person} close={close} manage={() => manage(dialog.person)} />
      )}
      {dialog?.type === "manage" && (
        <VoiceprintEditor
          s={s}
          go={go}
          person={dialog.person}
          initialName={dialog.initialName}
          knownPeople={knownPeople}
          available={!!vp.data?.available}
          close={close}
          saved={() => {
            close();
            refreshAll();
          }}
        />
      )}
    </>
  );
}

function isContextUnavailable(error: unknown): boolean {
  return (
    isEndpointUnavailable(error) ||
    isPermissionDenied(error) ||
    isSessionRequired(error) ||
    isTokenRequired(error)
  );
}

function parseAliases(raw: string): string[] {
  return raw
    .split(/[,，、;；]+/)
    .map((item) => item.trim())
    .filter(Boolean);
}

function PersonDetailModal({
  s,
  profile,
  note,
  close,
  saved,
  openVoiceprint,
  openRelated,
}: {
  s: Session;
  profile?: VoiceprintProfile;
  note?: PersonNote;
  close: () => void;
  saved: () => void;
  openVoiceprint: () => void;
  openRelated?: () => void;
}) {
  const initialName = note?.name || profile?.label || "";
  const [name, setName] = useState(initialName);
  const [aliases, setAliases] = useState(note?.aliases.join("、") ?? "");
  const [noteText, setNoteText] = useState(note?.note ?? "");
  const action = useAction();
  const isNew = !profile && !note;
  const sampleCount = profile ? profile.samples?.length || (profile.has_sample ? 1 : 0) : 0;
  const title = isNew
    ? ui("添加人物", "Add person")
    : ui("人物详情", "Person details");

  return (
    <Modal title={title} close={() => { if (!action.busy) close(); }}>
      <form
        className="context-form"
        onSubmit={(e) => {
          e.preventDefault();
          const trimmed = name.trim();
          if (!trimmed) return;
          void action.run(async () => {
            await s.client.upsertPerson({
              id: note?.id,
              name: trimmed,
              aliases: parseAliases(aliases),
              note: noteText.trim(),
              confirmed: true,
              previous_name:
                profile && profile.label !== trimmed ? profile.label : undefined,
            });
            saved();
          });
        }}
      >
        <label>
          {ui("姓名", "Name")}
          <input required value={name} onChange={(e) => setName(e.target.value)} maxLength={60} />
        </label>
        <label>
          {ui("别名 / 称谓（用逗号分隔）", "Aliases (comma-separated)")}
          <input value={aliases} onChange={(e) => setAliases(e.target.value)} placeholder={ui("例如：老张, 张工", "e.g. Alex, Zhang")} />
        </label>
        <label>
          {ui("关系与备注", "Note")}
          <textarea
            rows={3}
            value={noteText}
            onChange={(e) => setNoteText(e.target.value)}
            placeholder={ui("例如：产品负责人，负责移动端排期", "e.g. PM leading mobile roadmap")}
          />
        </label>
        {action.message && <p role="alert">{action.message}</p>}
        <footer className="person-detail-footer">
          <div className="person-detail-links">
            {profile ? (
              <>
                <button type="button" className="link" disabled={action.busy} onClick={openVoiceprint}>
                  <Icon name="audio-lines" size={15} />
                  {ui("声纹管理", "Manage voiceprints")}
                  {sampleCount > 1 ? ` (${sampleCount})` : ""}
                </button>
                {openRelated && (
                  <button type="button" className="link" disabled={action.busy} onClick={openRelated}>
                    {ui("关联记录", "Related records")}
                  </button>
                )}
              </>
            ) : note ? (
              <>
                <button type="button" className="link" disabled={action.busy} onClick={openVoiceprint}>
                  <Icon name="audio-lines" size={15} />
                  {ui("登记声纹", "Register voiceprint")}
                </button>
                {note.id != null && (
                  <button
                    type="button"
                    className="link danger"
                    disabled={action.busy}
                    onClick={() => {
                      if (!window.confirm(ui(`删除人物「${note.name}」？`, `Delete "${note.name}"?`))) return;
                      void action.run(async () => {
                        await s.client.deletePerson(note.id!);
                        saved();
                      });
                    }}
                  >
                    {ui("删除", "Delete")}
                  </button>
                )}
              </>
            ) : null}
          </div>
          <div className="person-detail-submit">
            <button type="button" disabled={action.busy} onClick={close}>
              {ui("取消", "Cancel")}
            </button>
            <button className="primary" disabled={action.busy || !name.trim()}>
              {ui("保存", "Save")}
            </button>
          </div>
        </footer>
      </form>
    </Modal>
  );
}

export function PeopleSettings({ s, go }: Pick<Props, "s" | "go">) {
  const guided = useRead((a) => s.client.getGuidedSettings(a));
  const scope = guided.data?.people_scope;
  const action = useAction();
  return (
    <section className="box settings person-scope">
      <h2>
        <Icon name="users" />
        {ui("整理时可参考", "Use when organizing")}
      </h2>
      <p>{s.mobile
        ? ui("人物备注已自动用于语音、待办核对和项目整理。此处开关控制值得留意展示。", "People notes automatically guide voice, task reviews, and projects. This controls Highlights display.")
        : ui("人物备注已自动用于语音整理、待办核对与项目整理。关闭「值得留意」也会隐藏该页面的全部提醒。", "People notes automatically guide voice, task reviews, and project summaries. Turning off Highlights hides all reminders there.")}</p>
      {guided.error && (
        <p role="alert">
          {guided.error}
          <button className="link" onClick={guided.reload}>
            {ui("重试", "Retry")}
          </button>
        </p>
      )}
      {scope &&
        uses.map(([id, title]) => (
          <div key={id} className="line">
            {title}
            <button
              className="toggle"
              role="switch"
              aria-label={title}
              aria-checked={scope[id]}
              disabled={action.busy}
              onClick={() =>
                action.run(async () => {
                  const latest = await s.client.getGuidedSettings();
                  if (latest.people_scope[id] === scope[id])
                    await s.client.updateGuidedSettings({
                      ...latest,
                      people_scope: { ...latest.people_scope, [id]: !scope[id] },
                    });
                  guided.reload();
                })
              }
            />
          </div>
        ))}
      {action.message && <p role="alert">{action.message}</p>}
      <button className="line" onClick={() => go(ui("智能整理设置", "Organization settings"))}>
        {ui("智能整理设置", "Organization settings")}
        <Icon name="chevron-right" />
      </button>
      <button className="line" onClick={() => go(ui("声音设置", "Voice settings"))}>
        {ui("声音设置", "Voice settings")}
        <Icon name="chevron-right" />
      </button>
    </section>
  );
}
