// Resolve spawned proxies only here: esbuild inlines modules into entry bundles, so a relative path must be anchored at the server root.
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

export const SERVER_ROOT = dirname(fileURLToPath(import.meta.url));

export function resolveProxy(relative: string): string {
  const source = join(SERVER_ROOT, `${relative}.ts`);
  return existsSync(source) ? source : join(SERVER_ROOT, `${relative}.js`);
}

function rustBinary(name: string): string {
  const packaged = join(SERVER_ROOT, "..", name);
  return existsSync(packaged) ? packaged : join(SERVER_ROOT, "..", "gate", "rust", "target", "release", name);
}

export const MCP_GATE = rustBinary("omb-gate");
const HOOK_HELPER = rustBinary("omb-hook");

export function builtHookHelper(): string {
  if (!existsSync(HOOK_HELPER)) throw new Error(`The hook helper is not built (${HOOK_HELPER}). Build it: pnpm build:gate (needs Rust's cargo).`);
  return HOOK_HELPER;
}

export const SPAWNED_PROXIES = {
  harnessMcp: resolveProxy("harness-mcp-proxy"),
  localComputer: resolveProxy("local-computer-proxy"),
  containerMcp: resolveProxy("container-mcp"),
  vpsContainerMcp: resolveProxy("vps-container-mcp"),
  agents: resolveProxy("drivers/agents-proxy"),
  dweb: resolveProxy("drivers/dweb-proxy"),
  connectors: resolveProxy("connector-proxy"),
  mcpRemote: resolveProxy("mcp-remote-proxy"),
  phone: resolveProxy("drivers/phone-proxy"),
  chatgptPlanToken: resolveProxy("drivers/chatgpt-plan-token-command"),
  browserGuard: resolveProxy("hooks/omb-browser-guard"),
  piMcpExtension: resolveProxy("drivers/pi-mcp-extension"),
} as const;

// in the packaged app process.execPath is Electron — run the proxy as node
export const AGENTS_NODE_FLAG = { ELECTRON_RUN_AS_NODE: "1" };
