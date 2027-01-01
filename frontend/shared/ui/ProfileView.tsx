import { ui } from "../../shared/src/ui.ts";
import { useMemo, useState } from "react";
import { formatLocalTime, sourceLabel } from "./domain";
import { useAction, useRead, useSourceLabels } from "./hooks";
import { Logo } from "./Logo";
import { Modal } from "./Modal";
import type { Session } from "./session";
import { Icon } from "./Visual";
import "./profile.css";

const CATEGORIES = [
  { id: "preference", label: ui("偏好", "Preference") },
  { id: "identity", label: ui("身份", "Identity") },
  { id: "background", label: ui("背景", "Background") },
  { id: "workflow", label: ui("工作流", "Workflow") },
  { id: "constraint", label: ui("长期约束", "Constraint") },
  { id: "note", label: ui("补充备注", "Note") },
] as const;

const CATEGORY_LABELS = new Map<string, string>(CATEGORIES.map((c) => [c.id, c.label]));

type ProfileData = Awaited<ReturnType<Session["client"]["getProfile"]>>;
type ProfileFact = ProfileData["facts"][number];

type AgentGroup = {
  source: string;
  displayName: string;
  isOwner: boolean;
  latestUpdatedAt: string;
  facts: ProfileFact[];
};

export function ProfileView({ s }: { s: Session }) {
  const [selectedSource, setSelectedSource] = useState("");
  const [adding, setAdding] = useState(false);
  const [notice, setNotice] = useState("");
  const action = useAction();
  const tokens = useSourceLabels(s);
  const profile = useRead((signal) => s.client.getProfile(undefined, signal));
  const data = profile.data;

  const groups = useMemo<AgentGroup[]>(() => {
    const facts = data?.facts ?? [];
    const grouped = new Map<string, ProfileFact[]>();
    for (const fact of facts) {
      const list = grouped.get(fact.source) ?? [];
      list.push(fact);
      grouped.set(fact.source, list);
    }
    const items: AgentGroup[] = [];
    for (const [source, list] of grouped.entries()) {
      const isOwner = source === "owner";
      const fallbackLabel = list.find((f) => f.source_label)?.source_label || source;
      const resolved = sourceLabel(source, tokens.data);
      const displayName = isOwner
        ? ui("主人 / 手动补充", "Owner / Manual")
        : resolved !== source
          ? resolved
          : fallbackLabel;
      const latestUpdatedAt = list.reduce(
        (latest, f) => (f.updated_at > latest ? f.updated_at : latest),
        "",
      );
      items.push({ source, displayName, isOwner, latestUpdatedAt, facts: list });
    }
    items.sort((a, b) => {
      if (a.isOwner !== b.isOwner) return a.isOwner ? 1 : -1;
      return b.latestUpdatedAt.localeCompare(a.latestUpdatedAt);
    });
    return items;
  }, [data?.facts, tokens.data]);

  const activeSource = groups.some((g) => g.source === selectedSource) ? selectedSource : "";
  const visibleGroups = activeSource ? groups.filter((g) => g.source === activeSource) : groups;
  const totalFacts = data?.facts.length ?? 0;

  async function synthesize() {
    setNotice("");
    await action.run(async () => {
      const res = await s.client.synthesizeProfile();
      setNotice(
        res.synthesized
          ? ui("已更新综合画像摘要", "Synthesized profile updated")
          : ui("暂无可整理的画像事实", "No profile facts to synthesize"),
      );
      profile.reload();
    });
  }

  async function remove(fact: ProfileFact) {
    if (!window.confirm(ui(`删除画像条目「${fact.fact_key}」？`, `Delete profile fact "${fact.fact_key}"?`))) return;
    setNotice("");
    await action.run(async () => {
      await s.client.deleteProfileFact(fact.id);
      profile.reload();
    });
  }

  return (
    <section className="box settings profile-section" aria-label={ui("记忆画像", "Memory profile")}>
      <div className="profile-header">
        <h2>
          <Icon name="sparkles" size={19} />
          {ui("记忆画像", "Memory profile")}
        </h2>
        <div className="profile-header-actions">
          <button
            type="button"
            className="profile-btn"
            disabled={action.busy}
            onClick={() => setAdding(true)}
          >
            <Icon name="plus" size={14} />
            {ui("补充条目", "Add")}
          </button>
          <button
            type="button"
            className="profile-btn is-accent"
            disabled={action.busy || !totalFacts}
            onClick={synthesize}
          >
            <Icon name="sparkles" size={14} />
            {action.busy ? ui("整理中…", "Synthesizing…") : ui("综合整理", "Synthesize")}
          </button>
        </div>
      </div>

      <p className="profile-intro">
        {ui(
          "按上报的 Agent 分别展示用户长期画像，手动补充单独归组。未配置大模型时也能按来源查看。",
          "Long-term user profiles grouped by reporting Agent, with manual entries separated.",
        )}
      </p>

      {notice && <p className="profile-notice" role="status">{notice}</p>}
      {action.message && <p role="alert">{action.message}</p>}
      {profile.error && (
        <p role="alert">
          {profile.error}
          <button type="button" className="link" onClick={profile.reload}>
            {ui("重试", "Retry")}
          </button>
        </p>
      )}

      {data?.synthesized && (
        <article className="profile-summary-card">
          <div className="profile-summary-head">
            <strong>
              <Icon name="sparkles" size={14} />
              {ui("综合画像摘要", "Synthesized summary")}
            </strong>
            <small>{ui("更新于 ", "Updated ")}{formatLocalTime(data.synthesized.updated_at)}</small>
          </div>
          <p className="profile-summary-body">{data.synthesized.text}</p>
        </article>
      )}

      {groups.length > 1 && (
        <div className="profile-tabs" role="group" aria-label={ui("按 Agent 筛选画像", "Filter profiles by Agent")}>
          <button
            type="button"
            className="profile-tab"
            aria-pressed={!activeSource}
            onClick={() => setSelectedSource("")}
          >
            {ui("全部", "All")}
            <span className="profile-tab-count">{totalFacts}</span>
          </button>
          {groups.map((g) => (
            <button
              key={g.source}
              type="button"
              className="profile-tab"
              aria-pressed={activeSource === g.source}
              onClick={() => setSelectedSource(g.source)}
            >
              {g.displayName}
              <span className="profile-tab-count">{g.facts.length}</span>
            </button>
          ))}
        </div>
      )}

      {!data && !profile.error ? (
        <p className="profile-empty" role="status">{ui("正在读取…", "Loading…")}</p>
      ) : visibleGroups.length > 0 ? (
        <div className={"profile-agent-grid" + (visibleGroups.length === 1 ? " is-single" : "")}>
          {visibleGroups.map((group) => (
            <article className="profile-agent-card" key={group.source}>
              <div className="profile-agent-head">
                {group.isOwner ? (
                  <span className="profile-owner-avatar" aria-hidden="true">
                    <Icon name="users" size={16} />
                  </span>
                ) : (
                  <Logo name={group.displayName} />
                )}
                <div className="profile-agent-title">
                  <strong>{group.displayName}</strong>
                  <small>
                    {ui(`${group.facts.length} 条画像`, `${group.facts.length} facts`)}
                    {group.latestUpdatedAt && ` · ${ui("更新于 ", "Updated ")}${formatLocalTime(group.latestUpdatedAt)}`}
                  </small>
                </div>
              </div>
              <div className="profile-fact-list">
                {group.facts.map((fact) => (
                  <div className="profile-fact-item" key={fact.id}>
                    <div className="profile-fact-meta">
                      <span className="profile-cat" data-cat={fact.category}>
                        {CATEGORY_LABELS.get(fact.category) ?? fact.category}
                      </span>
                      <span className="profile-fact-key">{fact.fact_key}</span>
                      {fact.confirmed && (
                        <span className="profile-confirmed">{ui("已确认", "Confirmed")}</span>
                      )}
                      <button
                        type="button"
                        className="profile-fact-delete"
                        disabled={action.busy}
                        onClick={() => void remove(fact)}
                      >
                        {ui("删除", "Delete")}
                      </button>
                    </div>
                    <p className="profile-fact-text">{fact.statement}</p>
                  </div>
                ))}
              </div>
            </article>
          ))}
        </div>
      ) : (
        <p className="profile-empty">
          {ui("暂无 Agent 上报或手动补充的画像条目。", "No profile facts yet.")}
        </p>
      )}

      {adding && (
        <AddProfileFactModal
          s={s}
          close={() => setAdding(false)}
          saved={() => {
            setAdding(false);
            setNotice(ui("已保存画像条目", "Profile fact saved"));
            profile.reload();
          }}
        />
      )}
    </section>
  );
}

