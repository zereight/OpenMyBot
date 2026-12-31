import { FILE_COMMENT_LIMITS, type FileComment } from "../../shared/file-comment";
import type { PatchLine } from "./patch-colours";

export type LineDraft = Omit<FileComment, "note">;

const quoteOf = (text: string) => Array.from(text.replace(/\s+/g, " ").trim()).slice(0, FILE_COMMENT_LIMITS.quote).join("");

export const canComment = (line: PatchLine | undefined): line is PatchLine & { at: number } => line?.at !== undefined && quoteOf(line.text) !== "";

/** A comment on one line of a patch, with the text its file has around it there. */
export function commentOnLine(threadId: string, path: string, lines: readonly PatchLine[], index: number): LineDraft {
  const line = lines[index]!;
  const removed = line.kind === "removed";
  const beside = (step: 1 | -1) => {
    let text = "";
    for (let at = index + step; text.length < FILE_COMMENT_LIMITS.context; at += step) {
      const next = lines[at];
      if (!next || next.kind === "hunk") break;
      if (next.kind === (removed ? "added" : "removed")) continue;
      text = step === 1 ? `${text}\n${next.text}` : `${next.text}\n${text}`;
    }
    return step === 1 ? text.slice(0, FILE_COMMENT_LIMITS.context) : text.slice(-FILE_COMMENT_LIMITS.context);
  };
  const place = { startLine: line.at!, endLine: line.at! };
  return {
    kind: "file", threadId, path, quote: quoteOf(line.text), before: beside(-1), after: beside(1),
    anchor: removed ? { kind: "removed", ...place } : { kind: "lines", ...place, start: 0, end: 0 },
  };
}

/** Whether the comment was made on this line: its number and its words, so that a line that took its place is not it. */
export function isOnLine({ anchor, quote }: Pick<FileComment, "anchor" | "quote">, line: PatchLine): boolean {
  return anchor.kind === (line.kind === "removed" ? "removed" : "lines") && anchor.startLine === line.at && anchor.endLine === line.at && quote === quoteOf(line.text);
}

export const madeOnPatch = ({ anchor }: Pick<FileComment, "anchor">): boolean => anchor.kind === "removed" || (anchor.kind === "lines" && anchor.end === 0);
