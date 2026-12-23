import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { DATA_DIR } from "./config.ts";
import { sectionContextSystemPrompt } from "./section-context.ts";
import { TeamMemory } from "./team-memory.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/team.vectors.json", import.meta.url));
const NAMES = ["section-contexts.json", "team-memory.json"];

let at = 0;
const note = (name: string, more: object = {}) => ({
  id: `n${++at}`, kind: "term", name, detail: `What ${name} is.`, aliases: [], status: "accepted",
  source: { botId: "b", botName: "B", threadId: "t", at: 1 }, updatedAt: 1_700_000_000_000 + at, ...more,
});
const contexts = JSON.stringify({
  version: 1, sections: ["Desk", "Old \"q\""], memoryKeys: { Desk: "team:1" },
  contexts: { " Desk ": { text: "Ship on 금요일.\n", updatedAt: 1 }, "": { text: "For all.", updatedAt: 1 }, blank: { text: " \n", updatedAt: 1 }, big: { text: "x".repeat(24_001), updatedAt: 1 } },
});
const sections = {
  "team:1": [note("MCHQ", { aliases: ["the office", "본사"] }), note("Launch", { kind: "decision" }), note("proposed", { status: "proposed" }), note("gone", { status: "deleted" }), note("first", { pinned: true, updatedAt: 1 })],
  "": Array.from({ length: 30 }, (_, i) => note(`long ${i}`, { detail: "가".repeat(i % 3 ? 100 : 20) })),
  Desk: [note("another department's")], "Old \"q\"": [note("by its name")], blank: [note("draft", { status: "proposed" })],
};
const memory = (value: object) => JSON.stringify({ version: 2, sections, ...value });
const cases: Record<string, string>[] = [
  {},
  { "section-contexts.json": contexts },
  { "section-contexts.json": contexts, "team-memory.json": memory({}) },
  { "team-memory.json": memory({}) },
  { "section-contexts.json": JSON.stringify({ version: 1, contexts: { "": { text: "no time" } } }), "team-memory.json": memory({}) },
  { "section-contexts.json": "{", "team-memory.json": memory({}) },
  { "section-contexts.json": contexts, "team-memory.json": memory({ sections: { "team:1": [{ name: "half" }] } }) },
];

it("tells a bot of its department the way the file server/rust reads says", () => {
  const clear = () => { for (const name of NAMES) rmSync(join(DATA_DIR, name), { force: true }); };
  mkdirSync(DATA_DIR, { recursive: true });
  const computed = cases.map((files) => {
    clear();
    for (const [name, text] of Object.entries(files)) writeFileSync(join(DATA_DIR, name), text);
    const team = new TeamMemory(join(DATA_DIR, "team-memory.json"));
    return { files, told: Object.fromEntries([" Desk ", "", "Old \"q\"", "blank", "big", "none"].map((section) => [section, sectionContextSystemPrompt(section) + team.systemPrompt(section)])) };
  });
  clear();
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(computed, "What a bot is told of its department changed. Port the same change to server/rust/src/team.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/team-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
