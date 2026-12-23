import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { groupGoalCoordinatorInstructions, parseGroupGoalDecision, runGoalRun } from "./group-goal-run.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/goals.vectors.json", import.meta.url));
const OPEN = "<openmaus-goal>", CLOSE = "</openmaus-goal>", ESCAPED = "<\\/openmaus-goal>";
const go = '{"status":"continue","next":"Ann","instruction":"do {this} \\"now\\"","detail":"d"}', done = '{"status":"completed","detail":"All 완료"}';

const said = [
  "no note", `Did it.\n${OPEN}${go}${CLOSE}`, `Did it.\n${OPEN}${done}${ESCAPED}`, `${OPEN}${done}${CLOSE} after`, `a ${OPEN}${go}${CLOSE} b\n${OPEN}${done}${CLOSE}`,
  `Cut.\n${OPEN}${done}`, `Cut.\n${OPEN}{"status":"comp`, `quoted ${OPEN}${done}`, `Did.\n  ${OPEN}${done} trailing`, `Did.\n${OPEN}${done}${done}${CLOSE}`, `Did.\n${OPEN}${done} fine ${CLOSE}`,
  `x${CLOSE}y`, `x${OPEN}y`, `${OPEN}${go}${OPEN}${done}${CLOSE}`, `${OPEN}{"status":"completed","detail":" "}${CLOSE}`, `${OPEN}{"status":"continue","next":"Ann"}${CLOSE}`, `${OPEN}{"status":"other","detail":"x"}${CLOSE}`,
  `${OPEN}{"status":"blocked","detail":"${"길".repeat(600)}"}${CLOSE}`, `${OPEN}{"status":"needs-input","detail":5}${CLOSE}`, `${OPEN}not json${CLOSE}`, `${OPEN}{"status":"completed",}${CLOSE}`, `${OPEN}${done}${CLOSE}${CLOSE}`, `${OPEN}${done}${ESCAPED}${CLOSE}`, "",
];

async function secondTurn(reply: string): Promise<string> {
  const words: string[] = [];
  const bot = { id: "bot-1", name: "Ann" };
  await runGoalRun({
    run: { goal: "Ship it", turnCount: 0, maxTurns: 13, finished: false }, coordinator: bot, members: [bot], solo: true, cancelled: () => words.length > 1, current: () => bot,
    step: async (_bot, _lead, instructions) => { words.push(instructions); return { ran: true, replyText: reply, outcome: "settled" }; },
    finish: () => {}, progress: () => {}, note: () => {},
  });
  return /^Harness note: (.*)$/m.exec(words[1]!)![1]!;
}

it("reads a goal's replies the way the file server/rust reads says", async () => {
  const replies = said.map((said) => {
    const { visibleText, decision } = parseGroupGoalDecision(said);
    return { said, visible: visibleText, decision: decision?.status === "continue" ? { status: decision.status, next: decision.next, instruction: decision.instruction } : decision };
  });
  const turns = [{ turn: 1, note: null }, { turn: 2, note: "Your next step: x" }, { turn: 13, note: null }].map(({ turn, note }) => ({ turn, note,
    words: groupGoalCoordinatorInstructions({ goal: "Ship it", members: [{ id: "bot-1", name: "Ann" }], turn, maxTurns: 13, remainingTurns: 13 - turn, solo: true, ...(note ? { note } : {}) }) }));
  const vectors = { replies, turns, again: await secondTurn("no note") };
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(vectors, null, 1)}\n`);
  expect(vectors, "How a goal's turn is asked for or its reply is read changed. Port the same change to server/rust/src/goals.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/goals-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
