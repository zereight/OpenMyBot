// Plan billing is removed from this fork. This module keeps the names the rest of the app still imports, and every
// one of them answers "no plan, nothing to buy". Upstream keeps real code at this path: keep it as a stub on merges.
import type { CloudOffer } from "../../electron/cloud-home.mjs";

export const CLOUD_SOURCES = ["app_card", "app_howto", "app_menu", "app_settings", "app_routines", "app_pages", "app_whats_new_pro", "app_whats_new_team", "app_onboarding", "update_popup", "cloud_popup"] as const;
export type CloudSource = (typeof CLOUD_SOURCES)[number];

export type CloudPlanView = { kind: "unknown" | "signed-out" | "paid" | "free" | "attention" | "purchase" | "unverified" | "reauth" | "removed"; label: string; trial?: boolean; checking?: boolean; paidAt?: number; reason?: string };

const PLAN_LABEL: Record<string, string> = { starter: "Starter", personal: "Personal", pro: "Pro", max: "Max" };

export function cloudPlanLabel(tier?: string): string { return tier === undefined ? "Pro" : Object.hasOwn(PLAN_LABEL, tier) ? PLAN_LABEL[tier] : "Cloud"; }
// Only the sign-in states exist here; upstream's paid, free and purchase views are plan billing. "removed" (a saved sign-in that could not be read) is upstream's own sign-in state, so keep it.
export function cloudPlanView(account: unknown): CloudPlanView {
  const { status, message } = (account ?? {}) as { status?: string; message?: string };
  return { kind: status === "signed-out" && message === "restore-removed" ? "removed" : "signed-out", label: "" };
}
export function cloudPlanLine(_view: CloudPlanView): string | null { return null; }
export function buyOfferAllowed(_view: CloudPlanView): boolean { return false; }
export function cloudTrialView(_trial: unknown, _credit?: unknown): { title: string; body: string; action: { label: string } } { return { title: "", body: "", action: { label: "" } }; }
export function cloudCreditLine(_credit: unknown): string { return ""; }
export function moneyBackLine(_offer: CloudOffer | null | undefined): string | null { return null; }
export function offerTrialDays(_offer: unknown): null { return null; }
export function trialRunning(_trial: unknown): boolean { return false; }
