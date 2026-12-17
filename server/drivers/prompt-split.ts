import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { DATA_DIR } from "../config.ts";
import { writeFileAtomic } from "../atomic.ts";
import type { SendTurnInput, VolatileSection } from "../contracts.ts";

export interface PromptHalves {
  stable: string | null;
  volatile: string;
}

export function promptHalves(
  turn: Pick<SendTurnInput, "system" | "systemStable" | "systemVolatile">,
): PromptHalves {
  const { systemStable, systemVolatile } = turn;
  if (typeof systemStable !== "string" || typeof systemVolatile !== "string") {
    return { stable: null, volatile: "" };
  }
  return { stable: systemStable, volatile: systemVolatile };
}

export const VOLATILE_CONTEXT_NOTE_PREFIX =
  "Context from OpenMyBot updated since this conversation started; it replaces any earlier copy:";

export const VOLATILE_CONTEXT_DIFF_NOTE_PREFIX =
  "Context from OpenMyBot updated since the last turn (only changed sections; earlier unchanged sections still apply):";

export const VOLATILE_CONTEXT_CLEARED_NOTE =
  "The OpenMyBot context notes from earlier in this conversation have been cleared; the standing instructions still apply.";

const VOLATILE_SECTION_LABELS: Readonly<Record<string, string>> = {
  memory: "Memory",
  "computers-now": "Their computers now",
  mentions: "Mentions",
  outstanding: "Outstanding handoffs",
  "teammate-questions": "Teammate questions",
  "long-waits": "Waiting on the person",
  recent: "Recent conversations",
  availability: "Team availability",
  "active-routines": "Active automations",
  plan: "Surface",
  "room-plan": "Room surface",
  assignment: "Assignment",
  "routine-execution": "Routine execution",
  "automation-reply": "Automation reply",
  "skill-instructions": "Skill instructions",
  playbooks: "Playbooks",
  device: "Device",
  "device-place": "Device place",
  files: "File locations",
  "tool-bridge": "Tool search",
};

const isFingerprint = (value: unknown): value is string => typeof value === "string" && /^[0-9a-f]{64}$/.test(value);

function groupVolatileSections(sections: ReadonlyArray<VolatileSection>): Array<{ id: string; text: string; hash: string }> {
  const byId = new Map<string, string>();
  for (const section of sections) {
    if (!section.id || !section.text.trim()) continue;
    byId.set(section.id, (byId.get(section.id) ?? "") + section.text);
  }
  const grouped: Array<{ id: string; text: string; hash: string }> = [];
  for (const [id, text] of byId) {
    const trimmed = text.trim();
    if (!trimmed) continue;
    grouped.push({ id, text: trimmed, hash: digest(trimmed) });
  }
  return grouped;
}

export function volatileSectionHashes(sections: ReadonlyArray<VolatileSection>): Record<string, string> {
  const hashes: Record<string, string> = {};
  for (const section of groupVolatileSections(sections)) hashes[section.id] = section.hash;
  return hashes;
}

export function parseVolatileSectionHashes(raw: unknown): Record<string, string> | undefined {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return undefined;
  const parsed: Record<string, string> = {};
  for (const [key, value] of Object.entries(raw as Record<string, unknown>)) {
    if (!key || !isFingerprint(value)) return undefined;
    parsed[key] = value;
  }
  return parsed;
}

function formatClearedSection(id: string): string {
  const label = Object.hasOwn(VOLATILE_SECTION_LABELS, id) ? VOLATILE_SECTION_LABELS[id] : undefined;
  return label ? `${label} (${id})` : id;
}

interface VolatileSectionDiff {
  kind: "unchanged" | "cleared" | "full" | "diff";
  changedBody: string;
  clearedLine: string;
}

