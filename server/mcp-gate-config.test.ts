import { describe, expect, it, vi } from "vitest";

import {
  customServerGate, gateQueryTools, gateServer, hasOwnResultBudget, limitUngatedOutput, mcpStdioServer, resultBudget, serverResultBudget,
  UNGATED_MCP_OUTPUT_TOKENS,
} from "./mcp-gate-config.ts";
import { DEFAULT_RESULT_BUDGET } from "./mcp-trim.ts";
import { MCP_GATE } from "./proxy-paths.ts";

const server = { command: "example-mcp", args: ["--stdio"], env: { TOKEN: "disposable-test-token" } };
const input = { name: "notes", server, threadId: "disposable-thread", budget: 0 };
const remote = { type: "http" as const, url: "https://mcp.example.test/mcp", headers: { Authorization: "Bearer disposable-remote-token" } };

describe("MCP scope configuration", () => {
  it("preserves the legacy budget-zero escape hatch only when selection is absent", () => {
    expect(gateServer(input)).toBeNull();
    const gated = gateServer({ ...input, toolScope: { allow: [] } });
    expect(gated).not.toBeNull();
    expect(JSON.parse(gated!.env.OMB_GATE_TOOL_SCOPE)).toEqual({ allow: [] });
    expect(gated!.env.OMB_GATE_BUDGET).toBe("0");
    expect(JSON.parse(gated!.env.OMB_GATE_UPSTREAM)).toEqual(server);
    expect(gated!.args.join(" ")).not.toContain("disposable-test-token");
  });

  it("rejects malformed scopes and unmountable scoped servers instead of returning a bypass", () => {
    expect(() => gateServer({ ...input, toolScope: { allow: null } as never })).toThrow(/tool selection/i);
    expect(() => gateServer({ ...input, server: {}, toolScope: { allow: [] } })).toThrow(/MCP server/i);
  });
});

describe("result budget", () => {
  it("uses a server's own budget, else the environment's, else the default", () => {
    expect(resultBudget({})).toBe(DEFAULT_RESULT_BUDGET);
    expect(serverResultBudget("motion", { motion: 40_000 }, {})).toBe(40_000);
    // 0 is a real setting (never trim), not a missing one
    expect(serverResultBudget("motion", { motion: 0 }, { OMB_MCP_RESULT_BUDGET: "12000" })).toBe(0);
    expect(serverResultBudget("notes", { motion: 40_000 }, { OMB_MCP_RESULT_BUDGET: "12000" })).toBe(12_000);
    expect(serverResultBudget("notes", undefined, {})).toBe(DEFAULT_RESULT_BUDGET);
    // an inherited name is not a setting
    expect(serverResultBudget("toString", {}, {})).toBe(DEFAULT_RESULT_BUDGET);
  });

  it("hands the gate the budget it was given", () => {
    expect(gateServer({ ...input, budget: 40_000 })!.env.OMB_GATE_BUDGET).toBe("40000");
  });
});

