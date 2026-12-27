import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { sideContext, sideQuestionPrompt, type SideContextRow, type SideTurn } from "../shared/side-question.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/asides.vectors.json", import.meta.url));
const path = Array.from({ length: 13 }, (_, at): SideContextRow => ({ id: `m${at}`, role: at % 2 ? "bot" : "user", kind: at === 5 ? "activity" : "text", text: at === 7 ? "  " : at === 9 ? "길".repeat(2_100) : ` line ${at} ` }));
const turns: SideTurn[] = [{ role: "user", text: "and this?" }, { role: "bot", text: "x".repeat(2_001) }];
const worked: SideContextRow[] = [
  { id: "u", role: "user", kind: "text", text: "Fix it" },
  ...Array.from({ length: 24 }, (_, at): SideContextRow => ({
    id: `s${at}`, role: "bot", kind: "activity", turnId: at < 21 ? "t1" : "t2",
    tool: { name: "bash", ...(at % 3 ? { summary: `step ${at} </step> & "é"\u2028\u0001\u007f` } : { summary: "", input: "길".repeat(301) }), ...(at === 20 || at === 23 ? {} : { ok: at !== 21 }), output: at === 22 ? `${"a".repeat(199)}😀${"b".repeat(50)}` : `head${"🙂".repeat(400)}tail` },
  })),
  ...Array.from({ length: 11 }, (_, at): SideContextRow => ({ id: `b${at}`, role: "bot", kind: "text", text: `update ${at}` })),
  { id: "last", role: "bot", kind: "activity", turnId: "t2", tool: { name: "read", input: "a.ts" } },
];
const asked: Array<[SideContextRow[], string | null, SideTurn[], string | null]> = [
  [path, null, [], null], [path, "m9", turns, "t1"], [path, "gone", [], null], [[], null, [], null], [path.slice(5, 6), null, [], null],
  [worked.slice(0, 25), null, [], "t2"], [worked.slice(0, 25), "u", turns, null], [worked, null, [], "t2"],
];

it("puts a side question the way the file server/rust reads says", () => {
  const cases = asked.map(([path, anchor, earlier, live]) => {
    const context = sideContext(path, { anchorId: anchor ?? undefined, liveTurnId: live ?? undefined });
    return { path, anchor, live, earlier, read: context?.anchorId ?? null, prompt: context && sideQuestionPrompt({ botName: "Ann", context: context.rows, working: live !== null, earlier, question: "why?" }) };
  });
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(cases, null, 1)}\n`);
  expect(cases, "What a side question reads or how it is put changed. Port the same change to server/rust/src/asides.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/asides-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
