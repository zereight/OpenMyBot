import { useLayoutEffect } from "react";
import { X } from "lucide-react";
import { t } from "@/lib/i18n";
import { confirmSend, forgetFailedComposerSend, useFailedComposerSends, type FailedComposerSend } from "@/lib/drafts";
import { sendArrived } from "@/state/optimistic-send";
import type { Message } from "@/state/store";

export function useUnsentSends(draftId: string, messages: readonly Message[] | undefined): FailedComposerSend[] {
  const failedSends = useFailedComposerSends(draftId);
  useLayoutEffect(() => {
    for (const failed of failedSends) if (sendArrived(messages, failed.sendId)) confirmSend(failed.sendId);
  }, [failedSends, messages]);
  return failedSends;
}

/** A row per message that didn't send: its text, Retry, and dismiss. */
export function ComposerFailedSends({ draftId, failedSends, onRetry, onDismiss }: {
  draftId: string;
  failedSends: readonly FailedComposerSend[];
  onRetry: (failed: FailedComposerSend) => void;
  onDismiss?: (failed: FailedComposerSend) => void;
}) {
  return failedSends.map((failed) => (
    <div
      key={failed.id}
      className="mb-2 flex items-center gap-2 rounded-lg border border-danger/30 bg-danger/10 px-3 py-2 text-[13px] text-danger"
    >
      <span className="min-w-0 flex-1 truncate" title={failed.text}>
        {t("composer.failed.notSent", {
          text: failed.text.trim() || t("composer.failed.attachment"),
        })}
      </span>
      <button
        type="button"
        onClick={() => onRetry(failed)}
        className="shrink-0 rounded px-2 py-1 font-medium hover:bg-danger/10 active:bg-danger/20"
      >
        {t("chat.retry")}
      </button>
      <button
        type="button"
        onClick={() => {
          forgetFailedComposerSend(draftId, failed.id);
          onDismiss?.(failed);
        }}
        aria-label={t("composer.failed.dismissAria")}
        title={t("composer.failed.dismiss")}
        className="-my-1 flex size-7 shrink-0 items-center justify-center rounded hover:bg-danger/10 active:bg-danger/20"
      >
        <X size={13} strokeWidth={2.5} />
      </button>
    </div>
  ));
}
