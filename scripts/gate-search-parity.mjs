#!/usr/bin/env node
import { spawn } from "node:child_process";
import { createServer } from "node:http";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const HELP = `Usage: node scripts/gate-search-parity.mjs [--bin <omb-gate>] [setting ...]

Runs the same conversation through server/mcp-gate.ts and the Rust gate under each OMB_GATE_SEARCH, OMB_TOOL_LIMIT,
OMB_TOOL_SCHEMA_PROFILE, OMB_TOOL_LIST_SHARE and OMB_GATE_APPS setting and compares
everything each gate did: every line it answered, every frame its upstream server received, the files OMB_GATE_RECORD
and OMB_TOOL_LIST_RECORD name, every app report it posted, its exit code and what it wrote to stderr. Prints one JSON object with one row per setting and exits 1 when a
setting differs. For a differing setting both transcripts are kept and their paths are in the row.

  --bin <path>   the Rust gate (default gate/rust/target/release/omb-gate; build it with
                 cargo build --release --manifest-path gate/rust/Cargo.toml)
  setting        only these settings, by the names the report prints (default: all)`;

const args = process.argv.slice(2);
if (args.includes("--help") || args.includes("-h")) { console.log(HELP); process.exit(0); }
const binAt = args.indexOf("--bin");
const bin = binAt === -1 ? join(ROOT, "gate/rust/target/release/omb-gate") : args[binAt + 1];
const only = binAt === -1 ? args : args.filter((arg, at) => at !== binAt && at !== binAt + 1);
if (!bin || !existsSync(bin)) {
  console.error(`No Rust gate at ${bin}. Build it with cargo build --release --manifest-path gate/rust/Cargo.toml, or pass --bin <path>.\n\n${HELP}`);
  process.exit(2);
}

const UPSTREAM = `
const { appendFileSync } = require("node:fs");
const pages = JSON.parse(process.env.PAGES);
let listings = 0;
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  appendFileSync(process.env.SEEN, line + "\\n");
  const message = JSON.parse(line);
  if (message.id === undefined) return;
  const reply = (body) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: message.id, ...body }) + "\\n");
  if (message.method === "initialize" && process.env.REFUSE_EXTENSION && message.params?.capabilities?.extensions) return reply({ error: { code: -32602, message: "unknown capability" } });
  if (message.method === "initialize") return reply({ result: { protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "shop", version: "1" } } });
  if (message.method === "tools/list") {
    const at = message.params?.cursor ? Number(message.params.cursor.slice(1)) : 0;
    if (at === 0) listings += 1;
    if (String(at) === process.env.FAIL_PAGE) return reply({ error: { code: -32000, message: "page failed" } });
    if (process.env.ENDLESS) return reply({ result: { tools: [{ name: "t" + at, description: "one more", inputSchema: { type: "object" } }], nextCursor: "p" + (at + 1) } });
    if (process.env.BLANK_CURSOR) return reply({ result: { tools: pages[0], nextCursor: "" } });
    if (process.env.SHRINK && listings > 1) return reply({ result: { tools: pages[0].slice(0, 2) } });
    return reply({ result: { _meta: { page: at }, tools: pages[at] ?? [], ...(at + 1 < pages.length ? { nextCursor: "p" + (at + 1) } : {}), extra: "kept" } });
  }
  if (message.method === "tools/call") return reply({ result: { content: [{ type: "text", text: JSON.stringify({ ran: message.params.name, with: message.params.arguments, long: "z".repeat(900) }) }] } });
  reply({ error: { code: -32601, message: "Method not found" } });
});
`;

const tool = (name, description = "", properties = {}) => ({ name, description, inputSchema: { type: "object", properties } });
const shop = [tool("payments_list", "List payments, newest first.", { limit: { type: "integer" } }), tool("payments_refund", "Refund a payment.", { id: { type: "string" } }),
  tool("members_list", "List members."), tool("members_ban", "Ban a member.", { member: { type: "string" } })];
