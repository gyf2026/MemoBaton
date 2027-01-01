import { ui } from "../../shared/src/ui.ts";
import { useState } from "react";
import {
  isEndpointUnavailable,
  isPermissionDenied,
  isSessionRequired,
  isTokenRequired,
  type GlossaryTerm,
} from "@memobaton/shared";
import { Modal } from "./Modal";
import { useAction, useRead } from "./hooks";
import type { Session } from "./session";
import { Icon } from "./Visual";
import "./speech.css";

function isUnavailable(error: unknown): boolean {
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

export function GlossarySection({ s }: { s: Session }) {
  const glossary = useRead(async (signal) => {
    try {
      return await s.client.listGlossary(signal);
    } catch (error) {
      if (isUnavailable(error)) return null;
      throw error;
    }
  });
  const [editingTerm, editTerm] = useState<GlossaryTerm | "new">();
  const action = useAction();

  if (glossary.data === null) return null;

  return (
    <>
      <section className="box settings context-section" aria-label={ui("专名词表", "Glossary")}>
        <div className="context-header">
          <h2>
            <Icon name="blocks" />
            {ui("专名词表", "Glossary")}
          </h2>
          {glossary.data && (
            <button type="button" className="link" onClick={() => editTerm("new")}>
              <Icon name="plus" size={14} />
              {ui("添加", "Add")}
            </button>
          )}
        </div>
        <p>
          {ui(
            "维护项目名、产品名、术语和常见误听写法，帮助转写自动纠偏。",
            "Keep project names, terms, and common ASR mishearings for automatic correction.",
          )}
        </p>
        {glossary.error && (
          <p role="alert">
            {glossary.error}
            <button type="button" className="link" onClick={glossary.reload}>
              {ui("重试", "Retry")}
            </button>
          </p>
        )}
        {!glossary.data && !glossary.error && <p role="status">{ui("读取中…", "Loading…")}</p>}
        {glossary.data && !glossary.data.items.length && (
          <p className="empty">{ui("暂无专名词条。", "No glossary terms yet.")}</p>
        )}
        {glossary.data?.items.map((item) => (
          <div className="context-item" key={item.id ?? item.term}>
            <div>
              <strong>{item.term}</strong>
              {item.aliases.length > 0 && (
                <small>
                  {ui("别名 / 常见误听：", "Aliases: ")}
                  {item.aliases.join("、")}
                </small>
              )}
              {item.note && <small>{item.note}</small>}
            </div>
            <div className="context-item-actions">
              <button type="button" className="link" onClick={() => editTerm(item)}>
                {ui("编辑", "Edit")}
              </button>
              {item.id != null && (
                <button
                  type="button"
                  className="link"
                  disabled={action.busy}
                  onClick={() => {
                    if (!window.confirm(ui(`删除专名词条「${item.term}」？`, `Delete glossary term "${item.term}"?`))) return;
                    void action.run(async () => {
                      await s.client.deleteGlossary(item.id!);
                      glossary.reload();
                    });
                  }}
                >
                  {ui("删除", "Delete")}
                </button>
              )}
            </div>
          </div>
        ))}
        {action.message && <p role="alert">{action.message}</p>}
      </section>

      {editingTerm && (
        <GlossaryModal
          s={s}
          item={editingTerm === "new" ? undefined : editingTerm}
          close={() => editTerm(undefined)}
          saved={() => {
            editTerm(undefined);
            glossary.reload();
          }}
        />
      )}
    </>
  );
}

function GlossaryModal({
  s,
  item,
  close,
  saved,
}: {
  s: Session;
  item?: GlossaryTerm;
  close: () => void;
  saved: () => void;
}) {
  const [term, setTerm] = useState(item?.term ?? "");
  const [aliases, setAliases] = useState(item?.aliases.join("、") ?? "");
  const [note, setNote] = useState(item?.note ?? "");
  const action = useAction();
  return (
    <Modal
      title={item ? ui("编辑专名词条", "Edit glossary term") : ui("添加专名词条", "Add glossary term")}
      close={() => {
        if (!action.busy) close();
      }}
    >
      <form
        className="context-form"
        onSubmit={(e) => {
          e.preventDefault();
          if (!term.trim()) return;
          void action.run(async () => {
            await s.client.upsertGlossary({
              id: item?.id,
              term: term.trim(),
              aliases: parseAliases(aliases),
              note: note.trim(),
            });
            saved();
          });
        }}
      >
        <label>
          {ui("标准写法", "Term")}
          <input required value={term} onChange={(e) => setTerm(e.target.value)} maxLength={80} />
        </label>
        <label>
          {ui("别名 / 常见误听（用逗号分隔）", "Aliases / mishearings (comma-separated)")}
          <input
            value={aliases}
            onChange={(e) => setAliases(e.target.value)}
            placeholder={ui("例如：Memo Baton, 备忘棒", "e.g. Memo Baton")}
          />
        </label>
        <label>
          {ui("说明", "Note")}
          <textarea
            rows={3}
            value={note}
            onChange={(e) => setNote(e.target.value)}
            placeholder={ui("可选：上下文释义", "Optional context note")}
          />
        </label>
        {action.message && <p role="alert">{action.message}</p>}
        <footer>
          <button type="button" disabled={action.busy} onClick={close}>
            {ui("取消", "Cancel")}
          </button>
          <button className="primary" disabled={action.busy || !term.trim()}>
            {ui("保存", "Save")}
          </button>
        </footer>
      </form>
    </Modal>
  );
}
