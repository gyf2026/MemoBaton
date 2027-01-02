import { ui, english } from "../../shared/src/ui.ts";
import { useRef, useState } from "react";
import type { ProjectRecord, TokenRecord, TokenSyncPolicy } from "@memobaton/shared";

export const DEFAULT_TOKEN_SYNC_POLICY: TokenSyncPolicy = {
  sync_on_turn: false,
  sync_scheduled: false,
  schedule_times: ["12:00", "18:00"],
  history_backfill_days: 0,
};

export function hasWriteScope(scopes: string[]): boolean {
  return scopes.some(
    (s) =>
      s === "project:write" ||
      s === "commitments:write" ||
      s === "activity:write" ||
      s === "profile:write" ||
      s === "write" ||
      s === "memory:write" ||
      s === "memory:report",
  );
}

export function normalizeSyncPolicy(policy?: TokenSyncPolicy): TokenSyncPolicy {
  if (!policy) {
    return {
      ...DEFAULT_TOKEN_SYNC_POLICY,
      schedule_times: [...DEFAULT_TOKEN_SYNC_POLICY.schedule_times],
    };
  }
  const times = Array.from(
    new Set(policy.schedule_times.map((s: string) => s.trim()).filter(Boolean)),
  ).sort();
  return {
    sync_on_turn: Boolean(policy.sync_on_turn),
    sync_scheduled: Boolean(policy.sync_scheduled),
    schedule_times: times,
    history_backfill_days: Math.max(0, Math.min(3650, Math.floor(policy.history_backfill_days || 0))),
    backfill_pending: policy.backfill_pending,
    schedule_pending: policy.schedule_pending,
    last_acked_at: policy.last_acked_at,
  };
}

export function describeSyncPolicy(policy?: TokenSyncPolicy, scopes?: string[]): string {
  if (scopes && !hasWriteScope(scopes)) {
    return ui("未开启写入权限", "Write disabled");
  }
  const p = normalizeSyncPolicy(policy);
  const parts: string[] = [];
  if (p.sync_on_turn) parts.push(ui("主动上报", "On turn"));
  if (p.sync_scheduled && p.schedule_times.length > 0) {
    parts.push(ui(`定时 ${p.schedule_times.join(" / ")}`, `Scheduled ${p.schedule_times.join(" / ")}`));
  }
  if (p.history_backfill_days > 0) {
    parts.push(ui(`补报最近 ${p.history_backfill_days} 天`, `Backfill ${p.history_backfill_days}d`));
  }
  return parts.length ? parts.join(" · ") : ui("按需上报（未配置主动/定时/补报）", "On demand");
}

export type CategoryPreset = {
  id: string;
  label: string;
  desc: string;
  scopes: string[];
};

export const agentPresets: CategoryPreset[] = [
  {
    id: "both",
    label: ui("项目协作（推荐）", "Project collab"),
    desc: ui(
      "可读写全部项目与非项目 Agent 会话及待办，默认不含现实活动与记忆画像",
      "Read/write all project & non-project Agent chats and tasks. Excludes personal activity and profile by default.",
    ),
    scopes: ["project:read", "project:write", "commitments:read", "commitments:write"],
  },
  {
    id: "upload",
    label: ui("仅上报", "Submit only"),
    desc: ui(
      "只上报项目对话和待办，不能回读历史",
      "Submit project conversations and tasks without reading history",
    ),
    scopes: ["project:write", "commitments:write"],
  },
  {
    id: "read",
    label: ui("仅查询", "Read only"),
    desc: ui(
      "只查询项目对话和待办，不能写入",
      "Read project conversations and tasks without writing",
    ),
    scopes: ["project:read", "commitments:read"],
  },
  {
    id: "todos",
    label: ui("共享待办", "Shared tasks"),
    desc: ui(
      "可查看、新建和更新待办，不读写对话",
      "View, create and update tasks without reading or submitting conversations",
    ),
    scopes: ["commitments:read", "commitments:write"],
  },
];

const compactLabels = ["Collab", "Submit", "Read", "Tasks"];

