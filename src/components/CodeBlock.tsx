// Security: Shiki's output is generator-escaped; nothing else reaches the DOM as HTML.
import { useEffect, useMemo, useRef, useState } from "react";
import { Download, MoreHorizontal, WrapText } from "lucide-react";
import { CopyFeedbackIcon } from "./CopyFeedbackIcon";

import { cn } from "@/lib/cn";
import { useCopyFeedback } from "@/lib/copy-text";
import { getHighlighter, grammarFile, loadGrammar, SHIKI_THEMES } from "@/lib/highlighter";
import { t } from "@/lib/i18n";
import { useAdvancedMode } from "@/lib/interface-mode";
import { useNearScreen } from "@/lib/on-screen";
import { countLines, downloadSnippetFile, formatLineCount, getLanguageDisplayName, getSnippetFileName } from "../lib/code-block";
import { SidebarPopoverMenu, type SidebarMenuItem } from "./SidebarPopoverMenu";

const highlightCache = new Map<string, string>();
export const HIGHLIGHT_CACHE_MAX = 200;
export const HIGHLIGHT_CACHE_MAX_CHARS = 4 * 1024 * 1024;
function rememberHighlight(key: string, html: string) {
  if (html.length > HIGHLIGHT_CACHE_MAX_CHARS) return;
  highlightCache.set(key, html);
  let chars = 0;
  for (const cached of highlightCache.values()) chars += cached.length;
  for (const [oldest, oldestHtml] of highlightCache) {
    if (highlightCache.size <= HIGHLIGHT_CACHE_MAX && chars <= HIGHLIGHT_CACHE_MAX_CHARS) break;
    highlightCache.delete(oldest);
    chars -= oldestHtml.length;
  }
}

/** A short stable hash for cache keys. */
export const codeHash = (s: string) => {
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(36);
};

const PLAIN_LANGS = new Set(["", "text", "txt", "plaintext", "plain"]);

async function highlightFence(code: string, lang: string): Promise<string> {
  const highlighter = await getHighlighter();
  const requested = lang.trim().toLowerCase();
  const plain = PLAIN_LANGS.has(requested);
  const file = plain ? undefined : grammarFile(requested);
  if (!plain && !file) throw new Error(`No bundled grammar for ${requested}`);
  if (file) await loadGrammar(highlighter, file);
  return highlighter.codeToHtml(code, {
    lang: file ?? "text",
    ...SHIKI_THEMES,
  });
}
const highlightKey = (lang: string, code: string) => `${lang}:${codeHash(code)}`;
// Shiki tokenizes on the renderer's main thread: 100 KB of TypeScript took 1.1 s, 1 MB took 12 s.
export const HIGHLIGHT_MAX_CHARS = 100_000;

/** Colourings waiting for the page to be idle, one per idle period, in the order their blocks mounted. */
const idleColouring: Array<{ key: string; code: string; lang: string }> = [];
let idleColouringRuns = false;
function nextIdleColouring() {
  const job = idleColouring.shift();
  if (!job) {
    idleColouringRuns = false;
    return;
  }
  const run = (deadline?: IdleDeadline) => {
    // Only a long idle period: a job is a tokenizing pass (and, the first time, a grammar) that must not hold up a
    // switch's answer or a frame. A short one waits for the next.
    if (deadline && deadline.timeRemaining() < IDLE_COLOURING_MIN_MS) {
      requestIdleCallback(run);
      return;
    }
    if (highlightCache.has(job.key)) return nextIdleColouring();
    highlightFence(job.code, job.lang).then((out) => rememberHighlight(job.key, out)).catch(() => {}).finally(nextIdleColouring);
  };
  if (typeof requestIdleCallback === "function") requestIdleCallback(run);
  else setTimeout(run, 50);
}
const IDLE_COLOURING_MIN_MS = 10;
/**
 * Colours a block that is not near the screen while the page is idle, into the cache only: the first scroll that brings
 * it near then swaps in markup already made, and the highlighter and its grammar load before anyone scrolls, not during
 * the scroll. Returns the cancel, for a block that unmounts or comes near first.
 */
export function colourWhenIdle(key: string, code: string, lang: string): () => void {
  const job = { key, code, lang };
  idleColouring.push(job);
  if (!idleColouringRuns) {
    idleColouringRuns = true;
    nextIdleColouring();
  }
  return () => {
    const at = idleColouring.indexOf(job);
    if (at >= 0) idleColouring.splice(at, 1);
  };
}

