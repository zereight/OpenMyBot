// The stdio MCP servers a turn hands an agent (harness proxies and the person's own), shared by the ACP
// family and Muse Code so the owner's tool selection applies alike.
import type { SendTurnInput } from "../contracts.ts";
import { canUseMcpServer } from "../../shared/tool-scope.ts";
import { TEXT_ONLY_TOOLS_ENV } from "../mcp-text-only.ts";
import { appMountFor, gateServer, mcpStdioServer, type AppMount } from "../mcp-gate-config.ts";
import { MCP_GATE } from "../proxy-paths.ts";
import { ownMcpOverHttp } from "./own-mcp-url.ts";
import { TOOL_SCHEMA_PROFILE_ENV, toolSchemaProfileFor, type ToolSchemaProfileId } from "../tool-schema-profile.ts";
import { OWN_APPS_SERVER } from "../../shared/own-apps.ts";
import { shareToolBudget, TOOL_LIMIT_ENV } from "../tool-count-limit.ts";
import { agentsToolList } from "./agents-mcp.ts";
import { turnGuardrailFiles } from "./tool-guardrails-runtime.ts";

export { ownMcpOverHttp } from "./own-mcp-url.ts";

export interface TurnStdioMcpServer {
  name: string;
  command: string;
  args: string[];
  env: Record<string, string>;
}

/** URL servers always go through OpenMyBot's gate: agents' own MCP clients add capability
 * fields strict servers refuse. Under a schema profile OpenMyBot fits every tool list: its own proxies and gates read
 * the profile, and the person's stdio servers go through a gate. */
export function turnStdioMcpServers(turn: SendTurnInput, options: { schemaProfile?: ToolSchemaProfileId; toolBudget?: number } = {}): TurnStdioMcpServer[] {
  const { schemaProfile, toolBudget } = options;
  const { mcpRulesPath } = turnGuardrailFiles(turn), restricted = turn.toolScope !== undefined || mcpRulesPath !== undefined;
  const servers: TurnStdioMcpServer[] = [];
  const observed = new Map<string, AppMount>();
  const urlServers = new Map<string, unknown>();
  const add = (name: string, server: { command: string; args: string[]; env?: Record<string, string> } | undefined) => {
    if (server) servers.push({ name, command: server.command, args: server.args, env: server.env ?? {} });
  };
  add("agents", turn.integrations?.agents);
  add("browser", turn.integrations?.browser);
  add("data", turn.integrations?.data);
  add("email", turn.integrations?.email);
  add("device", turn.integrations?.device);
  // Cua connections expose Cua Driver's own MCP server; a cloud turn runs on its boat, so none is mounted.
  add("computer", turn.integrations?.localComputer);
  // The person's own servers before the connected-apps aggregation: an engine lists tools in mount order, so a dedicated
  // server's tools come ahead of composio's pack, and a tool budget's remainder reaches them first. A residual name
  // collision still keeps the built-in, the aggregation included.
  for (const [name, server] of Object.entries(turn.integrations?.custom ?? {})) {
    if (servers.some((existing) => existing.name === name)
      || (name === "composio" && turn.integrations?.composio)
      || (name === OWN_APPS_SERVER && turn.integrations?.composioOwn)) continue;
    const apps = appMountFor(name, turn);
    if (apps) observed.set(name, apps);
    if ("url" in server) urlServers.set(name, server);
    const stdio = "url" in server ? mcpStdioServer(server, { name, ...(apps ? { apps } : {}) })
      : (apps || schemaProfile) && !restricted
        ? gateServer({ name, server, threadId: turn.threadId, budget: 0, nodeEnv: { ELECTRON_RUN_AS_NODE: "1" }, ...(apps ? { apps } : {}), schemaProfile })
      : server;
    if (!stdio) continue;
    servers.push({ name, command: stdio.command, args: stdio.args ?? [], env: stdio.env ?? {} });
  }
  // Composio and own apps after the person's servers: the fallback when no dedicated server covers a call.
  add("composio", turn.integrations?.composio);
  add(OWN_APPS_SERVER, turn.integrations?.composioOwn);
  const profiled = (server: TurnStdioMcpServer) =>
    schemaProfile ? { ...server, env: { ...server.env, [TOOL_SCHEMA_PROFILE_ENV]: schemaProfile } } : server;
  const fitted = !restricted ? servers.map(profiled) : servers.filter((server) => canUseMcpServer(turn.toolScope, server.name)).map((server) => {
    const apps = observed.get(server.name);
    const gated = gateServer({ name: server.name, server: urlServers.get(server.name) ?? { command: server.command, args: server.args, env: server.env },
      threadId: turn.threadId, budget: 0, toolScope: turn.toolScope, toolGuardrailsFile: mcpRulesPath, nodeEnv: { ELECTRON_RUN_AS_NODE: "1" }, ...(apps ? { apps } : {}), schemaProfile });
    if (!gated) throw new Error("Tool selection requires an MCP gate.");
    return profiled({ name: server.name, command: gated.command, args: gated.args, env: gated.env });
  });
  return toolBudget === undefined ? fitted : withToolShares(fitted, turn, toolBudget);
}

/** OpenMyBot's proxies and gates that cap their list at OMB_TOOL_LIMIT. */
const LIMITING_PROXY = /(?:^|[\\/])(?:agents-proxy|harness-mcp-proxy|connector-proxy)\.[jt]s$/;

/** Each server's share of `budget` tools in its environment, the agents server's whole list first; a server that would
 * not read its share goes behind a gate that does. */
