import { api, type ConfigStatus } from "@/state/store";
import type { StoreRef } from "@/state/store-ref-context";
import { useStoreSelector } from "@/state/store-select";

const NONE: readonly string[] = [];
let saving: Promise<void> = Promise.resolve();

export function usePinnedSkills(): readonly string[] {
  return useStoreSelector((state) => state.config?.pinnedSkills ?? NONE);
}

export function setSkillPinned(store: StoreRef, name: string, pinned: boolean): Promise<void> {
  saving = saving.then(async () => {
    const current = store.state().config?.pinnedSkills ?? [];
    if (current.includes(name) === pinned) return;
    const pinnedSkills = pinned ? [...current, name] : current.filter((entry) => entry !== name);
    const config = await api<ConfigStatus>("/api/config", { method: "PUT", body: JSON.stringify({ pinnedSkills }), timeoutMs: 10_000 });
    store.dispatch({ type: "configStatus", config });
  }).catch((cause: unknown) => store.dispatch({ type: "error", message: cause instanceof Error ? cause.message : String(cause) }));
  return saving;
}
