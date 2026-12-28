import { ArrowUp, GitFork, MessageCircleQuestion, X } from "lucide-react";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { cn } from "@/lib/cn";
import { sideQuestionFromComposer } from "@/lib/composer-commands";
import { t } from "@/lib/i18n";
import {
  askSideQuestion, currentSideQuestion, dismissSideQuestion, forkSideQuestion, openSideQuestion, sideQuestionFor, useSideQuestion,
  type SideQuestionTarget,
} from "@/state/side-question";
import { showSideChat } from "@/lib/page-open";
import { isPlaceId } from "@/lib/place-chat";
import { SIDEBAR_INLINE, useMediaQuery } from "@/lib/use-media-query";
import { useStoreDispatch, useStoreSelector } from "@/state/store-select";
import { ChatMarkdown } from "./ChatMarkdown";
import { ELEVATED_CARD } from "./elevated";

/** `/btw <question>` in a bot's chat asks beside it; a bare `/btw` opens the place to type there. */
export function useComposerSideQuestion({ target, text, editText, stopDictation, focusComposer }: {
  target?: SideQuestionTarget;
  text: string;
  editText: (text: string) => void;
  stopDictation: () => void;
  focusComposer: () => void;
}) {
  const question = target ? sideQuestionFromComposer(text) : null;
  const dispatch = useStoreDispatch();
  const beside = useBesideChat(target);

  function submit() {
    if (!target || question === null) return;
    stopDictation();
    if (beside) showSideChat(dispatch);
    const open = currentSideQuestion();
    // One question at a time: a second one waits in the composer while the first is answered.
    if (question && sideQuestionFor(open, target) && open.status !== "idle") return openSideQuestion(target);
    editText("");
    if (question) void askSideQuestion(target, question);
    else openSideQuestion(target);
  }

  return { available: Boolean(target), target, command: question !== null, submit, focusComposer };
}

/** The side chat panel holds the conversation of the chat it is beside; anywhere else it is a drawer over the composer. */
function useBesideChat(target: SideQuestionTarget | undefined): boolean {
  const wide = useMediaQuery(SIDEBAR_INLINE, false);
  const main = useStoreSelector((state) => state.activeView === "chat" && state.forkPanel?.threadId !== target?.threadId);
  return wide && main && !isPlaceId(target?.botId ?? "") && window.ogb?.remoteClient?.active !== true;
}

/** `onClosed`: where focus goes once the drawer closes. */
export function SideQuestionDrawer({ target, onClosed }: { target: SideQuestionTarget; onClosed: () => void }) {
  const state = useSideQuestion();
  if (useBesideChat(target) || !sideQuestionFor(state, target)) return null;
  return (
    <section aria-label={t("sideQuestion.title")} data-side-question=""
      className={cn("mb-2 flex max-h-[min(50vh,440px)] flex-col overflow-hidden rounded-xl", ELEVATED_CARD)}>
      <header className="flex shrink-0 items-center gap-2 py-2 ps-3 pe-2">
        <MessageCircleQuestion size={14} aria-hidden="true" className="shrink-0 text-ink-secondary" />
        <h2 className="truncate text-[13px] font-medium leading-[18px] text-ink">{t("sideQuestion.title")}</h2>
        <span className="min-w-0 flex-1 truncate text-[12px] leading-4 text-ink-tertiary">{t("sideQuestion.note")}</span>
        <SideQuestionFork target={target} />
        <button type="button" className="ui-icon-button shrink-0" aria-label={t("sideQuestion.close")} title={t("sideQuestion.close")}
          onClick={() => { dismissSideQuestion(); onClosed(); }}>
          <X size={16} aria-hidden="true" />
        </button>
      </header>
      <SideConversation target={target} />
    </section>
  );
}

export function SideQuestionFork({ target }: { target: SideQuestionTarget }) {
  const state = useSideQuestion();
  const dispatch = useStoreDispatch();
  const shown = sideQuestionFor(state, target) ? state : null;
  return (
    <button type="button" className="ui-button ui-button-sm shrink-0" disabled={!shown?.sideId || shown.status !== "idle"}
      onClick={() => void forkSideQuestion(dispatch)}>
      <GitFork size={14} aria-hidden="true" />
      {shown?.status === "forking" ? t("sideQuestion.forking") : t("sideQuestion.fork")}
    </button>
  );
}

