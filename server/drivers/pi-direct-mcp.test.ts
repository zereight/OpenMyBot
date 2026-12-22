import { execFileSync } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";

import { CONTAINER, CUA_SOCKET } from "../container-computer.ts";
import { resetPathCacheForTests } from "../env-path.ts";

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

/** A stand-in Cua driver (or container runtime): an MCP server on stdio that lists one tool, answers a click, and
 * writes its own pid, its parent's and its arguments beside itself. */
function fakeDriver(name = "driver") {
  const dir = mkdtempSync(join(tmpdir(), "omb-pi-bridge-"));
  cleanups.push(async () => rmSync(dir, { recursive: true, force: true }));
  const file = join(dir, name);
  writeFileSync(file, `#!${process.execPath}
const { writeFileSync } = require("node:fs");
writeFileSync(__dirname + "/started.json", JSON.stringify({ pid: process.pid, parent: process.ppid, args: process.argv.slice(2) }));
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const frame = JSON.parse(line);
  if (frame.id === undefined) return;
  const result = frame.method === "initialize" ? { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name: "cua-driver", version: "0.41.0" } }
    : frame.method === "tools/list" ? { tools: [{ name: "click", description: "Click", inputSchema: { type: "object", properties: {} } }] }
    : { content: [{ type: "text", text: "clicked " + JSON.stringify(frame.params.arguments) }] };
  process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: frame.id, result }) + "\\n");
});
`);
  chmodSync(file, 0o755);
  return { dir, file, started: () => JSON.parse(readFileSync(join(dir, "started.json"), "utf8")) as { pid: number; parent: number; args: string[] } };
}

/** The app's answer to "who has this computer": free, or held by a person. */
async function startControl(held: () => boolean) {
  const asked: string[] = [];
  const server = createServer((req, res) => {
    asked.push(`${req.headers.authorization} ${req.url}`);
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify(held() ? { held: true, helpOpen: false, reason: "person" } : { held: false, helpOpen: false }));
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  if (!address || typeof address === "string") throw new Error("stub control did not bind");
  cleanups.push(() => { server.closeAllConnections(); return new Promise<void>((resolve) => server.close(() => resolve())); });
  return { url: `http://127.0.0.1:${address.port}/api/internal/computer-control`, asked };
}

const alive = (pid: number) => { try { process.kill(pid, 0); return true; } catch { return false; } };

describe.skipIf(process.platform === "win32")("pi-direct-mcp bridges to a computer in this process", () => {
  it("this computer: the driver is this process's own child, behind the same check of who holds the computer", async () => {
    const driver = fakeDriver();
    let held = false;
    const control = await startControl(() => held);
    const spec = { command: process.execPath, args: ["--experimental-strip-types", SPAWNED_PROXIES.localComputer], scope: "local-computer", env: {
      OMB_CUA_COMMAND: driver.file, OMB_CUA_ARGS: JSON.stringify(["mcp"]), OMB_CUA_PLATFORM: "darwin",
      OMB_CONTROL_URL: control.url, OMB_CONTROL_TOKEN: "turn-token", OMB_COMPUTER_JOURNAL: "0",
    } };
    const client = tryCreateDirectPiMcp(spec, (s) => s);
    expect(client).toBeInstanceOf(DirectPiMcp);
    await client!.init();
    expect((await client!.listTools()).map((tool) => tool.name)).toEqual(["click"]);
    // No process of OpenMyBot's stands between: the driver's parent is this one.
    expect(driver.started()).toMatchObject({ parent: process.pid, args: ["mcp"] });

    const clicked = await client!.callTool("click", { x: 1, y: 2 });
    expect(clicked).toMatchObject({ isError: false, content: [{ type: "text", text: 'clicked {"x":1,"y":2}' }] });
    expect(control.asked.at(-1)).toMatch(/^Bearer turn-token /);

    held = true;
    const refused = await client!.callTool("click", { x: 1, y: 2 });
    expect(refused.isError).toBe(true);
    expect(refused.content[0]).toMatchObject({ type: "text", text: expect.stringContaining("A person has taken control of this computer") });

    const pid = driver.started().pid;
    client!.dispose();
    await vi.waitFor(() => expect(alive(pid)).toBe(false), { timeout: 5_000 });
  });

  it("a Local VM: the container runtime is started with the driver's arguments, with no bridge process", async () => {
    const runtime = fakeDriver("docker");
    vi.stubEnv("OMB_EXTRA_PATH", runtime.dir);
    resetPathCacheForTests();
    cleanups.push(async () => { vi.unstubAllEnvs(); resetPathCacheForTests(); });
    const client = tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.containerMcp, "docker", CONTAINER, CUA_SOCKET], env: {} }, (s) => s)!;
    await client.init();
    expect((await client.listTools()).map((tool) => tool.name)).toEqual(["click"]);
    const started = runtime.started();
    expect(started.parent).toBe(process.pid);
    expect(started.args.slice(0, 2)).toEqual(["exec", "-i"]);
    expect(started.args.slice(-3)).toEqual(["mcp", "--socket", CUA_SOCKET]);
    expect(execFileSync("ps", ["-o", "command=", "-p", String(started.pid)], { encoding: "utf8" })).toContain(runtime.file);
    client.dispose();
    await vi.waitFor(() => expect(alive(started.pid)).toBe(false), { timeout: 5_000 });
  });

  it("a VPS container: docker is started over the SSH alias with the driver's arguments, with no bridge process", async () => {
    const docker = fakeDriver("docker");
    writeFileSync(join(docker.dir, "ssh"), "#!/bin/sh\nexit 0\n");
    chmodSync(join(docker.dir, "ssh"), 0o755);
    vi.stubEnv("OMB_EXTRA_PATH", docker.dir);
    resetPathCacheForTests();
    cleanups.push(async () => { vi.unstubAllEnvs(); resetPathCacheForTests(); });
    const client = tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.vpsContainerMcp, "production-vps", "openmausbot-vps-bot"], env: {} }, (s) => s)!;
    expect(client).toBeInstanceOf(DirectPiMcp);
    await client.init();
    expect((await client.listTools()).map((tool) => tool.name)).toEqual(["click"]);
    const started = docker.started();
    expect(started.parent).toBe(process.pid);
    expect(started.args.slice(0, 4)).toEqual(["-H", "ssh://production-vps", "exec", "-i"]);
    expect(started.args.slice(-3)).toEqual(["mcp", "--socket", CUA_SOCKET]);
    expect(started.args).toContain("openmausbot-vps-bot");
    client.dispose();
    await vi.waitFor(() => expect(alive(started.pid)).toBe(false), { timeout: 5_000 });

    const unnamed = tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.vpsContainerMcp, "bad alias", "openmausbot-vps-bot"], env: {} }, (s) => s)!;
    await expect(unnamed.init()).rejects.toThrow("invalid VPS MCP connection");
    unnamed.dispose();
  });

  it("says why when the mount cannot be bridged", async () => {
    const client = tryCreateDirectPiMcp({ command: process.execPath, args: [SPAWNED_PROXIES.containerMcp, "rm", CONTAINER, CUA_SOCKET], env: {} }, (s) => s)!;
    await expect(client.init()).rejects.toThrow("invalid Local VM runtime");
    client.dispose();
  });
});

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
