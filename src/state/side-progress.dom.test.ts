// @vitest-environment happy-dom
import { act, createElement as h } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const api = vi.hoisted(() => vi.fn());
vi.mock("./api", () => ({ api }));

import { drawProgress, resetSideProgress, useSideProgress, type ProgressMap, type SideProgress } from "./side-progress";

const about = (goal: string): ProgressMap => ({ goal, steps: [{ state: "now", text: "step" }] });
const chat = (threadId: string) => ({ botId: "bot", threadId });
let root: Root;
let shown: SideProgress | undefined;

function Panel({ threadId }: { threadId: string }) {
  shown = useSideProgress(threadId);
  return null;
}
const open = (threadId: string) => act(async () => root.render(h(Panel, { threadId })));

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  api.mockReset();
  resetSideProgress();
  root = createRoot(document.createElement("div"));
});
afterEach(async () => {
  await act(async () => root.unmount());
  vi.unstubAllGlobals();
});

it("asks for nothing on opening a chat, and once for two presses", async () => {
  await open("a");
  await open("b");
  expect(api).not.toHaveBeenCalled();
  api.mockResolvedValue(about("b"));
  await act(async () => { await Promise.all([drawProgress(chat("b"), "1"), drawProgress(chat("b"), "1")]); });
  expect(api).toHaveBeenCalledTimes(1);
  expect(shown).toMatchObject({ map: about("b"), mark: "1", asking: false });
});

it("keeps a late answer with the chat it is about", async () => {
  let answer!: (map: ProgressMap) => void;
  api.mockReturnValueOnce(new Promise((resolve) => { answer = resolve; }));
  const pressed = drawProgress(chat("a"), "1");
  await open("b");
  await act(async () => { answer(about("a")); await pressed; });
  expect(shown).toBeUndefined();
  await open("a");
  expect(shown?.map).toEqual(about("a"));
});

it("keeps the last drawing and its time when the next one fails", async () => {
  await open("a");
  api.mockResolvedValueOnce(about("a"));
  await act(() => drawProgress(chat("a"), "1"));
  const at = shown!.at;
  api.mockRejectedValueOnce(new Error("down"));
  await act(() => drawProgress(chat("a"), "2"));
  expect(shown).toEqual({ map: about("a"), mark: "1", at, asking: false, failed: true });
});
