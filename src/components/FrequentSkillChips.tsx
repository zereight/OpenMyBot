import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { ChevronDown, Pin, Search, Sparkles, X } from "lucide-react";
import { cn } from "@/lib/cn";
import { withSkillCall } from "@/lib/composer-commands";
import { t } from "@/lib/i18n";
import { isTypeaheadKey } from "@/lib/menu-keys";
import { imeComposing } from "@/lib/send-key";
import { filterAndRankSkills } from "@/lib/skill-search";
import { useFrequentSkills, type SkillChip } from "@/lib/use-frequent-skills";
import { usePopoverDismiss } from "@/hooks/use-popover-dismiss";
import { visibleMessages } from "@/state/snapshot-navigation";
import type { Bot } from "@/state/store";
import { scrollTabsWithWheel } from "./computer-panel-tabs";
import { MENU_ROW, MENU_SHEET } from "./menu-recipe";
import { useMenuMotion } from "./MenuMotion";
import { nextMenuIndex } from "./SidebarPopoverMenu";

function morePastEnd(row: HTMLElement): boolean {
  return Math.abs(row.scrollLeft) + row.clientWidth < row.scrollWidth - 1;
}

function skillTitle(skill: SkillChip): string {
  return skill.description ? `/${skill.name}\n${skill.description}` : `/${skill.name}`;
}

function isCoarsePointer(): boolean {
  return typeof window !== "undefined" && typeof window.matchMedia === "function" && window.matchMedia("(pointer: coarse)").matches;
}