export const CATEGORY_ROWS: Array<{
  id: "project" | "commitments" | "activity" | "profile";
  label: string;
  hint: string;
}> = [
  {
    id: "project",
    label: ui("项目", "Projects"),
    hint: ui("全部项目会话与非项目 Agent 对话", "All project & non-project Agent chats"),
  },
  {
    id: "commitments",
    label: ui("待办", "Tasks"),
    hint: ui("待办事项、承诺与决定", "Todos, commitments & decisions"),
  },
  {
    id: "activity",
    label: ui("现实活动", "Activity"),
    hint: ui("多设备统一语音时间线摘要与近期关注（原音永不开放）", "Unified voice timeline summaries & focus (audio stays private)"),
  },
  {
    id: "profile",
    label: ui("记忆画像", "Profile"),
    hint: ui("按来源保存的长期偏好与综合画像", "Per-source preferences & synthesized profile"),
  },
];

function expandLegacyScopes(raw: string[]): string[] {
  const out = new Set<string>();
  const hasCross = raw.includes("memory:cross_source");
  for (const s of raw) {
    if (s === "read") {
      ["project:read", "commitments:read", "activity:read", "profile:read"].forEach((x) => out.add(x));
    } else if (s === "write") {
      ["project:write", "commitments:write", "activity:write", "profile:write"].forEach((x) => out.add(x));
    } else if (s === "memory:read") {
      out.add("project:read");
      if (hasCross) out.add("activity:read");
    } else if (s === "memory:write" || s === "memory:report") {
      out.add("project:write");
    } else if (s === "agent:shared" || s === "memory:cross_source") {
      continue;
    } else if (s.startsWith("project:") && s !== "project:read" && s !== "project:write") {
      out.add(s);
    } else {
      out.add(s);
    }
  }
  return [...out];
}

function sameScopeSet(a: string[], b: string[]): boolean {
  const sa = new Set(a);
  const sb = new Set(b);
  if (sa.size !== sb.size) return false;
  for (const item of sa) {
    if (!sb.has(item)) return false;
  }
  return true;
}

export function Usage({
  current,
  choose,
}: {
  current: string;
  choose: (preset: CategoryPreset) => void;
}) {
  return (
    <>
      <div className="roles" role="group" aria-label={ui("权限预设", "Permission presets")}>
        {agentPresets.map((p, i) => (
          <button
            key={p.id}
            type="button"
            aria-pressed={current === p.id}
            title={p.desc}
            aria-label={p.label}
            onClick={() => choose(p)}
          >
            <span>{p.label}</span>
            {english && <span className="shortUsage">{compactLabels[i]}</span>}
          </button>
        ))}
      </div>
      <small>
        {agentPresets.find((p) => p.id === current)?.desc ||
          ui("自定义 4 类目权限", "Custom category permissions")}
      </small>
    </>
  );
}

export function CategoryMatrix({
  scopes,
  onChange,
  disabled = false,
}: {
  scopes: string[];
  onChange: (next: string[]) => void;
  disabled?: boolean;
}) {
  const toggle = (key: string) => {
    const next = new Set(scopes);
    if (next.has(key)) next.delete(key);
    else next.add(key);
    onChange([...next]);
  };

  return (
    <div className="perm-matrix">
      <div className="perm-matrix-head">
        <span>{ui("信息类目", "Category")}</span>
        <span className="perm-matrix-col">{ui("写入", "Write")}</span>
        <span className="perm-matrix-col">{ui("读取", "Read")}</span>
      </div>
      {CATEGORY_ROWS.map((row) => (
        <div key={row.id} className="perm-matrix-row">
          <div className="perm-matrix-info">
            <strong>{row.label}</strong>
            <small>{row.hint}</small>
          </div>
          <label className="perm-matrix-cell" title={`${row.label} · ${ui("写入", "Write")}`}>
            <input
              type="checkbox"
              disabled={disabled}
              aria-label={`${row.label} · ${ui("写入", "Write")}`}
              checked={scopes.includes(`${row.id}:write`)}
              onChange={() => toggle(`${row.id}:write`)}
            />
          </label>
          <label className="perm-matrix-cell" title={`${row.label} · ${ui("读取", "Read")}`}>
            <input
              type="checkbox"
              disabled={disabled}
              aria-label={`${row.label} · ${ui("读取", "Read")}`}
              checked={scopes.includes(`${row.id}:read`)}
              onChange={() => toggle(`${row.id}:read`)}
            />
          </label>
        </div>
      ))}
      <div className="perm-matrix-extras">
        <label className="check-item">
          <input
            type="checkbox"
            disabled={disabled}
            checked={scopes.includes("transcript:read")}
            onChange={() => toggle("transcript:read")}
          />
          <span>
            {ui("包含转写文字（不含原音）", "Include transcript text (no raw audio)")}{" "}
            <small className="inline-muted">(transcript:read)</small>
          </span>
        </label>
        <label className="check-item">
          <input
            type="checkbox"
            disabled={disabled}
            checked={scopes.includes("delete:own")}
            onChange={() => toggle("delete:own")}
          />
          <span>
            {ui("允许删除自己创建的记录", "Allow deleting own records")}{" "}
            <small className="inline-muted">(delete:own)</small>
          </span>
        </label>
      </div>
    </div>
  );
}

