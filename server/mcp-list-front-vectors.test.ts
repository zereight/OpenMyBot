import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, expect, it, vi } from "vitest";

import { createListFront, LIST_MAX_AGE_MS, secretValues } from "./mcp-list-front.ts";

const VECTORS = fileURLToPath(new URL("./mcp-list-front.vectors.json", import.meta.url));
const NOW = 1_700_000_000_000;
const FILE = "abc.def.json";

type Step = { client: string } | { server: string } | { advance: number } | { ended: true };
interface Case { name: string; savedText: string | null; others: string[]; waitMs: number; secrets: string[]; steps: Step[] }

const line = (message: object) => JSON.stringify({ jsonrpc: "2.0", ...message });
const ask = (message: object): Step => ({ client: line(message) });
const say = (message: object): Step => ({ server: line(message) });
const tool = (name: string) => ({ name, description: `${name} tool`, inputSchema: { type: "object", properties: {} } });
const tools = (...names: string[]) => ({ tools: names.map(tool) });
const INIT = { protocolVersion: "2025-11-25", capabilities: { tools: {}, prompts: { subscribe: 1.5 }, logging: {} }, serverInfo: { name: "slow", version: "1" } };
const NOT_FOUND = { code: -32601, message: "Method not found" };
const record = (names: string[], more: Record<string, unknown> = {}, top: Record<string, unknown> = {}) => JSON.stringify({
  v: 1, savedAt: NOW - 5_000, protocol: "2025-11-25",
  answers: { "server/discover": { error: NOT_FOUND }, initialize: { result: INIT }, "tools/list": { result: tools(...names) }, ...more },
  ...top,
});
const CONNECT: Step[] = [
  ask({ id: "server-discover-probe-1", method: "server/discover" }),
  ask({ id: 0, method: "initialize", params: { protocolVersion: "2025-11-25", capabilities: {}, clientInfo: { name: "claude-code", version: "2.1.337" } } }),
  ask({ method: "notifications/initialized" }),
  ask({ id: 1, method: "tools/list" }),
];
const own = (n: number) => `omb-list-front-${n}`;
const UP = (...names: string[]): Step[] => [say({ id: own(1), result: { ...INIT, serverInfo: { name: "slow", version: "2" } } }), say({ id: own(2), result: tools(...names) })];
const call = (id: unknown, name: string): Step => ask({ id, method: "tools/call", params: { name, arguments: {} } });
const one = (name: string, savedText: string | null, steps: Step[], more: Partial<Case> = {}): Case => ({ name, savedText, others: [], waitMs: 1_000, secrets: [], steps, ...more });

