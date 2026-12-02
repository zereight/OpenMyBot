// Calls that a log-mode guardrail rule matched: one NDJSON file per UTC month under <data>/guardrail-log, 0600, pruned
// with the decision log's retention. It shows what a rule would block before anyone switches it to enforce; it is not an
// audit record, and the bot it watches can reach the folder like any other file.
import { appendFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";

import { redactSecretsInText } from "../shared/redact.ts";
import type { ToolGuardrailObservation, ToolGuardrailVerdict } from "../shared/tool-guardrails.ts";
import type { ToolIdentity } from "../shared/tool-scope.ts";

export const GUARDRAIL_LOG_FOLDER = "guardrail-log";
const EXCERPT_RADIUS = 80;
const MATCH_MARK = "\u0000";

export interface GuardrailLogTarget {
  botId: string;
  dir: string;
}

export interface GuardrailLogRow {
  at: string;
  botId: string;
  ruleId: string;
  /** `native:<name>` or `mcp:<server>:<name>`, the way rule selectors name tools. */
  tool: string;
  /** The enforced rule that blocked the same call, or null when the call went through. */
  blockedBy: string | null;
  excerpt: string;
}

export function isGuardrailLogTarget(value: unknown): value is GuardrailLogTarget {
  const target = value as Partial<GuardrailLogTarget> | null;
  return typeof target === "object" && target !== null && typeof target.botId === "string" && target.botId.length > 0
    && typeof target.dir === "string" && target.dir.length > 0;
}

export function guardrailLogFile(dir: string, at: Date): string {
  return join(dir, `${at.toISOString().slice(0, 7)}.ndjson`);
}

/** Masks the whole text before cutting, so a secret split by the window's edge still loses the `Bearer ` or `KEY=` that
 * names it. The mark follows the first match through the masking; if the mask swallows it, the excerpt starts at the top. */
export function observationExcerpt({ text, index }: ToolGuardrailObservation): string {
  const masked = redactSecretsInText(`${text.slice(0, index)}${MATCH_MARK}${text.slice(index)}`);
  const centre = Math.max(0, masked.indexOf(MATCH_MARK));
  return masked.replace(MATCH_MARK, "").slice(Math.max(0, centre - EXCERPT_RADIUS), centre + EXCERPT_RADIUS);
}

/** Appends one row per log-mode rule the verdict observed. A write that fails is dropped: a log-mode rule must never turn
 * into a block, and a blocking verdict has been answered before this runs. */
export function recordGuardrailObservations(target: GuardrailLogTarget | undefined, tool: ToolIdentity, verdict: ToolGuardrailVerdict, at: Date = new Date()): void {
  if (!target || !verdict.observed?.length) return;
  const rows = verdict.observed.map((observation): GuardrailLogRow => ({
    at: at.toISOString(),
    botId: target.botId,
    ruleId: observation.ruleId,
    tool: tool.kind === "mcp" ? `mcp:${tool.server}:${tool.name}` : `native:${tool.name}`,
    blockedBy: verdict.blocked ? verdict.ruleId : null,
    excerpt: observationExcerpt(observation),
  }));
  try {
    mkdirSync(target.dir, { recursive: true, mode: 0o700 });
    appendFileSync(guardrailLogFile(target.dir, at), rows.map((row) => `${JSON.stringify(row)}\n`).join(""), { mode: 0o600 });
  } catch {
    return;
  }
}
