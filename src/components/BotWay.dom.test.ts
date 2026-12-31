// @vitest-environment happy-dom
import { act, createElement as h } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const api = vi.hoisted(() => vi.fn());
vi.mock("@/state/api", () => ({ api }));
vi.mock("@/state/store-select", () => ({ useStoreActions: () => ({ flushBotPatches: async () => {} }) }));

import type { Bot } from "@/state/store";
import { BotWay, type KeptWay, type WayOfWorking } from "./BotWay";

const own = (text: string) => ({ file: "", text });
const way: WayOfWorking = {
  who: "Fixes bugs",
  steps: [{ text: "Reproduce", source: own("1. Reproduce it") }, { text: "Fix", source: own("2. Fix it") }, { text: "Check", source: { file: "PLAYBOOK.md", text: "3. Check it, else fix again" } }],
  jumps: [{ from: 2, to: 1, text: "It fails", source: own("3. Check it, else fix again") }, { from: 0, to: null, text: "Not reproducible", source: own("1. Reproduce it") }],
  rules: [{ kind: "never", text: "Push to main", source: own("- never push to main") }],
  at: 1,
};
const nothing: KeptWay = { way: null, drawing: false, failed: false };
const drawn: KeptWay = { ...nothing, way, threadId: "t", drawnAt: Date.now(), changed: false };
const bot = (patch: Partial<Bot> = {}) => ({ id: "b", name: "Fixer", soul: "1. Reproduce it", threadId: "t", ...patch }) as Bot;
const posts = () => api.mock.calls.filter(([, init]) => init?.method === "POST");
let host: HTMLElement, root: Root;
const show = (shown: Bot) => act(async () => root.render(h(BotWay, { bot: shown })));
const press = (words: string) => act(async () => [...host.querySelectorAll("button")].find((button) => button.textContent!.includes(words))!.click());

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  api.mockReset().mockResolvedValue(nothing);
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("shows the kept drawing without asking an AI, and marks the step of its chat alone", async () => {
  api.mockResolvedValue(drawn);
  await show(bot());
  expect(posts()).toHaveLength(0);
  expect(host.querySelector('[aria-current="step"]')?.getAttribute("data-way-step")).toBe("2");
  expect(host.querySelector('[data-way-jump="3-2"]')).toBeTruthy();
  expect(host.querySelectorAll("[data-way-jump]")).toHaveLength(1);
  expect(host.textContent).toContain("Not reproducible → ends here");
  await show(bot({ threadId: "other" }));
  expect(host.querySelector('[aria-current="step"]')).toBeNull();
});

it("draws when pressed, keeps the old drawing meanwhile and looks until the new one is there", async () => {
  vi.useFakeTimers();
  api.mockResolvedValue(drawn);
  await show(bot());
  const next = { ...drawn, way: { ...way, who: "Fixes them better" } };
  api.mockResolvedValueOnce({ ...drawn, drawing: true }).mockResolvedValueOnce({ ...drawn, drawing: true }).mockResolvedValue(next);
  await press("Draw");
  expect(posts()).toEqual([["/api/bots/b/way-of-working", { method: "POST", body: '{"threadId":"t"}' }]]);
  expect(host.textContent).toContain("Fixes bugs");
  expect(host.querySelector<HTMLButtonElement>("button[aria-busy=true]")?.disabled).toBe(true);
  await act(() => vi.advanceTimersByTimeAsync(2_000));
  expect(host.textContent).toContain("Fixes bugs");
  await act(() => vi.advanceTimersByTimeAsync(2_000));
  expect(host.textContent).toContain("Fixes them better");
  const asked = api.mock.calls.length;
  await act(() => vi.advanceTimersByTimeAsync(10_000));
  expect(api.mock.calls).toHaveLength(asked);
});

it("opens the line something comes from, with its file when that is not the instructions", async () => {
  api.mockResolvedValue(drawn);
  await show(bot());
  await press("Push to main");
  expect(host.querySelector("blockquote:not([hidden])")?.textContent).toBe("- never push to main");
  await press("Push to main");
  await press("Check");
  expect(host.querySelector("blockquote:not([hidden])")?.textContent).toBe("PLAYBOOK.md3. Check it, else fix again");
});

it("says when what it was drawn from changed or drawing failed, and keeps the drawing", async () => {
  api.mockResolvedValue({ ...drawn, changed: true });
  await show(bot());
  expect(host.textContent).toContain("changed since");
  api.mockRejectedValueOnce(new Error("down"));
  await press("Draw");
  expect(host.textContent).toContain("Couldn't draw it");
  expect(host.textContent).toContain("Reproduce");
});

it("names no conversation in a chat that has not started, and draws nothing without instructions", async () => {
  await show(bot({ threadId: "new-chat-b" }));
  await press("Draw");
  expect(posts()[0]![1].body).toBe("{}");
  await show(bot({ soul: " " }));
  expect(host.querySelector("button")).toBeNull();
  expect(host.textContent).toContain("no instructions yet");
});
