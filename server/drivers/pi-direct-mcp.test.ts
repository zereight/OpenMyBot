import { createServer } from "node:http";
import { afterEach, describe, expect, it } from "vitest";

import { SPAWNED_PROXIES } from "../proxy-paths.ts";
import { DirectPiMcp, tryCreateDirectPiMcp } from "./pi-direct-mcp.ts";

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup();
});

async function startStubHarness() {
  const server = createServer(async (req, res) => {
    let raw = "";
    for await (const chunk of req) raw += chunk.toString();
    const body = raw ? JSON.parse(raw) as { method?: string } : {};
    res.writeHead(200, { "content-type": "application/json" });
    if (req.url === "/api/internal/data/mcp") {
      if (body.method === "tools/list") {
        res.end(JSON.stringify({
          result: {
            tools: [{ name: "data_sql", description: "Run SQL", inputSchema: { type: "object", properties: {} } }],
          },
        }));
        return;
      }
      if (body.method === "tools/call") {
        res.end(JSON.stringify({ result: { content: [{ type: "text", text: "pi direct ok" }] } }));
        return;
      }
    }
    res.end(JSON.stringify({ ok: true }));
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("stub harness did not bind");
  cleanups.push(() => new Promise<void>((resolve) => server.close(() => resolve())));
  return `http://127.0.0.1:${address.port}`;
}

/** A browser endpoint that never answers a tools/call: says when one arrives and when its caller hangs up. */
async function startHangingBrowser() {
  let received!: () => void, disconnected!: () => void;
  const arrivals: Array<Promise<void>> = [], hangups: Array<Promise<void>> = [];
  const next = () => {
    arrivals.push(new Promise<void>((resolve) => { received = resolve; }));
    hangups.push(new Promise<void>((resolve) => { disconnected = resolve; }));
  };
  next();
  const server = createServer(async (req, res) => {
    let raw = "";
    for await (const chunk of req) raw += chunk.toString();
    const done = disconnected;
    res.on("close", () => { if (!res.writableEnded) done(); });
    received();
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("stub browser did not bind");
  cleanups.push(() => { server.closeAllConnections(); return new Promise<void>((resolve) => server.close(() => resolve())); });
  return {
    env: { OMB_HARNESS_URL: `http://127.0.0.1:${address.port}`, OMB_MCP_TOKEN_BROWSER: "browser-token" },
    /** The next call's arrival and hang-up, in order. */
    call: () => { const pair = { arrived: arrivals.at(-1)!, hungUp: hangups.at(-1)! }; return pair; },
    next,
  };
}

/** A connected-apps service that lists one tool and answers its call; a call of `SLOW_TOOL` is never answered. */
async function startStubConnectors() {
  const frames: Array<{ method?: string; params?: { name?: string; arguments?: unknown }; authorization?: string }> = [];
  let hungUp!: () => void;
  const slowCallHungUp = new Promise<void>((resolve) => { hungUp = resolve; });
  let arrived!: () => void;
  const slowCallArrived = new Promise<void>((resolve) => { arrived = resolve; });
  const server = createServer(async (req, res) => {
    let raw = "";
    for await (const chunk of req) raw += chunk.toString();
    const frame = JSON.parse(raw) as { id?: unknown; method?: string; params?: { name?: string; arguments?: unknown } };
    frames.push({ method: frame.method, params: frame.params, authorization: req.headers.authorization });
    if (frame.params?.name === "SLOW_TOOL") {
      res.on("close", () => { if (!res.writableEnded) hungUp(); });
      return arrived();
    }
    res.writeHead(200, { "content-type": "application/json" });
    if (frame.method === "tools/list") {
      return res.end(JSON.stringify({ jsonrpc: "2.0", id: frame.id, result: { tools: [
        { name: "GMAIL_FETCH_EMAILS", description: "Fetch emails", inputSchema: { type: "object", properties: { max_results: { type: "integer" } } } },
      ] } }));
    }
    res.end(JSON.stringify({ jsonrpc: "2.0", id: frame.id, result: frame.method === "tools/call" ? { content: [{ type: "text", text: "2 emails" }] } : {} }));
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("stub connectors did not bind");
  cleanups.push(() => { server.closeAllConnections(); return new Promise<void>((resolve) => server.close(() => resolve())); });
  const url = `http://127.0.0.1:${address.port}`;
  return {
    frames, slowCallArrived, slowCallHungUp,
    spec: { command: process.execPath, args: [SPAWNED_PROXIES.connectors], env: {
      OMB_HARNESS_URL: url, OMB_CONNECTOR_UPSTREAM_URL: `${url}/api/internal/connectors/mcp`,
      OMB_CONNECTOR_UPSTREAM_HEADERS: JSON.stringify({ authorization: "Bearer comms" }), OMB_CONNECTOR_TOKEN: "comms", OMB_BOT_ID: "b1", OMB_THREAD_ID: "t1",
    } },
  };
}

describe("pi-direct-mcp in-process built-in transport", () => {
  it("matches built-in agents and harnessMcp proxies and skips custom/local-computer/unknown servers", () => {
    const env = { OMB_HARNESS_URL: "http://127.0.0.1:8799", OMB_MCP_TOKEN_DATA: "tok" };
    expect(tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.agents], env }, (s) => s)).toBeInstanceOf(DirectPiMcp);
    expect(tryCreateDirectPiMcp({ command: process.execPath, args: ["/dist-server/drivers/agents-proxy.js"], env }, (s) => s)).toBeInstanceOf(DirectPiMcp);
    for (const kind of ["browser", "computer", "data", "email", "device"]) {
      expect(tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.harnessMcp, kind], env }, (s) => s)).toBeInstanceOf(DirectPiMcp);
    }
    expect(tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.harnessMcp, "data"], env, scope: "custom" }, (s) => s)).toBeNull();
    expect(tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.harnessMcp, "computer"], env, scope: "local-computer" }, (s) => s)).toBeNull();
    expect(tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.harnessMcp, "nope"], env }, (s) => s)).toBeNull();
    expect(tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.agents], env: {} }, (s) => s)).toBeNull();
  });

  it("initializes, lists tools, and executes tools in-process for agents and harnessMcp", async () => {
    const url = await startStubHarness();
    const agents = tryCreateDirectPiMcp({
      command: process.execPath,
      args: [SPAWNED_PROXIES.agents],
      env: { OMB_HARNESS_URL: url, OMB_BOT_ID: "b1", OMB_COMMS_TOKEN: "comms", OMB_AGENTS_TOOL_BRIDGE: "1" },
    }, (s) => s)!;
    await agents.init(true);
    const agentTools = await agents.listTools();
    expect(agentTools.some((t) => t.name === "find_tool")).toBe(true);
    expect(agentTools.some((t) => t.name === "use_tool")).toBe(true);
    agents.dispose();

    const data = tryCreateDirectPiMcp({
      command: process.execPath,
      args: [SPAWNED_PROXIES.harnessMcp, "data"],
      env: { OMB_HARNESS_URL: url, OMB_MCP_TOKEN_DATA: "data-tok" },
    }, (s) => s)!;
    await data.init(true);
    expect((await data.listTools()).map((t) => t.name)).toEqual(["data_sql"]);
    const res = await data.callTool("data_sql", {});
    expect(res).toMatchObject({ isError: false, content: [{ type: "text", text: "pi direct ok" }] });
    data.dispose();
  });

  it("answers the connected-apps server in-process: no connector-proxy process is started for it", async () => {
    const connectors = await startStubConnectors();
    const client = tryCreateDirectPiMcp(connectors.spec, (s) => s);
    expect(client).toBeInstanceOf(DirectPiMcp);
    await client!.init();
    expect((await client!.listTools()).map((tool) => tool.name)).toEqual(["GMAIL_FETCH_EMAILS"]);
    // As the stdio proxy does: the arguments are fitted to the schema the service listed, and the reply says how.
    const result = await client!.callTool("GMAIL_FETCH_EMAILS", { max_results: "2" });
    expect(result.isError).toBe(false);
    expect(result.content[0]).toEqual({ type: "text", text: "2 emails" });
    const call = connectors.frames.find((frame) => frame.method === "tools/call")!;
    expect(call.params).toEqual({ name: "GMAIL_FETCH_EMAILS", arguments: { max_results: 2 } });
    expect(call.authorization).toBe("Bearer comms");
    client!.dispose();
  });

  it("ends a connected-app call's request when the call is aborted", async () => {
    const connectors = await startStubConnectors();
    const client = tryCreateDirectPiMcp(connectors.spec, (s) => s)!;
    const stop = new AbortController();
    const stopped = client.callTool("SLOW_TOOL", {}, stop.signal);
    await connectors.slowCallArrived;
    stop.abort();
    await expect(stopped).rejects.toThrow("MCP call aborted");
    await connectors.slowCallHungUp;
    client.dispose();
  });

  it("ends the browser request when the call is aborted or the client is disposed, so the endpoint stops the action", async () => {
    const browser = await startHangingBrowser();
    const spec = { command: process.execPath, args: [SPAWNED_PROXIES.harnessMcp, "browser"], env: browser.env };
    const client = tryCreateDirectPiMcp(spec, (s) => s)!;
    const stop = new AbortController();
    const first = browser.call();
    const stopped = client.callTool("agent_browser_click", {}, stop.signal);
    await first.arrived;
    stop.abort();
    await expect(stopped).rejects.toThrow("MCP call aborted");
    await first.hungUp;
    browser.next();
    const second = browser.call();
    const running = client.callTool("agent_browser_open", {});
    await second.arrived;
    client.dispose();
    await expect(running).rejects.toThrow("MCP call aborted");
    await second.hungUp;
  });
});
