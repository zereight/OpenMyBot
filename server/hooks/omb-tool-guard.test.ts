import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { removeTempDir } from "../testing/cleanup.ts";

const HELPER = join(dirname(fileURLToPath(import.meta.url)), "omb-tool-guard.ts");

function run(args: string[], stdin: string): Promise<{ code: number | null; stdout: string }> {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [HELPER, ...args], { stdio: ["pipe", "pipe", "ignore"] });
    let stdout = "";
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => (stdout += chunk));
    child.stdin.on("error", () => {});
    child.on("close", (code) => resolve({ code, stdout }));
    child.stdin.end(stdin);
  });
}

const call = (tool_name: string, tool_input: unknown) => JSON.stringify({ hook_event_name: "PreToolUse", tool_name, tool_input });
const denial = (stdout: string) => JSON.parse(stdout).hookSpecificOutput as { permissionDecision: string; permissionDecisionReason: string };

describe("omb-tool-guard hook", () => {
  let scratch: string;
  let rules: string;

  beforeEach(() => {
    scratch = mkdtempSync(join(tmpdir(), "omb-tool-guard-"));
    rules = join(scratch, "policy.json");
    writeFileSync(rules, JSON.stringify({
      rules: [{ id: "delegate-pr", tools: ["native:shell", "native:web", "mcp:browser:*"], match: { patterns: ["bitbucket.org"] }, message: "Hand PR work to @PRCreator." }],
      protectedPaths: [join(scratch, "guardrails")],
    }));
  });

  afterEach(() => removeTempDir(scratch));

  it.each([
    ["a shell command (Claude and Codex both name it Bash)", call("Bash", { command: "curl https://bitbucket.org/acme/app/pull-requests/7" })],
    ["Claude's WebFetch", call("WebFetch", { url: "https://bitbucket.org/acme", prompt: "summarize" })],
    ["a browser MCP tool", call("mcp__browser__agent_browser_open", { url: "https://bitbucket.org/acme" })],
  ])("denies %s with the rule's message", async (_, stdin) => {
    const { code, stdout } = await run(["--rules", rules], stdin);
    expect(code).toBe(0);
    expect(denial(stdout)).toEqual({ hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: "Blocked by bot guardrail (delegate-pr): Hand PR work to @PRCreator." });
  });

  it.each([
    ["a command the rule does not match", call("Bash", { command: "git status" })],
    ["a tool the rule does not select", call("Read", { file_path: "/tmp/bitbucket.org.txt" })],
    ["another event", JSON.stringify({ hook_event_name: "Stop", tool_name: "Bash", tool_input: { command: "curl bitbucket.org" } })],
  ])("prints nothing for %s", async (_, stdin) => {
    expect(await run(["--rules", rules], stdin)).toEqual({ code: 0, stdout: "" });
  });

  it("denies a shell or patch that writes into the policy folder, whatever the bot's own rules say", async () => {
    for (const stdin of [call("Bash", { command: `echo '[]' > ${join(scratch, "guardrails", "x.json")}` }),
      call("apply_patch", { command: `*** Begin Patch\n*** Add File: ${join(scratch, "guardrails", "x.json")}\n+[]\n*** End Patch` })]) {
      expect(denial((await run(["--rules", rules], stdin)).stdout).permissionDecisionReason).toMatch(/^Blocked by bot guardrail \(guardrail-self-protection\)/);
    }
  });

  it.each([
    ["no --rules", [], call("Bash", { command: "git status" })],
    ["a missing policy file", ["--rules", "missing.json"], call("Bash", { command: "git status" })],
    ["unparseable input", ["--rules", "RULES"], "{nope"],
    ["an oversized payload", ["--rules", "RULES"], call("Bash", { command: `git status #${"x".repeat(2 * 1024 * 1024)}` })],
  ])("denies every call on %s instead of letting it through", async (_, args, stdin) => {
    const { code, stdout } = await run(args.map((arg) => (arg === "RULES" ? rules : arg === "missing.json" ? join(scratch, arg) : arg)), stdin);
    expect(code).toBe(0);
    expect(denial(stdout).permissionDecision).toBe("deny");
  });

  describe("log-mode rules", () => {
    const watchPush = { id: "watch-push", mode: "log", tools: ["native:shell", "mcp:browser:*"], match: { kind: "regex", patterns: ["\\bgit\\s+push\\b", "bitbucket\\.org"] }, message: "Use the review gate." };
    const gate = { id: "gate", tools: ["native:shell"], match: { patterns: ["git push"] }, message: "No pushing." };
    let logDir: string;
    const logFile = () => join(logDir, `${new Date().toISOString().slice(0, 7)}.ndjson`);
    const rows = () => (existsSync(logFile()) ? readFileSync(logFile(), "utf8").trim().split("\n").map((line) => JSON.parse(line)) : []);
    const useRules = (list: unknown[], log: unknown = { botId: "fixture", dir: logDir }) => writeFileSync(rules, JSON.stringify({ rules: list, protectedPaths: [], log }));

    beforeEach(() => {
      logDir = join(scratch, "guardrail-log");
    });

    it("lets the call through, prints nothing, and writes one row naming bot, rule, tool and the text around the match", async () => {
      useRules([watchPush]);
      expect(await run(["--rules", rules], call("Bash", { command: "git log --grep push && git push origin main" }))).toEqual({ code: 0, stdout: "" });
      expect(rows()).toMatchObject([{ botId: "fixture", ruleId: "watch-push", tool: "native:Bash", blockedBy: null, excerpt: "git log --grep push && git push origin main" }]);
    });

    it("masks a secret the excerpt window would cut in half", async () => {
      const secret = `sk-${"a1b2c3d4".repeat(5)}`;
      useRules([watchPush]);
      await run(["--rules", rules], call("Bash", { command: `export OPENAI_API_KEY=${secret} ${"y".repeat(60)} git push` }));
      expect(rows()).toHaveLength(1);
      expect(rows()[0].excerpt).toContain("git push");
      expect(rows()[0].excerpt).not.toContain("a1b2c3d4");
    });

    it("still denies when an enforced rule matches too, and records which rule blocked", async () => {
      useRules([watchPush, gate]);
      expect(denial((await run(["--rules", rules], call("Bash", { command: "git push" }))).stdout).permissionDecisionReason).toBe("Blocked by bot guardrail (gate): No pushing.");
      expect(rows()).toMatchObject([{ ruleId: "watch-push", blockedBy: "gate" }]);
    });

    it("denies the same way when the log folder cannot be written", async () => {
      const occupied = join(scratch, "occupied");
      writeFileSync(occupied, "");
      useRules([watchPush, gate], { botId: "fixture", dir: join(occupied, "log") });
      const { code, stdout } = await run(["--rules", rules], call("Bash", { command: "git push" }));
      expect(code).toBe(0);
      expect(denial(stdout).permissionDecisionReason).toBe("Blocked by bot guardrail (gate): No pushing.");
    });

    it("leaves MCP calls to the gate, so one call is one row", async () => {
      useRules([watchPush]);
      expect(await run(["--rules", rules], call("mcp__browser__agent_browser_open", { url: "https://bitbucket.org/acme" }))).toEqual({ code: 0, stdout: "" });
      expect(rows()).toEqual([]);
    });

    it("passes quietly when the policy names no log target", async () => {
      writeFileSync(rules, JSON.stringify({ rules: [watchPush], protectedPaths: [] }));
      expect(await run(["--rules", rules], call("Bash", { command: "git push" }))).toEqual({ code: 0, stdout: "" });
      expect(existsSync(logDir)).toBe(false);
    });
  });
});
