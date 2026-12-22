#!/usr/bin/env node
import { spawn } from "node:child_process";
import { cpSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

import { removeTempDir, waitForExit } from "../server/testing/cleanup.ts";
import { freePortBlock } from "../server/testing/ports.ts";
import { verificationServerEnvironment } from "./control-omb.ts";

const HELP = `Usage: node scripts/turn-record.ts [--rust <binary>] [--tools <file>] [--out <file>]

Runs one Pi turn on the Node server, or on omb-server, against a fake pi, in a throwaway data folder, and prints everything the turn left
behind as JSON: the answer to the request, the events a window hears, the changed files and database rows, and what pi
was started with and told. Ids and times are numbered or blanked, so two runs print the same text. A server that takes
this work over has to print it too.

  --rust <binary>  Send the message to this omb-server, on the folder the Node server made.
  --tools <file>   Have the fake pi make these tool calls first: a JSON list of {name, args, result?, isError?}.
  --out <file>     Write the JSON here instead of printing it.
  --help, -h       Show this help.

Exits 1 and keeps the folder when the turn does not finish.`;

const { values } = parseArgs({ options: { rust: { type: "string" }, tools: { type: "string" }, out: { type: "string" }, help: { type: "boolean", short: "h", default: false } } });
if (values.help) {
  console.log(HELP);
  process.exit(0);
}

const ROOT = fileURLToPath(new URL("..", import.meta.url)).replace(/\/$/, "");
const scratch = mkdtempSync(join(tmpdir(), "omb-turn-"));
const home = join(scratch, "home");
const dump = join(scratch, "pi-dump.jsonl");
const MODEL = { instanceId: "pi", model: "ollama-cloud/glm-5.2" };
mkdirSync(join(home, "tmp"), { recursive: true });
const tools = values.tools ? { FAKE_PI_MODE: "tooluse", FAKE_PI_TOOLS: readFileSync(values.tools, "utf8") } : {};
writeFileSync(join(home, "config.json"), JSON.stringify({ instances: { pi: {
  driver: "piAgent", displayName: "Fake pi",
  config: { cli: join(ROOT, "server/testing/fake-pi-cli.ts") }, environment: { FAKE_PI_DUMP: dump, ...tools },
} } }));

async function until(what: string, done: () => boolean | Promise<boolean>): Promise<void> {
  const from = Date.now();
  while (!(await done())) {
    if (Date.now() - from > 60_000) throw new Error(`timed out waiting for ${what}`);
    await sleep(50);
  }
}

async function serve() {
  const port = await freePortBlock([0, 1]);
  const base = `http://127.0.0.1:${port}`;
  const child = spawn(process.execPath, [join(ROOT, "server/index.ts")], { cwd: ROOT, env: verificationServerEnvironment(process.env, home, port), stdio: ["ignore", "pipe", "pipe"] });
  let output = "";
  child.stdout.on("data", (chunk) => { output += chunk; });
  child.stderr.on("data", (chunk) => { output += chunk; });
  await until("the server", async () => {
    if (child.exitCode !== null) throw new Error(`the server exited with ${child.exitCode}:\n${output}`);
    return fetch(`${base}/api/health`).then((res) => res.ok, () => false);
  });
  const api = async (method: string, path: string, body?: unknown) => {
    const res = await fetch(`${base}${path}`, { method, headers: { origin: base, "content-type": "application/json" }, body: body === undefined ? undefined : JSON.stringify(body) });
    return { status: res.status, body: await res.json() as any };
  };
  return { port, base, api, stop: () => waitForExit(child, { signal: "SIGTERM" }) };
}

async function serveRust(binary: string) {
  const [port] = [await freePortBlock([0])];
  const base = `http://127.0.0.1:${port}`;
  const pages = join(scratch, "pages");
  mkdirSync(pages, { recursive: true });
  const env = verificationServerEnvironment(process.env, home, port);
  const child = spawn(binary, ["--data", home, "--port", String(port), "--pages", pages, "--own", "--pi-extension", join(ROOT, "server/drivers/pi-mcp-extension.ts")], { env, stdio: ["ignore", "pipe", "pipe"] });
  let output = "";
  child.stderr.on("data", (chunk) => { output += chunk; });
  await until("omb-server", () => {
    if (child.exitCode !== null) throw new Error(`omb-server exited with ${child.exitCode}:\n${output}`);
    return output.includes("omb-server on ");
  });
  const api = async (method: string, path: string, body?: unknown) => {
    const res = await fetch(`${base}${path}`, { method, headers: { origin: base, "content-type": "application/json" }, body: body === undefined ? undefined : JSON.stringify(body) });
    return { status: res.status, body: await res.json() as any };
  };
  return { port, base, api, stop: () => waitForExit(child, { signal: "SIGTERM" }) };
}

type Server = Awaited<ReturnType<typeof serve>>;

async function listen(server: Server) {
  const events: any[] = [];
  const abort = new AbortController();
  const stream = await fetch(`${server.base}/api/events`, { headers: { origin: server.base }, signal: abort.signal });
  let buffer = "", heard = Date.now();
  void (async () => {
    const decoder = new TextDecoder();
    for await (const chunk of stream.body!) {
      buffer += decoder.decode(chunk, { stream: true });
      const blocks = buffer.split("\n\n");
      buffer = blocks.pop()!;
      for (const block of blocks) {
        const data = block.split("\n").find((line) => line.startsWith("data: "));
        if (!data) continue;
        events.push(JSON.parse(data.slice(6)));
        heard = Date.now();
      }
    }
  })().catch(() => {});
  return { events, quietFor: () => Date.now() - heard, close: () => abort.abort() };
}

const parsed = (text: string): unknown => {
  try {
    return JSON.parse(text);
  } catch {
    const lines = text.split("\n").filter(Boolean);
    try {
      return lines.map((line) => JSON.parse(line));
    } catch {
      return text;
    }
  }
};

function tables(path: string): Record<string, string[]> {
  const db = new DatabaseSync(path, { readOnly: true });
  const names = db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND sql NOT LIKE 'CREATE VIRTUAL%' ORDER BY name").all() as { name: string }[];
  const rows = Object.fromEntries(names.map(({ name }) => [name, db.prepare(`SELECT * FROM "${name}"`).all().map((row) =>
    JSON.stringify(row, (_key, value) => (typeof value === "bigint" ? Number(value) : value?.type === "Buffer" || value instanceof Uint8Array ? "<bytes>" : value)))]));
  db.close();
  return rows;
}

const UNCOMPARED = /(^|\/)(tmp|providers|doctor-backups|engine-runs)\/|\.db-(shm|wal)$|^(perf-timings\.json|openmausbot-server\.lease|listen-url\.json|sessions\.json(\.open)?|doctor-state\.json)$/;

function snapshot(): Map<string, string | Record<string, string[]>> {
  const files = new Map<string, string | Record<string, string[]>>();
  for (const entry of readdirSync(home, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const path = join(entry.parentPath, entry.name), name = relative(home, path);
    if (UNCOMPARED.test(name)) continue;
    files.set(name, name.endsWith(".db") ? tables(path) : readFileSync(path, "utf8"));
  }
  return files;
}

function changes(before: ReturnType<typeof snapshot>, after: ReturnType<typeof snapshot>) {
  const added: Record<string, unknown> = {}, changed: Record<string, unknown> = {};
  for (const [name, now] of after) {
    const was = before.get(name);
    if (typeof now !== "string") {
      const rows = Object.fromEntries(Object.entries(now).flatMap(([table, list]) => {
        const old = (was as Record<string, string[]> | undefined)?.[table] ?? [];
        const gained = list.filter((row) => !old.includes(row)), lost = old.filter((row) => !list.includes(row));
        return gained.length || lost.length ? [[table, { gained: gained.map(parsed), lost: lost.map(parsed) }]] : [];
      }));
      if (Object.keys(rows).length) changed[name] = rows;
    } else if (was === undefined) added[name] = parsed(now);
    else if (was !== now) changed[name] = parsed(now);
  }
  return { added, changed, removed: [...before.keys()].filter((name) => !after.has(name)) };
}

function stable(recording: unknown, ports: number[]): string {
  const numbered = new Map<string, string>();
  const number = (kind: string, value: string) => {
    if (!numbered.has(value)) numbered.set(value, `<${kind}${[...numbered.values()].filter((label) => label.startsWith(`<${kind}`)).length + 1}>`);
    return numbered.get(value)!;
  };
  let text = JSON.stringify(recording, null, 2)
    .replaceAll(home, "<home>").replaceAll(scratch, "<scratch>").replaceAll(ROOT, "<repo>").replaceAll(process.execPath, "<node>")
    .replace(/(Current time when this message was sent: )[^\\"]+?\)\./g, "$1<time>.")
    .replace(/omb-pi-mcp-\w{6}/g, "omb-pi-mcp-<tmp>")
    .replace(/omb-pi-[0-9a-f]{16}/g, "omb-pi-<tmp>")
    .replace(/pi-session-\d+-/g, "pi-session-<pid>-")
    .replace(/omb-bearer-[0-9a-f]+-\d+/g, "omb-bearer-<token>")
    .replace(/\bev-[0-9a-z]+-(?=\d)/g, "ev-")
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, (id) => number("id", id))
    .replace(/\b[0-9a-f]{64}\b/g, (hash) => number("hash", hash))
    .replace(/\b\d{4}-\d\d-\d\d[T ]\d\d[:-]\d\d[:-]\d\d(\.\d+)?Z?/g, "<time>")
    .replace(/\b\d{4}-\d\d(-\d\d)?(?=\.(md|jsonl)\b)/g, "<date>")
    .replace(/- \d\d:\d\d · /g, "- <clock> · ")
    .replace(/\b1\d{12}(\.\d+)?\b/g, "0")
    .replace(/("(?:pid|[a-z]*[Mm]s|durationMs)\\?"\s*:\s*)\d+(\.\d+)?/g, "$10")
    .replace(/((?:\btoken|_TOKEN(?:_[A-Z]+)?)\\*"\s*:\s*\\*")[^"\\]+/g, "$1<token>");
  for (const port of ports) text = text.replaceAll(String(port), "<port>");
  return text;
}

let server = await serve();
let finished = false;
try {
  const { body: { bot } } = await server.api("POST", "/api/bots", {});
  const patched = await server.api("PATCH", `/api/bots/${bot.id}`, { modelSelection: MODEL, name: "Oracle", color: "teal" });
  if (patched.status !== 200) throw new Error(`choosing the fake pi failed: ${JSON.stringify(patched)}`);
  await until("the model list", () => existsSync(dump));
  await server.stop();
  const before = snapshot();
  cpSync(dump, `${dump}.seed`);
  writeFileSync(dump, "");

  server = values.rust ? await serveRust(values.rust) : await serve();
  const window = await listen(server);
  await until("the stream's hello", () => window.events.length > 0);
  await until("the server to settle", () => window.quietFor() > 1_500);
  window.events.length = 0;
  const reply = await server.api("POST", `/api/bots/${bot.id}/messages`, { text: "hello oracle" });
  if (reply.status >= 300) throw new Error(`the message was refused: ${JSON.stringify(reply)}`);
  await until("the turn to finish", () => window.quietFor() > 3_000 && window.events.some((event) => event.kind === "message" && event.message.role === "bot"));
  window.close();
  await server.stop();

  const pi = readFileSync(dump, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line)).filter((line) => !line.argv?.includes("--no-session"));
  const text = stable({ reply, events: window.events, files: changes(before, snapshot()), pi }, [server.port]);
  if (values.out) writeFileSync(values.out, `${text}\n`);
  else console.log(text);
  finished = true;
} catch (error) {
  console.error(error instanceof Error ? error.message : error);
  process.exitCode = 1;
} finally {
  await server.stop();
  if (!finished) console.error(`kept ${scratch}`);
  else await removeTempDir(scratch);
}
