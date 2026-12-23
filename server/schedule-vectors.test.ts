import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { passedOccurrences } from "./routine-catch-up.ts";
import { latestIntervalOccurrence } from "./routine-intervals.ts";
import { cleanSchedule, nextOccurrence, type RoutineScheduleInput } from "./routine-schedules.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/schedule.vectors.json", import.meta.url));

const at = (iso: string) => Date.parse(iso);
const anchor = at("2026-12-01T01:17:05.436Z");
const cron = (expression: string, timeZone = "Asia/Seoul") => ({ type: "cron", expression, timeZone });
const winter = "2026-12-22T23:10:00.000Z", spring = "2026-03-07T12:00:00.000Z", autumn = "2026-10-31T12:00:00.000Z";
const asked: Array<[unknown, string, number?]> = [
  [{ type: "once", at: at("2027-01-01T00:00:00Z") }, winter], [{ type: "once", at: "x" }, winter],
  [{ type: "daily", time: "11:30", weekdays: [1, 2, 3, 4, 5] }, winter], [{ type: "daily", time: "02:00", weekdays: [] }, winter], [{ type: "daily", time: "9:00" }, winter],
  [{ type: "interval", everyMinutes: 30, anchorAt: anchor }, winter], [{ type: "interval", everyMinutes: 30, anchorAt: anchor, window: { start: "10:30", end: "19:00" } }, winter],
  [{ type: "interval", everyMinutes: 10, anchorAt: anchor, weekdays: [5, 1], window: { start: "10:30", end: "19:00" } }, winter],
  [{ type: "interval", everyMinutes: 5, anchorAt: anchor, endsAt: at("2026-12-22T23:22:00Z") }, winter], [{ type: "interval", everyMinutes: 1440, anchorAt: at("2027-02-01T00:00:00Z") }, winter],
  [{ type: "interval", everyMinutes: 4, anchorAt: 0 }, winter], [{ type: "interval", everyMinutes: 60, anchorAt: 0, window: { start: "10:00", end: "10:30" } }, winter],
  [{ type: "interval", everyMinutes: 60, anchorAt: 0, weekdays: [1, 1] }, winter], [{ type: "interval", everyMinutes: 60, anchorAt: 0, weekdays: [0, 1, 2, 3, 4, 5, 6] }, winter],
  ...["0 11 * * 1-5", "*/7 9-17 * * *", "0 9 L * *", "0 9 * * MON#2", "0 9 * * 5L", "0 9 1,15 * MON", "0 9 15W * *", "0 0 29 2 *", "0 9 ? JAN-MAR sun", "30 6 * * 7", "5,35 */6 1-7/2 * *",
    "0 9 30 2 *", "61 * * * *", "5/10 * * * *", "0 9 * *", "@daily", "0 9 * * 5-1", "0 9 1 * +MON"].map((rule): [unknown, string] => [cron(rule), winter]),
  [cron("30 2 * * *", "America/New_York"), spring], [cron("30 1 * * *", "America/New_York"), autumn], [cron("*/30 1-3 * * *", "Europe/Berlin"), "2026-10-24T12:00:00Z"],
  [cron("0 9 * * *", "Mars/Base"), winter], [cron("0 9 * * *", "+09:00"), winter], [{ ...cron("0 9 * * *"), endsAt: 1 }, winter], [{ type: "sometimes" }, winter],
];

const zone = Intl.DateTimeFormat().resolvedOptions().timeZone;
const cases = () => asked.map(([schedule, from]) => {
  const after = at(from), now = after + 9 * 24 * 3_600_000, type = (schedule as { type: string }).type, local = type === "daily" || type === "interval";
  try {
    const kept = cleanSchedule(schedule as RoutineScheduleInput, after), runs: number[] = [];
    for (let next = nextOccurrence(kept, after); next !== null && runs.length < 6; next = nextOccurrence(kept, next)) runs.push(next);
    const passed = runs.length ? passedOccurrences(kept, runs[0]!, now) : null;
    return { schedule, after, now, local, kept, runs, ...(kept.type === "interval" ? { latest: latestIntervalOccurrence(kept, now) } : {}), ...(passed ? { passed: [passed.latest, passed.count] } : {}) };
  } catch (error) {
    return { schedule, after, now, local, refused: (error as Error).message };
  }
});

it("times a routine the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify({ zone, cases: cases() }, null, 1)}\n`);
  const kept = JSON.parse(readFileSync(VECTORS, "utf8")) as { zone: string; cases: ReturnType<typeof cases> };
  const here = <T extends { local: boolean }>(all: T[]) => zone === kept.zone ? all : all.filter((one) => !one.local);
  expect(JSON.parse(JSON.stringify(here(cases()))), "When a routine runs changed. Port the same change to server/rust/src/schedule.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/schedule-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.").toEqual(here(kept.cases));
});
