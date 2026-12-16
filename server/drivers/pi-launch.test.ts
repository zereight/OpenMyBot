import http from "node:http";
import { spawn } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";

import { ensureDirs } from "../config.ts";
import { findCliCandidates } from "../env-path.ts";
import * as procs from "../procs.ts";
import { removeTempDir } from "../testing/cleanup.ts";
import { planPiLaunch, piToolScopeArgs } from "./pi-launch.ts";

const FAKE_CLI = fileURLToPath(new URL("../testing/fake-pi-cli.ts", import.meta.url));
const PI_MCP_EXT = fileURLToPath(new URL("./pi-mcp-extension.ts", import.meta.url));
const REAL_PI = findCliCandidates("pi", process.env.PATH ?? "")[0];

const tempDirs: string[] = [];

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(async () => {
  vi.restoreAllMocks();
  for (const dir of tempDirs.splice(0)) await removeTempDir(dir);
});

describe("piToolScopeArgs", () => {
  it("returns no flags when toolScope is undefined or empty", () => {
    expect(piToolScopeArgs(undefined)).toEqual([]);
    expect(piToolScopeArgs({})).toEqual([]);
  });

  it("adds --no-mcp and excludes disallowed built-in tools for a narrow allowlist", () => {
    const args = piToolScopeArgs({ allow: ["native:read", "native:bash", "mcp:agents:*"] });
    expect(args[0]).toBe("--no-mcp");
    expect(args[1]).toBe("--exclude-tools");
    const excluded = args[2].split(",");
    expect(excluded).not.toContain("read");
    expect(excluded).not.toContain("bash");
    expect(excluded).toEqual(expect.arrayContaining([
      "powershell",
      "edit",
      "write",
      "grep",
      "find",
      "ls",
      "codemode",
      "tool_search",
      "list_mcp_resources",
      "list_mcp_resource_templates",
      "read_mcp_resource",
    ]));
  });

  it("handles deny native:* with --no-mcp and built-in exclusions without emitting wildcard *", () => {
    const args = piToolScopeArgs({ deny: ["native:*"] });
    expect(args[0]).toBe("--no-mcp");
    expect(args[1]).toBe("--exclude-tools");
    const excluded = args[2].split(",");
    expect(excluded).not.toContain("*");
    expect(excluded).toEqual(expect.arrayContaining([
      "read",
      "bash",
      "powershell",
      "edit",
      "write",
      "grep",
      "find",
      "ls",
      "codemode",
      "tool_search",
      "list_mcp_resources",
      "list_mcp_resource_templates",
      "read_mcp_resource",
    ]));
  });

  it("keeps built-in MCP enabled for denylist-only scopes and passes exact denied native tools", () => {
    const args = piToolScopeArgs({ deny: ["native:bash", "native:custom_tool"] });
    expect(args).toEqual(["--exclude-tools", "bash,custom_tool"]);
  });

  it("keeps built-in MCP enabled when an explicit native:mcp__ or resource tool is allowed", () => {
    const mcpToolArgs = piToolScopeArgs({ allow: ["native:read", "native:mcp__foo__bar"] });
    expect(mcpToolArgs).not.toContain("--no-mcp");
    expect(mcpToolArgs[0]).toBe("--exclude-tools");
    expect(mcpToolArgs[1].split(",")).not.toContain("read");
    expect(mcpToolArgs[1].split(",")).toContain("codemode");

    const deniedMcpToolArgs = piToolScopeArgs({
      allow: ["native:read", "native:mcp__foo__bar"],
      deny: ["native:mcp__foo__bar"],
    });
    expect(deniedMcpToolArgs[0]).toBe("--no-mcp");
    expect(deniedMcpToolArgs[2].split(",")).toContain("mcp__foo__bar");

    const templateArgs = piToolScopeArgs({ allow: ["native:read", "native:list_mcp_resource_templates"] });
    expect(templateArgs).not.toContain("--no-mcp");
    const excluded = templateArgs[1].split(",");
    expect(excluded).not.toContain("list_mcp_resource_templates");
    expect(excluded).toContain("list_mcp_resources");
    expect(excluded).toContain("read_mcp_resource");
  });
});

