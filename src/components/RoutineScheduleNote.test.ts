import { describe, expect, it } from "vitest";
import { schedulePlace } from "./RoutineScheduleNote";

describe("where a routine runs, said where it is scheduled", () => {
  const free = { kind: "free" } as const, paid = { kind: "paid", label: "Pro", checking: false } as const;
  it("My Cloud runs it 24/7; another server, a browser or companion mode while that server runs", () => {
    expect(schedulePlace({ cloudHome: true, local: false, plan: null, ready: false, offersAllowed: true })).toEqual({ kind: "cloud" });
    expect(schedulePlace({ cloudHome: false, local: false, plan: free, ready: false, offersAllowed: true })).toEqual({ kind: "server" });
  });
  it("This computer: the note alone, whatever the plan", () => {
    const plans = [free, paid, { kind: "signed-out" }, { kind: "attention", label: "Pro" }, { kind: "unknown" }, { kind: "reauth", label: "Pro", reason: "expired" }, null] as const;
    for (const plan of plans) for (const ready of [false, true]) for (const offersAllowed of [true, false]) {
      expect(schedulePlace({ cloudHome: false, local: true, plan, ready, offersAllowed })).toEqual({ kind: "local", next: null });
    }
  });
});
