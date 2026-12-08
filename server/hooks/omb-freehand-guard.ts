import { blockReason, invalidPayload, readRulesArg, readStdin, unreadablePayload } from "./tool-guard-core.ts";

function refuse(reason: string): Promise<number> {
  return new Promise((resolve) => process.stderr.write(reason, () => resolve(1)));
}

async function main(): Promise<number> {
  const raw = await readStdin();
  if (raw === null) return refuse(unreadablePayload());
  let payload: { event?: unknown; command?: unknown };
  try {
    payload = JSON.parse(raw) as { event?: unknown; command?: unknown };
  } catch {
    return refuse(invalidPayload());
  }
  if (payload.event !== "pre_bash" || typeof payload.command !== "string") return refuse(invalidPayload());
  const reason = blockReason(readRulesArg(process.argv), "bash", { command: payload.command });
  return reason ? refuse(reason) : 0;
}

main().then((code) => process.exit(code), () => process.exit(1));
