import { describe, expect, it } from "vitest";

import { evaluateToolGuardrails, parseToolGuardrails, toolGuardrailExampleFailures, toolGuardrailsWidens, type ToolGuardrailRule } from "./tool-guardrails.ts";
import type { ToolIdentity } from "./tool-scope.ts";

const rule = (patch: Partial<ToolGuardrailRule> = {}): ToolGuardrailRule => ({ id: "r", tools: ["*"], message: "No.", ...patch });
const blocks = (rules: unknown, tool: ToolIdentity, input: unknown = {}) => evaluateToolGuardrails(rules, { tool, input }).blocked;
const native = (name: string): ToolIdentity => ({ kind: "native", name });
const mcp = (server: string, name: string): ToolIdentity => ({ kind: "mcp", server, name });

describe("parseToolGuardrails", () => {
  it("treats no list and an empty list as no rules", () => {
    expect(parseToolGuardrails(undefined)).toEqual({ ok: true, rules: undefined });
    expect(parseToolGuardrails([])).toEqual({ ok: true, rules: undefined });
  });

  it.each<[string, unknown]>([
    ["a non-list", { id: "r" }],
    ["an unknown field", [{ ...rule(), when: "always" }]],
    ["a duplicate id", [rule(), rule()]],
    ["no tools", [rule({ tools: [] })]],
    ["a selector it cannot read", [rule({ tools: ["browser"] })]],
    ["a match without patterns", [rule({ match: { excludePatterns: ["x"] } })]],
    ["an unknown match kind", [rule({ match: { kind: "glob" as never, patterns: ["x"] } })]],
    ["a regex that can backtrack forever", [rule({ match: { kind: "regex", patterns: ["(a+)+$"] } })]],
    ["an empty message", [rule({ message: " " })]],
    ["65 rules", Array.from({ length: 65 }, (_, index) => rule({ id: `r${index}` }))],
    ["an unknown examples list", [rule({ examples: { maybe: ["x"] } as never })]],
    ["an empty examples list", [rule({ examples: { deny: [] } })]],
    ["a command string example on a rule that reads named fields", [rule({ match: { patterns: ["x"], fields: ["command"] }, examples: { deny: ["x"] } })]],
    ["an example call without an input object", [rule({ examples: { deny: [{ tool: "Bash", input: "x" as never }] } })]],
  ])("refuses %s", (_, value) => {
    expect(parseToolGuardrails(value).ok).toBe(false);
  });

  it("blocks every call when the stored rules cannot be read", () => {
    expect(evaluateToolGuardrails([{ id: "r" }], { tool: native("Read") })).toMatchObject({ blocked: true, ruleId: "invalid-policy" });
  });

  it("keeps log as the only stored mode: enforce is the default and is not written back", () => {
    expect(parseToolGuardrails([rule({ mode: "enforce" })])).toEqual({ ok: true, rules: [rule()] });
    expect(parseToolGuardrails([rule({ mode: "log" })])).toEqual({ ok: true, rules: [rule({ mode: "log" })] });
    expect(parseToolGuardrails([{ ...rule(), mode: "warn" }]).ok).toBe(false);
  });
});

