// @vitest-environment happy-dom
import { createElement } from "react";
import { flushSync } from "react-dom";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const { api, dispatch } = vi.hoisted(() => ({ api: vi.fn(), dispatch: vi.fn() }));
vi.mock("@/state/api", () => ({ api }));
vi.mock("@/state/store-select", () => ({ useStoreDispatch: () => dispatch }));
import { speaker } from "@/lib/tts";
import type { Message } from "@/state/store";
import { explainable, ExplainReplyButton, useExplanationStops } from "./ExplainReplyButton";

let host: HTMLDivElement;
let root: Root;
let said: { text: string; lang: string; onstart?: () => void }[];
function Chat({ threadId, messageId }: { threadId: string; messageId: string }) {
  useExplanationStops(threadId);
  return createElement(ExplainReplyButton, { botId: "bot", threadId, messageId });
}
const show = (threadId: string, messageId: string) => flushSync(() => root.render(createElement(Chat, { threadId, messageId })));
const press = () => flushSync(() => host.querySelector("button")!.click());

beforeEach(() => {
  api.mockReset();
  dispatch.mockReset();
  said = [];
  vi.stubGlobal("fetch", async () => new Response("{}", { status: 503 }));
  vi.stubGlobal("SpeechSynthesisUtterance", class { lang = ""; constructor(public text: string) {} });
  vi.stubGlobal("speechSynthesis", { cancel: vi.fn(), getVoices: () => [], speak: (one: (typeof said)[number]) => { said.push(one); one.onstart?.(); } });
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(() => {
  flushSync(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

it("asks once for a reply in easier words, reads it, and falls silent when the chat is left", async () => {
  api.mockResolvedValueOnce({ text: "It **waits** longer." });
  show("t1", "m1");
  press();
  await vi.waitFor(() => expect(said).toHaveLength(1));
  expect(said[0]).toMatchObject({ text: "It waits longer.", lang: "en" });
  const [path, init] = api.mock.calls[0]!;
  expect([path, JSON.parse(init.body)]).toEqual(["/api/explain-reply", { botId: "bot", threadId: "t1", messageId: "m1", language: "en" }]);
  press();
  expect(speaker.state.status).toBe("idle");
  press();
  await vi.waitFor(() => expect(said).toHaveLength(2));
  expect(api).toHaveBeenCalledTimes(1);
  show("t2", "m2");
  expect(speaker.state.status).toBe("idle");
});

it("drops the request when the chat is left before the answer, and tells of a failure", async () => {
  let asked: AbortSignal | undefined;
  api.mockImplementationOnce((_path: string, init: { signal: AbortSignal }) => new Promise((_resolve, reject) => { asked = init.signal; asked.addEventListener("abort", () => reject(new Error("stopped"))); }));
  show("t3", "m3");
  press();
  show("t4", "m4");
  expect(asked!.aborted).toBe(true);
  await new Promise((resolve) => setTimeout(resolve));
  expect(dispatch).not.toHaveBeenCalled();
  api.mockRejectedValueOnce(new Error("down"));
  press();
  await vi.waitFor(() => expect(dispatch).toHaveBeenCalledWith({ type: "error", message: "Couldn't explain this reply. Press the speaker again." }));
  expect(said).toHaveLength(0);
});

it("is offered on a bot's finished reply only", () => {
  const message = (over: object) => ({ id: "m", role: "bot", kind: "text", ...over }) as Message;
  expect(explainable(message({}))).toBe(true);
  expect(explainable(message({ role: "user" }))).toBe(false);
  expect(explainable(message({ kind: "activity" }))).toBe(false);
  vi.stubGlobal("speechSynthesis", undefined);
  Reflect.deleteProperty(window, "speechSynthesis");
  expect(explainable(message({}))).toBe(false);
});
