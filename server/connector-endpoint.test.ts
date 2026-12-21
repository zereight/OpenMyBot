import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createServer, type Server as HttpServer } from "node:http";
import type { AddressInfo } from "node:net";
import { afterEach, describe, expect, it } from "vitest";

import type { ToolScope } from "../shared/tool-scope.ts";
import { CONNECTOR_ALLOWED_TOOLS_ENV, CONNECTOR_SERVICE_SLUGS_ENV } from "./connector-advertisement.ts";
import { connectorsAtEndpoint } from "./connector-endpoint.ts";
import type { SendTurnInput, ThreadId } from "./contracts.ts";
import { buildMcpServers } from "./drivers/pi-mcp-servers.ts";
import { json, readBody } from "./harness/http.ts";
import { gateServer } from "./mcp-gate-config.ts";
import { MCP_GATE, SPAWNED_PROXIES } from "./proxy-paths.ts";
import type { RequestAuth } from "./request-auth.ts";
import { ownMcpHttpRoutes } from "./routes/own-mcp-http.ts";
import { waitForExit } from "./testing/cleanup.ts";
import { childEnv } from "./testing/omb-env.ts";

type Mount = { command: string; args: string[]; env: Record<string, string> };
type Answer = { id: number; result?: { tools?: Array<{ name: string }>; content?: Array<{ text: string }>; isError?: boolean }; error?: { code: number; message: string } };
type Ask = (method: string, params?: unknown) => Promise<Answer>;
type Asked = { method?: string; params?: { name?: string; arguments?: unknown }; authorization?: string };

const servers: HttpServer[] = [];
const children: ChildProcess[] = [];
afterEach(async () => {
  for (const child of children.splice(0)) await waitForExit(child, { signal: "SIGTERM" });
  for (const server of servers.splice(0)) { server.closeAllConnections(); await new Promise<void>((resolve) => server.close(() => resolve())); }
});

/** This app's server, as far as a connected-apps mount reaches it: the MCP endpoints a gate speaks to, and the connected-apps
 * service behind them, which lists two Gmail tools and one of Slack's and answers any call. */
