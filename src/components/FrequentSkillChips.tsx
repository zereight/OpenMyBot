import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { ChevronDown, Pin, Sparkles } from "lucide-react";
import { cn } from "@/lib/cn";
import { t } from "@/lib/i18n";
import type { SkillChip } from "@/lib/use-frequent-skills";
import { scrollTabsWithWheel } from "./computer-panel-tabs";
import { MENU_SHEET } from "./menu-recipe";
import { useMenuMotion } from "./MenuMotion";

function morePastEnd(row: HTMLElement): boolean {
  return Math.abs(row.scrollLeft) + row.clientWidth < row.scrollWidth - 1;
}

function skillTitle(skill: SkillChip): string {
  return skill.description ? `/${skill.name}\n${skill.description}` : `/${skill.name}`;
}

function PinnedSkillsFolder({ skills, onPick, onOpen }: { skills: readonly SkillChip[]; onPick: (name: string) => void; onOpen: () => void }) {
  const [open, setOpen] = useState(false);
  const motion = useMenuMotion(open);
  const wrapperRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const closeOutside = (event: MouseEvent) => {
      if (!wrapperRef.current?.contains(event.target as Node)) setOpen(false);
    };
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(false);
    };
    const closeOnTyping = () => setOpen(false);
    document.addEventListener("mousedown", closeOutside);
    document.addEventListener("keydown", closeOnEscape);
    document.addEventListener("input", closeOnTyping);
    return () => {
      document.removeEventListener("mousedown", closeOutside);
      document.removeEventListener("keydown", closeOnEscape);
      document.removeEventListener("input", closeOnTyping);
    };
  }, [open]);
  return (
    <div ref={wrapperRef} className="relative shrink-0">
      <button type="button" data-pinned-skills-folder aria-haspopup="menu" aria-expanded={open}
        onMouseDown={(event) => event.preventDefault()} onClick={() => { if (!open) onOpen(); setOpen(!open); }}
        className="ui-pill gap-1.5 px-2.5">
        <Pin size={13} aria-hidden="true" className="shrink-0 fill-current text-accent-text" />
        <span>{t("composer.pinnedFolder.label", { count: skills.length })}</span>
        <ChevronDown size={13} aria-hidden="true" className={cn("shrink-0 transition-transform duration-150", open && "rotate-180")} />
      </button>
      {motion.shown && (
        <div role="menu" data-pinned-skills-menu aria-label={t("composer.pinnedFolder.aria")} {...motion.exitProps}
          className={cn("absolute bottom-full start-0 z-20 mb-2 max-h-72 w-72 max-w-[calc(100vw-2rem)] overflow-y-auto overscroll-contain", MENU_SHEET, motion.className)}>
          {skills.map((skill) => (
            <button key={skill.name} type="button" role="menuitem" data-pinned-skill={skill.name} title={skillTitle(skill)}
              onMouseDown={(event) => event.preventDefault()} onClick={() => { setOpen(false); onPick(skill.name); }}
              className="flex h-8 w-full shrink-0 items-center gap-2 rounded-md px-2 text-start text-[14px] text-ink hover:bg-menu-hover focus-visible:bg-menu-hover focus-visible:outline-none">
              <Pin size={13} aria-hidden="true" className="shrink-0 fill-current text-accent-text" />
              <span className="min-w-0 truncate">{`/${skill.name}`}</span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

export function FrequentSkillChips({ skills, onPick, onOpenFolder }: {
  skills: readonly SkillChip[];
  onPick: (name: string) => void;
  onOpenFolder: () => void;
}) {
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
  const pinned = skills.filter((skill) => skill.pinned);
  const frequent = skills.filter((skill) => !skill.pinned);
  return (
    <div className="mb-2 flex min-w-0 gap-1.5">
      {pinned.length > 0 && <PinnedSkillsFolder skills={pinned} onPick={onPick} onOpen={onOpenFolder} />}
      <div ref={ref} data-frequent-skills role="toolbar" aria-label={t("composer.frequentSkills.aria")}
        onScroll={(event) => setMore(morePastEnd(event.currentTarget))} onWheel={scrollTabsWithWheel}
        className={cn("flex min-w-0 flex-1 gap-1.5 overflow-x-auto overscroll-x-contain [scrollbar-width:none]", more && "fade-end")}>
        {frequent.map((skill) => (
          <button key={skill.name} type="button" data-frequent-skill={skill.name} title={skillTitle(skill)}
            onMouseDown={(event) => event.preventDefault()} onClick={() => onPick(skill.name)}
            className="ui-pill max-w-[14rem] shrink-0 gap-1.5 px-2.5">
            <Sparkles size={13} aria-hidden="true" className="shrink-0 text-accent-text" />
            <span className="min-w-0 truncate">{`/${skill.name}`}</span>
          </button>
        ))}
      </div>
    </div>
  );
}
