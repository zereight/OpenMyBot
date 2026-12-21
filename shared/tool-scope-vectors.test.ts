import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { allowsTool, parseToolScope } from "./tool-scope.ts";

const VECTORS = fileURLToPath(new URL("./tool-scope.vectors.json", import.meta.url));

const scopes: unknown[] = [
  {}, { allow: [] }, { allow: ["mcp:shop:*"] }, { allow: ["mcp:shop:read"] }, { allow: ["mcp:shop:*"], deny: ["mcp:shop:write"] }, { deny: ["mcp:shop:*"] },
  { allow: ["native:*"] }, { allow: ["mcp:other:read"] }, { allow: ["mcp:shop:read", "mcp:shop:read"] },
  { allow: ["mcp:agents:create_trigger"] }, { allow: ["mcp:agents:trigger"] }, { allow: ["mcp:agents:*"], deny: ["mcp:agents:manage_trigger"] },
  { allow: ["mcp:agents:session_search"] }, { allow: ["mcp:agents:*"], deny: ["mcp:agents:session_read"] }, { allow: ["mcp:agents:*"], deny: ["mcp:agents:update_html"] },
  { allow: ["mcp:agents:x_search"] }, { allow: ["mcp:agents:delete_trigger"] }, { allow: ["mcp:agents:list_triggers"] }, { allow: ["mcp:agents:create_room"] },
  { allow: ["mcp:phone:*"] }, { allow: ["mcp:phone:*"], deny: ["mcp:phone:swipe"] }, { allow: ["mcp:phone:batch"] },
];
const invalid: unknown[] = [null, [], "x", 1, { allow: null }, { allow: "mcp:shop:*" }, { allow: [1] }, { allow: ["shop:read"] }, { allow: ["mcp:Shop:read"] }, { allow: ["mcp:shop"] },
  { allow: ["mcp:shop:"] }, { allow: ["mcp:shop:re*d"] }, { allow: ["mcp:shop:a\nb"] }, { allow: ["native:"] }, { allow: [`mcp:${"s".repeat(33)}:read`] }, { other: [] },
  { allow: Array.from({ length: 257 }, (_, i) => `mcp:shop:t${i}`) }, { allow: [`mcp:shop:${"n".repeat(1024)}`] }, { deny: ["mcp:shop:   "] }];
const calls: Array<{ server: string; name: string; args?: unknown }> = [
  { server: "shop", name: "read" }, { server: "shop", name: "write" }, { server: "shop", name: "read", args: {} }, { server: "shop", name: "write", args: { a: 1 } },
  { server: "shop", name: "" }, { server: "shop", name: "re*d" }, { server: "Shop", name: "read" }, { server: "other", name: "read" },
  ...["trigger", "trigger_info", "delete_trigger", "manage_room", "session_search", "show_widget", "show_html", "x_search", "list_triggers", "list_trigger_events", "create_trigger",
    "manage_trigger", "create_room", "session_read", "update_widget", "update_html", "x_user_posts", "x_post", "x_profile", "memory_update"].flatMap((name) => [
    { server: "agents", name }, { server: "agents", name, args: {} }, { server: "agents", name, args: { action: "create" } }, { server: "agents", name, args: { action: "delete" } },
    { server: "agents", name, args: { action: "events" } }, { server: "agents", name, args: { action: "user_posts" } }, { server: "agents", name, args: { thread_id: "t1" } },
    { server: "agents", name, args: { thread_id: " " } }, { server: "agents", name, args: { message_id: 0 } }, { server: "agents", name, args: { widget_id: "w" } },
    { server: "agents", name, args: { app_id: null } }, { server: "agents", name, args: { app_id: "a" } }, { server: "agents", name, args: [] }, { server: "agents", name, args: "text" },
    { server: "agents", name, args: { changes: { action: "create" } } },
  ]),
  { server: "phone", name: "batch" }, { server: "phone", name: "tap" }, { server: "phone", name: "swipe", args: {} },
];
const computed = {
  invalid,
  scopes,
  calls,
  allowed: scopes.map((scope) => calls.map((call) => allowsTool(scope, { kind: "mcp", server: call.server, name: call.name }, call.args) ? "1" : "0").join("")),
};

it("answers the shared tool selection vectors the way the file gate/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed)}\n`);
  expect(invalid.every((scope) => !parseToolScope(scope).ok)).toBe(true);
  expect(computed, "tool-scope.ts changed what a selection allows. Port the same change to gate/rust/src/scope.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run shared/tool-scope-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
