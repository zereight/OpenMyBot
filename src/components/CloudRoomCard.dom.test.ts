// @vitest-environment happy-dom
import { createElement } from "react";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { CloudPlanBridge, CloudPlanSnapshot } from "../../electron/cloud-account.mjs";
import type { CloudRoom, CloudUsage } from "../../electron/cloud-home.mjs";
import { setLocale } from "@/lib/i18n";

const store = vi.hoisted(() => ({ bots: [] as Array<{ id: string; busy?: boolean }> }));
vi.mock("@/state/store", async original => ({ ...await original<typeof import("@/state/store")>(),
  useStore: () => ({ state: { bots: store.bots, config: { cloudHome: true } }, dispatch: vi.fn() }) }));
import { CloudRoomCard } from "./CloudRoomCard";

// The room card on the person's own Cloud, rendered as the sidebar renders it, against a bridge that answers as main does.
const usage: CloudUsage = { tier: "starter", resetsAt: Date.UTC(2026, 10, 1), meters: [{ kind: "storage", used: 2, max: 10 }], upgrades: [{ tier: "pro", amount: 4900 }, { tier: "max", amount: 9900 }] };
const memory: CloudRoom = { id: "offer-1", cause: { kind: "memory", waits: 3, waitMinutes: 6, stopped: 0 },
  plan: { tier: "pro", amount: 4900, memoryMb: 4096, fromMemoryMb: 2048, diskGb: 100, fromDiskGb: 10 } };
const PREVIEW = { plan: "pro", from: "starter", trial: false, price: 4900, chargeNow: 3120, tax: 0, nextBillingAt: Date.UTC(2026, 10, 18), expiresAt: Date.now() + 600_000 };
let container: HTMLDivElement, root: Root, snapshot: CloudPlanSnapshot;
function bridge(): CloudPlanBridge & Record<"upgradePreview" | "upgrade" | "roomNotNow" | "restartNow", ReturnType<typeof vi.fn>> {
  return { state: vi.fn(async () => snapshot), manage: vi.fn(async () => {}),
    upgradePreview: vi.fn(async () => ({ outcome: "preview" as const, preview: PREVIEW })),
    upgrade: vi.fn(async () => { snapshot = { status: "paid", tier: "pro", usage: { ...usage, tier: "pro", upgrades: [{ tier: "max", amount: 9900 }] } }; return { outcome: "upgraded" as const, tier: "pro" }; }),
    roomNotNow: vi.fn(async () => true), restartNow: vi.fn(async () => "restarting" as const) } as never;
}
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  setLocale("en");
  globalThis.localStorage?.clear();
  store.bots = [{ id: "chief" }];
  snapshot = { status: "paid", tier: "starter", usage, room: memory };
  container = document.createElement("div"); document.body.append(container); root = createRoot(container);
});
afterEach(async () => { await act(async () => root.unmount()); container.remove(); document.body.innerHTML = ""; vi.unstubAllGlobals(); vi.restoreAllMocks(); });

const settle = async () => { for (let i = 0; i < 6; i++) await act(async () => { await new Promise(resolve => setTimeout(resolve, 0)); }); };
const show = async (plan: CloudPlanBridge) => { vi.stubGlobal("window", Object.assign(window, { ogb: { cloudPlan: plan } })); await act(async () => { root.render(createElement(CloudRoomCard)); }); await settle(); };
const card = () => document.querySelector<HTMLElement>("[data-cloud-room-card]");

describe("the room card", () => {
  it("shows no room card: its upgrade offer went with plan billing", async () => {
    await show(bridge());
    expect(card()).toBeNull();
  });
});
