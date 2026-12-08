export interface SkillSearchEntry {
  name: string;
  aliases?: readonly string[];
  secondary?: readonly string[];
}

const EXACT_BASE = 60_000;
const PREFIX_BASE = 50_000;
const WORD_SUBSTRING_BASE = 40_000;
const BOUNDARY_FUZZY_BASE = 30_000;
const SUBSTRING_BASE = 20_000;
const FUZZY_BASE = 10_000;
const SECONDARY_BASE = 1_000;

const MAX_DP_TARGET = 128;
const MAX_DP_QUERY = 64;

function isSeparator(ch: string): boolean {
  return ch === "-" || ch === "_" || ch === "/" || ch === "." || ch === " ";
}

function isBoundary(text: string, index: number): boolean {
  return index === 0 || isSeparator(text[index - 1]!);
}

function hasSubsequence(target: string, query: string): boolean {
  let qi = 0;
  for (let ti = 0; ti < target.length && qi < query.length; ti += 1) {
    if (target[ti] === query[qi]) qi += 1;
  }
  return qi === query.length;
}

function bestWordBoundarySubstring(target: string, query: string): number {
  let at = target.indexOf(query);
  while (at !== -1) {
    if (isBoundary(target, at)) return at;
    at = target.indexOf(query, at + 1);
  }
  return -1;
}

function bestSubsequenceScore(target: string, query: string, boundaryRunsOnly: boolean): number | null {
  const m = query.length;
  const n = target.length;
  if (m === 0 || m > n || n > MAX_DP_TARGET || m > MAX_DP_QUERY) return null;

  let prev = Array.from({ length: n }, () => Number.NEGATIVE_INFINITY);
  for (let j = 0; j < n; j += 1) {
    if (target[j] !== query[0]) continue;
    const boundary = isBoundary(target, j);
    if (boundaryRunsOnly && !boundary) continue;
    if (!boundaryRunsOnly && m < 3 && !boundary) continue;
    prev[j] = (j === 0 ? 30 : boundary ? 22 : 0) - Math.min(j, 15);
  }

  for (let i = 1; i < m; i += 1) {
    const next = Array.from({ length: n }, () => Number.NEGATIVE_INFINITY);
    for (let j = i; j < n; j += 1) {
      if (target[j] !== query[i]) continue;
      let score = Number.NEGATIVE_INFINITY;
      const boundary = isBoundary(target, j);
      if (prev[j - 1] !== Number.NEGATIVE_INFINITY) {
        score = Math.max(score, prev[j - 1]! + 18 + (boundary ? 12 : 0));
      }
      if (!boundaryRunsOnly || boundary) {
        const bonus = boundary ? 20 : 2;
        for (let k = i - 1; k <= j - 2; k += 1) {
          if (prev[k] === Number.NEGATIVE_INFINITY) continue;
          const gap = Math.min(j - k - 1, 10);
          score = Math.max(score, prev[k]! + bonus - gap);
        }
      }
      next[j] = score;
    }
    prev = next;
  }

  let best = Number.NEGATIVE_INFINITY;
  for (let j = m - 1; j < n; j += 1) {
    if (prev[j]! > best) best = prev[j]!;
  }
  return best === Number.NEGATIVE_INFINITY ? null : best;
}

export function scoreSkillName(targetRaw: string, queryRaw: string): number | null {
  const target = targetRaw.toLowerCase();
  const query = queryRaw.toLowerCase();
  if (!query || query.length > target.length) return null;
  if (target === query) return EXACT_BASE;
  if (target.startsWith(query)) return PREFIX_BASE - (target.length - query.length);
  const boundarySub = bestWordBoundarySubstring(target, query);
  if (boundarySub !== -1) return WORD_SUBSTRING_BASE - boundarySub * 2 - (target.length - query.length);
  if (!hasSubsequence(target, query)) return null;
  const boundaryFuzzy = bestSubsequenceScore(target, query, true);
  if (boundaryFuzzy !== null) return BOUNDARY_FUZZY_BASE + boundaryFuzzy - target.length;
  const sub = target.indexOf(query);
  if (sub !== -1) return SUBSTRING_BASE - sub * 2 - (target.length - query.length);
  const fuzzy = bestSubsequenceScore(target, query, false);
  if (fuzzy !== null) return FUZZY_BASE + fuzzy - target.length;
  return null;
}

function scoreSecondary(textRaw: string, token: string): number | null {
  const text = textRaw.toLowerCase();
  const at = text.indexOf(token);
  if (at === -1) return null;
  return SECONDARY_BASE + (isBoundary(text, at) ? 200 : 0) - Math.min(at, 200);
}

function scoreToken(entry: SkillSearchEntry, rawToken: string): number | null {
  let best: number | null = null;
  const nameToken = rawToken.startsWith("/") ? rawToken.slice(1) : rawToken;
  if (nameToken) {
    const primary = scoreSkillName(entry.name, nameToken);
    if (primary !== null) best = primary;
    if (entry.aliases) {
      for (const alias of entry.aliases) {
        const aliasScore = scoreSkillName(alias, nameToken);
        if (aliasScore !== null && (best === null || aliasScore > best)) best = aliasScore;
      }
    }
  }
  if (entry.secondary) {
    for (const field of entry.secondary) {
      const secondaryScore = scoreSecondary(field, rawToken);
      if (secondaryScore !== null && (best === null || secondaryScore > best)) best = secondaryScore;
    }
  }
  return best;
}

export function scoreSkillMatch(entry: SkillSearchEntry, query: string): number | null {
  const trimmed = query.trim().toLowerCase();
  if (!trimmed) return 0;
  let total = 0;
  for (const token of trimmed.split(/\s+/)) {
    const tokenScore = scoreToken(entry, token);
    if (tokenScore === null) return null;
    total += tokenScore;
  }
  return total;
}

export function filterAndRankSkills<T>(
  items: readonly T[],
  query: string,
  toEntry: (item: T) => SkillSearchEntry,
): T[] {
  if (!query.trim()) return [...items];
  const scored: Array<{ item: T; score: number; index: number }> = [];
  for (let index = 0; index < items.length; index += 1) {
    const item = items[index]!;
    const score = scoreSkillMatch(toEntry(item), query);
    if (score !== null) scored.push({ item, score, index });
  }
  scored.sort((a, b) => b.score - a.score || a.index - b.index);
  return scored.map((entry) => entry.item);
}