async function startApp() {
  const asked: Asked[] = [];
  const server = createServer(async (req, res) => {
    const url = new URL(req.url ?? "/", "http://127.0.0.1");
    if (url.pathname === "/api/internal/connectors/mcp") {
      const frame = await readBody(req, 1_048_576) as { id?: unknown; method?: string; params?: Asked["params"] };
      asked.push({ method: frame.method, params: frame.params, authorization: req.headers.authorization });
      if (frame.method === "tools/list") {
        return json(res, 200, { jsonrpc: "2.0", id: frame.id, result: { tools: ["GMAIL_FETCH_EMAILS", "GMAIL_SEND_EMAIL", "SLACK_SEND_MESSAGE"].map((name) => (
          { name, description: name, inputSchema: { type: "object", properties: { max_results: { type: "integer" } } } })) } });
      }
      return json(res, 200, { jsonrpc: "2.0", id: frame.id, result: frame.method === "tools/call" ? { content: [{ type: "text", text: `ran ${frame.params?.name}` }] } : {} });
    }
    await ownMcpHttpRoutes({ req, res, url, path: url.pathname, method: req.method ?? "GET", auth: {} as RequestAuth, json, readBody });
    if (!res.headersSent) json(res, 404, { error: "no such endpoint" });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  servers.push(server);
  return { url: `http://127.0.0.1:${(server.address() as AddressInfo).port}`, asked };
}

/** A turn's connected-apps integration, as `mcpIntegration` builds it for a bot that may use Gmail only. */
function connectedApps(harness: string, token: string): Mount {
  return { command: process.execPath, args: [SPAWNED_PROXIES.connectors], env: {
    ELECTRON_RUN_AS_NODE: "1",
    OMB_CONNECTOR_UPSTREAM_URL: `${harness}/api/internal/connectors/mcp`,
    OMB_CONNECTOR_UPSTREAM_HEADERS: JSON.stringify({ authorization: `Bearer ${token}` }),
    OMB_HARNESS_URL: harness, OMB_CONNECTOR_TOKEN: token, OMB_BOT_ID: "b1", OMB_THREAD_ID: "t1",
    [CONNECTOR_ALLOWED_TOOLS_ENV]: JSON.stringify({ gmail: { tools: "*" } }), [CONNECTOR_SERVICE_SLUGS_ENV]: JSON.stringify(["gmail", "slack"]),
  } };
}

/** The mount started as an engine starts it; `below` counts the processes under it once it has answered. */
function start(mount: Mount): { ask: Ask; below(): number } {
  const child = spawn(mount.command, mount.args, { env: childEnv(mount.env), stdio: ["pipe", "pipe", "inherit"] });
  children.push(child);
  const waiting = new Map<number, (answer: Answer) => void>();
  let buffer = "";
  let nextId = 1;
  child.stdout!.setEncoding("utf8").on("data", (chunk: string) => {
    buffer += chunk;
    for (let newline = buffer.indexOf("\n"); newline !== -1; newline = buffer.indexOf("\n")) {
      const answer = JSON.parse(buffer.slice(0, newline)) as Answer;
      buffer = buffer.slice(newline + 1);
      waiting.get(answer.id)?.(answer);
      waiting.delete(answer.id);
    }
  });
  return {
    ask: (method, params) => new Promise<Answer>((resolve) => {
      const id = nextId++;
      waiting.set(id, resolve);
      child.stdin!.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, ...(params === undefined ? {} : { params }) })}\n`);
    }),
    // pgrep exits 1 when it finds none.
    below: () => spawnSync("pgrep", ["-P", String(child.pid)], { encoding: "utf8" }).stdout.trim().split("\n").filter(Boolean).length,
  };
}

const NO_SENDING: ToolScope = { deny: ["mcp:composio:GMAIL_SEND_EMAIL"] };
const remoteOf = (mount: Mount) => (JSON.parse(mount.env.OMB_GATE_UPSTREAM!) as { remote?: { url: string; headers: Record<string, string> } }).remote;
const gated = (server: Mount, connectorsAtEndpoint: boolean) =>
  gateServer({ name: "composio", server, threadId: "t1", budget: 0, toolScope: NO_SENDING, nodeEnv: { ELECTRON_RUN_AS_NODE: "1" }, connectorsAtEndpoint })!;

describe.skipIf(process.platform === "win32")("the connected apps behind a gate", () => {
  it("are reached at their endpoint in the app, with no process behind the gate", async () => {
    const app = await startApp();
    const mount = gated(connectedApps(app.url, "turn-token"), true);
    expect(mount.command).toBe(MCP_GATE);
    expect(remoteOf(mount)).toEqual({ type: "http", url: `${app.url}/api/internal/mcp-http/connectors`, headers: { authorization: "Bearer turn-token" } });

    const gate = start(mount);
    await gate.ask("initialize", { protocolVersion: "2024-11-05", capabilities: {}, clientInfo: { name: "test", version: "1" } });
    // The bot's apps only (the mount's own setting, kept under the turn's token), less what the selection excludes.
    expect((await gate.ask("tools/list")).result!.tools!.map((tool) => tool.name)).toEqual(["GMAIL_FETCH_EMAILS"]);
    const fetched = await gate.ask("tools/call", { name: "GMAIL_FETCH_EMAILS", arguments: { max_results: "2" } });
    expect(fetched.result!.content![0]!.text).toBe("ran GMAIL_FETCH_EMAILS");
    // As the proxy does: the arguments are fitted to the schema the service listed, and the call carries the turn's token.
    const call = app.asked.find((frame) => frame.method === "tools/call")!;
    expect(call).toEqual({ method: "tools/call", params: { name: "GMAIL_FETCH_EMAILS", arguments: { max_results: 2 } }, authorization: "Bearer turn-token" });
    // The selection's refusal never reaches the service.
    expect((await gate.ask("tools/call", { name: "GMAIL_SEND_EMAIL", arguments: {} })).error).toMatchObject({ code: -32602 });
    expect(app.asked.filter((frame) => frame.method === "tools/call")).toHaveLength(1);
    expect(gate.below()).toBe(0);
  });

  it("run as a connector-proxy process behind the gate for an engine that does not ask for the endpoint", async () => {
    const app = await startApp();
    const mount = gated(connectedApps(app.url, "turn-token"), false);
    expect(remoteOf(mount)).toBeUndefined();
    const gate = start(mount);
    await gate.ask("initialize", { protocolVersion: "2024-11-05", capabilities: {}, clientInfo: { name: "test", version: "1" } });
    expect((await gate.ask("tools/list")).result!.tools!.map((tool) => tool.name)).toEqual(["GMAIL_FETCH_EMAILS"]);
    expect(gate.below()).toBe(1);
  });

  it("a Pi turn with a tool selection mounts them at the endpoint", async () => {
    const app = await startApp();
    const turn: SendTurnInput = { threadId: "t1" as ThreadId, botId: "b1", text: "hi", toolScope: NO_SENDING, integrations: { composio: connectedApps(app.url, "pi-token") } };
    const { composio } = buildMcpServers(turn) as { composio: Mount };
    expect(composio.command).toBe(MCP_GATE);
    expect(remoteOf(composio)!.url).toBe(`${app.url}/api/internal/mcp-http/connectors`);
  });

  it("list every tool for a token no mount was kept under, and leave each call to the app's own verdict", async () => {
    const app = await startApp();
    const answer = await fetch(`${app.url}/api/internal/mcp-http/connectors`, { method: "POST",
      headers: { "content-type": "application/json", authorization: "Bearer unknown-token" }, body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/list" }) });
    expect(((await answer.json()) as Answer).result!.tools!.map((tool) => tool.name)).toEqual(["GMAIL_FETCH_EMAILS", "GMAIL_SEND_EMAIL", "SLACK_SEND_MESSAGE"]);
    expect(app.asked.at(-1)!.authorization).toBe("Bearer unknown-token");
  });

  it.each([
    ["a harness on another computer", { OMB_HARNESS_URL: "http://10.0.0.5:8799", OMB_CONNECTOR_UPSTREAM_URL: "http://10.0.0.5:8799/api/internal/connectors/mcp" }],
    ["a service that is not this app's route", { OMB_CONNECTOR_UPSTREAM_URL: "https://connectors.invalid/mcp" }],
    ["a service reached with another bearer", { OMB_CONNECTOR_UPSTREAM_HEADERS: JSON.stringify({ authorization: "Bearer other" }) }],
  ])("stay behind the proxy for %s", (_case, env) => {
    const mount = connectedApps("http://127.0.0.1:8799", "turn-token");
    expect(connectorsAtEndpoint({ ...mount, env: { ...mount.env, ...env } })).toBeNull();
    expect(connectorsAtEndpoint(mount)).not.toBeNull();
  });
});
