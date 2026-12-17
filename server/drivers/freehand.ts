// Microsoft Freehand (github.com/microsoft/FreeHand, PyPI freehand-ai 0.1.3, MIT): an agent harness whose model has one
// tool, bash. Each turn runs `freehand -p - --json` in the conversation's own FREEHAND_HOME (freehand-home.ts) and
// resumes the conversation's session with --resume. Freehand has no sandbox and no approval step (freehand/runtime/agent.py),
// so the driver runs only at Full access and checks bash through the bot's guardrails with a pre_bash hook.
import type { ChildProcessByStdio } from "node:child_process";
import { createInterface } from "node:readline";
import type { Readable, Writable } from "node:stream";
import { z } from "zod";
import { instanceEnvNames } from "../bot-box/env.ts";
import { PROVIDER_CREDENTIAL_ENV, stripControlPlaneEnv, WORKSPACE_CREDENTIAL_ENV } from "../config.ts";
import type {
  ModelCatalog, ProviderDriver, ProviderInstance, ProviderSnapshot, RuntimeEvent, RuntimeEventListener, SendTurnInput,
} from "../contracts.ts";
import { newEventId, newId } from "../contracts.ts";
import { augmentedPath } from "../env-path.ts";
import { describeSpawnFailure, execCli, killCliTree, spawnCli } from "../procs.ts";
import { SPAWNED_PROXIES } from "../proxy-paths.ts";
import { redactSecretsInText } from "../redact.ts";
import { commandSummary, toolDetailPreview } from "../tool-summary.ts";
import type { EffortLevel } from "../../shared/wire.ts";
import { NATIVE_GUARDRAILS_UNSUPPORTED } from "../../shared/tool-guardrails.ts";
import { promptHalves, selectVolatileNote, volatileSectionHashes, withContextNote } from "./prompt-split.ts";
import { toolGuardShellCommand, turnGuardrailFiles } from "./tool-guardrails-runtime.ts";
import { turnStdioMcpServers } from "./turn-mcp.ts";
import { freehandSignedIn, freehandThreadHome, userFreehandHome, userFreehandModel, writeFreehandHome } from "./freehand-home.ts";

const DRIVER_KIND = "freehand";
const MAX_TOOL_OUTPUT = 4_000;
const MAX_STDERR = 2_000;
const MODEL_LIST_TIMEOUT_MS = 20_000;
const VERSION_TIMEOUT_MS = 15_000;
const KILL_GRACE_MS = 2_000;

const FINISHED = new Set(["done", "replied"]);
const EFFORT_LEVELS: readonly EffortLevel[] = ["low", "medium", "high", "xhigh", "max"];

const configSchema = z.object({ cli: z.string().trim().min(1).default("freehand") });
type FreehandConfig = z.output<typeof configSchema>;

/** `freehand models` prints one model id per line, from the gateway or provider in the person's config.json. */
export function freehandCatalog(output: string, preferred?: string): ModelCatalog {
  const ids = [...new Set(output.split("\n").map((line) => line.trim()).filter((line) => /^\S+$/.test(line)))];
  const options = ids.map((id) => ({ id, label: id }));
  return { default: preferred && ids.includes(preferred) ? preferred : ids[0] ?? "", options };
}

/** A tool_end result ends with `[exit N, Ns]` for a command that ran; a hook's refusal has no such line. */
export function freehandToolOutput(result: unknown): { ok: boolean; output?: string } {
  const text = typeof result === "string" ? result : "";
  const output = redactSecretsInText(text.slice(0, MAX_TOOL_OUTPUT));
  return { ok: /\[exit 0, [\d.]+s\]\s*$/.test(text), ...(output ? { output } : {}) };
}

interface ActiveTurn {
  turnId: string;
  child: ChildProcessByStdio<Writable, Readable, Readable>;
  finished: boolean;
  interrupted: boolean;
}

type OpenStream = { kind: "assistant_text"; itemId: string; text: string } | { kind: "reasoning_text"; itemId: string };

interface ThreadState {
  threadId: string;
  sessionId?: string;
  volatile?: string;
  volatileSections?: Record<string, string>;
  active?: ActiveTurn;
}

