// mini-swe-agent (github.com/SWE-agent/mini-swe-agent, PyPI mini-swe-agent 2.4.6, MIT): an agent loop whose model has one
// tool, bash. mini keeps no session, prints no progress and has no hook before a command, so each turn runs `mini` with
// OpenMyBot's own agent class: it continues the conversation's saved trajectory, prints its steps as JSON lines and
// checks every command against the bot's guardrails. Commands run without asking, so only Full access.
import type { ChildProcessByStdio } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, readFileSync } from "node:fs";
import { homedir } from "node:os";
import { delimiter, join } from "node:path";
import { createInterface } from "node:readline";
import type { Readable, Writable } from "node:stream";
import { stripVTControlCharacters } from "node:util";
import { parse as parseYaml } from "yaml";
import { z } from "zod";
import { writeFileAtomic } from "../atomic.ts";
import { instanceEnvNames } from "../bot-box/env.ts";
import { DATA_DIR, PROVIDER_CREDENTIAL_ENV, stripControlPlaneEnv, WORKSPACE_CREDENTIAL_ENV } from "../config.ts";
import type {
  ModelCatalog, ProviderDriver, ProviderInstance, ProviderSnapshot, RuntimeEvent, RuntimeEventListener, SendTurnInput,
} from "../contracts.ts";
import { newEventId, newId } from "../contracts.ts";
import { augmentedPath } from "../env-path.ts";
import { describeSpawnFailure, execCli, killCliTree, spawnCli } from "../procs.ts";
import { SERVER_ROOT, SPAWNED_PROXIES } from "../proxy-paths.ts";
import { redactSecretsInText } from "../redact.ts";
import { rebuiltSessionNotice } from "../resume-recovery.ts";
import { commandSummary, toolDetailPreview } from "../tool-summary.ts";
import { NATIVE_GUARDRAILS_UNSUPPORTED } from "../../shared/tool-guardrails.ts";
import { promptHalves, selectVolatileNote, volatileSectionHashes, withContextNote } from "./prompt-split.ts";
import { toolGuardShellCommand, turnGuardrailFiles } from "./tool-guardrails-runtime.ts";

const DRIVER_KIND = "miniSweAgent";
const DISPLAY_NAME = "mini-swe-agent";
const AGENT_DIR = join(SERVER_ROOT, "drivers", "mini-swe-agent");
export const MINI_SESSIONS_DIR = join(DATA_DIR, "providers", "mini-swe-agent");
const SESSION_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const MAX_TOOL_OUTPUT = 4_000;
const MAX_STDERR = 2_000;
const MODEL_LIST_TIMEOUT_MS = 8_000;
const VERSION_TIMEOUT_MS = 15_000;
const KILL_GRACE_MS = 2_000;

const CHAT_RULES = `## Working in this chat

You act only through the bash tool, and every reply must call it. Each command runs in a new shell in the working folder, so \`cd\` and exported variables do not carry over to the next command.

When you have the answer, write it to the person as the text of your reply and, in that same reply, call bash with exactly \`echo COMPLETE_TASK_AND_SUBMIT_FINAL_OUTPUT\` and nothing else. That ends your turn; the person's next message continues this conversation.`;

const configSchema = z.object({ cli: z.string().trim().min(1).default("mini") });
type MiniConfig = z.output<typeof configSchema>;

interface MiniModelSetup {
  modelName?: string;
  apiBase?: string;
  apiKey?: string;
}

/** Where mini keeps its `.env`: $MSWEA_GLOBAL_CONFIG_DIR, else platformdirs' user_config_dir("mini-swe-agent"). */
function miniGlobalConfigDir(env: Record<string, string | undefined>, platform: NodeJS.Platform = process.platform): string {
  if (env.MSWEA_GLOBAL_CONFIG_DIR) return env.MSWEA_GLOBAL_CONFIG_DIR;
  const home = env.HOME || homedir();
  if (platform === "darwin") return join(home, "Library", "Application Support", "mini-swe-agent");
  if (platform === "win32") return join(env.LOCALAPPDATA || join(home, "AppData", "Local"), "mini-swe-agent", "mini-swe-agent");
  return join(env.XDG_CONFIG_HOME || join(home, ".config"), "mini-swe-agent");
}

function readText(path: string): string | null {
  try {
    return readFileSync(path, "utf8");
  } catch {
    return null;
  }
}

