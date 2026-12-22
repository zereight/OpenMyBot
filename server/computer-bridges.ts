// The bridges to this computer, to a Local VM and to a VPS container, each as the options its
// bridge runs with, read from a mount's arguments and environment. The descriptor and turn token travel in environment
// variables, never argv or logs.
import { homedir } from "node:os";

import { COMPUTER_HELPER_STOPPED } from "../shared/your-computer.ts";
import { cuaExecArgs } from "./container-cua-exec.ts";
import { defaultDataDir } from "./data-dir.ts";
import { augmentedPath } from "./env-path.ts";
import { HOST_FILE_TOOLS, hostFileRelay } from "./host-file-tools.ts";
import { localComputerCallQuery, localComputerRelay, localComputerResultLine } from "./local-computer-guidance.ts";
import type { BridgeOptions } from "./mcp-bridge.ts";
import { LIST_CACHE_ENV } from "./mcp-list-front.ts";
import { bridgeJournal } from "./saved-steps/journal-tap.ts";
import { vpsContainerMcpArgs, vpsDockerArgs } from "./vps-docker-args.ts";
import { ensureVpsSshMaster, prepareVpsSsh } from "./vps-ssh.ts";

/** A bridge's options, or why the mount cannot be bridged and the exit code its process ends with. */
export type BridgeSetup = { options: BridgeOptions } | { error: string; code: number };

export function localComputerBridge(env: NodeJS.ProcessEnv, platform: NodeJS.Platform = process.platform): BridgeSetup {
  const {
    OMB_CUA_COMMAND: command,
    OMB_CUA_ARGS: encodedArgs,
    OMB_CUA_PLATFORM: target,
    OMB_CONTROL_URL: url,
    OMB_CONTROL_TOKEN: token,
    OMB_COMPUTER_JOURNAL: journal,
    OMB_HOST_FILES: hostFiles,
    [LIST_CACHE_ENV]: listCache,
    ...childEnv
  } = env;

  let args: string[];
  try {
    const parsed: unknown = JSON.parse(encodedArgs ?? "");
    const endpoint = new URL(url ?? "");
    if (!command?.trim() || command.includes("\0") ||
        !Array.isArray(parsed) || !parsed.every((arg) => typeof arg === "string" && !arg.includes("\0")) ||
        !token || !["http:", "https:"].includes(endpoint.protocol) ||
        !["127.0.0.1", "localhost", "[::1]"].includes(endpoint.hostname) || endpoint.username || endpoint.password) {
      throw new Error("invalid connection");
    }
    args = parsed;
  } catch {
    return { error: "invalid local computer proxy connection", code: 2 };
  }

  const tap = bridgeJournal(journal, { url, token });
  const screenRelay = localComputerRelay(target ?? platform);
  const fileRelay = hostFiles === "1" ? hostFileRelay(homedir()) : null;
  return { options: {
    command: command!,
    args,
    env: { ...childEnv, PATH: augmentedPath() },
    settings: env,
    label: "Local Cua Driver",
    gate: { url: url!, token: token!, describe: localComputerCallQuery },
    ...(tap ? { journal: tap } : {}),
    rewriteResponse: localComputerResultLine,
    relay: fileRelay ? (call, child) => fileRelay(call) ?? screenRelay(call, child) : screenRelay,
    ...(fileRelay ? { ownTools: HOST_FILE_TOOLS } : {}),
    respawn: { stopped: COMPUTER_HELPER_STOPPED },
    ...(listCache ? { listCache } : {}),
  } };
}

