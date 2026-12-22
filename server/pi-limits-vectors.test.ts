import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { parseToolScope, type ToolScope } from "../shared/tool-scope.ts";
import { piToolScopeArgs } from "./drivers/pi-launch.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/limits.vectors.json", import.meta.url));

const scopes: ToolScope[] = [
  {},
  { deny: ["native:bash"] },
  { deny: ["native:*"] },
  { deny: ["native:bash", "native:bash", "native:custom_tool", "native:a,b", "mcp:agents:*"] },
  { allow: [] },
  { allow: ["native:*"] },
  { allow: ["native:read", "native:grep"] },
  { allow: ["native:read", "native:list_mcp_resources"] },
  { allow: ["native:mcp__thing"] },
  { allow: ["native:mcp__thing"], deny: ["native:mcp__thing"] },
  { allow: ["mcp:browser:*"] },
  { allow: ["native:*"], deny: ["native:edit", "native:write"] },
];

const computed = scopes.map((scope) => {
  const parsed = parseToolScope(scope);
  if (!parsed.ok) throw new Error(parsed.error);
  return { scope, read: parsed.scope, args: piToolScopeArgs(parsed.scope) };
});

it("starts a limited pi the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(computed, "How a tool selection reaches pi changed. Port the same change to server/rust/src/limits.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/pi-limits-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