describe("evaluateToolGuardrails", () => {
  it.each<[string, string, ToolIdentity, boolean]>([
    ["the shell alias covers Claude's and Codex's shell tools", "native:shell", native("Bash"), true],
    ["the shell alias covers Codex's exec_command", "native:shell", native("exec_command"), true],
    ["the edit alias covers apply_patch", "native:edit", native("apply_patch"), true],
    ["the web alias covers WebFetch", "native:web", native("WebFetch"), true],
    ["an alias does not reach other tools", "native:shell", native("Read"), false],
    ["a native selector never matches an MCP tool", "native:*", mcp("browser", "agent_browser_open"), false],
    ["an MCP tool glob", "mcp:atlassian:*update*", mcp("atlassian", "confluence_update_page"), true],
    ["an MCP glob on another server", "mcp:atlassian:*update*", mcp("jira", "confluence_update_page"), false],
    ["every MCP server", "mcp:*", mcp("browser", "agent_browser_open"), true],
  ])("%s", (_, selector, tool, expected) => {
    expect(blocks([rule({ tools: [selector] })], tool)).toBe(expected);
  });

  it("matches patterns anywhere in the arguments, any of patterns, all of allPatterns, none of excludePatterns", () => {
    const git = [rule({ tools: ["native:shell"], match: { allPatterns: ["git"], patterns: ["push", "reset --hard"], excludePatterns: ["--dry-run"] } })];
    expect(blocks(git, native("Bash"), { command: "git push origin main" })).toBe(true);
    expect(blocks(git, native("Bash"), { command: "git reset --hard HEAD~1" })).toBe(true);
    expect(blocks(git, native("Bash"), { command: "git push --dry-run" })).toBe(false);
    expect(blocks(git, native("Bash"), { command: "git status" })).toBe(false);
    expect(blocks(git, native("Bash"), { command: "push" })).toBe(false);
  });

  it("looks only at the named fields, at any depth or by dot path", () => {
    const url = [rule({ tools: ["mcp:*"], match: { patterns: ["bitbucket.org"], fields: ["url"] } })];
    expect(blocks(url, mcp("web", "open"), { request: { url: "https://bitbucket.org/a" } })).toBe(true);
    expect(blocks(url, mcp("web", "open"), { note: "bitbucket.org" })).toBe(false);
    const dotted = [rule({ tools: ["mcp:*"], match: { patterns: ["main"], fields: ["ref.name"] } })];
    expect(blocks(dotted, mcp("git", "push"), { ref: { name: "main" }, name: "feature" })).toBe(true);
    expect(blocks(dotted, mcp("git", "push"), { ref: { name: "feature" }, name: "main" })).toBe(false);
  });

  it("skips a disabled rule and returns the first matching rule's message", () => {
    const rules = [rule({ id: "off", enabled: false }), rule({ id: "first", message: "Use @PRCreator." }), rule({ id: "second" })];
    expect(evaluateToolGuardrails(rules, { tool: native("Bash") })).toEqual({ blocked: true, ruleId: "first", message: "Use @PRCreator.",
      reason: "Blocked by bot guardrail (first): Use @PRCreator." });
  });

  it("protects the policy files from the bot's own shell and edits once any rule is active", () => {
    const protectedPaths = ["/data/runtime/guardrails", "~/.openmausbot/bots.json"];
    const narrow = [rule({ tools: ["mcp:jira:*"] })];
    const verdict = (tool: ToolIdentity, input: unknown, rules: unknown = narrow) => evaluateToolGuardrails(rules, { tool, input }, { protectedPaths });
    expect(verdict(native("Bash"), { command: "echo '[]' > /data/runtime/guardrails/a.json" })).toMatchObject({ ruleId: "guardrail-self-protection" });
    expect(verdict(native("Write"), { file_path: "~/.openmausbot/bots.json" })).toMatchObject({ ruleId: "guardrail-self-protection" });
    expect(verdict(native("Read"), { file_path: "/data/runtime/guardrails/a.json" })).toEqual({ blocked: false });
    expect(verdict(native("Bash"), { command: "echo '[]' > /data/runtime/guardrails/a.json" }, [])).toEqual({ blocked: false });
  });

  describe("log mode", () => {
    const shell = native("Bash");
    const input = { command: "git log --grep push" };
    const watching = rule({ id: "watch", mode: "log", match: { patterns: ["push"] } });
    const gate = rule({ id: "gate", match: { patterns: ["push"] } });

    it("lets the call through and lists where the rule hit", () => {
      expect(evaluateToolGuardrails([watching], { tool: shell, input })).toEqual({ blocked: false, observed: [{ ruleId: "watch", text: "git log --grep push", index: 15 }] });
      expect(evaluateToolGuardrails([watching], { tool: shell, input: { command: "git status" } })).toEqual({ blocked: false });
      expect(evaluateToolGuardrails([{ ...watching, enabled: false }], { tool: shell, input })).toEqual({ blocked: false });
    });

    it("leaves an enforced rule as it was: an explicit enforce mode and no mode block alike, and nothing is observed", () => {
      const verdicts = [gate, rule({ ...gate, mode: "enforce" })].map((one) => evaluateToolGuardrails([one], { tool: shell, input }));
      expect(verdicts[1]).toEqual(verdicts[0]);
      expect(verdicts[0]).toEqual({ blocked: true, ruleId: "gate", message: "No.", reason: "Blocked by bot guardrail (gate): No." });
    });

    it("still blocks on an enforced rule and lists the log rule too, whichever of the two comes first", () => {
      for (const rules of [[watching, gate], [gate, watching]]) {
        expect(evaluateToolGuardrails(rules, { tool: shell, input })).toMatchObject({ blocked: true, ruleId: "gate", observed: [{ ruleId: "watch" }] });
      }
    });
  });
});

