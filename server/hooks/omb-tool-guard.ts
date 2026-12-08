import { blockReason, invalidPayload, readRulesArg, readStdin, unreadablePayload } from "./tool-guard-core.ts";

function writeDeny(reason: string): Promise<void> {
  const output = JSON.stringify({
    hookSpecificOutput: {
      hookEventName: "PreToolUse",
      permissionDecision: "deny",
      permissionDecisionReason: reason,
    },
  });
  return new Promise((resolve) => process.stdout.write(output, () => resolve()));
}

async function main(): Promise<void> {
  const raw = await readStdin();
  if (raw === null) {
    await writeDeny(unreadablePayload());
    return;
  }
  let payload: { hook_event_name?: unknown; tool_name?: unknown; tool_input?: unknown };
  try {
    payload = JSON.parse(raw) as { hook_event_name?: unknown; tool_name?: unknown; tool_input?: unknown };
  } catch {
    await writeDeny(invalidPayload());
    return;
  }
  if (payload.hook_event_name !== "PreToolUse" || typeof payload.tool_name !== "string") return;

  const reason = blockReason(readRulesArg(process.argv), payload.tool_name, payload.tool_input);
  if (reason) await writeDeny(reason);
}

main().then(() => process.exit(0), () => process.exit(0));
