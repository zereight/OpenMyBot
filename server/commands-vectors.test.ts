import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { skillCalls, skillCommandTurnText } from "../shared/skill-command.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/commands.vectors.json", import.meta.url));

const files = { deslop: "/s/deslop/SKILL.md", "n-whys": "/s/\"q\"/SKILL.md", drawio: "/s/한글/SKILL.md" };
const texts = [
  "/deslop", "/deslop this file", "  /deslop.  now", "/deslop, then", "/unknown thing", "/goal ship", "/Users/a/b.txt look", "//", "hi",
  "please /n-whys and /drawio it", "/deslop /drawio", "/deslop and /deslop", "see `/deslop` and /drawio", "```\n/deslop\n```\n/drawio!", "```\n/deslop",
  "    /deslop\n/drawio", "a/deslop https://x/drawio", "`` /deslop ` /drawio `` x", "` open\n\n/deslop ` y", "~~~ js\n/deslop\n~~~~\n/n-whys", "/deslop\n\n여러 줄\n요청", "mail me@x.io /drawio?", "/Deslop", "/deslop-", "/-deslop",
];
const cases = texts.map((text) => ({ text, called: skillCalls(text, text, true), read: skillCommandTurnText(text, new Map(Object.entries(files)), text, true) }));

it("reads a typed skill the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify({ files, cases }, null, 1)}\n`);
  expect({ files, cases }, "How a typed /skill reads changed. Port the same change to server/rust/src/commands.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/commands-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