function dotenvValues(text: string): Record<string, string> {
  return Object.fromEntries(text.split(/\r?\n/).flatMap((line) => {
    const match = /^\s*(?:export\s+)?([A-Za-z_]\w*)\s*=\s*(.*?)\s*$/.exec(line);
    if (!match) return [];
    const quoted = /^(['"])(.*)\1$/.exec(match[2]!);
    return [[match[1]!, quoted ? quoted[2]! : match[2]!]];
  }));
}

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
}

function text(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value.trim() : undefined;
}

/** The model mini runs without `-m`, and the endpoint it reaches, read the way mini reads them: the environment first,
 * then mini's own `.env`, then the YAML at MSWEA_MINI_CONFIG_PATH. */
export function miniModelSetup(env: Record<string, string | undefined>): MiniModelSetup {
  const saved = dotenvValues(readText(join(miniGlobalConfigDir(env), ".env")) ?? "");
  const setting = (name: string) => text(env[name]) ?? text(saved[name]);
  const configPath = setting("MSWEA_MINI_CONFIG_PATH");
  let model: Record<string, unknown> = {};
  try {
    model = record(record(parseYaml(configPath ? readText(configPath) ?? "" : "")).model);
  } catch {}
  const kwargs = record(model.model_kwargs);
  const modelName = text(model.model_name) ?? setting("MSWEA_MODEL_NAME");
  const apiBase = text(kwargs.api_base);
  const apiKey = text(kwargs.api_key);
  return { ...(modelName ? { modelName } : {}), ...(apiBase ? { apiBase } : {}), ...(apiKey ? { apiKey } : {}) };
}

export function miniCatalog(modelName: string | undefined, listed: readonly string[]): ModelCatalog {
  const ids = modelName && !listed.includes(modelName) ? [modelName, ...listed] : [...listed];
  return { default: modelName ?? ids[0] ?? "", options: ids.map((id) => ({ id, label: id })) };
}

async function listModels(setup: MiniModelSetup): Promise<string[]> {
  if (!setup.apiBase) return [];
  try {
    const response = await fetch(`${setup.apiBase.replace(/\/+$/, "")}/models`, {
      headers: setup.apiKey ? { authorization: `Bearer ${setup.apiKey}` } : {}, redirect: "error",
      signal: AbortSignal.timeout(MODEL_LIST_TIMEOUT_MS),
    });
    if (!response.ok) return [];
    const rows = z.object({ data: z.array(z.object({ id: z.string() }).passthrough()) }).parse(await response.json()).data;
    return [...new Set(rows.map((row) => row.id))];
  } catch {
    return [];
  }
}

export function miniTrajectoryPath(sessionId: string): string {
  return join(MINI_SESSIONS_DIR, `${sessionId}.traj.json`);
}

interface ActiveTurn {
  turnId: string;
  child: ChildProcessByStdio<Writable, Readable, Readable>;
  finished: boolean;
  interrupted: boolean;
}

interface ThreadState {
  threadId: string;
  sessionId?: string;
  volatile?: string;
  volatileSections?: Record<string, string>;
  active?: ActiveTurn;
}

export const MiniSweAgentDriver: ProviderDriver<MiniConfig> = {
  driverKind: DRIVER_KIND,
  metadata: { displayName: DISPLAY_NAME, supportsMultipleInstances: true, access: "custom" },
  models: { default: "", options: [] },
  install: {
    command: { darwin: "uv tool install mini-swe-agent", linux: "uv tool install mini-swe-agent", win32: "uv tool install mini-swe-agent" },
    docsUrl: "https://mini-swe-agent.com/latest/quickstart/",
    signInCommand: "mini-extra config setup",
  },
  decodeConfig: (raw) => configSchema.parse(raw ?? {}),
  defaultConfig: () => configSchema.parse({}),
  async create(input): Promise<ProviderInstance> {
    const { instanceId, config } = input;
    const listeners = new Set<RuntimeEventListener>();
    const threads = new Map<string, ThreadState>();
    let catalog: ModelCatalog = MiniSweAgentDriver.models;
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

    const refreshModels = async () => {
      const setup = miniModelSetup(childEnv());
      catalog = miniCatalog(setup.modelName, await listModels(setup));
    };

    const probeVersion = () => new Promise<string | null>((resolve) => {
      try {
        execCli(config.cli, ["--help"], { env: childEnv(), timeout: VERSION_TIMEOUT_MS }, (error, stdout) =>
          resolve(error ? null : /version (\d+(?:\.\d+)*[\w-]*)/.exec(stripVTControlCharacters(stdout))?.[1] ?? null));
      } catch {
        resolve(null);
      }
    });

    const threadOf = (threadId: string) => {
      let state = threads.get(threadId);
      if (!state) threads.set(threadId, state = { threadId });
      return state;
    };

    const finishTurn = (state: ThreadState, active: ActiveTurn, completed: { ok: boolean; stopReason?: string; cost?: number; usage?: { input: number; output: number } }) => {
      if (active.finished) return;
      active.finished = true;
      if (state.active === active) state.active = undefined;
      emit({ type: "turn.completed", threadId: state.threadId, turnId: active.turnId, ok: completed.ok,
        ...(completed.stopReason ? { stopReason: completed.stopReason } : {}),
        ...(completed.cost ? { cost: completed.cost } : {}),
        ...(completed.usage ? { usage: completed.usage } : {}) });
    };

    const failTurn = (state: ThreadState, active: ActiveTurn, message: string, cost?: number) => {
      if (active.finished) return;
      emit({ type: "runtime.error", threadId: state.threadId, turnId: active.turnId, message: redactSecretsInText(message), terminal: true });
      finishTurn(state, active, { ok: false, stopReason: "error", cost });
    };

    const watch = (state: ThreadState, active: ActiveTurn, turn: SendTurnInput) => {
      const { threadId } = state;
      const { turnId, child } = active;
      const openTools = new Map<string, string>();
      const usage = { input: 0, output: 0 };
      let cost = 0;
      let counter = 0;
      let stderr = "";
      child.stderr.setEncoding("utf8");
      child.stderr.on("data", (chunk: string) => { stderr = (stderr + chunk).slice(-MAX_STDERR); });

      const say = (value: string) => {
        const itemId = `reply-${counter++}`;
        emit({ type: "content.delta", threadId, turnId, itemId, streamKind: "assistant_text", delta: value });
        emit({ type: "item.completed", threadId, turnId, itemId, itemType: "assistant_text", text: value });
      };

      const onEvent = (event: Record<string, unknown>) => {
        switch (event.type) {
          case "assistant": {
            if (typeof event.cost === "number") cost += event.cost;
            if (typeof event.input_tokens === "number") {
              const output = Number(event.output_tokens) || 0;
              usage.input += event.input_tokens;
              usage.output += output;
              emit({ type: "thread.token-usage.updated", threadId, turnId, ...usage, contextTokens: event.input_tokens + output });
            }
            const reply = text(event.text);
            if (reply) say(reply);
            return;
          }
          case "tool_start": {
            if (typeof event.command !== "string") return;
            const itemId = `tool-${counter++}`;
            openTools.set(String(event.id), itemId);
            const summary = commandSummary({ command: event.command });
            const preview = toolDetailPreview({ command: event.command });
            emit({ type: "item.started", threadId, turnId, itemId, itemType: "tool", title: "bash",
              ...(summary ? { summary } : {}), ...(preview ? { input: preview } : {}) });
            return;
          }
          case "tool_end": {
            const itemId = openTools.get(String(event.id));
            if (!itemId) return;
            openTools.delete(String(event.id));
            const output = redactSecretsInText(String(event.output ?? "").slice(0, MAX_TOOL_OUTPUT));
            emit({ type: "item.completed", threadId, turnId, itemId, itemType: "tool", ok: event.returncode === 0, ...(output ? { output } : {}) });
            return;
          }
          case "exit": {
            const submission = text(event.submission);
            if (submission) say(submission);
            if (event.status === "Submitted") finishTurn(state, active, { ok: true, cost, ...(usage.input ? { usage } : {}) });
            else failTurn(state, active, text(event.error) ?? `${DISPLAY_NAME} stopped: ${String(event.status)}.`, cost);
            return;
          }
        }
      };

      const lines = createInterface({ input: child.stdout });
      lines.on("line", (line) => {
        if (!line.startsWith("{")) return;
        let event: unknown;
        try { event = JSON.parse(line); } catch { return; }
        if (event && typeof event === "object") onEvent(event as Record<string, unknown>);
      });
      child.once("error", (error: NodeJS.ErrnoException) => failTurn(state, active, describeSpawnFailure(error, config.cli, turn.cwd).message));
      child.once("close", () => {
        lines.close();
        if (active.finished) return;
        if (active.interrupted) finishTurn(state, active, { ok: false, stopReason: "interrupted", cost });
        // prompt_toolkit says this on stderr whenever mini starts without a terminal.
        else failTurn(state, active, stripVTControlCharacters(stderr).replace(/^Warning: Input is not a terminal \(fd=0\)\.\n?/m, "").trim()
          || `${DISPLAY_NAME} stopped unexpectedly. Send the message again to continue.`, cost);
      });
    };

    const sessionFor = (turn: SendTurnInput) => {
      const cursor = !turn.sessionReset && typeof turn.resumeCursor === "string" ? turn.resumeCursor : undefined;
      if (cursor && SESSION_ID.test(cursor) && existsSync(miniTrajectoryPath(cursor))) {
        return { sessionId: cursor, resume: miniTrajectoryPath(cursor), text: turn.text, rebuilt: false };
      }
      const rebuilt = cursor !== undefined;
      return { sessionId: randomUUID(), resume: null, text: rebuilt && turn.recoveryText?.trim() ? turn.recoveryText : turn.text, rebuilt };
    };

    const adapter: ProviderInstance["adapter"] = {
      provider: DRIVER_KIND,
      capabilities: { sessionModelSwitch: "in-session", strictResume: true },
      async sendTurn(turn) {
        if ((turn.approvalMode ?? "full") !== "full") {
          throw new Error(`${DISPLAY_NAME} runs every command without asking. Set this bot to Full access or choose another engine.`);
        }
        if (turn.integrations?.localComputer) {
          throw new Error(`${DISPLAY_NAME} cannot ask before controlling a computer. Choose another engine for computer control.`);
        }
        const guardrails = turnGuardrailFiles(turn);
        if (guardrails.nativeRulesPath && process.platform === "win32") throw new Error(`${DISPLAY_NAME}: ${NATIVE_GUARDRAILS_UNSUPPORTED}`);
        const state = threadOf(turn.threadId);
        if (state.active && !state.active.finished) throw new Error(`${DISPLAY_NAME} is still working on this thread.`);

        const session = sessionFor(turn);
        const halves = promptHalves(turn);
        const volatile = halves.stable === null ? "" : halves.volatile;
        const volatileNote = halves.stable === null ? "" : selectVolatileNote({ volatile, sections: turn.systemVolatileSections, previousVolatile: session.resume ? state.volatile : undefined, previousSections: session.resume ? state.volatileSections : undefined, mentionTurn: turn.mentionTurn, forceFull: !session.resume });
        const task = volatileNote ? withContextNote(volatileNote, session.text) : session.text;
        const guard = guardrails.nativeRulesPath
          ? `ELECTRON_RUN_AS_NODE=1 ${toolGuardShellCommand(SPAWNED_PROXIES.freehandGuard, guardrails.nativeRulesPath, process.platform, process.execPath)}`
          : null;
        mkdirSync(MINI_SESSIONS_DIR, { recursive: true, mode: 0o700 });
        const turnFile = join(MINI_SESSIONS_DIR, `${session.sessionId}.turn.json`);
        writeFileAtomic(turnFile, JSON.stringify({
          system: [halves.stable ?? turn.system ?? "", CHAT_RULES].filter(Boolean).join("\n\n"), task, resume: session.resume, guard,
        }), { mode: 0o600 });

        const model = turn.model || catalog.default;
        const args = ["--agent-class", "omb_mini_agent.OmbMiniAgent", "--exit-immediately", "--yolo",
          ...(model ? ["--model", model] : []), "--output", miniTrajectoryPath(session.sessionId), "--task", turnFile];
        const base = childEnv();
        const env = { ...base, MSWEA_CONFIGURED: "true", MSWEA_SILENT_STARTUP: "1", PYTHONDONTWRITEBYTECODE: "1",
          MSWEA_COST_TRACKING: base.MSWEA_COST_TRACKING ?? "ignore_errors",
          PYTHONPATH: base.PYTHONPATH ? `${AGENT_DIR}${delimiter}${base.PYTHONPATH}` : AGENT_DIR };
        const child = spawnCli(config.cli, args, {
          cwd: turn.cwd ?? process.cwd(), env, stdio: ["pipe", "pipe", "pipe"],
          box: { allowEnv: [...instanceEnvNames(input.environment, env), "MSWEA_CONFIGURED", "MSWEA_SILENT_STARTUP", "MSWEA_COST_TRACKING", "PYTHONDONTWRITEBYTECODE", "PYTHONPATH"], rw: [MINI_SESSIONS_DIR] },
        }, "bot");
        const active: ActiveTurn = { turnId: newId(), child, finished: false, interrupted: false };
        state.active = active;
        state.volatile = volatile;
        state.volatileSections = halves.stable !== null && turn.systemVolatileSections !== undefined ? volatileSectionHashes(turn.systemVolatileSections) : undefined;
        state.sessionId = session.sessionId;
        emit({ type: "turn.started", threadId: turn.threadId, turnId: active.turnId });
        if (!session.resume) {
          emit({ type: "session.started", threadId: turn.threadId, turnId: active.turnId, sessionId: session.sessionId, model: model || null,
            ...(session.rebuilt ? { rebuilt: true } : {}) });
        }
        if (session.rebuilt) emit({ type: "runtime.notice", threadId: turn.threadId, turnId: active.turnId, message: rebuiltSessionNotice(DISPLAY_NAME) });
        watch(state, active, turn);
        child.stdin.end();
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
          return { state: "unavailable", reason: "mini-swe-agent isn't installed on this computer. Run `uv tool install mini-swe-agent`.", authenticated: false };
        }
        const setup = miniModelSetup(childEnv());
        if (!setup.modelName && !setup.apiBase) {
          return { state: "unavailable", reason: "Choose a model for mini-swe-agent: run `mini-extra config setup` in a terminal.", authenticated: false, version };
        }
        return { state: "available", authenticated: true, version };
      },
      async dispose() {
        await adapter.stopAll();
        threads.clear();
        listeners.clear();
      },
    };
  },
};
