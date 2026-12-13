// A turn's tool menu: which MCP tools a model is shown up front and which it reaches through one tool search. The search
// takes over whenever listing everything would pass the provider's own limit or a share of the model's context; below
// both, every tool is listed. Nothing is ever left out: what is not listed is searched.
import { LISTED_CHARS_MAX } from "./mcp-directory.ts";

/** search_tools, describe_tool and call_tool. */
export const SEARCH_TOOL_COUNT = 3;
/** The listed tools, the must-have core included, stay within this share of the context window while the core leaves room. */
const CONTEXT_SHARE = 0.03;
const CHARS_PER_TOKEN = 4;
const UNKNOWN_CONTEXT_WINDOW = 128_000;
/** Core servers ranked this low or lower are listed as far as the count allows, whatever the share, and take their size
 * out of it first: the agents server's own core and a computer the turn works on. */
const MUST_LIST_CORE = 1;
/** The part of the share the other servers keep however much of it the must-have core takes. */
const SHARE_FLOOR = 1 / 3;

export interface MenuServer {
  name: string;
  /** Each tool's listed size in characters, in the server's own order. */
  tools: readonly number[];
  /** Listed ahead of every other server, lower first, as far as the count allows: up to MUST_LIST_CORE whatever the share,
   * above it within what is left of it. Undefined for every other server. */
  core?: number;
}

export interface MenuOptions {
  /** How many tools these servers may list in all, the search's own included; null when the provider takes any number. */
  limit: number | null;
  contextWindow?: number;
  /** Tighter character ceiling for non-core listed tools, capped by `menuChars(contextWindow)`. */
  maxChars?: number;
  /** Non-core servers already listed on an earlier turn of this thread, kept in this exact order before `rank` so
   * mid-thread usage changes never reorder or evict previously listed tools and invalidate the prompt cache. */
  pinned?: readonly string[];
  /** Servers the bot used recently, most used first: listed ahead of the rest. */
  rank?: readonly string[];
}

export interface ToolMenu {
  /** How many of each server's tools are listed, from its first, in the order given; the rest are searched. */
  listed: number[];
  searched: boolean;
}

/** How many characters of tools a model with `contextWindow` tokens is shown before the search takes over. */
export function menuChars(contextWindow: number | undefined): number {
  const window = contextWindow !== undefined && Number.isFinite(contextWindow) && contextWindow > 0 ? contextWindow : UNKNOWN_CONTEXT_WINDOW;
  return Math.min(LISTED_CHARS_MAX, Math.floor(window * CONTEXT_SHARE * CHARS_PER_TOKEN));
}

const sum = (sizes: readonly number[]) => sizes.reduce((total, size) => total + size, 0);

/** How many of `tools`, from the first, fit in `chars`. */
function fitting(tools: readonly number[], chars: number): number {
  let count = 0;
  for (const size of tools) {
    if (size > chars) break;
    chars -= size;
    count++;
  }
  return count;
}

/** Core servers first, as far as the count allows and, above MUST_LIST_CORE, what is left of the share once the core at or
 * below it is taken out, never less than SHARE_FLOOR of it (a core server past either is listed in part); then the servers
 * the bot used, most used first, then the smallest, each whole or not at all, while they fit the count and that room. */
export function planToolMenu(servers: readonly MenuServer[], options: MenuOptions): ToolMenu {
  const countRoom = options.limit === null ? Infinity : Math.max(0, options.limit);
  const baseShare = menuChars(options.contextWindow);
  const shareRoom = options.maxChars !== undefined && Number.isFinite(options.maxChars) && options.maxChars >= 0
    ? Math.min(baseShare, Math.floor(options.maxChars))
    : baseShare;
  const total = sum(servers.map((server) => server.tools.length));
  const must = (server: MenuServer) => server.core! <= MUST_LIST_CORE;
  const room = Math.max(shareRoom - sum(servers.filter(must).map((server) => sum(server.tools))), Math.floor(shareRoom * SHARE_FLOOR));
  if (total <= countRoom && sum(servers.filter((server) => !must(server)).map((server) => sum(server.tools))) <= room) return { listed: servers.map((server) => server.tools.length), searched: false };
  const listed = servers.map(() => 0);
  let count = countRoom - SEARCH_TOOL_COUNT;
  let chars = room;
  const indexed = servers.map((server, index) => ({ server, index }));
  for (const { server, index } of indexed.filter((entry) => entry.server.core !== undefined).sort((a, b) => a.server.core! - b.server.core! || a.index - b.index)) {
    listed[index] = Math.max(0, Math.min(must(server) ? server.tools.length : fitting(server.tools, chars), count));
    count -= listed[index]!;
    if (!must(server)) chars -= sum(server.tools.slice(0, listed[index]));
  }
  const pinned = new Map((options.pinned ?? []).map((name, position) => [name, position]));
  const rank = new Map((options.rank ?? []).map((name, position) => [name, position]));
  const pinnedOrder = (entry: { server: MenuServer; index: number }) => pinned.get(entry.server.name) ?? Infinity;
  const rankOrder = (entry: { server: MenuServer; index: number }) => rank.get(entry.server.name) ?? Infinity;
  const rest = indexed.filter((entry) => entry.server.core === undefined)
    .sort((a, b) => pinnedOrder(a) - pinnedOrder(b) || rankOrder(a) - rankOrder(b) || a.server.tools.length - b.server.tools.length || a.index - b.index);
  for (const { server, index } of rest) {
    const size = sum(server.tools);
    if (server.tools.length > count || size > chars) continue;
    listed[index] = server.tools.length;
    count -= server.tools.length;
    chars -= size;
  }
  return { listed, searched: servers.some((server, index) => listed[index]! < server.tools.length) };
}