export function SyncPolicyEditor({
  scopes,
  value,
  onChange,
  disabled = false,
}: {
  scopes: string[];
  value: TokenSyncPolicy;
  onChange: (next: TokenSyncPolicy) => void;
  disabled?: boolean;
}) {
  const writeEnabled = hasWriteScope(scopes);
  const blocked = disabled || !writeEnabled;
  const lastDaysRef = useRef<number>(value.history_backfill_days > 0 ? value.history_backfill_days : 30);
  const [newTime, setNewTime] = useState("12:00");
  if (value.history_backfill_days > 0) {
    lastDaysRef.current = value.history_backfill_days;
  }

  const update = (patch: Partial<TokenSyncPolicy>) => {
    onChange({ ...value, ...patch });
  };

  const addTime = () => {
    const t = newTime.trim();
    if (!/^\d{2}:\d{2}$/.test(t)) return;
    if (value.schedule_times.length >= 24) return;
    const next = Array.from(new Set([...value.schedule_times, t])).sort();
    update({ sync_scheduled: true, schedule_times: next });
  };

  const removeTime = (target: string) => {
    const next = value.schedule_times.filter((t: string) => t !== target);
    update({ schedule_times: next });
  };

  const pendingHints: string[] = [];
  if (writeEnabled && value.backfill_pending) {
    pendingHints.push(ui("历史补报待 Agent 确认", "Backfill pending ack"));
  }
  if (writeEnabled && value.schedule_pending) {
    pendingHints.push(ui("定时上报待 Agent 确认", "Schedule pending ack"));
  }

  return (
    <div className="sync-policy-editor">
      <h3>{ui("上报与同步策略（MCP 下发）", "Reporting & sync policy (via MCP)")}</h3>
      {!writeEnabled && (
        <small className="inline-muted">
          {ui("未开启写入权限，上报策略不会生效。", "No write scope selected; reporting policy stays inactive.")}
        </small>
      )}
      <label className="check-item">
        <input
          type="checkbox"
          disabled={blocked}
          checked={value.sync_on_turn}
          onChange={(e) => update({ sync_on_turn: e.target.checked })}
        />
        <span>{ui("关键节点 / 每次对话主动上报", "Report on key turns / after each turn")}</span>
      </label>

      <label className="check-item">
        <input
          type="checkbox"
          disabled={blocked}
          checked={value.sync_scheduled}
          onChange={(e) => {
            const checked = e.target.checked;
            update({
              sync_scheduled: checked,
              schedule_times:
                checked && value.schedule_times.length === 0
                  ? ["12:00", "18:00"]
                  : value.schedule_times,
            });
          }}
        />
        <span>{ui("定时上报", "Scheduled reporting")}</span>
      </label>
      {value.sync_scheduled && (
        <div className="sync-sub-row">
          <div className="sync-time-chips">
            {value.schedule_times.map((t: string) => (
              <span key={t} className="sync-time-chip">
                {t}
                <button
                  type="button"
                  disabled={blocked}
                  aria-label={ui(`移除时间 ${t}`, `Remove time ${t}`)}
                  onClick={() => removeTime(t)}
                >
                  ×
                </button>
              </span>
            ))}
          </div>
          <div className="sync-time-add">
            <input
              type="time"
              disabled={blocked}
              value={newTime}
              onChange={(e) => setNewTime(e.target.value)}
            />
            <button type="button" disabled={blocked || value.schedule_times.length >= 24} onClick={addTime}>
              {ui("添加", "Add")}
            </button>
          </div>
        </div>
      )}

      <div className="sync-days-row">
        <label className="check-item">
          <input
            type="checkbox"
            disabled={blocked}
            checked={value.history_backfill_days > 0}
            onChange={(e) =>
              update({
                history_backfill_days: e.target.checked ? lastDaysRef.current : 0,
              })
            }
          />
          <span>{ui("首次接入补报历史记录", "Initial history backfill")}</span>
        </label>
        {value.history_backfill_days > 0 && (
          <label className="sync-days-input">
            <span>{ui("最近", "Last")}</span>
            <input
              type="number"
              min={1}
              max={3650}
              disabled={blocked}
              value={value.history_backfill_days}
              onChange={(e) => {
                const raw = parseInt(e.target.value, 10);
                if (Number.isNaN(raw)) return;
                const clamped = Math.max(1, Math.min(3650, raw));
                lastDaysRef.current = clamped;
                update({ history_backfill_days: clamped });
              }}
            />
            <span>{ui("天", "days")}</span>
          </label>
        )}
      </div>

      {pendingHints.length > 0 && (
        <small className="inline-muted">{pendingHints.join(" · ")}</small>
      )}
    </div>
  );
}

