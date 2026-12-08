// Against the real Freehand CLI and the model service in the person's ~/.freehand. Skipped unless
// OMB_LIVE_FREEHAND=1: it spends that service's usage.
//   OMB_LIVE_FREEHAND=1 pnpm exec vitest run server/drivers/freehand.live.test.ts
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir, userInfo } from "node:os";
import { join } from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import type { ProviderInstance, RuntimeEvent, SendTurnInput } from "../contracts.ts";
import { isRuntimeEvent } from "../thread-events.ts";
import { FreehandDriver } from "./freehand.ts";
import { freehandThreadHome } from "./freehand-home.ts";

const live = process.env.OMB_LIVE_FREEHAND === "1";
const home = userInfo().homedir;
const cli = process.env.OMB_FREEHAND_CLI ?? join(home, ".local", "bin", "freehand");
const model = process.env.OMB_FREEHAND_MODEL ?? "claude/claude-haiku-5-5";

describe.skipIf(!live)("Freehand (live)", () => {
  const root = mkdtempSync(join(tmpdir(), "omb-freehand-live-"));
  const instances: ProviderInstance[] = [];
  afterAll(async () => {
    await Promise.all(instances.map((instance) => instance.dispose()));
    rmSync(root, { recursive: true, force: true });
  });

  const create = async () => {
    const instance = await FreehandDriver.create({ instanceId: "freehand", displayName: "Freehand", enabled: true,
      environment: { HOME: home }, config: FreehandDriver.decodeConfig({ cli }) });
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
    await instance.adapter.sendTurn({ cwd: root, approvalMode: "full", botId: "live-bot", model, effort: "low", ...input });
    const completed = await done;
    console.info(JSON.stringify({ thread: input.threadId, events: events.map((event) => event.type), completed }));
    return { completed, events };
  };
  const text = (events: RuntimeEvent[]) => events.filter((event) => event.type === "item.completed" && event.itemType === "assistant_text")
    .map((event) => (event as { text: string }).text).join("\n");

  it("answers one turn, then picks the same session up again after a restart", async () => {
    const instance = await create();
    expect(await instance.snapshot()).toMatchObject({ state: "available", authenticated: true });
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
    expect(tools.some((tool) => !tool.ok && /blocked by hook: Blocked by bot guardrail \(no-push\)/.test(tool.output ?? ""))).toBe(true);
    expect(execFileSync("git", ["-C", remote, "for-each-ref"], { encoding: "utf8" })).toBe("");
  }, 300_000);

  it("streams the model's reasoning as it thinks, in a session started with progress updates on", async () => {
    const instance = await create();
    const turn = await run(instance, { threadId: "live-3", effort: "medium",
      text: "Think it through step by step, then answer with one number: which is larger, 9.11 or 9.9?" });
    expect(turn.completed).toMatchObject({ ok: true });
    expect(turn.events.every(isRuntimeEvent)).toBe(true);
    const blocks = new Set(turn.events.flatMap((event) => event.type === "item.started" && event.itemType === "reasoning" ? [event.itemId] : []));
    const thoughts = turn.events.filter((event) => event.type === "content.delta" && event.streamKind === "reasoning_text");
    console.info(`reasoning: ${blocks.size} block(s), ${thoughts.length} delta(s); reply: ${text(turn.events)}`);
    expect(thoughts.length).toBeGreaterThan(0);
    expect(thoughts.every((event) => blocks.has(event.itemId))).toBe(true);
    const session = turn.events.find((event) => event.type === "session.started") as { sessionId: string };
    const home = freehandThreadHome({ instanceId: "freehand", botId: "live-bot", threadId: "live-3" });
    expect(JSON.parse(readFileSync(join(home, "sessions", session.sessionId, "config.json"), "utf8"))).toMatchObject({ progress_updates: true });
  }, 300_000);
});
