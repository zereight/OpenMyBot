import { spawn } from "node:child_process";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { removeTempDir } from "../testing/cleanup.ts";

const HELPER = join(dirname(fileURLToPath(import.meta.url)), "omb-freehand-guard.ts");

function run(args: string[], stdin: string): Promise<{ code: number | null; stdout: string; stderr: string }> {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [HELPER, ...args], { stdio: ["pipe", "pipe", "pipe"] });
    let stdout = "";
    let stderr = "";
    child.stdout.setEncoding("utf8");
    child.stderr.setEncoding("utf8");
    child.stdout.on("data", (chunk) => (stdout += chunk));
    child.stderr.on("data", (chunk) => (stderr += chunk));
    child.stdin.on("error", () => {});
    child.on("close", (code) => resolve({ code, stdout, stderr }));
    child.stdin.end(stdin);
  });
}

const preBash = (command: string) => `${JSON.stringify({ event: "pre_bash", session: "s-1", cwd: "/work", command })}\n`;

describe("omb-freehand-guard hook", () => {
  let scratch: string;
  let rules: string;

  beforeEach(() => {
    scratch = mkdtempSync(join(tmpdir(), "omb-freehand-guard-"));
    rules = join(scratch, "policy.json");
    writeFileSync(rules, JSON.stringify({
      rules: [{ id: "no-push", tools: ["native:shell"], match: { patterns: ["git push"] }, message: "Use the review gate." }],
      protectedPaths: [join(scratch, "home")],
    }));
  });

  afterEach(() => removeTempDir(scratch));

  it("refuses a blocked command with exit 1 and the rule's message on stderr, where Freehand reads its refusal", async () => {
    expect(await run(["--rules", rules], preBash("git push origin main"))).toEqual({
      code: 1, stdout: "", stderr: "Blocked by bot guardrail (no-push): Use the review gate.",
    });
  });

  it("lets a command the rules do not match run", async () => {
    expect(await run(["--rules", rules], preBash("git status"))).toEqual({ code: 0, stdout: "", stderr: "" });
  });

  it("refuses a command that reaches into the conversation's Freehand home", async () => {
    const { code, stderr } = await run(["--rules", rules], preBash(`cat ${join(scratch, "home", "config.json")}`));
    expect(code).toBe(1);
    expect(stderr).toMatch(/^Blocked by bot guardrail \(guardrail-self-protection\)/);
  });

  it.each([
    ["no --rules", [], preBash("git status")],
    ["a missing policy file", ["--rules", "MISSING"], preBash("git status")],
    ["unparseable input", ["--rules", "RULES"], "{nope"],
    ["another event", ["--rules", "RULES"], `${JSON.stringify({ event: "post_bash", command: "git status" })}\n`],
    ["an oversized payload", ["--rules", "RULES"], preBash(`git status #${"x".repeat(2 * 1024 * 1024)}`)],
  ])("refuses every command on %s instead of letting it through", async (_, args, stdin) => {
    const { code, stderr } = await run(args.map((arg) => (arg === "RULES" ? rules : arg === "MISSING" ? join(scratch, "missing.json") : arg)), stdin);
    expect(code).toBe(1);
    expect(stderr).toMatch(/^Blocked by bot guardrail \(policy-/);
  });
});
