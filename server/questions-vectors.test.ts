import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { formatQuestionAnswers, questionAnswersByQuestion } from "../shared/ask-question.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/questions.vectors.json", import.meta.url));

const ask = (question: string) => ({ question, options: [] });
const lead = "The user answered your questions.\n\n";
const answers = [
  ["Which?", `${lead}Q: Which?\nA: a`], ["Which?", "  just words "], ["Which?", `${lead}Q: Other?\nA: a`], ["Which?", `${lead}Q: Which?\nA:  \n\nQ: x\nA: y`],
  ["Which?", `${lead}Q: Which?\nA: one\n\ntwo\n\nQ: Which?\nA: last`], ["Which?", `${lead}Answers (JSON):\n[["Which?","a\\nb "],["x","y"]]`],
  ["Which?", `${lead}Answers (JSON):\n[["Which?"," "]]`], ["Which?", `${lead}Answers (JSON):\nbroken`], ["두 줄?", `${lead}Q: 두 줄?\nA: 네`], ["Which?", "   "],
].map(([question, message]) => ({ question: question!, message: message!, read: questionAnswersByQuestion(message!, [ask(question!)])[question!] ?? null }));
const typed = [["Which?", "a"], ["Which?", " a\nb "], ["Two\nlines?", "a"]].map(([question, words]) => ({ question: question!, words: words!, sent: formatQuestionAnswers([ask(question!)], [[words!]]) }));

it("reads a question's answer the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify({ answers, typed }, null, 1)}\n`);
  expect({ answers, typed }, "How an answer to a question card reads changed. Port the same change to server/rust/src/questions.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/questions-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
