import { mkdtempSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";

import { evaluateToolGuardrails, type ToolGuardrailRule } from "../shared/tool-guardrails.ts";
import { guardrailLogFile, observationExcerpt, recordGuardrailObservations } from "./tool-guardrail-log.ts";
import { removeTempDir } from "./testing/cleanup.ts";

const watching: ToolGuardrailRule = { id: "watch-push", mode: "log", tools: ["native:shell"], match: { kind: "regex", patterns: ["\\bgit\\s+push\\b"] }, message: "Use the review gate." };
const shell = { kind: "native", name: "Bash" } as const;
const verdictFor = (command: string, rules: ToolGuardrailRule[] = [watching]) => evaluateToolGuardrails(rules, { tool: shell, input: { command } });

describe("recordGuardrailObservations", () => {
  let dir: string;
  const at = new Date("2026-12-02T03:04:05.000Z");
  const rows = () => readFileSync(guardrailLogFile(dir, at), "utf8").trim().split("\n").map((line) => JSON.parse(line));

  beforeEach(() => {
    dir = join(mkdtempSync(join(tmpdir(), "guardrail-log-")), "log");
  });
  afterEach(() => removeTempDir(join(dir, "..")));

  it("appends one row per observed rule to the UTC month's file, readable by the owner only", () => {
    recordGuardrailObservations({ botId: "bot-1", dir }, shell, verdictFor("git log --grep push; git push origin main"), at);
    expect(guardrailLogFile(dir, at)).toBe(join(dir, "2026-12.ndjson"));
    expect(rows()).toEqual([{ at: "2026-12-02T03:04:05.000Z", botId: "bot-1", ruleId: "watch-push", tool: "native:Bash", blockedBy: null, excerpt: "git log --grep push; git push origin main" }]);
    if (process.platform !== "win32") expect(statSync(guardrailLogFile(dir, at)).mode & 0o777).toBe(0o600);

    recordGuardrailObservations({ botId: "bot-1", dir }, { kind: "mcp", server: "shop", name: "read" }, verdictFor("git push"), at);
    expect(rows().map((row) => row.tool)).toEqual(["native:Bash", "mcp:shop:read"]);
  });

  it("names the enforced rule that blocked the same call", () => {
    const gate: ToolGuardrailRule = { id: "gate", tools: ["native:shell"], match: { patterns: ["git push"] }, message: "No." };
    recordGuardrailObservations({ botId: "bot-1", dir }, shell, verdictFor("git push", [watching, gate]), at);
    expect(rows()).toMatchObject([{ ruleId: "watch-push", blockedBy: "gate" }]);
  });

  it("writes nothing for a call no log rule matched, or when there is no log target", () => {
    recordGuardrailObservations({ botId: "bot-1", dir }, shell, verdictFor("git status"), at);
    recordGuardrailObservations(undefined, shell, verdictFor("git push"), at);
    expect(() => readFileSync(guardrailLogFile(dir, at))).toThrow();
  });

  it("drops a row it cannot write instead of throwing, so a log rule never turns into a block", () => {
    const file = join(dir, "..", "a-file");
    writeFileSync(file, "");
    expect(() => recordGuardrailObservations({ botId: "bot-1", dir: join(file, "log") }, shell, verdictFor("git push"), at)).not.toThrow();
  });
});

describe("observationExcerpt", () => {
  it("keeps 80 characters either side of the first match", () => {
    const [observation] = verdictFor(`${"a".repeat(200)} git push ${"b".repeat(200)}`).observed!;
    expect(observationExcerpt(observation!)).toBe(`${"a".repeat(79)} git push ${"b".repeat(71)}`);
  });

  it("masks a secret the window would cut in half, because it masks the whole text before cutting", () => {
    const secret = `sk-${"a1b2c3d4".repeat(5)}`;
    const [observation] = verdictFor(`export OPENAI_API_KEY=${secret} ${"y".repeat(60)} git push`).observed!;
    const excerpt = observationExcerpt(observation!);
    expect(excerpt).toContain("git push");
    expect(excerpt).not.toContain("a1b2c3d4");
  });
});
