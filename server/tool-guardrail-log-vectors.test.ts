import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import type { ToolGuardrailObservation } from "../shared/tool-guardrails.ts";
import { guardrailLogFile, observationExcerpt, recordGuardrailObservations } from "./tool-guardrail-log.ts";

const VECTORS = fileURLToPath(new URL("./tool-guardrail-log.vectors.json", import.meta.url));

const x = (count: number) => "x".repeat(count);
const at = (text: string, needle: string): ToolGuardrailObservation => ({ ruleId: "watch", text, index: text.indexOf(needle) });
const pem = `-----BEGIN PRIVATE KEY-----\nMIIE${x(40)}\n-----END PRIVATE KEY-----`;

const observations: ToolGuardrailObservation[] = [
  { ruleId: "watch", text: "", index: 0 },
  { ruleId: "watch", text: "git push origin main", index: 0 },
  at("git push origin main", "push"),
  at(`${x(300)} push ${x(300)}`, "push"),
  at(`${x(79)} push ${x(300)}`, "push"),
  at(`${x(81)} push`, "push"),
  at(`${x(100)} token=abcdefgh1234 ${x(60)} push ${x(60)} password=hunter2hunter2 ${x(100)}`, "push"),
  at(`curl -H 'Authorization: Bearer ${x(40)}' https://example.test/push`, "push"),
  at(`curl -H 'Authorization: Bearer ${x(20)}push${x(20)}' https://example.test`, "push"),
  at(`token=abcdpushefgh then ${x(120)}`, "push"),
  at(`${x(90)} ${pem} ${x(90)}`, "MIIE"),
  at(`${x(90)} ${pem} push ${x(90)}`, "push"),
  at(`${x(70)} https://user:hunter2@example.test/push ${x(90)}`, "push"),
  at(`${"😀".repeat(40)}push${"😀".repeat(40)}`, "push"),
  at(`${"😀".repeat(60)}push${"😀".repeat(60)}`, "push"),
  at(`한글 ${x(76)}push é${x(77)}끝 ${x(20)}`, "push"),
  at(`a\u0000b push ${x(100)}`, "push"),
  { ruleId: "watch", text: "short", index: 99 },
];

const times = [0, 1, 999, 951_782_400_000, 951_868_799_999, 1_709_164_800_000, 1_735_689_599_999, 1_735_689_600_000, 1_798_000_000_001, 4_102_444_800_000, 4_107_542_400_000, 253_402_300_799_999,
  ...Array.from({ length: 40 }, (_, index) => 1_000_000_000_000 + index * 26_297_460_123)];

const records = [
  { ms: 1_735_689_599_999, botId: "fixture", server: "shop", name: "read", blockedBy: null, observed: observations.slice(2, 4) },
  { ms: 1_735_689_600_000, botId: "bot \"x\"\n\u2028é😀\u0001\\", server: "agents", name: "use_tool", blockedBy: "delegate-pr", observed: [{ ...observations[6]!, ruleId: "watch \"all\"" }] },
];

function written(record: typeof records[number]): string {
  const dir = mkdtempSync(join(tmpdir(), "guardrail-log-vectors-"));
  try {
    const when = new Date(record.ms);
    recordGuardrailObservations({ botId: record.botId, dir }, { kind: "mcp", server: record.server, name: record.name },
      record.blockedBy === null ? { blocked: false, observed: record.observed } : { blocked: true, ruleId: record.blockedBy, message: "m", reason: "m", observed: record.observed }, when);
    return readFileSync(guardrailLogFile(dir, when), "utf8");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

const computed = {
  excerpts: observations.map((observation) => ({ text: observation.text, index: observation.index, excerpt: observationExcerpt(observation) })),
  times: times.map((ms) => ({ ms, iso: new Date(ms).toISOString() })),
  records: records.map((record) => ({ ...record, written: written(record) })),
};

it("writes the shared observations the way the file gate/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(computed, "tool-guardrail-log.ts changed what a log-mode rule records. Port the same change to gate/rust/src/guardrail_log.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/tool-guardrail-log-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