describe("one of OpenMyBot's own servers behind a gate", () => {
  const agents = { command: process.execPath, args: ["/app/server/drivers/agents-proxy.js"], env: { OMB_HARNESS_URL: "http://127.0.0.1:8799", OMB_COMMS_TOKEN: "turn-token", OMB_BOT_ID: "b1" } };
  const upstreamOf = (gated: { env: Record<string, string> } | null) => JSON.parse(gated!.env.OMB_GATE_UPSTREAM);

  it("is reached at its endpoint on this server, the command kept to say whose server it is", () => {
    const upstream = upstreamOf(gateServer({ name: "agents", server: agents, threadId: "t", budget: 0, toolScope: { allow: ["mcp:agents:list_bots"] } }));
    expect(upstream).toMatchObject({ command: agents.command, args: agents.args });
    expect(upstream.remote).toMatchObject({ type: "http", url: "http://127.0.0.1:8799/api/internal/mcp-http/agents", headers: { authorization: "Bearer turn-token" } });
    expect(upstream.envHeaders).toEqual({ "x-omb-tool-limit": "OMB_TOOL_LIMIT", "x-omb-tool-share": "OMB_TOOL_SCHEMA_PROFILE" });
    const browser = { command: process.execPath, args: ["/app/server/harness-mcp-proxy.js", "browser"], env: { OMB_HARNESS_URL: "http://127.0.0.1:8799", OMB_MCP_TOKEN_BROWSER: "browser-token" } };
    expect(upstreamOf(gateServer({ name: "browser", server: browser, threadId: "t", budget: 2_000 })).remote)
      .toEqual({ type: "http", url: "http://127.0.0.1:8799/api/internal/mcp-http/browser", headers: { authorization: "Bearer browser-token" } });
  });

  it("stays a process where there is no endpoint to reach: another computer's harness, a server of the person's, or the opt-out", () => {
    const elsewhere = { ...agents, env: { ...agents.env, OMB_HARNESS_URL: "https://bots.example.test" } };
    expect(upstreamOf(gateServer({ name: "agents", server: elsewhere, threadId: "t", budget: 2_000 }))).not.toHaveProperty("remote");
    expect(upstreamOf(gateServer({ ...input, budget: 2_000 }))).toEqual(server);
    vi.stubEnv("OMB_OWN_MCP_STDIO", "1");
    try { expect(upstreamOf(gateServer({ name: "agents", server: agents, threadId: "t", budget: 2_000 }))).not.toHaveProperty("remote"); }
    finally { vi.unstubAllEnvs(); }
  });
});

