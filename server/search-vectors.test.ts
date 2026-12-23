import { readFileSync, writeFileSync } from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { searchMessagesInDatabase } from "./message-search-query.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/search.vectors.json", import.meta.url));
const long = "가나다 😀 ".repeat(40);
const asked = [["Rust", "a rust b RUST"], [" two  words ", "x two  words y"], ["끝", `${long}끝`], ["mid", `${long}MID${long}`], ["i̇", "xİy İ"], ["😀", long], ["100%", "it is 100% done"], ["a_b", "axb a_b"],
  ["line two", "line one\nline two\n\nline three"], ["end", `${"x".repeat(59)}😀end`], ["start", `start${"x".repeat(89)}😀 tail`], ["ß", "Straße STRASSE"], ["tab\there", "a tab\there"]].map(([query, text]) => ({ asked: query!, text: text! }));

it("cuts a hit out of a message the way the file server/rust reads says", () => {
  const cases = asked.map(({ asked, text }) => {
    const database = new DatabaseSync(":memory:");
    database.exec("CREATE TABLE messages (thread_id TEXT, id TEXT, at INTEGER, role TEXT, kind TEXT, text TEXT, json TEXT)");
    database.prepare("INSERT INTO messages VALUES ('t', 'm', 1, 'user', 'text', ?, '{}')").run(text);
    const [hit] = searchMessagesInDatabase(database, asked);
    database.close();
    return { asked, text, hit: hit && { snippet: hit.snippet, start: hit.matchStart, length: hit.matchLength } };
  });
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(cases, null, 1)}\n`);
  expect(cases, "How a search hit is cut out changed. Port the same change to server/rust/src/search.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/search-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
