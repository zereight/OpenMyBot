#!/usr/bin/env node
import http from "node:http";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { parseArgs } from "node:util";

const HELP = `Usage: node scripts/server-parity.mjs --data <folder> --node <port> --rust <port> [--threads <count>] [--tokens <file>] [--pages <folder>]

Sends the same requests to the Node server and to omb-server (server/rust), both already running on one copy of a data
folder, and compares status, content type and body byte for byte. It only sends GET requests and changes nothing.

  --data <folder>    The copy both servers run on.
  --node <port>      The Node server's port on 127.0.0.1.
  --rust <port>      omb-server's port on 127.0.0.1.
  --threads <count>  Only this many conversations. Default: all.
  --tokens <file>    A JSON list of session tokens, live or not, that both servers read at start. Each is presented as
                     each server's own cookie and as a bearer token, with and without an origin.
  --pages <folder>   The built app both servers serve: every file in it is asked for, and again with its tag.
  --help, -h         Show this help.

Prints one JSON object and exits 1 when an answer differs.`;

const { values } = parseArgs({ options: {
  data: { type: "string" }, node: { type: "string" }, rust: { type: "string" }, threads: { type: "string" }, tokens: { type: "string" }, pages: { type: "string" },
  help: { type: "boolean", short: "h", default: false },
} });
if (values.help) {
  console.log(HELP);
  process.exit(0);
}
if (!values.data || !values.node || !values.rust) {
  console.error("--data, --node and --rust are required; see --help");
  process.exit(2);
}

const PAGE = ["etag", "cache-control", "content-security-policy", "x-frame-options", "referrer-policy", "content-length"];
const agent = new http.Agent({ keepAlive: true });
const environment = readFileSync(join(values.data, "environment-id"), "utf8").replace(/[^a-z0-9]/gi, "").slice(0, 12);
const cookieName = (port) => `omb_session_${port}_${environment}`;
const get = (port, { path, headers = {}, cookie }) => new Promise((resolve, reject) => {
  http.get({ host: "127.0.0.1", port, path, agent, headers: { ...headers, ...(cookie ? { cookie: cookie(cookieName(port)) } : {}), ...(headers.origin === "own" ? { origin: `http://127.0.0.1:${port}` } : {}) } }, (res) => {
    const chunks = [];
    res.on("data", (chunk) => chunks.push(chunk));
    res.on("end", () => resolve({ status: res.statusCode, type: res.headers["content-type"], cookie: res.headers["set-cookie"]?.join(), page: PAGE.map((name) => res.headers[name]).join("\n"), body: Buffer.concat(chunks) }));
  }).on("error", reject);
});

const database = new DatabaseSync(join(values.data, "messages.db"), { readOnly: true });
const idAt = database.prepare("SELECT id FROM messages WHERE thread_id = ? ORDER BY rowid LIMIT 1 OFFSET ?");
const countOf = database.prepare("SELECT count(*) AS count FROM messages WHERE thread_id = ?");
const owners = ["bots.json", "groups.json"].flatMap((name) => JSON.parse(readFileSync(join(values.data, name), "utf8")));
const threads = [...new Set(owners.flatMap((owner) => [owner.threadId, ...(owner.tasks ?? []).map((task) => task.threadId)]))]
  .filter(Boolean).slice(0, values.threads ? Number(values.threads) : undefined);

// Left out of a comparison: a place in one run's own event stream, which no two servers share, and whether that server
// receives webhooks, which omb-server does not.
const LIVE = ["cursor", "ingress"];
const settled = (reply) => {
  const ends = [reply.body.subarray(0, 200), reply.body.subarray(-200)];
  if (!LIVE.some((key) => ends.some((end) => end.includes(`"${key}":`)))) return reply;
  const body = JSON.parse(reply.body);
  for (const key of LIVE) delete body[key];
  return { ...reply, body: Buffer.from(JSON.stringify(body)) };
};
const steps = database.prepare("SELECT thread_id, id FROM messages WHERE kind = ? ORDER BY rowid DESC LIMIT ?");
const bots = owners.filter((owner) => owner.modelSelection).map((bot) => bot.id);