/** What was asked and answered beside the chat, and the field to ask more. */
export function SideConversation({ target }: { target: SideQuestionTarget }) {
  const state = useSideQuestion();
  const shown = sideQuestionFor(state, target) ? state : null;
  const [draft, setDraft] = useState("");
  // A follow-up typed into a closed conversation does not come back with the next one.
  const [draftSession, setDraftSession] = useState(shown?.session);
  if (draftSession !== shown?.session) {
    setDraftSession(shown?.session);
    if (draftSession !== undefined) setDraft("");
  }
  const fieldRef = useRef<HTMLTextAreaElement>(null);
  const logRef = useRef<HTMLDivElement>(null);
  const focus = shown?.focus ?? 0;
  const turns = shown?.turns.length ?? 0;

  useEffect(() => {
    if (focus) fieldRef.current?.focus();
  }, [focus]);
  useLayoutEffect(() => {
    const log = logRef.current;
    const asked = [...log?.querySelectorAll("[data-side-asked]") ?? []].at(-1);
    if (log && asked) log.scrollTop += asked.getBoundingClientRect().top - log.getBoundingClientRect().top;
  }, [turns, shown?.status, shown?.error]);

  const busy = shown !== null && shown.status !== "idle";
  const ask = () => {
    if (busy || !draft.trim()) return;
    void askSideQuestion(target, draft);
    setDraft("");
  };

  return (
    <>
      <div ref={logRef} className="min-h-0 flex-1 space-y-3 overflow-y-auto overscroll-contain px-3 pb-2">
        {turns === 0 && !busy && <p className="text-[13px] leading-[18px] text-ink-secondary">{t("sideQuestion.empty")}</p>}
        {shown?.turns.map((turn, index) => turn.role === "user"
          ? <p key={index} dir="auto" data-side-asked="" className="whitespace-pre-wrap text-[13px] font-medium leading-[18px] text-ink">{turn.text}</p>
          : <div key={index} dir="auto" className="text-[13px] leading-[18px] text-ink"><ChatMarkdown text={turn.text} /></div>)}
        {shown?.status === "asking" && <p role="status" className="text-[13px] leading-[18px] text-ink-tertiary">{t("sideQuestion.thinking")}</p>}
        {shown?.error && (
          <div role="alert" className="flex items-center gap-2 rounded-lg border border-danger/30 bg-danger/10 px-3 py-2 text-[13px] text-danger">
            <span className="min-w-0 flex-1">{shown.error.message}</span>
            {shown.error.retry !== undefined && (
              <button type="button" className="shrink-0 rounded px-2 py-1 font-medium hover:bg-danger/10"
                onClick={() => void askSideQuestion(target, shown.error!.retry!)}>
                {t("chat.retry")}
              </button>
            )}
          </div>
        )}
      </div>
      <div className="flex shrink-0 items-end gap-2 border-t border-hairline px-3 py-2">
        <textarea ref={fieldRef} dir="auto" rows={1} value={draft} aria-label={turns ? t("sideQuestion.followUp") : t("sideQuestion.field")}
          placeholder={turns ? t("sideQuestion.followUp") : t("sideQuestion.field")}
          className="max-h-24 min-h-7 min-w-0 flex-1 resize-none bg-transparent py-1 [field-sizing:content] text-[13px] leading-[18px] text-ink outline-none placeholder:text-ink-tertiary"
          onChange={(event) => setDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing) return;
            event.preventDefault();
            ask();
          }} />
        <button type="button" className="ui-icon-button shrink-0" aria-label={t("sideQuestion.send")} title={t("sideQuestion.send")}
          disabled={busy || !draft.trim()} onClick={ask}>
          <ArrowUp size={16} aria-hidden="true" />
        </button>
      </div>
    </>
  );
}
