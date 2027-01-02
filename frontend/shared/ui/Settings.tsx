import { useRuleUpdates } from "./RuleUpdates";
import { UpdatesPanel } from "./UpdatesPanel";
import { ui, english } from "../../shared/src/ui.ts";
import { useEffect, useRef, useState } from "react";
import {
  type GuidedSettings,
  type OrganizeQueueStatus,
  type PluginInfo,
  type ResourcePackRecord,
  type RulesBundle,
} from "@memobaton/shared";
import { confirmDiscard, Modal } from "./Modal";
import type { Session } from "./session";
import {
  DEFAULT_GUIDED_SETTINGS,
  LLM_PRESETS,
  approvalKey,
  endpoint,
  formatLocalTime,
  fullLocalTime,
  llmBadge,
  normalizeResourcePacks,
  sameLlmEndpoint,
  type Model,
} from "./domain";
import { useAction, useRead } from "./hooks";

const consumerLabels: Record<string, string> = {
  organize: ui("对话与项目智能整理", "Organize chats and projects"),
  project_summary: ui("项目进度整理", "Project progress"),
  ask: ui("记忆问答", "Ask memories"),
};

const labels: Record<string, string> = {
  transcription: ui("语音识别", "Speech recognition"),
  voiceprint: ui("声纹识别", "Voiceprints"),
  mic: ui("本机麦克风", "Local microphone"),
  devices: ui("录音设备", "Recorder"),
  capture_http: ui("录音接收", "Receive recordings"),
  semantic: ui("语义检索", "Semantic search"),
  insights: ui("值得留意", "Highlights"),
  mcp_http: ui("MCP 服务", "MCP service"),
  skill_api: ui("Skill 接口", "Skill API"),
  tailscale_tunnel: ui("Tailscale 组网", "Tailscale network"),
};

function status(p: PluginInfo) {
  if (!p.enabled) return ui("已关闭", "Off");
  const state = p.effective_state || p.state || "";
  return (
    (
      {
        ready: ui("就绪", "Ready"),
        missing_model: ui("缺少模型", "Missing model"),
        missing_dependency: ui("缺少依赖，请在宿主配置组件或模型", "Missing dependencies. Configure the component or model on the host."),
        unconfigured: ui("待配置", "Setup needed"),
        missing_runtime: ui("缺少运行环境", "Missing runtime"),
        running: ui("运行中", "Running"),
        standby: ui("待命", "Standby"),
        low_power_paused: ui("低功耗暂停", "Paused to save power"),
        error: ui("运行异常", "Runtime error"),
        restart_required: ui("需要重启", "Restart required"),
      } as Record<string, string>
    )[state] ||
    state ||
    ui("已启用", "Enabled")
  );
}

export function Plugins({
  s,
  ids,
  changed,
  onEnabled,
}: {
  s: Session;
  ids: string[];
  changed?: () => void;
  onEnabled?: (id: string) => void;
}) {
  const plugins = useRead((a) => s.client.getPlugins(a, { independent: true }));
  const action = useAction();
  const rows = Object.entries(plugins.data?.components || {}).filter(([k]) => ids.includes(k));
  return (
    <section>
      <h2>{ui("功能状态", "Feature status")}</h2>
      {plugins.error || (!rows.length && plugins.data ? ui("当前宿主未提供此功能", "Unavailable on this host") : "")}
      {rows.map(([id, p]) => (
        <article key={id} className="split">
          <div>
            <b>{labels[id]}</b>
            <small>{status(p)}</small>
            {p.enabled && ["mic", "devices"].includes(id) && (
              <small>{ui("请在宿主确认设备权限，开启组件不会授予系统权限。", "Check device permissions on the host. Enabling a component does not grant system access.")}</small>
            )}
          </div>
          <button
            role="switch"
            aria-label={labels[id]}
            aria-checked={!!p.enabled}
            disabled={action.busy}
            onClick={() =>
              action.run(async () => {
                const wasEnabled = Boolean(p.enabled);
                const res = await (wasEnabled
                  ? s.client.disablePlugin(id)
                  : s.client.enablePlugin(id));
                const enabled = Object.entries(res.plugins?.components || {})
                  .filter(
                    ([k, next]) =>
                      k !== id && next.enabled && !plugins.data?.components[k]?.enabled,
                  )
                  .map(([k]) => labels[k] || k);
                plugins.reload();
                changed?.();
                if (!wasEnabled) onEnabled?.(id);
                return [
                  enabled.length ? ui("自动开启 ", "Auto-enable ") + enabled.join("、") : "",
                  res.plugin ? status(res.plugin) : ui("开关已更新", "Setting updated"),
                ]
                  .filter(Boolean)
                  .join(" · ");
              })
            }
          />
        </article>
      ))}
      <output>{action.message}</output>
    </section>
  );
}

const ruleLabels = {
  project_organize: ui("智能整理", "Smart organization"),
  voice_summarize: ui("语音整理", "Voice summaries"),
  profile: ui("项目中的长期约束", "Long-term project constraints"),
  recent_focus: ui("近期关注", "Recent interests"),
  commitments: ui("待办与承诺", "Tasks and commitments"),
  local_project: ui("本机项目整理示例", "Local project example"),
  local_voice: ui("本机语音整理示例", "Local voice example"),
} as const;

type RuleField = "project_organize" | "voice_summarize" | "zh" | "en";
const fieldTitles = {
  project_organize: ui("智能整理规则", "Organization rules"),
  voice_summarize: ui("语音整理规则", "Voice rules"),
  zh: ui("MCP 引导（中文）", "MCP instructions (Chinese)"),
  en: ui("MCP 引导（英文）", "MCP instructions (English)"),
};
function fieldValue(r: RulesBundle, k: RuleField) {
  return k === "zh" || k === "en" ? r.mcp_guidance[k] : r[k];
}

type RulesEditorProps = { s: Session; mobile?: boolean; guidance?: boolean };
export function RulesEditor(props: RulesEditorProps) {
  return props.s.scopes.includes("owner") || props.s.scopes.includes("admin") ? <OwnerRulesEditor {...props} /> : null;
}

