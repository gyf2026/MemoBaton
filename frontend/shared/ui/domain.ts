import { ui, english } from "../../shared/src/ui.ts";
import { isAgentGrant } from "../../shared/src/sessions.ts";
import { backendAddressKind } from "../../shared/src/adapters.ts";
import { speechRecognitionState } from "../../shared/src/speech.ts";
import type {
  GuidedSettings,
  LlmStatusResponse,
  PluginInfo,
  ProjectRecord,
  ProjectSessionItem,
  ResourceListResponse,
  ResourcePackRecord,
  TodoItem,
  TokenRecord,
} from "../../shared/src/types.ts";
import {
  cleanSessionTitle,
  sessionFilterKey,
} from "../../shared/src/sessions.ts";

export function sceneLabel(scene: unknown): string {
  if (typeof scene !== "string") return "";
  switch (scene.trim().toLowerCase()) {
    case "work":
    case "工作交流":
      return ui("工作交流", "Work");
    case "meeting":
    case "会议":
      return ui("会议", "Meeting");
    case "chat":
    case "闲聊":
      return ui("闲聊", "Chat");
    case "family":
    case "家庭":
      return ui("家庭", "Family");
    case "dispute":
    case "争论":
      return ui("争论", "Dispute");
    default:
      return "";
  }
}

export function isLocalHubTarget(
  target: { mode?: string; baseUrl?: string },
  mobile: boolean,
): boolean {
  if (mobile) return false;
  return target.mode === "local" || (!!target.baseUrl && backendAddressKind(target.baseUrl) === "loopback");
}

export function sessionTitle(row: ProjectSessionItem) {
  return (
    cleanSessionTitle(row.title, row.session_id) ||
    row.first_user_preview ||
    row.latest_user_preview ||
    row.topic ||
    (row.session_id ? ui("未命名会话", "Untitled session") : ui("独立记录", "Standalone record"))
  );
}
export function sessionsFor(items: ProjectSessionItem[], agent: string) {
  const rows = new Map<string, ProjectSessionItem>();
  for (const row of items)
    if (!agent || row.agent === agent) {
      const key = row.session_id
        ? sessionFilterKey(row.agent, row.session_id)
        : JSON.stringify([row.agent, row.material_id || row.latest_material_id || ""]);
      if (!rows.has(key)) rows.set(key, row);
    }
  return [...rows.values()];
}
export function progressLines(summary: unknown, todos: TodoItem[]) {
  const key = (s: string) =>
    s
      .replace(/^[\s*•\-☐✓]+/u, "")
      .replace(/[\s。.!！]+$/u, "")
      .trim();
  const seen = new Set(todos.map((t) => key(t.title)));
  if (!Array.isArray(summary)) return [];
  return summary.filter((v): v is string => {
    if (typeof v !== "string" || !key(v) || seen.has(key(v))) return false;
    seen.add(key(v));
    return true;
  });
}
export type Activity = {
  token_id: number;
  connection_seen?: boolean;
  authorized: boolean;
  observed?: Record<string, string | null>;
};
export function accessState(token: TokenRecord, rows: Activity[]) {
  const row = rows.find((r) => r.token_id === token.id);
  const authorized =
    !token.revoked_at && token.scopes.length > 0 && row?.authorized === true;
  return {
    authorized,
    revoked: Boolean(token.revoked_at),
    last: row?.observed?.last_connected || null,
    observed: row?.observed,
  };
}
export const LAN_WARNING = ui("HTTP 会明文传输令牌和记忆内容，仅限可信局域网使用。", "HTTP sends tokens and memories in plain text. Use only on trusted local networks.");

export function endpoint(raw: string, remoteOnly = false) {
  const u = new URL(raw);
  const kind = backendAddressKind(raw);
  const local = kind === "loopback";
  if (
    !kind ||
    // The model endpoint policy is unchanged. Only advertised service URLs allow LAN HTTP.
    (remoteOnly ? local : kind === "lan-http")
  )
    throw Error(ui("地址无效", "Invalid address"));
  return { url: u.href.replace(/\/+$/, ""), local };
}
export function advertised(urls: string[]) {
  return [
    ...new Set(
      urls.flatMap((raw) => {
        try {
          const { url } = endpoint(raw, true);
          return [url.endsWith("/mcp") ? url : url + "/mcp"];
        } catch {
          return [];
        }
      }),
    ),
  ];
}
export type Model = { url: string; provider: string; model: string };
export function canonicalLlmEndpointUrl(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "";
  try {
    const u = new URL(trimmed);
    const path = u.pathname.replace(/\/+$/, "");
    return `${u.origin.toLowerCase()}${path}${u.search}`;
  } catch {
    return trimmed.replace(/\/+$/, "");
  }
}
export function sameLlmEndpoint(
  aProvider: string,
  aUrl: string,
  bProvider: string,
  bUrl: string,
): boolean {
  const pa = aProvider.trim().toLowerCase();
  const pb = bProvider.trim().toLowerCase();
  const ua = canonicalLlmEndpointUrl(aUrl);
  const ub = canonicalLlmEndpointUrl(bUrl);
  return Boolean(pa && pb && pa === pb && ua && ub && ua === ub);
}
export function approvalKey(input: Model) {
  return JSON.stringify([input.provider, endpoint(input.url).url, input.model]);
}

export function recentRows(
  projects: ProjectSessionItem[],
  other: ProjectSessionItem[],
) {
  const when = (r: ProjectSessionItem) =>
    Date.parse(r.occurred_at || r.received_at || "") || 0;
  return [...projects, ...other].sort((a, b) => when(b) - when(a)).slice(0, 5);
}

function tokenBaseLabel(token: TokenRecord): string {
  const primary = (token.display_name || token.name || "").trim();
  const client = (token.client || "").trim();
  if (!primary) return client || (english ? `Client #${token.id}` : `客户端 #${token.id}`);
  if (
    client &&
    client.toLowerCase() !== primary.toLowerCase() &&
    !primary.toLowerCase().includes(client.toLowerCase())
  ) {
    return `${primary} (${client})`;
  }
  return primary;
}

