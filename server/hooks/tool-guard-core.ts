import {
  evaluateToolGuardrails,
  formatGuardrailBlock,
  parseRawToolIdentity,
} from "../../shared/tool-guardrails.ts";
import { recordGuardrailObservations } from "../tool-guardrail-log.ts";
import { readGuardrailPolicyFile } from "../tool-guardrail-policy-file.ts";

const MAX_INPUT_BYTES = 1024 * 1024;

export function readRulesArg(argv: readonly string[]): string | null {
  const index = argv.indexOf("--rules");
  if (index < 0) return null;
  const value = argv[index + 1];
  return typeof value === "string" && value.trim() ? value : null;
}

export function readStdin(): Promise<string | null> {
  return new Promise((resolve) => {
    let data = "";
    let bytes = 0;
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (chunk: string) => {
      bytes += Buffer.byteLength(chunk);
      if (bytes > MAX_INPUT_BYTES) {
        resolve(null);
        return;
      }
      data += chunk;
    });
    process.stdin.on("end", () => resolve(data));
    process.stdin.on("error", () => resolve(null));
  });
}

export const unreadablePayload = () => formatGuardrailBlock("policy-input-error", "Tool hook payload could not be read.");
export const invalidPayload = () => formatGuardrailBlock("policy-input-error", "Tool hook payload is not valid JSON.");

/** The reason this call is blocked, or null when the bot's rules let it through. A policy that cannot be loaded blocks. */
export function blockReason(rulesPath: string | null, toolName: string, toolInput: unknown): string | null {
  if (!rulesPath) return formatGuardrailBlock("policy-load-error", "Missing guardrail policy path.");
  const loaded = readGuardrailPolicyFile(rulesPath);
  if (!loaded.ok) return formatGuardrailBlock("policy-load-error", loaded.error);
  const tool = parseRawToolIdentity(toolName);
  const verdict = evaluateToolGuardrails(loaded.policy.rules, { tool, input: toolInput }, { protectedPaths: loaded.policy.protectedPaths });
  if (tool.kind === "native") recordGuardrailObservations(loaded.policy.log, tool, verdict);
  return verdict.blocked ? verdict.reason : null;
}
