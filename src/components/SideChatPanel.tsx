import { X } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { useCaptionChrome } from "@/components/DesktopCapabilities";
import { formatTime } from "@/lib/clock-time";
import { t } from "@/lib/i18n";
import { isNewChatThread } from "@/state/new-chat";
import { useRoomPanel } from "@/lib/room-panel";
import { setSideChatOpen } from "@/lib/side-chat";
import { useInboxPanel } from "@/state/inbox";
import { askProgress, useSideProgress } from "@/state/side-progress";
import { dismissSideQuestion, type SideQuestionTarget } from "@/state/side-question";
import { currentTaskBot, visibleMessages, type Bot } from "@/state/store";
import { useStoreSelector } from "@/state/store-select";
import { useSidePanelLeave } from "./bot-panel/side-panel";
import { ChatMarkdown } from "./ChatMarkdown";
import { PANEL_MIN_WIDTH, useComputerPanelResize } from "./computer-panel-resize";
import { SideConversation, SideQuestionFork } from "./SideQuestionDrawer";

/** Beside a bot's chat: how it is going, kept up to date by itself, and questions about it that stay out of it. One
 * panel has that side at a time: this one gives way when another opens. */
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
  const mark = last ? `${last.id}:${last.tool?.ok ?? ""}` : "";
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
        {target && <Progress key={threadId} target={target} mark={mark} working={bot.busy === true} />}
        {target ? <SideConversation key={`talk:${threadId}`} target={target} />
          : <p className="px-3 text-[13px] leading-[18px] text-ink-secondary">{t("sideChat.empty")}</p>}
      </div>
    </aside>
  );
}

function Progress({ target, mark, working }: { target: SideQuestionTarget; mark: string; working: boolean }) {
  const note = useSideProgress(target, mark, working);
  const [openedAt] = useState(() => note?.at);
  // An AI with no small model answers with no note: nothing to wait for the next time either.
  if (!note || (!note.text && !note.failed && (!note.asking || note.at > 0))) return null;
  return (
    <section aria-label={t("sideChat.progress")} data-side-progress="" className="mx-3 mb-3 flex h-46 max-h-[45%] shrink-0 flex-col rounded-xl bg-card px-3 py-2.5">
      <div className="mb-1 flex shrink-0 items-baseline gap-2">
        <h3 className="min-w-0 flex-1 truncate text-[13px] font-medium leading-[18px] text-ink">{t("sideChat.progress")}</h3>
        {note.text && <span className="shrink-0 text-[12px] leading-4 text-ink-tertiary">{t("sideChat.updated", { time: formatTime(note.at) })}</span>}
      </div>
      <div dir="auto" aria-live={openedAt === note.at ? undefined : "polite"} className="settings-scroll min-h-0 flex-1 overflow-x-hidden overflow-y-auto overscroll-contain text-[13px] leading-[18px] text-ink-secondary">
        {note.text ? <ChatMarkdown text={note.text} /> : note.asking ? t("sideChat.reading") : null}
      </div>
      {note.failed && (
        <div role="alert" className="mt-1 flex shrink-0 items-center gap-2 text-[13px] leading-[18px] text-ink-secondary">
          <span className="min-w-0 flex-1">{t("sideChat.progressFailed")}</span>
          <button type="button" className="ui-button ui-button-sm shrink-0" onClick={() => void askProgress(target, note.mark)}>{t("chat.retry")}</button>
        </div>
      )}
    </section>
  );
}