export const FreehandDriver: ProviderDriver<FreehandConfig> = {
  driverKind: DRIVER_KIND,
  metadata: { displayName: "Freehand (top-tier models)", supportsMultipleInstances: true, access: "subscription" },
  models: { default: "", options: [] },
  install: {
    command: { darwin: "uv tool install freehand-ai", linux: "uv tool install freehand-ai", win32: "uv tool install freehand-ai" },
    docsUrl: "https://github.com/microsoft/FreeHand",
    signInCommand: "freehand login",
  },
  decodeConfig: (raw) => configSchema.parse(raw ?? {}),
  defaultConfig: () => configSchema.parse({}),
  async create(input): Promise<ProviderInstance> {
    const { instanceId, config } = input;
    const listeners = new Set<RuntimeEventListener>();
    const threads = new Map<string, ThreadState>();
    let catalog: ModelCatalog = FreehandDriver.models;
    let version: string | null | undefined;

    const emit = (event: Record<string, unknown> & { type: RuntimeEvent["type"]; threadId: string }) => {
      const full = { eventId: newEventId(), provider: DRIVER_KIND, providerInstanceId: instanceId, createdAt: new Date().toISOString(), ...event } as RuntimeEvent;
      for (const listener of listeners) listener(full);
    };

    const childEnv = (): NodeJS.ProcessEnv => {
      const env: Record<string, string | undefined> = { ...process.env, ...input.environment, PATH: augmentedPath() };
      for (const key of [...PROVIDER_CREDENTIAL_ENV, ...WORKSPACE_CREDENTIAL_ENV]) delete env[key];
      stripControlPlaneEnv(env);
      return env;
    };

    const userHome = () => userFreehandHome(childEnv());

    const runCli = (args: string[], env: NodeJS.ProcessEnv, timeout: number) => new Promise<string | null>((resolve) => {
      try {
        execCli(config.cli, args, { env, timeout }, (error, stdout) => resolve(error ? null : stdout));
      } catch {
        resolve(null);
      }
    });

    const refreshModels = async () => {
      const home = userHome();
      const listed = await runCli(["models"], { ...childEnv(), FREEHAND_HOME: home }, MODEL_LIST_TIMEOUT_MS);
      if (listed) catalog = freehandCatalog(listed, userFreehandModel(home));
    };

    const probeVersion = async () => {
      const output = await runCli(["--version"], childEnv(), VERSION_TIMEOUT_MS);
      return output === null ? null : /(\d+\.\d+\.\d+[\w.-]*)/.exec(output)?.[1] ?? null;
    };

    const threadOf = (threadId: string) => {
      let state = threads.get(threadId);
      if (!state) threads.set(threadId, state = { threadId });
      return state;
    };

    const finishTurn = (state: ThreadState, active: ActiveTurn, completed: { ok: boolean; stopReason?: string; cost?: number; usage?: { input: number; output: number; cachedInput?: number } }) => {
      if (active.finished) return;
      active.finished = true;
      if (state.active === active) state.active = undefined;
      emit({ type: "turn.completed", threadId: state.threadId, turnId: active.turnId, ok: completed.ok,
        ...(completed.stopReason ? { stopReason: completed.stopReason } : {}),
        ...(completed.cost === undefined ? {} : { cost: completed.cost }),
        ...(completed.usage ? { usage: completed.usage } : {}) });
    };

    const failTurn = (state: ThreadState, active: ActiveTurn, message: string, cost?: number) => {
      if (active.finished) return;
      emit({ type: "runtime.error", threadId: state.threadId, turnId: active.turnId, message: redactSecretsInText(message), terminal: true });
      finishTurn(state, active, { ok: false, stopReason: "error", ...(cost === undefined ? {} : { cost }) });
    };

    const watch = (state: ThreadState, active: ActiveTurn, turn: SendTurnInput) => {
      const { threadId } = state;
      const { turnId, child } = active;
      let stream: OpenStream | undefined;
      let counter = 0;
      const openTools: Array<{ itemId: string; name: string }> = [];
      let sawResult = false;
      let stderr = "";
      child.stderr.setEncoding("utf8");
      child.stderr.on("data", (chunk: string) => { stderr = (stderr + chunk).slice(-MAX_STDERR); });

      const endStream = () => {
        if (stream?.kind === "assistant_text") emit({ type: "item.completed", threadId, turnId, itemId: stream.itemId, itemType: "assistant_text", text: stream.text });
        stream = undefined;
      };

      const onEvent = (event: Record<string, unknown>) => {
        switch (event.type) {
          case "session": {
            if (typeof event.id !== "string") return;
            state.sessionId = event.id;
            if (event.resumed !== true) emit({ type: "session.started", threadId, turnId, sessionId: event.id, model: turn.model ?? null });
            return;
          }
          case "text":
          case "reasoning": {
            if (typeof event.delta !== "string" || !event.delta) return;
            const kind = event.type === "text" ? "assistant_text" : "reasoning_text";
            if (stream?.kind !== kind) {
              endStream();
              const itemId = `${event.type}-${counter++}`;
              stream = kind === "assistant_text" ? { kind, itemId, text: "" } : { kind, itemId };
              if (kind === "reasoning_text") emit({ type: "item.started", threadId, turnId, itemId, itemType: "reasoning" });
            }
            if (stream.kind === "assistant_text") stream.text += event.delta;
            emit({ type: "content.delta", threadId, turnId, itemId: stream.itemId, streamKind: kind, delta: event.delta });
            return;
          }
          case "tool_start": {
            endStream();
            const name = typeof event.name === "string" ? event.name : "bash";
            const args = event.args && typeof event.args === "object" ? event.args as Record<string, unknown> : undefined;
            const itemId = `tool-${counter++}`;
            openTools.push({ itemId, name });
            const summary = typeof args?.command === "string" ? commandSummary({ command: args.command }) : undefined;
            const preview = toolDetailPreview(args);
            emit({ type: "item.started", threadId, turnId, itemId, itemType: "tool", title: name,
              ...(summary ? { summary } : {}), ...(preview ? { input: preview } : {}) });
            return;
          }
          case "tool_end": {
            const index = openTools.findIndex((tool) => tool.name === event.name);
            const [tool] = openTools.splice(index < 0 ? 0 : index, 1);
            if (!tool) return;
            emit({ type: "item.completed", threadId, turnId, itemId: tool.itemId, itemType: "tool", ...freehandToolOutput(event.result) });
            return;
          }
          case "result": {
            sawResult = true;
            endStream();
            const usage = event.usage && typeof event.usage === "object" ? event.usage as Record<string, unknown> : {};
            const cost = typeof usage.cost_usd === "number" ? usage.cost_usd : undefined;
            const tokens = typeof usage.input_tokens === "number"
              ? { input: usage.input_tokens, output: Number(usage.output_tokens) || 0, ...(typeof usage.cached_tokens === "number" ? { cachedInput: usage.cached_tokens } : {}) }
              : undefined;
            if (tokens) emit({ type: "thread.token-usage.updated", threadId, turnId, ...tokens });
            if (FINISHED.has(String(event.status))) finishTurn(state, active, { ok: true, ...(cost === undefined ? {} : { cost }), ...(tokens ? { usage: tokens } : {}) });
            else failTurn(state, active, String(event.summary ?? `Freehand ended the turn with status ${String(event.status)}.`), cost);
            return;
          }
        }
      };

      const lines = createInterface({ input: child.stdout });
      lines.on("line", (line) => {
        let event: unknown;
        try { event = JSON.parse(line); } catch { return; }
        if (event && typeof event === "object") onEvent(event as Record<string, unknown>);
      });
      child.once("error", (error: NodeJS.ErrnoException) => failTurn(state, active, describeSpawnFailure(error, config.cli, turn.cwd).message));
      child.once("close", () => {
        lines.close();
        if (active.finished) return;
        endStream();
        if (active.interrupted) finishTurn(state, active, { ok: false, stopReason: "interrupted" });
        else failTurn(state, active, sawResult ? "Freehand stopped after its result." : stderr.trim() || "Freehand stopped unexpectedly. Send the message again to continue.");
      });
    };

    const adapter: ProviderInstance["adapter"] = {
      provider: DRIVER_KIND,
      capabilities: {
        sessionModelSwitch: "in-session",
        agentsMcp: true,
        customMcp: true,
        composioMcp: true,
        browserMcp: true,
        dataMcp: true,
        emailMcp: true,
        deviceMcp: true,
        effortLevels: EFFORT_LEVELS,
        strictResume: true,
      },
      async sendTurn(turn) {
        if ((turn.approvalMode ?? "full") !== "full") {
          throw new Error("Freehand runs every command without asking. Set this bot to Full access or choose another engine.");
        }
        if (turn.integrations?.localComputer) {
          throw new Error("Freehand cannot ask before controlling a computer. Choose another engine for computer control.");
        }
        const guardrails = turnGuardrailFiles(turn);
        if (guardrails.nativeRulesPath && process.platform === "win32") throw new Error(`Freehand: ${NATIVE_GUARDRAILS_UNSUPPORTED}`);
        const state = threadOf(turn.threadId);
        if (state.active && !state.active.finished) throw new Error("Freehand is still working on this thread.");

        const halves = promptHalves(turn);
        const cursor = !turn.sessionReset && typeof turn.resumeCursor === "string" ? turn.resumeCursor : undefined;
        const volatile = halves.stable === null ? "" : halves.volatile;
        const volatileNote = halves.stable === null ? "" : selectVolatileNote({ volatile, sections: turn.systemVolatileSections, previousVolatile: cursor ? state.volatile : undefined, previousSections: cursor ? state.volatileSections : undefined, mentionTurn: turn.mentionTurn, forceFull: !cursor });
        const text = volatileNote ? withContextNote(volatileNote, turn.text) : turn.text;
        const home = freehandThreadHome({ instanceId, botId: turn.botId, threadId: turn.threadId });
        const mcpServers = Object.fromEntries(turnStdioMcpServers(turn).map((server) =>
          [server.name, { command: server.command, args: server.args, env: server.env }]));
        const guardCommand = guardrails.nativeRulesPath
          ? `${process.platform === "win32" ? "" : "ELECTRON_RUN_AS_NODE=1 "}${toolGuardShellCommand(SPAWNED_PROXIES.freehandGuard, guardrails.nativeRulesPath, process.platform, process.execPath)}`
          : undefined;
        writeFreehandHome({ home, userHome: userHome(), instructions: halves.stable ?? turn.system ?? "", mcpServers, preBashHook: guardCommand });

        const model = turn.model || catalog.default;
        const args = ["-p", "-", "--json", ...(cursor ? ["--resume", cursor] : []), ...(model ? ["--model", model] : []),
          ...(turn.effort ? ["--effort", turn.effort] : [])];
        const env = { ...childEnv(), FREEHAND_HOME: home };
        const child = spawnCli(config.cli, args, {
          cwd: turn.cwd ?? process.cwd(), env, stdio: ["pipe", "pipe", "pipe"],
          box: { allowEnv: [...instanceEnvNames(input.environment, env), "FREEHAND_HOME"], rw: [home] },
        }, "bot");
        const active: ActiveTurn = { turnId: newId(), child, finished: false, interrupted: false };
        state.active = active;
        state.volatile = volatile;
        state.volatileSections = halves.stable !== null && turn.systemVolatileSections !== undefined ? volatileSectionHashes(turn.systemVolatileSections) : undefined;
        emit({ type: "turn.started", threadId: turn.threadId, turnId: active.turnId });
        watch(state, active, turn);
        child.stdin.end(text);
        return { turnId: active.turnId };
      },
      async interruptTurn(threadId) {
        const active = threads.get(threadId)?.active;
        if (!active || active.finished) return;
        active.interrupted = true;
        await killCliTree(active.child, KILL_GRACE_MS);
      },
      async respondToRequest() {
        return "unavailable";
      },
      hasSession: (threadId) => Boolean(threads.get(threadId)?.sessionId),
      async stopAll() {
        await Promise.all([...threads.values()].map((state) => adapter.interruptTurn(state.threadId)));
      },
      onEvent(listener) {
        listeners.add(listener);
        return () => listeners.delete(listener);
      },
    };

    void refreshModels();
    return {
      instanceId,
      driverKind: DRIVER_KIND,
      displayName: input.displayName,
      enabled: input.enabled,
      get models() { return catalog; },
      refreshModels,
      adapter,
      async snapshot(): Promise<ProviderSnapshot> {
        version ??= await probeVersion();
        if (version === null) {
          version = undefined;
          return { state: "unavailable", reason: "Freehand isn't installed on this computer. Run `uv tool install freehand-ai`.", authenticated: false };
        }
        if (!freehandSignedIn(userHome())) {
          return { state: "unavailable", reason: "Sign in to Freehand: run `freehand login` in a terminal.", authenticated: false, version };
        }
        return { state: "available", authenticated: true, version, account: { method: "login" } };
      },
      async dispose() {
        await adapter.stopAll();
        threads.clear();
        listeners.clear();
      },
    };
  },
};
