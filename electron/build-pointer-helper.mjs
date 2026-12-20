// The Pointer helper (native/pointer) as an app bundle, so macOS reads its Info.plist; Electron starts its binary
// directly, which keeps it under this app's own Accessibility and Screen Recording grants.
import { execFile, execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, readdirSync, rmSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const buildScriptPath = fileURLToPath(import.meta.url);
const electronDir = path.dirname(buildScriptPath);
const projectDir = path.dirname(electronDir);
const packageDir = path.join(projectDir, "native", "pointer");

const XCRUN = "/usr/bin/xcrun";
const LIPO = "/usr/bin/lipo";
const CODESIGN = "/usr/bin/codesign";

export const pointerHelperBundle = path.join(electronDir, "resources", "OpenMausBot Pointer.app");
export const pointerHelperBinary = path.join(pointerHelperBundle, "Contents", "MacOS", "pointer-helper");

export function toolEnv(sourceEnv = process.env) {
  const { TOOLCHAINS: _toolchains, SWIFT_EXEC: _swiftExec, SWIFT_EXEC_MANIFEST: _swiftExecManifest, ...env } = sourceEnv;
  return env;
}

function newestSource(dir = packageDir) {
  let newest = 0;
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (entry.name.startsWith(".") || entry.name === "Tests") continue;
    const full = path.join(dir, entry.name);
    newest = Math.max(newest, entry.isDirectory() ? newestSource(full) : statSync(full).mtimeMs);
  }
  return newest;
}

export function pointerHelperStale(bundle = pointerHelperBundle) {
  const binary = path.join(bundle, "Contents", "MacOS", "pointer-helper");
  const newest = Math.max(newestSource(), statSync(buildScriptPath).mtimeMs);
  return !existsSync(binary) || statSync(binary).mtimeMs < newest;
}

export function buildPointerHelper({ development = false, bundle = pointerHelperBundle, scratchPath } = {}) {
  const binary = path.join(bundle, "Contents", "MacOS", "pointer-helper");
  const arches = development ? [] : ["--arch", "arm64", "--arch", "x86_64"];
  const scratchArgs = scratchPath ? ["--scratch-path", scratchPath] : [];
  const args = ["build", "--package-path", packageDir, ...scratchArgs, "-c", development ? "debug" : "release", ...arches, "--product", "pointer-helper"];
  const env = toolEnv();
  execFileSync(XCRUN, ["swift", ...args], { stdio: "inherit", timeout: 900_000, env });
  const built = execFileSync(XCRUN, ["swift", ...args, "--show-bin-path"], { timeout: 120_000, env }).toString().trim();
  rmSync(bundle, { recursive: true, force: true });
  mkdirSync(path.dirname(binary), { recursive: true });
  try {
    copyFileSync(path.join(packageDir, "Info.plist"), path.join(bundle, "Contents", "Info.plist"));
    copyFileSync(path.join(built, "pointer-helper"), binary);
    if (!development) {
      const archs = execFileSync(LIPO, ["-archs", binary], { timeout: 60_000, env }).toString();
      if (!archs.includes("arm64") || !archs.includes("x86_64")) throw new Error(`pointer helper is not universal: ${archs.trim()}`);
    }
    execFileSync(CODESIGN, ["--force", "--sign", "-", "--options", "runtime", bundle], { stdio: "inherit", timeout: 30_000, env });
  } catch (error) {
    rmSync(binary, { force: true });
    throw error;
  }
}

export function developmentPointerHelper() {
  if (!pointerHelperStale()) return Promise.resolve(pointerHelperBinary);
  return new Promise((resolve, reject) => {
    execFile(process.execPath, [buildScriptPath, "--development"], { env: { ...process.env, ELECTRON_RUN_AS_NODE: "1" }, timeout: 900_000 }, error => {
      if (error) reject(error);
      else resolve(pointerHelperBinary);
    });
  });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  buildPointerHelper({ development: process.argv.includes("--development") });
}