export function sourceLabel(
  source: string | undefined | null,
  tokens: TokenRecord[] = [],
): string {
  const raw = (source || "").trim();
  if (!raw) return "";
  if (raw === "local") return ui("本机", "This device");
  if (raw === "owner") return ui("本人", "Me");
  if (raw === "mic") return ui("录音", "Recording");
  if (raw.startsWith("remote:")) {
    const rest = raw.slice("remote:".length);
    const colon = rest.indexOf(":");
    const src = colon >= 0 ? rest.slice(colon + 1) : rest;
    const inner =
      src === "local" || src === "owner" || src === "mic"
        ? sourceLabel(src, [])
        : src.startsWith("agent:")
          ? (english ? `Client #${src.slice("agent:".length)}` : `客户端 #${src.slice("agent:".length)}`)
          : src || rest;
    return (english ? `Remote · ${inner}` : `远端 · ${inner}`);
  }
  if (raw.startsWith("agent:")) {
    const idStr = raw.slice("agent:".length);
    const token = tokens.find((t) => String(t.id) === idStr);
    if (!token) return (english ? `Client #${idStr}` : `客户端 #${idStr}`);
    const label = tokenBaseLabel(token);
    const dupCount = tokens.filter((t) => tokenBaseLabel(t) === label).length;
    return dupCount > 1 ? `${label} (#${token.id})` : label;
  }
  const deviceToken = tokens.find((t) => t.name === raw);
  if (deviceToken) {
    const display = (deviceToken.display_name || "").trim();
    if (display) return display;
  }
  return raw;
}

function pad2(n: number): string {
  return String(n).padStart(2, "0");
}

export function formatLocalTime(
  iso?: string | null,
  opts?: { compact?: boolean; now?: Date },
): string {
  const raw = (iso || "").trim();
  if (!raw) return "";
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return raw;
  const now = opts?.now ?? new Date();
  const sameYear = d.getFullYear() === now.getFullYear();
  const sameDay =
    sameYear && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
  const hm = `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
  if (sameDay) return opts?.compact ? hm : (english ? `Today ${hm}` : `今天 ${hm}`);
  const md = `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
  if (sameYear) return `${md} ${hm}`;
  return `${d.getFullYear()}-${md} ${hm}`;
}

export function recordingCaption(m: { id: string; time: string; audio_id?: number }) {
  return [formatLocalTime(m.time), m.audio_id && ui("录音 #", "Recording #") + m.audio_id,
    ui("片段 #", "Clip #") + m.id.replace(/^s:/, "")].filter(Boolean).join(" · ");
}

export function fullLocalTime(iso?: string | null): string {
  const raw = (iso || "").trim();
  if (!raw) return "";
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return raw;
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

export function timeTooltip(
  occurredAt?: string | null,
  receivedAt?: string | null,
): string | undefined {
  const occ = (occurredAt || "").trim();
  const rec = (receivedAt || "").trim();
  if (occ && rec) {
    const tOcc = Date.parse(occ);
    const tRec = Date.parse(rec);
    if (
      !Number.isNaN(tOcc) &&
      !Number.isNaN(tRec) &&
      Math.abs(tOcc - tRec) > 1000
    ) {
      return (english ? `Recorded: ${fullLocalTime(occ)}\nReceived: ${fullLocalTime(rec)}` : `记录时间：${fullLocalTime(occ)}\n接收时间：${fullLocalTime(rec)}`);
    }
  }
  return fullLocalTime(occ || rec) || undefined;
}

export function todoTags(
  todo: TodoItem,
  projects: ProjectRecord[],
  tokens: TokenRecord[] = [],
): string[] {
  const tags: string[] = [];
  const pid = (todo.project_id || "").trim();
  if (pid) {
    const proj = projects.find((p) => p.id === pid);
    tags.push(proj?.display_name || pid);
  } else {
    tags.push(ui("全局", "Global"));
  }
  const src = (todo.source || "").trim();
  if (src && src !== "local") {
    const label = sourceLabel(src, tokens);
    if (label && !tags.includes(label)) tags.push(label);
  }
  return tags;
}

export function llmBadge(s: LlmStatusResponse): { text: string; tone: string } {
  if (s.state === "corrupt") return { text: ui("配置异常", "Configuration error"), tone: "is-warn" };
  if (s.state === "disabled") return { text: ui("已停用", "Disabled"), tone: "is-off" };
  if (!s.configured || s.state === "unset")
    return { text: ui("未配置", "Not configured"), tone: "is-off" };
  if (!s.enabled) {
    return s.requires_consent && !s.consent
      ? { text: ui("待外发授权", "Sharing approval needed"), tone: "is-warn" }
      : { text: ui("未生效", "Inactive"), tone: "is-warn" };
  }
  return s.is_local
    ? { text: ui("已启用（本机处理）", "Enabled (local)"), tone: "is-active" }
    : { text: ui("已启用（外部云端处理）", "Enabled (cloud)"), tone: "is-active" };
}

export type PermissionPreset = "upload" | "read" | "both";

export const PERMISSION_PRESETS: Array<{
  id: PermissionPreset;
  label: string;
  desc: string;
  scopes: string[];
}> = [
  {
    id: "upload",
    label: ui("仅上传", "Upload only"),
    desc: ui("只上报对话和待办，不能回读历史", "Submit conversations and tasks without reading history"),
    scopes: ["memory:write", "commitments:write"],
  },
  {
    id: "read",
    label: ui("仅查询", "Read only"),
    desc: ui("只读取记忆、原文和待办，不能写入", "Read memories, original text and tasks without writing"),
    scopes: ["memory:read", "commitments:read"],
  },
  {
    id: "both",
    label: ui("双向（推荐）", "Two-way (recommended)"),
    desc: ui("可上报也可回读，方便跨 Agent 接力", "Read and submit data to continue work across agents"),
    scopes: [
      "memory:read",
      "memory:write",
      "commitments:read",
      "commitments:write",
    ],
  },
];

export const CROSS_SOURCE_SCOPE = "memory:cross_source";

export const ADVANCED_SCOPES: Array<{ id: string; label: string }> = [
  { id: "memory:read", label: ui("读取记忆", "Read memories") },
  { id: "memory:write", label: ui("写入记忆", "Write memories") },
  { id: "transcript:read", label: ui("读取转写文字（不含原音）", "Read transcripts (no audio)") },
  { id: "commitments:read", label: ui("读取待办", "Read tasks") },
  { id: "commitments:write", label: ui("写入待办", "Write tasks") },
  { id: "review:manage", label: ui("审核与整理", "Review and organize") },
  { id: "delete:own", label: ui("删除自有记录", "Delete own records") },
  { id: "system:read", label: ui("查看系统状态", "View system status") },
  { id: CROSS_SOURCE_SCOPE, label: ui("跨来源读取非项目对话", "Read non-project conversations across sources") },
];

export function parseAllowedSources(raw: string): string[] | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const list = [
    ...new Set(
      trimmed
        .split(/[,，\s]+/)
        .map((s) => s.trim())
        .filter(Boolean),
    ),
  ];
  return list.length > 0 ? list : null;
}

