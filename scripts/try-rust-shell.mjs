#!/usr/bin/env node
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync } from "node:fs";
import { createServer } from "node:net";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { describeDataDirLease } from "../electron/data-dir-lease.mjs";

const HELP = `Opens your own data in the Rust shell (shell/rust) instead of the desktop app, from this checkout's builds.

  node scripts/try-rust-shell.mjs [--port N] [--dry-run]

  --port     the server's port (default 8799, the app's own).
  --dry-run  check and print what would run as one JSON object; copy and start nothing.

The data folder is OMB_DATA_DIR, or ~/.openmausbot. Quit the desktop app first: the script refuses while a
program has the data folder open or the port is taken. Before starting it copies the folder's top-level .json
files (bots, routines, settings) to backups/try-rust-shell-<time> inside it. To go back, close the shell's
window and open the desktop app again; nothing else needs undoing.`;

const { values } = parseArgs({ options: {
  port: { type: "string", default: "8799" }, "dry-run": { type: "boolean", default: false },
  help: { type: "boolean", short: "h", default: false },
} });
if (values.help) {
  console.log(HELP);
  process.exit(0);
}
const fail = (message) => {
  console.error(`try-rust-shell: ${message}`);
  process.exit(1);
};
if (process.platform !== "darwin" || process.arch !== "arm64") fail("the Rust shell runs on Apple silicon Macs only.");
const port = Number(values.port);
if (!Number.isInteger(port) || port < 1 || port > 65535) fail(`--port must be a port number, got "${values.port}".`);

const repo = dirname(dirname(fileURLToPath(import.meta.url)));
const dataDir = process.env.OMB_DATA_DIR || join(homedir(), ".openmausbot");
if (!existsSync(dataDir)) fail(`${dataDir} does not exist. Set OMB_DATA_DIR to your data folder.`);

const builds = [
  [join(repo, "shell/rust/target/release/omb-shell"), "cargo build --release --manifest-path shell/rust/Cargo.toml"],
  [join(repo, "dist-server/index.js"), "pnpm build:server"],
  [join(repo, "dist/index.html"), "pnpm build"],
];
const [shell, server] = builds.map(([file]) => file);
const missing = builds.filter(([file]) => !existsSync(file));
if (missing.length) fail(`not built yet. From ${repo} run:\n${missing.map(([, command]) => `  ${command}`).join("\n")}`);

const lease = describeDataDirLease(dataDir);
if (lease.state === "alive") fail(`${dataDir} is open in another OpenMyBot (pid ${lease.pid}). Quit the desktop app (Cmd+Q), then run this again.`);
if (lease.state === "other-machine") fail(`${dataDir} is open on another computer (${lease.host}). Close OpenMyBot there first.`);
if (lease.state === "invalid") fail(`${lease.path} cannot be read. Open the desktop app once so it repairs the file, quit it, then run this again.`);

const portFree = await new Promise((resolve) => {
  const probe = createServer();
  probe.once("error", () => resolve(false));
  probe.listen(port, "127.0.0.1", () => probe.close(() => resolve(true)));
});
if (!portFree) fail(`port ${port} is taken. Quit the program that listens on it, or pass --port.`);

const stamp = new Date().toISOString().replace(/[:.]/g, "-");
const backup = join(dataDir, "backups", `try-rust-shell-${stamp}`);
const state = readdirSync(dataDir, { withFileTypes: true }).filter((entry) => entry.isFile() && entry.name.endsWith(".json")).map((entry) => entry.name);
const env = { OMB_DATA_DIR: dataDir, OMB_SKILLS_DIR: join(repo, "skills"), OMB_APP_VERSION: JSON.parse(readFileSync(join(repo, "package.json"), "utf8")).version };
const args = ["--server", server, "--ui", join(repo, "dist"), "--port", String(port)];

if (values["dry-run"]) {
  console.log(JSON.stringify({ dataDir, backup, files: state, env, command: [shell, ...args] }, null, 2));
  process.exit(0);
}
mkdirSync(backup, { recursive: true });
if (state.length) execFileSync("cp", ["-c", ...state.map((name) => join(dataDir, name)), backup]);
console.error(`try-rust-shell: ${state.length} file(s) copied to ${backup}`);
const run = spawn(shell, args, { cwd: repo, env: { ...process.env, ...env }, stdio: "inherit" });
for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) process.on(signal, () => run.kill("SIGTERM"));
run.on("exit", (code) => {
  console.error("try-rust-shell: the shell has closed. Open the desktop app again to go back.");
  process.exit(code ?? 1);
});
