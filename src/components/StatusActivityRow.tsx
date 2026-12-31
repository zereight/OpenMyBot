import { Brain, ChevronRight, Info, RefreshCw } from "lucide-react";
import { useState } from "react";
import { useStoreDispatch } from "@/state/store-select";
import { statusActivity } from "@/lib/activity-runs";
import { isSavedToThreadLine } from "@/lib/activity-text";
import { t } from "@/lib/i18n";
import { type Message } from "@/state/store";
import { bugReportFixedText } from "./BugReportNote";
import { CancelledTurnRow } from "./CancelledTurnRow";
import { FirstReplyRescueRow } from "./FirstReplyRescueRow";
import { useFullOutput } from "./ToolActivity";

const pill = "rounded-full border border-hairline/40 px-2.5 py-1 text-[13px] text-ink hover:bg-raised";

function CheckReportRow({ tool, text, messageId, threadId }: { tool: NonNullable<Message["tool"]>; text: string; messageId: string; threadId: string }) {
  const [open, setOpen] = useState(false);
  const full = useFullOutput(open && tool.clipped ? { threadId, messageId } : undefined, tool.output);
  return (
    <details data-testid="check-report" onToggle={(event) => setOpen(event.currentTarget.open)} className="group/check w-fit max-w-full rounded-xl border border-hairline/40 bg-panel text-[13px] text-ink-secondary open:w-[min(38rem,100%)]">
      <summary className="flex cursor-pointer list-none items-start gap-2 rounded-xl px-3 py-2 hover:bg-raised focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-accent [&::-webkit-details-marker]:hidden">
        <Info size={13} aria-hidden="true" className="mt-0.5 shrink-0" />
        <span className="min-w-0 break-words">{text}</span>
        <ChevronRight size={13} aria-hidden="true" className="ml-auto mt-0.5 shrink-0 group-open/check:rotate-90" />
      </summary>
      <div role="group" aria-label={t("chat.checkWork.report")} className="border-t border-hairline/40 p-3">
        <p dir="auto" className="max-h-64 overflow-auto whitespace-pre-wrap break-words text-ink">{full.output ?? tool.output}</p>
        {(full.state === "loading" || full.state === "failed") && <p role="status" className="mt-2 text-[11px]">{t(full.state === "loading" ? "toolDetail.loadingFull" : "toolDetail.partial")}</p>}
      </div>
    </details>
  );
}

export function StatusActivityRow({ message, threadId }: { message: Message; threadId?: string }) {
  const dispatch = useStoreDispatch();
  const status = statusActivity(message);
  if (!status) return null;
  if (status.kind === "stopped") return <CancelledTurnRow name={message.tool?.name} stoppedBy={message.stoppedBy} />;
  if (isSavedToThreadLine(message)) {
    return <div role="status" data-saved-to-thread="" className="flex w-fit items-center gap-1.5 px-1 text-[12px] leading-4 text-ink-tertiary"><Brain size={14} aria-hidden="true" />{status.text}</div>;
  }
  if (message.tool?.rescue) return <FirstReplyRescueRow rescue={message.tool.rescue} text={status.text} at={message.at} />;
  if (threadId && status.kind === "notice" && message.tool?.output) return <CheckReportRow tool={message.tool} text={status.text} messageId={message.id} threadId={threadId} />;
  const Icon = status.kind === "recovery" ? RefreshCw : Info;
  // A notice that signing in fixes (an AI signed out) opens the place to sign in again.
  if (status.kind === "notice" && message.tool?.setup === true) {
    return (
      <div role="status" className="flex w-fit max-w-full flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border border-hairline/40 bg-panel px-3 py-2 text-[13px] text-ink-secondary">
        <span className="flex min-w-0 items-start gap-2">
          <Icon size={13} aria-hidden="true" className="mt-0.5 shrink-0" />
          <span className="min-w-0 break-words">{status.text}</span>
        </span>
        <button type="button" className={pill} title={t("chat.notice.signInHint")}
          onClick={() => dispatch({ type: "toggleAppSettings", open: true, section: "engines" })}>
          {t("chat.notice.signIn")}
        </button>
      </div>
    );
  }
  return (
    <div role="status" className="flex w-fit max-w-full items-start gap-2 rounded-xl border border-hairline/40 bg-panel px-3 py-2 text-[13px] text-ink-secondary">
      <Icon size={13} aria-hidden="true" className="mt-0.5 shrink-0" />
      <span className="min-w-0 break-words">{(message.bugReport && bugReportFixedText(message.bugReport)) ?? status.text}</span>
    </div>
  );
}
