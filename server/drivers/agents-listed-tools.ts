// The agents server's tools Pi lists up front whatever the context share; the
// rest of its tools compete for the share like any other server's and are searched when it runs out.

/** Claude's always-loaded agents tools, and those five or more bots each called in a sample of real usage (2026-12). */
export const AGENTS_ALWAYS_LISTED: ReadonlySet<string> = new Set([
  "tool_result_read", "list_bots", "message_person", "create_options_card",
  "session_search", "coordinate_bots", "attach_file", "memory_update", "memory_log", "trigger_info", "assignment_status", "wait_until", "trigger",
]);

/** The agents server's tools split into those always listed and the rest, each in the server's own order. */
export function splitAgentsTools<Tool>(tools: readonly Tool[], name: (tool: Tool) => string): { listed: Tool[]; rest: Tool[] } {
  return { listed: tools.filter((tool) => AGENTS_ALWAYS_LISTED.has(name(tool))), rest: tools.filter((tool) => !AGENTS_ALWAYS_LISTED.has(name(tool))) };
}
