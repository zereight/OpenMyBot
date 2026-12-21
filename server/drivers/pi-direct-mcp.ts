// In-process MCP client for OpenMyBot's own agents, harnessMcp, connected-apps and computer-bridge proxies inside Pi's extension process:
// avoids spawning up to seven Node/Electron child processes per Pi turn while invoking the exact same capability-checked
// handlers (agentsMcp / harnessMcpRequest / connectorMcp) with identical timeouts, aborts, and result conversion.
import { basename } from "node:path";

import { connectorMcp } from "../connector-mcp.ts";
import { harnessMcpRequest, parseHarnessMcpKind } from "../harness-mcp-request.ts";
import { harnessMcpTokenEnv } from "../harness-mcp-token.ts";
import { withUiExtension } from "../mcp-app-observer.ts";
import { textOnlyToolsFromEnv } from "../mcp-text-only.ts";
import { mcpContentToPiContent, type PiToolContent } from "../mcp-tool-content.ts";
import { toolLimitFromEnv } from "../tool-count-limit.ts";
import { TOOL_SCHEMA_PROFILE_ENV } from "../tool-schema-profile.ts";
import type { Json } from "./agents-client.ts";
import { agentsMcp } from "./agents-mcp.ts";
import { AGENTS_TOOL_TIMEOUT_SECONDS } from "./agents-tool-limit.ts";

export interface PiMcpServerSpec {
  command: string;
  args?: string[];
  env?: Record<string, string>;
  scope?: string;
  directory?: boolean;
  startupMs?: number;
}

export interface PiConvertedMcpResult {
  content: PiToolContent[];
  isError: boolean;
  structuredContent?: unknown;
  _meta?: Record<string, unknown>;
}

export interface PiMcpToolSpec {
  name: string;
  description?: string;
  inputSchema?: unknown;
  outputSchema?: unknown;
  annotations?: unknown;
  _meta?: unknown;
}

/** Shared contract between stdio StdioMcp and in-process DirectPiMcp inside pi-mcp-extension.ts. */
export interface PiMcpClient {
  init(advertiseUi?: boolean): Promise<void>;
  listTools(): Promise<PiMcpToolSpec[]>;
  callTool(name: string, args: unknown, signal?: AbortSignal): Promise<PiConvertedMcpResult>;
  dispose(): void;
}

const DEFAULT_STARTUP_MS = 8_000;
const TOOL_TIMEOUT_MS = AGENTS_TOOL_TIMEOUT_SECONDS * 1000;
const MAX_LIST_PAGES = 100;

/** `signal` ends when the call is cancelled, times out or the client is disposed, so a request the handler makes stops with it. */
type RpcHandler = (frame: Json, signal?: AbortSignal) => Promise<unknown | undefined>;

class DirectPiRpcRefused extends Error {}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

/** In-process JSON-RPC client for Pi's built-in OpenMyBot proxies (agents + harnessMcp). */
export class DirectPiMcp implements PiMcpClient {
  private readonly handle: RpcHandler;
  private readonly startupMs: number;
  private readonly truncateText: (text: string) => string;
  private nextId = 1;
  private disposed = false;
  /** One per call still running: disposing aborts them all, as ending a stdio server's process ends its requests. */
  private readonly inFlight = new Set<AbortController>();
  private readonly onDispose: () => void;

  /** `onDispose` ends whatever the handler started, as ending a stdio server's process ends what it started. */
  constructor(handle: RpcHandler, startupMs: number, truncateText: (text: string) => string, onDispose: () => void = () => {}) {
    this.handle = handle;
    this.startupMs = startupMs;
    this.truncateText = truncateText;
    this.onDispose = onDispose;
  }

