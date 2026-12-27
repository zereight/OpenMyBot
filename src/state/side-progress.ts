import { useEffect, useSyncExternalStore } from "react";
import { api, ApiError } from "./api";
import type { SideQuestionTarget } from "./side-question";

export interface SideProgress {
  text: string | null;
  /** What the conversation held when it was asked: a note is written again only once that changed. */
  mark: string;
  /** When the last answer came. */
  at: number;
  asking: boolean;
  failed: boolean;
}

export const PROGRESS_EVERY_MS = 30_000;
/** Long enough to click through chats, or for a finished answer to land, without paying for a note on the way. */
export const PROGRESS_SETTLE_MS = 800;

const notes = new Map<string, SideProgress>();
const listeners = new Set<() => void>();
const set = (threadId: string, note: SideProgress) => {
  notes.set(threadId, note);
  for (const listener of listeners) listener();
};
const subscribe = (listener: () => void) => {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
};

export function progressWait(note: SideProgress | undefined, working: boolean, now: number): number {
  return note && working ? Math.max(PROGRESS_SETTLE_MS, note.at + PROGRESS_EVERY_MS - now) : PROGRESS_SETTLE_MS;
}

export async function askProgress(target: SideQuestionTarget, mark: string): Promise<void> {
  const before = notes.get(target.threadId);
  if (before?.asking) return;
  set(target.threadId, { text: before?.text ?? null, at: before?.at ?? 0, mark, asking: true, failed: false });
  try {
    const { text, busy } = await api<{ text: string | null; busy?: boolean }>("/api/side-question/progress", { method: "POST", body: JSON.stringify(target) });
    // Another window has one being written: this conversation is still unread here, so it is asked for again.
    set(target.threadId, { text, mark: busy ? "" : mark, at: Date.now(), asking: false, failed: false });
  } catch (error) {
    // The desktop app's Node server has no such route: there is no note to try again for.
    const none = error instanceof ApiError && (error.status === 404 || error.status === 405);
    set(target.threadId, { text: before?.text ?? null, mark, at: Date.now(), asking: false, failed: !none });
  }
}

const watchPage = (listener: () => void) => {
  document.addEventListener("visibilitychange", listener);
  return () => document.removeEventListener("visibilitychange", listener);
};
const pageVisible = () => document.visibilityState !== "hidden";

/** How the chat beside is going, written again as it moves on: only while this is on screen. */
export function useSideProgress(target: SideQuestionTarget | null, mark: string, working: boolean): SideProgress | undefined {
  const visible = useSyncExternalStore(watchPage, pageVisible, pageVisible);
  const botId = target?.botId, threadId = target?.threadId;
  const read = () => (threadId === undefined ? undefined : notes.get(threadId));
  const note = useSyncExternalStore(subscribe, read, read);
  const seen = `${mark}:${working}`;
  useEffect(() => {
    if (!visible || !mark || botId === undefined || threadId === undefined || note?.asking || note?.mark === seen) return;
    const timer = setTimeout(() => void askProgress({ botId, threadId }, seen), progressWait(note, working, Date.now()));
    return () => clearTimeout(timer);
  }, [visible, mark, seen, working, botId, threadId, note]);
  return note;
}

/** Tests start from no notes. */
export function resetSideProgress(): void {
  notes.clear();
}
