import { createHash } from "node:crypto";
import { chmodSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { DATA_DIR } from "./config.ts";
import { conversationAssignedSkills } from "./skill-share.ts";
import { LEARNED_SKILLS_RULE, skillsSystemPrompt } from "./skills-index.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/skills.vectors.json", import.meta.url));
const PATCH_IT = " When the person corrects or extends how such a task is done, patch that skill in the same turn.";

type Files = Record<string, string>;
const sha = (text: string) => createHash("sha256").update(text).digest("hex");
const md = (name: string, extra = "") => `---\nname: ${name}\ndescription: Does ${name}.\n${extra}---\n# ${name}\n`;
const mark = (path: string) => (path.endsWith(".sh") ? "x" : "-");
const beside = (files: Files) => ({
  files: Object.keys(files),
  filesSha256: sha(Object.entries(files).sort().map(([path, text]) => `${path}\0${mark(path)}\0${sha(text)}\n`).join("")),
});
const listed = (name: string, text: string, more: object) => ({
  name, description: `Does ${name}, "well" 한글.`, sha256: sha(text), importedAt: "2026-01-01T00:00:00.000Z", warnings: [], skippedFiles: [], ...more,
});
const own = (name: string, more: object = {}, text = md(name)) => listed(name, text, { enabled: true, source: "file", ...more });
const shared = (name: string, more: object = {}, text = md(name)) => listed(name, text, { source: "file", reviewState: "approved", ...more });
const named = (entries: Array<{ name: string }>) => JSON.stringify(Object.fromEntries(entries.map((entry) => [entry.name, entry])));

const MINE = "workspaces/b/skills", LIBRARY = "skills-library";
const learned = { source: "learn:conversation", appliedStageId: "s" };
const revision = "a".repeat(64), script = { "bin/run.sh": "echo 1\n", "notes.md": "n" };
const references = { "references/a.md": "one", "references/b-2.md": "둘" };
const referencesSha256 = sha(Object.entries(references).map(([path, text]) => `${path}\0${sha(text)}\n`).join(""));
const under = (folder: string, files: Files): Files => Object.fromEntries(Object.entries(files).map(([path, text]) => [`${folder}/${path}`, text]));

const mine: Files = {
  "skill-state/b/skills.json": JSON.stringify({
    zeta: own("zeta", learned), alpha: own("alpha", { ...learned, referencesSha256 }),
    plain: own("plain", beside(script)), off: own("off", { enabled: false }), edited: own("edited"), "edited-script": own("edited-script", beside(script)),
    "no-references": own("no-references", { referencesSha256 }), moved: own("moved", { storageRevision: revision }), "Bad Name": own("bad"),
    asked: own("asked", {}, md("asked", "disable-model-invocation: \"Yes\"\n")), gone: own("gone"),
  }),
  ...Object.fromEntries(["zeta", "alpha", "plain", "off", "edited-script", "no-references"].map((name) => [`${MINE}/${name}/SKILL.md`, md(name)])),
  ...under(`${MINE}/alpha`, references), ...under(`${MINE}/plain`, script), ...under(`${MINE}/edited-script`, { ...script, "bin/run.sh": "echo 2\n" }),
  [`${MINE}/edited/SKILL.md`]: `${md("edited")}more\n`, [`${MINE}/.revisions/${revision}/SKILL.md`]: md("moved"),
  [`${MINE}/asked/SKILL.md`]: md("asked", "disable-model-invocation: \"Yes\"\n"),
};
const library: Files = {
  [`${LIBRARY}/index.json`]: named([
    shared("everyone", { everyBot: true }), shared("left", { everyBot: true }), shared("given"), shared("not-given"), shared("later"),
    shared("department"), shared("off", { everyBot: true }), shared("disabled", { everyBot: true, reviewState: "disabled" }),
    shared("with-files", { everyBot: true, ...beside(script) }), shared("changed", { everyBot: true }),
    shared("renamed", { everyBot: true, descriptionHistory: [{ description: "Older.", until: 50 }, { description: "Old.", until: 200 }] }),
  ]),
  ...Object.fromEntries(["everyone", "left", "given", "not-given", "later", "department", "off", "disabled", "with-files", "renamed"].map((name) => [`${LIBRARY}/skills/${name}/SKILL.md`, md(name)])),
  [`${LIBRARY}/skills/changed/SKILL.md`]: "changed", ...under(`${LIBRARY}/skills/with-files`, script),
  "skill-state/b/library-opt-out.json": JSON.stringify(["left", "given"]),
  [`${LIBRARY}/shared-assignments.json`]: JSON.stringify({ b: { later: 150 } }),
  [`${LIBRARY}/department-skills.json`]: JSON.stringify({ "team:1": ["department"] }),
  "section-contexts.json": JSON.stringify({ version: 1, sections: ["Desk"], memoryKeys: { Desk: "team:1" }, contexts: {} }),
};
const bot = { id: "b", section: " Desk ", assignedSkills: ["given", "later"] };
const many = (count: number, description: string): Files => ({
  [`${LIBRARY}/index.json`]: named(Array.from({ length: count }, (_, i) => shared(`s${String(i).padStart(3, "0")}`, { everyBot: true, description }))),
  ...Object.fromEntries(Array.from({ length: count }, (_, i) => `s${String(i).padStart(3, "0")}`).map((name) => [`${LIBRARY}/skills/${name}/SKILL.md`, md(name)])),
});
const cases: Array<{ files: Files; bot: { id: string; section?: string; assignedSkills?: string[] }; library: boolean; started: number | null }> = [
  { files: {}, bot: { id: "b" }, library: true, started: null },
  { files: mine, bot, library: false, started: null },
  { files: { ...mine, ...library }, bot, library: true, started: null },
  { files: library, bot, library: true, started: 100 },
  { files: library, bot: { id: "b", section: "Elsewhere" }, library: true, started: 300 },
  { files: { ...library, [`${LIBRARY}/rename-recovery/intent.json`]: "{}" }, bot, library: true, started: null },
  { files: { ...library, [`${LIBRARY}/index.json`]: "{" }, bot, library: true, started: null },
  { files: { ...library, "skill-state/b/skills.json": "[" }, bot, library: true, started: null },
  { files: many(102, "Short."), bot: { id: "b" }, library: true, started: null },
  { files: many(40, "가".repeat(300)), bot: { id: "b" }, library: true, started: null },
];

it("lists a bot's skills the way the file server/rust reads says", () => {
  const roots = ["workspaces/b", "skill-state/b", LIBRARY, "section-contexts.json"];
  const clear = () => { for (const root of roots) rmSync(join(DATA_DIR, root), { recursive: true, force: true }); };
  const computed = cases.map((one) => {
    clear();
    for (const [path, text] of Object.entries(one.files)) {
      const file = join(DATA_DIR, path);
      mkdirSync(dirname(file), { recursive: true });
      writeFileSync(file, text);
      chmodSync(file, path.endsWith(".sh") ? 0o700 : 0o600);
    }
    const started = one.started ?? undefined;
    const assigned = one.library ? conversationAssignedSkills("b", one.bot.assignedSkills ?? [], started) : undefined;
    const told = skillsSystemPrompt(one.bot, assigned, started).replaceAll(DATA_DIR, "<data>");
    return { ...one, told: told.replace(LEARNED_SKILLS_RULE, LEARNED_SKILLS_RULE.replace(PATCH_IT, "")) };
  });
  clear();
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(LEARNED_SKILLS_RULE).toContain(PATCH_IT);
  expect(computed, "What a bot is told of its skills changed. Port the same change to server/rust/src/skills.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/skills-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