describe("tool directory configuration", () => {
  it("mounts a URL server as the gate that speaks to it, with a search only when the caller asks", () => {
    const plain = mcpStdioServer(remote, { sourceEnv: {} })!;
    expect(plain).toEqual({ command: MCP_GATE, args: [], env: { OMB_GATE_UPSTREAM: JSON.stringify({ remote }), OMB_GATE_BUDGET: "0" } });
    const scope = { allow: ["mcp:whop:*"], deny: ["mcp:whop:payments_create"] };
    const searched = mcpStdioServer(remote, { sourceEnv: {}, directory: { name: "whop", toolScope: scope } })!;
    expect(searched.env).toEqual({ OMB_GATE_NAME: "whop", OMB_GATE_UPSTREAM: JSON.stringify({ remote }), OMB_GATE_BUDGET: "0", OMB_GATE_TOOL_SCOPE: JSON.stringify(scope), OMB_GATE_SEARCH: "auto" });
    expect(mcpStdioServer(remote, { sourceEnv: {}, directory: { name: "whop", always: true, record: "/tmp/whop.json" } })!.env).toMatchObject({ OMB_GATE_SEARCH: "always", OMB_GATE_RECORD: "/tmp/whop.json" });
    expect(mcpStdioServer(remote, { sourceEnv: {}, name: "whop" })!.env!.OMB_GATE_NAME).toBe("whop");
    expect(mcpStdioServer(server, { directory: { name: "notes" } })).toBe(server);
  });

  it("keeps a shared environment's settings in one private record", () => {
    const record = `OMB_GATE_CONFIG_${"0".repeat(64)}`;
    const mount = mcpStdioServer(remote, { sourceEnv: {}, directory: { name: "whop" }, configEnvName: record })!;
    expect(mount.args).toEqual(["--config-env", record]);
    expect(Object.keys(mount.env!)).toEqual([record]);
    const settings = JSON.parse(mount.env![record]);
    expect(JSON.parse(settings.OMB_GATE_UPSTREAM)).toEqual({ remote });
    expect(settings).toMatchObject({ OMB_GATE_NAME: "whop", OMB_GATE_SEARCH: "auto" });
    expect(mount.args!.join(" ")).not.toContain("disposable-remote-token");
  });

  it("hands the gate the network settings its engine might strip, as they are", () => {
    const sourceEnv = { HTTPS_PROXY: "http://proxy.example.test:3128", no_proxy: "localhost", NODE_EXTRA_CA_CERTS: "/etc/corp-ca.pem",
      SSL_CERT_FILE: "/etc/ssl/cert.pem", PATH: "/usr/bin", UNRELATED_SECRET: "not-for-the-gate", NODE_USE_ENV_PROXY: "1" };
    const network = { HTTPS_PROXY: "http://proxy.example.test:3128", no_proxy: "localhost", NODE_EXTRA_CA_CERTS: "/etc/corp-ca.pem", SSL_CERT_FILE: "/etc/ssl/cert.pem" };
    expect(mcpStdioServer(remote, { sourceEnv })!.env).toEqual({ ...network, OMB_GATE_UPSTREAM: JSON.stringify({ remote }), OMB_GATE_BUDGET: "0" });
    const record = `OMB_GATE_CONFIG_${"0".repeat(64)}`;
    expect(Object.keys(mcpStdioServer(remote, { sourceEnv, configEnvName: record })!.env!).sort()).toEqual([...Object.keys(network), record].sort());
    const gated = gateServer({ name: "whop", server: remote, threadId: "disposable-thread", budget: 0, toolScope: { allow: [] }, sourceEnv })!;
    expect(gated.env).toMatchObject(network);
    expect(gated.env).not.toHaveProperty("UNRELATED_SECRET");
    expect(gateServer({ ...input, toolScope: { allow: [] }, sourceEnv })!.env).not.toHaveProperty("HTTPS_PROXY");
  });

  it("refuses settings the gate could not read", () => {
    expect(() => mcpStdioServer(remote, { configEnvName: "OMB_GATE_UPSTREAM" })).toThrow(/private MCP gate/);
    expect(() => mcpStdioServer(remote, { directory: { name: "Not A Name" } })).toThrow(/tool search/);
    expect(() => mcpStdioServer(remote, { directory: { name: "whop", toolScope: { allow: null } as never } })).toThrow(/tool search/);
  });

  it("gives a scoped URL server one gate that searches and narrows", () => {
    const scope = { allow: ["mcp:whop:payments_list"] };
    const gated = gateServer({ name: "whop", server: remote, threadId: "disposable-thread", budget: 0, toolScope: scope, directory: true })!;
    expect(gated.command).toBe(MCP_GATE);
    expect(gated.env).toMatchObject({ OMB_GATE_SEARCH: "auto", OMB_GATE_TOOL_SCOPE: JSON.stringify(scope), OMB_GATE_UPSTREAM: JSON.stringify({ remote }) });
    expect(gated.env).not.toHaveProperty("OMB_GATE_DIRECTORY");
    const plain = gateServer({ name: "whop", server: remote, threadId: "disposable-thread", budget: 0, toolScope: scope })!;
    expect(plain.env).not.toHaveProperty("OMB_GATE_SEARCH");
    expect(gateServer({ ...input, toolScope: { allow: [] }, directory: true })!.env.OMB_GATE_SEARCH).toBe("auto");
    expect(gateServer({ name: "whop", server: remote, threadId: "disposable-thread", budget: 8_000, directory: true })).toBeNull();
  });

  it("gates an unselected URL server only when its own result limit is set", () => {
    expect(hasOwnResultBudget("whop", { whop: 40_000 })).toBe(true);
    expect(hasOwnResultBudget("whop", { whop: 0 })).toBe(false);
    expect(hasOwnResultBudget("whop", { other: 40_000 })).toBe(false);
    expect(hasOwnResultBudget("whop", undefined)).toBe(false);
    const gated = gateServer({ name: "whop", server: remote, threadId: "disposable-thread", budget: 40_000, gateRemote: true, directory: true })!;
    expect(gated.env.OMB_GATE_BUDGET).toBe("40000");
    expect(gated.env).not.toHaveProperty("OMB_GATE_TOOL_SCOPE");
    expect(JSON.parse(gated.env.OMB_GATE_UPSTREAM)).toEqual({ remote });
    // 0 = never trim: nothing to gate
    expect(gateServer({ name: "whop", server: remote, threadId: "disposable-thread", budget: 0, gateRemote: true })).toBeNull();
  });

  it("gives a person's own server its limit and leaves an engine's server alone", () => {
    const env = { OMB_MCP_RESULT_BUDGET: "12000" };
    expect(customServerGate("whop", true, { whop: 40_000 }, env)).toEqual({ budget: 40_000, gateRemote: true });
    expect(customServerGate("whop", true, { whop: 0 }, env)).toEqual({ budget: 0, gateRemote: false });
    expect(customServerGate("notes", true, { whop: 40_000 }, env)).toEqual({ budget: 12_000, gateRemote: false });
    expect(customServerGate("whop", false, { whop: 40_000 }, env)).toEqual({ budget: 0, gateRemote: false });
  });
});

