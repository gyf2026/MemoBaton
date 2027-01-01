import { ui } from "../../shared/src/ui.ts";
import { useState } from "react";
import { ApiError, suggestionEvidence, type ProjectRecord, type TodoSuggestion } from "@memobaton/shared";
import { formatLocalTime, sourceLabel } from "./domain";
import { useAction, useSourceLabels } from "./hooks";
import { RecordingControls } from "./Journal";
import type { Session } from "./session";
import { Utterance } from "./Transcript";

export function VoiceSuggestion({
  s,
  item: initial,
  projects,
  retry,
  saved,
}: {
  s: Session;
  item: TodoSuggestion;
  projects: ProjectRecord[];
  retry?: () => void;
  saved: (notice: string) => void;
}) {
  const [latest, update] = useState<TodoSuggestion>();
  const item = latest ?? initial;
  const [title, setTitle] = useState(item.title);
  const [project, select] = useState("");
  const [editing, edit] = useState(false);
  const [stale, invalidate] = useState(false);
  const action = useAction();
  const tokens = useSourceLabels(s);
  const target = projects.find((p) => p.id === project);
  const focus = suggestionEvidence(item);

  function review(decision: "confirm" | "ignore") {
    if (stale || editing) return;
    void action.run(async () => {
      try {
        const result = await s.client.reviewTodoSuggestion(item.id, decision, {
          title: title.trim(),
          project_id: target?.id,
        });
        if (decision === "ignore") saved(ui("已忽略建议，原录音保留。", "Suggestion dismissed. Recording kept."));
        else if ((result.project_id || "") !== project) saved(ui("返回的项目与选择不符，请核对待办范围。", "Project mismatch. Check task scope."));
        else saved(target ? ui("已加入项目「", "Added to project “") + target.display_name + ui("」", "”") : ui("已加入个人待办。", "Added to personal tasks."));
      } catch (e) {
        if (e instanceof ApiError && [404, 409].includes(e.status)) invalidate(true);
        else throw e;
      }
    });
  }

  function refresh() {
    void action.run(async () => {
      const result = await s.client.listTodos();
      const current = result.suggestions?.find(
        (entry) =>
          entry.id === item.id && entry.memory_id === item.memory_id && entry.segment_id === item.segment_id,
      );
      if (!current) return ui("此建议已失效。请复制需要保留的草稿后重新进入待办。", "Suggestion expired. Copy your draft and reopen Tasks.");
      update(current);
      invalidate(false);
    });
  }

  return (
    <article className="voiceSuggestion">
      <small>
        {ui("语音整理 · 待确认", "Voice suggestions · Review")}{!item.speaker_confirmed && ui(" · 说话人待确认", " · Speaker unconfirmed")} · {sourceLabel(item.source, tokens.data)}　
        {formatLocalTime(item.time)}
      </small>
      {stale && (
        <p role="alert">
          {ui("依据或建议已变化，草稿已保留。请刷新后重新核对。", "Source or suggestion changed. Draft saved. Refresh to review.")}
          {!editing && (
            <button disabled={action.busy} className="link" onClick={refresh}>
              {ui("刷新建议", "Refresh suggestion")}
            </button>
          )}
        </p>
      )}
      {latest && !stale && (
        <p role="status">
          {ui("最新建议「", "Latest suggestion “")}{item.title}{ui("」依据「", "” based on “")}{item.quote}{ui("」。请核对草稿与分享范围。", "”. Check your draft and sharing scope.")}
        </p>
      )}
      <fieldset disabled={action.busy}>
        <details>
          <summary>{ui("查看发言依据 · 回听与校对", "Review source · Play and edit")}</summary>
          {item.audio_id != null && item.has_audio ? (
            <RecordingControls
              s={s}
              audioId={item.audio_id}
              hasAudio
              playbackOnly={{ start: item.start_seconds }}
            />
          ) : (
            <small>{ui("原音不可用，仍可核对转写。", "Audio unavailable. Review the transcript instead.")}</small>
          )}
          <Utterance
            key={JSON.stringify([item.quote, item.speaker_label, item.speaker_confirmed])}
            s={s}
            focus={focus}
            editing={edit}
            conflict={() => invalidate(true)}
            saved={() => saved(ui("已校对，旧建议已失效。已确认的待办保留，请核对标题。", "Edited. Old suggestions expired. Review the titles of retained tasks."))}
          />
        </details>
        {editing ? (
          <small>{ui("请先保存或取消校对。保存后将重新读取建议。", "Save or cancel edits first. Saving reloads suggestions.")}</small>
        ) : (
          <>
            <label>
              {ui("待办标题", "Task title")}
              <textarea value={title} rows={2} maxLength={500} onChange={(e) => setTitle(e.target.value)} />
            </label>
            <label>
              {ui("分享范围", "Share with")}
              <select value={project} onChange={(e) => select(e.target.value)}>
                <option value="">{ui("个人待办 · 不加入项目", "Personal task · No project")}</option>
                {projects.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.display_name} · {p.id}
                  </option>
                ))}
              </select>
            </label>
            {retry && (
              <button className="link" onClick={retry}>
                {ui("项目读取失败，重试", "Cannot load projects. Retry")}
              </button>
            )}
            {target && (
              <small>
                {ui("有「", "Agents with access to “")}{target.display_name}{ui("」项目权限的 Agent 可见最终标题。录音、转写和发言依据不随标题分享。", "” see the final title only. Audio, transcript and source stay private.")}
              </small>
            )}
            <div className="preset-row">
              <button
                className="line"
                disabled={stale || !title.trim() || (!!project && !target)}
                onClick={() => review("confirm")}
              >
                {target ? ui("确认并分享标题", "Confirm and share title") : ui("确认为待办", "Confirm task")}
              </button>
              <button className="link" disabled={stale} onClick={() => review("ignore")}>
                {ui("忽略建议", "Dismiss suggestion")}
              </button>
            </div>
          </>
        )}
        {action.message && <p role="alert">{action.message}</p>}
      </fieldset>
    </article>
  );
}