export interface CodeBlockProps {
  code: string;
  lang: string;
  initialWrap?: boolean;
  /** The fence is still being written: no colouring and no actions until it closes. */
  open?: boolean;
  /** False where the file itself is saved from elsewhere, so the block offers no snippet download of its own. */
  saveable?: boolean;
}

const PLATE_BUTTON = "inline-flex size-7 touch:size-11 items-center justify-center rounded-full text-ink-secondary transition-colors hover:bg-ink/[0.06] hover:text-ink focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/60";

/** Simple mode's hover plate on a code block or diagram: Copy, and a ⋯ menu for the rest. It shows on hover, on
 * keyboard focus and always on touch screens, and stays while its menu is open. */
export function CodePlate({ copied, onCopy, copyLabel, items }: {
  copied: "idle" | "copied" | "failed";
  onCopy: () => void;
  copyLabel: string;
  items: SidebarMenuItem[];
}) {
  return (
    <div data-code-plate className="absolute end-1 top-1 z-[1] flex gap-0.5 rounded-full bg-composer p-0.5 opacity-0 ring-[0.5px] ring-ink/10 transition-opacity focus-within:opacity-100 group-hover/code:opacity-100 touch:opacity-100 has-[[aria-expanded=true]]:opacity-100">
      <button type="button" onClick={onCopy} className={PLATE_BUTTON}
        title={copied === "copied" ? t("code.copiedTitle") : copied === "failed" ? t("common.copyFailed") : copyLabel}
        aria-label={copied === "copied" ? t("code.copiedTitle") : copied === "failed" ? t("common.copyFailed") : copyLabel}>
        <CopyFeedbackIcon state={copied} size={16} />
      </button>
      {copied !== "idle" && <span role="status" className="sr-only">{copied === "failed" ? t("common.copyFailed") : t("code.copiedTitle")}</span>}
      <SidebarPopoverMenu items={items} ariaLabel={t("chat.more")} placement="above" align="end" triggerTitle={t("chat.more")}
        triggerClassName="rounded-full focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-accent/60"
        renderTrigger={() => <span className={PLATE_BUTTON}><MoreHorizontal size={16} aria-hidden="true" /></span>} />
    </div>
  );
}

