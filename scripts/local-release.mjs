#!/usr/bin/env node
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, renameSync, rmSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT = fileURLToPath(import.meta.url);
const ROOT = resolve(dirname(SCRIPT), "..");
const APP = "OpenMyBot Rust.app";
const STAGE = join("release", "local-stage", "rust-shell");
const TARGET = join(ROOT, "release", "rust-shell", APP);

const HELP = `Usage: node scripts/local-release.mjs <command> [options]

Builds the app from this checkout and swaps it in for the one in release/rust-shell/. The app's own
"Check for updates" runs these commands. The build never touches the running app: it packages into
${STAGE}/ and only 'install' replaces the app. It is signed as the app it replaces is.

Commands:
  build [--no-pull] [--dry-run]   Pull main (fast-forward only), install dependencies, and package the app
                                  into ${STAGE}/.
  install [--dry-run]             Replace the app with the staged build. The app must be quit first; the
                                  replaced app is kept next to it as ${APP}.previous.
                                  Run it from Terminal: bots inside the app stop when the app quits.

Options:
  --help, -h                      Show this help message.
  --no-pull                       Package the checkout as it is, on any branch, without git pull or pnpm install.
  --dry-run                       Print what the command would do as JSON and change nothing.
  --rust                          Does nothing; apps already built pass it.

Each command prints one JSON object on stdout; build output goes to stderr.
`;

class UsageError extends Error {}

export function processesRunningFrom(appPath) {
  const prefix = `${appPath}/`;
  return execFileSync("/bin/ps", ["-axo", "pid=,args="], { encoding: "utf8", maxBuffer: 64 * 1024 * 1024 })
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.includes(prefix))
    .map((line) => Number(line.split(/\s+/, 1)[0]));
}

export function installApp({ staged, target, dryRun = false }) {
  if (!existsSync(staged)) {
    throw new UsageError(`No staged build at ${staged}. Run 'node scripts/local-release.mjs build' first.`);
  }
  const running = processesRunningFrom(target);
  if (running.length > 0) {
    throw new UsageError(
      `${running.length} process(es) still run from ${target}. Quit ${basename(target, ".app")} (Cmd+Q), then run install again from Terminal.`,
    );
  }
  const previous = `${target}.previous`;
  const replaces = existsSync(target);
  if (dryRun) return { dryRun: true, staged, target, previous: replaces ? previous : null };
  mkdirSync(dirname(target), { recursive: true });
  if (replaces) {
    rmSync(previous, { recursive: true, force: true });
    renameSync(target, previous);
  }
  try {
    renameSync(staged, target);
  } catch (error) {
    if (replaces) renameSync(previous, target);
    throw error;
  }
  return { installed: target, previous: replaces ? previous : null };
}

function git(args) {
  return execFileSync("git", args, { cwd: ROOT, encoding: "utf8" }).trim();
}

function run(command, args) {
  const result = spawnSync(command, args, { cwd: ROOT, stdio: ["ignore", 2, 2] });
  if (result.status !== 0) {
    throw new Error(`'${command} ${args.join(" ")}' failed with exit code ${result.status ?? result.signal}.`);
  }
}

function signer(app) {
  if (!existsSync(app)) return null;
  const { stderr } = spawnSync("/usr/bin/codesign", ["-dvv", app], { encoding: "utf8" });
  return /^Authority=(.+)$/m.exec(stderr)?.[1] ?? null;
}

function cmdBuild({ pull, dryRun }) {
  if (pull) {
    const branch = git(["branch", "--show-current"]);
    if (branch !== "main") {
      throw new UsageError(`This checkout is on '${branch}', not main. Switch to main, or pass --no-pull to package '${branch}' as it is.`);
    }
    if (git(["status", "--porcelain"])) {
      throw new UsageError("The checkout has uncommitted changes, so git pull could fail halfway. Commit or stash them, or pass --no-pull to package them as they are.");
    }
  }
  const identity = signer(TARGET);
  const steps = [
    ...(pull
      ? [
          ["git", ["pull", "--ff-only", "origin", "main"]],
          ["pnpm", ["install", "--frozen-lockfile"]],
        ]
      : []),
    ["pnpm", ["run", "package", "--out", STAGE, ...(identity ? ["--identity", identity] : [])]],
  ];
  const staged = join(ROOT, STAGE, APP);
  if (dryRun) return { dryRun: true, staged, steps: steps.map(([command, args]) => `${command} ${args.join(" ")}`) };
  for (const [command, args] of steps) run(command, args);
  return { staged, commit: git(["rev-parse", "--short", "HEAD"]), next: "node scripts/local-release.mjs install" };
}

function main() {
  const argv = process.argv.slice(2);
  const command = argv.find((arg) => !arg.startsWith("-"));
  const unknown = argv.find((arg) => arg.startsWith("-") && !["--help", "-h", "--no-pull", "--dry-run", "--rust"].includes(arg));
  if (argv.includes("--help") || argv.includes("-h") || !command) {
    console.log(HELP);
    process.exit(command || argv.length > 0 ? 0 : 1);
  }
  try {
    if (unknown) throw new UsageError(`Unknown option '${unknown}'. Valid options: --no-pull, --dry-run, --help.`);
    if (process.platform !== "darwin" || process.arch !== "arm64") throw new UsageError("The app runs on Apple silicon Macs only.");
    const dryRun = argv.includes("--dry-run");
    let result;
    if (command === "build") result = cmdBuild({ pull: !argv.includes("--no-pull"), dryRun });
    else if (command === "install") result = installApp({ staged: join(ROOT, STAGE, APP), target: TARGET, dryRun });
    else throw new UsageError(`Unknown command '${command}'. Valid commands: build, install.`);
    console.log(JSON.stringify(result, null, 2));
  } catch (error) {
    console.error(JSON.stringify({ error: error.message }, null, 2));
    process.exit(error instanceof UsageError ? 2 : 1);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === SCRIPT) main();