export function formatAllowedSources(sources?: string[] | null): string {
  return Array.isArray(sources) ? sources.join(", ") : "";
}

export type EffectiveVisibilityKind =
  | "owner_all"
  | "cross_source"
  | "allowed_sources"
  | "projects_and_own"
  | "own_only"
  | "none";

export interface VisibilitySummary {
  kind: EffectiveVisibilityKind;
  tone: "is-active" | "is-warn" | "is-off";
  title: string;
  detail: string;
}

export function describeTokenVisibility(params: {
  scopes: string[];
  allowedSources?: string[] | null;
  projects?: ProjectRecord[];
  tokenId?: number;
}): VisibilitySummary {
  const { baseScopes, projectIds, isAdmin } = splitTokenScopes(params.scopes);
  const projectLabel = (id: string) =>
    params.projects?.find((p) => p.id === id)?.display_name || id;
  const sources = params.allowedSources;
  const hasExplicitSources = Array.isArray(sources);
  const sourcesText = hasExplicitSources ? sources.join("、") : "";
  const ownSource = params.tokenId !== undefined ? `agent:${params.tokenId}` : null;

  if (baseScopes.includes("owner") || isAdmin) {
    return {
      kind: "owner_all",
      tone: "is-warn",
      title: ui("Owner 完全访问", "Full owner access"),
      detail: ui("可读取并管理全部项目与所有来源的非项目对话。", "Read and manage all projects and non-project conversations across sources."),
    };
  }

  const canRead =
    baseScopes.includes("memory:read") ||
    baseScopes.includes("read") ||
    baseScopes.includes("project:read") ||
    baseScopes.includes("commitments:read") ||
    baseScopes.includes("activity:read") ||
    baseScopes.includes("profile:read");
  if (!canRead) {
    if (baseScopes.includes("transcript:read") && !projectIds.length && (!hasExplicitSources || sources.length)) {
      return {
        kind: "none",
        tone: "is-warn",
        title: ui("无对话读取权限", "No conversation access"),
        detail: ui("可读取获准来源的转写文字，不含录音原音。", "Read transcripts from allowed sources without audio."),
      };
    }
    return {
      kind: "none",
      tone: "is-off",
      title: ui("无读取权限", "No read access"),
      detail: hasExplicitSources
        ? (english ? `Write or query tasks only as separately granted. Sources: ${sourcesText || ui("空（拒绝全部来源）", "None (all denied)")}.` : `仅按其他授权写入或查询待办；来源限制：${sourcesText || ui("空（拒绝全部来源）", "None (all denied)")}。`)
        : ui("不可读取记忆、转写原文或非项目对话。", "Cannot read memories, transcripts or non-project conversations."),
    };
  }

  if (hasExplicitSources && sources.length === 0) {
    return {
      kind: "none",
      tone: "is-warn",
      title: ui("来源白名单为空（不返回数据）", "Empty source list (no data)"),
      detail: ui("已显式设置空来源限制，列表、原文和检索不会返回任何来源记录。", "The source list is explicitly empty. Lists, original text and searches return no source records."),
    };
  }

  const hasCrossSource = baseScopes.includes(CROSS_SOURCE_SCOPE);
  if (projectIds.length > 0) {
    const names = projectIds.map(projectLabel).join("、");
    if (hasCrossSource && baseScopes.includes("agent:shared")) {
      return {
        kind: "cross_source",
        tone: "is-active",
        title: ui("指定项目及非项目对话", "Granted projects and non-project conversations"),
        detail: names + " · " + (sourcesText || ui("全部来源", "All sources")),
      };
    }
    if (hasExplicitSources) {
      const includesOwn = ownSource ? sources.includes(ownSource) : true;
      if (!includesOwn) {
        return {
          kind: "none",
          tone: "is-warn",
          title: (english ? `Selected projects (${projectIds.length}) · No other conversations` : `指定项目（${projectIds.length} 个）· 无非项目读取`),
          detail: (english ? `Allowed sources (${sourcesText}) exclude this identity (${ownSource}). No non-project conversations. Project access (${names}) is also filtered by source.` : `来源白名单「${sourcesText}」不含本身份（${ownSource}），不可读取非项目对话；项目「${names}」仍按来源限制过滤。`),
        };
      }
      return {
        kind: "projects_and_own",
        tone: "is-active",
        title: (english ? `Selected projects (${projectIds.length}) · Limited sources` : `指定项目（${projectIds.length} 个）· 限定来源`),
        detail: (english ? `Read projects (${names}) and own non-project conversations only from ${sourcesText}.` : `仅读取项目「${names}」及本身份非项目对话，且来源限定为：${sourcesText}。`),
      };
    }
    return {
      kind: "projects_and_own",
      tone: "is-active",
      title: (english ? `Selected projects (${projectIds.length}) · Own source only` : `指定项目（${projectIds.length} 个）· 不跨来源`),
      detail: (english ? `Read projects (${names}) and own non-project conversations only. ${hasCrossSource ? ui("（注意：已勾选跨来源权限，但因存在项目限制，清空全部项目后才会跨来源生效）", "Cross-source access takes effect only after clearing all project restrictions.") : ""}` : `读取项目「${names}」及本身份自己的非项目对话；不会跨来源读取其他身份的非项目对话。${hasCrossSource ? ui("（注意：已勾选跨来源权限，但因存在项目限制，清空全部项目后才会跨来源生效）", "Cross-source access takes effect only after clearing all project restrictions.") : ""}`),
    };
  }

  if (hasExplicitSources) {
    const onlySelf = ownSource !== null && sources.length === 1 && sources[0] === ownSource;
    if (onlySelf) {
      return {
        kind: "own_only",
        tone: "is-off",
        title: ui("仅本人非项目对话（来源已限定为自己）", "Own non-project conversations only (own source)"),
        detail: (english ? `Allowed sources include only this identity (${ownSource}). Other non-project conversations are excluded.` : `来源白名单仅包含本身份（${ownSource}），不会读取其他来源的非项目对话。`),
      };
    }
    if (hasCrossSource) {
      return {
        kind: "allowed_sources",
        tone: "is-warn",
        title: ui("按显式来源白名单跨来源读取非项目对话", "Non-project conversations from listed sources"),
        detail: (english ? `${CROSS_SOURCE_SCOPE} enabled. Only non-project conversations from these sources are included: ${sourcesText}.` : `已开启 ${CROSS_SOURCE_SCOPE} 且显式设置来源白名单「${sourcesText}」，仅读取该白名单内的非项目对话。`),
      };
    }
    if (ownSource !== null && !sources.includes(ownSource)) {
      return {
        kind: "none",
        tone: "is-warn",
        title: ui("无非项目对话读取（来源白名单不含本人）", "No non-project access (own source excluded)"),
        detail: (english ? `${CROSS_SOURCE_SCOPE} disabled and allowed sources (${sourcesText}) exclude this identity (${ownSource}). No non-project access.` : `未开启 ${CROSS_SOURCE_SCOPE}，且来源白名单「${sourcesText}」不含本身份（${ownSource}），因此不可读取非项目对话。`),
      };
    }
    return {
      kind: "own_only",
      tone: "is-off",
      title: ui("仅本人非项目对话（来源白名单仅收窄范围）", "Own non-project conversations only (filtered)"),
      detail:
        ui("未开启 memory:cross_source，allowed_sources 仅收窄本身份可见范围，不会扩大到其他来源。", "Without memory:cross_source, allowed_sources can only narrow access to this identity’s records."),
    };
  }

  if (hasCrossSource) {
    return {
      kind: "cross_source",
      tone: "is-warn",
      title: ui("跨来源读取全部非项目对话", "All non-project conversations across sources"),
      detail: (english ? `${CROSS_SOURCE_SCOPE} enabled without source limits. Includes non-project conversations from all sources.` : `已显式开启 ${CROSS_SOURCE_SCOPE} 且未限定来源，可读取所有来源的非项目对话。`),
    };
  }

  return {
    kind: "own_only",
    tone: "is-off",
    title: ui("仅本人非项目对话（不跨来源）", "Own non-project conversations only"),
    detail:
      ui("未勾选项目且未开启跨来源读取：仅能读取本身份自己上报的非项目对话，不会扩大到其他来源。", "No projects or cross-source access selected. Only own non-project submissions are visible."),
  };
}