const cases: Case[] = [
  one("nothing saved: the server answers and its answers are saved", null, [
    ...CONNECT, say({ id: "server-discover-probe-1", error: NOT_FOUND }), say({ id: 0, result: INIT }), say({ id: 1, result: tools("alpha", "beta") }),
    call(2, "alpha"), say({ id: 2, result: { content: [] } }), ask({ id: 3, method: "tools/list" }), say({ id: 3, result: tools("alpha") }),
  ], { others: ["abc.old.json", "abc.old.txt", "xyz.def.json", "abcd.x.json"] }),
  one("nothing saved: the list is asked before the handshake is answered", null, [
    ask({ id: 1, method: "tools/list" }), say({ id: 1, result: tools("alpha") }), ask({ id: 0, method: "initialize", params: { protocolVersion: "2025-06-18" } }), say({ id: 0, result: INIT }),
    ask({ id: 5, method: "prompts/list" }), say({ id: 5, result: { prompts: [] } }),
  ]),
  one("nothing saved: a list that fails, pages, or a server that speaks discovery saves nothing", null, [
    ...CONNECT, say({ id: 0, result: INIT }), say({ id: 1, error: { code: -32000, message: "no" } }), ask({ id: 2, method: "tools/list" }), say({ id: 2, result: tools("alpha") }),
  ]),
  one("nothing saved: a paged list is not saved", null, [...CONNECT, say({ id: 0, result: INIT }), say({ id: 1, result: { ...tools("alpha"), nextCursor: "more" } })]),
  one("nothing saved: a server answering discovery is not saved", null, [
    ...CONNECT, say({ id: "server-discover-probe-1", result: { supportedVersions: ["2026-01-01"] } }), say({ id: 0, result: INIT }), say({ id: 1, result: tools("alpha") }),
  ]),
  one("nothing saved: a credential in an answer keeps the record unwritten", null, [
    ...CONNECT, say({ id: 0, result: { ...INIT, instructions: "use sekret-token-123" } }), say({ id: 1, result: tools("alpha") }),
  ], { secrets: ["sekret-token-123"] }),
  one("nothing saved: lines that are not JSON, numeric and string ids apart", null, [
    { client: "not json" }, { server: "also not json" }, { client: "[1,2]" }, ask({ id: "1", method: "initialize", params: { protocolVersion: "2025-11-25" } }), ask({ id: 1, method: "tools/list" }),
    say({ id: 1, result: tools("alpha") }), say({ id: "1", result: INIT }), ask({ id: 1.0, method: "tools/list" }), say({ id: 1, method: "tools/list", result: tools("x") }), say({ id: 1, result: tools("beta") }),
  ]),
  one("saved: answers the handshake and the list at once, holds a call, releases it once the server listed the same tools", record(["alpha"]), [
    ...CONNECT, ask({ id: 9, method: "ping" }), call(2, "alpha"), ask({ id: 4, result: { roots: [] } }), ask({ method: "notifications/cancelled", params: { requestId: 7 } }),
    ...UP("alpha"), call(3, "alpha"), ask({ id: 5, method: "tools/list" }), say({ id: 5, result: tools("alpha", "late") }),
  ]),
  one("saved: a changed list is saved, the client is told, a call to a tool only the saved list had fails", record(["alpha", "gone"]), [
    ...CONNECT, call(2, "gone"), call("x", "alpha"), ...UP("alpha", "gamma"), call(3, "gone"), ask({ method: "tools/call", params: { name: "gone" } }), call(4, "gamma"),
    ask({ id: 6, method: "tools/list" }), say({ id: 6, result: tools("alpha", "gone") }), call(7, "gone"),
  ]),
  one("saved: the same list in another key order changes nothing", record(["alpha"]), [
    ...CONNECT, say({ id: own(1), result: INIT }), say({ id: own(2), result: { tools: [{ inputSchema: { properties: {}, type: "object" }, description: "alpha tool", name: "alpha" }] } }),
  ]),
  one("saved: a call that waits too long is answered and the record dropped; later ones wait their own time", record(["alpha"]), [
    ...CONNECT, call(2, "alpha"), { advance: 400 }, ask({ id: 3, method: "resources/read", params: { uri: "x" } }), ask({ method: "notifications/roots/list_changed" }),
    { advance: 600 }, { advance: 399 }, { advance: 1 }, ...UP("alpha"),
  ]),
  one("saved: a wait given in fractions rounds as the message says", record(["alpha"]), [...CONNECT, call(2, "alpha"), { advance: 1_500 }], { waitMs: 1_500 }),
  one("saved: the server stops before it is up", record(["alpha"]), [
    ...CONNECT, call(2, "alpha"), ask({ id: null, method: "tools/call", params: { name: "alpha" } }), ask({ id: { a: 1 }, method: "resources/read" }), ask({ id: 3, method: "resources/read" }),
    { ended: true }, { ended: true },
  ]),
  one("saved: the server stops after it listed", record(["alpha"]), [...CONNECT, ...UP("alpha"), { ended: true }]),
  one("saved: the server refuses to start; what waited goes through", record(["alpha"]), [
    ...CONNECT, call(2, "alpha"), say({ id: own(1), error: { code: -32000, message: "boom" } }), call(3, "alpha"),
  ]),
  one("saved: the server's own list fails or pages", record(["alpha"], { "prompts/list": { result: { prompts: [] } } }), [
    ...CONNECT, call(2, "alpha"), say({ id: own(1), result: INIT }), say({ id: own(3), error: { code: -32000, message: "no prompts" } }), say({ id: own(2), result: { ...tools("alpha"), nextCursor: "n" } }),
  ]),
  one("saved: a client asking another protocol revision is answered by the server", record(["alpha"]), [
    ask({ id: "server-discover-probe-1", method: "server/discover" }), ask({ id: 0, method: "initialize", params: { protocolVersion: "2024-11-05" } }), say({ id: 0, result: INIT }),
    ask({ id: 1, method: "tools/list" }), say({ id: 1, result: tools("beta") }),
  ]),
  one("saved: a handshake without parameters is another revision too", record(["alpha"]), [ask({ id: 0, method: "initialize" }), ask({ id: 1, method: "tools/list" })]),
  one("saved: prompts and resources saved are answered and asked again; a list not saved waits", record(["alpha"], {
    "prompts/list": { result: { prompts: [{ name: "p" }] } }, "resources/list": { result: { resources: [] } }, "resources/templates/list": { error: NOT_FOUND },
  }), [
    ...CONNECT, ask({ id: 2, method: "prompts/list" }), ask({ id: 3, method: "resources/list" }), ask({ id: 4, method: "resources/templates/list" }),
    ask({ id: 5, method: "tools/list", params: { cursor: "c" } }), ask({ id: 6, method: "prompts/list", params: {} }),
    say({ id: own(1), result: INIT }), say({ id: own(3), result: { prompts: [{ name: "q" }] } }), say({ id: own(4), result: { resources: [] } }), say({ id: own(5), error: NOT_FOUND }),
    say({ id: own(2), result: tools("alpha") }),
  ]),
  one("saved: no saved discovery answer is a method not found; the notification the client sent is the one the server gets", JSON.stringify({
    v: 1, savedAt: NOW, protocol: "2025-11-25", answers: { initialize: { result: { protocolVersion: "2025-11-25" } }, "tools/list": { result: tools("alpha") } },
  }), [
    ask({ id: "d", method: "server/discover" }), ask({ id: 0, method: "initialize", params: { protocolVersion: "2025-11-25", extra: [1, 2.5, "x"] } }),
    { client: '{"jsonrpc":"2.0","method":"notifications/initialized","params":{"a":1}}' }, say({ id: own(1), result: INIT }), ask({ method: "notifications/initialized" }), say({ id: own(2), result: tools("alpha") }),
  ]),
  one("saved: the server is up before the client's notification", record(["alpha"]), [
    ask({ id: 0, method: "initialize", params: { protocolVersion: "2025-11-25" } }), say({ id: own(1), result: INIT }), ask({ method: "notifications/initialized" }), say({ id: own(2), result: tools("alpha") }),
  ]),
  one("saved: a credential in the server's new list drops nothing but writes nothing", record(["alpha"]), [...CONNECT, ...UP("alpha", "sekret-token-123")], { secrets: ["sekret-token-123"] }),
  one("a record a week old is dropped", record(["alpha"], {}, { savedAt: NOW - LIST_MAX_AGE_MS - 1 }), CONNECT),
  one("a record exactly a week old is read", record(["alpha"], {}, { savedAt: NOW - LIST_MAX_AGE_MS }), CONNECT),
  one("a record from the future is dropped", record(["alpha"], {}, { savedAt: NOW + 60_001 }), CONNECT),
  one("a record a minute ahead is read", record(["alpha"], {}, { savedAt: NOW + 60_000 }), CONNECT),
  one("a record of another version is dropped", record(["alpha"], {}, { v: 2 }), CONNECT),
  one("a record without a tool list is dropped", JSON.stringify({ v: 1, savedAt: NOW, protocol: null, answers: { initialize: { result: INIT }, "tools/list": { error: NOT_FOUND } } }), CONNECT),
  one("a record whose tools are not a list is dropped", JSON.stringify({ v: 1, savedAt: NOW, protocol: null, answers: { initialize: { result: INIT }, "tools/list": { result: { tools: {} } } } }), CONNECT),
  one("a record without a handshake is dropped", JSON.stringify({ v: 1, savedAt: NOW, protocol: null, answers: { initialize: null, "tools/list": { result: tools("alpha") } } }), CONNECT),
  one("a record that is not JSON is dropped", "{ not json", CONNECT),
  one("a record that is not an object is dropped", "null", CONNECT),
  one("a record with no protocol answers a handshake that names none", JSON.stringify({ v: 1, savedAt: NOW, answers: { initialize: { result: INIT }, "tools/list": { result: tools("alpha") } } }),
    [ask({ id: 0, method: "initialize", params: {} }), ask({ id: 1, method: "tools/list" })]),
];

