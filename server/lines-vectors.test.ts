import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { summarize } from "./notify.ts";
import { ROUTINE_LINE } from "./routine-lines.ts";

const file = (path: string) => fileURLToPath(new URL(path, import.meta.url));
const LINES = file("./rust/src/lines.json"), NOTICES = file("./rust/src/notices.vectors.json"), RUNS = file("./rust/src/routine_lines.json"), LOCALES = file("../src/locales/");
/** The lines server/rust/src writes. */
const KEYS = ["server.notify.done", "server.notify.question", "server.notify.routineFailed", "server.notify.wait", "server.runs.didNotFinish", "server.runs.didNotFinishWhy", "server.runs.partlyDoneWhy", "server.runs.recovered",
  "server.runs.card.line", "server.runs.state.missed", "server.runs.state.failed", "server.teammates.sent",
  "server.teammates.goalCoordinating", ...["working", "completed", "needsInput", "blocked", "limitReached", "stopped", "failed"].map((state) => `server.teammates.goal.${state}`),
  "chat.notice.goalRetry", "chat.notice.part.providerFailed", "chat.notice.goalWaiting", "chat.notice.goalWorking",
  "server.checkBack.pending", "server.checkBack.started", "server.checkBack.cancelled", "server.checkBack.failed"];

const packs = () => Object.fromEntries(readdirSync(LOCALES).filter((name) => /^[a-z-]+\.json$/.test(name) && name !== "source-hashes.json").sort().map((name) => {
  const pack = JSON.parse(readFileSync(`${LOCALES}${name}`, "utf8")) as Record<string, string>;
  return [name.slice(0, -5), Object.fromEntries(KEYS.filter((key) => pack[key] !== undefined).map((key) => [key, pack[key]]))];
}));
const notices = () => ["**TL;DR:** done, see [the PR](https://x.dev/a_(b)) and `npm run a_b`.", "# Title\n\n- one\n- [x] two\n1. three\n\n> quoted\n\n---\n| a | b |\n|---|---|\n| 1 | 2 |",
  "before\n```ts\nconst a = 1;\n```\nafter", "snake_case_name and _em_ and 2 * 3 * 4 and ***both*** ~~gone~~", "\\*kept\\* <b>bold</b><br>line <https://a.b/c>", "![shot](a.png) ![x][y] [z][w]\n[w]: http://a",
  "   ", `${"긴 문장입니다 ".repeat(30)}끝`, "Report\n======\nBody ``a ` b`` end"].map((text) => ({ text, line: summarize(text) }));

it("words the lines server/rust writes as the app's language packs do", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") {
    writeFileSync(LINES, `${JSON.stringify(packs(), null, 1)}\n`);
    writeFileSync(RUNS, `${JSON.stringify(ROUTINE_LINE, null, 1)}\n`);
    writeFileSync(NOTICES, `${JSON.stringify(notices(), null, 1)}\n`);
  }
  const how = "The words of a line, or how a banner is cut, changed. Port a changed cut to server/rust/src/notifications.rs, then rewrite the files with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/lines-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.";
  expect(packs(), how).toEqual(JSON.parse(readFileSync(LINES, "utf8")));
  expect(ROUTINE_LINE, how).toEqual(JSON.parse(readFileSync(RUNS, "utf8")));
  expect(notices(), how).toEqual(JSON.parse(readFileSync(NOTICES, "utf8")));
});
