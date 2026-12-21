#!/usr/bin/env node
import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const QUERY = "query_result";
const ROOT = fileURLToPath(new URL("..", import.meta.url));
const HELP = `Usage: node scripts/gate-parity.mjs [--bin <omb-gate>] [--calls <n>]

Sends the same generated MCP frames through server/mcp-gate.ts and the Rust gate and compares every answer byte for byte.
Prints one JSON object: frames sent, identical answers, and the differing ones by kind with two samples each.
Exits 1 when an answer other than query_result differs: query_result answers are known to differ in object key order
and JMESPath error wording (gate/rust/README.md), and are counted, never hidden.

  --bin <path>   the Rust gate (default gate/rust/target/release/omb-gate; build it with
                 cargo build --release --manifest-path gate/rust/Cargo.toml)
  --calls <n>    generated tool calls per setting (default 400)`;

const args = process.argv.slice(2);
if (args.includes("--help") || args.includes("-h")) { console.log(HELP); process.exit(0); }
const option = (name, fallback) => args.includes(name) ? args[args.indexOf(name) + 1] : fallback;
const bin = option("--bin", join(ROOT, "gate/rust/target/release/omb-gate"));
const calls = Number(option("--calls", "400"));
if (!existsSync(bin)) { console.error(`No Rust gate at ${bin}. Build it: cargo build --release --manifest-path gate/rust/Cargo.toml, or pass --bin <path>.`); process.exit(2); }
if (!Number.isInteger(calls) || calls < 1) { console.error("--calls needs a positive whole number, such as --calls 400."); process.exit(2); }

const UPSTREAM = `
const send = (id, result) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id, result }) + "\\n");
let rest = "";
process.stdin.setEncoding("utf8");
process.stdin.on("data", (chunk) => {
  rest += chunk;
  for (let at = rest.indexOf("\\n"); at !== -1; at = rest.indexOf("\\n")) {
    const msg = JSON.parse(rest.slice(0, at));
    rest = rest.slice(at + 1);
    if (msg.method === "tools/list") send(msg.id, { tools: [{ name: "plain", inputSchema: { type: "object" } },
      { name: "typed", inputSchema: { type: "object" }, outputSchema: { type: "object" } }, { name: "hidden", _meta: { ui: { visibility: ["app"] } } }] });
    else if (msg.method === "tools/call") send(msg.id, msg.params.arguments.result);
    else send(msg.id, { echoed: msg.method });
  }
});
`;

let seed = 7;
const rnd = (n) => { seed = (seed * 1103515245 + 12345) & 0x7fffffff; return seed % n; };
const word = () => ["alpha", "β-beta", "😀grin", "line\nbreak", "tab\tbed", "quote\"q", "한글", "x".repeat(rnd(120)), "\u2028sep", "back\\slash"][rnd(10)];
const scalar = () => [rnd(1000), rnd(1000) / 8, -rnd(50), 1.0, 1e21, 2.5e-7, true, null, word(), 123456789012][rnd(10)];
const record = (width) => Object.fromEntries(Array.from({ length: width }, (_, i) => [["k" + i, "id", "name", "a b", "키", "0"][rnd(6)] + (rnd(3) ? "" : i), rnd(4) ? scalar() : [scalar(), scalar()]]));
const list = (n) => Array.from({ length: n }, () => rnd(5) ? record(1 + rnd(5)) : scalar());
const payload = () => {
  switch (rnd(7)) {
    case 0: return list(rnd(400));
    case 1: return { items: list(rnd(400)), next: word() };
    case 2: return { a: list(rnd(200)), meta: record(3), b: list(rnd(200)), c: [] };
    case 3: return record(2 + rnd(30));
    case 4: return { ["wide_" + "k".repeat(rnd(3000))]: list(50) };
    case 5: return word().repeat(1 + rnd(900));
    default: return { nested: { items: list(100) }, top: list(rnd(30)) };
  }
};

