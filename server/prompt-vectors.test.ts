import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { soulSystemPrompt } from "./bot-folder.ts";
import { PROVENANCE_PROMPT } from "./provenance-label.ts";
import { installedPlaybookInstructions } from "./installed-playbooks.ts";
import { replyHabitsPrompt } from "./reply-habits.ts";
import { botPersona, userProfileSystemPrompt } from "./system-prompt.ts";
import { turnClockLine } from "./turn-clock.ts";
import { ensureWorkspace, memoryNotesPrompt, memoryRulesPrompt, workspaceDir, workspaceLocationsPrompt } from "./workspace.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/prompt.vectors.json", import.meta.url));
const SEEDS = fileURLToPath(new URL("./rust/src/memory_seeds.json", import.meta.url));

const texts = ["", "  \n ", "Be brief.", "﻿ 한국어로 \"짧게\"\n\t답한다 😀 \u0001 ", "a\\b"];

const playbooks = [
  { key: "a", name: "Safe \"q\"", summary: "s", triggers: ["draft reply", "Draft a reply"], instructions: "Never send." },
  { key: "b", name: "Long", summary: "s", triggers: ["long one"], instructions: "가".repeat(23_995) },
  { key: "c", name: "Brief", summary: "s", triggers: ["decision brief"], instructions: "Separate facts." },
];
const entry = (date: string, text: string) => `- ${date} · from chat "x" · ${text}`;
const topic = (header: string) => `---\n${header}\n---\nbody\n`;
const folders: Record<string, string>[] = [
  {},
  { "MEMORY.md": "  \n\n" },
  { "MEMORY.md": "# Memory\n\nThe person likes tea.\n" },
  { "MEMORY.md": [
    "# Memory", entry("2026-01-01", "gone · until 2000-01-01"), "  its second line", "```", "fenced", "```", "kept after",
    entry("2026-01-02", "stays · until 2999-01-01"), entry("2026-01-03", "~~struck · until 2000-01-01~~"),
    entry("2026-01-04", "quoted · until 2000-01-01 in the middle"), entry("2026-01-05", "old · until 2000-01-01 · updated 2000-01-01"), "",
  ].join("\r\n") },
  { "MEMORY.md": Array.from({ length: 205 }, (_, i) => `line ${i}`).join("\n") + "\n" },
  { "MEMORY.md": `x${"가".repeat(9_000)}` },
  {
    "memory/archive.md": "old\n",
    "memory/zeta.md": topic('title: "Zeta \\"q\\""\ndescription: \'it\'\'s\'\naliases: [one, "two", one]'),
    "memory/alpha.md": "# Alpha heading\n\ntext\n",
    "memory/fix-build.md": topic("title: Build\nsymptom: the   build\tfails\naliases:\n  - ci\n  - build"),
    "memory/beta.md": "\n## Lead\n" + topic("description: under a heading\ntags: a, b"),
    "memory/메모.md": topic("title: 메모\ndescription:\naliases: 별칭, 다른 이름"),
    "memory/.hidden.md": "no",
    "memory/notes.txt": "no",
  },
  Object.fromEntries([["MEMORY.md", "kept\n"], ...Array.from({ length: 45 }, (_, i) => [`memory/t${String(i).padStart(2, "0")}.md`, topic(`title: Topic ${i}`)])]),
  Object.fromEntries(Array.from({ length: 12 }, (_, i) => [`memory/f${String(i).padStart(2, "0")}.md`, topic(`symptom: ${"s".repeat(150)}`)])),
];

it("writes what a bot is told the way the files server/rust reads say", () => {
  const seeds = ["en", "pt-br", "es", "ko", "zh-tw"].map((language) => {
    const id = `seed-${language}`;
    ensureWorkspace(id, language);
    const seed = readFileSync(join(workspaceDir(id), "MEMORY.md"), "utf8");
    rmSync(workspaceDir(id), { recursive: true });
    return seed;
  });
  const bots = [{ name: "A" }, { name: "B \"q\"", title: "T", description: "D" }, { name: "Maus", defaultBot: {} }, { name: "M", title: "", description: "", defaultBot: {} }];
  const shared = workspaceDir("loc"), others = join(dirname(dirname(shared)), "task-workspaces", "loc");
  const locations = [["/some/where \"x\"", undefined], ["/p", "/p 한글"]].map(([cwd, project]) => ({
    cwd, project: project ?? null, shared: "/data/workspaces/loc", others: "/data/task-workspaces/loc",
    told: workspaceLocationsPrompt("loc", cwd, project, { attachFile: false }).replace(JSON.stringify(shared), '"/data/workspaces/loc"').replace(JSON.stringify(others), '"/data/task-workspaces/loc"'),
  }));
  const computed = {
    personas: bots.map((bot) => ({ bot, persona: botPersona(bot) })),
    locations,
    speaking: PROVENANCE_PROMPT,
    packaged: { playbooks },
    playbooks: ["Please draft a REPLY, now", "decision-brief + draft reply + long one", "nothing", "a draftreply", "보고 draft reply 한글", ""]
      .map((text) => ({ text, told: installedPlaybookInstructions(text, playbooks) })),
    habits: replyHabitsPrompt(false),
    keeping: memoryRulesPrompt("loc", { managedWrites: true, fileTools: true }).replaceAll(shared, "/data/workspaces/loc"),
    clocks: [["Asia/Seoul", 1_797_900_000_000], ["America/St_Johns", 1_797_979_140_000], ["Asia/Kathmandu", 1_783_000_000_000], ["UTC", 0]].map(([zone, at]) => ({
      zone, at, told: turnClockLine(at as number, zone as string).replace(/\([^()]*(UTC[^()]*)\)\.$/, "($1)."),
    })),
    texts: texts.map((input) => ({ input, soul: soulSystemPrompt(input), about: userProfileSystemPrompt({ aboutMe: input }) })),
    folders: [...folders, ...seeds.map((seed) => ({ "MEMORY.md": seed }))].map((files, at) => {
      const id = `vector-${at}`;
      const folder = workspaceDir(id);
      mkdirSync(join(folder, "memory"), { recursive: true });
      for (const [name, text] of Object.entries(files)) {
        mkdirSync(dirname(join(folder, name)), { recursive: true });
        writeFileSync(join(folder, name), text);
      }
      const notes = memoryNotesPrompt(id, { fileTools: true }).replace(JSON.stringify(folder), '"<folder>"');
      rmSync(folder, { recursive: true });
      return { files, notes };
    }),
  };
  if (process.env.OMB_WRITE_VECTORS === "1") {
    writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
    writeFileSync(SEEDS, `${JSON.stringify(seeds, null, 1)}\n`);
  }
  const why = "What a bot is told changed. Port the same change to server/rust/src/prompt.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/prompt-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.";
  expect(seeds, why).toEqual(JSON.parse(readFileSync(SEEDS, "utf8")));
  expect(computed, why).toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
