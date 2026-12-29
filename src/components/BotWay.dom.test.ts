// @vitest-environment happy-dom
import { act, createElement as h } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const api = vi.hoisted(() => vi.fn());
vi.mock("@/state/api", () => ({ api }));
vi.mock("@/state/store-select", () => ({ useStoreActions: () => ({ flushBotPatches: async () => {} }) }));

import { resetBotWay, type WayOfWorking } from "@/state/bot-way";
import type { Bot } from "@/state/store";
import { BotWay } from "./BotWay";

const way: WayOfWorking = {
  who: "Fixes bugs",
  steps: [{ text: "Reproduce", source: "1. Reproduce it" }, { text: "Fix", source: "2. Fix it" }, { text: "Check", source: "3. Check it, else fix again" }],
  jumps: [{ from: 2, to: 1, text: "It fails", source: "3. Check it, else fix again" }, { from: 0, to: null, text: "Not reproducible", source: "1. Reproduce it" }],
  rules: [{ kind: "never", text: "Push to main", source: "- never push to main" }],
  at: 1,
  working: true,
};
const bot = (patch: Partial<Bot> = {}) => ({ id: "b", name: "Fixer", soul: "1. Reproduce it", threadId: "t", ...patch }) as Bot;
let host: HTMLElement, root: Root;
const show = (shown: Bot) => act(async () => root.render(h(BotWay, { bot: shown })));
const press = (words: string) => act(async () => [...host.querySelectorAll("button")].find((button) => button.textContent!.includes(words))!.click());

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  api.mockReset().mockResolvedValue(way);
  resetBotWay();
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

it("asks only when Draw is pressed, then marks the step of this chat alone", async () => {
  await show(bot());
  expect(api).not.toHaveBeenCalled();
  await press("Draw");
  expect(api).toHaveBeenCalledWith("/api/bots/b/way-of-working", { method: "POST", body: '{"threadId":"t"}' });
  expect(host.querySelector('[aria-current="step"]')?.getAttribute("data-way-step")).toBe("2");
  expect(host.querySelector('[data-way-jump="3-2"]')).toBeTruthy();
  expect(host.querySelectorAll("[data-way-jump]")).toHaveLength(1);
  expect(host.textContent).toContain("Not reproducible → ends here");
  await show(bot({ threadId: "other" }));
  expect(host.querySelector('[aria-current="step"]')).toBeNull();
  expect(api).toHaveBeenCalledTimes(1);
});

it("opens the instructions' own line under what comes from it", async () => {
  await show(bot());
  await press("Draw");
  await press("Push to main");
  expect(host.querySelector("blockquote:not([hidden])")?.textContent).toBe("- never push to main");
});

it("says when the instructions changed, and keeps the drawing when the next one fails", async () => {
  await show(bot());
  await press("Draw");
  await show(bot({ soul: "something else" }));
  expect(host.textContent).toContain("instructions changed since");
  api.mockRejectedValueOnce(new Error("down"));
  await press("Draw");
  expect(host.textContent).toContain("Couldn't draw it");
  expect(host.textContent).toContain("Reproduce");
});

it("names no conversation in a chat that has not started, and draws nothing without instructions", async () => {
  await show(bot({ threadId: "new-chat-b" }));
  await press("Draw");
  expect(api).toHaveBeenCalledWith("/api/bots/b/way-of-working", { method: "POST", body: "{}" });
  resetBotWay();
  await show(bot({ id: "c", soul: " " }));
  expect(host.querySelector("button")).toBeNull();
  expect(host.textContent).toContain("no instructions yet");
});