function AddProfileFactModal({
  s,
  close,
  saved,
}: {
  s: Session;
  close: () => void;
  saved: () => void;
}) {
  const [category, setCategory] = useState("preference");
  const [factKey, setFactKey] = useState("");
  const [statement, setStatement] = useState("");
  const action = useAction();
  return (
    <Modal
      title={ui("补充记忆画像", "Add profile fact")}
      close={() => {
        if (!action.busy) close();
      }}
    >
      <form
        className="context-form"
        onSubmit={(e) => {
          e.preventDefault();
          if (!factKey.trim() || !statement.trim()) return;
          void action.run(async () => {
            await s.client.upsertProfileFact({
              category,
              fact_key: factKey.trim(),
              statement: statement.trim(),
              confirmed: true,
            });
            saved();
          });
        }}
      >
        <label>
          {ui("分类", "Category")}
          <select value={category} onChange={(e) => setCategory(e.target.value)}>
            {CATEGORIES.map((c) => (
              <option key={c.id} value={c.id}>{c.label}</option>
            ))}
          </select>
        </label>
        <label>
          {ui("主题键", "Key")}
          <input
            required
            value={factKey}
            onChange={(e) => setFactKey(e.target.value)}
            maxLength={80}
            placeholder={ui("例如：language、reply_style", "e.g. language, reply_style")}
          />
        </label>
        <label>
          {ui("内容描述", "Description")}
          <textarea
            required
            rows={3}
            value={statement}
            onChange={(e) => setStatement(e.target.value)}
            maxLength={500}
            placeholder={ui("填写长期偏好、背景或工作习惯", "Long-term preference, background, or workflow")}
          />
        </label>
        {action.message && <p role="alert">{action.message}</p>}
        <footer>
          <button type="button" disabled={action.busy} onClick={close}>
            {ui("取消", "Cancel")}
          </button>
          <button className="primary" disabled={action.busy || !factKey.trim() || !statement.trim()}>
            {ui("保存", "Save")}
          </button>
        </footer>
      </form>
    </Modal>
  );
}
