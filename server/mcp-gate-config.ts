import { existsSync } from "node:fs";
import { join } from "node:path";
import { parseToolScope, type ToolScope } from "../shared/tool-scope.ts";

import { DATA_DIR } from "./config.ts";
import type { SendTurnInput } from "./contracts.ts";
import { unbridgedServer } from "./drivers/agents-bridge.ts";
import { connectorsAtEndpoint } from "./connector-endpoint.ts";
import { ownMcpOverHttp } from "./drivers/own-mcp-url.ts";
import { TOOL_SHARE_HEADER } from "./routes/own-mcp-http-path.ts";
import { TOOL_LIMIT_ENV, TOOL_LIMIT_HEADER } from "./tool-count-limit.ts";
import { GATE_APPS_ENV, type AppMount } from "./mcp-app-observer.ts";
import { DEFAULT_RESULT_BUDGET, QUERY_TOOL_NAME } from "./mcp-trim.ts";
import { remoteMcpSpec } from "./mcp-http.ts";
import { MCP_GATE } from "./proxy-paths.ts";
import { TOOL_SCHEMA_PROFILE_ENV, type ToolSchemaProfileId } from "./tool-schema-profile.ts";

export type { AppMount } from "./mcp-app-observer.ts";

export function appMountFor(name: string, turn: Pick<SendTurnInput, "integrations">): AppMount | undefined {
  const app = turn.integrations?.mcpApps?.[name];
  const agents = turn.integrations?.agents?.env;
  if (!app || !Object.hasOwn(turn.integrations?.custom ?? {}, name)) return undefined;
  if (!agents?.OMB_HARNESS_URL || !agents.OMB_COMMS_TOKEN) return undefined;
  return { server: name, harnessUrl: agents.OMB_HARNESS_URL, token: agents.OMB_COMMS_TOKEN, extension: app.extension };
}

/** `OMB_MCP_RESULT_BUDGET=0` mounts bot servers directly, for a bot that needs whole payloads. */
export function resultBudget(env: NodeJS.ProcessEnv = process.env): number {
  const raw = env.OMB_MCP_RESULT_BUDGET;
  if (raw === undefined || raw === "") return DEFAULT_RESULT_BUDGET;
  const parsed = Number(raw);
  return Number.isFinite(parsed) && parsed >= 0 ? Math.floor(parsed) : DEFAULT_RESULT_BUDGET;
}

/** A bot-owned server's own `resultBudget` (0 = never trim), else the app-wide one. */
export function serverResultBudget(
  name: string,
  perServer: Readonly<Record<string, number>> | undefined,
  env: NodeJS.ProcessEnv = process.env,
): number {
  const own = perServer && Object.hasOwn(perServer, name) ? perServer[name] : undefined;
  if (typeof own === "number" && Number.isFinite(own) && own >= 0) return Math.floor(own);
  return resultBudget(env);
}

export function hasOwnResultBudget(name: string, perServer: Readonly<Record<string, number>> | undefined): boolean {
  const own = perServer && Object.hasOwn(perServer, name) ? perServer[name] : undefined;
  return typeof own === "number" && Number.isFinite(own) && own >= 1;
}

/** A URL server keeps its native connection (and Claude Code's tool search) unless it has a limit of its own, which must then hold. */
export function customServerGate(
  name: string,
  owned: boolean,
  perServer: Readonly<Record<string, number>> | undefined,
  env?: NodeJS.ProcessEnv,
): { budget: number; gateRemote: boolean } {
  return {
    budget: owned ? serverResultBudget(name, perServer, env) : 0,
    gateRemote: owned && hasOwnResultBudget(name, perServer),
  };
}

/** Claude Code keeps an MCP result in the thread up to MAX_MCP_OUTPUT_TOKENS (25k by default) and saves a bigger one whole to
 * a file the bot reads in parts. Above the browser's 32k-character budget (about 8k tokens), so harness results stay inline. */
export const UNGATED_MCP_OUTPUT_TOKENS = 10_000;

/** A bot server the gate leaves untrimmed (a URL server keeps its native connection) has the CLI save big results to a file
 * instead of filling the thread. The limit is process-wide, so it stays unset when any untrimmed server asks for whole
 * payloads (a limit of 0), and an explicit MAX_MCP_OUTPUT_TOKENS (the process's or the bot settings file's) wins. */
