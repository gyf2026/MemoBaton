const $ = s => document.querySelector(s);
const frame = $("iframe"), cover = $("#cover"), editor = $("#editor"), list = $("#list");
const doc = () => frame.contentDocument;
let notes = [], current, version, busy = false;

// The note service keeps its original session version so older tabs can still save.
const pageVersion = () => doc()?.querySelector('meta[name="review-version"]')?.content || version;
function showVersion() {
  $("code").textContent = pageVersion()?.slice(0, 7) || "";
}
async function sync(change) {
  const response = await fetch("/notes", {
    headers: { "X-Review": "1", "Content-Type": "application/json" },
    method: change ? "POST" : "GET", body: change && JSON.stringify({ ...change, version }),
  });
  if (!response.ok) throw Error(response.status);
  const data = await response.json();
  version = data.version;
  notes = data.notes;
  showVersion();
  $("#all").textContent = "全部意见 " + notes.length;
  cover.replaceChildren();
  draw();
}
sync().catch(() => $("#hint").textContent = "读取失败，请检查本机服务后刷新");

function mode(on) {
  cover.hidden = !on;
  $("#browse").ariaPressed = String(!on);
  $("#annotate").ariaPressed = String(on);
  $("#hint").textContent = on ? "双击任意位置写意见 · 点击编号修改 · 滚轮可用" : "正常操作手机页面，切到批注后双击留言";
  draw();
}
$("#annotate").onclick = () => mode(true);
$("#browse").onclick = () => mode(false);

function selector(node) {
  const parts = [];
  while (node && node.localName !== "html") {
    if (node.id) {
      parts.unshift("#" + CSS.escape(node.id));
      break;
    }
    const index = Array.from(node.parentElement.children).indexOf(node) + 1;
    parts.unshift(node.localName + ":nth-child(" + index + ")");
    node = node.parentElement;
  }
  return parts.join(" > ") || "html";
}
const label = el => (el?.getAttribute("aria-label") || el?.textContent || "").trim().replace(/\s+/g, " ").slice(0, 70);
function state() {
  const d = doc();
  const catalog = d.querySelector("#reviewCatalog");
  if (catalog) return { page: "core-catalog", heading: "配置目录", dialog: null,
    selected: [...catalog.querySelectorAll("details[open]>summary")].map(label) };
  const dialog = [...d.querySelectorAll("dialog[open], [role=dialog]:not(dialog)")].at(-1);
  const scope = dialog || d.querySelector("main") || d.body;
  const page = d.querySelector("#app")?.dataset.page || "入口";
  const heading = label(scope.querySelector("h1,h2,h3"));
  return {
    page,
    heading: !dialog && page === "today" ? "今天" : heading,
    dialog: dialog ? dialog.className + " " + label(dialog.querySelector("h1,h2,h3") || dialog) : null,
    selected: [...scope.querySelectorAll('[aria-pressed=true],[aria-selected=true],details[open]>summary,select')]
      .map(el => label(el.selectedOptions?.[0] || el)),
  };
}
function point(e) {
  const box = frame.getBoundingClientRect();
  const x = e.clientX - box.left, y = e.clientY - box.top;
  return { x, y, node: doc().elementFromPoint(x, y) || doc().body };
}
function scrollParents(node) {
  const parents = [];
  for (let el = node; el; el = el.parentElement) {
    if (el === doc().scrollingElement || /(auto|scroll)/.test(frame.contentWindow.getComputedStyle(el).overflow))
      parents.push(el);
  }
  return parents;
}
cover.onwheel = e => {
  e.preventDefault();
  for (const el of scrollParents(point(e).node)) {
    const { scrollTop, scrollLeft } = el;
    el.scrollBy({ top: e.deltaY, left: e.deltaX, behavior: "instant" });
    if (scrollTop !== el.scrollTop || scrollLeft !== el.scrollLeft) break;
  }
};
cover.ondblclick = e => {
  const { x, y, node } = point(e);
  const r = node.getBoundingClientRect();
  const anchor = {
    ...state(), version: pageVersion(), control: label(node.closest("button,a,label,summary,[role=button]")), route: doc().location.hash, selector: selector(node), element: node.localName,
    classes: node.getAttribute("class"), label: label(node),
    x, y, rx: (x - r.left) / (r.width || 1), ry: (y - r.top) / (r.height || 1),
    viewport: { width: frame.clientWidth, height: frame.clientHeight, dpr: devicePixelRatio },
    scroll: scrollParents(node).map(el => ({ selector: selector(el), top: el.scrollTop, left: el.scrollLeft })),
  };
  // Blank space belonging to a scrolling box has no child to track.
  if (anchor.scroll[0]?.selector === anchor.selector && !node.matches("dialog")) {
    anchor.contentX = x - r.left + node.scrollLeft;
    anchor.contentY = y - r.top + node.scrollTop;
  }
  edit({ anchor }, e);
};