const many = Array.from({ length: 41 }, (_, index) => tool(`${["alpha", "beta", "gamma"][index % 3]}_${index}`, `Tool number ${index} lists things.`));
const wordy = (count) => Array.from({ length: count }, (_, index) => `word${index}`).join(" ");
const profiled = [...shop, tool("rooted", "Root anyOf.", {}), tool("wordy", "Long words.", Object.fromEntries(Array.from({ length: 40 }, (_, index) => [`field_${index}`, { type: "string", description: wordy(70) }]))),
  tool("nested", "Nested fields.", Object.fromEntries(Array.from({ length: 30 }, (_, index) => [`group_${index}`, { type: "object", description: wordy(8), properties: { rows: { type: "array" }, pick: { enum: ["a", 1] }, "x-order": { type: "string", title: "Order" } } }]))),
  tool("wide", "Left out.", Object.fromEntries(Array.from({ length: 14 }, (_, index) => [`choice_${index}`, { enum: ["e".repeat(1_000)] }]))), tool("payments_list", "Listed twice.")];
profiled[4].inputSchema = { anyOf: [{ required: ["pid"] }, { properties: { name: { type: "string" } }, required: ["name"] }], properties: { pid: { type: "integer" } } };
const viewed = (listed, uri, more = {}) => ({ ...listed, _meta: { ui: { resourceUri: uri, ...more } } });
const board = [viewed(shop[0], "ui://shop/payments"), shop[1], viewed(tool("view_only", "For the app's view."), "ui://shop/view", { visibility: ["app"] }), viewed(shop[2], "https://shop/not-a-view"), shop[3]];
const search = (mode, more = {}) => ({ OMB_GATE_SEARCH: mode, OMB_GATE_BUDGET: "0", ...more });
const noRefunds = { rules: [{ id: "no-refund", tools: ["mcp:shop:payments_refund"], message: "Refunds are off." }], protectedPaths: [] };

