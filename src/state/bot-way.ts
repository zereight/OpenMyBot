import { useSyncExternalStore } from "react";
import { api } from "./api";

export type WayRuleKind = "always" | "never" | "ask";

export interface WayOfWorking {
  who: string;
  steps: { text: string; source: string }[];
  /** `from` and `to` are places in `steps`; `to` is null where the work ends. */
  jumps: { from: number; to: number | null; text: string; source: string }[];
  rules: { kind: WayRuleKind; text: string; source: string }[];
  /** The place in `steps` the conversation had reached. */
  at: number | null;
  working: boolean;
}

export interface BotWayState {
  way: WayOfWorking | null;
  /** The instructions `way` was drawn from, to tell when they have changed. */
  soul: string;
  /** The conversation `way.at` is about. */
  threadId: string | null;
  drawnAt: number;
  asking: boolean;
  failed: boolean;
}

const drawn = new Map<string, BotWayState>();
const listeners = new Set<() => void>();
const set = (botId: string, state: BotWayState) => {
  drawn.set(botId, state);
  for (const listener of listeners) listener();
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
};

/** Only a press asks for it. `threadId` is null while the bot's open chat has not started. */
export async function drawBotWay(botId: string, threadId: string | null, soul: string): Promise<void> {
  const before = drawn.get(botId) ?? { way: null, soul: "", threadId: null, drawnAt: 0, asking: false, failed: false };
  if (before.asking) return;
  set(botId, { ...before, asking: true, failed: false });
  try {
    const way = await api<WayOfWorking>(`/api/bots/${botId}/way-of-working`, { method: "POST", body: JSON.stringify(threadId ? { threadId } : {}) });
    set(botId, { way, soul, threadId, drawnAt: Date.now(), asking: false, failed: false });
  } catch {
    set(botId, { ...before, asking: false, failed: true });
  }
}

export function useBotWay(botId: string): BotWayState | undefined {
  const read = () => drawn.get(botId);
  return useSyncExternalStore(subscribe, read, read);
}

/** Tests start with nothing drawn. */
export function resetBotWay(): void {
  drawn.clear();
}
