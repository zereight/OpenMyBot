// @vitest-environment happy-dom
import { createElement } from "react";
import { flushSync } from "react-dom";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const { api, store } = vi.hoisted(() => ({
  api: vi.fn(),
  store: { dispatch: vi.fn(), state: { config: { features: { work: false } }, groups: [], bots: [{ id: "mira", name: "Mira", color: "blue", threadId: "main", tasks: [{ threadId: "main" }, { threadId: "login" }] }] } },
}));
vi.mock("@/state/api", async (original) => ({ ApiError: (await original<typeof import("@/state/api")>()).ApiError, api }));
vi.mock("@/state/store", async (original) => ({ ...await original<object>(), useStore: () => store }));
vi.mock("./BesidePanel", () => ({ BesidePanel: ({ note, actions, children }: { note: string; actions: unknown; children: unknown }) => createElement("aside", null, note, actions as never, children as never) }));
import { ChangesPanel, patchLines } from "./ChangesPanel";
import { getDraft, setDraft } from "@/lib/drafts";
import { fileCommentsFor, reattachFileComments, setFileCommentStatus, takePointedChips } from "@/lib/pointed-chips";
import type { Bot } from "@/state/store";
import { speaker } from "@/lib/tts";
import { ApiError } from "@/state/api";

let host: HTMLDivElement;
let root: Root;
const show = (threadId: string) => flushSync(() => root.render(createElement(ChangesPanel, { bot: { id: "bot", threadId, messages: [] } as unknown as Bot })));
const press = (name: string) => flushSync(() => [...host.querySelectorAll("button")].find((button) => (button.getAttribute("aria-label") ?? button.textContent)!.includes(name))!.click());
const repo = { path: "/w/app", name: "app", branch: "feat/x", against: "origin/main", merged: false, more: 2, hidden: 741, files: [{ path: "src/a.ts", state: "changed", added: 3, removed: 1 }, { path: "b.png", state: "added", added: null, removed: null }] };

