import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { createServer, type Server } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, describe, expect, it, vi } from "vitest";
import { stringify as toYaml } from "yaml";
import type { ProviderInstance, RuntimeEvent, SendTurnInput } from "../contracts.ts";
import { removeTempDir } from "../testing/cleanup.ts";
import { MINI_SESSIONS_DIR, MiniSweAgentDriver, miniCatalog, miniModelSetup, miniTrajectoryPath } from "./mini-swe-agent.ts";

const FAKE_MINI = `
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
const { FAKE_MINI_LOG, FAKE_MINI_MODE, PYTHONPATH, MSWEA_CONFIGURED, MSWEA_COST_TRACKING } = process.env;
const argv = process.argv.slice(2);
if (argv[0] === "--help") { console.log(FAKE_MINI_MODE === "ansi-version" ? "This is \\x1b[1;32mmini-swe-agent\\x1b[0m version \\x1b[1;32m2.4\\x1b[0m\\x1b[1;32m.\\x1b[0m\\x1b[1;32m6\\x1b[0m." : "This is mini-swe-agent version 2.4.6."); process.exit(0); }
const option = (name) => argv[argv.indexOf(name) + 1];
const turn = JSON.parse(readFileSync(option("--task"), "utf8"));
appendFileSync(FAKE_MINI_LOG, JSON.stringify({ argv, turn, pythonPath: PYTHONPATH, configured: MSWEA_CONFIGURED, costTracking: MSWEA_COST_TRACKING }) + "\\n");
writeFileSync(option("--output"), JSON.stringify({ messages: [] }));
const send = (event) => console.log(JSON.stringify(event));
console.log("Loading global config from somewhere");
if (FAKE_MINI_MODE === "crash") { console.error("Warning: Input is not a terminal (fd=0).\\nlitellm.NotFoundError: no such model"); process.exit(1); }
send({ type: "assistant", text: "", cost: 0.001, input_tokens: 100, output_tokens: 7 });
if (FAKE_MINI_MODE === "hang") setInterval(() => {}, 1000);
else {
  send({ type: "tool_start", id: "call_1", command: "echo hi" });
  send({ type: "tool_end", id: "call_1", returncode: 0, output: "hi\\n" });
  send({ type: "tool_start", id: "call_2", command: "git push" });
  send({ type: "tool_end", id: "call_2", returncode: -1, output: "Blocked by bot guardrail (no-push): nope" });
  send({ type: "assistant", text: "hello", cost: 0.002, input_tokens: 150, output_tokens: 9 });
  if (FAKE_MINI_MODE === "limits") send({ type: "exit", status: "LimitsExceeded", submission: "" });
  else send({ type: "exit", status: "Submitted", submission: "" });
}
`;

const GUARD = { id: "no-push", tools: ["native:shell"], match: { patterns: ["git push"] }, message: "Use the review gate." };

function serveModels(ids: string[]): Promise<{ server: Server; url: string; auth: () => string | undefined }> {
  let auth: string | undefined;
  const server = createServer((request, response) => {
    auth = request.headers.authorization;
    response.setHeader("content-type", "application/json");
    response.end(request.url === "/v1/models" ? JSON.stringify({ object: "list", data: ids.map((id) => ({ id, object: "model" })) }) : "{}");
  });
  return new Promise((resolve) => server.listen(0, "127.0.0.1", () =>
    resolve({ server, url: `http://127.0.0.1:${(server.address() as AddressInfo).port}/v1`, auth: () => auth })));
}