export function limitUngatedOutput(
  env: NodeJS.ProcessEnv,
  mounted: Readonly<Record<string, unknown>>,
  owned: Iterable<string>,
  perServer: Readonly<Record<string, number>> | undefined,
  configured?: unknown,
): void {
  if (env.MAX_MCP_OUTPUT_TOKENS || configured !== undefined) return;
  let untrimmed = false;
  for (const name of owned) {
    const server = Object.hasOwn(mounted, name) ? mounted[name] as { env?: Record<string, string> } | undefined : undefined;
    if (!server) continue;
    // A gate trims on its own budget; one set to 0 passes whole payloads through, so it needs the limit unset too.
    const settings = gateSettings(server);
    const gateBudget = settings && relaysOnly(settings) ? undefined : server.env?.OMB_GATE_BUDGET;
    if (gateBudget !== undefined) {
      if (Number(gateBudget) <= 0) return;
      continue;
    }
    if (serverResultBudget(name, perServer, env) <= 0) return;
    untrimmed = true;
  }
  if (untrimmed) env.MAX_MCP_OUTPUT_TOKENS = String(UNGATED_MCP_OUTPUT_TOKENS);
}

export function spillDir(threadId: string): string {
  return join(DATA_DIR, "tool-results", threadId.replace(/[^A-Za-z0-9_-]/g, "-").slice(0, 80) || "thread");
}

export interface StdioServer {
  command: string;
  args?: string[];
  env?: Record<string, string>;
  [key: string]: unknown;
}

/** Some engines start MCP children with a bare environment (Codex keeps a handful of names), so these travel in the descriptor. */
const NETWORK_ENV = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "NO_PROXY", "no_proxy", "NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE", "SSL_CERT_DIR"];

function networkEnv(source: NodeJS.ProcessEnv | Record<string, string | undefined>): Record<string, string> {
  const env: Record<string, string> = {};
  for (const name of NETWORK_ENV) if (source[name]) env[name] = source[name];
  return env;
}

/** How a mount serves its tools through a search: `always` when the turn's tool menu left the server out, else only once
 * they are too many to list; `record` is where its whole list is kept for the next turn's menu. */
export interface ToolSearchMount { always?: boolean; record?: string }

export interface StdioServerOptions {
  name?: string;
  sourceEnv?: NodeJS.ProcessEnv | Record<string, string | undefined>;
  directory?: { name: string; toolScope?: ToolScope } & ToolSearchMount;
  configEnvName?: string;
  apps?: AppMount;
}

const GATE_CONFIG_ENV = /^OMB_GATE_CONFIG_[a-f0-9]{64}$/;

function builtGate(): string {
  if (!existsSync(MCP_GATE)) throw new Error(`The MCP gate is not built (${MCP_GATE}). Build it: pnpm build:gate (needs Rust's cargo).`);
  return MCP_GATE;
}

/** A command server as it is; a URL server as the gate that speaks to it, since engines only start commands here. */
export function mcpStdioServer(server: unknown, options: StdioServerOptions = {}): StdioServer | null {
  if (!server || typeof server !== "object" || Array.isArray(server)) return null;
  const spec = server as StdioServer;
  if (typeof spec.command === "string" && spec.command) return spec;
  const remote = remoteMcpSpec(server);
  if (!remote) return null;
  if (options.configEnvName !== undefined && !GATE_CONFIG_ENV.test(options.configEnvName)) {
    throw new Error("Invalid private MCP gate configuration.");
  }
  const search = options.directory;
  const scope = parseToolScope(search?.toolScope);
  if (search && (!/^[a-z][a-z0-9_-]{0,31}$/.test(search.name) || !scope.ok)) throw new Error("Invalid MCP tool search configuration.");
  const name = options.name ?? search?.name ?? options.apps?.server;
  const settings = {
    ...(name ? { OMB_GATE_NAME: name } : {}),
    OMB_GATE_UPSTREAM: JSON.stringify({ remote }),
    OMB_GATE_BUDGET: "0",
    ...(scope.ok && scope.scope ? { OMB_GATE_TOOL_SCOPE: JSON.stringify(scope.scope) } : {}),
    ...(search ? { OMB_GATE_SEARCH: search.always ? "always" : "auto", ...(search.record ? { OMB_GATE_RECORD: search.record } : {}) } : {}),
    ...(options.apps ? { [GATE_APPS_ENV]: JSON.stringify(options.apps) } : {}),
  };
  return {
    command: builtGate(),
    args: options.configEnvName ? ["--config-env", options.configEnvName] : [],
    env: {
      ...networkEnv(options.sourceEnv ?? process.env),
      ...(options.configEnvName ? { [options.configEnvName]: JSON.stringify(settings) } : settings),
    },
  };
}