const SETTINGS = {
  always: { pages: [shop], env: () => search("always") },
  "auto, few tools": { pages: [shop], env: () => search("auto") },
  "auto, many tools": { pages: [[...many, ...shop]], env: () => search("auto") },
  "auto, five pages": { pages: [many.slice(0, 20), shop, many.slice(20), [], [tool("last_one", "The last page.")]], env: () => search("auto") },
  "auto, pages without end": { pages: [], env: () => search("auto"), upstream: { ENDLESS: "1" } },
  "always, a page fails": { pages: [shop, many.slice(0, 3), shop], env: () => search("always"), upstream: { FAIL_PAGE: "1" } },
  "auto, the list shrinks": { pages: [[...many, ...shop]], env: () => search("auto"), upstream: { SHRINK: "1" } },
  "auto, a blank cursor": { pages: [shop, many], env: () => search("auto"), upstream: { BLANK_CURSOR: "1" } },
  "auto, no tools": { pages: [[]], env: () => search("auto") },
  "auto, a tool named call_tool": { pages: [[tool("read", "Read."), tool("call_tool", "The server's own call_tool."), tool("payments_list", "List payments.")]], env: () => search("auto") },
  "always, recorded": { pages: [[...shop, { ...tool("annotated", "Read-only.", {}), annotations: { readOnlyHint: true }, title: "Annotated" }, { name: " ", description: "blank" }, { description: "nameless" }, "junk", tool("payments_list", "again")]],
    env: (scratch) => search("always", { OMB_GATE_RECORD: join(scratch, "deep", "record.json") }) },
  "always, tool selection": { pages: [shop, many.slice(0, 3)],
    env: () => search("always", { OMB_GATE_TOOL_SCOPE: JSON.stringify({ allow: ["mcp:shop:payments_list", "mcp:shop:members_list", "mcp:shop:members_ban", "mcp:shop:alpha_0"], deny: ["mcp:shop:members_ban"] }) }) },
  "always, guardrail": { pages: [shop], env: (scratch) => {
    writeFileSync(join(scratch, "policy.json"), JSON.stringify(noRefunds));
    return search("always", { OMB_GATE_TOOL_SCOPE: JSON.stringify({ allow: ["mcp:shop:*"] }), OMB_GATE_GUARDRAILS_FILE: join(scratch, "policy.json") });
  } },
  "always, result budget": { pages: [shop], env: () => search("always", { OMB_GATE_BUDGET: "500" }) },
  "auto, result budget": { pages: [shop], env: () => search("auto", { OMB_GATE_BUDGET: "500" }) },
  "a tool limit under the list": { pages: [shop, many.slice(0, 3)], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIMIT: "2" }) },
  "a tool limit over the list": { pages: [shop, many.slice(0, 3)], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIMIT: "99" }) },
  "a tool limit of none": { pages: [shop], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIMIT: "0" }) },
  "a tool limit and a result budget": { pages: [shop], env: () => ({ OMB_GATE_BUDGET: "500", OMB_TOOL_LIMIT: "4" }) },
  "always, a tool limit": { pages: [shop, many.slice(0, 3)], env: () => search("always", { OMB_TOOL_LIMIT: "2" }) },
  "a tool limit that is not a count": { pages: [shop, many.slice(0, 3)], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIMIT: "2 " }) },
  "a tool limit of six digits": { pages: [shop, many.slice(0, 3)], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIMIT: "000002" }) },
  "a Kimi schema profile": { pages: [profiled], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_SCHEMA_PROFILE: "moonshot" }) },
  "a Gemini schema profile": { pages: [profiled], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_SCHEMA_PROFILE: "gemini" }) },
  "a Gemini schema profile over pages, a result budget and a tool limit": { pages: [profiled.slice(0, 2), profiled.slice(2)], env: () => ({ OMB_GATE_BUDGET: "500", OMB_TOOL_SCHEMA_PROFILE: "gemini", OMB_TOOL_LIMIT: "3" }) },
  "always, a Gemini schema profile": { pages: [profiled], env: () => search("always", { OMB_TOOL_SCHEMA_PROFILE: "gemini" }) },
  "auto, a Kimi schema profile": { pages: [profiled], env: () => search("auto", { OMB_TOOL_SCHEMA_PROFILE: "moonshot" }) },
  "a schema profile that is a list share": { pages: [profiled], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_SCHEMA_PROFILE: "listShare:100" }) },
  "a list share": { pages: [profiled], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIST_SHARE: "9000" }) },
  "a list share too small for the list": { pages: [profiled], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIST_SHARE: "700" }) },
  "a list share of nothing, recorded": { pages: [profiled], env: (scratch) => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIST_SHARE: "0", OMB_TOOL_LIST_RECORD: join(scratch, "deep", "listed.json") }) },
  "a list record alone": { pages: [profiled], env: (scratch) => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIST_RECORD: join(scratch, "listed.json") }) },
  "a list share over pages": { pages: [profiled.slice(0, 2), profiled.slice(2)], env: (scratch) => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIST_SHARE: "700", OMB_TOOL_LIST_RECORD: join(scratch, "listed.json") }) },
  "a list share over pages under a tool limit": { pages: [profiled.slice(0, 5), profiled.slice(5)], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIST_SHARE: "700", OMB_TOOL_LIMIT: "4" }) },
  "always, a Gemini schema profile, a list share and both records": { pages: [profiled.slice(0, 2), profiled.slice(2)],
    env: (scratch) => search("always", { OMB_GATE_BUDGET: "500", OMB_TOOL_SCHEMA_PROFILE: "gemini", OMB_TOOL_LIST_SHARE: "500", OMB_TOOL_LIST_RECORD: join(scratch, "listed.json"), OMB_GATE_RECORD: join(scratch, "record.json") }) },
  "a list share that is not a count": { pages: [profiled], env: () => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIST_SHARE: "7e2" }) },
  "a list with a nameless tool, shared and recorded": { pages: [[...shop, { description: "nameless" }]], env: (scratch) => ({ OMB_GATE_BUDGET: "0", OMB_TOOL_LIST_SHARE: "100", OMB_TOOL_LIST_RECORD: join(scratch, "listed.json") }) },
  "an app server": { pages: [board], apps: { extension: true }, env: () => ({ OMB_GATE_BUDGET: "0" }) },
  "an app server that refuses the extension": { pages: [board], apps: { extension: true }, env: () => ({ OMB_GATE_BUDGET: "0" }), upstream: { REFUSE_EXTENSION: "1" } },
  "an app server asked without the extension": { pages: [board], apps: { extension: false }, env: () => ({ OMB_GATE_BUDGET: "500" }), upstream: { REFUSE_EXTENSION: "1" } },
  "always, an app server under a tool selection": { pages: [board], apps: { extension: true },
    env: () => search("always", { OMB_GATE_TOOL_SCOPE: JSON.stringify({ allow: ["mcp:shop:*"], deny: ["mcp:shop:members_ban"] }) }) },
  "an app server whose reports are refused": { pages: [board], apps: { extension: true, status: 500 }, env: () => ({ OMB_GATE_BUDGET: "0" }) },
  "an app mount that cannot be read": { pages: [board], env: () => ({ OMB_GATE_BUDGET: "0", OMB_GATE_APPS: "{" }) },
  "a value that is not a mode": { pages: [shop], env: (scratch) => search("sometimes", { OMB_GATE_RECORD: join(scratch, "unused.json") }) },
};