describe("the gate's own query tool", () => {
  const server = { command: "npx", args: ["shop"] };
  const configEnvName = `OMB_GATE_CONFIG_${"a".repeat(64)}`;

  it("is named for each mount that is a trimming gate, whatever carries its configuration", () => {
    const trimming = gateServer({ name: "shop", server, threadId: "t", budget: 8_000 })!;
    const scopedOnly = gateServer({ name: "notes", server, threadId: "t", budget: 0, toolScope: { allow: ["mcp:notes:*"] } })!;
    const private_ = gateServer({ name: "files", server, threadId: "t", budget: 0, toolScope: { allow: ["mcp:files:*"] }, configEnvName })!;
    const privateTrimming = { ...private_, env: { [configEnvName]: JSON.stringify({ ...JSON.parse(private_.env[configEnvName]!), OMB_GATE_BUDGET: "500" }) } };
    expect(gateQueryTools({ shop: trimming, notes: scopedOnly, files: private_, docs: server, ogb: { command: "node", args: ["perm-proxy.js"] },
      lookalike: { ...server, env: { OMB_GATE_BUDGET: "8000" } } }))
      .toEqual(["mcp__shop__query_result"]);
    expect(gateQueryTools({ files: privateTrimming, broken: { args: trimming.args, env: {} } })).toEqual(["mcp__files__query_result"]);
  });
});

describe("untrimmed bot servers", () => {
  const gated = { command: "node", args: ["gate"], env: { OMB_GATE_BUDGET: "8000" } };
  const limit = (env: NodeJS.ProcessEnv, mounted: Record<string, unknown>, perServer?: Record<string, number>) => {
    limitUngatedOutput(env, mounted, Object.keys(mounted), perServer);
    return env.MAX_MCP_OUTPUT_TOKENS;
  };

  it("has the CLI save big results to a file only when a bot server reaches it untrimmed", () => {
    expect(limit({}, { docs: remote })).toBe(String(UNGATED_MCP_OUTPUT_TOKENS));
    expect(limit({}, { docs: gated })).toBeUndefined();
    expect(limit({}, {})).toBeUndefined();
    expect(limit({}, { docs: remote }, { docs: 0 })).toBeUndefined();
    expect(limit({ OMB_MCP_RESULT_BUDGET: "0" }, { docs: remote })).toBeUndefined();
    expect(limit({ MAX_MCP_OUTPUT_TOKENS: "40000" }, { docs: remote })).toBe("40000");
  });

  it("keeps a limit the bot's settings file sets", () => {
    const env: NodeJS.ProcessEnv = {};
    limitUngatedOutput(env, { docs: remote }, ["docs"], undefined, "40000");
    expect(env.MAX_MCP_OUTPUT_TOKENS).toBeUndefined();
  });

  it("leaves the process-wide limit unset when another untrimmed server asks for whole payloads", () => {
    expect(limit({}, { whole: remote, docs: remote }, { whole: 0 })).toBeUndefined();
    expect(limit({}, { docs: remote, whole: remote }, { whole: 0 })).toBeUndefined();
    expect(limit({}, { whole: gated, docs: remote }, { whole: 0 })).toBe(String(UNGATED_MCP_OUTPUT_TOKENS));
  });

  it("leaves it unset when a gate passes whole payloads through (a budget of 0)", () => {
    const whole = { ...gated, env: { OMB_GATE_BUDGET: "0" } };
    expect(limit({}, { whole, docs: remote })).toBeUndefined();
    expect(limit({}, { docs: remote, whole })).toBeUndefined();
  });
});
