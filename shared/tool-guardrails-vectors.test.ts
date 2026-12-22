import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { evaluateToolGuardrails, parseRawToolIdentity, parseToolGuardrails } from "./tool-guardrails.ts";

const VECTORS = fileURLToPath(new URL("./tool-guardrails.vectors.json", import.meta.url));

const rule = (id: string, tools: string[], match?: Record<string, unknown>, more: Record<string, unknown> = {}) => ({ id, tools, ...(match ? { match } : {}), message: `no ${id}`, ...more });
const regex = (...patterns: string[]) => ({ kind: "regex", patterns });

const policies: unknown[] = [
  [rule("any", ["*"])],
  [rule("native", ["native:shell"])],
  [rule("all-mcp", ["mcp:*"])],
  [rule("server", ["mcp:shop:*"])],
  [rule("other-server", ["mcp:*:write"])],
  [rule("glob", ["mcp:shop:re*d"]), rule("glob-ends", ["mcp:shop:*_file"]), rule("glob-middle", ["mcp:shop:a*b*c"]), rule("glob-twice", ["mcp:shop:*ab*ab"])],
  [rule("case", ["mcp:shop:READ"])],
  [rule("off", ["*"], undefined, { enabled: false }), rule("logs", ["*"], undefined, { mode: "log" }), rule("after", ["mcp:shop:write"])],
  [rule("first", ["mcp:shop:*"], { patterns: ["drop table"] }), rule("second", ["mcp:shop:*"])],
  [rule("contains", ["*"], { patterns: ["Pull-Requests", "İstanbul"] })],
  [rule("all", ["*"], { allPatterns: ["git", "push"], excludePatterns: ["--dry-run"] })],
  [rule("either-and-all", ["*"], { patterns: ["main", "master"], allPatterns: ["push"] })],
  [rule("field", ["*"], { patterns: ["prod"], fields: ["url"] })],
  [rule("dotted", ["*"], { patterns: ["prod"], fields: ["Target.Host"] })],
  [rule("number", ["*"], { kind: "regex", patterns: ["^(?:8080|1e\\+21|1\\.5e-7|0\\.000001|-2|true|123456789012345680000)$"], fields: ["port"] })],
  [rule("order", ["*"], regex("^first\\nsecond$"))],
  [rule("digits", ["*"], regex("^\\d+$"))],
  [rule("word", ["*"], regex("\\bRM\\b\\s+-rf"))],
  [rule("ahead", ["*"], regex("push(?!.*--dry-run)"))],
  [rule("named", ["*"], regex("(?<verb>delete|drop)\\s+(?:table|database)"))],
  [rule("dot", ["*"], regex("^a.b$"))],
  [rule("class", ["*"], regex("^[^\\s/]+@[a-z0-9.-]+\\.(?:com|io)$"))],
  [rule("unicode", ["*"], regex("\\u00e9t\\xe9|caf[eé]"))],
  [rule("kelvin", ["*"], regex("^k$"))],
  [rule("space", ["*"], regex("^a\\sb$"))],
  [rule("agents", ["mcp:agents:create_trigger"]), rule("agents-tool", ["mcp:agents:session_read"]), rule("agents-glob", ["mcp:agents:x_*"])],
  [rule("deep", ["*"], { patterns: ["needle"] })],
  [rule("watch", ["*"], { patterns: ["needle", "prod"] }, { mode: "log" })],
  [rule("watch-regex", ["*"], regex("push|drop\\s+table", "-rf"), { mode: "log" }), rule("enforced", ["*"], { patterns: ["push"] }), rule("watch-after", ["mcp:shop:run"], undefined, { mode: "log" })],
  [rule("watch-all", ["*"], { allPatterns: ["push", "git"], excludePatterns: ["--dry-run"] }, { mode: "log" }), rule("watch-either", ["*"], { patterns: ["absent", "main"], allPatterns: ["push"] }, { mode: "log" })],
  [rule("watch-field", ["*"], { patterns: ["prod"], fields: ["url"] }, { mode: "log" }), rule("watch-off", ["*"], undefined, { mode: "log", enabled: false })],
  [rule("watch-case", ["*"], { patterns: ["stanbul", "café", "needle"] }, { mode: "log" })],
];
const invalid: unknown[] = [
  null, {}, "x", [1], [{}], [{ id: 1, tools: ["*"], message: "m" }], [{ id: " ", tools: ["*"], message: "m" }], [{ id: "a\tb", tools: ["*"], message: "m" }],
  [{ id: "i".repeat(65), tools: ["*"], message: "m" }], [rule("a", ["*"]), rule(" a ", ["*"])], [{ ...rule("a", ["*"]), extra: 1 }], [rule("a", ["*"], undefined, { enabled: "yes" })],
  [rule("a", ["*"], undefined, { enabled: null })], [rule("a", ["*"], undefined, { mode: "warn" })], [rule("a", [])], [rule("a", ["shop:read"])], [rule("a", ["mcp:Shop:read"])],
  [rule("a", ["mcp:shop"])], [rule("a", ["mcp:shop:"])], [rule("a", ["native:"])], [rule("a", ["mcp:shop:*****"])], [rule("a", [`mcp:shop:${"n".repeat(250)}`])],
  [rule("a", Array.from({ length: 33 }, (_, i) => `mcp:shop:t${i}`))], [rule("a", ["*"], {})], [rule("a", ["*"], { patterns: [] })], [rule("a", ["*"], { patterns: [" "] })],
  [rule("a", ["*"], { patterns: ["p".repeat(257)] })], [rule("a", ["*"], { patterns: ["x"], kind: "glob" })], [rule("a", ["*"], { patterns: ["x"], other: 1 })],
  [rule("a", ["*"], { excludePatterns: ["x"] })], [rule("a", ["*"], { patterns: ["x"], fields: [] })], [rule("a", ["*"], { patterns: ["x"], fields: ["a b"] })],
  [rule("a", ["*"], regex("("))], [rule("a", ["*"], regex("(a)\\1"))], [rule("a", ["*"], regex("(?<=a)b"))], [rule("a", ["*"], regex("(?<!a)b"))], [rule("a", ["*"], regex("(a+)+"))],
  [rule("a", ["*"], regex("(a|b*)*c"))], [rule("a", ["*"], regex("(?<n>a)\\k<n>"))], [rule("a", ["*"], regex("[a"))],
  [rule("a", ["*"], undefined, { examples: {} })], [rule("a", ["*"], undefined, { examples: { deny: [] } })], [rule("a", ["*"], undefined, { examples: { deny: [1] } })],
  [rule("a", ["*"], undefined, { examples: { maybe: ["x"] } })], [rule("a", ["*"], { patterns: ["x"], fields: ["url"] }, { examples: { deny: ["x"] } })],
  [rule("a", ["*"], undefined, { examples: { allow: [{ tool: "Bash", input: { command: "c".repeat(2000) } }] } })],
  [{ id: "a", tools: ["*"] }], [{ id: "a", tools: ["*"], message: " " }], [{ id: "a", tools: ["*"], message: "m".repeat(501) }], [{ id: "a", tools: ["*"], message: "a\u0000b" }],
  Array.from({ length: 65 }, (_, i) => rule(`r${i}`, ["*"])),
];
const valid: unknown[] = [
  [], [rule("a", ["*"], { kind: null, patterns: ["x"] })], [rule("a", ["*"], undefined, { examples: { deny: ["rm -rf /"], allow: [{ tool: "mcp__shop__read", input: { url: "x" } }] } })],
  [{ id: "a", tools: [" mcp:shop:read "], message: "line one\nline two" }], [rule("a", ["*"], regex("a{2,3}", "(?:ab)?c", "(?=a)a", "x|y"))],
];
const nested = (depth: number, leaf: unknown): unknown => (depth === 0 ? leaf : { inner: nested(depth - 1, leaf) });
const calls: Array<{ server: string; name: string; args: unknown }> = [
  ...["read", "READ", "red", "reread", "write", "write_file", "_file", "abc", "aXbYc", "acb", "abab", "ab", "xabyab"].map((name) => ({ server: "shop", name, args: {} })),
  { server: "other", name: "write", args: {} }, { server: "other", name: "read", args: { url: "x" } },
  ...["DROP TABLE users", "drop  table", "https://bitbucket.org/acme/pull-requests/8", "istanbul", "i̇stanbul", "git push origin main", "git push --dry-run origin main", "push master",
    "main only", "prod", "first", "12345", "１２３", "12 34", "rm -rf /", "RM   -RF /", "arm -rf", "rm_ -rf", "push --dry-run", "push\n--dry-run", "Delete  Table x", "drop database",
    "a\nb", "a\rb", "a\u2028b", "a b", "a\u00a0b", "a\ufeffb", "a.b", "user@example.com", "user@example.org", "a/b@example.io", "été", "CAFÉ", "cafe", "k", "K", "\u212a", "", "😀😀 git push İİ prod needle", "İİİ İstanbul", "😀 CAFÉ", "x".repeat(300) + " push " + "y".repeat(300)].map((text) => (
    { server: "shop", name: "run", args: { command: text } })),
  ...[{ url: "https://prod.example" }, { URL: "PROD" }, { link: "prod" }, { options: { url: ["x", "prod"] } }, { url: { nested: { deeper: "prod" } } }, { target: { host: "prod" } },
    { Target: [{ HOST: "prod" }, { host: "x" }] }, { target: { host: { name: "prod" } } }, { host: "prod" }, { "target.host": "prod" },
    { port: 8080 }, { port: 8080.0 }, { port: "8080" }, { port: 1e21 }, { port: 1.5e-7 }, { port: 0.000001 }, { port: -2 }, { port: -0 }, { port: true }, { port: null }, { port: [8080] },
    { port: 1.2345678901234568e20 }, { port: { value: 8080 } },
    { b: "second", a: "first" }, { a: "first", b: "second" }, { 2: "second", 1: "first" }, { x: "second", 0: "first" }, { "01": "first", 1: "second" }, { 4294967295: "first", 1: "second" },
    { items: ["first", "second"] }, { a: "first", b: { c: "second" } }, { a: "", b: "first", c: 5, d: "second" },
    nested(11, "needle"), nested(12, "needle"), nested(13, "needle"), Array.from({ length: 510 }, () => "x").concat("needle"), Array.from({ length: 511 }, () => "x").concat("needle"),
    Array.from({ length: 600 }, () => 1).concat("needle" as never),
  ].map((args) => ({ server: "shop", name: "open", args })),
  ...["trigger", "create_trigger", "manage_trigger", "session_search", "session_read", "x_search", "x_post", "memory_update"].flatMap((name) => [
    { server: "agents", name, args: {} }, { server: "agents", name, args: { action: "create" } }, { server: "agents", name, args: { action: "user_posts" } },
    { server: "agents", name, args: { thread_id: "t1" } }, { server: "agents", name, args: "text" },
  ]),
];
const hookPolicies: unknown[] = [
  [rule("any", ["*"], { patterns: ["never-there"] })],
  [rule("shell", ["native:shell"])],
  [rule("edit", ["native:Edit"]), rule("write", ["native:WRITE"])],
  [rule("read", ["native:read"]), rule("web", ["native:web"])],
  [rule("glob", ["native:*_file"]), rule("glob-front", ["native:web*"]), rule("glob-all", ["native:*"], { patterns: ["needle"] })],
  [rule("exact", ["native:Task"]), rule("mcp", ["mcp:shop:*"]), rule("mcp-any", ["mcp:*:open"])],
  [rule("push", ["native:shell"], { kind: "regex", patterns: ["git\\s+push"], excludePatterns: ["--dry-run"], fields: ["command"] })],
  [rule("watch", ["native:shell", "native:edit"], { patterns: ["push", "needle"] }, { mode: "log" }), rule("after", ["native:bash"], { patterns: ["main"] })],
  [rule("unknown-alias", ["native:files"]), rule("spaced", [" native:shell "], { patterns: ["rm -rf"] })],
];
const protectedPaths = ["/Users/Me/.openmausbot/bots.json", " C:\\Data\\Policy.json ", "", "   "];
const hookTools = ["Bash", "bash", "PowerShell", "Monitor", "exec_command", "shell", "shell_command", "local_shell", "run_command", "terminal", "write_stdin", "Edit", "MultiEdit", "NotebookEdit",
  "apply_patch", "search_replace", "str_replace", "patch_file", "Write", "write_file", "create_file", "Read", "read_file", "view_image", "WebFetch", "WebSearch", "web_search", "fetch_url", "Task",
  "Glob", "files", "", "mcp__shop__open", "mcp__shop__read__all", "mcp__Shop__open", "mcp____open", "mcp__shop__", "mcp__shop", "mcp_shop__open", "MCP__shop__open", "mcp__other__open",
  "mcp__agents__create_trigger"];
