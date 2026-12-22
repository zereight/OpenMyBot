import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { commandSummary, toolDetailPreview } from "./tool-summary.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/tool_text.vectors.json", import.meta.url));

const key = `sk-ant-${"a".repeat(20)}`;
const deep = (depth: number, leaf: unknown): unknown => depth ? { in: deep(depth - 1, leaf) } : leaf;

const inputs: unknown[] = [
  "", "  ", "plain", 1.5, 1e21, 0, true, null, {}, [],
  { command: `curl -H 'Authorization: Bearer ${"b".repeat(20)}' https://u:hunter2pass@example.com\r\n  export API_KEY=${key}` },
  { command: `${"x".repeat(190)} ${key}` },
  { command: "\uFEFF  ls \n\n -la  " },
  { token: "abc", Cookie: "c", api_key: "d", "x-key": "e", keys: "f", monkey: "g", nested: [{ password: 1 }] },
  { env: [{ name: "OPENAI_API_KEY", value: "abc" }, { name: "HOME", value: `token=${key}` }], omb_gate_upstream: "u" },
  { content: [{ type: "text", text: `{"error":"nope ${key}","n":2.0}` }] },
  { data: "QUJD", blob: "x", base64: 1, image: "data:image/png;base64,QUJD" },
  { list: Array.from({ length: 45 }, (_, i) => i) },
  Object.fromEntries(Array.from({ length: 45 }, (_, i) => [`f${i}`, i])),
  Array.from({ length: 40 }, () => Array.from({ length: 10 }, () => "y")),
  deep(9, "bottom"),
  deep(7, { Error: { message: "cause", secret: "s" } }),
  { errors: ["one", { token: "t" }], error: 3 },
  { long: `a${"é😀".repeat(2_500)}` },
  `{"apiKey":"abc","quoted":"\\u0041"}`,
  "{not json",
];

const computed = inputs.map((input) => ({ input, preview: toolDetailPreview(input) ?? null, summary: commandSummary(input) ?? null }));

it("writes tool calls the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(computed, "tool-summary.ts changed what is kept or masked. Port the same change to server/rust/src/tool_text.rs, then rewrite "
    + "the vectors with OMB_WRITE_VECTORS=1 pnpm exec vitest run server/tool-summary-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