beforeEach(() => {
  api.mockReset();
  store.state.config.features.work = false;
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(() => {
  flushSync(() => root.unmount());
  host.remove();
});

it("reads the changes when it opens and when asked, and a file's lines when that file opens", async () => {
  api.mockResolvedValue({ repos: [repo], checkouts: 1 });
  show("t1");
  await vi.waitFor(() => expect(host.textContent).toContain("a.ts"));
  expect(host.textContent).toContain("Files different from origin/main: 4");
  expect(host.textContent).toContain("+3 −1");
  expect(host.textContent).toContain("New files in hidden folders, left out: 741");
  expect(api).toHaveBeenCalledTimes(1);
  api.mockResolvedValueOnce({ patch: "diff --git a/x b/x\n@@ -1,2 +7,2 @@ fn\n same\n-old\n+new\n", whole: false });
  press("a.ts");
  await vi.waitFor(() => expect(host.querySelector('[data-line="added"]')?.textContent).toBe("+new"));
  expect(api.mock.calls[1]![0]).toBe("/api/threads/t1/changes/file?repo=%2Fw%2Fapp&path=src%2Fa.ts");
  expect(host.textContent).toContain("Line 7");
  expect(host.textContent).toContain("Only the start is shown");
  api.mockRejectedValueOnce(new Error("down"));
  press("Read again");
  await vi.waitFor(() => expect(host.querySelector('[role="alert"]')).not.toBeNull());
  expect(host.textContent).toContain("a.ts");
});

it("writes the request in the message box, once and before what is there, and sends nothing", async () => {
  api.mockResolvedValue({ repos: [repo, { ...repo, path: "/w/two", branch: "main" }, { ...repo, path: "/w/three", against: null }, { ...repo, path: "/w/four", merged: true }], checkouts: 4 });
  show("t3");
  await vi.waitFor(() => expect(host.querySelectorAll("section")).toHaveLength(4));
  const ask = (at: number) => [...host.querySelectorAll("section")[at]!.querySelectorAll("button")].find((button) => button.textContent!.includes("Ask for a pull request"));
  const draft = () => getDraft(localStorage, "bot:bot:t3");
  setDraft(localStorage, "bot:bot:t3", "mine");
  ask(0)!.click();
  ask(0)!.click();
  expect(draft()).toMatch(/^In \/w\/app, commit the changes on the branch feat\/x and open a pull request into origin\/main\.[^\n]*\n\nIf the pull request is on GitHub, [^\n]*do not merge it\.\n\nmine$/);
  setDraft(localStorage, "bot:bot:t3", "");
  ask(1)!.click();
  expect(draft()).toContain("In /w/two, move the changes to a new branch");
  expect(ask(2)).toBeUndefined();
  expect(ask(3)).toBeUndefined();
  expect(host.textContent).toContain("Merged into origin/main. Files it changed: 4");
  expect(api).toHaveBeenCalledTimes(1);
});

it("names the branch this one conflicts with and opens the other chat, never this one", async () => {
  store.state.config.features.work = true;
  const other = { threadId: "login", botId: "mira", title: "Fix the login" };
  const mine = { threadId: "t5", botId: "bot", title: "Mine" };
  const branch = (name: string, conflict: string, threads: object[]) => ({ branch: name, base: "origin/main", baseConflicts: [], conflicts: [{ branch: conflict, files: ["src/a.ts"] }], threads });
  api.mockImplementation(async (path: string) => path === "/api/work?checkout=%2Fw%2Fapp"
    ? { branches: [branch("feat/x", "feat/login", [mine]), branch("feat/login", "feat/x", [other, mine])] }
    : { repos: [repo], checkouts: 1 });
  show("t5");
  await vi.waitFor(() => expect(host.querySelector("[data-conflict]")).not.toBeNull());
  expect(host.querySelectorAll("[data-conflict]")).toHaveLength(1);
  expect(host.querySelector("[data-conflict]")!.textContent).toBe("Conflicts with feat/login: a.tsFix the login");
  press("Open Mira · Fix the login");
  expect(store.dispatch).toHaveBeenCalledWith({ type: "switchTask", botId: "mira", threadId: "login" });
});

it("says when conflicts could not be checked, but not for a repository nothing is known of", async () => {
  store.state.config.features.work = true;
  let why: Error = new ApiError("git took too long", 502);
  api.mockImplementation(async (path: string) => { if (path.startsWith("/api/work")) throw why; return { repos: [repo], checkouts: 1 }; });
  show("t6");
  await vi.waitFor(() => expect(host.querySelector('[role="alert"]')?.textContent).toContain("Couldn't check for conflicts"));
  expect(host.textContent).toContain("a.ts");
  why = new ApiError("unknown", 404);
  press("Read again");
  await vi.waitFor(() => expect(host.querySelector('[role="alert"]')).toBeNull());
});

it("says why there is nothing to show", async () => {
  api.mockResolvedValueOnce({ repos: [], checkouts: 0 });
  show("t1");
  await vi.waitFor(() => expect(host.textContent).toContain("has not worked in a Git repository"));
  api.mockResolvedValueOnce({ repos: [], checkouts: 2 });
  show("t2");
  await vi.waitFor(() => expect(host.textContent).toContain("Nothing has changed"));
});

it("keeps lines that look like a patch's own marks, and drops its notes", () => {
  expect(patchLines("--- a/x\n+++ b/x\n@@ -1 +1,2 @@\n--- old\n+++ new\n\\ No newline at end of file\n")).toEqual([
    { kind: "hunk", text: "1" }, { kind: "removed", text: "-- old", at: 1 }, { kind: "added", text: "++ new", at: 1 },
  ]);
  expect(patchLines("Binary files a/x and b/x differ\n")).toEqual([]);
});

it("tells a file's change out loud when asked, once, and stops the request with the voice", async () => {
  const said: { text: string; lang: string; onstart?: () => void; onend?: () => void }[] = [];
  vi.stubGlobal("fetch", async () => new Response("{}", { status: 503 }));
  vi.stubGlobal("SpeechSynthesisUtterance", class { lang = ""; constructor(public text: string) {} });
  vi.stubGlobal("speechSynthesis", { cancel: vi.fn(), getVoices: () => [], speak: (one: (typeof said)[number]) => { said.push(one); one.onstart?.(); } });
  api.mockResolvedValueOnce({ repos: [repo], checkouts: 1 });
  show("t9");
  await vi.waitFor(() => expect(host.textContent).toContain("a.ts"));
  let asked: AbortSignal | undefined;
  api.mockImplementationOnce((_path: string, init: { signal: AbortSignal }) => new Promise((_resolve, reject) => { asked = init.signal; asked.addEventListener("abort", () => reject(new Error("stopped"))); }));
  press("Explain a.ts out loud");
  press("Stop explaining a.ts");
  expect(asked!.aborted).toBe(true);
  await new Promise((resolve) => setTimeout(resolve));
  expect(host.querySelector("[data-explained]")).toBeNull();
  api.mockRejectedValueOnce(new Error("down"));
  press("Explain a.ts out loud");
  await vi.waitFor(() => expect(host.querySelector("[data-explained][role=alert]")).not.toBeNull());
  expect(speaker.state.status).toBe("idle");
  api.mockResolvedValueOnce({ text: "It **waits** longer now." });
  press("Explain a.ts out loud");
  await vi.waitFor(() => expect(said).toHaveLength(1));
  expect(said[0]).toMatchObject({ text: "It waits longer now.", lang: "en" });
  expect(host.querySelector("[data-explained]")!.textContent).toBe("It waits longer now.");
  const [path, init] = api.mock.calls.at(-1)!;
  expect([path, JSON.parse(init.body)]).toEqual(["/api/explain-change", { botId: "bot", threadId: "t9", repo: "/w/app", path: "src/a.ts", language: "en" }]);
  const calls = api.mock.calls.length;
  press("Stop explaining a.ts");
  press("Explain a.ts out loud");
  await vi.waitFor(() => expect(said).toHaveLength(2));
  expect(api).toHaveBeenCalledTimes(calls);
  show("t10");
  expect(speaker.state.status).toBe("idle");
  vi.unstubAllGlobals();
});

it("puts comments on lines in the message box, sends nothing, and lets go of them once their lines are gone", async () => {
  const patch = "@@ -4,4 +4,4 @@\n same\n-old  one\n+new one\n \n }\n";
  api.mockImplementation(async (path: string) => path.includes("/changes/file") ? { patch, whole: true } : { repos: [repo], checkouts: 1 });
  show("t11");
  await vi.waitFor(() => expect(host.textContent).toContain("a.ts"));
  press("a.ts");
  await vi.waitFor(() => expect(host.querySelector("[data-comment-line]")).not.toBeNull());
  const plus = () => host.querySelector<HTMLButtonElement>("[data-comment-line]")!;
  const key = (target: Element, name: string, more = {}) => flushSync(() => { target.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true, ...more })); });
  const field = () => host.querySelector("textarea");
  const write = (text: string) => flushSync(() => { Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(field()!, text); field()!.dispatchEvent(new Event("input", { bubbles: true })); });
  flushSync(() => { host.querySelector('[data-line="removed"]')!.dispatchEvent(new MouseEvent("mouseover", { bubbles: true })); });
  expect(plus().getAttribute("aria-label")).toBe("Comment on removed line 5");
  flushSync(() => plus().click());
  key(field()!, "Enter");
  expect(fileCommentsFor("t11")).toHaveLength(0);
  write("keep this");
  key(field()!, "Enter", { isComposing: true });
  expect(fileCommentsFor("t11")).toHaveLength(0);
  key(field()!, "Enter");
  expect(field()).toBeNull();
  expect(fileCommentsFor("t11")).toMatchObject([{ status: "queued", path: "/w/app/src/a.ts", quote: "old one", before: "same\n", after: "\n\n}", note: "keep this", anchor: { kind: "removed", startLine: 5, endLine: 5 } }]);
  await vi.waitFor(() => expect(document.activeElement).toBe(plus()));
  expect(plus().getAttribute("aria-label")).toBe("Comment on removed line 5");
  key(plus(), "ArrowDown");
  key(plus(), "ArrowDown");
  expect(plus().getAttribute("aria-label")).toBe("Comment on line 7");
  key(plus(), "ArrowUp");
  flushSync(() => plus().click());
  write("half");
  const patches = () => api.mock.calls.filter(([path]) => path.includes("/changes/file")).length;
  const readBefore = patches();
  press("Read again");
  await vi.waitFor(() => expect(patches()).toBe(readBefore + 1));
  await vi.waitFor(() => expect(field()?.value).toBe("half"));
  key(field()!, "Escape");
  expect(field()).toBeNull();
  flushSync(() => plus().click());
  expect(field()!.value).toBe("");
  write("rename");
  key(field()!, "Enter");
  expect(fileCommentsFor("t11")[1]).toMatchObject({ quote: "new one", anchor: { kind: "lines", startLine: 5, endLine: 5, start: 0, end: 0 } });
  expect([...host.querySelectorAll("[data-line-comment]")].map((one) => one.textContent)).toEqual(["keep thisIn the message box", "renameIn the message box"]);
  expect(api.mock.calls.every(([path]) => path.startsWith("/api/threads/t11/changes"))).toBe(true);
  reattachFileComments("t11", "/w/app/src/a.ts", "new one\n\n\n\nnew one\n");
  expect(fileCommentsFor("t11")[1]!.anchor).toMatchObject({ startLine: 5, start: 11 });
  flushSync(() => { expect(takePointedChips("t11")!.comments).toHaveLength(2); });
  expect(host.querySelectorAll('[data-line-comment="sent"]')).toHaveLength(2);
  api.mockImplementation(async (path: string) => path.includes("/changes/file") ? { patch: "@@ -4 +4 @@\n-other\n+new one\n", whole: true } : { repos: [repo], checkouts: 1 });
  press("Read again");
  await vi.waitFor(() => expect(fileCommentsFor("t11")[0]!.status).toBe("resolved"));
  expect(host.querySelector("[data-line-comment]")).toBeNull();
  setFileCommentStatus("t11", fileCommentsFor("t11")[1]!.id, "resolved");
});

