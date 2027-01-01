import { useLayoutEffect, useState } from "react";
import { ui } from "../../shared/src/ui";
import { errorText } from "./hooks";
import type { Session } from "./session";

export function useHubName(s?: Session) {
  const [, refresh] = useState(0);
  useLayoutEffect(() => {
    if (!s) return;
    s.onNameChange = () => refresh(v => v + 1);
    return () => { s.onNameChange = undefined; };
  }, [s]);
}

export function HubName({ s, disabled }: { s: Session; disabled: boolean }) {
  const [draft, edit] = useState<string>();
  const [saving, save] = useState(false);
  const [error, fail] = useState("");
  if (!s.scopes.includes("owner") && !s.scopes.includes("admin")) return null;
  if (draft === undefined) return (
    <button type="button" className="link" disabled={disabled} onClick={() => edit(s.hubName)}>
      {ui("修改名称", "Rename hub")}
    </button>
  );
  return (
    <form onSubmit={async e => {
      e.preventDefault();
      if (!draft.trim() || saving || disabled) return;
      save(true);
      fail("");
      try {
        const result = await s.client.renameHub(draft.trim());
        s.setHubName(result.hub_name);
        edit(undefined);
      } catch (err) {
        fail(errorText(err));
      } finally {
        save(false);
      }
    }}>
      <label>
        {ui("记忆中心名称", "Hub name")}
        <input autoFocus required maxLength={64} value={draft} disabled={saving}
          onChange={e => edit(e.target.value)} />
      </label>
      <small>{ui("所有已连接设备都会显示新名称。", "All connected devices will show the new name.")}</small>
      {error && <p role="alert">{error}</p>}
      <div className="row">
        <button className="primary" disabled={disabled || saving || !draft.trim()}>{ui("保存", "Save")}</button>
        <button type="button" disabled={saving} onClick={() => { edit(undefined); fail(""); }}>{ui("取消", "Cancel")}</button>
      </div>
    </form>
  );
}
