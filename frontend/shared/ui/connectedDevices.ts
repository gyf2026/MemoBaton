import type { Session } from "./session";
import { useRead, useSnapshot, useSourceLabels } from "./hooks";

type Devices = Awaited<ReturnType<Session["client"]["listDevices"]>>;
type Grants = Awaited<ReturnType<Session["client"]["listTokens"]>>;
async function deviceList(s: Session, signal: AbortSignal) {
  const result = await s.client.listDevices(signal);
  if (!Array.isArray(result.items) || result.items.some(item => !item?.id || !item.status)) throw Error();
  return result;
}

function connected({ items }: Devices, grants?: Pick<Grants, "tokens">) {
  const devices = items.filter(item => item.status === "active" && !item.removed_at);
  // Mobile claims already have device rows. Recorder ingress matches the grant
  // name against device IDs and sources, including removed registrations.
  const registered = new Set(items.flatMap(item => [item.id, item.source_name]));
  const recorders = [];
  if (!Array.isArray(grants?.tokens)) return { devices };
  for (const token of grants.tokens) {
    if (token.via !== "pair-link:device_record" && token.via !== "pair-link:desktop_recorder") continue;
    if (!token.name || !Array.isArray(token.scopes)) return { devices };
    if (token.revoked_at || !token.scopes.includes("transcript:write") || registered.has(token.name)) continue;
    registered.add(token.name);
    recorders.push({ id: token.id, name: token.name, label: token.display_name || token.name });
  }
  return { devices, recorders };
}

// Keep the management screen live. The More tab only needs the count.
export function useConnectedDevices(s: Session) {
  return useRead(async signal => {
    const [devices, grants] = await Promise.all([
      deviceList(s, signal),
      s.canListTokens ? s.client.listTokens(signal).catch(() => undefined) : undefined,
    ]);
    return connected(devices, grants);
  }, JSON.stringify([s.viewId, s.canListTokens]));
}

export function useDeviceCount(s: Session) {
  const grants = useSourceLabels(s);
  const list = useSnapshot(s, "deviceCount", signal => deviceList(s, signal));
  if (!list.data || !grants.data) return;
  const { devices, recorders } = connected(list.data, { tokens: grants.data });
  return recorders ? devices.length + recorders.length : undefined;
}
