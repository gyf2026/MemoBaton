import { ui } from "../../shared/src/ui.ts";
import { useLayoutEffect, useRef, type ReactNode } from "react";
import { Icon } from "./Visual";

function outside(e: React.MouseEvent<HTMLDialogElement>) {
  if (e.target !== e.currentTarget) return false;
  const { left, top, right, bottom } = e.currentTarget.getBoundingClientRect();
  return e.clientX < left || e.clientX >= right || e.clientY < top || e.clientY >= bottom;
}

export function confirmDiscard() {
  return window.confirm(ui("放弃未保存的修改？", "Discard unsaved changes?"));
}

export function useBackdropDismiss() {
  const pressedOutside = useRef(false);
  return {
    onPointerDown(e: React.PointerEvent<HTMLDialogElement>) {
      pressedOutside.current = outside(e);
    },
    onClick(e: React.MouseEvent<HTMLDialogElement>) {
      if (!pressedOutside.current || !outside(e)) return;
      pressedOutside.current = false;
      e.stopPropagation();
      e.currentTarget.dispatchEvent(new Event("cancel", { cancelable: true }));
    },
  };
}

export function Modal({
  title,
  close,
  children,
  paused,
  startAtTop,
}: {
  paused?: boolean;
  startAtTop?: boolean;
  title: string;
  close: () => void;
  children: ReactNode;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const backdrop = useBackdropDismiss();
  function dismiss() {
    const dirty = ref.current?.querySelector('[data-unsaved="true"]');
    if (!dirty || confirmDiscard()) close();
  }
  useLayoutEffect(() => {
    if (paused) return;
    const dialog = ref.current!;
    dialog.showModal();
    if (startAtTop) dialog.scrollTop = 0;
    return () => dialog.close();
  }, [paused, startAtTop]);
  return (
    <dialog
      ref={ref}
      aria-label={title}
      {...backdrop}
      onCancel={(e) => {
        e.stopPropagation();
        e.preventDefault();
        dismiss();
      }}
    >
      <div className="flex">
        <h2>{title}</h2>
        <button className="square" aria-label={ui("关闭", "Close")} onClick={dismiss}>
          <Icon name="x" />
        </button>
      </div>
      {children}
    </dialog>
  );
}
