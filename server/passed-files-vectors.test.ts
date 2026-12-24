import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { inboxFileNames, inboxSenderPart } from "./host/handoff-inbox.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/passed_files.vectors.json", import.meta.url));

const names = ["report.pdf", "Report.PDF", "보고서 최종.md", "a/b\\c.txt", "..hidden", "no extension", "x".repeat(300) + ".png", "가".repeat(120) + ".csv", "tab\tand\nline.txt", "q?<>|\"*.json", " spaced  out .txt", "...", "", "a.tar.gz", "a.tar.gz", "ﬁle(1)+@,-_.md", "trail. .txt"];
const senders = [["Ada Lovelace", "id-1"], ["시사 담당", "ABC-9"], ["  --  ", ""], ["Café №5", "x"], ["n".repeat(80), "x"]];
const computed = { names, files: inboxFileNames(names), senders: senders.map(([name, id]) => [name, id, inboxSenderPart(name!, id!)]) };

it("names a passed file the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(computed, "How a passed file is named changed. Port the same change to server/rust/src/passed_files.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/passed-files-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