export function CodeBlock({ code, lang, initialWrap = false, open = false, saveable = true }: CodeBlockProps) {
  const simple = !useAdvancedMode();
  const frame = useRef<HTMLDivElement>(null);
  // A long chat can hold dozens of blocks: coloured ones are thousands of spans to style and lay out on every switch,
  // so a block is coloured only once it comes near the screen.
  const highlightable = !open && code.length <= HIGHLIGHT_MAX_CHARS;
  const key = useMemo(() => highlightable ? highlightKey(lang, code) : null, [highlightable, lang, code]);
  // A colouring already made (a chat opened again) is drawn in the frame the block first appears in, read here in render.
  const cached = key === null ? undefined : highlightCache.get(key);
  const near = useNearScreen(frame, cached !== undefined);
  const [html, setHtml] = useState<string | null>(null);
  const shown = !highlightable || !near ? null : cached ?? html;
  // React compares dangerouslySetInnerHTML by identity: a fresh object each render rebuilds the highlighted DOM.
  const markup = useMemo(() => (shown ? { __html: shown } : null), [shown]);
  const { state: copied, copy } = useCopyFeedback(code);
  const [wrapLines, setWrapLines] = useState(initialWrap);
  useEffect(() => {
    setWrapLines(initialWrap);
  }, [initialWrap]);

  useEffect(() => {
    if (key === null) return setHtml(null);
    if (!near) return;
    // Held in state too, so a colouring the cache later lets go of stays drawn.
    const ready = highlightCache.get(key);
    if (ready) return setHtml(ready);
    let alive = true;
    highlightFence(code, lang || "text")
      .then((out) => {
        if (!alive) return;
        rememberHighlight(key, out);
        setHtml(out);
      })
      .catch(() => {
      });
    return () => {
      alive = false;
    };
  }, [code, lang, key, near]);
  useEffect(() => (key !== null && !near && !highlightCache.has(key) ? colourWhenIdle(key, code, lang || "text") : undefined), [code, lang, key, near]);

  const download = () => {
    const filename = getSnippetFileName(lang);
    downloadSnippetFile(filename, code);
  };

  const displayLanguage = getLanguageDisplayName(lang);
  const lineCount = countLines(code);
  const body = (pad: string, plainInk: string) => markup ? (
    <div
      className={cn(`text-[13px] [&_pre]:!bg-transparent [&_pre]:m-0 ${pad}`, wrapLines
        ? "whitespace-pre-wrap break-words overflow-x-hidden [&_pre]:!whitespace-pre-wrap [&_pre]:!break-words [&_code]:!whitespace-pre-wrap [&_code]:!break-words"
        : "overflow-x-auto")}
      dangerouslySetInnerHTML={markup}
    />
  ) : (
    <pre className={cn(`text-[13px] ${pad.replaceAll("[&_pre]:", "")}`, plainInk, wrapLines ? "whitespace-pre-wrap break-words overflow-x-hidden" : "overflow-x-auto")}>
      {code}
    </pre>
  );

  if (simple) {
    return (
      <div ref={frame} dir="ltr" data-look="code-block" className="chat-code-block group/code relative my-2.5 overflow-hidden rounded-xl bg-ink/[0.04]">
        {!open && <CodePlate copied={copied} onCopy={copy} copyLabel={t("code.copyTitle")} items={[
          { key: "wrap", label: t("code.wrapLines"), icon: <WrapText size={14} aria-hidden="true" />, active: wrapLines, onSelect: () => setWrapLines((wrap) => !wrap) },
          ...(saveable ? [{ key: "save", label: t("code.saveAsFile"), icon: <Download size={14} aria-hidden="true" />, onSelect: download }] : []),
          { key: "about", label: t("code.caption", { language: displayLanguage, lines: formatLineCount(lineCount) }), disabled: true, separatorBefore: true, onSelect: () => {} },
        ]} />}
        {body("leading-5 [&_pre]:px-3 [&_pre]:py-2", "text-ink-secondary")}
      </div>
    );
  }

  return (
    <div ref={frame} dir="ltr" data-look="code-block" className="chat-code-block my-2 overflow-hidden rounded-lg border border-hairline/40 bg-inset">
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-hairline/30 bg-raised/30 px-3 py-1.5 text-xs">
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <span title={displayLanguage} className="min-w-0 truncate rounded border border-hairline/40 bg-raised px-1.5 py-0.5 text-[11px] font-medium tracking-wide text-ink select-none">
            {displayLanguage}
          </span>
          {lineCount > 0 && (
            <span className="shrink-0 whitespace-nowrap text-[11px] text-ink-secondary select-none">
              {formatLineCount(lineCount)}
            </span>
          )}
        </div>
        <div className={cn("chat-code-actions flex shrink-0 items-center gap-1 whitespace-nowrap", open && "invisible")} inert={open || undefined}>
          <button
            type="button"
            onClick={() => setWrapLines((w) => !w)}
            className={`inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] transition-colors ${
              wrapLines
                ? "bg-accent/15 text-accent font-medium"
                : "text-ink-secondary hover:bg-raised hover:text-ink"
            }`}
            title={wrapLines ? t("code.unwrapLong") : t("code.wrapLong")}
            aria-label={wrapLines ? t("code.unwrapLong") : t("code.wrapLong")}
            aria-pressed={wrapLines}
          >
            <WrapText size={12} aria-hidden="true" />
            <span>{wrapLines ? t("code.unwrap") : t("code.wrap")}</span>
          </button>
          {saveable && <button
            type="button"
            onClick={download}
            className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-ink-secondary hover:bg-raised hover:text-ink transition-colors"
            title={t("code.saveTitle")}
            aria-label={t("code.saveTitle")}
          >
            <Download size={12} aria-hidden="true" />
            <span>{t("code.save")}</span>
          </button>}
          <button
            type="button"
            onClick={copy}
            className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[11px] text-ink-secondary hover:bg-raised hover:text-ink transition-colors"
            title={copied === "copied" ? t("code.copiedTitle") : copied === "failed" ? t("common.copyFailed") : t("code.copyTitle")}
            aria-label={copied === "copied" ? t("code.copiedAria") : copied === "failed" ? t("common.copyFailed") : t("code.copyAria")}
          >
            <CopyFeedbackIcon state={copied} size={12} />
            <span aria-hidden="true" className="hidden max-sm:inline touch:inline">{t("code.copy")}</span>
            <span role="status" className={`max-sm:sr-only touch:sr-only ${copied === "failed" ? "text-danger font-medium" : copied === "copied" ? "text-success font-medium" : ""}`}>
              {copied === "failed" ? t("common.copyFailed") : copied === "copied" ? t("code.copied") : t("code.copy")}
            </span>
          </button>
        </div>
      </div>
      {body("leading-relaxed [&_pre]:p-3", "text-ink")}
    </div>
  );
}
