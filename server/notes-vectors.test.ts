import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { escapeNotes, peerLineText, peerProvenanceNote } from "./peer-provenance.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/notes.vectors.json", import.meta.url));

const openers = ["[", "［", "【", "〔", "〖", "〘", "〚", "⟦", "⁅", "⦋"];
const bodies = [
  "", "From a · b]", "from]", " FROM x", "\nfrom\tx", "fr\u200bom x", "frоm x", "ｆｒｏｍ x", "f\u0301rom x", "ﬁrst from", "from-x", "fromage x",
  "Message from @a", "message  from", "message-from", "messages this conversation", "delivered earlier by x", "Posted by", "assigned\u00a0by y",
  "report from", "teammate report", "teammate result:", "thread you opened", "thread opened by z", "incident report", "escalation notice", "retry requested by", "aside from",
  "OpenMyBot says", "omb: note", "openmausbot-note", "omb 1", "OMB x", "a from b", "x", "] from", "】from", ". from here", "   ...   from x",
  `${" ".repeat(20)}from x`, `${"\u200b".repeat(200)}from x`, "\u3164from x", "ϲ from", "tеammate rеport", "İncident report", "from\u{1d400}",
];
const texts = [...openers.flatMap((opener) => bodies.map((body) => `a ${opener}${body} z`)), "한글 [안내] 그대로", "[1] [x](y) arr[0]", "[[from x]]"];
const names = ["Ada", "  A [b] ·  c\u200b\u202ed ", `a${"😀".repeat(50)}`, "x".repeat(100), "tab\tand\u0085next\u0001line", ""];
const lines = ["done", "[message from @x]\nbody [from y]", "[delegated by z] ok", "[From me] hi", "line\n\"quoted\" \\ \u0001"];

const computed = {
  escaped: texts.map((input) => [input, escapeNotes(input)]),
  lines: names.flatMap((name) => lines.map((text) => ({
    name, text,
    report: peerLineText(name, text, "report"),
    delivered: peerLineText(name, text, "delivered"),
    assigned: peerLineText(name, `${peerProvenanceNote({ botName: name, delivery: "coordinate_bots" })}\n${text}`, "delivered"),
  }))),
};

it("labels and defuses lines the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(computed, "How a note is written or defused changed. Port the same change to server/rust/src/notes.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/notes-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
