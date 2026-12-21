// What an engine that only starts commands is sent for a session's servers: each of OpenMyBot's own as the gate that
// reaches its endpoint in the app, with the mount's own settings kept, and every other server as it was.
import { expect } from "vitest";

import type { AcpMcpServer } from "../drivers/turn-mcp.ts";
import { ownMcpOverHttp } from "../drivers/own-mcp-url.ts";
import { MCP_GATE } from "../proxy-paths.ts";

export function expectOwnServersAsGates(sent: AcpMcpServer[], mounted: AcpMcpServer[]): void {
  expect(sent.map((server) => server.name)).toEqual(mounted.map((server) => server.name));
  mounted.forEach((server, index) => {
    const env = "command" in server ? Object.fromEntries(server.env.map(({ name, value }) => [name, value])) : {};
    const own = "command" in server ? ownMcpOverHttp({ ...server, env }) : null;
    if (!own || !("command" in server)) return expect(sent[index]).toBe(server);
    const gate = sent[index] as Extract<AcpMcpServer, { command: string }>;
    const gateEnv = Object.fromEntries(gate.env.map(({ name, value }) => [name, value]));
    expect({ command: gate.command, args: gate.args }).toEqual({ command: MCP_GATE, args: [] });
    expect(gateEnv).toEqual({ ...env, OMB_GATE_NAME: server.name, OMB_GATE_BUDGET: "0",
      OMB_GATE_UPSTREAM: JSON.stringify({ command: server.command, args: server.args, env: {}, remote: { type: "http", url: own.url, headers: own.headers } }) });
  });
}
