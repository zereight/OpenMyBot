import { pageServed, promotionsEnabled, skillBurgerEnabled, skillsLibraryEnabled, suggestedRepliesEnabled, threadTabsEnabled, type ServedPage } from "@/lib/feature-flags";
import type { ConfigStatus } from "@/state/store";
import { useStoreSelector } from "@/state/store-select";

/** Switches on Settings → Features, kept in the place's config.json (`features.<name>`), so its server reads them too. */
export type Feature = "skillBurger" | "threadTabs" | "suggestedReplies" | "skillsLibrary" | "promotions";

const FEATURES: Record<Feature | ServedPage | "changes" | "work", (config: ConfigStatus | null | undefined) => boolean> = {
  skillBurger: skillBurgerEnabled,
  threadTabs: threadTabsEnabled,
  suggestedReplies: suggestedRepliesEnabled,
  skillsLibrary: skillsLibraryEnabled,
  promotions: promotionsEnabled,
  workflows: (config) => pageServed(config, "workflows"),
  skillFinder: (config) => pageServed(config, "skillFinder"),
  changes: (config) => config?.features?.changes === true,
  work: (config) => config?.features?.work === true && window.ogb?.remoteClient?.active !== true,
  teamMap: (config) => pageServed(config, "teamMap"),
};

/** Whether a switch on Settings → Features is on, or this place's server can serve a page. */
export function useFeature(name: Feature | ServedPage | "changes" | "work"): boolean {
  return useStoreSelector((state) => FEATURES[name](state.config));
}
