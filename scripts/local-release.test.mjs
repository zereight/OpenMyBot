import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { appOutDir, installApp, rustSteps } from "./local-release.mjs";

const cleanups = [];

function fixture() {
  const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "omb-local-release-")));
  cleanups.push(() => fs.rmSync(root, { recursive: true, force: true }));
  const staged = path.join(root, "stage", "OpenMausBot.app");
  const target = path.join(root, "release", "OpenMausBot.app");
  return { staged, target };
}

function writeApp(app, marker) {
  fs.mkdirSync(path.join(app, "Contents", "MacOS"), { recursive: true });
  fs.writeFileSync(path.join(app, "Contents", "marker"), marker);
}

function marker(app) {
  return fs.readFileSync(path.join(app, "Contents", "marker"), "utf8");
}

afterEach(() => {
  for (const cleanup of cleanups.splice(0).reverse()) cleanup();
});

describe.skipIf(process.platform !== "darwin")("local-release install", () => {
  it("swaps the staged app in and keeps the replaced one as .previous", () => {
    const { staged, target } = fixture();
    writeApp(staged, "new");
    writeApp(target, "old");

    expect(installApp({ staged, target })).toEqual({ installed: target, previous: `${target}.previous` });

    expect(marker(target)).toBe("new");
    expect(marker(`${target}.previous`)).toBe("old");
    expect(fs.existsSync(staged)).toBe(false);
  });

  it("installs when no app is there yet", () => {
    const { staged, target } = fixture();
    writeApp(staged, "new");

    expect(installApp({ staged, target })).toEqual({ installed: target, previous: null });
    expect(marker(target)).toBe("new");
  });

  it("changes nothing on a dry run", () => {
    const { staged, target } = fixture();
    writeApp(staged, "new");
    writeApp(target, "old");

    expect(installApp({ staged, target, dryRun: true })).toMatchObject({ dryRun: true, staged, target });

    expect(marker(target)).toBe("old");
    expect(marker(staged)).toBe("new");
  });

  it("refuses without a staged build and says to build first", () => {
    const { staged, target } = fixture();
    writeApp(target, "old");

    expect(() => installApp({ staged, target })).toThrow(/local-release\.mjs build/);
    expect(marker(target)).toBe("old");
  });

  it("refuses while a process still runs from the app", async () => {
    const { staged, target } = fixture();
    writeApp(staged, "new");
    writeApp(target, "old");
    const binary = path.join(target, "Contents", "MacOS", "OpenMausBot");
    fs.copyFileSync("/bin/sleep", binary);
    const child = spawn(binary, ["60"], { stdio: "ignore" });
    cleanups.push(() => child.kill("SIGKILL"));
    await new Promise((resolve, reject) => child.once("spawn", resolve).once("error", reject));

    expect(() => installApp({ staged, target })).toThrow(/Quit .+ \(Cmd\+Q\)/);

    expect(marker(target)).toBe("old");
    expect(marker(staged)).toBe("new");
  });
});

describe("local-release output folder", () => {
  it("matches electron-builder's per-architecture folder names", () => {
    expect(appOutDir("arm64")).toBe("mac-arm64");
    expect(appOutDir("x64")).toBe("mac");
  });
});

describe("local-release --rust", () => {
  it("packages the Rust shell's app beside the installed one, signed as asked", () => {
    const [, [, unsigned]] = rustSteps(null), [, [, signed]] = rustSteps("Apple Development: Someone (ABC)");
    expect(unsigned).toEqual(["scripts/package-rust-shell.mjs", "--out", path.join("release", "local-stage", "rust-shell")]);
    expect(signed).toEqual([...unsigned, "--identity", "Apple Development: Someone (ABC)"]);
  });
});