function withToolShares(servers: TurnStdioMcpServer[], turn: SendTurnInput, budget: number): TurnStdioMcpServer[] {
  const agents = turn.integrations?.agents;
  const shares = shareToolBudget(servers.map((server) => server.name === "agents" && agents
    ? { name: server.name, tools: agentsToolList(agents.env).listed.length } : { name: server.name }), budget);
  return servers.map((server) => {
    const share = { [TOOL_LIMIT_ENV]: String(shares.get(server.name) ?? 0) };
    if (server.command === MCP_GATE || server.args.some((arg) => LIMITING_PROXY.test(arg))) return { ...server, env: { ...server.env, ...share } };
    const gated = gateServer({ name: server.name, server: { command: server.command, args: server.args, env: server.env },
      threadId: turn.threadId, budget: 0, nodeEnv: { ELECTRON_RUN_AS_NODE: "1" }, limitsTools: true });
    if (!gated) throw new Error("A tool limit requires an MCP gate.");
    return { name: server.name, command: gated.command, args: gated.args, env: { ...gated.env, ...share } };
  });
}

type NameValue = Array<{ name: string; value: string }>;
export type AcpMcpServer = { name: string; command: string; args: string[]; env: NameValue }
  | { type: "http"; name: string; url: string; headers: NameValue };

/** The bearer the turn's "agents" server carries (stdio env or HTTP header); null when the turn mounts none. Behind a
 * tool-selection gate (mcp-gate-config.ts) it rides in the gate's upstream, kept as JSON in the gate's own env. */
export function agentsBearerOf(servers: AcpMcpServer[]): string | null {
  const agents = servers.find((server) => server.name === "agents");
  if (!agents) return null;
  if (!("command" in agents)) return agents.headers.find(({ name }) => name.toLowerCase() === "authorization")?.value ?? null;
  return stdioBearer(Object.fromEntries(agents.env.map(({ name, value }) => [name, value])), 2);
}

function stdioBearer(env: Record<string, unknown>, depth: number): string | null {
  if (typeof env.OMB_COMMS_TOKEN === "string") return env.OMB_COMMS_TOKEN;
  if (depth === 0) return null;
  for (const [name, value] of Object.entries(env)) {
    if (typeof value !== "string" || !(name === "OMB_GATE_UPSTREAM" || name.startsWith("OMB_GATE_CONFIG_"))) continue;
    try {
      const parsed = JSON.parse(value) as Record<string, unknown>;
      const inner = name === "OMB_GATE_UPSTREAM" ? parsed.env : parsed;
      const found = inner && typeof inner === "object" ? stdioBearer(inner as Record<string, unknown>, depth - 1) : null;
      if (found !== null) return found;
    } catch { /* not a gate's JSON */ }
  }
  return null;
}

/** Claude CLI's own servers (agents, browser, data, device) run once inside this server and are reached by URL, instead of
 * one Node proxy process per server per session (~240 MB each). Gated servers and the person's own stay stdio;
 * OMB_OWN_MCP_STDIO=1 opts out. Edits `mcpServers` in place. */
export function reachOwnMcpByUrl(mcpServers: Record<string, unknown>): void {
  if (process.env.OMB_OWN_MCP_STDIO === "1") return;
  for (const [name, spec] of Object.entries(mcpServers)) {
    const stdio = spec as { command?: unknown; args?: unknown; env?: unknown; alwaysLoad?: unknown };
    if (typeof stdio.command !== "string" || !Array.isArray(stdio.args)) continue;
    const own = ownMcpOverHttp({ name, command: stdio.command, args: stdio.args as string[], env: (stdio.env ?? {}) as Record<string, string> });
    if (own) mcpServers[name] = { type: "http", url: own.url, headers: own.headers, ...(stdio.alwaysLoad === true ? { alwaysLoad: true } : {}) };
  }
}

/** The turn's MCP servers as ACP session/new takes them. stdio is the baseline every ACP agent supports; an agent that
 * reaches servers by URL (`http`) gets OpenMyBot's own as endpoints of this server instead of a proxy process each.
 * `engine` is the driver kind, whose provider may limit each tool's schema; `toolBudget`, how many MCP tools the model's
 * provider takes in all; `textOnlyTools`, that the model reads text only, so every server's tool results replace images
 * with a note — and the URL form is not used, whose endpoints strip nothing. */
export function acpMcpServers(turn: SendTurnInput, options: { http?: boolean; engine?: string; toolBudget?: number; textOnlyTools?: boolean } = {}): AcpMcpServer[] {
  const schemaProfile = toolSchemaProfileFor({ engine: options.engine })?.id;
  const servers = turnStdioMcpServers(turn, { schemaProfile, toolBudget: options.toolBudget })
    .map((server) => options.textOnlyTools === true
      ? { ...server, env: { ...server.env, [TEXT_ONLY_TOOLS_ENV]: "1" } }
      : server)
    .map((server) => ({ ...server, env: pairs(server.env) }));
  return options.http && options.textOnlyTools !== true ? acpOwnServersOverHttp(servers) : servers;
}

/** `servers` with each of OpenMyBot's own stdio proxies as its endpoint on this server; every other server as it was. */
export function acpOwnServersOverHttp(servers: AcpMcpServer[]): AcpMcpServer[] {
  return servers.map((server) => {
    if (!("command" in server)) return server;
    const own = ownMcpOverHttp({ ...server, env: Object.fromEntries(server.env.map(({ name, value }) => [name, value])) });
    return own ? { type: "http", name: server.name, url: own.url, headers: pairs(own.headers) } : server;
  });
}

const pairs = (record: Record<string, string>): NameValue => Object.entries(record).map(([name, value]) => ({ name, value: String(value) }));
