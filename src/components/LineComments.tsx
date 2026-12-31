import { useEffect, useRef, useState, type RefObject } from "react";
import { MessageSquarePlus, Plus, X } from "lucide-react";
import { cn } from "@/lib/cn";
import { t } from "@/lib/i18n";
import { canComment, type LineDraft } from "@/lib/line-comments";
import type { PatchLine } from "@/lib/patch-colours";
import { addFileComment, removeFileComment, setFileCommentStatus, type FileCommentEntry } from "@/lib/pointed-chips";
import { imeComposing } from "@/lib/send-key";
import { FILE_COMMENT_LIMITS } from "../../shared/file-comment";
import { fileCommentPlaceLabel } from "./FileComments";

/** One button for a whole patch, on the line under the pointer; from the keyboard, the arrows move it. The lines
 * themselves are not drawn again as it moves: a patch has thousands. */
export function LineCommentButton({ holder, lines, from, onPick }: {
  holder: RefObject<HTMLDivElement | null>;
  lines: readonly PatchLine[];
  /** The line last commented on, which takes the focus back. */
  from: number | null;
  onPick: (index: number) => void;
}) {
  const button = useRef<HTMLButtonElement>(null);
  const [on, setOn] = useState<{ index: number; top: number } | null>(null);
  const [shown, setShown] = useState(false);
  const index = on?.index ?? lines.findIndex(canComment);
  const row = (at: number) => holder.current?.querySelector<HTMLElement>(`[data-at="${at}"]`);
  const placeOf = (at: number) => { const top = row(at)?.offsetTop; return top === undefined ? null : { index: at, top }; };
  const moveTo = (at: number) => setOn((was) => placeOf(at) ?? was);
  useEffect(() => {
    const box = holder.current;
    if (!box) return;
    const over = (event: MouseEvent) => {
      const line = (event.target as Element).closest<HTMLElement>("[data-at]");
      if (!line) return;
      const at = Number(line.dataset.at);
      setShown(canComment(lines[at]));
      if (canComment(lines[at])) setOn({ index: at, top: line.offsetTop });
    };
    const leave = () => setShown(false);
    box.addEventListener("mouseover", over);
    box.addEventListener("mouseleave", leave);
    return () => { box.removeEventListener("mouseover", over); box.removeEventListener("mouseleave", leave); };
  }, [holder, lines]);
  useEffect(() => {
    if (from === null) return;
    moveTo(from);
    button.current?.focus({ preventScroll: true });
  }, [from]);
  const line = lines[index];
  if (!canComment(line)) return null;
  const label = t(line.kind === "removed" ? "changedFiles.commentRemoved" : "changedFiles.commentLine", { line: line.at });
  return (
    <button ref={button} type="button" data-comment-line={index} aria-label={label} title={label} style={{ top: on?.top ?? 0 }}
      onFocus={() => setOn((was) => was ?? placeOf(index))} onClick={() => onPick(index)}
      onKeyDown={(event) => {
        const step = event.key === "ArrowDown" ? 1 : event.key === "ArrowUp" ? -1 : 0;
        if (!step) return;
        event.preventDefault();
        let next = index + step;
        while (lines[next] && !canComment(lines[next])) next += step;
        if (!lines[next]) return;
        moveTo(next);
        row(next)?.scrollIntoView({ block: "nearest" });
      }}
      className={cn("absolute left-0.5 z-10 flex size-[17px] items-center justify-center rounded-[5px] bg-accent text-accent-ink focus-visible:pointer-events-auto focus-visible:opacity-100", !shown && "pointer-events-none opacity-0")}>
      <Plus size={13} strokeWidth={2.5} aria-hidden="true" />
    </button>
  );
}

/** `note` keeps the words while the patch is closed or read again. */
export function LineCommentForm({ draft, note, placed, onClose }: { draft: LineDraft; note: RefObject<string>; /** Its line is right above. */ placed: boolean; onClose: () => void }) {
  const field = useRef<HTMLTextAreaElement>(null);
  const [text, setText] = useState(note.current);
  const [full, setFull] = useState(false);
  useEffect(() => field.current?.focus({ preventScroll: true }), []);
  const close = () => { note.current = ""; onClose(); };
  const save = () => {
    if (!text.trim()) return;
    if (addFileComment(draft.threadId, { ...draft, note: text.trim() })) close();
    else setFull(true);
  };
  return (
    <div data-line-comment-form className="mx-2.5 my-1 font-sans rounded-lg border border-accent/50 bg-panel p-2">
      {!placed && <p className="pb-1 text-[12px] leading-4 text-ink-secondary">{fileCommentPlaceLabel(draft.anchor)} · <span dir="ltr" className="font-mono">{draft.quote}</span></p>}
      <textarea ref={field} value={text} rows={2} maxLength={FILE_COMMENT_LIMITS.note} aria-label={t("fileComments.notePlaceholder")} placeholder={t("fileComments.notePlaceholder")}
        onChange={(event) => { note.current = event.target.value; setText(event.target.value); }}
        onKeyDown={(event) => {
          if (imeComposing(event.nativeEvent)) return event.stopPropagation();
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            close();
          } else if (event.key === "Enter" && !event.shiftKey) {
            event.preventDefault();
            save();
          }
        }}
        dir="auto" className="block w-full resize-none rounded-lg border border-ink/[0.12] bg-composer px-2 py-1.5 text-[13px] leading-[18px] text-ink outline-none focus:border-accent/60" />
      {full && <p role="alert" className="pt-1 text-[12px] leading-4 text-danger">{t("fileComments.full")}</p>}
      <div className="mt-1.5 flex justify-end gap-1.5">
        <button type="button" className="ui-button ui-button-sm" onClick={close}>{t("common.cancel")}</button>
        <button type="button" className="ui-button ui-button-sm ui-button-primary" disabled={!text.trim()} onClick={save}>{t("fileComments.save")}</button>
      </div>
    </div>
  );
}

export function LineComment({ comment }: { comment: FileCommentEntry }) {
  const { threadId, id, status } = comment;
  return (
    <div data-line-comment={status} className="mx-2.5 my-1 font-sans flex items-start gap-1 rounded-lg border-[0.5px] border-hairline bg-panel py-1 pe-1 ps-2">
      <div className="min-w-0 flex-1 py-0.5">
        <p dir="auto" className="whitespace-pre-wrap text-[13px] leading-[18px] text-ink [overflow-wrap:anywhere]">{comment.note}</p>
        <p className="text-[12px] leading-4 text-ink-tertiary">{t(`fileComments.${status}`)}</p>
      </div>
      {status !== "queued" && <button type="button" className="ui-icon-button shrink-0" aria-label={t("fileComments.send")} title={t("fileComments.send")} onClick={() => setFileCommentStatus(threadId, id, "queued")}><MessageSquarePlus size={14} aria-hidden="true" /></button>}
      <button type="button" className="ui-icon-button shrink-0" aria-label={t("fileComments.remove")} title={t("fileComments.remove")} onClick={() => removeFileComment(threadId, id)}><X size={14} aria-hidden="true" /></button>
    </div>
  );
}