const secretEnvs: Array<Record<string, string>> = [
  { OMB_CONNECTOR_TOKEN: "connector-token-0123456789", OMB_CONNECTOR_UPSTREAM_HEADERS: JSON.stringify({ authorization: "Bearer hdr-0123456789" }), PATH: "/usr/bin:/bin", SHORT_KEY: "1234567" },
  { OMB_GATE_UPSTREAM: JSON.stringify({ command: "node", args: ["--header", "Authorization: bearer   arg-0123456789 tail"], env: { API_KEY: "upstream-key-012345", PLAIN: "plain-value-0123",
    OMB_REMOTE: JSON.stringify({ headers: { "x-api": "nested-header-0123" }, list: [{ Password: "pw-0123456789" }] }) } }) },
  { MY_SESSION: "  {\"a\":\"inner-session-01\"}", NOTE: "Bearer short", OTHER: "xBEARER\ttabbed-0123456789", BROKEN_AUTH: "[not json but long enough" },
  { DEEP: JSON.stringify({ a: { b: { c: { d: { secret: "depth-six-012345" } } } } }), DEEPER: JSON.stringify({ a: { b: { c: { d: { e: { secret: "depth-seven-0123" } } } } } }) },
  { "PASS": "éééééééé", "COOKIE": "🍪🍪🍪🍪", "N": "{\"token\": 1234567890, \"auth\": [\"array-auth-0123\"]}" },
];

