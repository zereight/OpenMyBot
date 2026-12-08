import { useEffect, useState } from "react";
import { api } from "@/state/store";
import { useStoreSelector } from "@/state/store-select";
import type { SlashSkill } from "./composer-commands";

export interface SkillChip extends SlashSkill {
  pinned: boolean;
}

interface FrequentSkillsResponse {
  skills?: Array<{ name?: unknown; description?: unknown; pinned?: unknown }>;
}

function frequentSkillsIn(body: FrequentSkillsResponse | null | undefined): SkillChip[] {
  return (body?.skills ?? []).flatMap((skill) =>
    typeof skill.name === "string"
      ? [{ name: skill.name, description: typeof skill.description === "string" ? skill.description : "", pinned: skill.pinned === true }]
      : []);
}

export function useFrequentSkills(botId: string | undefined, threadId: string, lastSlashLineId: string | undefined): SkillChip[] {
  const [found, setFound] = useState<{ botId: string; threadId: string; list: SkillChip[] } | null>(null);
  const pinnedSkills = useStoreSelector((state) => state.config?.pinnedSkills?.join(" ") ?? "");
  useEffect(() => {
    if (!botId) return;
    let cancelled = false;
    const settle = (list: SkillChip[]) => { if (!cancelled) setFound({ botId, threadId, list }); };
    api(`/api/bots/${botId}/frequent-skills?threadId=${encodeURIComponent(threadId)}`)
      .then((body) => settle(frequentSkillsIn(body as FrequentSkillsResponse)))
      .catch(() => settle([]));
    return () => { cancelled = true; };
  }, [botId, threadId, lastSlashLineId, pinnedSkills]);
  return found && found.botId === botId && found.threadId === threadId ? found.list : [];
}
