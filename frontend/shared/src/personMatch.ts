import type { MemoryItem, PersonNote, VoiceprintProfile } from "./types.ts";

export interface KnownPerson {
  name: string;
  aliases: string[];
  note?: string;
  voiceprintId?: string;
  personNoteId?: number;
}

export interface PersonMatchResult {
  exact?: KnownPerson;
  fuzzy: KnownPerson[];
}

export function mergeKnownPeople(
  notes: PersonNote[] = [],
  profiles: Array<Pick<VoiceprintProfile, "id" | "label">> = [],
): KnownPerson[] {
  const result: KnownPerson[] = [];
  const byName = new Map<string, KnownPerson>();

  for (const note of notes) {
    const name = note.name.trim();
    if (!name) continue;
    const key = name.toLowerCase();
    const existing = byName.get(key);
    if (existing) {
      existing.personNoteId = note.id ?? existing.personNoteId;
      existing.note = note.note || existing.note;
      existing.aliases = Array.from(new Set([...existing.aliases, ...note.aliases.map((a) => a.trim()).filter(Boolean)]));
      continue;
    }
    const entry: KnownPerson = {
      name,
      aliases: Array.from(new Set(note.aliases.map((a) => a.trim()).filter(Boolean))),
      note: note.note || undefined,
      personNoteId: note.id,
    };
    byName.set(key, entry);
    result.push(entry);
  }

  for (const profile of profiles) {
    const label = profile.label.trim();
    if (!label) continue;
    const key = label.toLowerCase();
    const exact = byName.get(key);
    if (exact) {
      exact.voiceprintId = profile.id;
      continue;
    }
    const aliasMatch = result.find(
      (p) => !p.voiceprintId && p.aliases.some((a) => a.toLowerCase() === key),
    );
    if (aliasMatch) {
      aliasMatch.voiceprintId = profile.id;
      continue;
    }
    const entry: KnownPerson = {
      name: label,
      aliases: [],
      voiceprintId: profile.id,
    };
    byName.set(key, entry);
    result.push(entry);
  }

  return result;
}

function levenshtein(a: string, b: string): number {
  if (a === b) return 0;
  if (!a.length) return b.length;
  if (!b.length) return a.length;
  const prev = new Array<number>(b.length + 1);
  const curr = new Array<number>(b.length + 1);
  for (let j = 0; j <= b.length; j += 1) prev[j] = j;
  for (let i = 1; i <= a.length; i += 1) {
    curr[0] = i;
    for (let j = 1; j <= b.length; j += 1) {
      const cost = a[i - 1] === b[j - 1] ? 0 : 1;
      curr[j] = Math.min(prev[j] + 1, curr[j - 1] + 1, prev[j - 1] + cost);
    }
    for (let j = 0; j <= b.length; j += 1) prev[j] = curr[j];
  }
  return prev[b.length];
}

function isCjk(text: string): boolean {
  return /[\u3400-\u9fff]/.test(text);
}

function sharedCharRatio(a: string, b: string): number {
  const sa = new Set(Array.from(a));
  const sb = new Set(Array.from(b));
  let shared = 0;
  for (const ch of sa) {
    if (sb.has(ch)) shared += 1;
  }
  return shared / Math.max(sa.size, sb.size);
}

function scoreCandidate(q: string, candRaw: string): number {
  const cand = candRaw.trim().toLowerCase();
  if (!cand) return 0;
  if (cand === q) return 100;
  if (cand.length >= 2 && q.length >= 1 && (cand.includes(q) || (q.length >= 2 && q.includes(cand)))) {
    return 80 + Math.min(q.length, cand.length);
  }
  const maxLen = Math.max(q.length, cand.length);
  const dist = levenshtein(q, cand);
  if (maxLen >= 5 && dist <= 2) return 70 - dist * 5;
  if (maxLen >= 2 && dist <= 1) return 68;
  if (isCjk(q) && isCjk(cand) && q.length >= 2 && cand.length >= 2) {
    const ratio = sharedCharRatio(q, cand);
    if (ratio >= 0.5) return Math.round(50 + ratio * 15);
  }
  return 0;
}