function PinnedSkillsFolder({ skills, onPick, onOpen }: { skills: readonly SkillChip[]; onPick: (name: string) => void; onOpen: () => void }) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const motion = useMenuMotion(open);
  const wrapperRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const openedByKeyboard = useRef(false);

  const close = () => {
    setOpen(false);
    setQuery("");
  };

  usePopoverDismiss(open, wrapperRef, close);

  useEffect(() => {
    if (!open) return;
    if (openedByKeyboard.current || !isCoarsePointer()) {
      searchRef.current?.focus({ preventScroll: true });
    }
    const closeOnTyping = (event: Event) => {
      if (event.target instanceof Node && wrapperRef.current?.contains(event.target)) return;
      close();
    };
    document.addEventListener("input", closeOnTyping);
    return () => document.removeEventListener("input", closeOnTyping);
  }, [open]);

  const normalizedQuery = query.trim().replace(/^\/+/, "");
  const filtered = useMemo(
    () => filterAndRankSkills(skills, normalizedQuery, (skill) => ({ name: skill.name, secondary: [skill.description] })),
    [skills, normalizedQuery],
  );

  const rows = () => [...(menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? [])];

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (imeComposing(event.nativeEvent)) {
      event.nativeEvent.stopPropagation();
      return;
    }
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      if (query) {
        setQuery("");
        searchRef.current?.focus();
      } else {
        close();
        triggerRef.current?.focus();
      }
      return;
    }
    if (event.key === "Tab") {
      event.preventDefault();
      close();
      triggerRef.current?.focus();
      return;
    }
    const list = rows();
    if (event.target === searchRef.current) {
      if (event.key === "ArrowDown") {
        if (list.length === 0) return;
        event.preventDefault();
        list[0]?.focus();
        return;
      }
      if (event.key === "Enter") {
        event.preventDefault();
        const first = filtered[0];
        if (!first) return;
        close();
        onPick(first.name);
        return;
      }
      return;
    }
    const index = list.indexOf(document.activeElement as HTMLButtonElement);
    if (event.key === "ArrowUp" && index === 0) {
      event.preventDefault();
      searchRef.current?.focus();
      return;
    }
    const next = nextMenuIndex(event.key, index, list.length);
    if (next !== null) {
      event.preventDefault();
      list[next]?.focus();
      return;
    }
    if (isTypeaheadKey(event)) searchRef.current?.focus();
  };

  return (
    <div ref={wrapperRef} className="relative shrink-0">
      <button ref={triggerRef} type="button" data-pinned-skills-folder aria-haspopup="dialog" aria-expanded={open}
        onMouseDown={(event) => event.preventDefault()}
        onClick={(event) => {
          if (open) {
            close();
            triggerRef.current?.focus();
            return;
          }
          openedByKeyboard.current = event.detail === 0;
          onOpen();
          setOpen(true);
        }}
        className="ui-pill gap-1.5 px-2.5">
        <Pin size={13} aria-hidden="true" className="shrink-0 fill-current text-accent-text" />
        <span>{t("composer.pinnedFolder.label", { count: skills.length })}</span>
        <ChevronDown size={13} aria-hidden="true" className={cn("shrink-0 transition-transform duration-150", open && "rotate-180")} />
      </button>
      {motion.shown && (
        <div ref={menuRef} role="dialog" aria-modal="false" data-pinned-skills-menu aria-label={t("composer.pinnedFolder.aria")}
          onKeyDown={onKeyDown} {...motion.exitProps}
          className={cn(MENU_SHEET, "group/pinned absolute bottom-full start-0 z-20 mb-2 max-h-72 w-72 max-w-[calc(100vw-2rem)] gap-0 overflow-hidden p-0", motion.className)}>
          <div className="group/search flex h-9 shrink-0 items-center gap-2 border-b border-ink/10 pl-3 pr-2 focus-within:border-focus">
            <Search size={14} aria-hidden="true" className="shrink-0 text-ink-tertiary group-focus-within/search:text-ink-secondary" />
            <input
              ref={searchRef}
              type="text"
              dir="auto"
              data-pinned-skills-search
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder={t("composer.pinnedFolder.searchPlaceholder")}
              aria-label={t("composer.pinnedFolder.searchPlaceholder")}
              className="min-w-0 flex-1 bg-transparent text-[13px] leading-[18px] text-ink outline-none placeholder:text-ink-tertiary"
            />
            {query && (
              <button
                type="button"
                tabIndex={-1}
                data-pinned-skills-clear
                aria-label={t("composer.pinnedFolder.clearSearch")}
                onMouseDown={(event) => event.preventDefault()}
                onClick={() => {
                  setQuery("");
                  searchRef.current?.focus();
                }}
                className="relative flex size-5 shrink-0 items-center justify-center rounded-full text-ink-tertiary hover:bg-ink/[0.06] hover:text-ink after:absolute after:-inset-2">
                <X size={13} aria-hidden="true" />
              </button>
            )}
          </div>
          <div role="menu" aria-label={t("composer.pinnedFolder.aria")} className="flex min-h-0 flex-1 flex-col gap-0.5 overflow-y-auto overscroll-contain p-1.5">
            {filtered.length === 0 ? (
              <div role="status" data-pinned-skills-empty className="px-2 py-4 text-center text-[12px] text-ink-tertiary">
                {t("composer.pinnedFolder.noMatch")}
              </div>
            ) : (
              filtered.map((skill, index) => (
                <button key={skill.name} type="button" role="menuitem" tabIndex={-1} data-pinned-skill={skill.name} title={skillTitle(skill)}
                  onMouseDown={(event) => event.preventDefault()} onClick={() => { close(); onPick(skill.name); }}
                  className={cn(MENU_ROW, index === 0 && normalizedQuery && "group-has-[[data-pinned-skills-search]:focus]/pinned:bg-ink/[0.06]")}>
                  <Pin size={13} aria-hidden="true" className="shrink-0 fill-current text-accent-text" />
                  <span className="min-w-0 truncate">{`/${skill.name}`}</span>
                </button>
              ))
            )}
          </div>
        </div>
      )}
    </div>
  );
}

export function ComposerSkillChips({ bot, threadId, text, onEdit, onOpenFolder }: {
  bot: Bot | undefined;
  threadId: string;
  text: string;
  onEdit: (next: { text: string; caret: number }) => void;
  onOpenFolder: () => void;
}) {
  const lastSlashLineId = bot ? visibleMessages(bot).findLast((line) => line.role === "user" && line.text?.includes("/"))?.id : undefined;
  const skills = useFrequentSkills(bot?.id, threadId, lastSlashLineId);
  return <FrequentSkillChips skills={skills} onPick={(name) => onEdit(withSkillCall(text, name))} onOpenFolder={onOpenFolder} />;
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
      {frequent.length > 0 && (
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
      )}
    </div>
  );
}
