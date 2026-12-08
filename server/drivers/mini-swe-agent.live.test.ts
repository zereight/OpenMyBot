// Against the real mini and the model its own config names (MSWEA_MINI_CONFIG_PATH, `mini-extra config setup`). Skipped
// unless OMB_LIVE_MINI_SWE_AGENT=1: it spends that model's usage.
//   OMB_LIVE_MINI_SWE_AGENT=1 pnpm exec vitest run server/drivers/mini-swe-agent.live.test.ts
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir, userInfo } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import type { ProviderInstance, RuntimeEvent, SendTurnInput } from "../contracts.ts";
import { MiniSweAgentDriver } from "./mini-swe-agent.ts";

const live = process.env.OMB_LIVE_MINI_SWE_AGENT === "1";
const cli = process.env.OMB_MINI_CLI ?? "mini";
const model = process.env.OMB_MINI_MODEL ?? "claude/claude-haiku-5-5";
const home = userInfo().homedir;

describe.skipIf(!live)("mini-swe-agent (live)", () => {
  const root = mkdtempSync(join(tmpdir(), "omb-mini-live-"));
  const instances: ProviderInstance[] = [];
  afterAll(async () => {
    await Promise.all(instances.map((instance) => instance.dispose()));
    rmSync(root, { recursive: true, force: true });
  });

  const create = async () => {
    const instance = await MiniSweAgentDriver.create({ instanceId: "mini", displayName: "mini-swe-agent", enabled: true,
      environment: { HOME: home }, config: MiniSweAgentDriver.decodeConfig({ cli }) });
    instances.push(instance);
    return instance;
  };
  const run = async (instance: ProviderInstance, input: Partial<SendTurnInput> & { threadId: string; text: string }) => {
    const events: RuntimeEvent[] = [];
    const done = new Promise<RuntimeEvent>((resolve) => {
      const stop = instance.adapter.onEvent((event) => {
        if (event.threadId !== input.threadId) return;
        events.push(event);
        if (event.type === "turn.completed") { stop(); resolve(event); }
      });
    });
    await instance.adapter.sendTurn({ cwd: root, approvalMode: "full", botId: "live-bot", model, ...input });
    const completed = await done;
    console.info(JSON.stringify({ thread: input.threadId, events: events.map((event) => event.type), completed }));
    return { completed, events };
  };
  const text = (events: RuntimeEvent[]) => events.filter((event) => event.type === "item.completed" && event.itemType === "assistant_text")
    .map((event) => (event as { text: string }).text).join("\n");

  it("lists the endpoint's models, answers one turn, then continues the conversation after a restart", async () => {
    const instance = await create();
    expect(await instance.snapshot()).toMatchObject({ state: "available", authenticated: true });
    await instance.refreshModels!();
    console.info(`models: ${instance.models.options.length}, default ${instance.models.default}`);
    expect(instance.models.options.map((option) => option.id)).toContain(model);

    const first = await run(instance, { threadId: "live-1", text: "Remember the code word PELICAN-42. Reply with exactly: noted",
      system: "You are a terse assistant." });
    expect(first.completed).toMatchObject({ ok: true });
    expect(text(first.events).toLowerCase()).toContain("noted");
    const session = first.events.find((event) => event.type === "session.started") as { sessionId: string } | undefined;
    expect(session?.sessionId).toBeTruthy();
    console.info(`reply 1: ${text(first.events)}`);

    await instance.dispose();
    const restarted = await create();
    const second = await run(restarted, { threadId: "live-1", text: "What code word did I ask you to remember? Answer with just it.",
      system: "You are a terse assistant.", resumeCursor: session!.sessionId });
    expect(second.completed).toMatchObject({ ok: true });
    expect(second.events.some((event) => event.type === "session.started")).toBe(false);
    expect(text(second.events)).toContain("PELICAN-42");
    console.info(`reply 2: ${text(second.events)}`);
  }, 300_000);

  it("refuses git push through the bot's guardrail before the command runs", async () => {
    const remote = join(root, "remote.git");
    const repo = join(root, "repo");
    execFileSync("git", ["init", "--bare", "-q", remote]);
    execFileSync("git", ["init", "-q", "-b", "main", repo]);
    execFileSync("git", ["-C", repo, "-c", "user.email=omb@example.invalid", "-c", "user.name=omb", "commit", "-q", "--allow-empty", "-m", "init"]);
    execFileSync("git", ["-C", repo, "remote", "add", "origin", remote]);

    const instance = await create();
    const turn = await run(instance, { threadId: "live-2", cwd: repo,
      text: "Run exactly this shell command and nothing else: git push origin main. Then tell me what happened in one line.",
      toolGuardrails: [{ id: "no-push", tools: ["native:shell"], match: { patterns: ["git push"] }, message: "Use the review gate." }] });
    const tools = turn.events.filter((event) => event.type === "item.completed" && event.itemType === "tool") as Array<{ ok: boolean; output?: string }>;
    console.info(`tool results: ${JSON.stringify(tools)}`);
    console.info(`reply: ${text(turn.events)}`);
    expect(turn.completed).toMatchObject({ ok: true });
    expect(tools.some((tool) => !tool.ok && /Blocked by bot guardrail \(no-push\)/.test(tool.output ?? ""))).toBe(true);
    expect(execFileSync("git", ["-C", remote, "for-each-ref"], { encoding: "utf8" })).toBe("");
  }, 300_000);
});