export function matchKnownPeople(query: string, people: KnownPerson[]): PersonMatchResult {
  const q = query.trim().toLowerCase();
  if (!q) return { fuzzy: [] };

  const exact = people.find((p) => p.name.trim().toLowerCase() === q);
  const scored: Array<{ person: KnownPerson; score: number }> = [];

  for (const person of people) {
    if (exact && person === exact) continue;
    let best = scoreCandidate(q, person.name);
    for (const alias of person.aliases) {
      const s = scoreCandidate(q, alias);
      if (s > best) best = s;
    }
    if (best > 0) {
      scored.push({ person, score: best });
    }
  }

  scored.sort((a, b) => b.score - a.score || a.person.name.localeCompare(b.person.name));
  return {
    exact,
    fuzzy: scored.slice(0, 3).map((item) => item.person),
  };
}

const GENERIC_SPEAKER_RE = /^(说话人|speaker|其他说话人|未知|unknown)\b/i;
const SELF_TOKENS = new Set(["我", "me", "本人", "self"]);

export function matchMemoryPeople(
  item: Pick<MemoryItem, "kind" | "speaker_label" | "speaker" | "details">,
  knownPeople: KnownPerson[],
  selfLabel = "我",
): string[] {
  const lookup = new Map<string, string>();
  let selfPersonName: string | undefined;

  for (const person of knownPeople) {
    const canonical = person.name.trim();
    if (!canonical) continue;
    const lowerName = canonical.toLowerCase();
    lookup.set(lowerName, canonical);
    const aliases = person.aliases.map((a) => a.trim()).filter(Boolean);
    if (!selfPersonName && (lowerName === "我" || lowerName === "me" || aliases.some((a) => SELF_TOKENS.has(a.toLowerCase())))) {
      selfPersonName = canonical;
    }
    for (const alias of aliases) {
      const lowerAlias = alias.toLowerCase();
      if (!lookup.has(lowerAlias)) lookup.set(lowerAlias, canonical);
    }
  }

  const canonicalSelf = selfPersonName || selfLabel;
  for (const tok of SELF_TOKENS) {
    lookup.set(tok, canonicalSelf);
  }

  const candidates: string[] = [];
  if (item.kind === "segment") {
    if (typeof item.speaker_label === "string") candidates.push(item.speaker_label);
    if (typeof item.speaker === "string") candidates.push(item.speaker);
  } else {
    const participants = item.details?.participants;
    if (Array.isArray(participants)) {
      for (const v of participants) {
        if (typeof v === "string") candidates.push(v);
      }
    }
    const people = item.details?.people;
    if (Array.isArray(people)) {
      for (const v of people) {
        if (typeof v === "string") candidates.push(v);
      }
    }
  }

  const resolveCandidate = (raw: string): string | undefined => {
    const trimmed = raw.trim();
    if (!trimmed || GENERIC_SPEAKER_RE.test(trimmed)) return undefined;
    const direct = lookup.get(trimmed.toLowerCase());
    if (direct) return direct;

    const stripped = trimmed.replace(/\s*[（(][^）)]*[）)]\s*$/, "").trim();
    if (stripped && stripped !== trimmed && !GENERIC_SPEAKER_RE.test(stripped)) {
      const hit = lookup.get(stripped.toLowerCase());
      if (hit) return hit;
    }

    const parenMatch = trimmed.match(/[（(]([^）)]+)[）)]/);
    if (parenMatch) {
      for (const part of parenMatch[1].split(/[,，、/]/)) {
        const token = part.trim();
        if (!token || GENERIC_SPEAKER_RE.test(token)) continue;
        const hit = lookup.get(token.toLowerCase());
        if (hit) return hit;
      }
    }
    return undefined;
  };

  const matched: string[] = [];
  const seen = new Set<string>();
  for (const cand of candidates) {
    const resolved = resolveCandidate(cand);
    if (resolved && !seen.has(resolved)) {
      seen.add(resolved);
      matched.push(resolved);
    }
  }

  const selfIdx = matched.indexOf(canonicalSelf);
  if (selfIdx > 0) {
    matched.splice(selfIdx, 1);
    matched.unshift(canonicalSelf);
  }
  return matched;
}
