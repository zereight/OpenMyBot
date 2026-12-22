#!/usr/bin/env node
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, renameSync, rmSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT = fileURLToPath(import.meta.url);
const ROOT = resolve(dirname(SCRIPT), "..");
const APP = "OpenMausBot.app";
const HELPERS = ["OpenMausBot Speech.app", "OpenMausBot Pointer.app"];
const STAGE = join("release", "local-stage");
const RUST_APP = "OpenMyBot Rust.app";
const RUST_DIR = "rust-shell";

const HELP = `Usage: node scripts/local-release.mjs <command> [options]

Builds the macOS app from this checkout and swaps it in for the one you run from release/.
The build never touches the running app: it packages into ${STAGE}/ and only 'install' replaces the app.
The app is signed with the code-signing identity electron-builder finds in your keychain, the same way
pnpm package:mac signs it, so macOS keeps the permissions granted to the app you replace.

Commands:
  build [--rust] [--no-pull] [--dry-run]
                                  Pull main (fast-forward only), install dependencies, and package the app
                                  for this Mac's architecture into ${STAGE}/.
  install [--rust] [--dry-run]    Replace release/<mac-arm64|mac>/${APP} with the staged build. The app must
                                  be quit first; the replaced app is kept next to it as ${APP}.previous.
                                  Run it from Terminal: bots inside the app stop when the app quits.

With --rust both commands are about release/${RUST_DIR}/${RUST_APP} instead, the app on the Rust shell (shell/rust,
which needs cargo). It is signed as the app it replaces is, or as the desktop app is when there is none.

Options:
  --help, -h                      Show this help message.
  --no-pull                       Package the checkout as it is, on any branch, without git pull or pnpm install.
  --dry-run                       Print what the command would do as JSON and change nothing.

Each command prints one JSON object on stdout; build output goes to stderr.
`;

class UsageError extends Error {}

export function appOutDir(arch) {
  return arch === "arm64" ? "mac-arm64" : "mac";
}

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

/** The identity `app` is signed with, as codesign names it; null for one unsigned or not there. */
function signer(app) {
  if (!existsSync(app)) return null;
  const { stderr } = spawnSync("/usr/bin/codesign", ["-dvv", app], { encoding: "utf8" });
  return /^Authority=(.+)$/m.exec(stderr)?.[1] ?? null;
}

export function rustSteps(identity) {
  return [
    ["cargo", ["build", "--release", "--manifest-path", "shell/rust/Cargo.toml"]],
    ["node", ["scripts/package-rust-shell.mjs", "--out", join(STAGE, RUST_DIR), ...(identity ? ["--identity", identity] : [])]],
  ];
}

function cmdBuild({ pull, dryRun, rust }) {
  if (pull) {
    const branch = git(["branch", "--show-current"]);
    if (branch !== "main") {
      throw new UsageError(`This checkout is on '${branch}', not main. Switch to main, or pass --no-pull to package '${branch}' as it is.`);
    }
    const dirty = git(["status", "--porcelain"]);
    if (dirty) {
      throw new UsageError(`The checkout has uncommitted changes, so git pull could fail halfway. Commit or stash them, or pass --no-pull to package them as they are.`);
    }
  }
  const desktopDir = appOutDir(process.arch);
  const staged = rust ? join(ROOT, STAGE, RUST_DIR, RUST_APP) : join(ROOT, STAGE, desktopDir, APP);
  const identity = rust ? signer(join(ROOT, "release", RUST_DIR, RUST_APP)) ?? signer(join(ROOT, "release", desktopDir, APP)) : null;
  const steps = [
    ...(pull
      ? [
          ["git", ["pull", "--ff-only", "origin", "main"]],
          ["pnpm", ["install", "--frozen-lockfile"]],
        ]
      : []),
    ["pnpm", ["package:prepare"]],
    ["pnpm", ["build:speech"]],
    ["pnpm", ["build:pointer"]],
    ["pnpm", ["build:cua"]],
    ["pnpm", ["build:gate"]],
    ...(rust ? rustSteps(identity) : [["pnpm", ["exec", "electron-builder", "--mac", "dir", `--${process.arch}`, "--publish", "never", `-c.directories.output=${STAGE}`]]]),
  ];
  if (dryRun) return { dryRun: true, staged, steps: steps.map(([command, args]) => `${command} ${args.join(" ")}`) };
  for (const [command, args] of steps) run(command, args);
  const missing = HELPERS.filter((helper) => !existsSync(join(staged, "Contents", "Resources", helper)));
  if (missing.length > 0) {
    throw new Error(
      `The packaged app has no ${missing.join(", ")}. The helper's build script and electron-builder.yml extraResources must name the same bundle.`,
    );
  }
  return { staged, commit: git(["rev-parse", "--short", "HEAD"]), next: `node scripts/local-release.mjs install${rust ? " --rust" : ""}` };
}

function cmdInstall({ dryRun, rust }) {
  if (rust) return installApp({ staged: join(ROOT, STAGE, RUST_DIR, RUST_APP), target: join(ROOT, "release", RUST_DIR, RUST_APP), dryRun });
  const dir = appOutDir(process.arch);
  return installApp({ staged: join(ROOT, STAGE, dir, APP), target: join(ROOT, "release", dir, APP), dryRun });
}

function main() {
  const argv = process.argv.slice(2);
  const command = argv.find((arg) => !arg.startsWith("-"));
  const unknown = argv.filter((arg) => arg.startsWith("-") && !["--help", "-h", "--no-pull", "--dry-run", "--rust"].includes(arg));
  if (argv.includes("--help") || argv.includes("-h") || !command) {
    console.log(HELP);
    process.exit(command || argv.length > 0 ? 0 : 1);
  }
  try {
    if (unknown.length > 0) throw new UsageError(`Unknown option '${unknown[0]}'. Valid options: --rust, --no-pull, --dry-run, --help.`);
    if (process.platform !== "darwin") throw new UsageError("local-release packages the macOS app only. Use pnpm package:win or pnpm package:linux on other systems.");
    const dryRun = argv.includes("--dry-run"), rust = argv.includes("--rust");
    if (rust && process.arch !== "arm64") throw new UsageError("The Rust shell runs on Apple silicon Macs only. Leave out --rust to build the desktop app.");
    let result;
    if (command === "build") result = cmdBuild({ pull: !argv.includes("--no-pull"), dryRun, rust });
    else if (command === "install") result = cmdInstall({ dryRun, rust });
    else throw new UsageError(`Unknown command '${command}'. Valid commands: build, install.`);
    console.log(JSON.stringify(result, null, 2));
  } catch (error) {
    console.error(JSON.stringify({ error: error.message }, null, 2));
    process.exit(error instanceof UsageError ? 2 : 1);
  }
}

if (process.argv[1] && resolve(process.argv[1]) === SCRIPT) main();