function computeVolatileSectionDiff(
  previous: Readonly<Record<string, string>>,
  current: ReadonlyArray<VolatileSection>,
): VolatileSectionDiff {
  const grouped = groupVolatileSections(current);
  const previousKeys = Object.keys(previous);
  if (grouped.length === 0) {
    return { kind: previousKeys.length > 0 ? "cleared" : "unchanged", changedBody: "", clearedLine: "" };
  }
  if (previousKeys.length === 0) {
    return { kind: "full", changedBody: "", clearedLine: "" };
  }
  const currentIds = new Set(grouped.map((section) => section.id));
  const changed = grouped.filter((section) => !Object.hasOwn(previous, section.id) || previous[section.id] !== section.hash);
  const cleared = previousKeys.filter((id) => !currentIds.has(id));
  if (changed.length === 0 && cleared.length === 0) {
    return { kind: "unchanged", changedBody: "", clearedLine: "" };
  }
  const unchangedCount = grouped.length - changed.length;
  if (unchangedCount === 0) {
    return { kind: "full", changedBody: "", clearedLine: "" };
  }
  const changedBody = changed.map((section) => section.text).join("\n\n");
  const clearedLine = cleared.length > 0
    ? `Cleared sections (no longer active): ${cleared.map(formatClearedSection).join(", ")}.`
    : "";
  return { kind: "diff", changedBody, clearedLine };
}

export function diffVolatileSectionsNote(
  previous: Readonly<Record<string, string>>,
  current: ReadonlyArray<VolatileSection>,
  fallbackVolatile: string,
): string {
  const diff = computeVolatileSectionDiff(previous, current);
  if (diff.kind === "unchanged") return "";
  if (diff.kind === "cleared") return VOLATILE_CONTEXT_CLEARED_NOTE;
  if (diff.kind === "full") return volatileContextNote(fallbackVolatile, Object.keys(previous).length > 0);
  return [VOLATILE_CONTEXT_DIFF_NOTE_PREFIX, diff.changedBody, diff.clearedLine].filter(Boolean).join("\n\n");
}

export function selectVolatileNote(options: {
  volatile: string;
  sections?: ReadonlyArray<VolatileSection>;
  previousVolatile?: string;
  previousSections?: Readonly<Record<string, string>>;
  mentionTurn?: boolean;
  forceFull?: boolean;
}): string {
  const { volatile, sections, previousVolatile, previousSections, mentionTurn, forceFull } = options;
  if (!mentionTurn && !forceFull && previousVolatile === volatile) return "";
  if (!mentionTurn && !forceFull && previousSections !== undefined && sections !== undefined) {
    return diffVolatileSectionsNote(previousSections, sections, volatile);
  }
  return volatileContextNote(volatile, Boolean(previousVolatile));
}

export function volatileContextNote(volatile: string, hadVolatile: boolean): string {
  const text = volatile.trim();
  if (text) return VOLATILE_CONTEXT_NOTE_PREFIX + "\n\n" + text;
  return hadVolatile ? VOLATILE_CONTEXT_CLEARED_NOTE : "";
}

export function withContextNote(note: string, text: string): string {
  if (!note) return text;
  return text ? note + "\n\n" + text : note;
}

export interface PromptSplitReceipt {
  stable: string;
  volatile: string;
  volatileSections?: Record<string, string>;
  turnsSinceFull?: number;
  lastUsed?: number;
  peakUsed?: number;
}

const digest = (value: string) => createHash("sha256").update(value).digest("hex");

const EMPTY_FINGERPRINT = digest("");

export function promptSplitFingerprints(
  stable: string,
  volatile: string,
  volatileSections?: ReadonlyArray<VolatileSection>,
): PromptSplitReceipt {
  return {
    stable: digest(stable),
    volatile: digest(volatile),
    ...(volatileSections !== undefined ? { volatileSections: volatileSectionHashes(volatileSections) } : {}),
  };
}

const receiptPath = (scope: string, key: string) =>
  join(DATA_DIR, "prompt-split", digest(JSON.stringify([scope, key])) + ".json");

export function readPromptSplitReceipt(scope: string, key: string): PromptSplitReceipt | null {
  try {
    const raw = JSON.parse(readFileSync(receiptPath(scope, key), "utf8")) as unknown;
    if (raw && typeof raw === "object" && !Array.isArray(raw)) {
      const record = raw as { stable?: unknown; volatile?: unknown; volatileSections?: unknown; turnsSinceFull?: unknown; lastUsed?: unknown; peakUsed?: unknown };
      if (typeof record.stable === "string" && typeof record.volatile === "string") {
        const volatileSections = parseVolatileSectionHashes(record.volatileSections);
        return {
          stable: record.stable,
          volatile: record.volatile,
          ...(volatileSections !== undefined ? { volatileSections } : {}),
          ...(typeof record.turnsSinceFull === "number" ? { turnsSinceFull: record.turnsSinceFull } : {}),
          ...(typeof record.lastUsed === "number" && record.lastUsed > 0 ? { lastUsed: record.lastUsed } : {}),
          ...(typeof record.peakUsed === "number" && record.peakUsed > 0 ? { peakUsed: record.peakUsed } : {}),
        };
      }
    }
  } catch {}
  return null;
}

