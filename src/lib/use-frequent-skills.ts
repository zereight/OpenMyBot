import { useEffect, useState } from "react";
import { api } from "@/state/store";
import type { SlashSkill } from "./composer-commands";

interface FrequentSkillsResponse {
  skills?: Array<{ name?: unknown; description?: unknown }>;
}

function frequentSkillsIn(body: FrequentSkillsResponse | null | undefined): SlashSkill[] {
  return (body?.skills ?? []).flatMap((skill) =>
    typeof skill.name === "string" ? [{ name: skill.name, description: typeof skill.description === "string" ? skill.description : "" }] : []);
}

export function useFrequentSkills(botId: string | undefined, threadId: string, lastSlashLineId: string | undefined): SlashSkill[] {
  const [found, setFound] = useState<{ botId: string; threadId: string; list: SlashSkill[] } | null>(null);
  useEffect(() => {
    if (!botId) return;
    let cancelled = false;
    const settle = (list: SlashSkill[]) => { if (!cancelled) setFound({ botId, threadId, list }); };
    api(`/api/bots/${botId}/frequent-skills?threadId=${encodeURIComponent(threadId)}`)
      .then((body) => settle(frequentSkillsIn(body as FrequentSkillsResponse)))
      .catch(() => settle([]));
    return () => { cancelled = true; };
  }, [botId, threadId, lastSlashLineId]);
  return found && found.botId === botId && found.threadId === threadId ? found.list : [];
}
