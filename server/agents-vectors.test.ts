import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { agentsToolList } from "./drivers/agents-mcp.ts";

const LIST = fileURLToPath(new URL("./rust/src/agents.json", import.meta.url));
/** The app's tools server/rust runs. */
const PORTED = ["list_bots", "coordinate_bots", "assignment_status", "handoff", "attach_file", "show_widget", "show_html", "session_search", "memory_update", "memory_log", "trigger", "trigger_info", "delete_trigger", "check_back", "wait_until", "list_waits", "cancel_wait", "skills_list", "skill_manage"];

it("lists the app's tools as the file server/rust lists them", () => {
  const tools = (agentsToolList({ OMB_BOT_ID: "b", OMB_THREAD_ID: "t", OMB_SKILL_AUTHORING_ENABLED: "1" }).available as ReadonlyArray<{ name: string }>).filter((tool) => PORTED.includes(tool.name));
  expect(tools.map((tool) => tool.name).sort()).toEqual([...PORTED].sort());
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(LIST, `${JSON.stringify(tools, null, 1)}\n`);
  expect(tools, "What an app tool takes changed. Port the same change to server/rust/src/agents.rs, then rewrite the list with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/agents-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.").toEqual(JSON.parse(readFileSync(LIST, "utf8")));
});
