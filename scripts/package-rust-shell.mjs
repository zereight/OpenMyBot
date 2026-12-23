#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { chmodSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { parse } from "yaml";
import { talkPanelHtml } from "../electron/talk-panel.mjs";

const HELP = `Usage: node scripts/package-rust-shell.mjs [--identity <name>] [--out <folder>] [--rust-server] [--dry-run]

Assembles "OpenMyBot Rust.app" in release/rust-shell: the Rust shell as the app's program, with the resources
electron-builder.yml ships and the Node that runs this script, which the app runs its server with. It packages
what is built and builds nothing. Apple silicon Macs only.

  --identity <name>  Code-signing identity, as 'security find-identity -v -p codesigning' names it. With the same
                     one every time macOS keeps what you allowed the app. Default: ad-hoc signing, as "OpenMyBot
                     Rust Test" with an identifier of its own, so it cannot undo what you allowed the signed app.
  --out <folder>     Where to put the app instead, within the checkout: an app that is there is replaced.
  --rust-server      An app for Pi alone: the Rust server (server/rust) in place of the Node one, without Node, the
                     phone sidecar, computer or data tools. The bots' browser runs on the
                     Node that Pi needs. It checks for no updates.
  --dry-run          Print what would be copied and change nothing.
  --help, -h         Show this help.

Prints one JSON object.`;

const { values } = parseArgs({ options: {
  identity: { type: "string", default: "-" }, out: { type: "string", default: join("release", "rust-shell") }, "rust-server": { type: "boolean", default: false }, "dry-run": { type: "boolean", default: false },
  help: { type: "boolean", short: "h", default: false },
} });
if (values.help) {
  console.log(HELP);
  process.exit(0);
}
const fail = (error) => {
  console.error(JSON.stringify({ error }, null, 2));
  process.exit(1);
};
if (process.platform !== "darwin" || process.arch !== "arm64") fail("The Rust shell runs on Apple silicon Macs only.");

const repo = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const builder = parse(readFileSync(join(repo, "electron-builder.yml"), "utf8"));
const { version } = JSON.parse(readFileSync(join(repo, "package.json"), "utf8"));
const app = join(repo, values.out, "OpenMyBot Rust.app");
const contents = join(app, "Contents");
const resources = join(contents, "Resources");
const shell = join(repo, "shell/rust/target/release/omb-shell");
const piOnly = values["rust-server"];
const PI_ONLY_RESOURCES = /^(licenses\/|ui$|OpenMausBot (Speech|Pointer)\.app$)/;
const extra = [...builder.extraResources, ...builder.mac.extraResources].filter(({ to }) => !piOnly || PI_ONLY_RESOURCES.test(to));
const copies = [
  { from: shell, to: join(contents, "MacOS", "omb-shell") },
  ...(piOnly ? [
    { from: join(repo, "server/rust/target/release/omb-server"), to: join(resources, "omb-server") },
    { from: join(repo, "dist-server/drivers/pi-mcp-extension.ts"), to: join(resources, "pi-extension.ts") },
    { from: join(repo, "dist-server/browser-desk.js"), to: join(resources, "browser-desk.mjs") },
    { from: join(repo, "gate/rust/target/release/omb-gate"), to: join(resources, "omb-gate") },
  ] : [
    { from: process.execPath, to: join(resources, "node") },
    { from: join(dirname(process.execPath), "..", "LICENSE"), to: join(resources, "licenses", "node-LICENSE.txt") },
  ]),
  { from: join(repo, "build", "icon.icns"), to: join(resources, "icon.icns") },
  ...["android-device.mjs", "android-transport.mjs", "app-install", "app-link.mjs", "companion-account-documents.mjs", "companion-account-messages.mjs", "companion-account-service.mjs", "companion-endpoint-need.mjs", "companion-origin-gateway.mjs", "control-plane-client.mjs", "diagnostics.mjs", "local-origin.cjs", "managed-companion-guardian.mjs", "managed-companion-tunnel.mjs", "skill-folder-import.mjs", "skill-folder-plan.mjs"].map((tool) => ({
    from: join(repo, "electron", tool),
    to: join(resources, "shell-tools", tool),
  })),
  ...extra.map(({ from, to }) => ({
    from: join(repo, from.replaceAll("${arch}", process.arch)),
    to: join(resources, to),
  })),
];
const missing = copies.filter(({ from }) => !existsSync(from)).map(({ from }) => from);
if (missing.length) {
  fail(`Not built yet: ${missing.join(", ")}. Run 'pnpm package:prepare && pnpm build:speech && pnpm build:pointer && pnpm build:cua && pnpm build:gate && cargo build --release --manifest-path shell/rust/Cargo.toml${piOnly ? " && cargo build --release --manifest-path server/rust/Cargo.toml" : ""}'.`);
}
if (values["dry-run"]) {
  console.log(JSON.stringify({ dryRun: true, app, copies }, null, 2));
  process.exit(0);
}

