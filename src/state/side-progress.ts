import { useSyncExternalStore } from "react";
import { api } from "./api";
import type { SideQuestionTarget } from "./side-question";

export type ProgressState = "done" | "failed" | "now" | "waits" | "next";

export interface ProgressMap {
  goal: string;
  steps: { state: ProgressState; text: string }[];
}

export interface SideProgress {
  map: ProgressMap | null;
  /** What the conversation held when `map` was asked for, to tell when it has moved on. */
  mark: string;
  /** When `map` came. */
  at: number;
  asking: boolean;
  failed: boolean;
}

const drawn = new Map<string, SideProgress>();
const listeners = new Set<() => void>();
const set = (threadId: string, progress: SideProgress) => {
  drawn.set(threadId, progress);
  for (const listener of listeners) listener();
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
};

/** Only a press asks for it: opening a chat or its side chat costs nothing. */
export async function drawProgress(target: SideQuestionTarget, mark: string): Promise<void> {
  const before = drawn.get(target.threadId) ?? { map: null, mark: "", at: 0, asking: false, failed: false };
  if (before.asking) return;
  set(target.threadId, { ...before, asking: true, failed: false });
  try {
    const map = await api<ProgressMap>("/api/side-question/progress", { method: "POST", body: JSON.stringify(target) });
    set(target.threadId, { map, mark, at: Date.now(), asking: false, failed: false });
  } catch {
    set(target.threadId, { ...before, asking: false, failed: true });
  }
}

export function useSideProgress(threadId: string): SideProgress | undefined {
  const read = () => drawn.get(threadId);
  return useSyncExternalStore(subscribe, read, read);
}

/** Tests start with nothing drawn. */
export function resetSideProgress(): void {
  drawn.clear();
}