describe("toolGuardrailsWidens", () => {
  const base = rule({ id: "pr", tools: ["native:shell"], match: { patterns: ["bitbucket.org"] } });
  it.each<[string, unknown, unknown, boolean]>([
    ["adding a rule", [base], [base, rule({ id: "more" })], false],
    ["changing only the message", [base], [{ ...base, message: "Ask @PRCreator." }], false],
    ["changing only the examples", [{ ...base, examples: { deny: ["bitbucket.org"] } }], [{ ...base, examples: { allow: ["github.com"] } }], false],
    ["turning a rule on", [{ ...base, enabled: false }], [base], false],
    ["starting from invalid rules", [{ id: "r" }], [base], true],
    ["removing a rule", [base], [], true],
    ["turning a rule off", [base], [{ ...base, enabled: false }], true],
    ["narrowing its tools", [{ ...base, tools: ["native:shell", "native:web"] }], [base], true],
    ["changing its patterns", [base], [{ ...base, match: { patterns: ["github.com"] } }], true],
    ["clearing all rules", [base], undefined, true],
    ["switching an enforced rule to log", [base], [{ ...base, mode: "log" }], true],
    ["replacing an enforced rule with a log copy under another id", [base], [{ ...base, id: "copy", mode: "log" }], true],
    ["switching a log rule to enforce", [{ ...base, mode: "log" }], [base], false],
    ["removing a log rule", [{ ...base, mode: "log" }], [], false],
    ["turning a log rule off", [{ ...base, mode: "log" }], [{ ...base, mode: "log", enabled: false }], false],
    ["adding a log rule beside an enforced one", [base], [base, rule({ id: "watch", mode: "log" })], false],
  ])("%s widens: %s", (_, before, after, expected) => {
    expect(toolGuardrailsWidens(before, after)).toBe(expected);
  });
});

describe("toolGuardrailExampleFailures", () => {
  const directPush = rule({
    id: "no-direct-git-push",
    tools: ["native:shell"],
    match: { kind: "regex", patterns: ["(^|[;&|])\\s*[^;&|'\"]*\\bgit\\b[^;&|'\"]*\\spush\\b"] },
  });
  const failures = (patch: Partial<ToolGuardrailRule>) => {
    const parsed = parseToolGuardrails([{ ...directPush, ...patch }]);
    if (!parsed.ok) throw new Error(parsed.error);
    return toolGuardrailExampleFailures(parsed.rules);
  };

  it("accepts examples that agree with the rule", () => {
    expect(failures({ examples: { deny: ["git push origin feat/x"], allow: ["git stash list", "omb-push -u origin feat/x"] } })).toBeNull();
  });

  it("names an allow example the rule would block and a deny example it would let through", () => {
    expect(failures({ examples: { deny: ["git pull"], allow: ["git stash push -m wip"] } })).toBe(
      'Guardrail examples disagree with their rules: "no-direct-git-push" lets deny example "git pull" through; "no-direct-git-push" blocks allow example "git stash push -m wip". Fix the match or the example.',
    );
  });

  it("checks a call example against the whole input, so text outside the command counts", () => {
    expect(failures({ examples: { allow: [{ tool: "Bash", input: { command: "git log --oneline", description: "Check commits before a push" } }] } }))
      .toContain('blocks allow example Bash {"command":"git log --oneline","description":"Check commits before a push"}');
  });

  it("checks a call example against the tool selectors and the fields the rule reads", () => {
    const onCommand = { match: { kind: "regex" as const, patterns: ["\\bgit\\s+push\\b"], fields: ["command"] } };
    expect(failures({ ...onCommand, examples: { deny: [{ tool: "Bash", input: { command: "git push" } }] } })).toBeNull();
    expect(failures({ ...onCommand, examples: { deny: [{ tool: "exec_command", input: { cmd: "git push" } }] } }))
      .toContain('lets deny example exec_command {"cmd":"git push"} through');
    expect(failures({ ...onCommand, examples: { deny: [{ tool: "Read", input: { command: "git push" } }] } }))
      .toContain('lets deny example Read {"command":"git push"} through');
  });
});
