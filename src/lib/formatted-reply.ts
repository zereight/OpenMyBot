const TABLE_DIVIDER = /^ {0,3}\|? *:?-{3,}:? *\|/m;
const BLOCK_MARKDOWN = [
  /^ {0,3}(?:[-*+]|\d{1,3}[.)]) \S/m,
  /^ {0,3}#{1,6} \S/m,
  /^ {0,3}(?:```|~~~)/m,
  /^ {0,3}> ?\S/m,
  TABLE_DIVIDER,
];

/** A reply with block markdown (a list, heading, code, quote or table) reads as a document, not a chat line. */
export function isFormattedReply(text: string): boolean {
  return BLOCK_MARKDOWN.some((pattern) => pattern.test(text));
}

/** A formatted reply reads at prose width; one with a table takes the message's full width so every column shows,
 * and its prose runs to the same edge as its widest table. */
export function formattedReplyWidth(text: string): string {
  return TABLE_DIVIDER.test(text)
    ? "chat-wide w-full max-w-[var(--chat-card-pct)]"
    : "w-full max-w-[min(var(--chat-prose-max),var(--chat-card-pct))]";
}

export interface ReplyBlock {
  kind: "prose" | "table";
  text: string;
  /** Where `text` starts in the reply, so a block's markdown positions map back onto the whole message. */
  start: number;
}

const PIPE_ROW = /^ {0,3}\|/;
const DELIMITER_ROW = /^ {0,3}\|?(?: *:?-+:? *\|)+(?: *:?-+:? *)?$/;
const FENCE = /^ {0,3}(`{3,}|~{3,})(.*)$/;

/** Splits a reply into prose and its tables, so Simple mode can draw each table as its own card. A table starts at a
 * top-level line opening with "|" that a delimiter row follows, and runs while its lines open with "|"; nothing inside a
 * code fence counts. A reply with no table comes back as one prose block. */
export function splitReplyBlocks(text: string): ReplyBlock[] {
  const lines = text.split(/\r?\n/);
  const starts: number[] = [];
  for (let index = 0, at = 0; index < lines.length; index++) {
    starts.push(at);
    at += lines[index]!.length;
    at += text.startsWith("\r\n", at) ? 2 : 1;
  }
  const blocks: ReplyBlock[] = [];
  const push = (kind: ReplyBlock["kind"], from: number, to: number) => {
    while (from < to && !lines[from]) from++;
    while (to > from && !lines[to - 1]) to--;
    if (!lines.slice(from, to).join("\n").trim()) return;
    const end = starts[to - 1]! + lines[to - 1]!.length;
    const last = blocks.at(-1);
    if (kind === "prose" && last?.kind === "prose") last.text = text.slice(last.start, end);
    else blocks.push({ kind, text: text.slice(starts[from]!, end), start: starts[from]! });
  };
  let proseFrom = 0;
  let fence: string | null = null;
  for (let index = 0; index < lines.length; index++) {
    const line = lines[index]!;
    const match = FENCE.exec(line);
    const marker = match?.[1];
    if (match && marker) {
      const suffix = match[2] ?? "";
      if (!fence) {
        if (marker[0] === "~" || !suffix.includes("`")) fence = marker;
      } else if (marker[0] === fence[0] && marker.length >= fence.length && /^[ \t]*$/.test(suffix)) {
        fence = null;
      }
    }
    if (fence || marker || !PIPE_ROW.test(line) || !DELIMITER_ROW.test(lines[index + 1] ?? "")) continue;
    let end = index + 2;
    while (end < lines.length && PIPE_ROW.test(lines[end]!)) end++;
    push("prose", proseFrom, index);
    push("table", index, end);
    index = end - 1;
    proseFrom = end;
  }
  push("prose", proseFrom, lines.length);
  return blocks.length ? blocks : [{ kind: "prose", text, start: 0 }];
}
