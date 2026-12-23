import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { sideContext, sideQuestionPrompt, type SideContextRow, type SideTurn } from "../shared/side-question.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/asides.vectors.json", import.meta.url));
const path = Array.from({ length: 13 }, (_, at): SideContextRow => ({ id: `m${at}`, role: at % 2 ? "bot" : "user", kind: at === 5 ? "activity" : "text", text: at === 7 ? "  " : at === 9 ? "길".repeat(2_100) : ` line ${at} ` }));
const turns: SideTurn[] = [{ role: "user", text: "and this?" }, { role: "bot", text: "x".repeat(2_001) }];
const asked: Array<[SideContextRow[], string | null, SideTurn[]]> = [[path, null, []], [path, "m9", turns], [path, "gone", []], [[], null, []], [path.slice(5, 6), null, []]];

it("puts a side question the way the file server/rust reads says", () => {
  const cases = asked.map(([path, anchor, earlier]) => {
    const context = sideContext(path, anchor ?? undefined);
    return { path, anchor, earlier, read: context?.anchorId ?? null, prompt: context && sideQuestionPrompt({ botName: "Ann", context: context.rows, earlier, question: "why?" }) };
  });
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(cases, null, 1)}\n`);
  expect(cases, "What a side question reads or how it is put changed. Port the same change to server/rust/src/asides.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/asides-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
