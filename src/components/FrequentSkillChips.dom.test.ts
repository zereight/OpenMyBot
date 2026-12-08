// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { FrequentSkillChips } from "./FrequentSkillChips";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
afterEach(() => {
  document.body.innerHTML = "";
  vi.restoreAllMocks();
});

const SKILLS = [
  { name: "alpha", description: "First test skill", pinned: true },
  { name: "beta", description: "Second test skill", pinned: true },
  { name: "gamma", description: "", pinned: false },
];

const FUZZY_SKILLS = [
  { name: "fix-layout-shift", description: "화면 밀림과 레이아웃 시프트를 수정합니다.", pinned: true },
  { name: "release-notes", description: "Drafts release notes.", pinned: true },
  { name: "mini-swe-agent", description: "Automated sweep agent.", pinned: true },
  { name: "standup", description: "Writes the weekly standup note.", pinned: true },
];

async function mount(skills = SKILLS) {
  const onPick = vi.fn(), onOpenFolder = vi.fn();
  const root = createRoot(document.body.appendChild(document.createElement("div")));
  await act(async () => root.render(createElement(FrequentSkillChips, { skills, onPick, onOpenFolder })));
  return { root, onPick, onOpenFolder };
}
const trigger = () => document.querySelector<HTMLButtonElement>("[data-pinned-skills-folder]")!;
const search = () => document.querySelector<HTMLInputElement>("[data-pinned-skills-search]")!;
const clearButton = () => document.querySelector<HTMLButtonElement>("[data-pinned-skills-clear]");
const rows = () => [...document.querySelectorAll<HTMLButtonElement>("[data-pinned-skills-menu] [role=menuitem]")];
const key = (name: string, init: KeyboardEventInit = {}) => act(async () => {
  const event = new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true, ...init });
  if (init.keyCode !== undefined) Object.defineProperty(event, "keyCode", { value: init.keyCode });
  document.activeElement!.dispatchEvent(event);
});
const setSearch = (value: string) => act(async () => {
  const input = search();
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  setter.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});

it("folds the pinned skills into one chip that lists them only when opened, and picking one closes it", async () => {
  const { root, onPick, onOpenFolder } = await mount();
  expect(rows()).toHaveLength(0);
  expect(document.querySelectorAll("[data-pinned-skill]")).toHaveLength(0);
  await act(async () => trigger().click());
  expect(onOpenFolder).toHaveBeenCalledTimes(1);
  expect(document.activeElement).toBe(search());
  expect(rows().map((row) => row.textContent)).toEqual(["/alpha", "/beta"]);
  await act(async () => rows()[1]!.click());
  expect(onPick).toHaveBeenCalledWith("beta");
  expect(trigger().getAttribute("aria-expanded")).toBe("false");
  act(() => root.unmount());
});

it("closes on a pointer outside, and on Escape from the rows with focus back on the chip", async () => {
  const { root } = await mount();
  await act(async () => trigger().click());
  await act(async () => { document.body.dispatchEvent(new Event("pointerdown", { bubbles: true })); });
  expect(trigger().getAttribute("aria-expanded")).toBe("false");
  await act(async () => trigger().click());
  rows()[0]!.focus();
  await key("ArrowDown");
  expect(document.activeElement).toBe(rows()[1]);
  await key("Home");
  expect(document.activeElement).toBe(rows()[0]);
  await key("Escape");
  expect(trigger().getAttribute("aria-expanded")).toBe("false");
  expect(document.activeElement).toBe(trigger());
  act(() => root.unmount());
});

it("leaves no empty toolbar when every skill is pinned", async () => {
  const { root } = await mount(SKILLS.slice(0, 2));
  expect(document.querySelector("[data-frequent-skills]")).toBeNull();
  act(() => root.unmount());
});

