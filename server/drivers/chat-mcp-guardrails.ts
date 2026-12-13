import { CALL_TOOL, directoryCallTarget } from "../mcp-directory.ts";
import { evaluateToolGuardrails, formatGuardrailBlock, parseToolGuardrails, type ToolGuardrailRule } from "../../shared/tool-guardrails.ts";
import { guardrailProtectedPaths } from "./tool-guardrails-runtime.ts";
import { recordGuardrailObservations, type GuardrailLogTarget } from "../tool-guardrail-log.ts";

type GuardedTool = { server: string; name: string; searched: boolean; hostComputer: boolean };

const isRecord = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);

function refuseUnnamedCall(): never {
  throw new Error(formatGuardrailBlock("invalid-directory-call", "Directory tool call requires a valid tool name."));
}

export function chatMcpGuardrails(toolGuardrails: readonly ToolGuardrailRule[] | undefined, log: GuardrailLogTarget | undefined) {
  const parsed = parseToolGuardrails(toolGuardrails);
  if (!parsed.ok) throw new Error(parsed.error);
  const rules = parsed.rules;
  const protectedPaths = rules ? guardrailProtectedPaths() : [];
  return {
    unnamedDirectoryCall(): void {
      if (rules) refuseUnnamedCall();
    },
    check(tool: GuardedTool, rawArgs: unknown): void {
      if (!rules) return;
      const callsByName = tool.searched && tool.name === CALL_TOOL;
      const runs = tool.searched ? directoryCallTarget(tool.name, rawArgs) : tool.name;
      if (callsByName && runs === undefined) refuseUnnamedCall();
      if (runs === undefined) return;
      const input = callsByName && isRecord(rawArgs) ? rawArgs.arguments : rawArgs;
      const mcpTool = { kind: "mcp", server: tool.server, name: runs } as const;
      const mcpVerdict = evaluateToolGuardrails(rules, { tool: mcpTool, input }, { protectedPaths });
      recordGuardrailObservations(log, mcpTool, mcpVerdict);
      if (mcpVerdict.blocked) throw new Error(mcpVerdict.reason);
      if (!tool.hostComputer) return;
      const nativeTool = { kind: "native", name: runs } as const;
      const nativeVerdict = evaluateToolGuardrails(rules, { tool: nativeTool, input }, { protectedPaths });
      const recorded = new Set(mcpVerdict.observed?.map(({ ruleId }) => ruleId));
      recordGuardrailObservations(log, nativeTool, { ...nativeVerdict, observed: nativeVerdict.observed?.filter(({ ruleId }) => !recorded.has(ruleId)) });
      if (nativeVerdict.blocked) throw new Error(nativeVerdict.reason);
    },
  };
}