const hookInputs: unknown[] = [
  {}, { command: "git push origin main" }, { command: "git  push --dry-run" }, { file_path: "/tmp/needle.txt", content: "x" }, { command: "rm -rf /" },
  { command: "cat /users/me/.OPENMAUSBOT/bots.json" }, { file_path: "\\Users\\Me\\.openmausbot\\bots.json" }, { edits: [{ path: "c:/data/policy.json" }] }, { path: "C:\\data\\POLICY.json" },
  { command: "cat /Users/Me/.openmausbot/bots.jso" }, "git push main", null, 7, ["needle", { command: "push" }],
];
const hookCalls = hookTools.flatMap((tool) => hookInputs.map((input) => ({ tool, input })));
const read = JSON.parse(JSON.stringify({ invalid, valid, policies, calls, hookPolicies, protectedPaths, hookCalls })) as {
  invalid: unknown[]; valid: unknown[]; policies: unknown[]; calls: typeof calls; hookPolicies: unknown[]; protectedPaths: string[]; hookCalls: Array<{ tool: string; input: unknown }>;
};
const computed = {
  ...read,
  blockedBy: read.policies.map((rules) => read.calls.map((call) => {
    const verdict = evaluateToolGuardrails(rules, { tool: { kind: "mcp", server: call.server, name: call.name }, input: call.args });
    return verdict.blocked ? verdict.ruleId : "";
  })),
  observed: read.policies.map((rules) => read.calls.map((call) => (
    evaluateToolGuardrails(rules, { tool: { kind: "mcp", server: call.server, name: call.name }, input: call.args }).observed ?? []))),
  hookVerdicts: read.hookPolicies.map((rules) => read.hookCalls.map((call) => {
    const tool = parseRawToolIdentity(call.tool);
    const verdict = evaluateToolGuardrails(rules, { tool, input: call.input }, { protectedPaths: read.protectedPaths });
    return {
      tool: tool.kind === "mcp" ? `mcp:${tool.server}:${tool.name}` : `native:${tool.name}`,
      blockedBy: verdict.blocked ? verdict.ruleId : "",
      message: verdict.blocked ? verdict.message : "",
      observed: verdict.observed ?? [],
    };
  })),
};

it("answers the shared guardrail vectors the way the file gate/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed)}\n`);
  expect(read.invalid.every((rules) => !parseToolGuardrails(rules).ok)).toBe(true);
  expect([...read.valid, ...read.policies, ...read.hookPolicies].every((rules) => parseToolGuardrails(rules).ok)).toBe(true);
  expect(computed, "tool-guardrails.ts changed what a rule blocks. Port the same change to gate/rust/src/guardrails.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run shared/tool-guardrails-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
