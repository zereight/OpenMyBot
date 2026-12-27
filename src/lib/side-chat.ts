import { useSyncExternalStore } from "react";

/** Per device: whether the side chat is open beside the chat. */
export const SIDE_CHAT_OPEN_KEY = "omb-side-chat-open";

function remembered(): boolean {
  try {
    return localStorage.getItem(SIDE_CHAT_OPEN_KEY) === "1";
  } catch {
    return false;
  }
}

let open = remembered();
const listeners = new Set<() => void>();

export function setSideChatOpen(next: boolean): void {
  if (next === open) return;
  open = next;
  try {
    if (next) localStorage.setItem(SIDE_CHAT_OPEN_KEY, "1");
    else localStorage.removeItem(SIDE_CHAT_OPEN_KEY);
  } catch {
    // Storage can be full or blocked; the panel still opens for this session.
  }
  for (const listener of listeners) listener();
}

export function useSideChatOpen(): boolean {
  return useSyncExternalStore((listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; }, () => open, () => false);
}