function draw() {
  if (cover.hidden || !doc()?.body) return;
  const s = state();
  for (const note of notes) {
    const a = note.anchor;
    let pin = cover.querySelector('[data-id="' + note.id + '"]');
    if (pin) pin.hidden = true;
    if (!Object.keys(s).every(k => JSON.stringify(s[k]) === JSON.stringify(a[k]))) continue;
    const el = doc().querySelector(a.selector);
    if (!el || el.localName !== a.element) continue;
    const r = el.getBoundingClientRect();
    const x = r.left + (a.contentX == null ? a.rx * r.width : a.contentX - el.scrollLeft);
    const y = r.top + (a.contentY == null ? a.ry * r.height : a.contentY - el.scrollTop);
    if (!r.width || !r.height || doc().elementFromPoint(x, y) !== el) continue;
    if (!pin) {
      pin = document.createElement("button");
      pin.className = "pin";
      pin.dataset.id = note.id;
      pin.textContent = note.id;
      pin.title = note.text;
      pin.onclick = e => edit(note, e);
      cover.append(pin);
    }
    pin.hidden = false;
    pin.style.left = Math.max(13, Math.min(frame.clientWidth - 13, x)) + "px";
    pin.style.top = Math.max(13, Math.min(frame.clientHeight - 13, y)) + "px";
  }
}
function observe() {
  showVersion();
  doc().addEventListener("scroll", draw, true);
  new MutationObserver(draw).observe(doc().body, { subtree: true, attributes: true, childList: true, characterData: true });
  draw();
};
frame.onload = observe;
if (doc()?.readyState === "complete") observe();
new ResizeObserver(draw).observe(frame);

function edit(note, e) {
  current = note;
  $("#editor strong").textContent = (note.id ? "#" + note.id : "新意见") + " · " + note.anchor.page;
  $("#remove").hidden = !note.id;
  $("textarea").value = note.text || "";
  $("output").textContent = "";
  editor.showModal();
  const top = e.clientY + editor.offsetHeight + 24 < innerHeight ? e.clientY + 16 : e.clientY - editor.offsetHeight - 16;
  editor.style.left = Math.max(8, Math.min(innerWidth - editor.offsetWidth - 8, e.clientX - 80)) + "px";
  editor.style.top = Math.max(8, top) + "px";
  $("textarea").focus();
}
async function save(remove) {
  const text = $("textarea").value.trim();
  if (busy || (!remove && !text)) return;
  busy = true;
  try {
    await sync({ id: current.id, anchor: current.anchor, text, remove });
    editor.close();
  } catch {
    $("output").textContent = "写入失败，请检查本机服务";
  } finally {
    busy = false;
  }
}
$("#remove").onclick = () => confirm("删除这条意见？") && save(true);
$("#cancel").onclick = () => editor.close();
$(".save").onclick = () => save(false);
$("#list button").onclick = () => list.close();
$("#all").onclick = () => {
  $("#entries").textContent = notes.length ? "" : "暂无意见。切到批注模式后双击手机画面。";
  for (const note of notes.slice().reverse()) {
    const row = document.createElement("button");
    row.textContent = `#${note.id} · ${note.anchor.page} · ${note.anchor.heading} · ${(note.anchor.version || note.version).slice(0, 7)}\n${note.text}`;
    row.onclick = e => { list.close(); edit(note, e); };
    $("#entries").append(row);
  }
  list.showModal();
};

$("#catalog").onclick = () => {
  mode(false);
  frame.contentWindow.toggleCatalog?.();
};