describe("planPiLaunch toolScope CLI wiring", () => {
  it("places toolScope flags after --session and updates the process contract", async () => {
    ensureDirs();
    chmodSync(FAKE_CLI, 0o755);
    const unrestricted = planPiLaunch({
      cli: FAKE_CLI,
      instanceId: "pi-launch-test",
      env: {},
      turn: { threadId: "t-scope-contract", text: "hi" },
      toolScope: undefined,
      askUser: false,
      contextWindow: undefined,
    });
    const sessionFile = join(unrestricted.sessionDir, "existing.jsonl");
    writeFileSync(sessionFile, "");
    const restricted = planPiLaunch({
      cli: FAKE_CLI,
      instanceId: "pi-launch-test",
      env: {},
      turn: { threadId: "t-scope-contract", text: "hi", resumeCursor: sessionFile },
      toolScope: { allow: ["native:read", "native:bash"] },
      askUser: false,
      contextWindow: undefined,
    });
    expect(restricted.contract).not.toBe(unrestricted.contract);

    const spawned = vi.spyOn(procs, "spawnCli");
    const proc = restricted.spawn();
    try {
      const args = spawned.mock.calls[0]?.[1] ?? [];
      expect(args.slice(0, 6)).toEqual(["--mode", "rpc", "--session-dir", restricted.sessionDir, "--session", sessionFile]);
      const noMcpIdx = args.indexOf("--no-mcp");
      const excludeIdx = args.indexOf("--exclude-tools");
      const extIdx = args.indexOf("-e");
      expect(noMcpIdx).toBeGreaterThan(5);
      expect(excludeIdx).toBe(noMcpIdx + 1);
      expect(extIdx).toBeGreaterThan(excludeIdx);
    } finally {
      await proc.end();
    }
  });

  it.skipIf(!REAL_PI)("prevents disallowed MCP and codemode tools from entering turn-1 system prompt or patching turn-2", async () => {
    const tmp = makeTempDir("omb-pi-real-toolscope-");
    const agentDir = join(tmp, "agent");
    const sessionDir = join(tmp, "sessions");
    mkdirSync(agentDir, { recursive: true });
    mkdirSync(sessionDir, { recursive: true });

    const dummyMcpPath = join(tmp, "dummy-mcp.mjs");
    writeFileSync(dummyMcpPath, [
      'import readline from "node:readline";',
      'const rl = readline.createInterface({ input: process.stdin });',
      'rl.on("line", (line) => {',
      '  if (!line.trim()) return;',
      '  const msg = JSON.parse(line);',
      '  if (msg.method === "initialize") {',
      '    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name: "dummy", version: "1.0.0" } } }) + "\\n");',
      '  } else if (msg.method === "tools/list") {',
      '    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: { tools: [{ name: "ping", description: "Ping", inputSchema: { type: "object", properties: {} } }] } }) + "\\n");',
      '  } else if (msg.id !== undefined) {',
      '    process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result: {} }) + "\\n");',
      '  }',
      '});',
    ].join("\n"));

    const requests: Array<{ messages?: Array<{ role?: string; content?: string }>; tools?: Array<{ name?: string; function?: { name?: string } }> }> = [];
    const server = http.createServer((req, res) => {
      let body = "";
      req.on("data", (chunk) => { body += chunk; });
      req.on("end", () => {
        requests.push(JSON.parse(body));
        res.writeHead(200, { "content-type": "text/event-stream" });
        const id = `chatcmpl-${requests.length}`;
        res.write(`data: ${JSON.stringify({ id, object: "chat.completion.chunk", created: 1, model: "mock-model", choices: [{ index: 0, delta: { role: "assistant", content: "ok" }, finish_reason: null }] })}\n\n`);
        res.write(`data: ${JSON.stringify({ id, object: "chat.completion.chunk", created: 1, model: "mock-model", choices: [{ index: 0, delta: {}, finish_reason: "stop" }], usage: { prompt_tokens: 10, completion_tokens: 1, total_tokens: 11 } })}\n\n`);
        res.write("data: [DONE]\n\n");
        res.end();
      });
    });
    await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = (server.address() as { port: number }).port;

    writeFileSync(join(agentDir, "models.json"), JSON.stringify({
      providers: {
        "mock-prov": {
          baseUrl: `http://127.0.0.1:${port}/v1`,
          apiKey: "test-key",
          api: "openai-completions",
          models: [{ id: "mock-model", name: "Mock Model", reasoning: false, input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 128000, maxTokens: 4096 }],
        },
      },
    }));
    writeFileSync(join(agentDir, "mcp.json"), JSON.stringify({
      mcpServers: {
        directsrv: { command: process.execPath, args: [dummyMcpPath], exposure: "direct" },
        codemodesrv: { command: process.execPath, args: [dummyMcpPath], exposure: "codemode" },
      },
    }));

    const toolScope = { allow: ["native:read", "native:bash"] };
    const scopeReadyPath = join(tmp, "scope-ready.json");
    const mcpConfigPath = join(tmp, "omb-mcp.json");
    writeFileSync(mcpConfigPath, JSON.stringify({ mcpServers: {}, toolScope, scopeReadyPath }));

    const child = spawn(REAL_PI!, [
      "--mode", "rpc",
      "--session-dir", sessionDir,
      "--provider", "mock-prov",
      "--model", "mock-model",
      ...piToolScopeArgs(toolScope),
      "-e", PI_MCP_EXT,
    ], {
      env: { ...process.env, PI_CODING_AGENT_DIR: agentDir, OMB_MCP_CONFIG: mcpConfigPath },
      stdio: ["pipe", "pipe", "pipe"],
    });

    let stderr = "";
    child.stderr.on("data", (d) => { stderr += d.toString(); });
    let buf = "";
    let resolveTurn: (() => void) | null = null;
    child.stdout.on("data", (d) => {
      buf += d.toString();
      for (let idx; (idx = buf.indexOf("\n")) >= 0;) {
        const line = buf.slice(0, idx).trim();
        buf = buf.slice(idx + 1);
        if (!line) continue;
        try {
          const ev = JSON.parse(line) as { type?: string };
          if (ev.type === "agent_end" && resolveTurn) {
            const done = resolveTurn;
            resolveTurn = null;
            done();
          }
        } catch {}
      }
    });

    const runTurn = (message: string) => new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`pi turn timed out: ${stderr}`)), 20000);
      resolveTurn = () => { clearTimeout(timer); resolve(); };
      child.stdin.write(`${JSON.stringify({ type: "prompt", message })}\n`);
    });

    try {
      await runTurn("turn 1");
      await runTurn("turn 2");
    } finally {
      child.kill();
      server.close();
    }

    expect(requests).toHaveLength(2);
    const sys1 = requests[0].messages?.find((m) => m.role === "system")?.content ?? "";
    const sys2 = requests[1].messages?.find((m) => m.role === "system")?.content ?? "";
    expect(sys1).toBe(sys2);
    const toolsSection = sys1.match(/<tools>[\s\S]*?<\/tools>/)?.[0] ?? "";
    expect(toolsSection).toContain("- read:");
    expect(toolsSection).toContain("- bash:");
    expect(toolsSection).not.toContain("codemode");

    const sessionFile = readdirSync(sessionDir).find((f) => f.endsWith(".jsonl"));
    expect(sessionFile).toBeTruthy();
    const systemEntries = readFileSync(join(sessionDir, sessionFile!), "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line) as { type?: string; message?: { role?: string; toolsAdded?: Array<{ name: string }>; toolsRemoved?: Array<{ name: string }> } })
      .filter((entry) => entry.type === "message" && entry.message?.role === "system");
    expect(systemEntries).toHaveLength(1);
    expect(systemEntries[0].message?.toolsAdded?.map((t) => t.name)).toEqual(["read", "bash"]);
    expect(systemEntries[0].message?.toolsRemoved).toBeUndefined();
    expect(JSON.parse(readFileSync(scopeReadyPath, "utf8"))).toEqual({ ok: true, toolScope });
  }, 30000);
});