// Cua Driver 0.37.0 can report an AT-SPI write as attempted when Firefox ESR leaves the field empty.
function textInputResultLine(line: string): string {
  if (!line.includes("unverifiable") && !line.includes("suspected_noop")) return line;
  let frame: { result?: { structuredContent?: { effect?: string; route?: string }; content?: Array<{ type?: string; text?: string }> } } | null;
  try {
    frame = JSON.parse(line);
  } catch {
    return line;
  }
  const result = frame?.result;
  const outcome = result?.structuredContent;
  if (outcome?.route !== "accessibility" || (outcome.effect !== "unverifiable" && outcome.effect !== "suspected_noop")) return line;
  const content = result?.content;
  if (!Array.isArray(content)) return line;
  const [first, ...rest] = content;
  if (first?.type !== "text" || typeof first.text !== "string" || !/^(?:Typed \d+ character\(s\) \(via targeted AT-SPI\)\.$|Set value of element \[)/u.test(first.text)) return line;
  const text = `${first.text} The accessibility action could not confirm that the field changed. In Firefox ESR on the Local VM this route can leave a field empty. Check the field with get_window_state before trying again. If it is unchanged, use type_text with the field's window-relative x,y and delivery_mode: foreground, or focus the field and use clipboard_write followed by Ctrl+V. Check the resulting value.`;
  return JSON.stringify({ ...frame, result: { ...result, content: [{ ...first, text }, ...rest] } });
}

/** `[runtime, container, socket]`: a stdio bridge into Cua Driver's MCP server in the Local VM. */
export function containerBridge([runtime, container, socket]: readonly (string | undefined)[], env: NodeJS.ProcessEnv): BridgeSetup {
  if (!runtime || !["docker", "podman", "container"].includes(runtime)) return { error: "invalid Local VM runtime", code: 2 };
  if (!container || !/^[a-zA-Z0-9_.-]+$/.test(container) || !socket?.startsWith("/run/user/1000/")) return { error: "invalid Local VM connection", code: 2 };

  // The who-is-driving pair rides in env, not argv, which `ps` shows to everyone; the token guards a loopback endpoint.
  const controlUrl = env.OMB_CONTROL_URL ?? "";
  const controlToken = env.OMB_CONTROL_TOKEN ?? "";
  const journal = bridgeJournal(env.OMB_COMPUTER_JOURNAL, { url: controlUrl, token: controlToken }, "vm");
  return { options: {
    command: runtime,
    args: cuaExecArgs(["mcp", "--socket", socket], { container, interactive: true }),
    env: { ...env, PATH: augmentedPath() },
    settings: env,
    label: "Cua Driver",
    rewriteResponse: textInputResultLine,
    consoleChild: true,
    // No liveness watchdog: the runtime CLI talks to a local daemon and fails fast on its own.
    ...(controlUrl && controlToken ? { gate: { url: controlUrl, token: controlToken } } : {}),
    ...(journal ? { journal } : {}),
  } };
}

/** `[alias, container]`: a stdio bridge to the Cua MCP server in a VPS container; auth is the user's SSH config and
 * agent, and nothing is stored here. */
export async function vpsBridge([alias, containerName]: readonly (string | undefined)[], env: NodeJS.ProcessEnv): Promise<BridgeSetup> {
  const sshAlias = alias ?? "";
  let args: string[];
  try {
    args = vpsContainerMcpArgs(sshAlias, containerName ?? "");
  } catch {
    return { error: "invalid VPS MCP connection", code: 2 };
  }

  // The driving pair rides in env, not argv: argv is world-readable through `ps`.
  const controlUrl = env.OMB_CONTROL_URL ?? "";
  const controlToken = env.OMB_CONTROL_TOKEN ?? "";
  const ssh = prepareVpsSsh(defaultDataDir(), augmentedPath());

  try { await ensureVpsSshMaster(ssh, sshAlias); }
  catch (error) {
    return { error: `VPS SSH initialization failed: ${error instanceof Error ? error.message : String(error)}`, code: 1 };
  }

  return { options: {
    command: "docker",
    args,
    env: { ...env, PATH: ssh.path },
    settings: env,
    label: "VPS Cua Driver",
    consoleChild: true,
    // Probe the transport, not the driver: a busy desktop mid-tool-call must never look dead.
    liveness: { command: "docker", args: vpsDockerArgs(sshAlias, ["version", "--format", "{{.Server.Version}}"]) },
    ...(controlUrl && controlToken ? { gate: { url: controlUrl, token: controlToken } } : {}),
  } };
}

/** The bridge on this process's stdio, or the reason on standard error and the exit code. */
export function runBridgeSetup(ready: BridgeSetup, run: (options: BridgeOptions) => void): void {
  if ("options" in ready) return run(ready.options);
  process.stderr.write(`${ready.error}\n`);
  process.exit(ready.code);
}
