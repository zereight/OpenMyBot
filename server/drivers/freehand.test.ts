import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ProviderInstance, RuntimeEvent, SendTurnInput } from "../contracts.ts";
import { removeTempDir } from "../testing/cleanup.ts";
import { isRuntimeEvent } from "../thread-events.ts";
import { FreehandDriver, freehandCatalog, freehandToolOutput } from "./freehand.ts";
import { FREEHAND_HOMES_DIR, freehandThreadHome } from "./freehand-home.ts";
import { guardrailProtectedPaths } from "./tool-guardrails-runtime.ts";

const FAKE_FREEHAND = `
import { appendFileSync, readFileSync } from "node:fs";
const { FAKE_FREEHAND_LOG, FAKE_FREEHAND_MODE, FREEHAND_HOME } = process.env;
if (process.argv[2] === "--version") { console.log("freehand 0.1.3"); process.exit(0); }
if (process.argv[2] === "models") { console.log("claude/claude-haiku-5-5\\nclaude/claude-opus-5-5"); process.exit(0); }
let stdin = "";
for await (const chunk of process.stdin) stdin += chunk;
const home = (name) => { try { return readFileSync(FREEHAND_HOME + "/" + name, "utf8"); } catch { return null; } };
appendFileSync(FAKE_FREEHAND_LOG, JSON.stringify({ argv: process.argv.slice(2), stdin, home: FREEHAND_HOME,
  config: home("config.json"), agents: home("AGENTS.md"), auth: home("auth.json") }) + "\\n");
const send = (event) => console.log(JSON.stringify(event));
const resumed = process.argv.includes("--resume");
if (FAKE_FREEHAND_MODE === "silent-failure") { console.error("No single session matches 'gone'."); process.exit(2); }
send({ type: "session", schema: 1, id: resumed ? process.argv[process.argv.indexOf("--resume") + 1] : "20261208-000000-abc123", resumed, version: "0.1.3" });
send({ type: "model_call", turn: 1 });
if (FAKE_FREEHAND_MODE === "hang") setInterval(() => {}, 1000);
else if (FAKE_FREEHAND_MODE === "thinking") {
  send({ type: "reasoning", delta: "" });
  send({ type: "reasoning", delta: "Plan" });
  send({ type: "reasoning", delta: " it." });
  send({ type: "text", delta: "Checking." });
  send({ type: "tool_start", name: "bash", args: { command: "echo hi" } });
  send({ type: "tool_end", name: "bash", result: "hi\\n[exit 0, 0.0s]" });
  send({ type: "text", delta: "Found it." });
  send({ type: "reasoning", delta: "Sure?" });
  send({ type: "text", delta: "Yes." });
  send({ type: "result", status: "done", summary: "Yes.", usage: {} });
} else if (FAKE_FREEHAND_MODE === "thinking-exit") {
  send({ type: "reasoning", delta: "Plan" });
  process.exit(1);
} else {
  send({ type: "tool_start", name: "bash", args: { command: "echo hi", description: "say hi" } });
  send({ type: "tool_end", name: "bash", result: "hi\\n[exit 0, 0.0s]" });
  send({ type: "tool_start", name: "bash", args: { command: "git push" } });
  send({ type: "tool_end", name: "bash", result: "bash: blocked by hook: nope" });
  send({ type: "text", delta: "hel" });
  send({ type: "text", delta: "lo" });
  const usage = { model_calls: 2, tool_calls: 2, input_tokens: 100, cached_tokens: 40, cache_write_tokens: 10, output_tokens: 7, cost_usd: 0.002 };
  if (FAKE_FREEHAND_MODE === "error") send({ type: "result", status: "error", summary: "127.0.0.1 does not know the model", usage });
  else send({ type: "result", status: resumed ? "replied" : "done", summary: "hello", model: "claude/claude-haiku-5-5", usage });
}
`;

const GUARD = { id: "no-push", tools: ["native:shell"], match: { patterns: ["git push"] }, message: "Use the review gate." };

