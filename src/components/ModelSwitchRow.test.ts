import { expect, it } from "vitest";
import { groupTranscript } from "@/lib/activity-runs";
import type { Message } from "@/state/store";
import { modelSwitches } from "./ModelSwitchRow";

const change = { from: { instanceId: "pi", model: "x/a" }, to: { instanceId: "pi", model: "x/b" } };
const row = (id: string, more: object) => ({ id, at: 1_000, role: "bot", kind: "text", text: id, ...more }) as Message;
const step = (id: string, turnId: string) => row(id, { kind: "activity", text: undefined, turnId, tool: { name: "bash", ok: true } });
const starts = (messages: Message[]) => {
  const items = groupTranscript(messages);
  return [...modelSwitches(items).keys()].map((at) => { const item = items[at]!; return item.kind === "message" ? item.message.id : item.messages[0]!.id; });
};
const reply = row("new", { turnId: "two", turnTerminal: true, modelSwitch: change });

it("stands above the message the other model answered", () => {
  expect(starts([row("u1", { role: "user" }), row("old", { turnId: "one" }), row("u2", { role: "user" }), row("first", { turnId: "two" }), reply])).toEqual(["u2"]);
  expect(starts([row("u1", { role: "user" }), row("old", { turnId: "one" })])).toEqual([]);
});

it("stands above folded steps of a turn no message started", () => {
  expect(starts([row("old", { turnId: "one" }), step("s1", "two"), step("s2", "two"), reply])).toEqual(["s1"]);
});