const call = (id, name, input) => ({ jsonrpc: "2.0", id, method: "tools/call", params: { name, ...(input === undefined ? {} : { arguments: input }) } });
const FRAMES = [
  { jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "parity", version: "1" } } },
  call("early", "search_tools", { query: "payments" }),
  call("early-call", "call_tool", { name: "payments_list" }),
  { jsonrpc: "2.0", id: 2, method: "tools/list" },
  call(3, "search_tools", { query: "list payments" }),
  call("3", "search_tools", { query: "ban member", limit: 1 }),
  call(4, "search_tools", {}),
  call(5, "describe_tool", { name: "payments_refund" }),
  call(6, "describe_tool", { name: "nope" }),
  call(7, "call_tool", { name: "payments_list", arguments: { limit: 2 } }),
  call(8, "call_tool", { name: "payments_list" }),
  call(9, "call_tool", { name: "nope", arguments: {} }),
  call(10, "call_tool", { name: "payments_refund", arguments: { id: "p1" } }),
  call(11, "call_tool", { name: "members_ban", arguments: { member: "m" } }),
  call(12, "call_tool", { name: "call_tool", arguments: { name: "read" } }),
  call(13, "call_tool", { arguments: {} }),
  call(14, "call_tool", { name: "payments_list", arguments: "x" }),
  call(15, "payments_list", { limit: 1 }),
  call(16, "payments_refund", { id: "direct" }),
  call(17, "search_tools"),
  { jsonrpc: "2.0", method: "tools/call", params: { name: "search_tools", arguments: { query: "no id" } } },
  { ...call(18, "call_tool", { name: "members_list", arguments: {}, extra: 1 }), _meta: { keep: true } },
  { jsonrpc: "2.0", id: "again", method: "tools/list", params: {} },
  call(19, "search_tools", { query: "last page alpha" }),
  call(20, "query_result", { result: "r1", query: "long" }),
  call(21, "alpha_0", {}),
  call(22, "call_tool", { name: "alpha_0" }),
];

