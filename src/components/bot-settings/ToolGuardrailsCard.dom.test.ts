// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Bot } from "@/state/store";
import type { ToolGuardrailRule } from "../../../shared/tool-guardrails";
import { BotEditorContext } from "./BotEditorContext";

const fixture = vi.hoisted(() => ({
  admin: true as boolean | null,
  dispatch: vi.fn(),
  request: vi.fn(),
}));

vi.mock("@/lib/use-owner-or-admin", () => ({
  useOwnerOrAdmin: () => fixture.admin,
}));

vi.mock("@/state/store-select", async (importOriginal) => ({
  ...(await importOriginal<typeof import("@/state/store-select")>()),
  useStoreDispatch: () => fixture.dispatch,
}));

const { setLocale } = await import("@/lib/i18n");
const { ToolGuardrailsCard } = await import("./ToolGuardrailsCard");

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const pushRule: ToolGuardrailRule = {
  id: "no-unapproved-merge-or-tag",
  tools: ["native:shell"],
  match: { patterns: ["git merge", "git tag"] },
  message: "Ask before merging or tagging.",
};

const makeBot = (overrides: Partial<Bot> = {}): Bot => ({
  id: "mobpool",
  name: "MobpoolDev",
  toolGuardrails: [pushRule],
  ...overrides,
} as unknown as Bot);

let host: HTMLDivElement;
let root: Root;

const render = async (bot: Bot) => {
  await act(async () => {
    root.render(
      createElement(
        BotEditorContext.Provider,
        { value: { request: fixture.request as never } },
        createElement(ToolGuardrailsCard, { bot }),
      ),
    );
  });
};

beforeEach(() => {
  setLocale("en");
  fixture.admin = true;
  fixture.dispatch.mockReset();
  fixture.request.mockReset();
  fixture.request.mockResolvedValue({});
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

describe("ToolGuardrailsCard", () => {
  it("switches a rule between enforce and log modes and applies the patched bot response", async () => {
    const loggedRule: ToolGuardrailRule = { ...pushRule, mode: "log" };
    const updatedBot = makeBot({ toolGuardrails: [loggedRule] });
    fixture.request.mockResolvedValueOnce({ bot: updatedBot });

    await render(makeBot());
    const radios = host.querySelectorAll<HTMLButtonElement>('[data-guardrail="no-unapproved-merge-or-tag"] [role="radio"]');
    expect(radios).toHaveLength(2);
    expect(radios[0]?.getAttribute("aria-checked")).toBe("true");
    expect(radios[1]?.getAttribute("aria-checked")).toBe("false");

    await act(async () => {
      radios[1]!.click();
    });

    expect(fixture.request).toHaveBeenCalledWith("/api/bots/mobpool", {
      method: "PATCH",
      body: JSON.stringify({ toolGuardrails: [loggedRule] }),
    });
    expect(fixture.dispatch).toHaveBeenCalledWith({ type: "botPatched", bot: updatedBot });

    fixture.request.mockClear();
    await render(updatedBot);
    const updatedRadios = host.querySelectorAll<HTMLButtonElement>('[data-guardrail="no-unapproved-merge-or-tag"] [role="radio"]');
    expect(updatedRadios[1]?.getAttribute("aria-checked")).toBe("true");

    await act(async () => {
      updatedRadios[0]!.click();
    });

    expect(fixture.request).toHaveBeenCalledWith("/api/bots/mobpool", {
      method: "PATCH",
      body: JSON.stringify({ toolGuardrails: [pushRule] }),
    });
  });

  it("disables mode selection when a rule is turned off and shows next-turn notice while busy", async () => {
    await render(makeBot({
      busy: true,
      toolGuardrails: [{ ...pushRule, enabled: false }],
    }));

    const radios = host.querySelectorAll<HTMLButtonElement>('[data-guardrail="no-unapproved-merge-or-tag"] [role="radio"]');
    expect(radios[0]?.disabled).toBe(true);
    expect(radios[1]?.disabled).toBe(true);
    expect(host.textContent).toContain("This bot is working. Added access applies from its next turn; removed access may stop sooner.");
  });

  it("confirms removal and sends null when deleting the last rule", async () => {
    await render(makeBot());
    const removeButton = host.querySelector<HTMLButtonElement>('button[aria-label="Remove guardrail no-unapproved-merge-or-tag"]')!;
    await act(async () => {
      removeButton.click();
    });

    const dialog = document.body.querySelector('[role="alertdialog"]');
    expect(dialog).not.toBeNull();
    const buttons = dialog!.querySelectorAll<HTMLButtonElement>("button");
    const confirmButton = buttons[buttons.length - 1]!;
    await act(async () => {
      confirmButton.click();
    });

    expect(fixture.request).toHaveBeenCalledWith("/api/bots/mobpool", {
      method: "PATCH",
      body: JSON.stringify({ toolGuardrails: null }),
    });
    expect(document.body.querySelector('[role="alertdialog"]')).toBeNull();
  });

  it("disables all controls for non-admins and shows the admin-only notice", async () => {
    fixture.admin = false;
    await render(makeBot());

    expect(host.textContent).toContain("Only the owner or an admin can change this bot's guardrails.");
    const controls = host.querySelectorAll<HTMLButtonElement>('[data-guardrail="no-unapproved-merge-or-tag"] button');
    expect(controls.length).toBeGreaterThan(0);
    for (const control of controls) {
      expect(control.disabled).toBe(true);
    }
    expect(fixture.request).not.toHaveBeenCalled();
  });

  it("renders Korean labels and surfaces server errors", async () => {
    setLocale("ko");
    fixture.request.mockRejectedValueOnce(new Error("Set on the computer"));
    await render(makeBot());

    const radios = host.querySelectorAll<HTMLButtonElement>('[data-guardrail="no-unapproved-merge-or-tag"] [role="radio"]');
    expect(radios[0]?.textContent).toBe("차단");
    expect(radios[1]?.textContent).toBe("기록");

    await act(async () => {
      radios[1]!.click();
    });

    expect(host.querySelector('[role="alert"]')?.textContent).toBe("Set on the computer");
  });
});
