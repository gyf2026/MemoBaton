export type RevisionOpKind = "equal" | "del" | "ins";

export interface RevisionOp {
  kind: RevisionOpKind;
  text: string;
}

interface Token {
  text: string;
  silent: boolean;
}

const PUNCT_OR_SPACE_CHAR = /[\s\p{P}]/u;
const CJK_CHAR = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u;
const DIGIT_CHAR = /[0-9]/;

function isSilentChar(ch: string, prev?: string, next?: string): boolean {
  // Keep percent / permille as content tokens so numeric meaning changes are never hidden.
  if (ch === "%" || ch === "‰") return false;
  // Keep numeric decimals/fractions (only when digits are on BOTH sides) and numeric signs
  // (only when followed by a digit), so "一共3." -> "一共3。" and "1. 讨论" -> "1、讨论" stay
  // silent punctuation while "3.5天" -> "3.8天" and "-5" -> "5" remain visible edits.
  if (
    (ch === "." || ch === "/") &&
    prev && DIGIT_CHAR.test(prev) &&
    next && DIGIT_CHAR.test(next)
  ) {
    return false;
  }
  if (
    (ch === "-" || ch === "+" || ch === "−") &&
    next && DIGIT_CHAR.test(next)
  ) {
    return false;
  }
  return PUNCT_OR_SPACE_CHAR.test(ch);
}

function tokenize(input: string): Token[] {
  const tokens: Token[] = [];
  const chars = Array.from(input);
  let i = 0;
  while (i < chars.length) {
    const ch = chars[i];
    if (isSilentChar(ch, chars[i - 1], chars[i + 1])) {
      let j = i + 1;
      while (j < chars.length && isSilentChar(chars[j], chars[j - 1], chars[j + 1])) j++;
      tokens.push({ text: chars.slice(i, j).join(""), silent: true });
      i = j;
    } else if (CJK_CHAR.test(ch)) {
      tokens.push({ text: ch, silent: false });
      i++;
    } else {
      let j = i + 1;
      while (
        j < chars.length &&
        !isSilentChar(chars[j], chars[j - 1], chars[j + 1]) &&
        !CJK_CHAR.test(chars[j])
      ) {
        j++;
      }
      tokens.push({ text: chars.slice(i, j).join(""), silent: false });
      i = j;
    }
  }
  return tokens;
}

function contentTokens(tokens: Token[]): string[] {
  const out: string[] = [];
  for (const tok of tokens) {
    if (!tok.silent) out.push(tok.text);
  }
  return out;
}

function pushOp(ops: RevisionOp[], kind: RevisionOpKind, text: string): void {
  if (!text) return;
  const last = ops[ops.length - 1];
  if (last && last.kind === kind) {
    last.text += text;
  } else {
    ops.push({ kind, text });
  }
}

const MAX_LCS_CELLS = 1_000_000;

/**
 * Aligns two sequences of content tokens and returns matched index pairs
 * in ascending order.
 */
function alignContent(raw: string[], rev: string[]): Array<[number, number]> {
  let prefix = 0;
  const minLen = Math.min(raw.length, rev.length);
  while (prefix < minLen && raw[prefix] === rev[prefix]) prefix++;

  let suffix = 0;
  while (
    suffix < minLen - prefix &&
    raw[raw.length - 1 - suffix] === rev[rev.length - 1 - suffix]
  ) {
    suffix++;
  }

  const pairs: Array<[number, number]> = [];
  for (let i = 0; i < prefix; i++) pairs.push([i, i]);

  const rawEnd = raw.length - suffix;
  const revEnd = rev.length - suffix;
  const m = rawEnd - prefix;
  const n = revEnd - prefix;

  if (m > 0 && n > 0 && m * n <= MAX_LCS_CELLS) {
    const stride = n + 1;
    const dp = new Int32Array((m + 1) * stride);
    for (let i = m - 1; i >= 0; i--) {
      const rTok = raw[prefix + i];
      const row = i * stride;
      const nextRow = (i + 1) * stride;
      for (let j = n - 1; j >= 0; j--) {
        if (rTok === rev[prefix + j]) {
          dp[row + j] = dp[nextRow + j + 1] + 1;
        } else {
          const down = dp[nextRow + j];
          const right = dp[row + j + 1];
          dp[row + j] = down >= right ? down : right;
        }
      }
    }

    let i = 0;
    let j = 0;
    while (i < m && j < n) {
      if (raw[prefix + i] === rev[prefix + j]) {
        pairs.push([prefix + i, prefix + j]);
        i++;
        j++;
      } else if (dp[(i + 1) * stride + j] >= dp[i * stride + j + 1]) {
        i++;
      } else {
        j++;
      }
    }
  }

  for (let k = 0; k < suffix; k++) {
    pairs.push([rawEnd + k, revEnd + k]);
  }
  return pairs;
}