function* requests() {
  const now = Date.now(), day = 86_400_000;
  yield { path: "/api/notifications" };
  yield { path: "/api/webhooks" };
  const { runs } = JSON.parse(readFileSync(join(values.data, "routines.json"), "utf8"));
  const [some] = runs.filter((run) => run.threadId);
  for (const query of ["", `?since=${now - 14 * day}`, `?since=${now + day}`, "?since=0", "?since=", "?since=x", `?from=${now - 30 * day}`, `?from=${now - 30 * day}&to=${now - 10 * day}`, `?to=${now - 10 * day}`, "?from=x&to=1", `?thread=${some?.threadId}`, "?thread=gone&since=1", "?thread=", "?history=gone"]) yield { path: `/api/routines${query}` };
  for (const { thread_id: thread, id } of [...steps.all("screen", 150), ...steps.all("activity", 300), ...steps.all("text", 20)]) {
    for (const part of ["image", "tool"]) yield { path: `/api/threads/${thread}/messages/${id}/${part}` };
  }
  for (const part of ["image", "tool"]) for (const path of [`${threads[0]}/messages/gone`, "gone/messages/gone"]) yield { path: `/api/threads/${path}/${part}` };
  const open = bots.slice(0, 2).join(",");
  for (const query of ["messages=0", "messages=1", "messages=50", "messages=200", `messages=200&tail=20&open=${open}`, "messages=200&tail=0", "messages=200&tail=5", "messages=7&tail=3", "messages=5&tail=5", "tail=5&messages=x", "messages=5&tail=x", "messages=-1&tail=x"]) yield { path: `/api/bots?${query}` };
  for (const bot of bots) for (const query of ["", "?messages=30"]) yield { path: `/api/bots/${bot}${query}` };
  for (const path of ["/api/bots/gone", "/api/bots/gone?messages=x", `/api/bots/${bots[0]}?messages=x`]) yield { path };
  for (const thread of threads) {
    const base = `/api/threads/${thread}/messages`;
    yield { path: base };
    yield { path: `${base}?limit=200` };
    const { count } = countOf.get(thread);
    for (const at of new Set([0, Math.floor(count / 2), count - 1])) {
      const id = idAt.get(thread, Math.max(at, 0))?.id;
      if (!id) continue;
      yield { path: `${base}?limit=7&before=${id}` };
      yield { path: `${base}?limit=8&around=${id}` };
    }
  }
  const base = `/api/threads/${threads[0]}/messages`;
  const first = idAt.get(threads[0], 0)?.id;
  for (const limit of ["", "0", "-0", "-1", "1.5", "x", "1e1", "0x10", "%205%20", "+5", "%2B5", "999", "Infinity", "1_0"]) yield { path: `${base}?limit=${limit}` };
  for (const query of [`before=${first}&around=${first}`, "before=gone", "around=gone", "before=", "around=", `limit=0&around=${first}`, `limit=0&before=${first}`, `limit=1&around=${first}`, "limit=3&limit=x"]) yield { path: `${base}?${query}` };
  yield { path: "/api/threads/gone/messages" };
  for (const headers of [
    { host: "evil.test" }, { host: "localhost:1" }, { host: "[::1]:9" }, { host: "localhost:x" }, { host: "10.0.0.1" },
    { origin: "https://evil.test" }, { origin: "http://localhost:5173" }, { origin: "null" },
    { "sec-fetch-site": "same-origin" }, { "sec-fetch-dest": "empty" }, { "sec-fetch-mode": "cors" },
    { "x-forwarded-for": "127.0.0.1" }, { "x-real-ip": "1.1.1.1" }, { forwarded: "for=x" },
  ]) yield { path: base, headers };
}

function* signedIn() {
  const path = `/api/threads/${threads[0]}/messages?limit=2`;
  const origins = [{}, { origin: "own" }, { origin: "https://evil.test" }, { origin: "http://localhost:1" }, { "sec-fetch-site": "same-origin" }];
  for (const token of values.tokens ? JSON.parse(readFileSync(values.tokens, "utf8")) : []) {
    for (const headers of origins) {
      yield { path, headers, cookie: (name) => `a=b; ${name}=${token}` };
      yield { path, headers: { ...headers, authorization: `Bearer ${token}` } };
    }
    yield { path, headers: { authorization: `bearer   ${token} ` } };
    yield { path, headers: { authorization: `Bearer ${token} x` } };
    yield { path, headers: { authorization: `Basic ${token}` } };
    yield { path, headers: { "x-forwarded-proto": "https, http", host: "bots.example" }, cookie: (name) => `${name}=${token}` };
    yield { path, headers: { "x-forwarded-proto": "https", host: "Bots.example", origin: "https://bots.example" }, cookie: (name) => `${name}=${token}` };
    yield { path, headers: { host: "bots.example", authorization: `Bearer ${token}` } };
    yield { path, cookie: (name) => `${name}=gone; ${name}=${token}` };
    yield { path, cookie: (name) => `${name}=${token}; ${name}=gone` };
    yield { path, cookie: (name) => `${name}=; other=${token}` };
    yield { path, cookie: (name) => `${name}x=${token}` };
  }
}

