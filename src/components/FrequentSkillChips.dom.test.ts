// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";
import { FrequentSkillChips } from "./FrequentSkillChips";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
afterEach(() => { document.body.innerHTML = ""; });

const SKILLS = [
  { name: "alpha", description: "", pinned: true },
  { name: "beta", description: "", pinned: true },
  { name: "gamma", description: "", pinned: false },
];

async function mount(skills = SKILLS) {
  const onPick = vi.fn(), onOpenFolder = vi.fn();
  const root = createRoot(document.body.appendChild(document.createElement("div")));
  await act(async () => root.render(createElement(FrequentSkillChips, { skills, onPick, onOpenFolder })));
  return { root, onPick, onOpenFolder };
}
const trigger = () => document.querySelector<HTMLButtonElement>("[data-pinned-skills-folder]")!;
const rows = () => [...document.querySelectorAll<HTMLButtonElement>("[data-pinned-skills-menu] [role=menuitem]")];
const key = (name: string) => act(async () => { document.activeElement!.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true, cancelable: true })); });

it("folds the pinned skills into one chip that lists them only when opened, and picking one closes it", async () => {
  const { root, onPick, onOpenFolder } = await mount();
  expect(rows()).toHaveLength(0);
  expect(document.querySelectorAll("[data-pinned-skill]")).toHaveLength(0);
  await act(async () => trigger().click());
  expect(onOpenFolder).toHaveBeenCalledTimes(1);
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
