import { useState } from "react";
import { ui } from "../src/ui.ts";
import { useAction, useRead } from "./hooks";
import type { Session } from "./session";

export function SceneShare({ s, id, summary }: { s: Session; id: string; summary: string }) {
  const [open, show] = useState(false);
  const [receipt, saved] = useState("");
  if (open) return <ShareDraft s={s} id={id} summary={summary} close={(message) => {
    saved(message);
    show(false);
  }} />;
  return <>
    <button className="link" type="button" onClick={() => show(true)}>{ui("加入项目", "Add to project")}</button>
    {receipt && <p role="status">{receipt}</p>}
  </>;
}

function ShareDraft({ s, id, summary, close }: {
  s: Session; id: string; summary: string; close: (message: string) => void;
}) {
  const [bound] = useState(() => ({
    instance: s.target.instanceId || "", principal: s.client.getCurrentPrincipalKey(),
  }));
  const [text, edit] = useState(summary);
  const [project, select] = useState("");
  const action = useAction();
  const list = useRead(signal => s.client.listProjects({}, signal));
  const projects = list.data?.items.filter(p => p.status === "active") ?? [];
  const target = projects.find(p => p.id === project);
  const excerpt = text.trim();
  return <fieldset className="scene-share" disabled={action.busy}>
    <legend>{ui("加入项目", "Add to project")}</legend>
    <label>{ui("目标项目", "Destination project")}
      <select value={project} onChange={e => select(e.target.value)}>
        <option value="">{ui("请选择项目", "Select a project")}</option>
        {projects.map(p => <option key={p.id} value={p.id}>{p.display_name} · {p.id}</option>)}
      </select>
    </label>
    {list.error ? <button type="button" onClick={list.reload}>{ui("重新读取项目", "Retry loading projects")}</button>
      : list.data && !projects.length && <small>{ui("请先创建项目。", "Create a project first.")}</small>}
    <label>{ui("将分享的摘要（可编辑）", "Summary to share (editable)")}
      <textarea value={text} onChange={e => edit(e.target.value)} />
    </label>
    {target && <small>{ui("有权读取此材料的 Agent 可在「", "Authorized agents in “")}{target.display_name} · {target.id}
      {ui("」中看到这份摘要副本。原音和转写不会随之分享，后续修改也不会同步。", "” can read this copy. Audio, transcripts and later edits stay separate.")}</small>}
    <div className="preset-row">
      <button className="primary" type="button" disabled={!target || !excerpt}
        onClick={() => {
          if (!target || !s.canListTokens) return;
          void action.run(async () => {
            const result = await s.client.shareScene(id, {
              project_id: target.id, project_name: target.display_name,
              expected_summary: summary, text: excerpt, confirmed: true,
            }, bound);
            close((result.duplicate ? ui("摘要已存在于「", "Already in “") : ui("摘要已加入「", "Added to “")) +
              target.display_name + ui("」", "”"));
          });
        }}>{ui("确认分享摘要", "Confirm sharing")}</button>
      <button type="button" className="link" onClick={() => close("")}>{ui("取消", "Cancel")}</button>
    </div>
    {action.message && <p role="alert">{action.message}</p>}
  </fieldset>;
}
