import { useCallback, useSyncExternalStore } from "react";
import { selectedOwner, shortHeld } from "./message-history";
import type { Action, AppState, Message } from "./store";

/** The conversations the last snapshot sent as a short tail, by the first row it sent, until the page before the tail
 * lands. */
const tails = new Map<string, string>();

export function noteSnapshotTails(owners: Iterable<{ threadId: string; messages: readonly { id: string }[] }>): void {
  tails.clear();
  for (const owner of owners) if (owner.messages[0]) tails.set(owner.threadId, owner.messages[0].id);
}

/** Long enough that a switch is on screen, and a person passing through has gone on, before its older page is read. */
export const OLDER_PAGE_DELAY_MS = 120;

/** How often one opening of a tail asks for the page before it: the first ask, and one more after a failed or
 * discarded answer. */
const ASKS_PER_OPENING = 2;

/**
 * Asks for the page before a snapshot's tail once the conversation is selected however that happens (a click, the team
 * map's computer, a bot's settings, a deletion moving the selection), or once its branch moves anywhere but onto a new
 * newest row (another client switching branches), since the rest of that branch may lie before the tail. Every request
 * goes through `loadOlderMessages`, once `later` lets it and only if the conversation still wants it, so passing through
 * a conversation reads nothing; selecting it again, or another branch move, starts a fresh round of asks.
 */
export function followHeldTails(store: { getState(): AppState; subscribe(listener: () => void): () => void }, dispatch: (action: Action) => void, later: (ask: () => void) => void = queueMicrotask): () => void {
  const leaves = new Map<string, string | null | undefined>();
  const asks = new Map<string, number>();
  const moved = new Set<string>();
  const queued = new Set<string>();
  let selectedThread: string | undefined;
  const check = () => {
    const state = store.getState();
    const selected = selectedOwner(state);
    if (selected && shortHeld(selected) && selected.messages[0] && !tails.has(selected.threadId)) {
      tails.set(selected.threadId, selected.messages[0].id);
    }
    if (!tails.size) return;
    if (selected?.threadId !== selectedThread) {
      selectedThread = selected?.threadId;
      if (selectedThread) asks.delete(selectedThread);
    }
    for (const owner of [...state.bots, ...state.groups]) {
      const threadId = owner.threadId, first = tails.get(threadId);
      if (first === undefined) continue;
      if (owner.messages[0]?.id !== first || !shortHeld(owner)) {
        if (asks.has(threadId)) {
          tails.delete(threadId);
          asks.delete(threadId);
          moved.delete(threadId);
        }
        continue;
      }
      const leaf = "activeLeafId" in owner ? owner.activeLeafId : undefined;
      if (leaves.has(threadId) && leaves.get(threadId) !== leaf && leaf !== owner.messages.at(-1)?.id) {
        moved.add(threadId);
        asks.delete(threadId);
      }
      leaves.set(threadId, leaf);
      const asked = asks.get(threadId) ?? 0;
      if ((owner !== selected && !moved.has(threadId)) || state.loadingOlder[threadId] || queued.has(threadId) || asked >= ASKS_PER_OPENING) continue;
      queued.add(threadId);
      later(() => {
        queued.delete(threadId);
        const now = store.getState();
        const held = [...now.bots, ...now.groups].find((candidate) => candidate.threadId === threadId);
        const wanted = selectedOwner(now)?.threadId === threadId || moved.has(threadId);
        if (!wanted || !shortHeld(held) || held.messages[0]?.id !== first || now.loadingOlder[threadId]) return;
        asks.set(threadId, (asks.get(threadId) ?? 0) + 1);
        dispatch({ type: "loadOlderMessages", threadId });
      });
    }
  };
  check();
  return store.subscribe(check);
}

/** Each pinnable page's newest version as live frames carry it, whether or not its row is held. */
const pageVersions = new Map<string, string>();
const pageListeners = new Set<() => void>();
const pageKey = (threadId: string, messageId: string) => `${threadId}:${messageId}`;

export function noteAppPagePatch(threadId: string, message: Pick<Message, "id" | "app">): void {
  if (!message.app) return;
  const version = `${message.app.doc}:${message.app.rev ?? 0}`;
  const key = pageKey(threadId, message.id);
  if (pageVersions.get(key) === version) return;
  pageVersions.delete(key);
  pageVersions.set(key, version);
  if (pageVersions.size > 100) pageVersions.delete(pageVersions.keys().next().value!);
  for (const listener of pageListeners) listener();
}

/** The version the newest frame gave a page in a chat, "" before any frame named it. */
export function useAppPagePatch(threadId: string, messageId: string): string {
  const subscribe = useCallback((listener: () => void) => {
    pageListeners.add(listener);
    return () => { pageListeners.delete(listener); };
  }, []);
  return useSyncExternalStore(subscribe, () => pageVersions.get(pageKey(threadId, messageId)) ?? "", () => "");
}
