import type { PairingClaimResult, PairingPreviewResult } from "./types.ts";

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
