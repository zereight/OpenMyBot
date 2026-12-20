import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { buildPointerHelper, pointerHelperStale, toolEnv } from "./build-pointer-helper.mjs";

const canBuild = process.platform === "darwin" && spawnSync("/usr/bin/xcrun", ["--find", "swift"]).status === 0;
const skip = !canBuild && "needs macOS with Xcode's swift";

function withEnv(overrides, run) {
  const saved = new Map();
  for (const [key, value] of Object.entries(overrides)) {
    saved.set(key, process.env[key]);
    if (value === undefined) delete process.env[key];
    else process.env[key] = value;
  }
  try {
    return run();
  } finally {
    for (const [key, value] of saved.entries()) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  }
}

test("toolEnv strips Swift toolchain overrides while keeping DEVELOPER_DIR", () => {
  const env = toolEnv({
    PATH: "/usr/bin",
    DEVELOPER_DIR: "/Applications/Xcode.app/Contents/Developer",
    TOOLCHAINS: "org.swift.563",
    SWIFT_EXEC: "/tmp/fake-swiftc",
    SWIFT_EXEC_MANIFEST: "/tmp/fake-swiftc",
    HOME: "/Users/example",
  });
  assert.equal("TOOLCHAINS" in env, false);
  assert.equal("SWIFT_EXEC" in env, false);
  assert.equal("SWIFT_EXEC_MANIFEST" in env, false);
  assert.equal(env.DEVELOPER_DIR, "/Applications/Xcode.app/Contents/Developer");
  assert.equal(env.PATH, "/usr/bin");
  assert.equal(env.HOME, "/Users/example");
});

test("pointerHelperStale detects missing, outdated, and up-to-date bundles", () => {
  const dir = mkdtempSync(join(tmpdir(), "pointer-helper-stale-"));
  const bundle = join(dir, "OpenMausBot Pointer.app");
  const binary = join(bundle, "Contents", "MacOS", "pointer-helper");
  try {
    assert.equal(pointerHelperStale(bundle), true);
    mkdirSync(join(bundle, "Contents", "MacOS"), { recursive: true });
    writeFileSync(binary, "");
    utimesSync(binary, 1000, 1000);
    assert.equal(pointerHelperStale(bundle), true);
    const future = Date.now() / 1000 + 60;
    utimesSync(binary, future, future);
    assert.equal(pointerHelperStale(bundle), false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("buildPointerHelper uses Xcode's toolchain even when PATH shims and SWIFT_EXEC fail", { skip }, () => {
  const dir = mkdtempSync(join(tmpdir(), "build-pointer-helper-"));
  const bin = join(dir, "bin");
  const scratchPath = join(dir, "scratch");
  const bundle = join(dir, "OpenMausBot Pointer.app");
  const marker = join(dir, "fake-tool-ran");
  mkdirSync(bin);
  for (const name of ["swift", "swiftc", "lipo", "codesign"]) {
    const fake = join(bin, name);
    writeFileSync(fake, `#!/bin/sh\ntouch "${marker}"\necho "fake ${name}" >&2\nexit 1\n`);
    chmodSync(fake, 0o755);
  }
  const fakeSwiftc = join(bin, "swiftc");
  try {
    withEnv(
      {
        PATH: `${bin}:${process.env.PATH ?? ""}`,
        TOOLCHAINS: "org.swift.nonexistent",
        SWIFT_EXEC: fakeSwiftc,
        SWIFT_EXEC_MANIFEST: fakeSwiftc,
      },
      () => {
        buildPointerHelper({ development: true, bundle, scratchPath });
      },
    );
    const binary = join(bundle, "Contents", "MacOS", "pointer-helper");
    assert.equal(existsSync(binary), true);
    assert.equal(existsSync(join(bundle, "Contents", "Info.plist")), true);
    execFileSync("/usr/bin/codesign", ["--verify", "--strict", bundle]);
    assert.equal(existsSync(marker), false, "PATH shims and SWIFT_EXEC must not be invoked");
    assert.equal(pointerHelperStale(bundle), false);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