it("filters pinned skills with fuzzy queries, leading slash, descriptions, and empty state without closing while typing", async () => {
  const { root, onPick } = await mount(FUZZY_SKILLS);
  await act(async () => trigger().click());

  await setSearch("fls");
  expect(trigger().getAttribute("aria-expanded")).toBe("true");
  expect(rows().map((row) => row.textContent)).toEqual(["/fix-layout-shift"]);

  await setSearch("/msa");
  expect(rows().map((row) => row.textContent)).toEqual(["/mini-swe-agent"]);

  await setSearch("/");
  expect(rows().map((row) => row.textContent)).toEqual(["/fix-layout-shift", "/release-notes", "/mini-swe-agent", "/standup"]);

  await setSearch("레이아웃");
  expect(rows().map((row) => row.textContent)).toEqual(["/fix-layout-shift"]);

  await setSearch("no-such-skill");
  expect(rows()).toHaveLength(0);
  expect(document.querySelector("[data-pinned-skills-empty]")?.textContent).toBeTruthy();

  await act(async () => clearButton()!.click());
  expect(search().value).toBe("");
  expect(document.activeElement).toBe(search());
  expect(rows()).toHaveLength(4);

  await setSearch("rn");
  await key("Enter");
  expect(onPick).toHaveBeenCalledWith("release-notes");
  expect(trigger().getAttribute("aria-expanded")).toBe("false");

  await act(async () => trigger().click());
  expect(search().value).toBe("");
  act(() => root.unmount());
});

it("handles search keyboard navigation, Escape clearing first, IME composition, and outside input dismissal", async () => {
  const { root, onPick } = await mount(FUZZY_SKILLS);
  const outside = document.body.appendChild(document.createElement("input"));
  await act(async () => trigger().click());

  await key("Home");
  expect(document.activeElement).toBe(search());
  await key("End");
  expect(document.activeElement).toBe(search());

  await key("ArrowDown");
  expect(document.activeElement).toBe(rows()[0]);
  await key("ArrowDown");
  expect(document.activeElement).toBe(rows()[1]);
  await act(async () => rows()[1]!.click());
  expect(onPick).toHaveBeenLastCalledWith("release-notes");

  await act(async () => trigger().click());
  await key("ArrowDown");
  expect(document.activeElement).toBe(rows()[0]);
  await key("ArrowUp");
  expect(document.activeElement).toBe(search());

  await setSearch("fls");
  await key("Enter", { isComposing: true });
  await key("Enter", { keyCode: 229 });
  await key("Escape", { keyCode: 229 });
  expect(onPick).toHaveBeenCalledTimes(1);
  expect(trigger().getAttribute("aria-expanded")).toBe("true");
  expect(search().value).toBe("fls");

  await key("Escape");
  expect(trigger().getAttribute("aria-expanded")).toBe("true");
  expect(search().value).toBe("");
  expect(document.activeElement).toBe(search());

  await key("Escape");
  expect(trigger().getAttribute("aria-expanded")).toBe("false");
  expect(document.activeElement).toBe(trigger());

  await act(async () => trigger().click());
  await setSearch("fls");
  await act(async () => { outside.dispatchEvent(new Event("input", { bubbles: true })); });
  expect(trigger().getAttribute("aria-expanded")).toBe("false");

  await act(async () => trigger().click());
  expect(search().value).toBe("");
  await act(async () => trigger().click());
  expect(trigger().getAttribute("aria-expanded")).toBe("false");
  expect(document.activeElement).toBe(trigger());
  act(() => root.unmount());
});

it("skips search auto-focus on coarse pointers when opened by touch, but still focuses on keyboard open", async () => {
  vi.spyOn(window, "matchMedia").mockImplementation((query) => ({
    matches: query === "(pointer: coarse)",
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  }));
  const { root } = await mount();
  await act(async () => { trigger().dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 })); });
  expect(document.activeElement).not.toBe(search());
  await act(async () => trigger().click());
  await act(async () => { trigger().dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 0 })); });
  expect(document.activeElement).toBe(search());
  act(() => root.unmount());
});
