// A turn's tool menu: which MCP tools a model is shown up front and which it reaches through one tool search. The search
// takes over whenever listing everything would pass the provider's own limit or a share of the model's context; below
// both, every tool is listed. Nothing is ever left out: what is not listed is searched.
import { LISTED_CHARS_MAX } from "./mcp-directory.ts";

/** search_tools, describe_tool and call_tool. */
export const SEARCH_TOOL_COUNT = 3;
/** The listed tools past the must-have core stay within this share of the context window. */
const CONTEXT_SHARE = 0.03;
const CHARS_PER_TOKEN = 4;
const UNKNOWN_CONTEXT_WINDOW = 128_000;
/** Core servers ranked this low or lower are listed as far as the count allows, outside the share: the agents server's
 * own core and a computer the turn works on. */
const MUST_LIST_CORE = 1;

export interface MenuServer {
  name: string;
  /** Each tool's listed size in characters, in the server's own order. */
  tools: readonly number[];
  /** Listed ahead of every other server, lower first, as far as the count allows: up to MUST_LIST_CORE outside the share,
   * above it within the share. Undefined for every other server. */
  core?: number;
}

export interface MenuOptions {
  /** How many tools these servers may list in all, the search's own included; null when the provider takes any number. */
  limit: number | null;
  contextWindow?: number;
  /** Servers the bot used recently, most used first: listed ahead of the rest. */
  rank?: readonly string[];
}

export interface ToolMenu {
  /** How many of each server's tools are listed, from its first, in the order given; the rest are searched. */
  listed: number[];
  searched: boolean;
}

/** How many characters of tools past the must-have core a model with `contextWindow` tokens is shown before the search takes over. */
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

/** Core servers first, as far as the count allows and, above MUST_LIST_CORE, the context share (a core server past either
 * is listed in part; one at or below it takes none of the share); then the servers the bot used, most used first, then the smallest, each whole or not at all, while
 * they fit the count and what is left of the share. */
export function planToolMenu(servers: readonly MenuServer[], options: MenuOptions): ToolMenu {
  const countRoom = options.limit === null ? Infinity : Math.max(0, options.limit);
  const shareRoom = menuChars(options.contextWindow);
  const total = sum(servers.map((server) => server.tools.length));
  const shared = servers.filter((server) => !(server.core! <= MUST_LIST_CORE));
  if (total <= countRoom && sum(shared.map((server) => sum(server.tools))) <= shareRoom) return { listed: servers.map((server) => server.tools.length), searched: false };
  const listed = servers.map(() => 0);
  let count = countRoom - SEARCH_TOOL_COUNT;
  let chars = shareRoom;
  const indexed = servers.map((server, index) => ({ server, index }));
  for (const { server, index } of indexed.filter((entry) => entry.server.core !== undefined).sort((a, b) => a.server.core! - b.server.core! || a.index - b.index)) {
    const must = server.core! <= MUST_LIST_CORE;
    listed[index] = Math.max(0, Math.min(must ? server.tools.length : fitting(server.tools, chars), count));
    count -= listed[index]!;
    if (!must) chars -= sum(server.tools.slice(0, listed[index]));
  }
  const rank = new Map((options.rank ?? []).map((name, position) => [name, position]));
  const order = (entry: { server: MenuServer; index: number }) => rank.get(entry.server.name) ?? Infinity;
  const rest = indexed.filter((entry) => entry.server.core === undefined)
    .sort((a, b) => order(a) - order(b) || a.server.tools.length - b.server.tools.length || a.index - b.index);
  for (const { server, index } of rest) {
    const size = sum(server.tools);
    if (server.tools.length > count || size > chars) continue;
    listed[index] = server.tools.length;
    count -= server.tools.length;
    chars -= size;
  }
  return { listed, searched: servers.some((server, index) => listed[index]! < server.tools.length) };
}
