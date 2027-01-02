// A real app bundle: macOS TCC reads the executable's bundle Info.plist and kills a loose binary that lacks one.
import { execFileSync } from "node:child_process";
import { copyFileSync, cpSync, existsSync, mkdirSync, rmSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const electronDir = path.dirname(fileURLToPath(import.meta.url));
const projectDir = path.dirname(electronDir);
const resourcesDir = path.join(electronDir, "resources");

export const speechHelperBundle = path.join(resourcesDir, "OpenMausBot Speech.app");
export const speechHelperBinary = path.join(speechHelperBundle, "Contents", "MacOS", "speech-helper");
export const speechHelperEntitlements = path.join(projectDir, "build", "entitlements.mac.plist");
/** Inputs besides the Swift source and Info.plist that change what a built helper looks like. */
export const speechHelperBuildInputs = [fileURLToPath(import.meta.url), speechHelperEntitlements];

// Apple's tools by absolute path: a swiftly/swift.org `swiftc` first on PATH is too old for the Xcode SDK's modules.
const XCRUN = "/usr/bin/xcrun";
const CODESIGN = "/usr/bin/codesign";

// `TOOLCHAINS` makes even xcrun pick a swift.org toolchain, so it is dropped; DEVELOPER_DIR and xcode-select still apply.
function toolEnv() {
  const { TOOLCHAINS: _toolchains, ...env } = process.env;
  return env;
}

/**
 * TINYASR_DIR: a folder with tinyasr's libtinyasr.a, include/, LICENSE and models/ (silero_vad.onnx, and .tzf files named
 * by their languages, as in en-es-it-pt.tzf). The helper then recognizes with it instead of Apple's recognizer.
 * tinyasr is GPL-3.0: a helper built with it is for the Mac that built it, not for a release.
 */
function tinyasrIn(folder) {
  const library = path.join(folder, "libtinyasr.a");
  if (!existsSync(library)) throw new Error(`TINYASR_DIR has no libtinyasr.a: ${folder}`);
  return {
    swiftArgs: ["-D", "TINYASR", "-import-objc-header", path.join(folder, "include", "tinyasr.h"), library],
    models: path.join(folder, "models"),
    license: path.join(folder, "LICENSE"),
  };
}

export function buildSpeechHelper({ bundle = speechHelperBundle, entitlements = speechHelperEntitlements } = {}) {
  const contents = path.join(bundle, "Contents");
  const binary = path.join(contents, "MacOS", "speech-helper");
  const env = toolEnv();
  const tinyasr = process.env.TINYASR_DIR ? tinyasrIn(process.env.TINYASR_DIR) : null;
  mkdirSync(path.join(contents, "MacOS"), { recursive: true });
  copyFileSync(path.join(resourcesDir, "speech-helper-Info.plist"), path.join(contents, "Info.plist"));
  const bundled = path.join(contents, "Resources");
  rmSync(bundled, { recursive: true, force: true });
  if (tinyasr) {
    cpSync(tinyasr.models, bundled, { recursive: true });
    copyFileSync(tinyasr.license, path.join(bundled, "tinyasr-LICENSE"));
  }
  try {
    execFileSync(
      XCRUN,
      ["swiftc", "-O", "-target", "arm64-apple-macos12", path.join(resourcesDir, "speech-helper.swift"), ...(tinyasr?.swiftArgs ?? []), "-o", binary],
      { stdio: "inherit", timeout: 120_000, env },
    );
    // Ad-hoc signed for dev with the release's audio entitlement; electron-builder replaces it when signing.
    execFileSync(
      CODESIGN,
      ["--force", "--deep", "--sign", "-", "--options", "runtime", "--entitlements", entitlements, bundle],
      { stdio: "inherit", timeout: 30_000, env },
    );
  } catch (error) {
    rmSync(binary, { force: true });
    throw error;
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  buildSpeechHelper();
}