function OwnerRulesEditor({ s, mobile, guidance }: RulesEditorProps) {
  const updates = useRuleUpdates();
  const [editor, open] = useState<{ field: RuleField; text: string }>();
  const fields: RuleField[] = guidance ? ["zh", "en"] : ["project_organize", "voice_summarize"];
  const rulesRes = useRead((a) => s.client.getRules(guidance ? {} : { history: true, limit: 5 }, a));
  const action = useAction();
  const [draft, setDraft] = useState<RulesBundle | null>(null);
  useEffect(() => {
    if (rulesRes.data?.rules && !draft) {
      setDraft(rulesRes.data.rules);
    }
  }, [rulesRes.data?.rules, draft]);
  const online = rulesRes.data?.update_configured;
  const preview = !guidance && online && draft && updates.available && updates.available.edition > draft.package.edition
    ? updates.available : null;
  const current = rulesRes.data?.rules;
  const dirty =
    (current &&
      draft &&
      (current.project_organize !== draft.project_organize ||
        current.voice_summarize !== draft.voice_summarize ||
        current.mcp_guidance.zh !== draft.mcp_guidance.zh ||
        current.mcp_guidance.en !== draft.mcp_guidance.en)) ||
    false;
  const changed = !!(editor && draft && editor.text !== fieldValue(draft, editor.field));
  useEffect(() => {
    if (!changed) return;
    function warn(e: BeforeUnloadEvent) { e.preventDefault(); e.returnValue = true; }
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [changed]);
  function editRule(field: RuleField, text: string) {
    action.clear();
    open({ field, text });
  }
  function cancel() {
    if (!action.busy && (!changed || confirmDiscard())) open(undefined);
  }
  function saveField() {
    if (!editor || !draft) return;
    const { field, text } = editor;
    action.run(async () => {
      const next = await s.client.updateRules({
        expected_version: draft.version,
        patch: guidance ? { mcp_guidance: { ...draft.mcp_guidance, [field]: text } } : { [field]: text },
        reason: fieldTitles[field],
      });
      setDraft(next);
      open(undefined);
      rulesRes.reload();
      return ui("规则已保存", "Rules saved");
    });
  }
  function checkPackage() {
    if (!draft || !online) return;
    action.run(async () => {
      try {
        if (!await updates.check(draft.package.edition)) return ui("已是最新版本", "Rules are up to date");
      } catch {
        return ui("检查失败，请稍后重试。当前规则未变。", "Check failed. Rules unchanged. Try again later.");
      }
    });
  }
  function switchPackage(target: "previous" | "builtin" | "install") {
    if (!draft || dirty || (target === "install" && !preview)) return;
    action.run(async () => {
      const next = await s.client.updateRules({
        expected_version: draft.version,
        ...(target === "install" ? { package: preview?.file } : { restore_package: target }),
      });
      setDraft(next);
      updates.clear();
      rulesRes.reload();
      return (english ? `Rules v${next.package.edition} active` : `规则包 v${next.package.edition} 已生效`);
    });
  }
  return (
    <details className="details-box">
      <summary>
        <span>{guidance ? ui("MCP 引导", "MCP instructions") : mobile ? ui("整理规则", "Organization rules") : ui("整理与 MCP 规则", "Organization and MCP rules")}</span>
        {mobile && !guidance && draft?.package && <small> v{draft.package.edition}</small>}
        {preview && <small> · {ui("有新版 v", "Update v")}{preview.edition}</small>}
      </summary>
      {guidance && <p>{s.mobile
        ? ui("Agent 查询权限时可见，不改变授权。", "Shown when agents check permissions. Grants stay unchanged.")
        : ui("Agent 查询权限时，中心会按语言附上这段说明。可补充交接习惯和记录要求，不会改变访问权限。", "The hub includes these notes when agents check permissions. Describe handoffs and reporting here. This does not grant access.")}</p>}
      {rulesRes.error && <p>{rulesRes.error}</p>}
      {draft && (
        <fieldset disabled={action.busy}>
          {!guidance && draft.package && (
            <section className="llm-card rulePackage">
              <b>{ui("规则版本 v", "Rules v")}{draft.package.edition}</b>
              {dirty && <small>{ui("请先保存或撤销当前修改。", "Save or undo edits first.")}</small>}
              <div className="preset-row">
                <button className="line" disabled={!online || dirty} onClick={checkPackage}>
                  {ui("检查更新", "Check for updates")}
                </button>
                {online === false && <small>{ui("在线更新暂不可用", "Online updates unavailable")}</small>}
                {preview && (
                  <button className="primary" disabled={dirty} onClick={() => switchPackage("install")}>
                    {ui("更新至 v", "Update to v")}{preview.edition}
                  </button>
                )}
                {draft.previous_edition != null && (
                  <button
                    className="line"
                    disabled={!current || dirty}
                    onClick={() => switchPackage("previous")}
                  >
                    {ui("切换至上一版 v", "Revert to v")}{draft.previous_edition}
                  </button>
                )}
                {draft.package.edition !== draft.builtin_edition &&
                  draft.previous_edition !== draft.builtin_edition && (
                    <button
                      className="line"
                      disabled={!current || dirty}
                      onClick={() => switchPackage("builtin")}
                    >
                      {ui("恢复内置规则包", "Restore built-in package")}
                    </button>
                  )}
              </div>
              {preview && <small>{ui("更新后保留自定义规则，下次整理生效。", "Keeps custom rules. Applies on the next run.")}</small>}
              {(["project_organize", "voice_summarize"] as const).map(
                (k) =>
                  draft.customized_keys.includes(k) && (
                    <details key={k}>
                      <summary>{ruleLabels[k]}{ui("已自定义", "Customized")}</summary>
                      <p style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>
                        {draft.package[k]}
                      </p>
                      <button
                        className="line"
                        disabled={!current || dirty}
                        onClick={() =>
                          action.run(async () => {
                            const next = await s.client.updateRules({
                              expected_version: draft.version,
                              reset: true,
                              key: k,
                            });
                            setDraft(next);
                            rulesRes.reload();
                            return (english ? `${ruleLabels[k]} restored. Future package updates apply.` : `${ruleLabels[k]}已恢复，后续随规则包更新`);
                          })
                        }
                      >
                        {ui("恢复包内", "Restore packaged ")}{ruleLabels[k]}{ui("规则", " rules")}
                      </button>
                    </details>
                  ),
              )}
            </section>
          )}
          {dirty && current && (
            <button className="link" onClick={() => setDraft(current)}>
              {ui("撤销草稿修改", "Undo draft changes")}
            </button>
          )}
          {mobile ? fields.map(field => (
            <button key={field} className="rulePreview" onClick={() => editRule(field, fieldValue(draft, field))}>
              <strong>{fieldTitles[field]}{!guidance && <span className="tag">{ui("编辑", "Edit")}</span>}</strong>
              <small>{fieldValue(draft, field) || ui("点击添加", "Tap to add")}</small>
            </button>
          )) : <>
          <label>
            {ui("智能整理规则", "Organization rules")}
            <textarea
              rows={3}
              value={draft.project_organize}
              onChange={(e) => setDraft({ ...draft, project_organize: e.target.value })}
            />
          </label>
          <label>
            {ui("语音整理规则", "Voice rules")}
            <textarea
              rows={3}
              value={draft.voice_summarize}
              onChange={(e) => setDraft({ ...draft, voice_summarize: e.target.value })}
            />
          </label>
          <label>
            {ui("MCP 引导（中文）", "MCP instructions (Chinese)")}
            <textarea
              rows={2}
              value={draft.mcp_guidance.zh}
              onChange={(e) =>
                setDraft({
                  ...draft,
                  mcp_guidance: { ...draft.mcp_guidance, zh: e.target.value },
                })
              }
            />
          </label>
          <label>
            {ui("MCP 引导（英文）", "MCP instructions (English)")}
            <textarea
              rows={2}
              value={draft.mcp_guidance.en}
              onChange={(e) =>
                setDraft({
                  ...draft,
                  mcp_guidance: { ...draft.mcp_guidance, en: e.target.value },
                })
              }
            />
          </label>
          </>}
          {!guidance && !!rulesRes.data?.history?.length && (
            <details>
              <summary>{ui("历史版本", "Version history")}</summary>
              {rulesRes.data.history.map((v) => (
                <article key={v.version}>
                  <b>
                    v{v.version} · {formatLocalTime(v.updated_at)}
                  </b>
                  <p>{v.reason}</p>
                  {(["project_organize", "voice_summarize"] as const).map((k) => (
                    <details key={k}>
                      <summary>
                        {k === "project_organize" ? ui("智能整理规则", "Organization rules") : ui("语音整理规则", "Voice rules")}
                      </summary>
                      <p>{v[k]}</p>
                      <button
                        type="button"
                        disabled={!v[k] || v[k] === draft[k]}
                        onClick={() => mobile ? editRule(k, v[k]) : setDraft({ ...draft, [k]: v[k] })}
                      >
                        {ui("载入此版草稿", "Load draft")}
                      </button>
                    </details>
                  ))}
                </article>
              ))}
              <small>{ui("载入只会替换所选草稿。核对后点击保存规则生效。", "Only replaces the selected draft. Review and save to apply.")}</small>
            </details>
          )}
          {!mobile && <button
            className="primary"
            disabled={!dirty}
            onClick={() =>
              action.run(async () => {
                const updated = await s.client.updateRules({
                  expected_version: draft.version,
                  patch: {
                    project_organize: draft.project_organize,
                    voice_summarize: draft.voice_summarize,
                    mcp_guidance: draft.mcp_guidance,
                  },
                  reason: ui("桌面端保存规则", "Rules saved"),
                });
                setDraft(updated);
                rulesRes.reload();
                return (english ? `Rules saved (v${updated.version})` : `规则已保存（v${updated.version}）`);
              })
            }
          >
            {ui("保存规则", "Save rules")}
          </button>}
        </fieldset>
      )}
      {editor ? (
        <Modal title={fieldTitles[editor.field]} close={cancel}>
          <textarea className="ruleText" aria-label={fieldTitles[editor.field]} value={editor.text}
            disabled={action.busy} onChange={e => open({ ...editor, text: e.target.value })} />
          <output>{action.message}</output>
          <footer>
            <button disabled={action.busy} onClick={cancel}>{ui("取消", "Cancel")}</button>
            <button disabled={!changed || action.busy} className="primary" onClick={saveField}>
              {ui("保存规则", "Save rules")}
            </button>
          </footer>
        </Modal>
      ) : <output>{action.message}</output>}
    </details>
  );
}

function SemanticPanel({ s }: { s: Session }) {
  const action = useAction();
  return (
    <details className="details-box">
      <summary>{ui("语义检索索引", "Semantic search index")}</summary>
      <fieldset disabled={action.busy}>
        <div className="row">
          <button
            onClick={() =>
              action.run(async () => {
                const r = await s.client.reindexSemantic();
                return r.skipped
                  ? ui("当前未启用语义索引或无需重建", "Index disabled or no rebuild required")
                  : (english ? `Indexed ${r.indexed} · Removed ${r.pruned_stale} outdated items` : `已索引 ${r.indexed} 条，清理 ${r.pruned_stale} 条过期项`);
              })
            }
          >
            {ui("重建索引", "Rebuild index")}
          </button>
        </div>
      </fieldset>
      <output>{action.message}</output>
    </details>
  );
}

function queueSummary(q: OrganizeQueueStatus) {
  const counts = [
    q.running && ui(`运行中 ${q.running}`, `Running ${q.running}`),
    q.queued && ui(`排队 ${q.queued}`, `Waiting ${q.queued}`),
    q.paused && ui(`暂停 ${q.paused}`, `Paused ${q.paused}`),
    q.pending && ui(`未整理 ${q.pending} 段`, `Unprocessed clips: ${q.pending}`),
  ].filter(Boolean);
  if (counts.length) return counts.join(" · ");
  if (q.items[0]?.status === "failed") return ui("最近一次失败", "Last run failed");
  if (q.items[0]?.status === "completed") return ui("已完成", "Completed");
  return ui("暂无任务", "No tasks");
}

export function Models({ s, mobile }: { s: Session; mobile?: boolean }) {
  const state = useRead((a) => s.client.getCoreStatus(a));
  const llmStatus = useRead((a) => s.client.getLlmStatus(a));
  const queue = useRead((a) => s.client.getOrganizeQueue(a), "", !!mobile);
  const [submitted, setSubmitted] = useState(false);
  // A 202 response can arrive before the first batch appears in the queue.
  useEffect(() => {
    if (!submitted && (!queue.data?.busy || queue.data.all_paused)) return;
    const timer = window.setTimeout(() => {
      setSubmitted(false);
      queue.reload();
    }, submitted ? 700 : 2000);
    return () => window.clearTimeout(timer);
  }, [submitted, queue.data]);
  const guided = useRead((a) => s.client.getGuidedSettings(a));
  const plugins = useRead((a) => s.client.getPlugins(a, { independent: true }));
  const action = useAction();
  const slots = [ui("主接入点", "Primary endpoint"), ui("备用接入点", "Backup endpoint")];
  const primarySlot = slots[0];
  const backupSlot = slots[1];
  const [slot, choose] = useState(primarySlot);
  const isBackupSlot = slot === backupSlot;
  const blank = { provider: "openai", url: "", model: "" };
  const drafts = useRef(new Map(s.drafts));
  const touchedSlots = useRef(new Set<string>());
  const [draft, edit] = useState<Model>(s.drafts.get(slot) || blank);
  const [secret, key] = useState("");
  const [models, setModels] = useState<string[]>([]);
  const lookup = useAction();
  const [guidedDraft, setGuidedDraft] = useState<GuidedSettings | null>(null);
  const active = llmStatus.data;

  useEffect(() => {
    if (active?.configured && active.provider && active.base_url && active.model) {
      if (!s.drafts.has(primarySlot) && !touchedSlots.current.has(primarySlot)) {
        const hydrated: Model = {
          provider: active.provider,
          url: active.base_url.replace(/\/+$/, ""),
          model: active.model,
        };
        s.drafts.set(primarySlot, hydrated);
        drafts.current.set(primarySlot, hydrated);
        if (slot === primarySlot) edit(hydrated);
      }
    }
    const backup = active?.backup;
    if (backup?.configured && backup.provider && backup.base_url && backup.model) {
      if (!s.drafts.has(backupSlot) && !touchedSlots.current.has(backupSlot)) {
        const hydrated: Model = {
          provider: backup.provider,
          url: backup.base_url.replace(/\/+$/, ""),
          model: backup.model,
        };
        s.drafts.set(backupSlot, hydrated);
        drafts.current.set(backupSlot, hydrated);
        if (slot === backupSlot) edit(hydrated);
      }
    }
  }, [active, backupSlot, primarySlot, s.drafts, slot]);

  useEffect(() => {
    if (guided.data) {
      setGuidedDraft(guided.data);
    }
  }, [guided.data]);

  const gSettings = guidedDraft || guided.data || DEFAULT_GUIDED_SETTINGS;
  const semPlugin = plugins.data?.components?.semantic;
  const semState = semPlugin
    ? !semPlugin.enabled
      ? "disabled"
      : semPlugin.low_power_paused
        ? "low_power_paused"
        : semPlugin.effective_state || semPlugin.state || "standby"
    : "unknown";
  const semStatusText =
    semState === "disabled"
      ? (s.mobile ? ui("已关闭，仅关键词检索", "Off · Keywords only") : ui("已关闭（仅使用 FTS5 关键词检索）", "Off (FTS5 keyword search only)"))
      : semState === "ready" || semState === "running"
        ? ui("就绪（混合语义检索）", "Ready (hybrid semantic search)")
        : semState === "low_power_paused"
          ? (s.mobile ? ui("低功耗暂停，暂用关键词检索", "Power saving · Keywords only") : ui("低功耗暂停（暂回退 FTS5 关键词检索）", "Power saving (FTS5 fallback)"))
          : semState === "missing_dependency" || semState === "missing_runtime"
            ? (s.mobile ? ui("缺少向量模型，暂用关键词检索", "Model missing · Keywords only") : ui("缺少本地向量模型（回退 FTS5 关键词检索）", "Missing local embedding model (FTS5 fallback)"))
            : semPlugin?.enabled
              ? status(semPlugin)
              : ui("读取中…", "Loading…");

  const stored = s.drafts.get(slot);
  const saved =
    stored &&
    stored.url === draft.url &&
    stored.provider === draft.provider &&
    stored.model === draft.model;
  const slotSecretEntry = s.draftSecrets.get(slot);
  const inheritedDraftSecret =
    slotSecretEntry && sameLlmEndpoint(slotSecretEntry.provider, slotSecretEntry.url, draft.provider, draft.url)
      ? slotSecretEntry.secret
      : "";
  const activeForSlot = isBackupSlot ? active?.backup : active;
  const matchesActiveKey = Boolean(
    (activeForSlot?.configured &&
      activeForSlot.has_api_key &&
      sameLlmEndpoint(activeForSlot.provider, activeForSlot.base_url, draft.provider, draft.url)) ||
      (active?.configured &&
        active.has_api_key &&
        sameLlmEndpoint(active.provider, active.base_url, draft.provider, draft.url)),
  );
  const hasSavedKey = Boolean(inheritedDraftSecret || matchesActiveKey);
  function change(next: Model, markTouched = true) {
    if (markTouched) touchedSlots.current.add(slot);
    const endpointChanged = !sameLlmEndpoint(next.provider, next.url, draft.provider, draft.url);
    drafts.current.set(slot, next);
    edit(next);
    if (endpointChanged) {
      key("");
      s.draftSecrets.delete(slot);
    }
    if (next.url !== draft.url || next.provider !== draft.provider) {
      lookup.clear();
      setModels([]);
    }
  }
  const preset = LLM_PRESETS.find(p => p.provider === draft.provider && (p.provider !== "openai" || p.url === draft.url));
  async function fetchModels() {
    const { url, local } = endpoint(draft.url);
    setModels([]);
    try {
      const result = await s.client.listLlmModels({
        ...(isBackupSlot ? { slot: "backup" as const } : {}),
        provider: draft.provider,
        base_url: url,
        api_key: secret.trim() || inheritedDraftSecret || undefined,
        consent: !local,
      });
      setModels(result.models);
      if (!result.models.length) return ui("没有可选模型，请手填模型名称。", "No models found. Enter a model name.");
    } catch {
      return ui("获取失败，请检查地址和密钥，或手填模型名称。", "Check the URL and key, or enter a model name manually.");
    }
  }
  const badge = active ? llmBadge(active) : null;
  const canDisable = Boolean(
    active?.enabled || active?.configured || state.data?.model_configured?.organize,
  );
  const Panel = mobile ? "details" : "section";
  const Group = mobile ? "div" : "section";
  const loading = ui("读取中…", "Loading…");
  return (
    <div className={mobile ? "organizationList" : "columns organizationSettings"}>
      <Panel className={mobile ? "details-box" : undefined}>
        {mobile && <summary>
          {ui("整理模型", "Organization model")}
          <small>{(active?.enabled && active.model) || badge?.text || llmStatus.error || state.error || loading}</small>
        </summary>}
        <h2 className="settingHead">
          {ui("当前生效模型", "Active model")}
          {badge && <span className={`tag status-badge ${badge.tone}`}>{badge.text}</span>}
        </h2>
        {llmStatus.error && <p>{llmStatus.error}</p>}
        {!active && !llmStatus.error && <p>{state.error || ui("正在读取模型状态…", "Loading model status…")}</p>}
        {active && badge && (active.configured || active.error || canDisable || active.state !== "unset") && (
          <div className="llm-card">
            {(active.state === "env" || active.state === "saved") && <div className="split">
              {active.state === "env" && <small>{ui("来源：环境变量", "Source: environment")}</small>}
              {active.state === "saved" && <small>{ui("来源：已保存配置", "Source: saved settings")}</small>}
            </div>}
            {active.error && <p>{active.error}</p>}
            {active.state === "corrupt" && !active.error && (
              <p>{ui("模型配置损坏，请重新保存并启用。", "Invalid model settings. Save and enable again.")}</p>
            )}
            {active.state === "disabled" && !active.error && (
              <p>{ui("已显式停用后端模型，不会自动回退到环境变量。", "Model disabled. No environment fallback.")}</p>
            )}
            {active.configured &&
              !active.enabled &&
              active.state !== "disabled" &&
              active.state !== "corrupt" &&
              !active.error && <p>{s.mobile ? ui("尚未启用", "Not enabled") : ui("当前配置尚未生效。", "Settings inactive.")}</p>}
            {active.configured && (
              <dl className="kv">
                <div>
                  <dt>{ui("服务类型", "Service type")}</dt>
                  <dd>{active.provider || "—"}</dd>
                </div>
                <div>
                  <dt>{ui("模型名称", "Model name")}</dt>
                  <dd>{active.model || "—"}</dd>
                </div>
                <div>
                  <dt>{ui("实际地址", "Active URL")}</dt>
                  <dd>{active.base_url || "—"}</dd>
                </div>
                <div>
                  <dt>{ui("API 密钥", "API key")}</dt>
                  <dd>{active.has_api_key ? ui("已保存（不显示明文）", "Saved (hidden)") : ui("未设置", "Unset")}</dd>
                </div>
                <div>
                  <dt>{ui("外发授权", "Data sharing")}</dt>
                  <dd>
                    {active.is_local
                      ? ui("仅本机处理，无需外发", "Local processing only")
                      : active.consent
                        ? ui("已授权外发", "Sharing authorized")
                        : ui("未授权", "Unauthorized")}
                  </dd>
                </div>
                <div>
                  <dt>{ui("适用功能", "Applies to")}</dt>
                  <dd>
                    {(active.used_by || []).map((u) => consumerLabels[u] || u).join("、") ||
                      ui("无", "None")}
                  </dd>
                </div>
              </dl>
            )}
            {(active.backup?.configured || active.backup?.error) && (
              <div className="split">
                <div>
                  <small>
                    {ui("备用接入点", "Backup endpoint")}：
                    {active.backup.configured
                      ? ` ${active.backup.model} · ${active.backup.base_url}`
                      : ` ${active.backup.error || ui("配置异常", "Invalid config")}`}
                    {active.backup.has_api_key ? ` · ${ui("已保存（不显示明文）", "Saved (hidden)")}` : ""}
                  </small>
                </div>
                <button
                  disabled={action.busy}
                  onClick={() =>
                    action.run(async () => {
                      await s.client.disableLlm("backup");
                      s.draftSecrets.delete(backupSlot);
                      state.reload();
                      llmStatus.reload();
                      return ui("已停用备用接入点", "Backup endpoint disabled");
                    })
                  }
                >
                  {ui("停用备用接入点", "Disable backup")}
                </button>
              </div>
            )}
            {canDisable && (
              <div>
                <button
                  disabled={action.busy}
                  onClick={() =>
                    action.run(async () => {
                      await s.client.disableLlm();
                      s.approvals.clear();
                      s.draftSecrets.clear();
                      state.reload();
                      llmStatus.reload();
                      return ui("已停用模型并清除本次授权记录", "Model disabled and grant cleared");
                    })
                  }
                >
                  {ui("停用后端模型", "Disable model")}
                </button>
                <small>{ui("停用后将停止后端模型调用，不会自动从环境变量恢复。", "Stops server model calls without restoring environment settings.")}</small>
              </div>
            )}
          </div>
        )}
        <section>
          <div className="settingHead">
            <h2>{ui("模型接入点", "Model endpoints")}</h2>
            <div className="slots">
              {slots.map((k, i) => (
                <button key={k} disabled={action.busy || lookup.busy} aria-pressed={slot === k}
                  aria-label={k} className={slot === k ? "primary" : ""} onClick={() => {
                    if (slot === k) return;
                    lookup.clear();
                    choose(k);
                    edit(drafts.current.get(k) || blank);
                    key("");
                    setModels([]);
                  }}>
                  {i ? ui("备用", "Backup") : ui("主用", "Primary")}
                </button>
              ))}
            </div>
          </div>
          <fieldset className="endpointFields" disabled={action.busy || lookup.busy}>
            <label>
              {ui("选择接入点", "Choose endpoint")}
              <select value={preset?.label || "custom"} onChange={(e) => {
                const selected = LLM_PRESETS.find(p => p.label === e.target.value);
                change(selected ? { provider: selected.provider, url: selected.url, model: selected.model } : blank);
              }}>
                {LLM_PRESETS.map(p => <option key={p.label}>{p.label}</option>)}
                <option value="custom">{ui("自定义（兼容 OpenAI）", "Custom (OpenAI compatible)")}</option>
              </select>
            </label>
            <label>
              {ui("API 地址", "API URL")}
              <input placeholder={ui("完整 API 地址", "Full API URL")} value={draft.url}
                onChange={(e) => change({ ...draft, url: e.target.value })} />
            </label>
            <label>
              {ui("API 密钥", "API key")}
              <input
                type="password"
                autoComplete="off"
                placeholder={hasSavedKey ? ui("未修改", "Unchanged") : ui("API 密钥（按需输入）", "API key (if required)")}
                value={secret}
                onChange={(e) => { key(e.target.value); lookup.clear(); setModels([]); }}
              />
            </label>
            <div className="settingHead">
              <label htmlFor="modelName">{ui("选择模型", "Choose model")}</label>
              <button disabled={!draft.url.trim()} onClick={() => lookup.run(fetchModels)}>
                {lookup.busy ? ui("获取中…", "Loading…") : ui("获取模型", "Get models")}
              </button>
            </div>
            {!!models.length && (
              <select aria-label={ui("可用模型", "Available models")} value={models.includes(draft.model) ? draft.model : ""}
                onChange={e => change({ ...draft, model: e.target.value })}>
                <option value="">{ui("手填模型名称", "Enter manually")}</option>
                {models.map(m => <option key={m}>{m}</option>)}
              </select>
            )}
            <input id="modelName" placeholder={ui("模型名称", "Model name")} value={draft.model}
              onChange={(e) => change({ ...draft, model: e.target.value })} />
            <output>{lookup.message}</output>
            <button
              type="button"
              disabled={!draft.model.trim() || !draft.url.trim() || !!saved}
              onClick={() =>
                action.run(async () => {
                  const model = {
                    ...draft,
                    url: endpoint(draft.url).url,
                    model: draft.model.trim(),
                  };
                  const trimmedSecret = secret.trim();
                  if (trimmedSecret) {
                    s.draftSecrets.set(slot, { provider: model.provider, url: model.url, secret: trimmedSecret });
                  }
                  s.drafts.set(slot, model);
                  change(model, false);
                  return ui("已保存到本次会话，未切换模型或授权外发", "Saved for this session. Model and sharing unchanged.");
                })
              }
            >
              {ui("保存接入点", "Save endpoint")}
            </button>
            {saved && (
              <>
                <div className="row">
                  <button
                    type="button"
                    className="primary"
                    onClick={() =>
                      action.run(async () => {
                        const id = approvalKey(stored),
                          { local } = endpoint(stored.url);
                        const effectiveKey = secret.trim() || inheritedDraftSecret || "";
                        const result = await s.client.configureLlm({
                          ...(isBackupSlot ? { slot: "backup" as const } : {}),
                          provider: stored.provider,
                          model: stored.model,
                          base_url: stored.url,
                          api_key: effectiveKey,
                          consent: !local,
                        });
                        if (!result.ok || !result.configured) throw Error();
                        if (effectiveKey) {
                          s.draftSecrets.set(slot, { provider: stored.provider, url: stored.url, secret: effectiveKey });
                        }
                        if (!local) s.approvals.add(id);
                        key("");
                        state.reload();
                        llmStatus.reload();
                        return ui("已应用 ", "Applied ") + stored.model;
                      })
                    }
                  >
                    {ui("启用此接入点", "Enable endpoint")}
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      action.run(async () => {
                        const { local } = endpoint(stored.url);
                        const res = await s.client.testLlm({
                          ...(isBackupSlot ? { slot: "backup" as const } : {}),
                          consent: !local,
                          provider: stored.provider,
                          model: stored.model,
                          base_url: stored.url,
                          api_key: secret.trim() || inheritedDraftSecret || undefined,
                        });
                        return res.ok
                          ? (english ? `Connected (${res.model}): ${res.reply.slice(0, 60)}` : `连接正常（${res.model}）：${res.reply.slice(0, 60)}`)
                          : ui("连接测试未通过", "Connection test failed");
                      })
                    }
                  >
                    {ui("测试连接", "Test connection")}
                  </button>
                </div>
              </>
            )}
            <small>
              {s.mobile
                ? ui("草稿仅限本次会话。手动启用后，中心保存配置。", "Session drafts only. Enable an endpoint to save it on the hub.")
                : ui("草稿仅在当前后端会话内保留。切换接入点需手动启用，已应用的配置由后端保存。", "Drafts last for this server session. Activate an endpoint manually to switch. Applied settings are saved on the server.")}
            </small>
          </fieldset>
        </section>
        {!mobile && <output>{action.message}</output>}
      </Panel>
      {mobile && <output role="status">{action.message}</output>}
      <div>
        <section>
          <h2 className="settingHead">
            {ui("自动整理", "Auto organization")}
            <button role="switch" aria-label={ui("自动整理", "Auto organization")}
              aria-checked={!!gSettings.auto_organize} disabled={action.busy || !guided.data}
              onClick={() => action.run(async () => {
                if (!guided.data) return;
                const updated = await s.client.updateGuidedSettings({
                  ...guided.data, auto_organize: !gSettings.auto_organize,
                });
                setGuidedDraft({ ...gSettings, auto_organize: updated.auto_organize });
              })} />
          </h2>
          {guided.error && <small className="warn-text">{guided.error}</small>}
          <small>{mobile ? ui("仅用已启用的模型，外发需授权。", "Active model only. Sharing requires approval.") : ui("仅使用已启用的模型，外发需先授权。", "Uses an active model only. External processing requires permission.")}</small>
          <details>
            <summary>{ui("更多", "More")}</summary>
          <fieldset disabled={action.busy || !guided.data}>
            <label className="compactSetting">
              <span>{ui("对话/文本单条等待", "Text/chat item wait")}<span>{ui("（1–1440 分钟）", " (1–1440 min)")}</span></span>
              <input
                type="number"
                min={1}
                max={1440}
                value={gSettings.item_wait_minutes}
                onChange={(e) =>
                  setGuidedDraft({
                    ...gSettings,
                    item_wait_minutes: Math.max(0, Number(e.target.value) || 0),
                  })
                }
              />
            </label>
            <label className="compactSetting">
              <span>{ui("语音识别自动整理间隔", "Voice auto-organize interval")}<span>{ui("（10–3600 秒）", " (10–3600 s)")}</span></span>
              <input
                type="number"
                min={10}
                max={3600}
                value={gSettings.voice_silence_secs}
                onChange={(e) =>
                  setGuidedDraft({
                    ...gSettings,
                    voice_silence_secs: Math.max(0, Number(e.target.value) || 0),
                  })
                }
              />
            </label>
            <div className="row">
              <button
                type="button"
                className="primary"
                onClick={() =>
                  action.run(async () => {
                    const minutes = gSettings.item_wait_minutes;
                    if (!Number.isInteger(minutes) || minutes < 1 || minutes > 1440)
                      return ui("等待时间应为 1–1440 分钟的整数。", "Enter a whole number from 1 to 1440 minutes.");
                    const voiceSecs = gSettings.voice_silence_secs;
                    if (!Number.isInteger(voiceSecs) || voiceSecs < 10 || voiceSecs > 3600)
                      return ui("语音识别自动整理间隔应为 10–3600 秒的整数。", "Enter a whole number from 10 to 3600 seconds.");
                    const savedG = await s.client.updateGuidedSettings(gSettings, { includeVoiceDelay: true });
                    setGuidedDraft(savedG);
                    guided.reload();
                    return ui("整理策略参数已保存", "Organization settings saved");
                  })
                }
              >
                {ui("保存整理策略", "Save schedule")}
              </button>
              <button
                type="button"
                onClick={() => {
                  if (
                    confirm(
                      ui("确认重新整理有原文关联的语音场景并重建语义索引？会使用当前已授权的模型，保留人工修改和原始记录。", "Reorganize linked voice scenes and rebuild the semantic index with the authorized model? Manual edits and originals are kept."),
                    )
                  )
                    action.run(async () => {
                      const org = await s.client.triggerOrganize({
                        async: true,
                        rebuild_voice: true,
                      });
                      if (!org.ok) return ui("历史整理未受理，请检查整理队列", "History request rejected. Check queue.");
                      setSubmitted(true);
                      let idxMsg = "";
                      try {
                        const idx = await s.client.reindexSemantic();
                        idxMsg = idx.skipped ? ui("语义索引已跳过", "Index skipped") : (english ? `Reindexed ${idx.indexed} items` : `已重索引 ${idx.indexed} 条`);
                      } catch {
                        idxMsg = ui("语义索引暂不可用", "Semantic index unavailable");
                      }
                      return (english ? `History queued · ${idxMsg}` : `历史整理已提交 · ${idxMsg}`);
                    });
                }}
              >
                {ui("重建历史", "Rebuild history")}
              </button>
            </div>
          </fieldset>
          </details>
        </section>

        <Panel className={mobile ? "details-box" : undefined}>
          {mobile ? <summary>
            {ui("整理队列", "Organization queue")}
            <small aria-live="polite">{queue.error || (queue.data ? queueSummary(queue.data) : loading)}</small>
          </summary> : <h2>{ui("整理队列", "Organization queue")}</h2>}
          {!mobile && queue.error && <p>{queue.error}</p>}
          {queue.data && (
            <div aria-live="polite">
              {!mobile && <small>
                {ui("运行中", "Running")} {queue.data.running} {ui("· 排队", "· Waiting")} {queue.data.queued} {ui("· 暂停", "· Paused")} {queue.data.paused}
                {queue.data.pending != null && (english ? ` · Unprocessed clips: ${queue.data.pending}` : ` · 未整理 ${queue.data.pending} 段`)}
              </small>}
              {queue.data.items.slice(0, 3).map((item, index) => (
                <p key={item.id} className={item.status === "failed" && (index === 0 || queue.data?.pending) ? "warn-text" : undefined}>
                  {index === 0 ? ui("最近", "Recent") : ui("此前", "Previously")} · {item.label} · {item.status === "failed"
                    ? index > 0 && queue.data?.pending === 0 ? ui("失败", "Failed") : (english ? `Failed · ${item.error || ui("请检查模型接入点后重试", "Check model endpoint and retry")}` : `失败 · ${item.error || ui("请检查模型接入点后重试", "Check model endpoint and retry")}`)
                    : item.status === "completed"
                      ? (english ? `Done ${item.detail ? " · " + item.detail : ""}` : `已完成${item.detail ? " · " + item.detail : ""}`)
                      : item.status === "running" ? ui("运行中", "Running") : item.status === "queued" ? ui("排队中", "Queued") : item.status}
                </p>
              ))}
            </div>
          )}
          <button
            disabled={action.busy || submitted || !!queue.data?.running}
            onClick={() =>
              action.run(async () => {
                const res = await s.client.triggerOrganize({ async: true });
                if (!res.ok) return ui("整理请求未受理，请检查整理队列", "Request rejected. Check queue.");
                setSubmitted(true);
                return res.pending ? ui("已提交整理，处理结果见整理队列", "Submitted. Check queue for results.") : ui("已提交整理，当前没有待整理语音", "Submitted. No pending audio.");
              })
            }
          >
            {ui("手动触发整理", "Organize now")}
          </button>
        </Panel>

        <section>
          <h2 className="settingHead">
            {labels.semantic}
            <button role="switch" aria-label={labels.semantic} aria-checked={!!semPlugin?.enabled}
              disabled={action.busy || !semPlugin} onClick={() => action.run(async () => {
                if (semPlugin?.enabled) await s.client.disablePlugin("semantic");
                else await s.client.prepareFeature({ feature: "semantic" });
                plugins.reload();
              })} />
          </h2>
          <small>{plugins.error || semStatusText}</small>
        </section>
        <Group>
          <SemanticPanel s={s} />
          <RulesEditor s={s} mobile={mobile} />
        </Group>
      </div>
    </div>
  );
}

