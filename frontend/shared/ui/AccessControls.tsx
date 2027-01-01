import { ui } from "../../shared/src/ui.ts";
import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { useBackdropDismiss } from "./Modal";
import { Icon } from "./Visual";

export function CopyButton({ text, label = ui("复制", "Copy") }: { text: string; label?: string }) {
  const [done, setDone] = useState("");
  return (
    <button
      type="button"
      onClick={async () => {
        try {
          await navigator.clipboard.writeText(text);
          setDone(ui("已复制", "Copied"));
          setTimeout(() => setDone(""), 1800);
        } catch {
          setDone(ui("复制失败，请手动复制", "Copy failed. Copy manually."));
        }
      }}
    >
      <span aria-live="polite">{done || label}</span>
    </button>
  );
}

export function AccessDialog({
  picker,
  title,
  children,
  grant,
  busy,
  close,
}: {
  title: string;
  children: ReactNode;
  picker?: boolean;
  grant?: boolean;
  busy: boolean;
  close: () => void;
}) {
  const titleId = useId();
  const backdrop = useBackdropDismiss();
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);
  return (
    <dialog
      className={`wide agentDialog ${grant ? "grant" : ""}`}
      ref={ref}
      aria-labelledby={titleId}
      {...(picker && backdrop)}
      onCancel={(e) => {
        e.stopPropagation();
        e.preventDefault();
        if (!busy) close();
      }}
    >
      <div className="flex">
        <h2 id={titleId}>{title}</h2>
        <button type="button" className="square" aria-label={ui("关闭", "Close")} disabled={busy} onClick={close}>
          <Icon name="x" />
        </button>
      </div>
      {children}
    </dialog>
  );
}