export function TokenEditPanel({
  token,
  projects = [],
  busy,
  onSave,
  onCancel,
}: {
  mobile?: boolean;
  token: TokenRecord;
  projects?: ProjectRecord[];
  busy: boolean;
  onSave: (
    displayName: string,
    scopes: string[],
    allowedSources: string[] | null | undefined,
    syncPolicy?: TokenSyncPolicy,
  ) => Promise<void>;
  onCancel: () => void;
}) {
  const isOwner = token.scopes.includes("owner") || token.scopes.includes("admin");
  const isProjectSelector = (s: string) =>
    s.startsWith("project:") && s !== "project:read" && s !== "project:write";
  const initialExpanded = isOwner ? [...token.scopes] : expandLegacyScopes(token.scopes);
  const [displayName, setDisplayName] = useState(token.display_name || token.name);
  const [categoryScopes, setCategoryScopes] = useState<string[]>(() =>
    isOwner ? initialExpanded : initialExpanded.filter((s) => !isProjectSelector(s)),
  );
  const [projectIds, setProjectIds] = useState<string[]>(() =>
    isOwner
      ? []
      : initialExpanded
          .filter(isProjectSelector)
          .map((s) => s.slice("project:".length))
          .filter(Boolean),
  );
  const [restrictSources, setRestrictSources] = useState<boolean>(() =>
    Array.isArray(token.allowed_sources),
  );
  const [sourcesText, setSourcesText] = useState<string>(() =>
    Array.isArray(token.allowed_sources) ? token.allowed_sources.join(", ") : "",
  );
  const [syncPolicy, setSyncPolicy] = useState<TokenSyncPolicy>(() =>
    normalizeSyncPolicy(token.sync_policy),
  );
  const currentPreset =
    agentPresets.find((p) => sameScopeSet(categoryScopes, p.scopes))?.id || "custom";

  const knownProjects: Array<{ id: string; label: string }> = [
    ...projects.map((p) => ({ id: p.id, label: p.display_name || p.id })),
    ...projectIds
      .filter((pid) => !projects.some((p) => p.id === pid))
      .map((pid) => ({ id: pid, label: pid })),
  ];

  const toggleProject = (pid: string) => {
    setProjectIds((prev) =>
      prev.includes(pid) ? prev.filter((id) => id !== pid) : [...prev, pid],
    );
  };

  const finalScopes = isOwner
    ? categoryScopes
    : [...categoryScopes, ...projectIds.map((pid) => `project:${pid}`)];

  const parsedSources = sourcesText
    .split(/[,，\n]/)
    .map((s) => s.trim())
    .filter(Boolean);

  return (
    <div className="inline-edit">
      <fieldset disabled={busy}>
        <label>
          {ui("显示名称", "Display name")}
          <input
            value={displayName}
            onChange={(e) => setDisplayName(e.target.value)}
            placeholder={ui("友好名称", "Friendly name")}
          />
        </label>
        {isOwner ? (
          <small>
            {ui(
              "owner 令牌拥有全部权限（兼容历史 admin 令牌）。",
              "Owner token has full access (legacy admin tokens are treated as owner).",
            )}
          </small>
        ) : (
          <div className="scope-editor">
            <h3>{ui("快捷预设", "Presets")}</h3>
            <Usage current={currentPreset} choose={(p) => setCategoryScopes([...p.scopes])} />
            <h3>{ui("按类目权限", "Category permissions")}</h3>
            <CategoryMatrix scopes={categoryScopes} onChange={setCategoryScopes} />
            <details open={projectIds.length > 0 || restrictSources}>
              <summary style={{ cursor: "pointer", fontSize: "0.9em", margin: "8px 0" }}>
                {ui("高级范围设置（具体项目 / 来源限制）", "Advanced scope restrictions (projects / sources)")}
              </summary>
              <div style={{ display: "grid", gap: 8, padding: "4px 0 8px" }}>
                <div>
                  <small>
                    <strong>{ui("具体项目范围", "Specific project scope")}</strong>
                    {" · "}
                    {ui("未勾选任何项目时表示允许全部项目。", "Leave unchecked to allow all projects.")}
                  </small>
                  {knownProjects.length > 0 ? (
                    <div style={{ display: "grid", gap: 4, marginTop: 4 }}>
                      {knownProjects.map((p) => (
                        <label key={p.id} className="check-item">
                          <input
                            type="checkbox"
                            disabled={busy}
                            checked={projectIds.includes(p.id)}
                            onChange={() => toggleProject(p.id)}
                          />
                          <span>
                            {p.label}
                            {p.label !== p.id && <small className="inline-muted"> ({p.id})</small>}
                          </span>
                        </label>
                      ))}
                    </div>
                  ) : (
                    <small className="inline-muted" style={{ display: "block", marginTop: 4 }}>
                      {ui("暂无已登记项目。", "No registered projects yet.")}
                    </small>
                  )}
                </div>
                <div>
                  <label className="check-item">
                    <input
                      type="checkbox"
                      disabled={busy}
                      checked={restrictSources}
                      onChange={(e) => setRestrictSources(e.target.checked)}
                    />
                    <span>{ui("限制允许读取的来源", "Restrict allowed sources")}</span>
                  </label>
                  {restrictSources && (
                    <input
                      style={{ marginTop: 4 }}
                      value={sourcesText}
                      onChange={(e) => setSourcesText(e.target.value)}
                      placeholder={ui("来源名，逗号分隔（如 agent:2, phone）", "Source names, comma-separated (e.g. agent:2, phone)")}
                    />
                  )}
                </div>
              </div>
            </details>
            <SyncPolicyEditor
              scopes={categoryScopes}
              value={syncPolicy}
              onChange={setSyncPolicy}
              disabled={busy}
            />
          </div>
        )}
        <div className="row">
          <button
            className="primary"
            disabled={!categoryScopes.length}
            onClick={() =>
              onSave(
                displayName.trim(),
                finalScopes,
                isOwner ? undefined : restrictSources ? parsedSources : null,
                isOwner ? undefined : syncPolicy,
              )
            }
          >
            {ui("保存修改", "Save changes")}
          </button>
          <button type="button" onClick={onCancel}>
            {ui("取消", "Cancel")}
          </button>
        </div>
      </fieldset>
    </div>
  );
}