const text = (value) => String(value).replaceAll("&", "&amp;").replaceAll("<", "&lt;");
const plistDict = (entries) => `<dict>${Object.entries(entries).map(([key, value]) => `<key>${key}</key>${plistValue(value)}`).join("")}</dict>`;
const plistValue = (value) => {
  if (Array.isArray(value)) return `<array>${value.map(plistValue).join("")}</array>`;
  if (typeof value === "boolean") return `<${value}/>`;
  return typeof value === "object" ? plistDict(value) : `<string>${text(value)}</string>`;
};
const identified = values.identity === "-"
  ? { name: "OpenMyBot Rust Test", id: "com.openmausbot.rust-shell.test" }
  : { name: "OpenMyBot Rust", id: "com.openmausbot.rust-shell" };
const info = {
  CFBundleName: identified.name,
  CFBundleDisplayName: identified.name,
  CFBundleIdentifier: identified.id,
  CFBundleExecutable: "omb-shell",
  CFBundleIconFile: "icon.icns",
  CFBundlePackageType: "APPL",
  CFBundleShortVersionString: version,
  CFBundleVersion: version,
  LSMinimumSystemVersion: "14.0",
  NSHighResolutionCapable: true,
  NSAppSleepDisabled: true,
  CFBundleURLTypes: builder.protocols.map(({ name, schemes }) => ({ CFBundleURLName: name, CFBundleURLSchemes: schemes })),
  ...builder.mac.extendInfo,
};

rmSync(app, { recursive: true, force: true });
for (const { from, to } of copies) {
  mkdirSync(dirname(to), { recursive: true });
  cpSync(from, to, { recursive: true, verbatimSymlinks: true });
}
chmodSync(join(contents, "MacOS", "omb-shell"), 0o755);
const icon = join(resources, "shell-tools", "talk-icon.png");
execFileSync("sips", ["-Z", "56", join(repo, "electron", "resources", "app-icon.png"), "--out", icon], { stdio: "ignore" });
writeFileSync(join(resources, "shell-tools", "talk-panel.html"), talkPanelHtml(readFileSync(icon, "base64")));
rmSync(icon);
const locales = join(repo, "src", "locales");
const nativeWords = (name) => Object.fromEntries(Object.entries(JSON.parse(readFileSync(join(locales, name), "utf8"))).filter(([key]) => /^native\.(talk|point)\./.test(key)));
const english = nativeWords("en.json");
writeFileSync(join(resources, "shell-tools", "texts.json"), JSON.stringify(Object.fromEntries(readdirSync(locales)
  .filter((name) => name.endsWith(".json") && name !== "source-hashes.json")
  .map((name) => [name.slice(0, -5), { ...english, ...nativeWords(name) }]))));
if (!piOnly) {
  const commit = execFileSync("git", ["rev-parse", "HEAD"], { cwd: repo, encoding: "utf8" }).trim();
  writeFileSync(join(resources, "build.json"), JSON.stringify({ checkout: repo, commit }));
}
writeFileSync(join(contents, "Info.plist"), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">${plistDict(info)}</plist>
`);
const helpers = ["OpenMausBot Speech.app", "OpenMausBot Pointer.app"].map((name) => join(resources, name));
for (const signed of [...helpers, ...(piOnly ? [join(resources, "omb-server"), join(resources, "omb-gate")] : []), app]) execFileSync("codesign", ["--force", "--sign", values.identity, signed], { stdio: ["ignore", 2, 2] });
execFileSync("codesign", ["--verify", "--deep", "--strict", app], { stdio: ["ignore", 2, 2] });
console.log(JSON.stringify({ app, identity: values.identity, version }, null, 2));
