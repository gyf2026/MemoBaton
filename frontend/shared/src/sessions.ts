export const STANDALONE_SESSION = "__standalone__";

const SYNTHETIC_TITLE_RE = /^title:[0-9a-f]{32,}$/i;

export function sessionFilterKey(
  agent: string | null | undefined,
  sessionId: string | null | undefined,
): string {
  const sid = (sessionId ?? "").trim();
  if (!sid) return STANDALONE_SESSION;
  return `${(agent ?? "").trim()}::${sid}`;
}

export function parseSessionFilterKey(
  key: string,
): { agent: string; sessionId: string } | null {
  if (!key) return null;
  if (key === STANDALONE_SESSION) {
    return { agent: "", sessionId: STANDALONE_SESSION };
  }
  const idx = key.indexOf("::");
  if (idx < 0) return { agent: "", sessionId: key };
  return { agent: key.slice(0, idx), sessionId: key.slice(idx + 2) };
}

export function cleanSessionTitle(
  title: string | null | undefined,
  sessionId?: string | null,
): string {
  const text = (title ?? "").trim();
  if (!text || SYNTHETIC_TITLE_RE.test(text)) return "";
  if (sessionId && text === sessionId && SYNTHETIC_TITLE_RE.test(sessionId)) {
    return "";
  }
  return text;
}

/** A narrower grant must retire the previous view, even if the source name is unchanged. */
export function accessKey(id: { source: string; scopes: string[]; allowed_sources?: string[] | null; non_project_visibility?: string }) {
  return JSON.stringify([
    id.source,
    id.non_project_visibility,
    [...id.scopes].sort(),
    id.allowed_sources && [...id.allowed_sources].sort(),
  ]);
}

export function isAgentGrant(t: { scopes: string[]; client?: string | null; via?: string | null }) {
  return (
    !t.scopes.includes("owner") &&
    !t.scopes.includes("device:management") &&
    !t.scopes.includes("center:exchange") &&
    t.client !== "center-member" &&
    !t.via?.startsWith("center") &&
    // An owner-created Agent can have any client label, including the console label.
    (t.client !== "desktop-console" || t.via === "admin-api" || t.via === "agent-preset-v1") &&
    !t.via?.startsWith("pair-link:") &&
    (t.via === "admin-api" ||
      t.scopes.includes("transcript:read") ||
      t.scopes.some((x) => /^(project|commitments|activity|profile|memory):|^admin$/.test(x)))
  );
}

export function oauthScopesAllowed(scopes: string[]) {
  return Array.isArray(scopes) && scopes.every(scope => typeof scope === "string" &&
    (scope === "transcript:read" || !scope.startsWith("transcript:")) &&
    !["owner", "admin", "all_projects", "device:management", "recording:upload", "audio:upload"].includes(scope));
}
