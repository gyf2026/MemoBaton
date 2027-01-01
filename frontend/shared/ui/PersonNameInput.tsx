import { useMemo, useState } from "react";
import { matchKnownPeople, type KnownPerson } from "@memobaton/shared";
import { ui } from "../src/ui.ts";

export function PersonNameInput({
  label,
  name = "ownerName",
  value,
  onChange,
  knownPeople,
  disabled = false,
  required = true,
  maxLength = 30,
  placeholder,
  listId,
  showSelfButton = false,
  onSelfClick,
  selfLabel,
  isSelfActive = false,
  allowNewHint = true,
}: {
  label: string;
  name?: string;
  value: string;
  onChange: (nextValue: string, linked?: KnownPerson) => void;
  knownPeople: KnownPerson[];
  disabled?: boolean;
  required?: boolean;
  maxLength?: number;
  placeholder?: string;
  listId?: string;
  showSelfButton?: boolean;
  onSelfClick?: () => void;
  selfLabel?: string;
  isSelfActive?: boolean;
  allowNewHint?: boolean;
}) {
  const [dismissedQuery, setDismissedQuery] = useState("");
  const trimmed = value.trim();
  const normalized = trimmed.toLowerCase();
  const match = useMemo(
    () => matchKnownPeople(trimmed, knownPeople),
    [trimmed, knownPeople],
  );
  const showFuzzy =
    !match.exact && match.fuzzy.length > 0 && dismissedQuery !== normalized;

  return (
    <div className="person-name-field">
      <div className="voice-name">
        <label>
          {label}
          <input
            name={name}
            autoComplete="off"
            required={required}
            maxLength={maxLength}
            disabled={disabled}
            value={value}
            placeholder={placeholder}
            list={listId}
            onChange={(e) => {
              setDismissedQuery("");
              onChange(e.target.value);
            }}
          />
        </label>
        {showSelfButton && onSelfClick && selfLabel && (
          <button
            type="button"
            aria-pressed={isSelfActive}
            disabled={disabled}
            onClick={() => {
              setDismissedQuery("");
              onSelfClick();
            }}
          >
            {ui("我", "Me")}
          </button>
        )}
      </div>

      {match.exact && (
        <small className="person-match-hint is-linked">
          {ui(`已关联人物「${match.exact.name}」`, `Matched “${match.exact.name}”`)}
          {match.exact.voiceprintId ? ui(" · 已有声纹", " · Has voiceprint") : ""}
          {match.exact.aliases.length > 0
            ? ui(` · 别名：${match.exact.aliases.join("、")}`, ` · Aliases: ${match.exact.aliases.join(", ")}`)
            : ""}
        </small>
      )}

      {showFuzzy && (
        <div className="person-match-prompt" role="region" aria-label={ui("相似人物匹配", "Similar people")}>
          <div className="person-match-title">
            {ui("发现相似已有人物，是否关联？", "Found similar people. Link one?")}
          </div>
          {match.fuzzy.map((candidate) => (
            <div key={`${candidate.personNoteId ?? ""}:${candidate.voiceprintId ?? ""}:${candidate.name}`} className="person-match-item">
              <div className="person-match-meta">
                <strong>{candidate.name}</strong>
                {candidate.voiceprintId && <span className="person-badge">{ui("有声纹", "Voiceprint")}</span>}
                {candidate.aliases.length > 0 && (
                  <small>{ui("别名：", "Aliases: ")}{candidate.aliases.join("、")}</small>
                )}
                {candidate.note && <small>{candidate.note}</small>}
              </div>
              <button
                type="button"
                className="link"
                disabled={disabled}
                onClick={() => {
                  setDismissedQuery("");
                  onChange(candidate.name, candidate);
                }}
              >
                {ui("关联此人", "Link")}
              </button>
            </div>
          ))}
          <div className="person-match-actions">
            <button
              type="button"
              className="link"
              disabled={disabled}
              onClick={() => setDismissedQuery(normalized)}
            >
              {ui("不关联，创建新人物", "No, create new person")}
            </button>
          </div>
        </div>
      )}

      {!match.exact && !showFuzzy && allowNewHint && trimmed.length > 0 && (
        <small className="person-match-hint">
          {ui(`提交后将创建新人物「${trimmed}」`, `Will create new person “${trimmed}”`)}
        </small>
      )}
    </div>
  );
}