function play(one: Case) {
  const dir = mkdtempSync(join(tmpdir(), "omb-list-vectors-"));
  try {
    vi.useFakeTimers({ now: NOW });
    const folder = join(dir, "bot");
    const file = join(folder, FILE);
    if (one.savedText !== null || one.others.length) mkdirSync(folder, { recursive: true });
    if (one.savedText !== null) writeFileSync(file, one.savedText);
    for (const other of one.others) writeFileSync(join(folder, other), "{}");
    let out: string[][] = [];
    const front = createListFront({ file, label: "This tool server", waitMs: one.waitMs, secrets: one.secrets,
      toClient: (sent) => out.push(["client", sent]), toServer: (sent) => out.push(["server", sent]), onListed: () => out.push(["listed"]) });
    const outputs = one.steps.map((step) => {
      out = [];
      if ("client" in step) front.fromClient(step.client);
      else if ("server" in step) front.fromServer(step.server);
      else if ("advance" in step) vi.advanceTimersByTime(step.advance);
      else front.ended();
      return out;
    });
    return { ...one, outputs, record: existsSync(file) ? JSON.parse(readFileSync(file, "utf8")) as unknown : null, left: existsSync(folder) ? readdirSync(folder).sort() : [] };
  } finally {
    vi.useRealTimers();
    rmSync(dir, { recursive: true, force: true });
  }
}

afterEach(() => { vi.useRealTimers(); });

it("answers the shared list-front vectors the way the file gate/rust reads says", () => {
  const computed = JSON.parse(JSON.stringify({ now: NOW, file: FILE, cases: cases.map(play), secrets: secretEnvs.map((env) => ({ env, values: secretValues(env) })) })) as unknown;
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed)}\n`);
  expect(computed, "mcp-list-front.ts changed what the front answers. Port the same change to gate/rust/src/list_front.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/mcp-list-front-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