async function conversation(command, argv, setting, scratch) {
  mkdirSync(scratch, { recursive: true });
  const upstream = join(scratch, "upstream.cjs");
  const seen = join(scratch, "seen");
  writeFileSync(upstream, UPSTREAM);
  const env = setting.env(scratch);
  const posted = [];
  const harness = setting.apps && createServer((request, response) => {
    const chunks = [];
    request.on("data", (chunk) => chunks.push(chunk)).on("end", () => {
      const body = Buffer.concat(chunks);
      posted.push({ method: request.method, path: request.url, authorization: request.headers.authorization, type: request.headers["content-type"], lengthMatches: Number(request.headers["content-length"]) === body.length, body: body.toString() });
      response.writeHead(setting.apps.status ?? 201, { "content-type": "application/json" }).end("{}");
    });
  });
  if (harness) {
    await new Promise((resolve) => harness.listen(0, "127.0.0.1", resolve));
    env.OMB_GATE_APPS = JSON.stringify({ server: "shop", harnessUrl: `http://127.0.0.1:${harness.address().port}/ignored/path`, token: "report-token", extension: setting.apps.extension });
  }
  const gate = spawn(command, argv, { stdio: ["pipe", "pipe", "pipe"], env: { PATH: process.env.PATH, HOME: process.env.HOME, OMB_GATE_NAME: "shop", OMB_GATE_SPILL_DIR: join(scratch, "spill"),
    OMB_GATE_UPSTREAM: JSON.stringify({ command: process.execPath, args: [upstream], env: { PAGES: JSON.stringify(setting.pages), SEEN: seen, ...setting.upstream } }), ...env } });
  const exited = new Promise((resolve) => gate.on("exit", resolve));
  gate.stdin.on("error", () => {});
  let stderr = "";
  gate.stderr.on("data", (chunk) => { stderr += chunk; });
  const lines = [];
  let wake = () => {};
  createInterface({ input: gate.stdout }).on("line", (line) => { lines.push(line); wake(); });
  const answers = [];
  for (const frame of FRAMES) {
    const before = lines.length;
    gate.stdin.write(`${JSON.stringify(frame)}\n`);
    const patience = frame.id === undefined || gate.exitCode !== null ? 300 : 15_000;
    if (lines.length === before) await new Promise((resolve) => { wake = resolve; setTimeout(resolve, patience); });
    await new Promise((resolve) => setTimeout(resolve, 30));
    answers.push({ sent: frame.id ?? null, got: lines.slice(before).map((line) => line.replaceAll(scratch, "<scratch>")) });
  }
  if (harness) await new Promise((resolve) => setTimeout(resolve, 400));
  gate.stdin.end();
  const code = await exited;
  if (harness) await new Promise((resolve) => harness.close(resolve));
  const [record, listed] = [env.OMB_GATE_RECORD, env.OMB_TOOL_LIST_RECORD].map((file) => file && existsSync(file) ? readFileSync(file, "utf8") : null);
  return { answers, listed, posted: posted.toSorted((a, b) => a.body.localeCompare(b.body)), upstreamSaw: existsSync(seen) ? readFileSync(seen, "utf8").split("\n").filter(Boolean) : [], record, code, stderr: stderr.replaceAll(scratch, "<scratch>") };
}

const scratch = mkdtempSync(join(tmpdir(), "omb-gate-search-parity-"));
const unknown = only.filter((name) => !(name in SETTINGS));
if (unknown.length) {
  console.error(`No setting named ${unknown.map((name) => JSON.stringify(name)).join(", ")}. The settings are: ${Object.keys(SETTINGS).map((name) => JSON.stringify(name)).join(", ")}.`);
  process.exit(2);
}
const rows = [];
for (const [name, setting] of Object.entries(SETTINGS)) {
  if (only.length && !only.includes(name)) continue;
  const node = await conversation(process.execPath, ["--experimental-strip-types", "--no-warnings", join(ROOT, "server/mcp-gate.ts")], setting, join(scratch, "node"));
  const rust = await conversation(bin, [], setting, join(scratch, "rust"));
  rmSync(join(scratch, "node"), { recursive: true, force: true });
  rmSync(join(scratch, "rust"), { recursive: true, force: true });
  const same = JSON.stringify(node) === JSON.stringify(rust);
  const row = { setting: name, same, answers: node.answers.reduce((sum, step) => sum + step.got.length, 0), upstreamSaw: node.upstreamSaw.length, recorded: node.record !== null || node.listed !== null, posted: node.posted.length, exit: [node.code, rust.code] };
  if (!same) {
    const kept = join(scratch, `differs-${rows.length}`);
    mkdirSync(kept);
    writeFileSync(join(kept, "node.json"), JSON.stringify(node, null, 1));
    writeFileSync(join(kept, "rust.json"), JSON.stringify(rust, null, 1));
    row.transcripts = kept;
  }
  rows.push(row);
}
const different = rows.filter((row) => !row.same).length;
if (!different) rmSync(scratch, { recursive: true, force: true });
console.log(JSON.stringify({ settings: rows.length, different, rows }, null, 2));
process.exit(different ? 1 : 0);
