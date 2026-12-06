import { Pin, Sparkles } from "lucide-react";
import { t } from "@/lib/i18n";
import type { SkillChip } from "@/lib/use-frequent-skills";

export function FrequentSkillChips({ skills, onPick }: { skills: readonly SkillChip[]; onPick: (name: string) => void }) {
  if (!skills.length) return null;
  return (
    <div data-frequent-skills role="toolbar" aria-label={t("composer.frequentSkills.aria")}
      className="mb-2 flex min-w-0 gap-1.5 overflow-x-auto [scrollbar-width:none]">
      {skills.map((skill) => {
        const Icon = skill.pinned ? Pin : Sparkles;
        return (
          <button key={skill.name} type="button" data-frequent-skill={skill.name} data-pinned={skill.pinned || undefined}
            title={skill.description || undefined}
            onMouseDown={(event) => event.preventDefault()} onClick={() => onPick(skill.name)}
            className="ui-pill max-w-[14rem] shrink-0 gap-1.5 px-2.5">
            <Icon size={13} aria-hidden="true" className="shrink-0 text-accent-text" />
            <span className="min-w-0 truncate">{`/${skill.name}`}</span>
          </button>
        );
      })}
    </div>
  );
}
