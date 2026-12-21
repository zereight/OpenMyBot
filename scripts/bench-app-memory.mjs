#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const HELP = `Memory of a running desktop app, by process role. Reads only; prints one JSON object.

  node scripts/bench-app-memory.mjs [--pid PID] [--samples N] [--interval-s S]

  --pid         the app's main process. Left out: the one running electron-builder.yml's productName.
  --samples     how many times to measure (default 1).
  --interval-s  seconds between samples (default 10).

footprintMB is phys_footprint from macOS's footprint(1): what the process alone costs. rssMB counts pages shared
with other processes again in each, so it overstates a helper started from the app's own binary.
A role is the Chromium process type, the script a helper runs (mcp-remote-proxy.js), or the executable's name
(the title a process gave itself, where it has one).
Each number is given as the median and the max over the samples; a role missing from a sample counts as 0.`;

const { values } = parseArgs({ options: {
  pid: { type: "string" }, samples: { type: "string", default: "1" }, "interval-s": { type: "string", default: "10" },
  help: { type: "boolean", short: "h", default: false },
} });
if (values.help) {
  console.log(HELP);
  process.exit(0);
}
const fail = (message) => {
  console.error(message);
  process.exit(1);
};
if (process.platform !== "darwin") fail("bench-app-memory reads phys_footprint through macOS's footprint(1); run it on the Mac the app runs on.");
const positive = (name) => {
  const value = Number(values[name]);
  if (!(value > 0)) fail(`--${name} must be a number above 0, got "${values[name]}".`);
  return value;
};
const samples = Math.floor(positive("samples"));
const intervalS = positive("interval-s");

const SCRIPT = /([\w.-]+\.(?:c|m)?js)(?=\s|$)/;
const MB = 1024 * 1024;

function listProcesses() {
  const ps = (columns) => execFileSync("ps", ["-axo", columns], { encoding: "utf8", maxBuffer: 64 * MB }).split("\n");
  const executables = new Map(ps("pid=,comm=").flatMap((line) => {
    const match = /^\s*(\d+)\s+(.*)$/.exec(line);
    return match ? [[Number(match[1]), match[2]]] : [];
  }));
  return ps("pid=,ppid=,rss=,command=").flatMap((line) => {
    const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(.*)$/.exec(line);
    if (!match) return [];
    const pid = Number(match[1]);
    return [{ pid, ppid: Number(match[2]), rssBytes: Number(match[3]) * 1024, command: match[4].trim(), executable: executables.get(pid) ?? "" }];
  });
}

function mainPid(rows) {
  if (values.pid) {
    const pid = Number(values.pid);
    if (!rows.some((row) => row.pid === pid)) fail(`No process has pid ${values.pid}; pass the app's main process, or leave --pid out.`);
    return pid;
  }
  const product = /^productName:\s*(.+)$/m.exec(readFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", "electron-builder.yml"), "utf8"))[1].trim();
  const found = rows.filter((row) => row.command.endsWith(`/${product}.app/Contents/MacOS/${product}`));
  if (found.length === 0) fail(`No ${product}.app is running; start it, or pass its main process as --pid.`);
  if (found.length > 1) fail(`Several are running; pass one as --pid:\n${found.map((row) => `  ${row.pid}  ${row.command}`).join("\n")}`);
  return found[0].pid;
}

function tree(rows, root) {
  const children = Map.groupBy(rows, (row) => row.ppid);
  const out = [];
  const queue = [root];
  const seen = new Set(queue);
  for (const pid of queue) {
    out.push(pid);
    for (const child of children.get(pid) ?? []) {
      if (seen.has(child.pid)) continue;
      seen.add(child.pid);
      queue.push(child.pid);
    }
  }
  return new Set(out);
}

function roleOf(row, root) {
  if (row.pid === root) return "main";
  const type = /--type=([\w-]+)/.exec(row.command)?.[1];
  if (type === "utility") return `utility:${/--utility-sub-type=[\w.]*?(\w+)(?=\s|$)/.exec(row.command)?.[1] ?? "unknown"}`;
  if (type) return type;
  const script = SCRIPT.exec(row.command)?.[1];
  if (script) return script;
  return row.executable && row.command.startsWith(row.executable) ? basename(row.executable) : row.command.split(/\s/)[0];
}

function footprints(pids) {
  const folder = mkdtempSync(join(tmpdir(), "bench-app-memory-"));
  const file = join(folder, "footprint.json");
  try {
    try {
      execFileSync("footprint", ["--noCategories", "-f", "bytes", "-j", file, ...pids.flatMap((pid) => ["-p", String(pid)])], { stdio: "ignore" });
    } catch {}
    let parsed;
    try { parsed = JSON.parse(readFileSync(file, "utf8")); } catch { fail("footprint(1) gave no answer; check that /usr/bin/footprint runs for your own processes."); }
    return new Map(parsed.processes.map((entry) => [entry.pid, entry.footprint]));
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
}

function measure(root) {
  const rows = listProcesses();
  const inTree = tree(rows, root);
  const mine = rows.filter((row) => inTree.has(row.pid) && ![row.pid, row.ppid].includes(process.pid) && row.pid !== process.ppid);
  const footprintOf = footprints(mine.map((row) => row.pid));
  const roles = new Map();
  for (const row of mine) {
    const footprintBytes = footprintOf.get(row.pid);
    if (footprintBytes === undefined) continue;
    const role = roleOf(row, root);
    const tally = roles.get(role) ?? { procs: 0, footprintBytes: 0, rssBytes: 0 };
    roles.set(role, { procs: tally.procs + 1, footprintBytes: tally.footprintBytes + footprintBytes, rssBytes: tally.rssBytes + row.rssBytes });
  }
  return roles;
}

const median = (numbers) => {
  const sorted = [...numbers].sort((a, b) => a - b);
  const middle = sorted.length >> 1;
  return sorted.length % 2 ? sorted[middle] : (sorted[middle - 1] + sorted[middle]) / 2;
};
const spread = (numbers, unit = 1) => ({ median: Math.round(median(numbers) / unit), max: Math.round(Math.max(...numbers) / unit) });

const first = listProcesses();
const root = mainPid(first);
const taken = [];
for (let index = 0; index < samples; index++) {
  if (index > 0) await sleep(intervalS * 1000);
  taken.push(measure(root));
}
if (taken.some((roles) => !roles.has("main"))) fail(`The app's main process ${root} went away while measuring; start the app and run again.`);

const names = [...new Set(taken.flatMap((roles) => [...roles.keys()]))];
const column = (name, field) => taken.map((roles) => roles.get(name)?.[field] ?? 0);
const total = (field) => taken.map((roles) => [...roles.values()].reduce((sum, tally) => sum + tally[field], 0));
console.log(JSON.stringify({
  at: new Date().toISOString(),
  app: { pid: root, command: first.find((row) => row.pid === root).command },
  samples, intervalS,
  total: { procs: spread(total("procs")), footprintMB: spread(total("footprintBytes"), MB), rssMB: spread(total("rssBytes"), MB) },
  roles: names
    .map((role) => ({ role, procs: spread(column(role, "procs")), footprintMB: spread(column(role, "footprintBytes"), MB), rssMB: spread(column(role, "rssBytes"), MB) }))
    .sort((a, b) => b.footprintMB.median - a.footprintMB.median),
}, null, 2));