describe.skipIf(process.platform === "win32")("Freehand driver", () => {
  let root = "";
  const instances: ProviderInstance[] = [];
  afterEach(async () => {
    await Promise.all(instances.splice(0).map((instance) => instance.dispose()));
    vi.unstubAllEnvs();
    await removeTempDir(root);
  });

  const setup = async () => {
    root = mkdtempSync(join(tmpdir(), "omb-freehand-"));
    const person = join(root, "person");
    mkdirSync(join(person, ".freehand"), { recursive: true });
    writeFileSync(join(person, ".freehand", "config.json"), JSON.stringify({
      gateway: { api_base: "http://127.0.0.1:3425/v1", api_key_env: "GATEWAY_KEY" }, model: "claude/claude-opus-5-5",
      hooks: { pre_bash: [{ command: "their-own-hook" }] }, mcp_servers: { theirs: { command: "theirs" } },
    }));
    writeFileSync(join(person, ".freehand", "auth.json"), JSON.stringify({ active: null, accounts: {}, api_keys: { GATEWAY_KEY: "key-123" } }));
    const log = join(root, "launches.jsonl");
    writeFileSync(join(root, "fake-freehand.mjs"), FAKE_FREEHAND);
    const cli = join(root, "freehand");
    writeFileSync(cli, `#!/bin/sh\nexec ${JSON.stringify(process.execPath)} ${JSON.stringify(join(root, "fake-freehand.mjs"))} "$@"\n`, { mode: 0o755 });
    vi.stubEnv("FAKE_FREEHAND_LOG", log);
    const instance = await FreehandDriver.create({ instanceId: "freehand", displayName: "Freehand", enabled: true,
      environment: { HOME: person }, config: FreehandDriver.decodeConfig({ cli }) });
    instances.push(instance);
    await instance.refreshModels!();
    const launches = () => readFileSync(log, "utf8").trim().split("\n").map((line) => JSON.parse(line) as {
      argv: string[]; stdin: string; home: string; config: string | null; agents: string | null; auth: string | null;
    });
    const turn = async (input: Partial<SendTurnInput> & { threadId: string }) => {
      const events: RuntimeEvent[] = [];
      const completed = new Promise<RuntimeEvent>((resolve) => instance.adapter.onEvent((event) => {
        if (event.threadId !== input.threadId) return;
        events.push(event);
        if (event.type === "turn.completed") resolve(event);
      }));
      await instance.adapter.sendTurn({ text: "hi", cwd: root, approvalMode: "full", botId: "bot-1", ...input });
      return { events, completed: await completed };
    };
    return { instance, launches, turn, cli, person };
  };

  it("lists the models Freehand's own config offers and reads a tool's exit line", () => {
    expect(freehandCatalog("claude/claude-haiku-5-5\nclaude/claude-opus-5-5\n\nnot a model id\n", "claude/claude-opus-5-5"))
      .toEqual({ default: "claude/claude-opus-5-5", options: [
        { id: "claude/claude-haiku-5-5", label: "claude/claude-haiku-5-5" }, { id: "claude/claude-opus-5-5", label: "claude/claude-opus-5-5" },
      ] });
    expect(freehandCatalog("")).toEqual({ default: "", options: [] });
    expect(freehandToolOutput("hi\n[exit 0, 0.0s]")).toEqual({ ok: true, output: "hi\n[exit 0, 0.0s]" });
    expect(freehandToolOutput("oops\n[exit 2, 0.1s]").ok).toBe(false);
    expect(freehandToolOutput("bash: blocked by hook: nope").ok).toBe(false);
  });

  it("runs a turn in the conversation's own Freehand home and maps Freehand's events", async () => {
    const { instance, launches, turn } = await setup();
    const { events, completed } = await turn({ threadId: "t-1", text: "say hi", model: "claude/claude-haiku-5-5", effort: "low",
      system: "You are Mia.", systemStable: "You are Mia.", systemVolatile: "Roster: Mia." });

    expect(completed).toMatchObject({ ok: true, cost: 0.002, usage: { input: 100, output: 7, cachedInput: 40 } });
    expect(events.map((event) => event.type)).toEqual([
      "turn.started", "session.started", "item.started", "item.completed", "item.started", "item.completed",
      "content.delta", "content.delta", "item.completed", "thread.token-usage.updated", "turn.completed",
    ]);
    expect(events.filter((event) => event.type === "item.completed")).toMatchObject([
      { itemType: "tool", ok: true }, { itemType: "tool", ok: false, output: "bash: blocked by hook: nope" },
      { itemType: "assistant_text", text: "hello" },
    ]);
    expect(events.find((event) => event.type === "session.started")).toMatchObject({ sessionId: "20261208-000000-abc123" });
    expect(events.find((event) => event.type === "item.started")).toMatchObject({ title: "bash", summary: "echo hi" });
    expect(instance.adapter.hasSession("t-1")).toBe(true);

    const [launch] = launches();
    expect(launch.argv).toEqual(["-p", "-", "--json", "--model", "claude/claude-haiku-5-5", "--effort", "low"]);
    expect(launch.stdin).toContain("Roster: Mia.");
    expect(launch.stdin).toContain("say hi");
    expect(launch.home).toBe(freehandThreadHome({ instanceId: "freehand", botId: "bot-1", threadId: "t-1" }));
    expect(launch.agents).toBe("You are Mia.");
    expect(launch.auth).toContain("key-123");
    expect(JSON.parse(launch.config!)).toEqual({
      gateway: { api_base: "http://127.0.0.1:3425/v1", api_key_env: "GATEWAY_KEY" }, model: "claude/claude-opus-5-5", progress_updates: true,
      mcp_servers: {},
    });
  });

  it("streams Freehand's reasoning as its own item and closes it when a reply, a tool or the turn's end follows", async () => {
    const { turn } = await setup();
    vi.stubEnv("FAKE_FREEHAND_MODE", "thinking");
    const { events, completed } = await turn({ threadId: "t-10" });
    expect(completed).toMatchObject({ ok: true });
    expect(events.every(isRuntimeEvent)).toBe(true);
    expect(events.map((event) => event.type === "content.delta" ? `${event.streamKind}:${event.delta}`
      : event.type === "item.completed" && event.itemType === "assistant_text" ? `reply:${event.text}`
        : event.type === "item.started" || event.type === "item.completed" ? `${event.type}:${event.itemType}` : event.type)).toEqual([
      "turn.started", "session.started",
      "item.started:reasoning", "reasoning_text:Plan", "reasoning_text: it.",
      "assistant_text:Checking.", "reply:Checking.", "item.started:tool", "item.completed:tool",
      "assistant_text:Found it.", "reply:Found it.",
      "item.started:reasoning", "reasoning_text:Sure?",
      "assistant_text:Yes.", "reply:Yes.",
      "turn.completed",
    ]);
    const blocks = events.flatMap((event) => event.type === "item.started" && event.itemType === "reasoning" ? [event.itemId] : []);
    expect(new Set(blocks).size).toBe(2);
    expect(events.flatMap((event) => event.type === "content.delta" && event.streamKind === "reasoning_text" ? [event.itemId] : []))
      .toEqual([blocks[0], blocks[0], blocks[1]]);

    vi.stubEnv("FAKE_FREEHAND_MODE", "thinking-exit");
    const cut = await turn({ threadId: "t-11" });
    expect(cut.events.map((event) => event.type)).toEqual(["turn.started", "session.started", "item.started", "content.delta", "runtime.error", "turn.completed"]);
    expect(cut.completed).toMatchObject({ ok: false });
  });

  it("turns on Freehand's progress updates for a new session unless the person turned them off", async () => {
    const { launches, turn, person } = await setup();
    await turn({ threadId: "t-12" });
    const settings = join(person, ".freehand", "config.json");
    writeFileSync(settings, JSON.stringify({ ...JSON.parse(readFileSync(settings, "utf8")) as object, progress_updates: false }));
    await turn({ threadId: "t-13" });
    expect(launches().map((launch) => (JSON.parse(launch.config!) as { progress_updates?: unknown }).progress_updates)).toEqual([true, false]);
  });

  it("resumes the session from the saved id and sends the volatile context only when it changed", async () => {
    const { launches, turn } = await setup();
    const input = { threadId: "t-2", system: "S", systemStable: "S" };
    await turn({ ...input, systemVolatile: "Roster: A." });
    const resumed = await turn({ ...input, systemVolatile: "Roster: A.", resumeCursor: "20261208-000000-abc123", text: "again" });
    expect(resumed.completed).toMatchObject({ ok: true });
    expect(resumed.events.some((event) => event.type === "session.started")).toBe(false);
    await turn({ ...input, systemVolatile: "Roster: B.", resumeCursor: "20261208-000000-abc123", text: "third" });
    const [, second, third] = launches();
    expect(second.argv).toEqual(["-p", "-", "--json", "--resume", "20261208-000000-abc123", "--model", "claude/claude-opus-5-5"]);
    expect(second.stdin).toBe("again");
    expect(third.stdin).toContain("Roster: B.");
    expect(third.stdin).toContain("third");
  });

  it("starts a new session when the conversation asks for a reset", async () => {
    const { launches, turn } = await setup();
    await turn({ threadId: "t-3", resumeCursor: "old", sessionReset: true });
    expect(launches()[0]!.argv).not.toContain("--resume");
  });

  it("checks bash through the bot's guardrails with a pre_bash hook that Freehand's own refusal path reads", async () => {
    const { launches, turn } = await setup();
    await turn({ threadId: "t-4", toolGuardrails: [GUARD] });
    const hook = JSON.parse(launches()[0]!.config!).hooks.pre_bash[0] as { command: string; timeout_s: number };
    expect(hook.timeout_s).toBe(10);
    const run = (command: string) => {
      try {
        execFileSync("sh", ["-c", hook.command], { input: `${JSON.stringify({ event: "pre_bash", session: "s", cwd: root, command })}\n`, stdio: ["pipe", "pipe", "pipe"] });
        return { code: 0, stderr: "" };
      } catch (error) {
        const failure = error as { status: number; stderr: Buffer };
        return { code: failure.status, stderr: failure.stderr.toString() };
      }
    };
    expect(run("git push origin main")).toEqual({ code: 1, stderr: "Blocked by bot guardrail (no-push): Use the review gate." });
    expect(run("git status")).toEqual({ code: 0, stderr: "" });
    expect(run(`cat ${launches()[0]!.home}/config.json`).stderr).toMatch(/guardrail-self-protection/);
  });

  it("adds no hook when the bot has no native guardrails, and keeps every conversation's home under the protected folder", async () => {
    const { launches, turn } = await setup();
    await turn({ threadId: "t-5" });
    expect(JSON.parse(launches()[0]!.config!).hooks).toBeUndefined();
    expect(launches()[0]!.home.startsWith(FREEHAND_HOMES_DIR)).toBe(true);
    expect(guardrailProtectedPaths()).toContain(FREEHAND_HOMES_DIR);
  });

  it("refuses a turn it cannot ask about: below Full access, or controlling a computer", async () => {
    const { instance, launches } = await setup();
    for (const approvalMode of ["ask", "edits", "auto", "custom"] as const) {
      await expect(instance.adapter.sendTurn({ threadId: "t-6", text: "hi", approvalMode })).rejects.toThrow(/Full access/);
    }
    await expect(instance.adapter.sendTurn({ threadId: "t-6", text: "hi", approvalMode: "full",
      integrations: { localComputer: { command: "cua", args: [], env: {} } } })).rejects.toThrow(/computer/);
    expect(existsSync(join(root, "launches.jsonl"))).toBe(false);
    expect(() => launches()).toThrow();
  });

  it("ends the turn with Freehand's own message when it reports an error or exits without a result", async () => {
    const { turn } = await setup();
    vi.stubEnv("FAKE_FREEHAND_MODE", "error");
    const failed = await turn({ threadId: "t-7" });
    expect(failed.events.find((event) => event.type === "runtime.error")).toMatchObject({ message: "127.0.0.1 does not know the model", terminal: true });
    expect(failed.completed).toMatchObject({ ok: false, stopReason: "error", cost: 0.002 });

    vi.stubEnv("FAKE_FREEHAND_MODE", "silent-failure");
    const gone = await turn({ threadId: "t-8", resumeCursor: "gone" });
    expect(gone.events.find((event) => event.type === "runtime.error")).toMatchObject({ message: "No single session matches 'gone'." });
    expect(gone.completed).toMatchObject({ ok: false });
  });

  it("stops the process when the person stops the turn", async () => {
    const { instance } = await setup();
    vi.stubEnv("FAKE_FREEHAND_MODE", "hang");
    const events: RuntimeEvent[] = [];
    const stopped = new Promise<RuntimeEvent>((resolve) => instance.adapter.onEvent((event) => {
      events.push(event);
      if (event.type === "turn.completed") resolve(event);
    }));
    await instance.adapter.sendTurn({ threadId: "t-9", text: "hi", cwd: root, approvalMode: "full" });
    await vi.waitFor(() => expect(events.some((event) => event.type === "session.started")).toBe(true), { timeout: 10_000 });
    await instance.adapter.interruptTurn("t-9");
    expect(await stopped).toMatchObject({ ok: false, stopReason: "interrupted" });
  });

  it("reports whether Freehand is installed and signed in, and lists the account's models", async () => {
    const { instance, person } = await setup();
    expect(await instance.snapshot()).toMatchObject({ state: "available", authenticated: true, version: "0.1.3" });
    await instance.refreshModels!();
    expect(instance.models).toMatchObject({ default: "claude/claude-opus-5-5" });
    expect(instance.models.options.map((option) => option.id)).toEqual(["claude/claude-haiku-5-5", "claude/claude-opus-5-5"]);
    writeFileSync(join(person, ".freehand", "auth.json"), JSON.stringify({ active: null, accounts: {}, api_keys: {} }));
    expect(await instance.snapshot()).toMatchObject({ state: "unavailable", authenticated: false });
  });

  it("creates and reports unavailable when the CLI cannot be launched instead of rejecting", async () => {
    root = mkdtempSync(join(tmpdir(), "omb-freehand-"));
    for (const config of [{}, { cli: join(root, "missing-freehand") }]) {
      const instance = await FreehandDriver.create({ instanceId: "freehand", displayName: "Freehand", enabled: true,
        environment: { HOME: root }, config: config as ReturnType<typeof FreehandDriver.defaultConfig> });
      instances.push(instance);
      await expect(instance.refreshModels!()).resolves.toBeUndefined();
      expect(await instance.snapshot()).toMatchObject({ state: "unavailable", authenticated: false });
    }
  });
});