export function splitTokenScopes(scopes: string[]): {
  baseScopes: string[];
  projectIds: string[];
  isAdmin: boolean;
} {
  const baseScopes: string[] = [];
  const projectIds: string[] = [];
  let isAdmin = false;
  for (const s of scopes) {
    if (s.startsWith("project:") && s !== "project:read" && s !== "project:write") {
      const pid = s.slice("project:".length);
      if (pid && !projectIds.includes(pid)) projectIds.push(pid);
    } else {
      if (!baseScopes.includes(s)) baseScopes.push(s);
      if (s === "admin" || s === "owner") isAdmin = true;
    }
  }
  return { baseScopes, projectIds, isAdmin };
}

export function composeTokenScopes(
  baseScopes: string[],
  projectIds: string[],
): string[] {
  const cleanBase = [...new Set(baseScopes.map((s) => s.trim()).filter(Boolean))];
  const isAdmin = cleanBase.includes("admin") || cleanBase.includes("owner");
  if (isAdmin) return cleanBase;
  const cleanProjects = [
    ...new Set(projectIds.map((id) => id.trim()).filter(Boolean)),
  ].map((id) => `project:${id}`);
  return [...cleanBase, ...cleanProjects];
}

export function detectPreset(baseScopes: string[]): PermissionPreset | "custom" {
  const set = new Set(baseScopes);
  if (set.has("admin") || set.has("owner")) {
    return "custom";
  }
  for (const p of PERMISSION_PRESETS) {
    if (
      p.scopes.length === set.size &&
      p.scopes.every((s) => set.has(s))
    ) {
      return p.id;
    }
  }
  return "custom";
}

