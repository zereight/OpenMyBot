import { Check, Circle, Flag, Hand, Play, RefreshCw, X, type LucideIcon } from "lucide-react";
import { useMemo } from "react";
import { cn } from "@/lib/cn";
import { formatTime } from "@/lib/clock-time";
import { t } from "@/lib/i18n";
import { isNewChatThread } from "@/state/new-chat";
import { drawProgress, useSideProgress, type ProgressMap, type ProgressState } from "@/state/side-progress";
import { dismissSideQuestion, type SideQuestionTarget } from "@/state/side-question";
import { currentTaskBot, visibleMessages, type Bot } from "@/state/store";
import { BesidePanel } from "./BesidePanel";
import { SideConversation, SideQuestionFork } from "./SideQuestionDrawer";

/** Beside a bot's chat: how it is going, drawn when asked, and questions about it that stay out of it. */
export function SideChatPanel({ bot: profile }: { bot: Bot }) {
  const bot = useMemo(() => currentTaskBot(profile), [profile]);
  const { id: botId, threadId } = bot;
  const target = useMemo(() => (isNewChatThread(threadId) ? null : { botId, threadId }), [botId, threadId]);
  const last = visibleMessages(bot).at(-1);
  const mark = last ? `${last.id}:${last.tool?.ok ?? ""}:${bot.busy === true}` : "";
  return (
    <BesidePanel title={t("sideChat.title")} note={t("sideQuestion.note")} closeLabel={t("sideChat.close")} onClosed={dismissSideQuestion} data-side-question=""
      actions={target && <SideQuestionFork target={target} />}>
      {target && <Progress key={threadId} target={target} mark={mark} />}
      {target ? <SideConversation key={`talk:${threadId}`} target={target} />
        : <p className="px-3 text-[13px] leading-[18px] text-ink-secondary">{t("sideChat.empty")}</p>}
    </BesidePanel>
  );
}

const LOOK: Record<ProgressState, { icon: LucideIcon; dot: string; bar: string; words: string }> = {
  done: { icon: Check, dot: "bg-success/15 text-success", bar: "bg-success", words: "text-ink-secondary" },
  failed: { icon: X, dot: "bg-danger/15 text-danger", bar: "bg-danger", words: "text-ink" },
  now: { icon: Play, dot: "bg-accent text-white", bar: "bg-accent", words: "font-medium text-ink" },
  waits: { icon: Hand, dot: "bg-warning/15 text-warning", bar: "bg-warning", words: "font-medium text-ink" },
  next: { icon: Circle, dot: "border border-dashed border-ink/35 text-transparent", bar: "bg-ink/15", words: "text-ink-tertiary" },
};

function Progress({ target, mark }: { target: SideQuestionTarget; mark: string }) {
  const progress = useSideProgress(target.threadId);
  const { map = null, asking = false, failed = false } = progress ?? {};
  return (
    <section aria-label={t("sideChat.progress")} data-side-progress="" className="mx-3 mb-3 flex max-h-[55%] shrink-0 flex-col rounded-xl bg-card px-3 py-2.5">
      <div className="flex shrink-0 items-center gap-2">
        <h3 className="shrink-0 text-[13px] font-medium leading-[18px] text-ink">{t("sideChat.progress")}</h3>
        <span className="min-w-0 flex-1 truncate text-[12px] leading-4 text-ink-tertiary">
          {map && progress && t(progress.mark === mark ? "sideChat.asOf" : "sideChat.behind", { time: formatTime(progress.at) })}
        </span>
        <button type="button" className="ui-button ui-button-sm shrink-0" disabled={asking || !mark} aria-busy={asking} onClick={() => void drawProgress(target, mark)}>
          <RefreshCw size={14} aria-hidden="true" className={cn(asking && "animate-spin motion-reduce:animate-none")} />
          {t("sideChat.sync")}
        </button>
      </div>
      <div aria-live="polite" className="settings-scroll min-h-0 overflow-y-auto overscroll-contain text-[13px] leading-[18px]">
        {failed && <p className="pt-1.5 text-danger">{t("sideChat.progressFailed")}</p>}
        {map ? <ProgressFlow map={map} /> : !failed && <p className="pt-1.5 text-ink-secondary">{t(asking ? "sideChat.reading" : "sideChat.syncHint")}</p>}
      </div>
    </section>
  );
}

function ProgressFlow({ map }: { map: ProgressMap }) {
  return (
    <>
      <div aria-hidden="true" className="flex gap-1 pt-2.5">
        {map.steps.map((step, index) => <span key={index} className={cn("h-1.5 flex-1 rounded-full", LOOK[step.state].bar)} />)}
      </div>
      {map.goal && <p dir="auto" className="flex gap-2 pt-2.5 font-medium text-ink [overflow-wrap:anywhere]"><Flag size={14} aria-hidden="true" className="ms-[3px] mt-0.5 me-[3px] shrink-0 text-ink-secondary" />{map.goal}</p>}
      <ol className="pt-2">
        {map.steps.map((step, index) => {
          const { icon: Icon, dot, words } = LOOK[step.state];
          return (
            <li key={index} data-step={step.state} className="flex gap-2">
              <span aria-hidden="true" className="flex flex-col items-center">
                <span className={cn("flex size-5 shrink-0 items-center justify-center rounded-full", dot)}><Icon size={12} strokeWidth={2.5} /></span>
                {index < map.steps.length - 1 && <span className="my-0.5 min-h-2 w-px flex-1 bg-ink/20" />}
              </span>
              <span dir="auto" className={cn("min-w-0 flex-1 pb-2 pt-px [overflow-wrap:anywhere]", words)}>{step.text}</span>
              <span className="shrink-0 pt-0.5 text-[12px] leading-4 text-ink-tertiary">{t(`sideChat.step.${step.state}`)}</span>
            </li>
          );
        })}
      </ol>
    </>
  );
}
