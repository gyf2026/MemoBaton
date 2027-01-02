import type { GroupCenterEndpoint, PairingClaimResult, PairingPreviewResult } from "./types.ts";

// mobile_client is the wire name for interactive grants on any device.
// Capture-only credentials must never be spent by a browser console.
export function acceptsClientPairing(p: PairingPreviewResult, hasRecorder: boolean): boolean {
  if (!p.valid || !p.instance_id || !Array.isArray(p.scopes) || !p.scopes.length)
    return false;
  if (p.purpose === "mobile_client") return true;
  return hasRecorder && (p.purpose === "device_record" || p.purpose === "desktop_recorder") &&
    p.scopes.length === 1 && p.scopes[0] === "transcript:write";
}

export function matchesPreview(p: PairingPreviewResult, result: PairingClaimResult): boolean {
  const same = (a?: string[] | null, b?: string[] | null) =>
    a == null ? b == null : Array.isArray(a) && Array.isArray(b) &&
      a.length === b.length && a.every(value => b.includes(value)) && b.every(value => a.includes(value));
  return p.valid && !!p.instance_id && !!p.purpose && result.ok === true &&
    typeof result.token === "string" && !!result.token.trim() &&
    result.instance_id === p.instance_id && result.purpose === p.purpose &&
    (!p.id || result.link_id === p.id) && Array.isArray(result.scopes) &&
    same(p.scopes, result.scopes) && same(p.allowed_sources, result.allowed_sources);
}

export function filterGroupCenterAddresses(gc: GroupCenterEndpoint, cloud: boolean) {
  return gc.addresses.filter((a) =>
    cloud ? a.kind === "public_https" || a.kind === "tailscale_funnel" : a.kind !== "loopback",
  );
}

export function buildAgentSetupUrl(
  baseUrl: string,
  route: "remote" | "cloud",
  agentId?: string,
): string {
  const clean = baseUrl.trim().replace(/\/+$/, "");
  const suffix = agentId?.trim() ? `&agent_id=${encodeURIComponent(agentId.trim())}` : "";
  return `${clean}/#agent-setup=${route}${suffix}`;
}

export function parseAgentSetupHash(
  rawHash: string,
): { route: "remote" | "cloud"; agentId?: string } | null {
  if (!rawHash) return null;
  const cleaned = rawHash.startsWith("#") ? rawHash.slice(1) : rawHash;
  if (!cleaned.startsWith("agent-setup=")) return null;
  const params = new URLSearchParams(cleaned);
  const route = params.get("agent-setup");
  if (route !== "remote" && route !== "cloud") return null;
  const agentId = params.get("agent_id")?.trim() || undefined;
  return agentId ? { route, agentId } : { route };
}