/** The upstream spec travels in the gate's env, inside the 0600 MCP config: credentials must never reach argv, where `ps` shows them. */
export function gateServer(input: {
  name: string;
  server: unknown;
  threadId: string;
  budget: number;
  toolScope?: ToolScope;
  toolGuardrailsFile?: string;
  nodeEnv?: Record<string, string>;
  configEnvName?: string;
  /** A search over the server's tools, which the gate serves. */
  directory?: boolean | ToolSearchMount;
  sourceEnv?: NodeJS.ProcessEnv | Record<string, string | undefined>;
  gateRemote?: boolean;
  apps?: AppMount;
  /** The engine's provider limits each listed tool schema, so the gate fits them to its profile. */
  schemaProfile?: ToolSchemaProfileId;
  /** The engine's provider limits how many tools a request carries: the gate lists at most OMB_TOOL_LIMIT of them. */
  limitsTools?: boolean;
  /** The gate reaches the connected apps at their endpoint on this server and starts no connector-proxy. For an engine
   * that writes a call's numbers itself (Pi): the proxy's check of a call's raw numeric text has nothing to catch there. */
  connectorsAtEndpoint?: boolean;
}): { command: string; args: string[]; env: Record<string, string> } | null {
  const { name, server, budget, apps, schemaProfile, limitsTools } = input;
  const parsed = parseToolScope(input.toolScope);
  if (!parsed.ok) throw new Error(parsed.error);
  const scoped = parsed.scope !== undefined;
  const guardrailsFile = input.toolGuardrailsFile;
  const restricted = scoped || guardrailsFile !== undefined;
  const remote = remoteMcpSpec(server);
  const search = input.directory === true ? {} : input.directory || undefined;
  if (budget <= 0 && !restricted && !apps && !schemaProfile && !limitsTools && !(search && !remote)) return null;
  if (!restricted && remote && !(input.gateRemote === true && budget > 0)) {
    if (!apps && !limitsTools) return null;
    const relay = mcpStdioServer(server, { name, sourceEnv: input.sourceEnv, ...(search ? { directory: { name, ...search } } : {}), apps });
    return relay ? { command: relay.command, args: relay.args ?? [], env: relay.env ?? {} } : null;
  }
  const spec = remote ? undefined : mcpStdioServer(server);
  if (!remote && !spec) {
    if (restricted) throw new Error(scoped ? "Tool selection requires a supported MCP server." : "Tool guardrails require a supported MCP server.");
    return null;
  }
  // Security: a selection matches the name in the call, so behind one the agents server is never bridged,
  // whatever the turn decided earlier.
  const command = spec && (restricted && name === "agents" ? unbridgedServer(spec) : spec);
  // One of OpenMyBot's own servers is reached at its endpoint on this server, with no Node process behind the gate; the
  // command stays in the record for what reads it to tell whose server this is. OMB_OWN_MCP_STDIO=1 opts out.
  const mounted = command && process.env.OMB_OWN_MCP_STDIO !== "1" ? { command: command.command, args: command.args ?? [], env: command.env ?? {} } : null;
  const own = mounted && (ownMcpOverHttp(mounted) ?? (input.connectorsAtEndpoint ? connectorsAtEndpoint(mounted) : null));
  const upstream = command
    ? { command: command.command, args: command.args ?? [], env: command.env ?? {},
      ...(own ? { remote: { type: "http", url: own.url, headers: own.headers }, envHeaders: { [TOOL_LIMIT_HEADER]: TOOL_LIMIT_ENV, [TOOL_SHARE_HEADER]: TOOL_SCHEMA_PROFILE_ENV } } : {}) }
    : { remote };
  const env = {
    OMB_GATE_NAME: name,
    OMB_GATE_UPSTREAM: JSON.stringify(upstream),
    OMB_GATE_SPILL_DIR: spillDir(input.threadId),
    OMB_GATE_BUDGET: String(budget),
    ...(scoped ? { OMB_GATE_TOOL_SCOPE: JSON.stringify(parsed.scope) } : {}),
    ...(guardrailsFile !== undefined ? { OMB_GATE_GUARDRAILS_FILE: guardrailsFile } : {}),
    ...(search ? { OMB_GATE_SEARCH: search.always ? "always" : "auto", ...(search.record ? { OMB_GATE_RECORD: search.record } : {}) } : {}),
    ...(apps ? { [GATE_APPS_ENV]: JSON.stringify(apps) } : {}),
  };
  if (input.configEnvName && ((!restricted && !apps && !search && !remote) || !GATE_CONFIG_ENV.test(input.configEnvName))) {
    throw new Error("Invalid private MCP gate configuration.");
  }
  return {
    command: builtGate(),
    args: input.configEnvName ? ["--config-env", input.configEnvName] : [],
    env: {
      ...input.nodeEnv,
      ...(remote ? networkEnv(input.sourceEnv ?? process.env) : {}),
      ...(schemaProfile ? { [TOOL_SCHEMA_PROFILE_ENV]: schemaProfile } : {}),
      ...(input.configEnvName ? { [input.configEnvName]: JSON.stringify(env) } : env),
    },
  };
}