const frames = [{ jsonrpc: "2.0", id: "list", method: "tools/list" }];
for (let i = 0; i < calls; i++) {
  const value = payload();
  const text = typeof value === "string" && rnd(2) ? value : JSON.stringify(value);
  const content = rnd(5) === 0 ? Array.from({ length: 1 + rnd(6) }, () => ({ type: "text", text: rnd(4) ? word().repeat(rnd(300)) : "" })) : [{ type: "text", text }];
  if (rnd(6) === 0) content.splice(rnd(content.length + 1), 0, { type: "image", data: "QUJD".repeat(rnd(500)), mimeType: "image/png" });
  const result = { content };
  if (rnd(3) === 0 && typeof value === "object") result.structuredContent = rnd(4) ? value : { other: list(rnd(300)) };
  if (rnd(8) === 0) result.isError = true;
  frames.push({ jsonrpc: "2.0", id: i, method: "tools/call", params: { name: ["plain", "typed", "unlisted"][rnd(3)], arguments: { result } } });
  if (i % 5 !== 4) continue;
  for (const query of ["length(@)", "@", "[0:3]", "items[0:2]", "keys(@)", "a[?id]", "[?"]) {
    frames.push({ jsonrpc: "2.0", id: `q${i}-${query}`, method: "tools/call", params: { name: "query_result", arguments: { result: `r${1 + rnd(40)}`, query } } });
  }
}
frames.push({ jsonrpc: "2.0", id: "hidden", method: "tools/call", params: { name: "hidden", arguments: { result: {} } } });

const SETTINGS = [{}, { OMB_GATE_BUDGET: "0" }, { OMB_GATE_BUDGET: "1" }, { OMB_GATE_BUDGET: "37" }, { OMB_GATE_BUDGET: "511" }, { OMB_GATE_BUDGET: "600" },
  { OMB_GATE_BUDGET: "2000", OMB_GATE_SPILL_HINT: "1" }, { OMB_GATE_BUDGET: "3000", OMB_MCP_TEXT_ONLY: "1" },
  { OMB_GATE_BUDGET: "900", OMB_GATE_TOOL_SCOPE: JSON.stringify({ allow: ["mcp:shop:*"], deny: ["mcp:shop:unlisted"] }) }];

const scratch = mkdtempSync(join(tmpdir(), "omb-gate-parity-"));
const upstream = join(scratch, "upstream.cjs");
writeFileSync(upstream, UPSTREAM);

async function answers(command, argv, env) {
  const spill = mkdtempSync(join(scratch, "spill-"));
  const gate = spawn(command, argv, { stdio: ["pipe", "pipe", "ignore"], env: { PATH: process.env.PATH, HOME: process.env.HOME, OMB_GATE_NAME: "shop", OMB_GATE_SPILL_DIR: spill,
    OMB_GATE_UPSTREAM: JSON.stringify({ command: process.execPath, args: [upstream] }), ...env } });
  const waiting = [];
  let rest = "";
  gate.stdout.setEncoding("utf8");
  gate.stdout.on("data", (chunk) => {
    rest += chunk;
    for (let at = rest.indexOf("\n"); at !== -1; at = rest.indexOf("\n")) { waiting.shift()?.(rest.slice(0, at)); rest = rest.slice(at + 1); }
  });
  const lines = [];
  for (const frame of frames) {
    const answered = new Promise((resolve) => waiting.push(resolve));
    gate.stdin.write(`${JSON.stringify(frame)}\n`);
    const line = await Promise.race([answered, new Promise((resolve) => setTimeout(resolve, 15_000))]);
    if (line === undefined) { gate.kill(); throw new Error(`${command} gave no answer to frame ${JSON.stringify(frame.id)} within 15 s under ${JSON.stringify(env)}; rerun that gate by hand with stderr shown.`); }
    lines.push(line.replaceAll(spill, "<spill>"));
  }
  gate.kill();
  return lines;
}

const report = { frames: 0, identical: 0, different: {}, samples: [] };
try {
  for (const env of SETTINGS) {
    const [rust, node] = await Promise.all([answers(bin, [], env), answers(process.execPath, ["--experimental-strip-types", "--no-warnings", join(ROOT, "server/mcp-gate.ts")], env)]);
    frames.forEach((frame, i) => {
      report.frames += 1;
      if (rust[i] === node[i]) { report.identical += 1; return; }
      const kind = frame.params?.name === QUERY ? `${QUERY} ${frame.params.arguments.query}` : frame.params?.name ?? frame.method;
      report.different[kind] = (report.different[kind] ?? 0) + 1;
      if (report.different[kind] > 2) return;
      let at = 0;
      while (rust[i][at] === node[i][at]) at += 1;
      report.samples.push({ kind, env, id: frame.id, at, rust: rust[i].slice(Math.max(0, at - 40), at + 80), node: node[i].slice(Math.max(0, at - 40), at + 80) });
    });
  }
} finally {
  rmSync(scratch, { recursive: true, force: true });
}
report.unexpected = Object.keys(report.different).filter((kind) => !kind.startsWith(QUERY));
console.log(JSON.stringify(report, null, 2));
process.exit(report.unexpected.length ? 1 : 0);