export function onboardingPrompt(params: {
  name: string;
  clientLabel: string;
  isSkill: boolean;
  url: string;
  token?: string;
  guidance?: string;
  stdio?: boolean;
}): string {
  const id = JSON.stringify(params.name || "agent");
  const credential = params.token || "<MEMOBATON_TOKEN>";
  const protocol = params.isSkill ? "HTTP Skill" : params.stdio ? "MCP (stdio)" : "MCP (Streamable HTTP)";
  const setup = [
    ui(`请为 ${params.clientLabel} 配置 MemoBaton ${protocol} 接入点 ${params.url}`,
       `Configure MemoBaton ${protocol} for ${params.clientLabel} at ${params.url}`),
    params.stdio ? `MEMOBATON_TOKEN=${credential}` : `Authorization: Bearer ${credential}`,
    params.token
      ? ui("仅交给可信客户端。请将令牌存入密钥管理器。不要回显、记录或上报令牌及本条配置消息。", "Only use a trusted client. Store the token in client secrets. Never echo, log or report the token or this setup message.")
      : params.stdio ? ui("在客户端密钥设置中填写 MEMOBATON_TOKEN，再重启客户端。", "Set MEMOBATON_TOKEN in client secrets and restart.")
      : ui("在客户端密钥设置中用单独复制的令牌替换占位符，只保留一个 Bearer 前缀。保存并启用后再验证。不要在聊天中索要令牌。",
           "Replace the placeholder in client secrets with the separately copied token. Keep one Bearer prefix. Save and enable before verification. Never request tokens in chat."),
  ].join("\n");
  if (params.isSkill) {
    return [
      setup,
      (english ? `1. Call POST ${params.url}/tools/get_my_permissions with {"lang":"en"} on initial setup and policy updates, confirm principal ${id}, and apply active sync_policy directly without re-asking before calling ack_sync_status.` : `1. 首次连接及收到策略更新提示时调用 POST ${params.url}/tools/get_my_permissions（请求体 {"lang":"zh"}），确认 principal 为 ${id} 并直接按服务端下发的 sync_policy 执行定时配置、历史补报与关键节点上报，完成后调用 ack_sync_status 回执，无需二次确认；不要写入测试对话。`),
      ui("2. 后续遇到 _memobaton_update、403 或权限变更提示时自动刷新并按新策略执行。", "2. Automatically refresh and apply updated policies whenever _memobaton_update, a 403, or policy changes appear."),
      params.guidance || ui("3. 按类别直接上报 turn.user 与公开 turn.reply，并附简短 session_title：项目工作传 project_id（和/或 repo、workspace_path），仅通用闲聊省略它们；具体密钥脱敏为 [REDACTED]，不要因提到配置或报错跳过整段会话。", "3. Report turn.user and public turn.reply by category with a short session_title: pass project_id (and/or repo, workspace_path) for project work and omit only for general chats. Redact concrete secrets as [REDACTED] instead of skipping whole sessions."),
    ].join("\n");
  }
  return [
    setup,
    (english ? `1. Call get_my_permissions(lang="en") on initial setup and whenever initialize or _memobaton_update reports updates, confirm principal ${id}, and apply active sync_policy directly without re-asking before calling ack_sync_status.` : `1. 首次连接及每次收到 initialize 或 _memobaton_update 更新提示时调用 get_my_permissions(lang="zh")，确认 principal 为 ${id} 并直接按服务端下发的 sync_policy 执行定时配置、历史补报与关键节点上报，完成后调用 ack_sync_status 回执，无需二次确认；不要写入测试对话。`),
    ui("2. 后续遇到 _memobaton_update、403 或权限变更提示时自动刷新并按新策略执行。", "2. Automatically refresh and apply updated policies whenever _memobaton_update, a 403, or policy changes appear."),
    params.guidance || ui("3. 按类别直接上报 turn.user 与公开 turn.reply，并附简短 session_title：项目工作传 project_id（和/或 repo、workspace_path），仅通用闲聊省略它们；具体密钥脱敏为 [REDACTED]，不要因提到配置或报错跳过整段会话。", "3. Report turn.user and public turn.reply by category with a short session_title: pass project_id (and/or repo, workspace_path) for project work and omit only for general chats. Redact concrete secrets as [REDACTED] instead of skipping whole sessions."),
  ].join("\n");
}

export const LLM_PRESETS: Array<{
  label: string;
  provider: string;
  url: string;
  model: string;
}> = [
  {
    label: ui("Ollama 本机", "Local Ollama"),
    provider: "ollama",
    url: "http://127.0.0.1:11434/v1",
    model: "qwen2.5:7b",
  },
  {
    label: ui("LM Studio 本机", "Local LM Studio"),
    provider: "lmstudio",
    url: "http://127.0.0.1:1234/v1",
    model: "local-model",
  },
  { label: "OpenRouter", provider: "openrouter", url: "https://openrouter.ai/api/v1", model: "" },
  { label: ui("智谱", "Zhipu"), provider: "glm", url: "https://open.bigmodel.cn/api/paas/v4", model: "" },
  { label: "MiniMax", provider: "minimax", url: "https://api.minimax.cn/v1", model: "" },
  {
    label: "DeepSeek",
    provider: "deepseek",
    url: "https://api.deepseek.com/v1",
    model: "deepseek-chat",
  },
  {
    label: "OpenAI",
    provider: "openai",
    url: "https://api.openai.com/v1",
    model: "gpt-4o-mini",
  },
];

export function groupByLocalDay<T extends { time?: string }>(
  items: T[],
  now = new Date(),
): Array<{ day: string; label: string; items: T[] }> {
  const buckets = new Map<string, { sortKey: number; label: string; items: Array<{ ts: number; item: T }> }>();
  const todayKey = `${now.getFullYear()}-${pad2(now.getMonth() + 1)}-${pad2(now.getDate())}`;
  for (const item of items) {
    const raw = (item.time || "").trim();
    const d = raw ? new Date(raw) : null;
    const valid = d && !Number.isNaN(d.getTime());
    const key = valid
      ? `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`
      : "unknown";
    const label = !valid
      ? ui("未知日期", "Unknown date")
      : key === todayKey
        ? (english ? `Today (${pad2(d.getMonth() + 1)}-${pad2(d.getDate())})` : `今天（${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}）`)
        : d.getFullYear() === now.getFullYear()
          ? `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`
          : key;
    const ts = valid ? d.getTime() : 0;
    let b = buckets.get(key);
    if (!b) {
      b = { sortKey: valid ? new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() : 0, label, items: [] };
      buckets.set(key, b);
    }
    b.items.push({ ts, item });
  }
  return [...buckets.entries()]
    .sort((a, b) => b[1].sortKey - a[1].sortKey)
    .map(([day, b]) => ({
      day,
      label: b.label,
      // R5/R12: oldest-on-top within each day for natural chronological reading.
      items: b.items.sort((x, y) => x.ts - y.ts).map((x) => x.item),
    }));
}