  private async request(method: string, params: Record<string, unknown>, timeoutMs: number, signal?: AbortSignal): Promise<unknown> {
    if (this.disposed) throw new Error("MCP client disposed");
    if (signal?.aborted) throw new Error("MCP call aborted");
    const id = this.nextId++;
    const controller = new AbortController();
    this.inFlight.add(controller);
    const reply = await new Promise<unknown>((resolve, reject) => {
      let settled = false;
      const finish = (error?: Error, value?: unknown) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        signal?.removeEventListener("abort", onAbort);
        controller.signal.removeEventListener("abort", onAbort);
        this.inFlight.delete(controller);
        // A call given up on is ended, like the stdio client's notifications/cancelled.
        if (error) { controller.abort(error); reject(error); }
        else resolve(value);
      };
      const onAbort = () => finish(new Error("MCP call aborted"));
      const timer = setTimeout(() => finish(new Error(`MCP ${method} timed out`)), Math.max(1, timeoutMs));
      timer.unref();
      signal?.addEventListener("abort", onAbort, { once: true });
      controller.signal.addEventListener("abort", onAbort, { once: true });
      void this.handle({ jsonrpc: "2.0", id, method, params } as Json, controller.signal).then(
        (value) => finish(undefined, value),
        (error: unknown) => finish(error instanceof Error ? error : new Error(String(error))),
      );
    });
    if (!isRecord(reply) || reply.jsonrpc !== "2.0") throw new Error(`MCP ${method}: invalid RPC envelope`);
    if ("error" in reply && isRecord(reply.error)) {
      throw new DirectPiRpcRefused(typeof reply.error.message === "string" ? reply.error.message : `MCP error on ${method}`);
    }
    return reply.result;
  }

  async init(advertiseUi = false): Promise<void> {
    const base = { protocolVersion: "2024-11-05", capabilities: {}, clientInfo: { name: "openmausbot-pi-mcp", version: "0.1.0" } };
    if (advertiseUi) {
      try {
        await this.request("initialize", withUiExtension(base), this.startupMs);
      } catch (error) {
        if (!(error instanceof DirectPiRpcRefused)) throw error;
        await this.request("initialize", base, this.startupMs);
      }
    } else {
      await this.request("initialize", base, this.startupMs);
    }
    void this.handle({ jsonrpc: "2.0", method: "notifications/initialized", params: {} } as Json).catch(() => {});
  }

  async listTools(): Promise<PiMcpToolSpec[]> {
    const deadline = Date.now() + this.startupMs;
    const tools: PiMcpToolSpec[] = [];
    const seen = new Set<string>();
    let cursor: string | undefined;
    for (let page = 0; page < MAX_LIST_PAGES; page += 1) {
      const remaining = deadline - Date.now();
      if (remaining <= 0) throw new Error("MCP tools/list timed out");
      const result = await this.request("tools/list", cursor ? { cursor } : {}, remaining);
      if (!isRecord(result) || !Array.isArray(result.tools)) return tools;
      tools.push(...(result.tools as PiMcpToolSpec[]));
      const next = result.nextCursor;
      if (typeof next !== "string" || !next || seen.has(next)) return tools;
      seen.add(next);
      cursor = next;
    }
    return tools;
  }

  async callTool(name: string, args: unknown, signal?: AbortSignal): Promise<PiConvertedMcpResult> {
    const raw = await this.request("tools/call", { name, arguments: args ?? {} }, TOOL_TIMEOUT_MS, signal);
    const res = isRecord(raw) ? raw : {};
    const converted = mcpContentToPiContent(res.content).map((part) => (part.type === "text" ? { ...part, text: this.truncateText(part.text) } : part));
    return {
      content: converted.length ? converted : [{ type: "text", text: "" }],
      isError: res.isError === true,
      ...(res.structuredContent !== undefined ? { structuredContent: res.structuredContent } : {}),
      ...(isRecord(res._meta) ? { _meta: res._meta } : {}),
    };
  }

  dispose(): void {
    this.disposed = true;
    for (const controller of this.inFlight) controller.abort(new Error("MCP client disposed"));
    this.inFlight.clear();
    this.onDispose();
  }
}

type BridgeSetup = import("../computer-bridges.ts").BridgeSetup;

/** A bridge to a computer (mcp-bridge.ts) run in this process: frames go in as its client's lines and each request
 * waits for the line that answers it. The bridge's own modules load when the first frame arrives, so a session that
 * never uses a computer does not pay for them. */
