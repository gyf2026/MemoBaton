import { ui } from "../../shared/src/ui.ts";
import "./pairing-options.css";

const managementHint = ui(
  "此链接授予完整所有者权限。持有者可查看和删除全部数据、修改中心设置、管理 Agent 授权，并将所有者权限授予其他设备。仅限本人可信设备，请勿转发。",
  "This link grants full owner access to all hub data, including deletion, settings, Agent grants and granting owner access to other devices. Use only on your own trusted device. Never forward the link.",
);

export function PairingWarning({ preview }: { preview: { grants_owner?: boolean; scopes?: string[] } }) {
  if (!preview.grants_owner && !preview.scopes?.includes("owner") && !preview.scopes?.includes("admin")) return null;
  return <p role="alert">{managementHint}</p>;
}

export const purposes = [
  { id: "mobile_client", label: ui("客户端", "Client"), defaultName: "my-client" },
  { id: "device_record", label: ui("录音设备", "Recorder"), defaultName: "remote-recorder" },
  { id: "browser", label: ui("浏览器访问", "Browser"), defaultName: "browser-client" },
] as const;
export type Purpose = typeof purposes[number]["id"];

export const browserTargets = [
  { id: "mobile", label: ui("手机浏览器链接", "Mobile browser link") },
  { id: "desktop", label: ui("电脑浏览器链接", "Desktop browser link") },
] as const;
export type BrowserTarget = typeof browserTargets[number]["id"];

export function pairingApiPurpose(purpose: Purpose): "mobile_client" | "device_record" {
  return purpose === "device_record" ? "device_record" : "mobile_client";
}

export function formatPairingUrl(url: string, purpose: Purpose, browserTarget: BrowserTarget): string {
  if (purpose === "browser" && browserTarget === "desktop") {
    return url.replace(/\/mobile\/?(#pair=)/, "/$1");
  }
  return url;
}

export function PairingPurposeFields({ purpose, change, owner, browserTarget = "mobile", setBrowserTarget }: {
  purpose: Purpose;
  change: (value: Purpose) => void;
  owner: boolean;
  access?: string;
  setAccess?: (value: string) => void;
  browserTarget?: BrowserTarget;
  setBrowserTarget?: (value: BrowserTarget) => void;
}) {
  const label = ui("配对用途", "Pairing purpose");
  const browserLabel = ui("浏览器类型", "Browser type");
  return <>
    <span>{label}</span>
    <PairingOptions label={label} options={purposes} value={purpose} change={change} />
    {purpose === "mobile_client" && <>
      <small>{ui("手机和电脑客户端通用，统一授予完整所有者权限。电脑托盘会打开网页确认，不会切换录音目标。", "For mobile and desktop client apps. Grants full owner access. The desktop tray opens a browser for confirmation and keeps the recording destination unchanged.")}</small>
      {owner && <small>{managementHint}</small>}
    </>}
    {purpose === "device_record" && <small>{ui(
      "仅可上传录音，不能查看历史或管理中心。请在电脑托盘或支持一次性配对的录音设备上兑换链接。",
      "Upload only. No history or management access. Redeem the link in the desktop tray or on a recorder that supports one-time pairing.",
    )}</small>}
    {purpose === "browser" && <>
      {setBrowserTarget && <>
        <span>{browserLabel}</span>
        <PairingOptions label={browserLabel} options={browserTargets} value={browserTarget} change={setBrowserTarget} />
      </>}
      <small>{ui(
        "无需安装客户端。在目标浏览器打开一次性链接完成配对后，直接收藏页面网址即可下次免密访问。",
        "No client app required. Open the one-time link in the target browser to pair, then bookmark the clean URL for passwordless access next time.",
      )}</small>
      {owner && <small>{managementHint}</small>}
    </>}
  </>;
}

export function PairingOptions<T extends string>({ label, options, value, change }: {
  label: string;
  options: readonly { id: T; label: string }[];
  value: T;
  change: (id: T) => void;
}) {
  return <div role="group" aria-label={label} className="pairingOptions">
    {options.map(option => <button key={option.id} type="button" className="typeBtn"
      aria-pressed={option.id === value} onClick={() => change(option.id)}>{option.label}</button>)}
  </div>;
}