it("puts an answer's files back and undoes it, and names the ones it left alone", async () => {
  const turn = { turn: "one", at: Date.now(), putBack: false, files: [{ path: "src/a.ts", state: "changed" }, { path: "new.md", state: "added" }] };
  const older = [1, 2, 3].map((n) => ({ ...turn, turn: `older-${n}` }));
  api.mockResolvedValueOnce({ repos: [], checkouts: 0, turns: [turn, ...older] });
  show("t20");
  await vi.waitFor(() => expect(host.querySelectorAll("[data-changed-turn]")).toHaveLength(3));
  expect(host.textContent).not.toContain("has not worked in a Git repository");
  press("Show earlier answers: 1");
  expect(host.querySelectorAll("[data-changed-turn]")).toHaveLength(4);
  api.mockResolvedValueOnce({ left: ["src/a.ts"] }).mockResolvedValueOnce({ repos: [], checkouts: 0, turns: [{ ...turn, putBack: true }, ...older] });
  press("Put back the files of");
  await vi.waitFor(() => expect(host.querySelector("[data-left-alone]")?.textContent).toContain("src/a.ts"));
  expect(api.mock.calls[1]).toEqual(["/api/threads/t20/put-back", { method: "POST", body: JSON.stringify({ turn: "one", undo: false }) }]);
  await vi.waitFor(() => expect(host.textContent).toContain("Put back · Files: 2"));
  await vi.waitFor(() => expect(host.querySelector("[aria-busy=true]")).toBeNull());
  api.mockRejectedValueOnce(new ApiError("busy", 409));
  press("Undo putting back");
  await vi.waitFor(() => expect(host.querySelector('[role="alert"]')?.textContent).toContain("A bot is working in this folder"));
  expect(JSON.parse(api.mock.calls.at(-1)![1].body)).toEqual({ turn: "one", undo: true });
});
