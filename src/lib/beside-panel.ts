import { useSyncExternalStore } from "react";

/** What sits beside the chat, besides the panels the store keeps: one at a time. */
export type BesidePanelKind = "chat" | "changes" | "way";

/** Per device, so it is still there after a restart. */
export const BESIDE_PANEL_KEY = "omb-beside-panel";

function remembered(): BesidePanelKind | null {
  try {
    const kept = localStorage.getItem(BESIDE_PANEL_KEY);
    return kept === "chat" || kept === "changes" || kept === "way" ? kept : null;
  } catch {
    return null;
  }
}

let open = remembered();
const listeners = new Set<() => void>();

export function setBesidePanel(next: BesidePanelKind | null): void {
  if (next === open) return;
  open = next;
  try {
    if (next) localStorage.setItem(BESIDE_PANEL_KEY, next);
    else localStorage.removeItem(BESIDE_PANEL_KEY);
  } catch {
    // Storage can be full or blocked; the panel still opens for this session.
  }
  for (const listener of listeners) listener();
}

export function useBesidePanel(): BesidePanelKind | null {
  return useSyncExternalStore((listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; }, () => open, () => null);
}
