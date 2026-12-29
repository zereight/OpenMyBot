import { expect, it } from "vitest";
import { wayLanes } from "./way-lanes";

it("runs the shorter jump nearer the steps, and shares a lane only when two jumps do not touch", () => {
  expect(wayLanes([{ from: 5, to: 0 }, { from: 2, to: 1 }, { from: 3, to: 5 }])).toEqual([1, 0, 0]);
  expect(wayLanes([{ from: 2, to: 0 }, { from: 2, to: 4 }])).toEqual([0, 1]);
  expect(wayLanes([])).toEqual([]);
});