describe.skipIf(process.platform === "win32")("mini-swe-agent driver", () => {
  let root = "";
  let server: Server | undefined;
  const instances: ProviderInstance[] = [];
  afterEach(async () => {
    await Promise.all(instances.splice(0).map((instance) => instance.dispose()));
    vi.unstubAllEnvs();
    await new Promise((resolve) => server ? server.close(resolve) : resolve(undefined));
    server = undefined;
    await removeTempDir(root);
  });

  const setup = async () => {
    root = mkdtempSync(join(tmpdir(), "omb-mini-"));
    const models = await serveModels(["claude/claude-haiku-5-5", "claude/claude-opus-5-5"]);
    server = models.server;
    const configDir = join(root, "mini-config");
    mkdirSync(configDir);
    writeFileSync(join(root, "magpie.yaml"), `model:\n  model_name: "claude/claude-opus-5-5"\n  model_kwargs:\n    api_base: "${models.url}"\n    api_key: "key-123"\n`);
    writeFileSync(join(configDir, ".env"), `MSWEA_MINI_CONFIG_PATH='${join(root, "magpie.yaml")}'\nMSWEA_CONFIGURED='true'\n`);
    const log = join(root, "launches.jsonl");
    writeFileSync(join(root, "fake-mini.mjs"), FAKE_MINI);
    const cli = join(root, "mini");
    writeFileSync(cli, `#!/bin/sh\nexec ${JSON.stringify(process.execPath)} ${JSON.stringify(join(root, "fake-mini.mjs"))} "$@"\n`, { mode: 0o755 });
    vi.stubEnv("FAKE_MINI_LOG", log);
    const instance = await MiniSweAgentDriver.create({ instanceId: "mini", displayName: "mini-swe-agent", enabled: true,
      environment: { MSWEA_GLOBAL_CONFIG_DIR: configDir }, config: MiniSweAgentDriver.decodeConfig({ cli }) });
    instances.push(instance);
    await instance.refreshModels!();
    const launches = () => readFileSync(log, "utf8").trim().split("\n").map((line) => JSON.parse(line) as {
      argv: string[]; turn: { system: string; task: string; resume: string | null; guard: string | null }; pythonPath: string; configured: string; costTracking: string;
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
    return { instance, launches, turn, models, configDir };
  };

  it("reads mini's model and endpoint the way mini does, and offers the configured model first", () => {
    root = mkdtempSync(join(tmpdir(), "omb-mini-"));
    writeFileSync(join(root, "mini.yaml"), "model:\n  model_name: from-yaml\n  model_kwargs: { api_base: 'http://gateway/v1', api_key: k }\n");
    writeFileSync(join(root, ".env"), `MSWEA_MINI_CONFIG_PATH=${join(root, "mini.yaml")}\nMSWEA_MODEL_NAME=from-dotenv\n`);
    expect(miniModelSetup({ MSWEA_GLOBAL_CONFIG_DIR: root })).toEqual({ modelName: "from-yaml", apiBase: "http://gateway/v1", apiKey: "k" });
    writeFileSync(join(root, "mini.yaml"), "agent: {}\n");
    expect(miniModelSetup({ MSWEA_GLOBAL_CONFIG_DIR: root })).toEqual({ modelName: "from-dotenv" });
    expect(miniModelSetup({ MSWEA_GLOBAL_CONFIG_DIR: root, MSWEA_MODEL_NAME: "from-env" })).toEqual({ modelName: "from-env" });
    expect(miniModelSetup({ MSWEA_GLOBAL_CONFIG_DIR: join(root, "missing") })).toEqual({});

    expect(miniCatalog("b", ["a", "b"])).toEqual({ default: "b", options: [{ id: "a", label: "a" }, { id: "b", label: "b" }] });
    expect(miniCatalog("c", ["a"]).options.map((option) => option.id)).toEqual(["c", "a"]);
    expect(miniCatalog(undefined, [])).toEqual({ default: "", options: [] });
  });

  it("runs mini with OpenMyBot's agent class and maps its steps to the conversation", async () => {
    const { instance, launches, turn } = await setup();
    const { events, completed } = await turn({ threadId: "t-1", text: "say hi", model: "claude/claude-haiku-5-5",
      system: "You are Mia. {{ not a template }}", systemStable: "You are Mia. {{ not a template }}", systemVolatile: "Roster: Mia." });

    expect(completed).toMatchObject({ ok: true, cost: 0.003, usage: { input: 250, output: 16 } });
    expect(events.map((event) => event.type)).toEqual([
      "turn.started", "session.started", "thread.token-usage.updated", "item.started", "item.completed", "item.started", "item.completed",
      "thread.token-usage.updated", "content.delta", "item.completed", "turn.completed",
    ]);
    expect(events.filter((event) => event.type === "item.completed")).toMatchObject([
      { itemType: "tool", ok: true, output: "hi\n" }, { itemType: "tool", ok: false, output: "Blocked by bot guardrail (no-push): nope" },
      { itemType: "assistant_text", text: "hello" },
    ]);
    expect(events.find((event) => event.type === "item.started")).toMatchObject({ title: "bash", summary: "echo hi" });
    const session = events.find((event) => event.type === "session.started") as { sessionId: string; model: string };
    expect(session.model).toBe("claude/claude-haiku-5-5");
    expect(existsSync(miniTrajectoryPath(session.sessionId))).toBe(true);
    expect(instance.adapter.hasSession("t-1")).toBe(true);

    const [launch] = launches();
    expect(launch.argv).toEqual(["--agent-class", "omb_mini_agent.OmbMiniAgent", "--exit-immediately", "--yolo",
      "--model", "claude/claude-haiku-5-5", "--output", miniTrajectoryPath(session.sessionId),
      "--task", join(MINI_SESSIONS_DIR, `${session.sessionId}.turn.json`)]);
    expect(launch.configured).toBe("true");
    expect(launch.costTracking).toBe("ignore_errors");
    expect(existsSync(join(launch.pythonPath.split(":")[0]!, "omb_mini_agent.py"))).toBe(true);
    expect(launch.turn.system.startsWith("You are Mia. {{ not a template }}\n\n## Working in this chat")).toBe(true);
    expect(launch.turn.task).toContain("Roster: Mia.");
    expect(launch.turn.task).toContain("say hi");
    expect(launch.turn).toMatchObject({ resume: null, guard: null });
  });

  it("continues the saved trajectory and sends the volatile context only when it changed", async () => {
    const { launches, turn } = await setup();
    const input = { threadId: "t-2", system: "S", systemStable: "S" };
    const first = await turn({ ...input, systemVolatile: "Roster: A." });
    const { sessionId } = first.events.find((event) => event.type === "session.started") as { sessionId: string };
    const resumed = await turn({ ...input, systemVolatile: "Roster: A.", resumeCursor: sessionId, text: "again" });
    expect(resumed.completed).toMatchObject({ ok: true });
    expect(resumed.events.some((event) => event.type === "session.started")).toBe(false);
    await turn({ ...input, systemVolatile: "Roster: B.", resumeCursor: sessionId, text: "third" });
    const [, second, third] = launches();
    expect(second.argv).toContain("claude/claude-opus-5-5");
    expect(second.argv[second.argv.indexOf("--output") + 1]).toBe(miniTrajectoryPath(sessionId));
    expect(second.turn).toMatchObject({ task: "again", resume: miniTrajectoryPath(sessionId) });
    expect(third.turn.task).toContain("Roster: B.");
    expect(third.turn.task).toContain("third");
  });

  it("starts again from the conversation when the saved trajectory is gone, and on a reset", async () => {
    const { instance, launches, turn } = await setup();
    const gone = "00000000-0000-4000-8000-000000000000";
    const rebuilt = await turn({ threadId: "t-3", resumeCursor: gone, recoveryText: "Earlier: the code word is PELICAN-42.\n\nhi" });
    expect(rebuilt.events.find((event) => event.type === "session.started")).toMatchObject({ rebuilt: true });
    expect(rebuilt.events.some((event) => event.type === "runtime.notice")).toBe(true);
    expect(launches()[0]!.turn).toMatchObject({ resume: null, task: "Earlier: the code word is PELICAN-42.\n\nhi" });

    await instance.adapter.sendTurn({ threadId: "t-4", text: "just this", approvalMode: "full", resumeCursor: gone });
    await vi.waitFor(() => expect(launches()).toHaveLength(2));
    expect(launches()[1]!.turn).toMatchObject({ resume: null, task: "just this" });

    const reset = await turn({ threadId: "t-5", resumeCursor: gone, sessionReset: true });
    expect(reset.events.find((event) => event.type === "session.started")).not.toHaveProperty("rebuilt");
    expect(launches()[2]!.turn.resume).toBeNull();
  });

  it("hands mini a guard command that refuses what the bot's guardrails block", async () => {
    const { launches, turn } = await setup();
    await turn({ threadId: "t-6", toolGuardrails: [GUARD] });
    const guard = launches()[0]!.turn.guard!;
    const run = (command: string) => {
      try {
        execFileSync("sh", ["-c", guard], { input: JSON.stringify({ event: "pre_bash", command }), stdio: ["pipe", "pipe", "pipe"] });
        return { code: 0, stderr: "" };
      } catch (error) {
        const failure = error as { status: number; stderr: Buffer };
        return { code: failure.status, stderr: failure.stderr.toString() };
      }
    };
    expect(run("git push origin main")).toEqual({ code: 1, stderr: "Blocked by bot guardrail (no-push): Use the review gate." });
    expect(run("git status")).toEqual({ code: 0, stderr: "" });
  });

  it("refuses a turn it cannot ask about: below Full access, or controlling a computer", async () => {
    const { instance } = await setup();
    for (const approvalMode of ["ask", "edits", "auto", "custom"] as const) {
      await expect(instance.adapter.sendTurn({ threadId: "t-7", text: "hi", approvalMode })).rejects.toThrow(/Full access/);
    }
    await expect(instance.adapter.sendTurn({ threadId: "t-7", text: "hi", approvalMode: "full",
      integrations: { localComputer: { command: "cua", args: [], env: {} } } })).rejects.toThrow(/computer/);
    expect(existsSync(join(root, "launches.jsonl"))).toBe(false);
  });

  it("ends the turn with mini's own reason when it stops early or crashes", async () => {
    const { turn } = await setup();
    vi.stubEnv("FAKE_MINI_MODE", "limits");
    const limited = await turn({ threadId: "t-8" });
    expect(limited.events.find((event) => event.type === "runtime.error")).toMatchObject({ message: "mini-swe-agent stopped: LimitsExceeded.", terminal: true });
    expect(limited.completed).toMatchObject({ ok: false, stopReason: "error", cost: 0.003 });

    vi.stubEnv("FAKE_MINI_MODE", "crash");
    const crashed = await turn({ threadId: "t-9" });
    expect(crashed.events.find((event) => event.type === "runtime.error")).toMatchObject({ message: "litellm.NotFoundError: no such model" });
    expect(crashed.completed).toMatchObject({ ok: false });
  });

  it("stops the process when the person stops the turn", async () => {
    const { instance } = await setup();
    vi.stubEnv("FAKE_MINI_MODE", "hang");
    const events: RuntimeEvent[] = [];
    const stopped = new Promise<RuntimeEvent>((resolve) => instance.adapter.onEvent((event) => {
      events.push(event);
      if (event.type === "turn.completed") resolve(event);
    }));
    await instance.adapter.sendTurn({ threadId: "t-10", text: "hi", cwd: root, approvalMode: "full" });
    await vi.waitFor(() => expect(events.some((event) => event.type === "thread.token-usage.updated")).toBe(true), { timeout: 10_000 });
    await instance.adapter.interruptTurn("t-10");
    expect(await stopped).toMatchObject({ ok: false, stopReason: "interrupted" });
  });

  it("reports whether mini is installed and has a model, and lists the endpoint's models", async () => {
    const { instance, models, configDir } = await setup();
    expect(await instance.snapshot()).toMatchObject({ state: "available", authenticated: true, version: "2.4.6" });
    expect(instance.models).toMatchObject({ default: "claude/claude-opus-5-5" });
    expect(instance.models.options.map((option) => option.id)).toEqual(["claude/claude-haiku-5-5", "claude/claude-opus-5-5"]);
    expect(models.auth()).toBe("Bearer key-123");
    writeFileSync(join(configDir, ".env"), "MSWEA_CONFIGURED='true'\n");
    expect(await instance.snapshot()).toMatchObject({ state: "unavailable", authenticated: false });
  });

  it("parses the version even when rich prints ANSI color codes (e.g. FORCE_COLOR=3)", async () => {
    vi.stubEnv("FAKE_MINI_MODE", "ansi-version");
    const { instance } = await setup();
    expect(await instance.snapshot()).toMatchObject({ state: "available", authenticated: true, version: "2.4.6" });
  });

  it("creates and reports unavailable when the CLI cannot be launched instead of rejecting", async () => {
    root = mkdtempSync(join(tmpdir(), "omb-mini-"));
    const instance = await MiniSweAgentDriver.create({ instanceId: "mini", displayName: "mini-swe-agent", enabled: true,
      environment: { MSWEA_GLOBAL_CONFIG_DIR: root }, config: MiniSweAgentDriver.decodeConfig({ cli: join(root, "missing-mini") }) });
    instances.push(instance);
    await expect(instance.refreshModels!()).resolves.toBeUndefined();
    expect(await instance.snapshot()).toMatchObject({ state: "unavailable", authenticated: false });
  });
});

const realMini = process.env.OMB_MINI_CLI ?? (spawnSync("sh", ["-c", "command -v mini"], { encoding: "utf8" }).stdout.trim() || null);

function scripted(turn: number, steps: Array<{ text: string; command: string }>) {
  return steps.map((step, position) => ({
    role: "assistant", content: step.text,
    tool_calls: [{ id: `call_${turn}_${position}`, type: "function", function: { name: "bash", arguments: JSON.stringify({ command: step.command }) } }],
    extra: { actions: [{ command: step.command, tool_call_id: `call_${turn}_${position}` }], cost: 0 },
  }));
}

describe.skipIf(process.platform === "win32" || !realMini)("mini-swe-agent driver with the installed mini and a scripted model", () => {
  let root = "";
  const instances: ProviderInstance[] = [];
  afterEach(async () => {
    await Promise.all(instances.splice(0).map((instance) => instance.dispose()));
    await removeTempDir(root);
  });

  it("streams the steps, refuses a guarded command before it runs, and carries the conversation into the next turn", async () => {
    root = mkdtempSync(join(tmpdir(), "omb-mini-real-"));
    const configDir = join(root, "mini-config");
    mkdirSync(configDir);
    const configPath = join(root, "scripted.yaml");
    const script = (turn: number, steps: Array<{ text: string; command: string }>) => writeFileSync(configPath, toYaml({
      agent: { system_template: "unused", instance_template: "unused", cost_limit: 0 },
      environment: {},
      model: { model_class: "minisweagent.models.test_models.DeterministicToolcallModel", model_name: "scripted", outputs: scripted(turn, steps) },
    }));
    writeFileSync(join(configDir, ".env"), `MSWEA_MINI_CONFIG_PATH='${configPath}'\n`);
    const instance = await MiniSweAgentDriver.create({ instanceId: "mini", displayName: "mini-swe-agent", enabled: true,
      environment: { MSWEA_GLOBAL_CONFIG_DIR: configDir }, config: MiniSweAgentDriver.decodeConfig({ cli: realMini }) });
    instances.push(instance);
    const run = async (input: Partial<SendTurnInput>) => {
      const events: RuntimeEvent[] = [];
      const completed = new Promise<RuntimeEvent>((resolve) => instance.adapter.onEvent((event) => {
        events.push(event);
        if (event.type === "turn.completed") resolve(event);
      }));
      await instance.adapter.sendTurn({ threadId: "t-real", text: "hi", cwd: root, approvalMode: "full", botId: "bot-1", ...input });
      return { events, completed: await completed };
    };

    script(1, [
      { text: "Looking.", command: "echo hi" },
      { text: "Pushing.", command: "git push origin main; touch pushed" },
      { text: "Done {{ literally }}.", command: "echo COMPLETE_TASK_AND_SUBMIT_FINAL_OUTPUT" },
    ]);
    const first = await run({ text: "Remember PELICAN-42.", system: "You are Mia. {{ literally }}", systemStable: "You are Mia. {{ literally }}",
      toolGuardrails: [GUARD] });
    expect(first.completed).toMatchObject({ ok: true });
    expect(first.events.filter((event) => event.type === "item.completed")).toMatchObject([
      { itemType: "assistant_text", text: "Looking." },
      { itemType: "tool", ok: true, output: "hi\n" },
      { itemType: "assistant_text", text: "Pushing." },
      { itemType: "tool", ok: false, output: "Blocked by bot guardrail (no-push): Use the review gate." },
      { itemType: "assistant_text", text: "Done {{ literally }}." },
    ]);
    expect(existsSync(join(root, "pushed"))).toBe(false);
    const { sessionId } = first.events.find((event) => event.type === "session.started") as { sessionId: string };

    script(2, [{ text: "It was PELICAN-42.", command: "echo COMPLETE_TASK_AND_SUBMIT_FINAL_OUTPUT" }]);
    const second = await run({ text: "Which code word?", system: "You are Mia. {{ literally }}", systemStable: "You are Mia. {{ literally }}",
      resumeCursor: sessionId });
    expect(second.completed).toMatchObject({ ok: true });
    expect(second.events.filter((event) => event.type === "item.started")).toEqual([]);

    const messages = (JSON.parse(readFileSync(miniTrajectoryPath(sessionId), "utf8")) as { messages: Array<{ role: string; content?: string; tool_call_id?: string }> }).messages;
    expect(messages.filter((message) => message.role === "system")).toHaveLength(1);
    expect(messages[0]!.content).toContain("You are Mia. {{ literally }}");
    expect(messages.filter((message) => message.role === "user").map((message) => message.content)).toEqual(["Remember PELICAN-42.", "Which code word?"]);
    expect(messages.find((message) => message.tool_call_id === "call_1_2")).toMatchObject({ role: "tool" });
    expect(messages.filter((message) => message.role === "exit")).toHaveLength(1);
    expect(messages.at(-1)).toMatchObject({ role: "exit" });
  }, 60_000);
});
