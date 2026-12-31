// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { WorkBranch } from "./work-branch";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const fixture = vi.hoisted(() => ({
  state: {
    bots: [{ id: "mira", name: "Mira", color: "blue", threadId: "main", tasks: [{ threadId: "main" }, { threadId: "login" }] }],
    groups: [],
  },
  dispatch: vi.fn(),
  api: vi.fn(),
}));
vi.mock("@/state/store", () => ({ useStore: () => ({ state: fixture.state, dispatch: fixture.dispatch }) }));
vi.mock("@/state/api", () => ({ api: fixture.api }));

const { getDraft, setDraft } = await import("@/lib/drafts");
const { repoLabel, sortWork, WorkPage } = await import("./WorkPage");

const branch = (name: string, more: Partial<WorkBranch> = {}): WorkBranch => ({
  branch: name, path: `/work/${name}`, main: false, at: 1, state: "left", base: "origin/main", ahead: 1, changed: 0, new: 0,
  baseConflicts: [], conflicts: [], threads: [], ...more,
});

let root: Root;
let host: HTMLElement;
beforeEach(() => {
  fixture.dispatch.mockReset();
  fixture.api.mockReset();
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(() => { act(() => root.unmount()); host.remove(); });

describe("what is under way in a repository", () => {
  it("never offers for clean-up a branch that still holds work, the main checkout, or the base itself", () => {
    const { conflicts, left, done } = sortWork([
      branch("clash", { conflicts: [{ branch: "other", files: ["a.ts"] }] }),
      branch("behind-main", { baseConflicts: ["a.ts"] }),
      branch("open"),
      branch("unread", { state: null }),
      branch("landed-but-edited", { state: "landed", changed: 2 }),
      branch("landed-status-unread", { state: "landed", changed: null }),
      branch("landed", { state: "landed" }),
      branch("untouched", { state: "noCommits" }),
      branch("checked-out-first", { state: "noCommits", main: true }),
      branch("main", { state: "noCommits" }),
    ]);
    const names = (branches: WorkBranch[]) => branches.map((one) => one.branch);
    expect(names(conflicts)).toEqual(["clash", "behind-main"]);
    expect(names(left)).toEqual(["open", "unread", "landed-but-edited", "landed-status-unread"]);
    expect(names(done)).toEqual(["landed", "untouched"]);
  });

  it("tells copies of a repository apart by the bot whose folder they are in", () => {
    const repos = ["/home/Documents/app", "/data/task-workspaces/mira/2f0c/app", "/home/Documents/site"].map((path) => ({ path, name: path.split("/").at(-1)! }));
    expect(repos.map((repo) => repoLabel(repo, repos, fixture.state.bots))).toEqual(["app · Documents", "app · Mira", "site"]);
  });

  it("names what clashes and opens the chat that worked on it", async () => {
    fixture.api.mockImplementation(async (path: string) => path === "/api/work"
      ? { repos: [{ path: "/work/app", name: "app" }] }
      : { detached: 0, branches: [branch("login", {
        conflicts: [{ branch: "signup", files: ["src/form.ts"] }],
        threads: [{ threadId: "login", botId: "mira", title: "Fix the login" }],
      })] });
    await act(async () => root.render(createElement(WorkPage)));
    expect(fixture.api.mock.calls.map(([path]) => path)).toEqual(["/api/work", "/api/work?repo=%2Fwork%2Fapp"]);
    expect(host.querySelector('[data-work-branch="login"]')!.textContent).toContain("Conflicts with signup: form.ts");
    act(() => host.querySelector<HTMLButtonElement>('[aria-label="Open Mira · Fix the login"]')!.click());
    expect(fixture.dispatch).toHaveBeenCalledWith({ type: "switchTask", botId: "mira", threadId: "login" });
  });

  it("hands a branch on to the bot that worked on it, ahead of what was being written there, and sends nothing", async () => {
    const mira = { threadId: "login", botId: "mira", title: "Fix the login" };
    fixture.api.mockImplementation(async (path: string) => path === "/api/work"
      ? { repos: [{ path: "/work/app", name: "app" }] }
      : { detached: 0, branches: [
        branch("login", { conflicts: [{ branch: "signup", files: ["src/form.ts"] }], threads: [{ threadId: "room", botId: null, title: "Room" }, mira] }),
        branch("room-only", { threads: [{ threadId: "room", botId: null, title: "Room" }] }),
        branch("nobody"),
        branch("landed", { state: "landed", threads: [mira] }),
      ] });
    setDraft(localStorage, "bot:mira:login", "Mind the tests.");
    await act(async () => root.render(createElement(WorkPage)));
    const buttons = [...host.querySelectorAll("button")].filter((button) => button.textContent === "Ask to continue");
    expect(buttons.map((button) => button.closest<HTMLElement>("[data-work-branch]")!.dataset.workBranch)).toEqual(["login"]);
    const asked = fixture.api.mock.calls.length;
    act(() => buttons[0]!.click());
    expect(getDraft(localStorage, "bot:mira:login")).toBe("Continue the work on the branch login in /work/login.\nConflicts with signup: src/form.ts\n\nMind the tests.");
    expect(fixture.dispatch).toHaveBeenCalledWith({ type: "switchTask", botId: "mira", threadId: "login" });
    expect(fixture.api.mock.calls.length).toBe(asked);
  });

  it("keeps what it read on screen when reading again fails", async () => {
    fixture.api.mockImplementation(async (path: string) => {
      if (path === "/api/work") return { repos: [{ path: "/work/app", name: "app" }] };
      throw new Error("git took too long");
    });
    await act(async () => root.render(createElement(WorkPage)));
    expect(host.querySelector('[role="alert"]')!.textContent).toBe("Couldn't read this repository. Press Read again.");
    expect(host.querySelector('[data-work-branch="login"]')).not.toBeNull();
  });
});