function pinStorageKey(instanceId?: string | null): string {
  return `memobaton:pinned:${instanceId || "default"}`;
}

function legacyPinStorageKey(instanceId?: string | null): string {
  return `memophin:pinned:${instanceId || "default"}`;
}

export function loadPinnedProjects(instanceId?: string | null): string[] {
  try {
    const raw =
      globalThis.localStorage?.getItem(pinStorageKey(instanceId)) ??
      globalThis.localStorage?.getItem(legacyPinStorageKey(instanceId));
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed.filter((x): x is string => typeof x === "string") : [];
  } catch {
    return [];
  }
}

export function savePinnedProjects(
  instanceId: string | null | undefined,
  ids: string[],
): void {
  try {
    globalThis.localStorage?.setItem(
      pinStorageKey(instanceId),
      JSON.stringify([...new Set(ids)]),
    );
  } catch {
    // Ignore storage errors (e.g. private browsing / quota).
  }
}

export function normalizeResourcePacks(
  data: Pick<ResourceListResponse, "packs" | "items" | "pointers" | "refs">,
): ResourcePackRecord[] {
  if (Array.isArray(data.items) && data.items.length > 0) return data.items;
  const rawPacks = Array.isArray(data.packs) ? data.packs : [];

  // Index pointers by `id` (live Rust shape is `Vec<ResourcePointerRecord>`).
  const pointerById = new Map<
    string,
    { active_version?: string | null; previous_version?: string | null }
  >();
  if (Array.isArray(data.pointers)) {
    for (const ptr of data.pointers) {
      if (ptr && typeof ptr.id === "string") {
        pointerById.set(ptr.id, {
          active_version: ptr.active_version ?? null,
          previous_version: ptr.previous_version ?? null,
        });
      }
    }
  } else if (data.pointers && typeof data.pointers === "object") {
    for (const [id, ptr] of Object.entries(data.pointers)) {
      pointerById.set(id, {
        active_version: ptr?.active_version ?? null,
        previous_version: ptr?.previous_version ?? null,
      });
    }
  }

  // Index refs by `(resource_id, version)` (live Rust shape is `Vec<ResourceRefRecord>`).
  const refsByPackVersion = new Map<string, string[]>();
  const refsByPackId = new Map<string, string[]>();
  if (Array.isArray(data.refs)) {
    for (const r of data.refs) {
      if (!r || typeof r.resource_id !== "string" || typeof r.version !== "string") {
        continue;
      }
      const key = `${r.resource_id}::${r.version}`;
      const list = refsByPackVersion.get(key) || [];
      list.push(r.consumer_id || "consumer");
      refsByPackVersion.set(key, list);

      const idList = refsByPackId.get(r.resource_id) || [];
      if (!idList.includes(r.version)) idList.push(r.version);
      refsByPackId.set(r.resource_id, idList);
    }
  } else if (data.refs && typeof data.refs === "object") {
    for (const [id, versions] of Object.entries(data.refs)) {
      if (!Array.isArray(versions)) continue;
      refsByPackId.set(id, versions);
      for (const ver of versions) {
        const key = `${id}::${ver}`;
        refsByPackVersion.set(key, ["consumer"]);
      }
    }
  }

  const grouped = new Map<string, ResourcePackRecord>();
  for (const p of rawPacks) {
    const ptr = pointerById.get(p.id);
    const activeVersion = p.active_version ?? ptr?.active_version ?? null;
    const previousVersion = p.previous_version ?? ptr?.previous_version ?? null;
    const refVersions = refsByPackId.get(p.id) || p.references || [];

    let entry = grouped.get(p.id);
    if (!entry) {
      entry = {
        id: p.id,
        label: p.label || p.id,
        kind: p.kind,
        engine: p.engine,
        bundled: p.bundled,
        enabled: p.enabled,
        ready: p.ready ?? Boolean(activeVersion),
        loaded: p.loaded,
        running: p.running,
        missing_model: p.missing_model,
        state: p.state,
        active_version: activeVersion,
        previous_version: previousVersion,
        last_error: p.last_error,
        references: refVersions,
        versions: Array.isArray(p.versions) ? [...p.versions] : [],
      };
      grouped.set(p.id, entry);
    }

    if (p.version && !entry.versions?.some((v) => v.version === p.version)) {
      const refConsumers = refsByPackVersion.get(`${p.id}::${p.version}`) || [];
      const isActive = activeVersion === p.version;
      const isPrevious = previousVersion === p.version;
      const inUse = isActive || refConsumers.length > 0;
      entry.versions = [
        ...(entry.versions || []),
        {
          version: p.version,
          kind: p.kind,
          engine: p.engine,
          platform: p.platform,
          size_bytes: p.size_bytes,
          sha256: p.sha256,
          active: isActive,
          previous: isPrevious,
          in_use: inUse,
        },
      ];
    }
  }
  return [...grouped.values()];
}

export function resolveAllowedSourcesDraft(
  text: string,
  denyAll: boolean,
): string[] | null {
  if (denyAll) return [];
  return parseAllowedSources(text);
}

// ---------------------------------------------------------------------------
// Guided-use & R12 pure helpers
// ---------------------------------------------------------------------------

export const DEFAULT_GUIDED_SETTINGS: GuidedSettings = {
  auto_organize: true,
  item_wait_minutes: 5,
  voice_silence_secs: 180,
  audio_retention_days: 30,
  people_scope: {
    todos: true,
    voice_organize: true,
    watchlist: true,
  },
};

export function parseSegmentNumericId(id: string | number | null | undefined): number | null {
  if (typeof id === "number" && Number.isInteger(id) && id > 0) return id;
  if (typeof id !== "string") return null;
  const trimmed = id.trim();
  const match = /^(?:s:)?(\d+)$/.exec(trimmed);
  if (!match) return null;
  const n = Number(match[1]);
  return Number.isSafeInteger(n) && n > 0 ? n : null;
}