function resourceLifecyclePills(r: ResourcePackRecord): Array<{ text: string; tone: string }> {
  const pills: Array<{ text: string; tone: string }> = [];
  if (r.bundled !== undefined) {
    pills.push({ text: r.bundled ? ui("随包", "Bundled") : ui("按需包", "On demand"), tone: "is-off" });
  }
  if (r.enabled !== undefined) {
    pills.push({
      text: r.enabled ? ui("已启用", "Enabled") : ui("未启用", "Disabled"),
      tone: r.enabled ? "is-active" : "is-off",
    });
  }
  if (r.ready !== undefined) {
    pills.push({
      text: r.ready ? ui("就绪", "Ready") : ui("未就绪", "Not ready"),
      tone: r.ready ? "is-active" : "is-warn",
    });
  }
  if (r.loaded !== undefined) {
    pills.push({
      text: r.loaded ? ui("已加载", "Loaded") : ui("未加载", "Unloaded"),
      tone: r.loaded ? "is-active" : "is-off",
    });
  }
  if (r.running !== undefined) {
    pills.push({
      text: r.running ? ui("运行中", "Running") : ui("未运行", "Stopped"),
      tone: r.running ? "is-active" : "is-off",
    });
  }
  if (r.missing_model || r.state === "missing_model") {
    pills.push({ text: ui("缺模型", "Missing model"), tone: "is-warn" });
  }
  return pills;
}

