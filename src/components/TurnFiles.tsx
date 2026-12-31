import { ChevronRight, Loader2, Undo2 } from "lucide-react";
import { useState } from "react";
import { cn } from "@/lib/cn";
import { t } from "@/lib/i18n";
import { api, ApiError } from "@/state/api";
import { checkBackWhen } from "./CheckBackLine";

const SHOWN = 3;

/** What one answer changed in the chat's working folder, and whether that is undone now. */
export interface ChangedTurn {
  turn: string;
  at: number;
  putBack: boolean;
  files: { path: string; state: "added" | "deleted" | "changed" }[];
}

export function TurnFiles({ threadId, turns, onChanged }: { threadId: string; turns: ChangedTurn[]; onChanged: () => Promise<void> }) {
  const [all, setAll] = useState(false);
  return (
    <section aria-label={t("changedFiles.turns")} data-changed-turns="">
      <h3 className="font-medium text-ink">{t("changedFiles.turns")}</h3>
      <p className="pb-1.5 text-[12px] leading-4 text-ink-tertiary">{t("changedFiles.turnsNote")}</p>
      <ul className="overflow-hidden rounded-xl bg-card">
        {(all ? turns : turns.slice(0, SHOWN)).map((turn) => <TurnRow key={turn.turn} threadId={threadId} turn={turn} onChanged={onChanged} />)}
      </ul>
      {!all && turns.length > SHOWN && (
        <button type="button" className="ui-button ui-button-sm mt-2" onClick={() => setAll(true)}>{t("changedFiles.turnsMore", { count: turns.length - SHOWN })}</button>
      )}
    </section>
  );
}

function TurnRow({ threadId, turn, onChanged }: { threadId: string; turn: ChangedTurn; onChanged: () => Promise<void> }) {
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [left, setLeft] = useState<string[]>([]);
  const [failed, setFailed] = useState<"changedFiles.putBackBusy" | "changedFiles.putBackFailed" | null>(null);
  const when = checkBackWhen(turn.at);
  const press = async () => {
    setBusy(true);
    setFailed(null);
    setLeft([]);
    try {
      const told = await api<{ left: string[] }>(`/api/threads/${threadId}/put-back`, { method: "POST", body: JSON.stringify({ turn: turn.turn, undo: turn.putBack }) });
      setLeft(told.left);
      await onChanged();
    } catch (error) {
      setFailed(error instanceof ApiError && error.status === 409 ? "changedFiles.putBackBusy" : "changedFiles.putBackFailed");
    } finally {
      setBusy(false);
    }
  };
  return (
    <li data-changed-turn={turn.turn} className="border-b-[0.5px] border-hairline last:border-b-0">
      <div className="flex items-center gap-1 pe-1.5">
        <button type="button" aria-expanded={open} onClick={() => setOpen(!open)}
          className="flex min-w-0 flex-1 items-center gap-2 px-2.5 py-2 text-start hover:bg-ink/[0.04] focus-visible:bg-ink/[0.06]">
          <ChevronRight size={14} aria-hidden="true" className={cn("shrink-0 text-ink-tertiary transition-transform motion-reduce:transition-none rtl:-scale-x-100", open && "rotate-90")} />
          <span className="min-w-0 flex-1">
            <span className="block truncate text-ink">{when}</span>
            <span className="block truncate text-[12px] leading-4 text-ink-tertiary">{t(turn.putBack ? "changedFiles.turnBack" : "changedFiles.turnCount", { count: turn.files.length })}</span>
          </span>
        </button>
        <button type="button" className="ui-button ui-button-sm shrink-0" disabled={busy} aria-busy={busy} onClick={() => void press()}
          aria-label={t(turn.putBack ? "changedFiles.putBackUndoOf" : "changedFiles.putBackOf", { when })}>
          {busy ? <Loader2 size={14} aria-hidden="true" className="animate-spin motion-reduce:animate-none" /> : !turn.putBack && <Undo2 size={14} aria-hidden="true" />}
          {t(turn.putBack ? "changedFiles.putBackUndo" : "changedFiles.putBack")}
        </button>
      </div>
      {failed && <p role="alert" className="px-2.5 pb-2 text-danger">{t(failed)}</p>}
      {left.length > 0 && (
        <div role="status" data-left-alone="" className="px-2.5 pb-2 text-ink-secondary">
          <p>{t("changedFiles.leftAlone")}</p>
          <ul>{left.map((path) => <li key={path} dir="ltr" className="text-ink [overflow-wrap:anywhere] rtl:text-end">{path}</li>)}</ul>
        </div>
      )}
      {open && (
        <ul className="pb-2 pe-2.5 ps-8">
          {turn.files.map((file) => (
            <li key={file.path} className="flex gap-2 py-0.5">
              <span dir="ltr" className={cn("min-w-0 flex-1 text-ink [overflow-wrap:anywhere] rtl:text-end", file.state === "deleted" && "line-through")}>{file.path}</span>
              {file.state !== "changed" && <span className="shrink-0 text-[12px] text-ink-secondary">{t(`changedFiles.${file.state}`)}</span>}
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}