function* pages() {
  if (!values.pages) return;
  const files = readdirSync(values.pages, { recursive: true, withFileTypes: true }).filter((entry) => entry.isFile());
  for (const { parentPath, name } of files) {
    const file = join(parentPath, name), { size, mtimeMs } = statSync(file);
    const path = `/${relative(values.pages, file)}`, tag = `W/"${size.toString(16)}-${Math.trunc(mtimeMs).toString(16)}"`;
    yield { path };
    yield { path, headers: { "if-none-match": `"x", ${tag}` } };
  }
  for (const path of ["/", "/rail", "/point", "/rail/", "/rail/more", "/settings", "/pair", "/assets", "/assets/", "/assets/gone.js", "/index.html/x", "/../package.json", "/..%2fpackage.json", "/%2e%2e/package.json", "/....//package.json", "/.../index.html", "//index.html", "//evil.test/x", "/./rail", "/a?b=/../c", "/%00", "/index.HTML", "/.well-known", `/${"a".repeat(300)}`]) {
    yield { path };
    yield { path, headers: { host: "evil.test", "sec-fetch-site": "cross-site", "if-none-match": "*" } };
  }
}

/** The two cookies are the same but for the port in the name and the second they were counted in. */
const sameCookie = (node, rust) => {
  const read = (cookie, port) => /^([^=]+)=(.*); Max-Age=(\d+)(; Secure)?$/.exec(cookie ?? "")?.slice(1).map((part) => (part === cookieName(port) ? "name" : part));
  const [a, b] = [read(node, values.node), read(rust, values.rust)];
  if (!a || !b) return node === rust;
  return Math.abs(a[2] - b[2]) <= 2 && [0, 1, 3].every((at) => a[at] === b[at]);
};

const differences = [];
const statuses = {};
const ms = { node: 0, rust: 0 };
let compared = 0, bytes = 0;
const timed = async (name, request) => {
  const from = performance.now();
  const reply = await get(values[name], request);
  ms[name] += performance.now() - from;
  return reply;
};
for (const request of [...pages(), ...signedIn(), ...requests()]) {
  const node = settled(await timed("node", request)), rust = settled(await timed("rust", request));
  compared++;
  bytes += node.body.length;
  statuses[node.status] = (statuses[node.status] ?? 0) + 1;
  if (node.status === rust.status && node.type === rust.type && ((request.path.startsWith("/api/") && node.type === "application/json") || node.page === rust.page) && sameCookie(node.cookie, rust.cookie) && node.body.equals(rust.body)) continue;
  let at = 0;
  while (at < node.body.length && node.body[at] === rust.body[at]) at++;
  const near = (reply) => ({ status: reply.status, cookie: reply.cookie, page: reply.page, type: reply.type, length: reply.body.length, near: reply.body.subarray(Math.max(0, at - 60), at + 60).toString() });
  differences.push({ ...request, at, node: near(node), rust: near(rust) });
}
/** What a stream opens with: its headers and first event, with the run's own place in it named. */
const opening = (port, cursor, headers, query) => new Promise((resolve, reject) => {
  http.get({ host: "127.0.0.1", port, path: `/api/events${query}`, headers }, (res) => {
    let text = "";
    res.setEncoding("utf8").on("data", (chunk) => {
      text += chunk;
      if (!text.includes("\n\n")) return;
      res.destroy();
      const { "content-type": type, "cache-control": cache, "x-accel-buffering": buffering } = res.headers;
      resolve(JSON.stringify([res.statusCode, type, cache, buffering, text.replaceAll(cursor, "cursor")]));
    }).on("end", () => resolve(JSON.stringify([res.statusCode, text])));
  }).on("error", reject);
});
const cursorOf = async (port) => JSON.parse((await get(port, { path: "/api/bots?messages=0" })).body).cursor;
for (const ask of [() => [{}, ""], (at) => [{}, `?since=${at}`], (at) => [{ "last-event-id": at }, "?since=gone:1"], (at) => [{ "last-event-id": "gone:1" }, `?since=${at}`],
  () => [{}, "?since=gone:0"], () => [{ "sec-fetch-site": "same-origin" }, ""], () => [{ origin: "https://evil.test" }, ""]]) {
  const [node, rust] = await Promise.all([values.node, values.rust].map(async (port) => {
    const cursor = await cursorOf(port);
    return opening(port, cursor, ...ask(cursor));
  }));
  compared++;
  if (node !== rust) differences.push({ path: "/api/events", asked: ask.toString(), node, rust });
}
agent.destroy();
console.log(JSON.stringify({
  threads: threads.length, compared, bytes, statuses, ms: { node: Math.round(ms.node), rust: Math.round(ms.rust) },
  leftOut: LIVE, different: differences.length, differences: differences.slice(0, 5),
}, null, 2));
process.exitCode = differences.length ? 1 : 0;