function bridgeInProcess(setup: () => Promise<BridgeSetup>): { handle: RpcHandler; dispose(): void } {
  const waiting = new Map<string, { resolve(reply: unknown): void; reject(error: Error): void }>();
  let over: Error | null = null;
  const end = (why: string) => {
    over ??= new Error(why);
    for (const { reject } of waiting.values()) reject(over);
    waiting.clear();
  };
  let bridge: Promise<import("../mcp-bridge.ts").McpBridge | null> | null = null;
  const started = () => bridge ??= (async () => {
    const [{ createMcpBridge }, ready] = await Promise.all([import("../mcp-bridge.ts"), setup()]);
    if (!("options" in ready)) {
      end(ready.error);
      return null;
    }
    return createMcpBridge(ready.options, {
      toClient(line) {
        let frame: { id?: unknown; method?: unknown } | null = null;
        try { frame = JSON.parse(line) as { id?: unknown; method?: unknown }; } catch {}
        if (!frame || frame.method !== undefined || frame.id === undefined) return;
        const key = JSON.stringify(frame.id);
        waiting.get(key)?.resolve(frame);
        waiting.delete(key);
      },
      log: (text) => process.stderr.write(text),
      detach: () => {},
      ended: (code) => end(`The computer's connection ended (${code}).`),
      failed: () => end("The computer's connection failed."),
      abandon: () => end("The computer's connection ended."),
    });
  })();
  return {
    async handle(frame, signal) {
      const running = await started();
      if (!running || over) throw over ?? new Error("The computer's connection ended.");
      const id = (frame as { id?: unknown }).id;
      if (id === undefined) {
        running.push(`${JSON.stringify(frame)}\n`);
        return undefined;
      }
      const key = JSON.stringify(id);
      const answered = new Promise<unknown>((resolve, reject) => waiting.set(key, { resolve, reject }));
      // A call given up on is told to the driver, as the stdio client's notifications/cancelled.
      signal?.addEventListener("abort", () => {
        if (!waiting.delete(key)) return;
        running.push(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/cancelled", params: { requestId: id } })}\n`);
      }, { once: true });
      running.push(`${JSON.stringify(frame)}\n`);
      return answered;
    },
    dispose() {
      end("MCP client disposed");
      void bridge?.then((running) => running?.stop("SIGTERM"));
    },
  };
}

const AGENTS_PROXY_FILE = /^agents-proxy\.(?:ts|js|mjs)$/u;
const HARNESS_PROXY_FILE = /^harness-mcp-proxy\.(?:ts|js|mjs)$/u;
const CONNECTOR_PROXY_FILE = /^connector-proxy\.(?:ts|js|mjs)$/u;
const COMPUTER_BRIDGE_FILE = /^(local-computer-proxy|container-mcp|vps-container-mcp)\.(?:ts|js|mjs)$/u;

/** Returns an in-process DirectPiMcp client for OpenMyBot's own agents, harnessMcp and connected-apps built-in proxies, or
 * null for custom servers or test fixtures so Pi falls back to StdioMcp. A bridge to a computer (this computer, a Local
 * VM, a VPS container) is run in this process too. */
export function tryCreateDirectPiMcp(
  def: PiMcpServerSpec,
  truncateText: (text: string) => string,
): DirectPiMcp | null {
  if (def.scope === "custom") return null;
  const args = def.args ?? [];
  const env: NodeJS.ProcessEnv = { ...process.env, ...def.env };
  const startupMs = typeof def.startupMs === "number" && Number.isFinite(def.startupMs) && def.startupMs > 0 ? def.startupMs : DEFAULT_STARTUP_MS;

  // A bridge to a computer runs here, and starts the driver (or the container runtime, or ssh) itself: no Node process
  // of OpenMyBot's stands between this one and it.
  const script = args.findIndex((arg) => COMPUTER_BRIDGE_FILE.test(basename(arg)));
  if (script >= 0) {
    const kind = COMPUTER_BRIDGE_FILE.exec(basename(args[script]!))![1];
    const rest = args.slice(script + 1);
    const bridge = bridgeInProcess(async () => {
      const bridges = await import("../computer-bridges.ts");
      return kind === "local-computer-proxy" ? bridges.localComputerBridge(env)
        : kind === "container-mcp" ? bridges.containerBridge(rest, env) : bridges.vpsBridge(rest, env);
    });
    return new DirectPiMcp(bridge.handle, startupMs, truncateText, bridge.dispose);
  }
  if (def.scope === "local-computer" || !env.OMB_HARNESS_URL) return null;

  if (args.length === 1 && AGENTS_PROXY_FILE.test(basename(args[0]!))) {
    return new DirectPiMcp(agentsMcp(env), startupMs, truncateText);
  }
  if (args.length === 1 && CONNECTOR_PROXY_FILE.test(basename(args[0]!))) {
    const answer = connectorMcp(env);
    return new DirectPiMcp(async (frame, signal) => {
      let reply: unknown;
      await answer(frame, (message) => { reply = message; }, signal);
      return reply;
    }, startupMs, truncateText);
  }
  if (args.length === 2 && HARNESS_PROXY_FILE.test(basename(args[0]!))) {
    const kind = parseHarnessMcpKind(args[1]);
    if (!kind) return null;
    const connection = {
      url: env.OMB_HARNESS_URL,
      token: env[harnessMcpTokenEnv(kind)] ?? "",
      kind,
      toolLimit: toolLimitFromEnv(env),
      schemaProfile: env[TOOL_SCHEMA_PROFILE_ENV],
      textOnly: textOnlyToolsFromEnv(env),
    };
    return new DirectPiMcp((frame, signal) => harnessMcpRequest(frame, connection, signal), startupMs, truncateText);
  }
  return null;
}