function ResourcesPanel({ s }: { s: Session }) {
  const resources = useRead((a) => s.client.listResources(a));
  const action = useAction();
  const [manifestJson, setManifestJson] = useState("");
  const [localDir, setLocalDir] = useState("");
  const [payloadBase64, setPayloadBase64] = useState("");
  const [checkResult, setCheckResult] = useState<{
    ok: boolean;
    message: string;
    signatureVerified?: boolean;
    digestVerified?: boolean;
  } | null>(null);

  const parseManifest = () => {
    const raw = manifestJson.trim();
    if (!raw) throw Error(ui("请先粘贴资源包清单 JSON", "Paste a JSON manifest first"));
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
      throw Error(ui("清单必须是 JSON 对象", "Manifest must be a JSON object"));
    }
    return parsed as Record<string, unknown>;
  };

  const trustedKeys = resources.data?.trusted_key_ids || resources.data?.trusted_keys || [];
  const packList = resources.data ? normalizeResourcePacks(resources.data) : [];
  const discoveredLocal = Array.isArray(resources.data?.discovered_local)
    ? resources.data!.discovered_local
    : [];

  return (
    <details className="systemDetail" data-testid="resources-panel">
      <summary>
        {ui("模型资源管理", "Model resources")}
        <small>{resources.error ? ui("读取失败", "Unavailable") : !resources.data ? "…"
          : english ? `${discoveredLocal.length} local` : `本机 ${discoveredLocal.length} 个`}</small>
      </summary>
      <small>
        {s.mobile
          ? ui("安装会验签并试载，失败保留旧版。删除闲置模型不影响记忆、录音或转写。", "Installation verifies and tests packages. Failure keeps the old version. Removing unused models keeps memories, audio and transcripts.")
          : ui("区分随包、已启用、就绪、已加载、运行中与缺模型。安装新包先验签并试载，失败保留旧版；删除未使用的模型包不会删除用户记忆、录音或转写历史。", "Check package, activation, readiness, loading and runtime status separately. Installation verifies signatures and tests loading. Failure keeps the old version. Removing unused models keeps memories, audio and transcripts.")}
      </small>
      {resources.error && <p>{resources.error}</p>}
      {resources.data?.platform && (
        <small>
          {ui("宿主环境：", "Host: ")}{resources.data.platform} / {resources.data.arch || "unknown"}
          {trustedKeys.length > 0
            ? (english ? ` · Trusted key: ${trustedKeys.join("、")}` : ` · 可信公钥：${trustedKeys.join("、")}`)
            : ui(" · 未配置可信签名公钥", " · No trusted signing key")}
        </small>
      )}
      {packList.map((r) => {
        const pills = resourceLifecyclePills(r);
        const versions = r.versions || [];
        return (
          <article key={r.id} className="resource-card">
            <div className="split">
              <div>
                <b>{r.label || r.id}</b>
                <small>
                  {r.kind ? `${r.kind} · ` : ""}
                  {r.engine ? `${r.engine} · ` : ""}
                  {ui("当前版本：", "Current version: ")}{r.active_version || ui("无", "None")}
                  {r.previous_version ? (english ? ` · Previous: ${r.previous_version}` : ` · 上一版本：${r.previous_version}`) : ""}
                </small>
              </div>
              {r.previous_version && (
                <button
                  type="button"
                  disabled={action.busy}
                  onClick={() => {
                    if (
                      confirm((english ? `Roll ${r.label || r.id} back to ${r.previous_version}?` : `将「${r.label || r.id}」回滚到上一版本 ${r.previous_version}？`))
                    )
                      action.run(async () => {
                        const res = await s.client.rollbackResource(r.id);
                        resources.reload();
                        const cleared = Number(res.cleared_stale_vectors ?? 0);
                        return (
                          res.message ||
                          (english ? `Rolled back to ${res.active_version || r.previous_version}${cleared > 0 ? ` (removed ${cleared} old embeddings)` : ""}` : `已回滚至 ${res.active_version || r.previous_version}${cleared > 0 ? `（已清理 ${cleared} 条旧向量索引）` : ""}`)
                        );
                      });
                  }}
                >
                  {ui("回滚至", "Roll back to ")} {r.previous_version}
                </button>
              )}
            </div>
            {pills.length > 0 && (
              <div className="lifecycle-pills">
                {pills.map((pill) => (
                  <span key={pill.text} className={`tag status-badge ${pill.tone}`}>
                    {pill.text}
                  </span>
                ))}
              </div>
            )}
            {r.last_error && <small className="warn-text">{ui("最近错误：", "Last error: ")}{r.last_error}</small>}
            {versions.length > 0 && (
              <div className="details-box" style={{ margin: "4px 0 0" }}>
                <small>{ui("已安装版本", "Installed versions")}</small>
                {versions.map((v) => {
                  const canDelete = !v.active && !v.in_use;
                  return (
                    <div key={v.version} className="split" style={{ marginTop: 6 }}>
                      <small>
                        <b>{v.version}</b>
                        {v.active ? ui("（当前生效）", " (active)") : ""}
                        {v.previous ? ui("（可回滚）", " (rollback available)") : ""}
                        {v.in_use ? ui("（引用中）", " (in use)") : ""}
                        {typeof v.size_bytes === "number"
                          ? ` · ${Math.max(1, Math.round(v.size_bytes / 1024))} KB`
                          : ""}
                      </small>
                      {canDelete && (
                        <button
                          type="button"
                          disabled={action.busy}
                          onClick={() => {
                            if (
                              confirm(
                                (english ? `Delete unused package ${r.id} @ ${v.version}? Memories, audio and transcripts will remain.` : `删除未使用的资源包 ${r.id} @ ${v.version}？\n不会删除你的记忆、录音或转写历史。`),
                              )
                            )
                              action.run(async () => {
                                const del = await s.client.deleteResource(r.id, v.version);
                                resources.reload();
                                return (english ? `Deleted ${r.id} @ ${v.version}${typeof del.freed_bytes === "number" ? ` (freed ${Math.max(1, Math.round(del.freed_bytes / 1024))} KB)` : ""}. History kept.` : `已删除 ${r.id} @ ${v.version}${typeof del.freed_bytes === "number" ? `（释放 ${Math.max(1, Math.round(del.freed_bytes / 1024))} KB）` : ""}，用户历史数据已保留`);
                              });
                          }}
                        >
                          {ui("删除包", "Delete package")}
                        </button>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </article>
        );
      })}
      {resources.data && !packList.length && <p>{ui("当前未发现已登记的模型资源包", "No registered models")}</p>}
      {discoveredLocal.length > 0 && (
        <div className="details-box">
          <small>{s.mobile
            ? ui("可复用的本机模型", "Reusable local models")
            : ui("宿主本机已发现的可复用模型（无需重新下载）", "Reusable models on host (no download)")}</small>
          {discoveredLocal.map((item, i) => (
            <small key={i}>
              {String(item.id || item.engine || item.name || "model")} ·{" "}
              {String(item.path || "")}
            </small>
          ))}
        </div>
      )}

      <details className="details-box">
        <summary>{ui("校验清单 / 导入模型资源包", "Verify manifest / import model")}</summary>
        <fieldset disabled={action.busy}>
          <label>
            {ui("资源清单 JSON（含 id、version、sha256、key_id、signature）", "Manifest JSON (id, version, sha256, key_id, signature)")}
            <textarea
              className="mono-input"
              rows={5}
              placeholder='{"id":"semantic","version":"1.0.0","sha256":"...","key_id":"...","signature":"..."}'
              value={manifestJson}
              onChange={(e) => {
                setManifestJson(e.target.value);
                setCheckResult(null);
              }}
            />
          </label>
          <input
            placeholder={ui("本机资源包目录路径 local_dir（可选，与 Base64 二选一）", "Local package path local_dir (optional, instead of Base64)")}
            value={localDir}
            onChange={(e) => setLocalDir(e.target.value)}
          />
          <textarea
            className="mono-input"
            rows={2}
            placeholder={ui("资源包 Base64 内容（可选，小包导入测试）", "Base64 package (optional, small test import)")}
            value={payloadBase64}
            onChange={(e) => setPayloadBase64(e.target.value)}
          />
          <div className="row">
            <button
              type="button"
              disabled={!manifestJson.trim()}
              onClick={() =>
                action.run(async () => {
                  const manifest = parseManifest();
                  const res = await s.client.checkResource({ manifest });
                  const accepted = res.accepted ?? res.ok ?? false;
                  const sigOk = res.signature_verified === true;
                  const reasonText =
                    Array.isArray(res.reasons) && res.reasons.length
                      ? res.reasons.map((x) => x.message).join("；")
                      : "";
                  const msg =
                    reasonText ||
                    res.message ||
                    res.error ||
                    res.reason ||
                    (accepted && sigOk
                      ? ui("清单 Ed25519 验签与兼容性检查通过", "Ed25519 signature and compatibility verified")
                      : accepted && !sigOk
                        ? ui("仅通过格式检查，尚未完成加密验签", "Format checked only. Signature unverified.")
                        : ui("清单校验未通过", "Manifest failed verification"));
                  setCheckResult({
                    ok: Boolean(accepted && sigOk),
                    message: msg,
                    signatureVerified: res.signature_verified,
                    digestVerified: res.digest_verified,
                  });
                  return msg;
                })
              }
            >
              {ui("校验清单", "Verify manifest")}
            </button>
            <button
              type="button"
              className="primary"
              disabled={!manifestJson.trim()}
              onClick={() =>
                action.run(async () => {
                  const manifest = parseManifest();
                  const res = await s.client.installResource({
                    manifest,
                    ...(localDir.trim() ? { local_dir: localDir.trim() } : {}),
                    ...(payloadBase64.trim() ? { payload_base64: payloadBase64.trim() } : {}),
                  });
                  resources.reload();
                  if (!res.ok) throw Error(res.error || res.message || ui("安装失败", "Installation failed"));
                  const cleared = Number(res.cleared_stale_vectors ?? 0);
                  return (english ? `Installed ${res.id || ""} @ ${res.version || ""}${cleared > 0 ? ` (removed ${cleared} outdated embeddings to avoid mixing versions)` : ""}` : `已安装 ${res.id || ""} @ ${res.version || ""}${cleared > 0 ? `（已清理 ${cleared} 条旧向量索引，不混用旧向量）` : ""}`);
                })
              }
            >
              {ui("验签试载并安装", "Verify, test and install")}
            </button>
          </div>
          {checkResult && (
            <div className={`visibility-banner ${checkResult.ok ? "is-active" : "is-warn"}`}>
              <strong>{checkResult.ok ? ui("验签通过", "Signature verified") : ui("未通过 / 待验证", "Failed / pending")}</strong>
              <span>{checkResult.message}</span>
              <small>
                {ui("Ed25519 验签：", "Ed25519 signature: ")}
                {checkResult.signatureVerified === true
                  ? ui("已验证", "Verified")
                  : checkResult.signatureVerified === false
                    ? ui("未通过", "Failed")
                    : ui("未确认", "Unconfirmed")}
                {" · "}{ui("摘要校验：", "Digest: ")}
                {checkResult.digestVerified === true
                  ? ui("一致", "Match")
                  : checkResult.digestVerified === false
                    ? ui("不一致", "Mismatch")
                    : ui("未检查", "Unchecked")}
              </small>
            </div>
          )}
        </fieldset>
      </details>
      <output>{action.message}</output>
    </details>
  );
}

export function Management({ s }: { s: Session }) {
  const core = useRead((a) => s.client.getCoreStatus(a), String(s.viewId), true);
  const health = useRead((a) => s.client.getHealth({}, a));
  const [includeAudio, setIncludeAudio] = useState(true);
  const backups = useRead((a) => s.client.listBackups(a));
  const audit = useRead((a) => s.client.getAuditLog({ limit: 20 }, a));
  const action = useAction();

  return (
    <section className="systemSettings">
      <div className="settingHead">
        <span>{ui("低耗电模式", "Power saving")}</span>
        <button
          role="switch"
          aria-label={ui("低耗电模式", "Power saving")}
          aria-checked={Boolean(core.data?.status?.low_power)}
          disabled={action.busy || core.pending || core.data?.status?.low_power == null}
          onClick={() =>
            action.run(async () => {
              const res = await s.client.setLowPower(!core.data?.status?.low_power);
              core.reload();
              health.reload();
              return res.low_power ? ui("已开启低耗电模式", "Power saving on") : ui("已关闭低耗电模式", "Power saving off");
            })
          }
        />
      </div>
      <details className="systemDetail">
        <summary>
          {ui("运行状态", "Service status")}
          <small>{core.error || health.error ? ui("读取失败", "Unavailable")
            : !health.data || !core.data ? "…"
            : health.data.alerts.length ? ui(`${health.data.alerts.length} 条告警`, `Alerts · ${health.data.alerts.length}`)
            : ui("无告警", "No alerts")}</small>
        </summary>
        <small>{ui("实例 ·", "Instance ·")} {s.target.instanceId}</small>
        {typeof core.data?.status?.runtime === "string" && <small>{ui("运行环境 ·", "Runtime ·")} {core.data.status.runtime}</small>}
        {health.data && !health.data.alerts.length && <p>{ui("当前没有运行告警", "No active alerts")}</p>}
      </details>
      {core.error && (
        <p role="alert">
          {core.error}
          <button onClick={core.reload}>{ui("重试", "Retry")}</button>
        </p>
      )}

      {health.error ? <p role="alert">{health.error} <button onClick={health.reload}>{ui("重试", "Retry")}</button></p> :
        health.data?.alerts.map((alert) => (
          <article role="alert" key={alert.id}>
            <p>{alert.message}</p>
            <small>
              {ui("状态：", "Status: ")}{alert.status} · {formatLocalTime(alert.updated_at)}
            </small>
            {alert.status === "active" && (
              <div className="row">
                <button
                  disabled={action.busy}
                  onClick={() =>
                    action.run(async () => {
                      await s.client.respondHealth(alert.id, {
                        version: alert.version,
                        action: "ack",
                      });
                      health.reload();
                      return ui("已确认告警", "Alert acknowledged");
                    })
                  }
                >
                  {ui("确认", "Confirm")}
                </button>
                <button
                  disabled={action.busy}
                  onClick={() =>
                    action.run(async () => {
                      await s.client.respondHealth(alert.id, {
                        version: alert.version,
                        action: "snooze",
                        snooze_minutes: 30,
                      });
                      health.reload();
                      return ui("已暂缓 30 分钟", "Snoozed for 30 minutes");
                    })
                  }
                >
                  {ui("暂缓 30 分钟", "Snooze 30 minutes")}
                </button>
              </div>
            )}
          </article>
        ))}
      <div className="backupRow">
        <details className="systemDetail">
          <summary>{ui("存储与备份", "Storage and backup")}</summary>
          <small>{ui("备份保存在当前中心「", "Backups are stored on hub “")}{s.label}{ui("」。换设备或维护前，请先创建备份并校验。", "”. Create and verify one before maintenance or changing devices.")}</small>
          <label className="check-item">
            <input type="checkbox" checked={includeAudio} disabled={action.busy} onChange={e=>setIncludeAudio(e.target.checked)}/>
            {ui("包含原始录音", "Include original recordings")}
          </label>
          <small>{includeAudio ? (s.mobile ? ui("缺少录音时将停止备份。", "Missing audio stops backup.") : ui("完整数据备份包含数据库和有效录音，录音缺失时会停止备份。", "Full backups include the database and valid recordings. Missing audio stops backup.")) : ui("仅备份数据库，恢复后无法从这份备份播放录音。", "Database only. Audio playback unavailable from this backup.")} {ui("两种备份均不含模型文件和登录密钥，恢复后需重新授权。", "Both exclude models and login secrets. Authorize again after restore.")}</small>
          <button
            className="primary"
            disabled={action.busy}
            onClick={() =>
              action.run(async () => {
                const m = await s.client.createBackup({ include_audio: includeAudio });
                if (includeAudio && !m.includes_audio) return ui("后端只创建了数据库备份，未包含录音。", "Database only. Audio excluded.");
                backups.reload();
                return (english ? `Backup created: ${m.filename}` : `已创建备份 ${m.filename}`);
              })
            }
          >
            {ui("创建备份", "Create backup")}
          </button>
          {backups.data?.items.map((b) => (
            <article key={b.backup_id} className="split">
              <div>
                <b>{b.filename}</b>
                <small>{b.includes_audio ? ui("完整数据 · 录音 ", "Full · Recordings ")+b.counts.audio+ui(" 条", " items") : ui("仅数据库 · 无录音文件", "Database only · No audio")}</small>
                <small title={fullLocalTime(b.created_at)}>
                  {formatLocalTime(b.created_at)}
                </small>
              </div>
              <button
                disabled={action.busy}
                onClick={() =>
                  action.run(async () => {
                    const v = await s.client.verifyBackup({
                      filename: b.filename,
                    });
                    return v.quick_check_ok && v.foreign_key_ok && v.checksum_matched !== false
                      ? (english ? `Verified: ${b.filename}` : `校验通过：${b.filename}`)
                      : (english ? `Verification failed: ${b.filename}` : `校验发现异常：${b.filename}`);
                  })
                }
              >
                {ui("校验", "Verify")}
              </button>
            </article>
          ))}
          {backups.data && !backups.data.items.length && <p>{ui("暂无备份记录", "No backups")}</p>}
        </details>
        <button className="link" onClick={backups.reload} disabled={action.busy || backups.pending}
          aria-label={ui("刷新备份", "Refresh backups")}>
          {ui("刷新备份", "Refresh")}
        </button>
      </div>
      {backups.error && <p role="alert">{backups.error}</p>}
      <UpdatesPanel s={s} />
      <ResourcesPanel s={s} />
      <details className="systemDetail">
        <summary>{ui("管理审计日志", "Admin audit log")}</summary>
        {audit.error && <p>{audit.error}</p>}
        {audit.data?.items.map((entry) => (
          <article key={entry.id}>
            <small title={fullLocalTime(entry.created_at)}>
              {formatLocalTime(entry.created_at)} · {entry.actor}
            </small>
            <p>
              {entry.action} · {entry.target}
            </p>
          </article>
        ))}
        {audit.data && !audit.data.items.length && <small>{ui("暂无审计记录", "No audit entries")}</small>}
      </details>
      <output aria-live="polite">{action.message}</output>
    </section>
  );
}
