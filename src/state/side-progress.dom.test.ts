// @vitest-environment happy-dom
import { act, createElement as h } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const api = vi.hoisted(() => vi.fn());
vi.mock("./api", async (original) => ({ ...await original<typeof import("./api")>(), api }));

import { ApiError } from "./api";
import { PROGRESS_EVERY_MS, PROGRESS_SETTLE_MS, resetSideProgress, useSideProgress } from "./side-progress";

let root: Root;
let shown: string | null | undefined;
let failed: boolean | undefined;
let page: DocumentVisibilityState;

function Panel({ threadId, mark, working }: { threadId: string; mark: string; working: boolean }) {
  const note = useSideProgress({ botId: "bot", threadId }, mark, working);
  shown = note?.text;
  failed = note?.failed;
  return null;
}
const draw = (threadId: string, mark: string, working: boolean) => act(async () => root.render(h(Panel, { threadId, mark, working })));
const pass = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  page = "visible";
  vi.spyOn(document, "visibilityState", "get").mockImplementation(() => page);
  api.mockReset();
  api.mockImplementation(async () => ({ text: `note ${api.mock.calls.length}` }));
  resetSideProgress();
  root = createRoot(document.createElement("div"));
});
afterEach(async () => {
  await act(async () => root.unmount());
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("tells once on opening, at most every 30 seconds while work goes on, and soon after it ends", async () => {
  await draw("a", "1", true);
  await pass(PROGRESS_SETTLE_MS);
  expect(shown).toBe("note 1");
  await pass(PROGRESS_EVERY_MS * 3);
  expect(api).toHaveBeenCalledTimes(1);
  for (let step = 2; step < 12; step++) { await draw("a", String(step), true); await pass(1_000); }
  expect(api).toHaveBeenCalledTimes(2);
  await draw("a", "13", true);
  await pass(PROGRESS_EVERY_MS / 3);
  expect(api).toHaveBeenCalledTimes(2);
  await draw("a", "13", false);
  await pass(PROGRESS_SETTLE_MS);
  expect(shown).toBe("note 3");
  await pass(PROGRESS_EVERY_MS * 3);
  expect(api).toHaveBeenCalledTimes(3);
});

it("asks nothing while the window is hidden", async () => {
  page = "hidden";
  await draw("a", "1", true);
  await pass(PROGRESS_EVERY_MS * 2);
  expect(api).not.toHaveBeenCalled();
  page = "visible";
  await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
  await pass(PROGRESS_SETTLE_MS);
  expect(shown).toBe("note 1");
});

it("keeps a late answer with the chat it is about, and clicking through chats costs nothing", async () => {
  let answer!: (value: { text: string }) => void;
  api.mockReturnValueOnce(new Promise((resolve) => { answer = resolve; }));
  await draw("a", "1", false);
  await pass(PROGRESS_SETTLE_MS);
  await draw("b", "1", false);
  await act(async () => answer({ text: "about a" }));
  expect(shown).toBeUndefined();
  await draw("a", "1", false);
  expect(shown).toBe("about a");
  await pass(PROGRESS_EVERY_MS);
  expect(api).toHaveBeenCalledTimes(1);
});

it("tells the end when the work ended while a note was being written, here or in another window", async () => {
  let answer!: (value: { text: string }) => void;
  api.mockReturnValueOnce(new Promise((resolve) => { answer = resolve; }));
  await draw("a", "1", true);
  await pass(PROGRESS_SETTLE_MS);
  await draw("a", "2", false);
  await act(async () => answer({ text: "working" }));
  api.mockResolvedValueOnce({ text: "working", busy: true });
  await pass(PROGRESS_SETTLE_MS);
  expect(shown).toBe("working");
  await pass(PROGRESS_SETTLE_MS);
  expect(shown).toBe("note 3");
});

it("keeps the last note when one fails, and waits for the chat to move on", async () => {
  await draw("a", "1", false);
  await pass(PROGRESS_SETTLE_MS);
  api.mockRejectedValueOnce(new Error("down"));
  await draw("a", "2", false);
  await pass(PROGRESS_EVERY_MS);
  expect(shown).toBe("note 1");
  expect(api).toHaveBeenCalledTimes(2);
});

it("fails only where a note could have been written, not on a server without them", async () => {
  api.mockRejectedValueOnce(new ApiError("no such route", 405));
  await draw("a", "1", false);
  await pass(PROGRESS_SETTLE_MS);
  expect([shown, failed]).toEqual([null, false]);
  api.mockRejectedValueOnce(new ApiError("no answer", 502));
  await draw("a", "2", false);
  await pass(PROGRESS_SETTLE_MS);
  expect([shown, failed]).toEqual([null, true]);
});
