import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { cleanSuggestion, lastExchange, type SuggestionRow } from "../shared/suggested-reply.ts";
import { suggestionPrompt } from "./routes/suggested-reply.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/suggestions.vectors.json", import.meta.url));

const you = (text: string, over = {}) => ({ id: "u", role: "user", kind: "text", text, ...over });
const bot = (text: string, over = {}) => ({ id: "b", role: "bot", kind: "text", text, ...over });
const long = "이 정도면 충분히 긴 답입니다 그렇죠";
const rows = [
  [], [you("hi")], [you(" hi "), bot(long)], [you("hi"), bot(long), { id: "d", role: "bot", kind: "digest", text: "" }], [you("hi"), bot("Done.")], [you("hi"), bot(long, { stoppedBy: { name: "K" } })],
  [you("hi", { automated: true }), bot(long)], [you("hi", { from: { name: "A" } }), bot(long)], [you("hi"), bot(long, { card: {} })], [you("hi"), { id: "w", role: "bot", kind: "widget", text: "w" }, bot(long)],
  [you("first"), bot("one"), you("aside", { aside: {} }), bot(long)], [you("first"), bot(long), you("next")], [you("a".repeat(2_000)), bot(`${"가 ".repeat(2_000)}끝`)], [you("hi"), bot("a b c d e f"), bot(long, { id: "c", handoff: false })], [you(" "), bot(long)],
];
const lines = ["", "NONE", "none.", "- Do it now", "2) \"Do it\"", "Suggestion: 「해 줘」", "Reply:  “go   on” ", "Here is one:", "답은：", `${"word ".repeat(15)}`, "x".repeat(121), "\n\n  next: ok\nmore", "'좋아, 그렇게 해 줘'"];
const computed = {
  rows: rows.map((one) => { const read = lastExchange(one as SuggestionRow[]); return { rows: one, read: read && { ask: read.ask, reply: read.reply, replyId: read.replyId } }; }),
  lines: lines.map((raw) => ({ raw, read: cleanSuggestion(raw) })),
  prompt: suggestionPrompt({ ask: "A", reply: "B" }),
};

it("suggests a reply where the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(JSON.parse(JSON.stringify(computed)), "When or how a reply is suggested changed. Port the same change to server/rust/src/suggestions.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/suggestions-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
