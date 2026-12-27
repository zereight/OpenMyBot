import { Check, Circle, Flag, Hand, Play, RefreshCw, X, type LucideIcon } from "lucide-react";
import { useEffect, useMemo, useRef } from "react";
import { useCaptionChrome } from "@/components/DesktopCapabilities";
import { cn } from "@/lib/cn";
import { formatTime } from "@/lib/clock-time";
import { t } from "@/lib/i18n";
import { isNewChatThread } from "@/state/new-chat";
import { useRoomPanel } from "@/lib/room-panel";
import { setSideChatOpen } from "@/lib/side-chat";
import { useInboxPanel } from "@/state/inbox";
import { drawProgress, useSideProgress, type ProgressMap, type ProgressState } from "@/state/side-progress";
import { dismissSideQuestion, type SideQuestionTarget } from "@/state/side-question";
import { currentTaskBot, visibleMessages, type Bot } from "@/state/store";
import { useStoreSelector } from "@/state/store-select";
import { useSidePanelLeave } from "./bot-panel/side-panel";
import { PANEL_MIN_WIDTH, useComputerPanelResize } from "./computer-panel-resize";
import { SideConversation, SideQuestionFork } from "./SideQuestionDrawer";

/** Beside a bot's chat: how it is going, drawn when asked, and questions about it that stay out of it. One panel has
 * that side at a time: this one gives way when another opens. */
export function SideChatPanel({ bot: profile }: { bot: Bot }) {
  const bot = useMemo(() => currentTaskBot(profile), [profile]);
  const { dragProps } = useCaptionChrome();
  const { panelWidth, maxWidth, separatorRef, separatorWidth, onSeparatorKeyDown, onResizeStart, onResizeMove, onResizeEnd } = useComputerPanelResize({ key: "omb-side-chat-width" });
  const asideRef = useRef<HTMLElement>(null);
  useSidePanelLeave(asideRef);
  const inboxOpen = useInboxPanel().open, roomPanel = useRoomPanel();
  const otherOpen = useStoreSelector((s) => s.computerOpen || s.settingsOpen || s.inspectorOpen || s.activityOpen || s.notificationsOpen || Boolean(s.forkPanel)) || inboxOpen || roomPanel !== null;
  const hadOther = useRef(otherOpen);
  useEffect(() => {
    if (otherOpen && !hadOther.current) setSideChatOpen(false);
    hadOther.current = otherOpen;
  }, [otherOpen]);
  const { id: botId, threadId } = bot;
  const target = useMemo(() => (isNewChatThread(threadId) ? null : { botId, threadId }), [botId, threadId]);
  const last = visibleMessages(bot).at(-1);
  const mark = last ? `${last.id}:${last.tool?.ok ?? ""}:${bot.busy === true}` : "";
  const close = () => {
    dismissSideQuestion();
    setSideChatOpen(false);
    document.querySelector<HTMLTextAreaElement>('main [data-tour="composer"] textarea')?.focus();
  };
  return (
    <aside ref={asideRef} aria-label={t("sideChat.title")} data-side-question="" style={{ width: panelWidth, ["--side-panel-w" as string]: `${panelWidth}px` }}
      onKeyDown={(event) => {
        if (event.key !== "Escape" || event.defaultPrevented || event.nativeEvent.isComposing) return;
        event.stopPropagation();
        close();
      }}
      className="flex h-full shrink-0 flex-col border-s-[0.5px] border-edge bg-app md:animate-panel-beside-in rtl:[--side-panel-toward:-1] motion-reduce:animate-none">
      <div className="relative flex min-h-0 flex-1 flex-col">
        <div ref={separatorRef} role="separator" aria-orientation="vertical" aria-label={t("computer.resizeAria")}
          aria-valuemin={PANEL_MIN_WIDTH} aria-valuemax={maxWidth} aria-valuenow={separatorWidth ?? undefined} tabIndex={0}
          onKeyDown={onSeparatorKeyDown} onPointerDown={onResizeStart} onPointerMove={onResizeMove} onPointerUp={onResizeEnd} onPointerCancel={onResizeEnd}
          className="absolute inset-y-0 start-0 z-10 w-1.5 cursor-col-resize hover:bg-accent/40 focus-visible:bg-accent/60" />
        <header {...dragProps} className="flex shrink-0 items-center gap-2 px-3 py-2.5">
          <div className="min-w-0 flex-1">
            <h2 className="truncate text-[15px] font-semibold leading-5 text-ink">{t("sideChat.title")}</h2>
            <p className="truncate text-[12px] leading-4 text-ink-secondary">{t("sideQuestion.note")}</p>
          </div>
          {target && <SideQuestionFork target={target} />}
          <button type="button" className="ui-icon-button shrink-0" aria-label={t("sideChat.close")} title={t("sideChat.close")} onClick={close}><X size={16} aria-hidden="true" /></button>
        </header>
        {target && <Progress key={threadId} target={target} mark={mark} />}
        {target ? <SideConversation key={`talk:${threadId}`} target={target} />
          : <p className="px-3 text-[13px] leading-[18px] text-ink-secondary">{t("sideChat.empty")}</p>}
      </div>
    </aside>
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
