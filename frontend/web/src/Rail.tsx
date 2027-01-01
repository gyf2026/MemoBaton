import { english, ui } from "../../shared/src/ui.ts";
import { useLayoutEffect, useRef, useState, type ReactNode, type CSSProperties } from "react";
import { LanguageSwitch } from "./LanguageSwitch";
import { Icon } from "../../shared/ui/Visual";
import { sections, type Section } from "../../shared/ui/sections";

const lower: Section[] = ["manage", "devices", "network", "system"];
type Props = {
  go: (name: string) => void;
  order: Section[];
  active: Section;
  label: string;
  hints: Partial<Record<Section, string | number>>;
  move: (item: Section, target: Section) => void;
  switchTarget: () => void;
  preview: (section: Section) => ReactNode;
  status: string;
  manage: boolean;
};
export function Rail({ go, order, active, label, hints, move, switchTarget, preview, status, manage }: Props) {
  const rail = useRef<HTMLElement>(null);
  const [drag, setDrag] = useState<Section>();
  const [peek, show] = useState<{ key: Section; style: CSSProperties; frame: CSSProperties }>();
  useLayoutEffect(() => {
    const node = rail.current!;
    function paint() {
      const stops = Array.from(node.querySelectorAll<HTMLElement>("nav a"), (a) => {
        const r = a.getBoundingClientRect();
        return (
          "color-mix(in srgb,var(--" +
          a.dataset.a +
          ") 14%,white) " +
          Math.round(r.top + r.height / 2 + node.scrollTop) +
          "px"
        );
      });
      node.style.setProperty("--flow", stops.join(","));
    }
    paint();
    const observer = new ResizeObserver(paint);
    observer.observe(node);
    observer.observe(node.querySelector("#sort")!);
    return () => observer.disconnect();
  }, [order, status]);
  function peekAt(el: HTMLElement, key: Section) {
    if (drag || key === active || document.querySelector("dialog[open],.overlay")) return show(undefined);
    const r = el.getBoundingClientRect(),
      main = document.querySelector(".A > main")!.getBoundingClientRect();
    const width = Math.min(416, Math.max(320, main.width * 0.315), main.width - 30);
    if (width < 120) return;
    const scale = width / main.width,
      height = main.height * scale;
    const tone = "var(--" + key + ")";
    show({
      key,
      style: {
        pointerEvents: "none",
        left: main.left + 10,
        top: Math.max(12, Math.min(innerHeight - height - 56, r.top + r.height / 2 - height / 2)),
        width,
        height: height + 40,
        "--blue": tone,
        "--wash": tone,
      } as CSSProperties,
      frame: { width: main.width, height: main.height, transform: "scale(" + scale + ")" },
    });
  }
  function link(key: Section, i?: number) {
    const [title, icon] = sections[key];
    return (
      <a
        key={key}
        href={"#" + key}
        data-a={key}
        aria-current={active === key ? "page" : undefined}
        className={key === active ? "active" : ""}
        onMouseEnter={(e) => peekAt(e.currentTarget, key)}
        onMouseLeave={() => show(undefined)}
        onClick={(e) => {
          show(undefined);
          if (!e.metaKey && !e.ctrlKey && !e.shiftKey && !e.altKey) {
            e.preventDefault();
            go(title);
          }
        }}
        onKeyDown={(e) => {
          if (i === undefined || !e.altKey || !["ArrowDown", "ArrowUp"].includes(e.key)) return;
          e.preventDefault();
          const target = order[i + (e.key === "ArrowUp" ? -1 : 1)];
          if (target) move(key, target);
        }}
        draggable={i !== undefined}
        onDragStart={(e) => {
          show(undefined);
          setDrag(key);
          e.dataTransfer.setData("text/plain", title);
          e.dataTransfer.effectAllowed = "move";
        }}
        onDragEnd={() => setDrag(undefined)}
        onDragOver={(e) => {
          if (drag && i !== undefined) e.preventDefault();
        }}
        onDrop={(e) => {
          e.preventDefault();
          if (drag && i !== undefined) move(drag, key);
          setDrag(undefined);
        }}
      >
        <Icon name={icon} size={20} />
        {title}
        {hints[key] ? <small>{hints[key]}</small> : null}
        {i !== undefined && <i aria-hidden="true">⠿</i>}
      </a>
    );
  }
  return (
    <>
      <header ref={rail} onScroll={() => show(undefined)}>
        <div className="brand">
          <img src="./logo.png" width="39" height="39" alt="" />
          <span>MemoBaton</span>
          {!english && <b>续记</b>}
        </div>
        <nav aria-label={ui("内容", "Content")} id="sort">
          {order.map((k, i) => (
            <div
              className={drag === k ? "move moving" : "move"}
              key={k}
              aria-description={ui("拖动排序，或按 Option / Alt + ↑ ↓", "Drag to sort or press Option / Alt + ↑ ↓")}
            >
              {link(k, i)}
            </div>
          ))}
        </nav>
        {manage && <nav aria-label={ui("管理", "Manage")} className="lower">
          {lower.map((k) => link(k))}
        </nav>}
        <LanguageSwitch />
        <button className="instance" aria-label={ui("切换记忆中心 · ", "Switch hub · ") + label} onClick={switchTarget}>
          <Icon name="monitor" size={20} />
          <div>
            {label}
            <small>
              <b className={status === ui("已连接", "Connected") ? "" : "offline"}>●</b> {status}
            </small>
          </div>
          <Icon name="chevrons-up-down" />
        </button>
      </header>
      {peek && (
        <div id="navPeek" inert aria-hidden="true" style={peek.style}>
          <div className="previewFrame" data-page={peek.key} style={peek.frame}>
            <main>
              <div className="body">
                <div className="top">
                  <h1>{sections[peek.key][0]}</h1>
                </div>
                {preview(peek.key)}
              </div>
            </main>
          </div>
          <div className="thumbnailCaption">
            <Icon name={sections[peek.key][1]} />
            {sections[peek.key][0]}
            <small>{ui("单击打开", "Click to open")}</small>
          </div>
        </div>
      )}
    </>
  );
}