export function writePromptSplitReceipt(scope: string, key: string, receipt: PromptSplitReceipt): void {
  mkdirSync(join(DATA_DIR, "prompt-split"), { recursive: true });
  writeFileAtomic(receiptPath(scope, key), JSON.stringify(receipt), { mode: 0o600 });
}

export function deletePromptSplitReceipt(scope: string, key: string): void {
  try {
    rmSync(receiptPath(scope, key));
  } catch {}
}

interface SplitTurn {
  full: boolean;
  note: string;
  receipt: PromptSplitReceipt;
}

function splitTurn(
  stable: string,
  volatile: string,
  previous: PromptSplitReceipt | null,
  perTurnVolatile: boolean,
  reAnchorAfterTurns: number,
  volatileSections?: ReadonlyArray<VolatileSection>,
): SplitTurn {
  const fingerprints = promptSplitFingerprints(stable, volatile, volatileSections);
  const turnsSinceFull = typeof previous?.turnsSinceFull === "number" ? previous.turnsSinceFull : 0;
  const reAnchor = reAnchorAfterTurns > 0 && previous !== null && turnsSinceFull >= reAnchorAfterTurns;
  if (previous === null || previous.stable !== fingerprints.stable || reAnchor) {
    const hadVolatile = previous !== null && previous.volatile !== EMPTY_FINGERPRINT;
    return { full: true, note: volatileContextNote(volatile, hadVolatile), receipt: { ...fingerprints, turnsSinceFull: 0 } };
  }
  const hadVolatile = previous.volatile !== EMPTY_FINGERPRINT;
  const note = perTurnVolatile
    ? volatileContextNote(volatile, hadVolatile)
    : previous.volatile === fingerprints.volatile
      ? ""
      : previous.volatileSections !== undefined && volatileSections !== undefined
        ? diffVolatileSectionsNote(previous.volatileSections, volatileSections, volatile)
        : volatileContextNote(volatile, hadVolatile);
  return { full: false, note, receipt: { ...fingerprints, turnsSinceFull: turnsSinceFull + 1 } };
}

export interface PendingPromptSplitReceipt { key: string; receipt: PromptSplitReceipt; previous: PromptSplitReceipt | null }

/** Records a prompt the agent accepted, with the context use its turn last reported; after a compaction nothing is
 * recorded, so the next turn sends the whole prompt again. */
export function commitPromptSplitReceipt(
  scope: string,
  pending: PendingPromptSplitReceipt,
  usage: { compacted: boolean; last: number | null; peak: number | null },
): void {
  if (usage.compacted) return deletePromptSplitReceipt(scope, pending.key);
  const lastUsed = usage.last ?? (typeof pending.previous?.lastUsed === "number" ? pending.previous.lastUsed : undefined);
  writePromptSplitReceipt(scope, pending.key, {
    ...pending.receipt,
    ...(lastUsed === undefined ? {} : { lastUsed }),
    ...(usage.peak === null ? {} : { peakUsed: usage.peak }),
  });
}

/** reAnchorAfterTurns re-sends the full prompt after that many bare turns, for history rewrites no event reports. */
export function splitSessionPrompt(
  stable: string,
  volatile: string,
  previous: PromptSplitReceipt | null,
  fullSystem: string | undefined,
  text: string,
  perTurnVolatile = false,
  reAnchorAfterTurns = 0,
  volatileSections?: ReadonlyArray<VolatileSection>,
): { text: string; receipt: PromptSplitReceipt } {
  const turn = splitTurn(stable, volatile, previous, perTurnVolatile, reAnchorAfterTurns, volatileSections);
  if (!turn.full) return { text: withContextNote(turn.note, text), receipt: turn.receipt };
  return { text: fullSystem ? fullSystem + "\n\n" + text : text, receipt: turn.receipt };
}

/** splitSessionPrompt for an agent that holds the stable half as its session's system prompt: what the turn carries is
 * the volatile half's note alone, the whole volatile half wherever splitSessionPrompt would send the full prompt. */
