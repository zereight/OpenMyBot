import type { RefObject } from "react";
import { BookOpen, GitFork, MessageCircleQuestion, Pin, Sparkles, Target } from "lucide-react";
import { cn } from "@/lib/cn";
import { t } from "@/lib/i18n";
import type { ComposerSlashCommand } from "@/lib/composer-commands";
import { setSkillPinned, usePinnedSkills } from "@/lib/pinned-skills";
import { useOwnerOrAdmin } from "@/lib/use-owner-or-admin";
import { useStoreRef } from "@/state/store-ref";
import { MAX_PINNED_SKILLS } from "../../shared/skill-command";
import type { MenuMotion } from "./MenuMotion";

function PinSkillButton({ name, pinned, full, highlighted }: { name: string; pinned: boolean; full: boolean; highlighted: boolean }) {
  const store = useStoreRef();
  const blocked = full && !pinned;
  const label = t(pinned ? "composer.skillPin.remove" : blocked ? "composer.skillPin.full" : "composer.skillPin.add", { name, max: MAX_PINNED_SKILLS });
  return (
    <button
      type="button"
      data-skill-pin={name}
      tabIndex={-1}
      aria-pressed={pinned}
      aria-label={label}
      title={label}
      disabled={blocked}
      onMouseDown={(event) => event.preventDefault()}
      onClick={() => void setSkillPinned(store, name, !pinned)}
      className={cn("absolute end-2 top-1/2 flex size-7 -translate-y-1/2 items-center justify-center rounded-md transition-transform duration-150 ease-[cubic-bezier(0.22,1,0.36,1)] after:absolute after:-inset-2",
        pinned ? "text-accent motion-safe:active:scale-90" : blocked ? "cursor-not-allowed text-ink-tertiary/40" : "text-ink-tertiary hover:text-ink motion-safe:active:scale-90",
        pinned || highlighted ? "opacity-100" : "opacity-0 group-hover/command:opacity-100 touch:opacity-100 focus-visible:opacity-100")}
    >
      <Pin size={14} aria-hidden="true" className={cn(pinned && "fill-current")} />
    </button>
  );
}

/** The composer's / list: room commands like /goal, then the bot's skills. */
export function SlashCommandMenu({ listRef, motion, commands, highlight, onPick, onHighlight }: {
  listRef: RefObject<HTMLDivElement | null>;
  motion: MenuMotion;
  commands: ComposerSlashCommand[];
  highlight: number;
  onPick: (command: ComposerSlashCommand) => void;
  onHighlight: (index: number) => void;
}) {
  const pinnedSkills = usePinnedSkills();
  const canPin = useOwnerOrAdmin() === true;
  if (!motion.shown) return null;
  const full = pinnedSkills.length >= MAX_PINNED_SKILLS;
  return (
    <div
      ref={listRef}
      role="listbox"
      aria-label={t("composer.commands.aria")}
      className={cn("absolute bottom-full left-2 z-20 mb-2 max-h-80 w-80 max-w-[calc(100%-1rem)] overflow-x-hidden overflow-y-auto overscroll-contain rounded-xl border border-hairline/40 bg-raised shadow-lg", motion.className)} {...motion.exitProps}
    >
      <div className="border-b border-hairline/20 px-3 py-2 text-[10px] font-semibold uppercase tracking-[0.08em] text-ink-secondary">
        {t("composer.commands.title")}
      </div>
      {commands.map((command, index) => (
        <div key={`${command.kind}:${command.id}`} className="group/command relative" onMouseEnter={() => onHighlight(index)}>
          <button
            data-command-index={index}
            type="button"
            role="option"
            aria-selected={index === highlight}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => onPick(command)}
            className={cn(
              "flex w-full items-center gap-3 px-3 py-2.5 text-left",
              canPin && command.kind === "skill" && "pe-11",
              index === highlight ? "bg-raised-hover" : "",
            )}
          >
            <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-accent/10 text-accent">
              {command.kind === "skill" ? (
                <Sparkles size={15} aria-hidden="true" />
              ) : command.id === "goal" ? (
                <Target size={15} aria-hidden="true" />
              ) : command.id === "fork" ? (
                <GitFork size={15} aria-hidden="true" />
              ) : command.id === "btw" ? (
                <MessageCircleQuestion size={15} aria-hidden="true" />
              ) : (
                <BookOpen size={15} aria-hidden="true" />
              )}
            </span>
            <span className="min-w-0 flex-1">
              <span className="flex min-w-0 items-center gap-2">
                <span className="truncate text-[14px] font-medium text-accent">{command.label}</span>
                {command.kind === "skill" && (
                  <span className="shrink-0 rounded-full bg-accent/10 px-1.5 text-[11px] font-medium leading-4 text-accent">{t("composer.command.skillTag")}</span>
                )}
              </span>
              <span className="block truncate text-xs text-ink-secondary">
                {command.description}
              </span>
            </span>
          </button>
          {canPin && command.kind === "skill" && (
            <PinSkillButton name={command.id} pinned={pinnedSkills.includes(command.id)} full={full} highlighted={index === highlight} />
          )}
        </div>
      ))}
    </div>
  );
}
