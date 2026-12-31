import type { GrammarState } from "shiki/core";
import { patchLanguage } from "./code-file";
import { getHighlighter, grammarFile, loadGrammar, SHIKI_THEMES } from "./highlighter";

export interface PatchLine {
  kind: "hunk" | "added" | "removed" | "same";
  text: string;
  /** Its number: in the file before the change for a removed line, else in the file as it is now. A hunk has none. */
  at?: number;
}
export type ColouredLine = { text: string; colour?: string }[];

/** Milliseconds of colouring before the page gets a turn: tokenizing runs on its thread. */
const HOLD_MS = 12;
/** A longer line (minified code) stays plain. */
const LINE_CHARS_MAX = 2_000;

/** Not a timer: a covered window's timers run once a second. */
function pageTurn(): Promise<void> {
  return new Promise((resolve) => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = () => { port1.close(); resolve(); };
    port2.postMessage(null);
  });
}

/** Each line's coloured parts, by its place in `lines`; null when no grammar fits the file or `live` turned false. The
 * file before and after are read apart, so a removed line never opens a string or comment in the ones added. */
export async function colourPatch(path: string, lines: PatchLine[], live: () => boolean): Promise<ColouredLine[] | null> {
  const lang = grammarFile(patchLanguage(path) ?? "");
  if (!lang) return null;
  const highlighter = await getHighlighter();
  await loadGrammar(highlighter, lang);
  const coloured: ColouredLine[] = [];
  let since = performance.now();
  const starts = lines.flatMap((line, at) => line.kind === "hunk" ? [at + 1] : []);
  for (const [nth, start] of starts.entries()) {
    const end = (starts[nth + 1] ?? lines.length + 1) - 1;
    const hunk = Array.from({ length: end - start }, (_, at) => start + at);
    for (const side of ["removed", "added"] as const) {
      if (side === "removed" && !hunk.some((at) => lines[at]!.kind === side)) continue;
      const file = hunk.filter((at) => lines[at]!.kind === side || lines[at]!.kind === "same");
      let grammarState: GrammarState | undefined;
      for (const at of file) {
        if (performance.now() - since > HOLD_MS) {
          await pageTurn();
          since = performance.now();
        }
        if (!live()) return null;
        const read = highlighter.codeToTokens(lines[at]!.text, { lang, ...SHIKI_THEMES, grammarState, tokenizeMaxLineLength: LINE_CHARS_MAX });
        grammarState = read.grammarState;
        coloured[at] = read.tokens[0]!.map((token) => ({ text: token.content, colour: token.htmlStyle?.color }));
      }
    }
  }
  return coloured;
}