export function splitSessionNote(
  stable: string,
  volatile: string,
  previous: PromptSplitReceipt | null,
  perTurnVolatile = false,
  reAnchorAfterTurns = 0,
  volatileSections?: ReadonlyArray<VolatileSection>,
): { note: string; receipt: PromptSplitReceipt } {
  const { note, receipt } = splitTurn(stable, volatile, previous, perTurnVolatile, reAnchorAfterTurns, volatileSections);
  return { note, receipt };
}

/** The stable half a per-thread process is keyed on: without the team roster (`systemRoster`), which a warm process takes
 * as a note (withRosterNote) when it changes, so adding, renaming or removing a bot relaunches no engine. */
export function keyedStable(turn: Pick<SendTurnInput, "systemStable" | "systemRoster">): string | undefined {
  const { systemStable: stable, systemRoster: roster } = turn;
  return stable !== undefined && roster ? stable.replace(roster, "") : stable;
}

export const ROSTER_CONTEXT_NOTE_PREFIX =
  "The team roster changed since this session started. It replaces the roster in your instructions:";

export const ROSTER_CONTEXT_CLEARED_NOTE =
  "The team roster in your instructions is out of date: it has no members now.";

export function rosterContextNote(roster: string, hadRoster: boolean): string {
  const text = roster.trim();
  if (text) return `${ROSTER_CONTEXT_NOTE_PREFIX}\n\n${text}`;
  return hadRoster ? ROSTER_CONTEXT_CLEARED_NOTE : "";
}

/** The team roster as it is now, before `text`, when it differs from what the process last had (`had`). */
export function withRosterNote(text: string, roster: string, had: string): string {
  if (roster === had) return text;
  const note = `<system-reminder>\n${roster.trim() ? `${ROSTER_CONTEXT_NOTE_PREFIX}\n\n${roster.trim()}` : ROSTER_CONTEXT_CLEARED_NOTE}\n</system-reminder>`;
  return text ? `${note}\n\n${text}` : note;
}

/** The volatile half as a reminder in a Claude turn, by the CLI's own out-of-band convention: on a
 * live session when it changed, and in a new process's first message (`launch`), so the launched
 * system prompt is the stable half alone and a relaunch keeps a prefix the provider already cached. */
export function withVolatileNote(text: string, volatile: string, launch = false): string {
  const body = !volatile.trim()
    ? "The notes that were in your instructions when this session started have been cleared."
    : launch
      ? `This part of your instructions changes from turn to turn, so it arrives here instead of in the system prompt. It replaces any earlier copy:\n\n${volatile.trim()}`
      : `This part of your instructions changed since this session started. It replaces the earlier copy:\n\n${volatile.trim()}`;
  const note = `<system-reminder>\n${body}\n</system-reminder>`;
  return text ? `${note}\n\n${text}` : note;
}

export function withVolatileDiffNote(
  text: string,
  previous: Readonly<Record<string, string>>,
  current: ReadonlyArray<VolatileSection>,
  fallbackVolatile: string,
): string {
  const diff = computeVolatileSectionDiff(previous, current);
  if (diff.kind === "unchanged") return text;
  if (diff.kind === "cleared") return withVolatileNote(text, "", false);
  if (diff.kind === "full") return withVolatileNote(text, fallbackVolatile, false);
  const body = [
    "This part of your instructions changed since the last turn (only changed sections; earlier unchanged sections still apply):",
    diff.changedBody,
    diff.clearedLine,
  ].filter(Boolean).join("\n\n");
  const note = `<system-reminder>\n${body}\n</system-reminder>`;
  return text ? `${note}\n\n${text}` : note;
}

export function claudeWarmVolatileText(
  turn: Pick<SendTurnInput, "text" | "systemVolatile" | "systemVolatileSections" | "mentionTurn">,
  live: { volatile: string | null; volatileSections: Record<string, string> | null },
): string {
  const volatile = turn.systemVolatile ?? "";
  if (!turn.mentionTurn && (volatile === live.volatile || (live.volatile === null && !volatile.trim()))) return turn.text;
  if (!turn.mentionTurn && live.volatile !== null && live.volatileSections !== null && turn.systemVolatileSections !== undefined) {
    return withVolatileDiffNote(turn.text, live.volatileSections, turn.systemVolatileSections, volatile);
  }
  return withVolatileNote(turn.text, volatile, live.volatile === null);
}
