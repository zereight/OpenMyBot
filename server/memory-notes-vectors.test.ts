import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { passageMatcher } from "./memory-entries.ts";
import { withoutMentions } from "./memory-forget.ts";
import { editMemoryText, type MemoryUpdate } from "./workspace.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/memory_notes.vectors.json", import.meta.url));

const now = new Date(2026, 4, 4, 9, 5);
const notes = ["# Notes", "- 2026-01-02 · from chat \"Trip\" · likes tea · until 2026-09-01", "- 2026-01-03 · code:", "```", "- 2026-01-03 · not one", "```", "- plain line", "* star", "loose words",
  "- 2026-01-04 · ~~gone~~ · superseded 2026-02-01", "  more of it", "- 2026-01-05 · 고양이 이름은 나비다 · updated 2026-02-02", "- "].join("\n");
const edits: MemoryUpdate[] = [
  { action: "append", text: "- one\n  two   three" }, { action: "append", text: "x · until 2027-01-01", until: "2026-06-01" }, { action: "append", text: "see\n```\na\n```" },
  ...["likes tea", " · from chat \"Trip\" · likes tea · until 2026-09-01", "고양이 이름은 나비다", "plain line", "star", "loose words", "- 2026-01-04 · ~~gone~~ · superseded 2026-02-01\n", "- 2026-01-05", "a", "nothing like it", "* star\nloose", "~~gone~~"].flatMap((oldText): MemoryUpdate[] => [
    { action: "remove", oldText }, { action: "replace", oldText, text: "- 2026-03-03 · from x · new  words" }, { action: "supersede", oldText, text: "new\nfact", until: "2026-08-08" },
  ]),
];
const passages = ["나비", "TEA", "te", "plain line", "“star”", "not one", "loose  WORDS", "loos", "trip", "gone more", "note"];
const topic = "---\ntitle: tea\n---\n# Tea\n1. tea ~~time~~\n\ntea\nteapot\n- 2026-02-02 · tea's ready\n  and tea\nend";

const computed = {
  edits: [notes, `${notes}\n`, "", topic].flatMap((current) => edits.map((edit) => {
    const read = editMemoryText(current, edit, { now, source: "chat \"A · B\"  c" });
    return { current, ...edit, source: "chat \"A · B\"  c", read: read.ok ? { next: read.next, entry: read.entry ?? null } : { error: read.error } };
  })),
  forgets: [notes, topic].flatMap((current) => passages.map((passage) => {
    const names = passageMatcher(passage), read = names && withoutMentions(current, names);
    return { current, passage, read: read && [read.text, read.removed] };
  })),
};

it("changes a bot's notes the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(JSON.parse(JSON.stringify(computed)), "How memory_update changes a note changed. Port the same change to server/rust/src/memory_notes.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/memory-notes-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
