import { describe, expect, it } from "vitest";
import { AGENTS_ALWAYS_LISTED, splitAgentsTools } from "./agents-listed-tools.ts";
import { CLAUDE_ALWAYS_LOADED_TOOL_NAMES } from "./agents-claude-defer.ts";

describe("the agents tools always listed", () => {
  it("keeps the tools a bot reaches for every day, and Claude's always-loaded ones", () => {
    for (const name of ["session_search", "coordinate_bots", "attach_file", "memory_update", "memory_log", "assignment_status", "wait_until", "trigger", "trigger_info"]) {
      expect(AGENTS_ALWAYS_LISTED.has(name)).toBe(true);
    }
    for (const name of CLAUDE_ALWAYS_LOADED_TOOL_NAMES) expect(AGENTS_ALWAYS_LISTED.has(name)).toBe(true);
    expect(AGENTS_ALWAYS_LISTED.size).toBe(13);
  });

  it("splits a catalog into those and the rest, each in the server's own order", () => {
    const tools = ["create_bot", "session_search", "list_models", "attach_file"].map((name) => ({ name }));
    expect(splitAgentsTools(tools, (tool) => tool.name)).toEqual({
      listed: [{ name: "session_search" }, { name: "attach_file" }],
      rest: [{ name: "create_bot" }, { name: "list_models" }],
    });
  });
});
