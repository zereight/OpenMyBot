// @vitest-environment happy-dom
import { act, createElement } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { setLocale } from "@/lib/i18n";
import type { InstanceInfo } from "@/state/store";

const f = vi.hoisted(() => ({ instances: [] as InstanceInfo[], check: (): Promise<object> => Promise.resolve({ ok: true }), checks: [] as string[] }));
vi.mock("@/state/store", () => ({
  api: async (path: string) => { f.checks.push(path); return f.check(); },
  useStore: () => ({ state: { instances: f.instances, config: {} }, dispatch: vi.fn() }),
}));
vi.mock("@/lib/analytics", () => ({ track: vi.fn(), emailGateDone: () => false }));
vi.mock("@/components/EngineSetup", async () => {
  const { createElement: h } = await import("react");
  return { EngineSetup: ({ instance }: { instance: InstanceInfo }) => h("div", { "data-engine-setup": instance.instanceId }) };
});
const { ConnectAi, ConnectAiDialog } = await import("./ConnectAi");
const { useWelcomeAi } = await import("./welcome-ai");
const { useStore } = await import("@/state/store");

function FirstScreenAi() {
  return createElement(ConnectAi, { tested: useWelcomeAi(useStore().state.instances) });
}

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
const engine = (instanceId: string, driverKind: string, ready: boolean): InstanceInfo => ({
  instanceId, driverKind, displayName: instanceId, install: { docsUrl: "https://example.test" },
  snapshot: { state: ready ? "available" : "unavailable", authenticated: ready }, models: { default: "m", options: [] },
});
let host: HTMLDivElement, root: Root;
const show = async () => { await act(async () => { root.render(createElement(FirstScreenAi)); }); };

beforeEach(() => {
  setLocale("en");
  f.check = () => Promise.resolve({ ok: true });
  f.checks = [];
  f.instances = [engine("claude", "claudeAgent", false), engine("modelgo", "modelgo", false), engine("pi", "piAgent", false)];
  vi.stubGlobal("ogb", undefined);
  host = document.createElement("div");
  document.body.append(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
});

describe("connecting an AI", () => {
  it("offers Pi's setup and no other AI", async () => {
    await show();
    expect([...host.querySelectorAll("[data-engine-setup]")].map((node) => node.getAttribute("data-engine-setup"))).toEqual(["pi"]);
    expect(host.querySelectorAll("button, a, input")).toHaveLength(0);
  });

  it("never tests or counts another AI that works", async () => {
    f.instances = [engine("claude", "claudeAgent", true), engine("pi", "piAgent", false)];
    await show();
    expect(f.checks).toEqual([]);
    expect(host.querySelector("[data-ai-connected]")).toBeNull();
  });

  it("says why Pi did not answer, and Connected only once it does", async () => {
    f.check = () => Promise.resolve({ ok: false, error: "pi didn't answer within 90 seconds." });
    f.instances = [engine("pi", "piAgent", true)];
    await show();
    expect(host.querySelector("[data-ai-reason]")?.textContent).toBe("pi didn't answer within 90 seconds.");
    expect(host.querySelector("[data-ai-connected]")).toBeNull();
    let answer!: (value: object) => void;
    f.check = () => new Promise((resolve) => { answer = resolve; });
    await act(async () => { host.querySelector<HTMLButtonElement>("[data-ai-silent] button")!.click(); });
    expect(f.checks).toEqual(["/api/instances/pi/check", "/api/instances/pi/check"]);
    expect(host.querySelector("[data-ai-checking]")).not.toBeNull();
    await act(async () => { answer({ ok: true }); });
    expect(host.querySelector("[data-ai-connected]")?.textContent).toBe("Connected · pi");
  });

  it("opens as the Connect an AI dialog, which Escape and a click outside close", async () => {
    const onClose = vi.fn();
    await act(async () => { root.render(createElement(ConnectAiDialog, { tested: null, onClose })); });
    const dialog = host.querySelector<HTMLElement>("[data-connect-ai]")!;
    expect(dialog.getAttribute("role")).toBe("dialog");
    expect(dialog.querySelector("h2")?.textContent).toBe("Connect an AI");
    expect(dialog.querySelector("[data-engine-setup]")).not.toBeNull();
    await act(async () => { dialog.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
    expect(onClose).toHaveBeenCalledOnce();
    await act(async () => { dialog.parentElement!.dispatchEvent(new MouseEvent("mousedown", { bubbles: true })); });
    expect(onClose).toHaveBeenCalledTimes(2);
    await act(async () => { dialog.dispatchEvent(new MouseEvent("mousedown", { bubbles: true })); });
    expect(onClose, "a click inside stays").toHaveBeenCalledTimes(2);
  });
});
