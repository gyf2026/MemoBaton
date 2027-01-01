import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from "react";
import type { RuleEnvelope } from "@memobaton/shared";
import type { Session } from "./session";

function candidate(file: RuleEnvelope, installed: number) {
  const edition: unknown = JSON.parse(file.payload)?.edition;
  if (typeof edition !== "number" || !Number.isSafeInteger(edition)) throw new Error("Invalid rule edition");
  return edition > installed ? { file, edition } : null;
}

type Candidate = ReturnType<typeof candidate>;
const Updates = createContext<{
  available: Candidate;
  check: (installed: number) => Promise<Candidate>;
  clear: () => void;
} | null>(null);

export function useRuleUpdates() {
  const updates = useContext(Updates);
  if (!updates) throw new Error("Missing RuleUpdates");
  return updates;
}

// Both workspaces remount by session.viewId, including when the grant changes.
export function RuleUpdates({ s, children }: { s: Session; children: ReactNode }) {
  const [available, setAvailable] = useState<Candidate>(null);
  const generation = useRef(0);
  const owner = s.scopes.includes("owner") || s.scopes.includes("admin");
  useEffect(() => {
    if (!owner) return;
    const ctl = new AbortController();
    const ticket = ++generation.current;
    async function automatic() {
      const info = await s.client.getRules({}, ctl.signal);
      if (!info.update_configured || ticket !== generation.current) return;
      // The hub coalesces automatic checks across clients for 24 hours.
      const file = await s.client.checkAutomaticRuleUpdate(ctl.signal);
      if (file && ticket === generation.current) setAvailable(candidate(file, info.rules.package.edition));
    }
    void automatic().catch(() => {}); // Background failures stay silent.
    return () => {
      generation.current++;
      ctl.abort();
    };
  }, [s, owner]);

  function clear() {
    generation.current++;
    setAvailable(null);
  }
  async function check(installed: number) {
    clear();
    const ticket = generation.current;
    const next = candidate(await s.client.checkOfficialRuleUpdate(), installed);
    if (ticket === generation.current) setAvailable(next);
    return next;
  }
  return <Updates.Provider value={{ available, check, clear }}>{children}</Updates.Provider>;
}