/** One of OpenMyBot's own servers as an engine that only starts commands gets it: the gate alone, reaching the server at
 * its endpoint in the app, in place of a Node proxy process. Made last, from the mount as every earlier step left it, so
 * the endpoint is told the mount's tool limit and share. Null for any other server, a harness on another computer, or
 * under OMB_OWN_MCP_STDIO=1. */
export function ownServerAsGate(server: { name: string; command: string; args: string[]; env: Record<string, string> }): { command: string; args: string[]; env: Record<string, string> } | null {
  if (process.env.OMB_OWN_MCP_STDIO === "1" || !existsSync(MCP_GATE)) return null;
  const own = ownMcpOverHttp(server);
  if (!own) return null;
  return {
    command: MCP_GATE,
    args: [],
    env: {
      ...server.env,
      OMB_GATE_NAME: server.name,
      OMB_GATE_BUDGET: "0",
      OMB_GATE_UPSTREAM: JSON.stringify({ command: server.command, args: server.args, env: {}, remote: { type: "http", url: own.url, headers: own.headers } }),
    },
  };
}

/** The gate's settings as a mount carries them, in its env or in its private record. */
function gateSettings(spec: unknown): Record<string, unknown> | undefined {
  const { command, args, env } = (spec ?? {}) as { command?: unknown; args?: unknown; env?: Record<string, string> };
  if (command !== MCP_GATE || !Array.isArray(args)) return undefined;
  if (args[0] !== "--config-env") return env;
  try { return JSON.parse(env?.[String(args[1])] ?? "{}") as Record<string, unknown>; } catch { return undefined; }
}

/** A gate that only speaks to a URL server for an engine: it trims nothing and narrows nothing. */
function relaysOnly(settings: Record<string, unknown>): boolean {
  return settings.OMB_GATE_BUDGET === "0" && settings.OMB_GATE_TOOL_SCOPE === undefined && settings.OMB_GATE_GUARDRAILS_FILE === undefined
    && typeof settings.OMB_GATE_UPSTREAM === "string" && settings.OMB_GATE_UPSTREAM.startsWith('{"remote":');
}

/** `mcp__<server>__query_result` for each mount that is a trimming gate, which lists its own read-only query over held
 * results (mcp-shape.ts). It reads nothing the server has not already returned, so an engine may pre-allow it while the
 * server's own tools still ask. A mount that replaced a gate (a harness server shadowing a project one) has none. */
export function gateQueryTools(servers: Readonly<Record<string, unknown>>): string[] {
  return Object.entries(servers).flatMap(([name, spec]) =>
    Number(gateSettings(spec)?.OMB_GATE_BUDGET) > 0 ? [`mcp__${name}__${QUERY_TOOL_NAME}`] : []);
}