/**
 * Returns true if raw -> revised contains any visible text edit after ignoring
 * pure punctuation and whitespace changes.
 */
export function hasVisibleRevision(raw: string, revised: string): boolean {
  if (raw === revised) return false;
  const rawContent = contentTokens(tokenize(raw));
  const revContent = contentTokens(tokenize(revised));
  if (rawContent.length !== revContent.length) return true;
  for (let i = 0; i < rawContent.length; i++) {
    if (rawContent[i] !== revContent[i]) return true;
  }
  return false;
}

/**
 * Computes word/character tracked-changes ops from `raw` to `revised`.
 *
 * Pure punctuation and whitespace additions, removals, or substitutions are
 * applied silently: the revised punctuation/whitespace is emitted as `equal`.
 *
 * Invariant: concatenating all `equal` and `ins` ops always equals `revised`.
 */
export function computeRevisionDiff(raw: string, revised: string): RevisionOp[] {
  if (raw === revised) {
    return revised ? [{ kind: "equal", text: revised }] : [];
  }

  const rawTokens = tokenize(raw);
  const revTokens = tokenize(revised);
  const rawContent = contentTokens(rawTokens);
  const revContent = contentTokens(revTokens);

  if (rawContent.length === 0 && revContent.length === 0) {
    return revised ? [{ kind: "equal", text: revised }] : [];
  }

  // Fast check: identical content tokens means only punctuation/whitespace changed.
  if (rawContent.length === revContent.length) {
    let same = true;
    for (let i = 0; i < rawContent.length; i++) {
      if (rawContent[i] !== revContent[i]) {
        same = false;
        break;
      }
    }
    if (same) {
      return revised ? [{ kind: "equal", text: revised }] : [];
    }
  }

  const pairs = alignContent(rawContent, revContent);
  const ops: RevisionOp[] = [];

  // Map each raw content index to the raw text span including internal whitespace
  // so deleted English phrases keep spaces ("foo bar" instead of "foobar").
  const rawContentTexts: string[] = [];
  for (let idx = 0; idx < rawTokens.length; idx++) {
    const t = rawTokens[idx];
    if (!t.silent) rawContentTexts.push(t.text);
  }
  const flushDel = (from: number, to: number) => {
    for (let k = from; k < to; k++) {
      const a = rawContentTexts[k];
      if (k > from && /[A-Za-z0-9]$/.test(rawContentTexts[k - 1]) && /^[A-Za-z0-9]/.test(a)) {
        pushOp(ops, "del", " ");
      }
      pushOp(ops, "del", a);
    }
  };

  let pairIdx = 0;
  let rawCursor = 0;
  let revCursor = 0;

  for (const tok of revTokens) {
    if (tok.silent) {
      pushOp(ops, "equal", tok.text);
      continue;
    }

    const nextPair = pairIdx < pairs.length ? pairs[pairIdx] : undefined;
    if (nextPair && nextPair[1] === revCursor) {
      // Flush any raw deletions that occurred strictly before this matched token.
      if (rawCursor < nextPair[0]) {
        flushDel(rawCursor, nextPair[0]);
        rawCursor = nextPair[0];
      }
      pushOp(ops, "equal", tok.text);
      rawCursor = nextPair[0] + 1;
      pairIdx++;
    } else {
      // Flush unmatched raw tokens belonging to this edit hunk before emitting insertions
      // so substitutions naturally render as del -> ins.
      const limit = nextPair ? nextPair[0] : rawContent.length;
      if (rawCursor < limit) {
        flushDel(rawCursor, limit);
        rawCursor = limit;
      }
      pushOp(ops, "ins", tok.text);
    }
    revCursor++;
  }

  // Flush any trailing deletions.
  if (rawCursor < rawContent.length) {
    flushDel(rawCursor, rawContent.length);
  }

  return ops;
}
