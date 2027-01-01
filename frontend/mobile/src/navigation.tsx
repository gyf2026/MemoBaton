import { device } from "./locale";
import { ui } from "../../shared/src/ui.ts";
import { createContext, useContext, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { Icon } from "../../shared/ui/Visual";
import { Modal } from "../../shared/ui/Modal";
import { sectionFor, sections } from "../../shared/ui/sections";

export const ReturnContext = createContext(() => history.back());
export function Back() {
  const back = useContext(ReturnContext);
  return (
    <button aria-label={ui("返回", "Back")} className="backArrow" onClick={back}>
      <Icon name="arrow-left" size={21} />
    </button>
  );
}
const routes = new Map([
  [ui("Agent 接入", "Agent connections"), "access"],
  [ui("设备与同步", "Devices and sync"), "devices"],
]);
export function useNavigation(initial: string, dock: string[], remember = false) {
  const [id] = useState(() => crypto.getRandomValues(new Uint32Array(2)).join("-"));
  // Switching tabs can replace the entry without changing its position.
  const [{ position }, set] = useState({ position: 0 });
  const stack = useRef<{ page: string; y: number; source?: string }[]>([{ page: initial, y: 0 }]);
  const positions = useRef(new Map<string, number>());
  const entry = stack.current[position];
  const page = entry.page;
  const main = useRef<HTMLElement>(null);
  function visit(position: number) {
    const dest = stack.current[position].page;
    const fragment = Object.hasOwn(sections, dest) ? dest : "detail";
    // Android traverses the route stack directly. Keep only the current URL in WebView.
    if (device) history.replaceState({ id, position }, "", "#" + fragment);
    else history.pushState({ id, position }, "", "#" + fragment);
    set({ position });
  }
  function go(name: string, origin?: "settings" | "shortcut") {
    const dest = sectionFor(name) || routes.get(name) || name.replace(/^p:/, "project:");
    if (dest === page) {
      main.current?.scrollTo(0, 0);
      return;
    }
    stack.current[position].y = main.current?.scrollTop || 0;
    if (remember && (dock.includes(page) || page === "directory")) positions.current.set(page, stack.current[position].y);
    // Leaving via another destination unmounts the source and ends the return flow.
    delete stack.current[position].source;
    const root = device && origin !== "shortcut" && (dest === "today" || dest === "directory" || dock.includes(dest));
    const next = root ? 0 : position + 1;
    stack.current.splice(next, Infinity, { page: dest, y: positions.current.get(dest) ?? 0, source: origin === "settings" ? page : undefined });
    visit(next);
  }
  function back() {
    // A pending hub read must not pop a different page after the user leaves.
    if (stack.current[position] !== entry) return;
    if (page === "network" && (history.state?.id !== id || history.state?.position !== position)) return;
    if (!position) go("today");
    else if (device) {
      stack.current.pop();
      visit(position - 1);
    } else history.back();
  }
  useLayoutEffect(() => {
    history.replaceState({ id, position: 0 }, "", location.pathname + location.search);
    if (device) return;
    function pop(e: PopStateEvent) {
      if (e.state?.id === id && stack.current[e.state.position]) set({ position: e.state.position });
      else set({ position: 0 });
    }
    window.addEventListener("popstate", pop);
    return () => window.removeEventListener("popstate", pop);
  }, [id]);
  useLayoutEffect(() => {
    const node = main.current;
    if (!node) return;
    const y = stack.current[position].y;
    node.scrollTop = y;
    if (!y) return;
    const restore = () => {
      node.scrollTop = y;
      if (node.scrollTop >= y - 1) stop();
    };
    const observer = new ResizeObserver(restore);
    const stop = () => observer.disconnect();
    if (node.lastElementChild) observer.observe(node.lastElementChild);
    const timer = setTimeout(stop, 2000);
    node.addEventListener("pointerdown", stop, { once: true });
    return () => {
      clearTimeout(timer);
      stop();
      node.removeEventListener("pointerdown", stop);
    };
  }, [position, page]);
  useLayoutEffect(() => {
    function android(event: Event) {
      const modal = Array.from(document.querySelectorAll("dialog[open]")).at(-1);
      if (modal) {
        event.preventDefault();
        modal.dispatchEvent(new Event("cancel", { cancelable: true }));
        return;
      }
      if (position) {
        event.preventDefault();
        back();
      }
    }
    window.addEventListener("memobaton:back", android);
    return () => window.removeEventListener("memobaton:back", android);
  }, [position, entry]);
  return { main, page, go, back, position, source: entry.source };
}

// Add touch affordances to the existing agenda, timeline and other shared lists.
// Portals keep their original controls and event handlers as the single source of state.
export function TouchControls() {
  const [more, setMore] = useState<HTMLElement>();
  const [expanded, expand] = useState(false);
  const [count, setCount] = useState(0);
  const [actions, show] = useState<HTMLButtonElement[]>([]);
  const [menus, menu] = useState<Element[]>([]);
  useLayoutEffect(() => {
    // A pairing hash can remount this page while access review has detached the root.
    const node = document.querySelector("main");
    if (!node) return;
    const main = node;
    function read() {
      const box = main.querySelector<HTMLElement>(".home .task")?.parentElement;
      setMore(box || undefined);
      setCount(box?.querySelectorAll(".task").length || 0);
      const multi: Element[] = [];
      for (const el of main.querySelectorAll<HTMLButtonElement>(".hideItem")) {
        const row = el.parentElement!;
        row.classList.add("canHide");
        const buttons = row.querySelectorAll(":scope > .hideItem");
        if (
          buttons.length > 1 &&
          buttons[0] === el &&
          !row.querySelector(":scope > .contextBtn:not(.touchMenu)")
        )
          multi.push(row);
        if (buttons.length === 1 && !row.hasAttribute("data-multi-select"))
          row
            .querySelector("button:not(.hideItem)")
            ?.setAttribute("aria-description", ui("长按隐藏，可在更多中恢复", "Hold to hide. Restore in More."));
      }
      menu((old) => (old.length === multi.length && old.every((v, i) => v === multi[i]) ? old : multi));
      for (const b of main.querySelectorAll(".agenda > button.more")) b.classList.add("pullMore");
      for (const h of main.querySelectorAll<HTMLElement>(".agenda h3[data-date]")) {
        const day = h.dataset.date;
        if (day && !/星期|周/.test(h.textContent || ""))
          h.dataset.week = new Date(day + "T12:00:00").toLocaleDateString(ui("zh-CN", "en"), { weekday: "long" });
      }
    }
    read();
    const observer = new MutationObserver(read);
    observer.observe(main, { subtree: true, childList: true, characterData: true });
    main.addEventListener("change", read);
    let hold = 0,
      x = 0,
      y = 0,
      drag = false,
      ignore = false,
      agenda: HTMLElement | null = null;
    function down(e: PointerEvent) {
      if (!e.isPrimary) return;
      x = e.clientX;
      y = e.clientY;
      drag = false;
      ignore = false;
      const target = e.target as HTMLElement;
      const list = target.closest<HTMLElement>(".agenda");
      agenda = list && list.scrollTop <= 1 ? list : null;
      const row = target.closest(".canHide");
      if (
        row &&
        !row.hasAttribute("data-multi-select") &&
        !target.closest("input,.contextBtn,.hideItem,dialog") &&
        row.querySelectorAll(":scope > .hideItem").length === 1
      )
        hold = window.setTimeout(() => {
          ignore = true;
          row.querySelector<HTMLButtonElement>(":scope > .hideItem")?.click();
        }, 550);
    }
    function move(e: PointerEvent) {
      if (Math.hypot(x - e.clientX, y - e.clientY) > 9) {
        drag = true;
        clearTimeout(hold);
      }
    }
    function stop() {
      clearTimeout(hold);
    }
    function click(e: MouseEvent) {
      if (ignore && e.isTrusted) {
        ignore = false;
        e.stopPropagation();
        e.preventDefault();
      }
    }
    let touch: Touch | undefined;
    function begin(e: TouchEvent) {
      touch = e.touches.length === 1 ? e.touches[0] : undefined;
    }
    function end(e: TouchEvent) {
      if (!touch || document.querySelector("dialog[open]")) return;
      const dx = e.changedTouches[0].clientX - touch.clientX,
        dy = e.changedTouches[0].clientY - touch.clientY;
      if (touch.clientX < 24 && dx > 80 && dx > 2 * Math.abs(dy) && history.state?.position) {
        if (device) window.dispatchEvent(new Event("memobaton:back", { cancelable: true }));
        else history.back();
      } else if (agenda && dy > 54 && dy > Math.abs(dx) * 1.5)
        agenda.querySelector<HTMLButtonElement>(":scope > button.more")?.click();
      touch = undefined;
    }
    const context = (e: MouseEvent) => {
      if ((e.target as Element).closest(".canHide,[data-multi-select]") && drag === false) e.preventDefault();
    };
    const abort = new AbortController(),
      opts = { signal: abort.signal };
    main.addEventListener("pointerdown", down, opts);
    main.addEventListener("pointermove", move, opts);
    main.addEventListener("pointerup", stop, opts);
    main.addEventListener("pointercancel", stop, opts);
    main.addEventListener("contextmenu", context, opts);
    main.addEventListener("click", click, { ...opts, capture: true });
    main.addEventListener("touchstart", begin, { ...opts, passive: true });
    main.addEventListener("touchend", end, opts);
    return () => {
      stop();
      abort.abort();
      observer.disconnect();
      main.removeEventListener("change", read);
    };
  }, []);
  useLayoutEffect(() => {
    more?.classList.toggle("expanded", expanded);
  }, [more, expanded]);
  return (
    <>
      {more &&
        count > 3 &&
        createPortal(
          <button className="expandTodos" aria-expanded={expanded} onClick={() => expand(!expanded)}>
            {expanded ? ui("收起", "Collapse") : ui("展开其余 ", "Show remaining ") + (count - 3) + ui(" 项", " tasks")}
            <Icon name={expanded ? "chevron-up" : "chevron-down"} />
          </button>,
          more,
        )}
      {menus.map((el, i) =>
        createPortal(
          <button
            className="contextBtn touchMenu"
            aria-label={ui("更多操作", "More actions")}
            onClick={() => show([...el.querySelectorAll<HTMLButtonElement>(":scope > .hideItem")])}
          >
            •••
          </button>,
          el,
          String(i),
        ),
      )}
      {!!actions.length && (
        <Modal title={ui("更多操作", "More actions")} close={() => show([])}>
          {actions.map((b, i) => (
            <button
              className="line"
              key={i}
              onClick={() => {
                show([]);
                if (b.isConnected) b.click();
              }}
            >
              {b.textContent}
            </button>
          ))}
        </Modal>
      )}
    </>
  );
}
