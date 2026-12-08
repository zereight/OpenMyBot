// Microsoft Freehand (freehand-ai 0.1.3) keeps its settings, sign-in, sessions and trace under $FREEHAND_HOME
// (freehand/runtime/auth.py `home()`), reads the person's standing instructions from $FREEHAND_HOME/AGENTS.md
// (session.py `user_file()`), and takes pre_bash hooks and mcp_servers from $FREEHAND_HOME/config.json only
// (hooks.py, mcp.py). Each conversation gets a home of its own, so a bot never touches the person's ~/.freehand.
import { createHash } from "node:crypto";
import { mkdirSync, readFileSync, rmSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import { writeFileAtomic } from "../atomic.ts";
import { DATA_DIR } from "../config.ts";

export const FREEHAND_HOMES_DIR = join(DATA_DIR, "providers", "freehand");

const HOOK_TIMEOUT_SECONDS = 10;

/** config.json entries that choose a model and how Freehand reaches it (freehand/session.py PROVIDER_SETTINGS and the
 * provider, gateway and reasoning_effort settings). Never the person's hooks, MCP servers, projects or scripts. */
const CONNECTION_SETTINGS = ["provider", "gateway", "reasoning_effort", "model", "api_base", "auth", "api_key_env",
  "request_extra", "context_window", "max_output_tokens", "model_options", "service_tier", "compaction"] as const;

export interface FreehandMcpServer {
  command: string;
  args: string[];
  env: Record<string, string>;
}

export function userFreehandHome(env: Record<string, string | undefined>): string {
  return env.FREEHAND_HOME || join(env.HOME || homedir(), ".freehand");
}

export function userFreehandModel(userHome: string): string | undefined {
  const model = readSettings(join(userHome, "config.json")).model;
  return typeof model === "string" && model.trim() ? model.trim() : undefined;
}

export function freehandThreadHome(key: { instanceId: string; botId?: string; threadId: string }): string {
  const digest = createHash("sha256").update(`${key.instanceId}\0${key.botId ?? ""}\0${key.threadId}`).digest("hex");
  return join(FREEHAND_HOMES_DIR, digest.slice(0, 32));
}

function readText(path: string): string | null {
  try {
    return readFileSync(path, "utf8");
  } catch {
    return null;
  }
}

function readSettings(path: string): Record<string, unknown> {
  const text = readText(path);
  if (text === null) return {};
  try {
    const parsed: unknown = JSON.parse(text);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed as Record<string, unknown> : {};
  } catch {
    return {};
  }
}

function copyOrRemove(from: string, to: string): void {
  const text = readText(from);
  if (text === null) rmSync(to, { force: true });
  else writeFileAtomic(to, text, { mode: 0o600 });
}

export interface FreehandHomeSpec {
  home: string;
  userHome: string;
  instructions: string;
  mcpServers: Record<string, FreehandMcpServer>;
  preBashHook?: string;
}

/** Security: auth.json and config.json hold the person's keys and the turn's MCP tokens, so both are 0600 and the
 * folder is under the guardrail's protected paths (tool-guardrails-runtime.ts). The sign-in is a copy: the person's
 * own auth.json stays where Freehand and `freehand login` keep it. */
export function writeFreehandHome(spec: FreehandHomeSpec): void {
  mkdirSync(spec.home, { recursive: true, mode: 0o700 });
  const user = readSettings(join(spec.userHome, "config.json"));
  const config: Record<string, unknown> = Object.fromEntries(CONNECTION_SETTINGS.flatMap((key) => user[key] === undefined ? [] : [[key, user[key]]]));
  config.progress_updates = user.progress_updates !== false;
  config.mcp_servers = spec.mcpServers;
  if (spec.preBashHook) config.hooks = { pre_bash: [{ command: spec.preBashHook, timeout_s: HOOK_TIMEOUT_SECONDS }] };
  writeFileAtomic(join(spec.home, "config.json"), JSON.stringify(config), { mode: 0o600 });
  copyOrRemove(join(spec.userHome, "auth.json"), join(spec.home, "auth.json"));
  copyOrRemove(join(spec.userHome, "models.json"), join(spec.home, "models.json"));
  if (spec.instructions) writeFileAtomic(join(spec.home, "AGENTS.md"), spec.instructions, { mode: 0o600 });
  else rmSync(join(spec.home, "AGENTS.md"), { force: true });
}

export function freehandSignedIn(userHome: string): boolean {
  const text = readText(join(userHome, "auth.json"));
  if (text === null) return false;
  try {
    const auth = JSON.parse(text) as { active?: unknown; api_keys?: unknown };
    const keys = auth.api_keys && typeof auth.api_keys === "object" ? Object.keys(auth.api_keys) : [];
    return Boolean(auth.active) || keys.length > 0;
  } catch {
    return false;
  }
}