export function isCompletedProgressLine(line: string, doneTodos: TodoItem[] = []): boolean {
  const trimmed = line.trim();
  if (/^(?:[-*•]\s*)?(?:\[x\]|✓|✔|☑)/i.test(trimmed)) return true;
  if (/^(?:已完成|done[:：])/i.test(trimmed)) return true;
  const norm = (s: string) =>
    s
      .replace(/^[\s*•\-☐✓✔☑\[\]xX]+/u, "")
      .replace(/[\s。.!！]+$/u, "")
      .trim();
  const key = norm(trimmed);
  if (!key) return false;
  return doneTodos.some((t) => norm(t.title) === key);
}

const SCHEDULED_TASK_RE = /^(?:\[?(?:定时任务|cron|schedule|scheduled|自动任务|每日|每周|日报|周报)\]?[:：\s\-]+|task:)/i;

export function groupProjectSessions(
  rows: ProjectSessionItem[],
  now = new Date(),
): {
  scheduled: Array<{ group: string; items: ProjectSessionItem[] }>;
  recent: ProjectSessionItem[];
  historical: Array<{ label: string; items: ProjectSessionItem[] }>;
} {
  const scheduledMap = new Map<string, ProjectSessionItem[]>();
  const recent: ProjectSessionItem[] = [];
  const histMap = new Map<string, ProjectSessionItem[]>();
  const recentCutoff = now.getTime() - 7 * 86400 * 1000;

  for (const r of rows) {
    const title = sessionTitle(r).trim();
    if (SCHEDULED_TASK_RE.test(title) || (r.session_id && /^(?:cron|sched|schedule)[:\-_]/i.test(r.session_id))) {
      const prefix = title.replace(/(\s+\d{4}[-/]\d{2}[-/]\d{2}.*|\s+#\d+)$/, "").trim() || ui("Agent 定时任务", "Scheduled agent task");
      const list = scheduledMap.get(prefix) || [];
      list.push(r);
      scheduledMap.set(prefix, list);
      continue;
    }
    const rawTs = r.occurred_at || r.latest_occurred_at || r.received_at || r.latest_received_at || "";
    const ts = rawTs ? Date.parse(rawTs) : NaN;
    if (!Number.isNaN(ts) && ts < recentCutoff) {
      const d = new Date(ts);
      const label = `${d.getFullYear()}-${pad2(d.getMonth() + 1)}`;
      const list = histMap.get(label) || [];
      list.push(r);
      histMap.set(label, list);
    } else {
      recent.push(r);
    }
  }

  return {
    scheduled: [...scheduledMap.entries()].map(([group, items]) => ({ group, items })),
    recent,
    historical: [...histMap.entries()]
      .sort((a, b) => b[0].localeCompare(a[0]))
      .map(([label, items]) => ({ label, items })),
  };
}

export function formatBytes(bytes?: number | null): string {
  if (typeof bytes !== "number" || !Number.isFinite(bytes) || bytes <= 0) return "—";
  if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
  if (bytes >= 1024 * 1024) return `${Math.round(bytes / (1024 * 1024))} MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${bytes} B`;
}

export function modelSourceStatusLabel(status?: string): string {
  return (
    (
      {
        installed: ui("已安装", "Installed"),
        reusable_local: ui("检测到本地可复用", "Available locally"),
        official_catalog_pending_url: ui("官方目录（待配置签名下载源）", "Official catalog (signed source required)"),
        downloadable: ui("可下载", "Available to download"),
      } as Record<string, string>
    )[status || ""] || status || ui("未知", "Unknown")
  );
}

export function jobStatusLabel(status?: string): string {
  return (
    (
      {
        queued: ui("排队中", "Queued"),
        running: ui("下载/校验中", "Downloading / verifying"),
        succeeded: ui("已就绪", "Ready"),
        failed: ui("失败", "Failed"),
        skipped: ui("已跳过（复用本地）", "Skipped (local copy)"),
        needs_config: ui("待配置下载源或本地模型", "Set a download source or local model"),
      } as Record<string, string>
    )[status || ""] || status || ui("未知", "Unknown")
  );
}

export interface SavedTargetProfile {
  id: string;
  label: string;
  url: string;
  instanceId?: string | null;
  lastUsedAt?: string;
}

export const SAVED_TARGETS_KEY = "memobaton:targets:v1";

export function loadSavedTargets(): SavedTargetProfile[] {
  try {
    const raw = globalThis.localStorage?.getItem(SAVED_TARGETS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(
      (x): x is SavedTargetProfile =>
        Boolean(x) &&
        typeof x.id === "string" &&
        typeof x.label === "string" &&
        typeof x.url === "string",
    );
  } catch {
    return [];
  }
}

export function saveSavedTargets(targets: SavedTargetProfile[]): void {
  try {
    globalThis.localStorage?.setItem(SAVED_TARGETS_KEY, JSON.stringify(targets));
  } catch {
    // Ignore storage quota/privacy errors
  }
}

export function upsertSavedTarget(
  existing: SavedTargetProfile[],
  next: SavedTargetProfile,
): SavedTargetProfile[] {
  const cleanUrl = next.url.replace(/\/+$/, "");
  const entry: SavedTargetProfile = {
    ...next,
    url: cleanUrl,
    lastUsedAt: next.lastUsedAt || new Date().toISOString(),
  };
  const rest = existing.filter((t) => t.id !== entry.id && t.url.replace(/\/+$/, "") !== cleanUrl);
  return [entry, ...rest].slice(0, 12);
}

export function arrayBufferToBase64(buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf);
  let binary = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk));
  }
  return btoa(binary);
}

export function isOrganizeModelReady(llm?: LlmStatusResponse | null): boolean {
  return Boolean(llm && llm.enabled && llm.configured && llm.model?.trim());
}

export function summarizeVoiceStatus(plugins?:Record<string,PluginInfo>|null,lowPower=false) {
  const state=speechRecognitionState(plugins, lowPower);
  const detail=!state.enabled ? ui("已关闭", "Off") : state.paused ? ui("低功耗暂停", "Paused to save power") : state.ready ? ui("已就绪", "Ready")
    : state.asrReady ? ui("转写可用，说话人区分待处理", "Transcription ready, speakers pending") : ui("识别模型尚未就绪", "Speech model not ready");
  return { ...state, tone: !state.enabled ? "off" : state.ready ? "ok" : "warn",
    detail, label: ui("语音识别", "Speech recognition"), needsSetup: !state.ready };
}

