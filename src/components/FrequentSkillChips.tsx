import { useLayoutEffect, useRef, useState } from "react";
import { Pin, Sparkles } from "lucide-react";
import { cn } from "@/lib/cn";
import { t } from "@/lib/i18n";
import type { SkillChip } from "@/lib/use-frequent-skills";
import { scrollTabsWithWheel } from "./computer-panel-tabs";

function morePastEnd(row: HTMLElement): boolean {
  return Math.abs(row.scrollLeft) + row.clientWidth < row.scrollWidth - 1;
}

export function FrequentSkillChips({ skills, onPick }: { skills: readonly SkillChip[]; onPick: (name: string) => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const [more, setMore] = useState(false);
  useLayoutEffect(() => {
    const row = ref.current;
    if (!row) return;
    const measure = () => setMore(morePastEnd(row));
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(row);
    return () => observer.disconnect();
  }, [skills]);
  if (!skills.length) return null;
  return (
    <div ref={ref} data-frequent-skills role="toolbar" aria-label={t("composer.frequentSkills.aria")}
      onScroll={(event) => setMore(morePastEnd(event.currentTarget))} onWheel={scrollTabsWithWheel}
      className={cn("mb-2 flex min-w-0 gap-1.5 overflow-x-auto overscroll-x-contain [scrollbar-width:none]", more && "fade-end")}>
      {skills.map((skill) => {
        const Icon = skill.pinned ? Pin : Sparkles;
        return (
          <button key={skill.name} type="button" data-frequent-skill={skill.name} data-pinned={skill.pinned || undefined}
            title={skill.description ? `/${skill.name}\n${skill.description}` : `/${skill.name}`}
            onMouseDown={(event) => event.preventDefault()} onClick={() => onPick(skill.name)}
            className="ui-pill max-w-[14rem] shrink-0 gap-1.5 px-2.5">
            <Icon size={13} aria-hidden="true" className={cn("shrink-0 text-accent-text", skill.pinned && "fill-current")} />
            <span className="min-w-0 truncate">{`/${skill.name}`}</span>
          </button>
        );
      })}
    </div>
  );
}