export function speakerDisplay(segment:{speaker_label?:string|null;speaker_confirmed?:boolean}){
  const name=segment.speaker_label;
  if(!name?.trim())return {name:ui("说话人待处理", "Speakers pending"),state:""};
  return {name,state:segment.speaker_confirmed===true?ui("人工确认", "Manually confirmed"): ui("自动识别", "Automatic")};
}

export function summarizeOrganizeStatus(
  llm?: LlmStatusResponse | null,
  guided?: GuidedSettings | null,
): { tone: "ok" | "warn" | "off"; label: string; detail: string; needsSetup: boolean } {
  if (!isOrganizeModelReady(llm)) {
    return {
      tone: "warn",
      label: ui("记忆整理", "Memory organization"),
      detail: ui("未配置可用模型", "No model configured"),
      needsSetup: true,
    };
  }
  if (guided?.auto_organize) {
    return {
      tone: "ok",
      label: ui("记忆整理", "Memory organization"),
      detail: (english ? `Running · ${llm!.model}` : `运行中 · ${llm!.model}`),
      needsSetup: false,
    };
  }
  return {
    tone: "warn",
    label: ui("记忆整理", "Memory organization"),
    detail: ui("自动整理未开启", "Auto organization off"),
    needsSetup: true,
  };
}

export function summarizeAgentStatus(
  tokens: TokenRecord[],
  activity: Activity[],
  recentCount = 0,
): {
  tone: "ok" | "warn";
  label: string;
  detail: string;
  count: number;
  needsSetup: boolean;
} {
  const connected = new Set(activity
    .filter(row => row.authorized && (row.connection_seen === true || row.observed?.last_connected))
    .map(row => row.token_id));
  const activeAgents = tokens.filter(t => !t.revoked_at && isAgentGrant(t) && connected.has(t.id));
  const count = activeAgents.length;
  if (count === 0) {
    return {
      tone: "warn",
      label: ui("Agent 交互汇总", "Agent activity"),
      detail: ui("接入 Agent", "Connect an agent to get started"),
      count: 0,
      needsSetup: true,
    };
  }
  return {
    tone: "ok",
    label: ui("Agent 交互汇总", "Agent activity"),
    detail:
      recentCount > 0
        ? (english ? `Connected: ${count} · Last 24h: ${recentCount}` : `已接入 ${count} 个 · 近24h ${recentCount} 条`)
        : (english ? `Agents connected: ${count}` : `已接入 ${count} 个 Agent`),
    count,
    needsSetup: false,
  };
}

export function localDayKey(iso?: string | null): string | null {
  if (!iso) return null;
  const trimmed = iso.trim();
  const ymdMatch = /^(\d{4})-(\d{2})-(\d{2})$/.exec(trimmed);
  if (ymdMatch) return `${ymdMatch[1]}-${ymdMatch[2]}-${ymdMatch[3]}`;
  const dt = new Date(trimmed);
  if (Number.isNaN(dt.getTime())) return null;
  const y = dt.getFullYear();
  const m = String(dt.getMonth() + 1).padStart(2, "0");
  const d = String(dt.getDate()).padStart(2, "0");
  return `${y}-${m}-${d}`;
}

export function shortDayLabel(dayKey: string, now = new Date()): string {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(dayKey);
  if (!m) return dayKey;
  const target = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]), 12, 0, 0);
  const today = new Date(now.getFullYear(), now.getMonth(), now.getDate(), 12, 0, 0);
  const diff = Math.round((target.getTime() - today.getTime()) / 86400000);
  if (diff === 0) return ui("今天", "Today");
  if (diff === -1) return ui("昨天", "Yesterday");
  if (diff === 1) return ui("明天", "Tomorrow");
  return `${Number(m[2])}/${Number(m[3])}`;
}

export function fullDayHeading(
  dayKey: string,
  now = new Date(),
): { short: string; full: string } {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(dayKey);
  if (!m) return { short: "", full: dayKey === "unscheduled" ? ui("未定日期", "No date") : dayKey };
  const target = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]), 12, 0, 0);
  const rel = shortDayLabel(dayKey, now);
  const short = rel === ui("今天", "Today") || rel === ui("昨天", "Yesterday") || rel === ui("明天", "Tomorrow") ? rel : "";
  const full = target.toLocaleDateString(ui("zh-CN", "en"), {
    month: "long",
    day: "numeric",
    weekday: "short",
  });
  return { short, full };
}

export function localClockTime(iso?: string | null): string {
  if (!iso) return "";
  const trimmed = iso.trim();
  if (/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) return "";
  const dt = new Date(trimmed);
  if (Number.isNaN(dt.getTime())) return "";
  return `${String(dt.getHours()).padStart(2, "0")}:${String(dt.getMinutes()).padStart(2, "0")}`;
}

export function groupTodosByDay(
  todos: TodoItem[],
  now = new Date(),
): Array<{ day: string; short: string; full: string; items: TodoItem[] }> {
  const groups = new Map<string, TodoItem[]>();
  for (const t of todos) {
    const key = localDayKey(t.due || t.created_at) || "unscheduled";
    const list = groups.get(key) || [];
    list.push(t);
    groups.set(key, list);
  }
  const keys = [...groups.keys()].sort((a, b) => {
    if (a === "unscheduled") return 1;
    if (b === "unscheduled") return -1;
    return a.localeCompare(b);
  });
  return keys.map((day) => {
    const heading = fullDayHeading(day, now);
    const items = (groups.get(day) || []).slice().sort((a, b) => {
      const ta = localClockTime(a.due || a.created_at);
      const tb = localClockTime(b.due || b.created_at);
      if (ta !== tb) return ta.localeCompare(tb);
      return (a.title || "").localeCompare(b.title || "");
    });
    return { day, short: heading.short, full: heading.full, items };
  });
}
