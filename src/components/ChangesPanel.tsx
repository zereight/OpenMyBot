import { ChevronRight, GitBranch, GitPullRequest, Loader2, RefreshCw, Square, Volume2 } from "lucide-react";
import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type RefObject } from "react";
import { cn } from "@/lib/cn";
import { formatTime } from "@/lib/clock-time";
import { leadComposerDraft } from "@/lib/drafts";
import { activeLocale, t } from "@/lib/i18n";
import { commentOnLine, isOnLine, madeOnPatch, type LineDraft } from "@/lib/line-comments";
import { deviceSpeaks } from "@/lib/local-voice";
import { colourPatch, type ColouredLine, type PatchLine } from "@/lib/patch-colours";
import { setFileCommentStatus, useFileComments } from "@/lib/pointed-chips";
import { speaker } from "@/lib/tts";
import { useSpeech } from "@/lib/tts/useSpeech";
import { useFeature } from "@/lib/use-feature";
import { api, ApiError } from "@/state/api";
import { currentTaskBot, type Bot } from "@/state/store";
import { isNewChatThread } from "@/state/new-chat";
import { plainPreviewText } from "../../shared/plain-preview";
import { BesidePanel } from "./BesidePanel";
import { LineComment, LineCommentButton, LineCommentForm } from "./LineComments";
import { TurnFiles, type ChangedTurn } from "./TurnFiles";
import { ConflictLine, conflictsOf, ThreadPill, type WorkBranch } from "./work-branch";

const THREADS_SHOWN = 3;

interface ChangedFile {
  path: string;
  state: "added" | "deleted" | "changed";
  /** Lines; null for a file that is not text. */
  added: number | null;
  removed: number | null;
}

interface ChangedRepo {
  path: string;
  name: string;
  /** null while no branch is checked out. */
  branch: string | null;
  /** The branch the changes are counted from; null for the last commit. */
  against: string | null;
  /** All of it is in that branch by now: the files are what it brought there. */
  merged: boolean;
  files: ChangedFile[];
  /** Files past the ones listed. */
  more: number;
  /** New files left out: in hidden folders git tracks nothing of. */
  hidden: number;
}

interface Changes {
  repos: ChangedRepo[];
  checkouts: number;
  turns?: ChangedTurn[];
}

/** Beside a bot's chat: what its answers and its checkouts changed. Read when it opens and when asked, by git alone. */
export function ChangesPanel({ bot: profile }: { bot: Bot }) {
  const { id, threadId } = currentTaskBot(profile);
  return <ThreadChanges key={threadId} botId={id} threadId={threadId} />;
}

function ThreadChanges({ botId, threadId }: { botId: string; threadId: string }) {
  const fresh = isNewChatThread(threadId);
  const [read, setRead] = useState<{ changes: Changes; at: number } | null>(null);
  const [reading, setReading] = useState(!fresh);
  const [failed, setFailed] = useState(false);
  const refresh = useCallback(async () => {
    setReading(true);
    try {
      const changes = await api<Changes>(`/api/threads/${threadId}/changes`);
      setRead({ changes, at: Date.now() });
      setFailed(false);
    } catch {
      setFailed(true);
    } finally {
      setReading(false);
    }
  }, [threadId]);
  useEffect(() => { if (!fresh) void refresh(); }, [fresh, refresh]);
  const repos = read?.changes.repos ?? [], turns = read?.changes.turns ?? [];
  const empty = fresh || read?.changes.checkouts === 0 ? "changedFiles.noRepo" : read ? "changedFiles.none" : "changedFiles.reading";
  return (
    <BesidePanel title={t("changedFiles.title")} closeLabel={t("changedFiles.close")} data-changes=""
      note={read ? t("sideChat.asOf", { time: formatTime(read.at) }) : t("changedFiles.note")}
      actions={
        <button type="button" className="ui-icon-button shrink-0" aria-label={t("changedFiles.refresh")} title={t("changedFiles.refresh")}
          disabled={reading || fresh} aria-busy={reading} onClick={() => void refresh()}>
          <RefreshCw size={16} aria-hidden="true" className={cn(reading && "animate-spin motion-reduce:animate-none")} />
        </button>
      }>
      <div className="min-h-0 flex-1 space-y-4 overflow-y-auto overscroll-contain px-3 pb-3 text-[13px] leading-[18px]">
        {failed && <p role="alert" className="text-danger">{t("changedFiles.failed")}</p>}
        {repos.length + turns.length === 0 && !(failed && !read) && <p role="status" className="text-ink-secondary">{t(empty)}</p>}
        {turns.length > 0 && <TurnFiles threadId={threadId} turns={turns} onChanged={refresh} />}
        {read && repos.map((repo) => <Repo key={repo.path} botId={botId} threadId={threadId} repo={repo} at={read.at} />)}
      </div>
    </BesidePanel>
  );
}

function Repo({ botId, threadId, repo, at }: { botId: string; threadId: string; repo: ChangedRepo; at: number }) {
  const count = repo.files.length + repo.more;
  return (
    <section aria-label={repo.name} data-changed-repo={repo.name}>
      <h3 dir="auto" title={repo.path} className="truncate font-medium text-ink">{repo.name}</h3>
      <p className="flex items-center gap-1 text-[12px] leading-4 text-ink-secondary">
        <GitBranch size={12} aria-hidden="true" className="shrink-0" />
        <span dir="auto" title={repo.branch ?? undefined} className="min-w-0 truncate">{repo.branch ?? t("changedFiles.noBranch")}</span>
      </p>
      <p className="pb-1.5 text-[12px] leading-4 text-ink-tertiary">
        {repo.against ? t(repo.merged ? "changedFiles.merged" : "changedFiles.against", { count, branch: repo.against }) : t("changedFiles.sinceCommit", { count })}
      </p>
      {repo.branch && !repo.merged && <Conflicts key={at} threadId={threadId} checkout={repo.path} branch={repo.branch} />}
      <ul className="overflow-hidden rounded-xl bg-card">
        {repo.files.map((file) => <FileRow key={file.path} botId={botId} threadId={threadId} repo={repo.path} file={file} at={at} />)}
      </ul>
      {repo.more > 0 && <p className="pt-1.5 text-[12px] leading-4 text-ink-tertiary">{t("changedFiles.more", { count: repo.more })}</p>}
      {repo.hidden > 0 && <p className="pt-1.5 text-[12px] leading-4 text-ink-tertiary">{t("changedFiles.hidden", { count: repo.hidden })}</p>}
      {repo.against && !repo.merged && (
        <button type="button" className="ui-button ui-button-sm mt-2"
          onClick={() => {
            leadComposerDraft(`bot:${botId}:${threadId}`, pullRequestAsk(repo.path, repo.branch, repo.against!));
            document.querySelector<HTMLTextAreaElement>('main [data-tour="composer"] textarea')?.focus();
          }}>
          <GitPullRequest size={14} aria-hidden="true" />{t("changedFiles.ask")}
        </button>
      )}
    </section>
  );
}

function Conflicts({ threadId, checkout, branch }: { threadId: string; checkout: string; branch: string }) {
  const served = useFeature("work");
  const [branches, setBranches] = useState<WorkBranch[]>([]);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (!served) return;
    const asked = new AbortController();
    api<{ branches: WorkBranch[] }>(`/api/work?checkout=${encodeURIComponent(checkout)}`, { signal: asked.signal }).then(
      (work) => { if (!asked.signal.aborted) setBranches(work.branches); },
      (error) => { if (!asked.signal.aborted) setFailed(!(error instanceof ApiError && error.status === 404)); },
    );
    return () => asked.abort();
  }, [served, checkout]);
  if (failed) return <p role="alert" className="pb-1.5 text-[12px] leading-4 text-danger">{t("changedFiles.conflictsFailed")}</p>;
  const own = branches.find((one) => one.branch === branch);
  return own && conflictsOf(own).map((conflict) => {
    const theirs = branches.find((one) => one.branch === conflict.branch)?.threads ?? [];
    return (
      <div key={conflict.branch} data-conflict={conflict.branch} className="pb-2">
        <ConflictLine {...conflict} />
        <div className="mt-1 flex flex-wrap gap-1.5 empty:hidden">
          {theirs.filter((thread) => thread.threadId !== threadId).slice(0, THREADS_SHOWN).map((thread) => <ThreadPill key={thread.threadId} thread={thread} />)}
        </div>
      </div>
    );
  });
}

/** What the person sends the bot, which commits by its own rules: the app itself commits nothing. */
function pullRequestAsk(path: string, branch: string | null, against: string): string {
  const ask = branch === null || `origin/${branch}` === against
    ? t("changedFiles.askNewBranch", { path, against })
    : t("changedFiles.askBranch", { path, branch, against });
  return `${ask}\n\n${t("changedFiles.askFollow")}`;
}

function FileRow({ botId, threadId, repo, file, at }: { botId: string; threadId: string; repo: string; file: ChangedFile; at: number }) {
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState<LineDraft | null>(null);
  const note = useRef("");
  const cut = file.path.lastIndexOf("/") + 1;
  const { told, reading, speaking, toggle } = useExplained({ botId, threadId, repo, path: file.path }, at);
  return (
    <li data-changed-file={file.path} className="border-b-[0.5px] border-hairline last:border-b-0">
      <div className="flex items-center">
        <button type="button" aria-expanded={open} title={file.path} onClick={() => setOpen(!open)}
          className="flex min-w-0 flex-1 items-center gap-2 px-2.5 py-1.5 text-start hover:bg-ink/[0.04] focus-visible:bg-ink/[0.06]">
          <ChevronRight size={14} aria-hidden="true" className={cn("shrink-0 text-ink-tertiary transition-transform motion-reduce:transition-none rtl:-scale-x-100", open && "rotate-90")} />
          <span className="min-w-0 flex-1">
            <span dir="ltr" className={cn("block truncate text-ink rtl:text-end", file.state === "deleted" && "line-through")}>{file.path.slice(cut)}</span>
            {cut > 0 && <span dir="ltr" className="block truncate text-[12px] leading-4 text-ink-tertiary rtl:text-end">{file.path.slice(0, cut - 1)}</span>}
          </span>
          {file.state !== "changed" && <span className="shrink-0 text-[12px] leading-4 text-ink-secondary">{t(`changedFiles.${file.state}`)}</span>}
          {file.added !== null && file.removed !== null && (
            <span dir="ltr" className="shrink-0 text-[12px] leading-4 tabular-nums">
              {file.added > 0 && <span className="text-success">+{file.added}</span>}{" "}
              {file.removed > 0 && <span className="text-danger">−{file.removed}</span>}
            </span>
          )}
        </button>
        {deviceSpeaks() && (
          <button type="button" className="ui-icon-button me-1 shrink-0" aria-label={t(speaking || reading ? "changedFiles.stop" : "changedFiles.explain", { name: file.path.slice(cut) })}
            title={t(speaking || reading ? "chat.speak.stop" : "changedFiles.explainShort")} aria-busy={reading} onClick={toggle}>
            {reading ? <Loader2 size={14} aria-hidden="true" className="animate-spin motion-reduce:animate-none" /> : speaking ? <Square size={14} aria-hidden="true" className="fill-current text-accent" /> : <Volume2 size={14} aria-hidden="true" />}
          </button>
        )}
      </div>
      {told && <p role={told === "failed" ? "alert" : "status"} dir="auto" data-explained="" className={cn("px-2.5 pb-2 [overflow-wrap:anywhere]", told === "failed" ? "text-danger" : "text-ink")}>{told === "failed" ? t("changedFiles.explainFailed") : told.text}</p>}
      {open && <Patch key={at} threadId={threadId} repo={repo} path={file.path} draft={draft} setDraft={setDraft} note={note} />}
    </li>
  );
}

/** What changed in a file and why, told by AI when asked and read out; kept until the changes are read again. */
function useExplained(file: { botId: string; threadId: string; repo: string; path: string }, at: number) {
  const id = `change:${file.repo}:${file.path}`;
  const speech = useSpeech();
  const mine = speech.messageId === id;
  const [kept, setKept] = useState<{ at: number; told: { text: string } | "failed" } | null>(null);
  const told = kept?.at === at ? kept.told : null;
  useEffect(() => () => { if (speaker.isSpeaking(id)) speaker.stop(); }, [id, at]);
  const toggle = () => {
    if (speaker.isSpeaking(id)) return speaker.stop();
    speaker.speakOnDevice(async (signal) => {
      if (told && told !== "failed") return told.text;
      setKept(null);
      const { text } = await api<{ text: string }>("/api/explain-change", { method: "POST", body: JSON.stringify({ ...file, language: activeLocale() }), signal });
      const plain = plainPreviewText(text);
      signal.throwIfAborted();
      setKept({ at, told: { text: plain } });
      return plain;
    }, activeLocale(), id).catch(() => setKept({ at, told: "failed" }));
  };
  return { told, reading: mine && speech.status === "preparing", speaking: mine && speech.status === "speaking", toggle };
}

function Patch({ threadId, repo, path, draft, setDraft, note }: {
  threadId: string; repo: string; path: string;
  draft: LineDraft | null; setDraft: (draft: LineDraft | null) => void; note: RefObject<string>;
}) {
  const [read, setRead] = useState<{ patch: string; whole: boolean } | "failed" | null>(null);
  useEffect(() => {
    const leave = new AbortController();
    api<{ patch: string; whole: boolean }>(`/api/threads/${threadId}/changes/file?${new URLSearchParams({ repo, path })}`, { signal: leave.signal })
      .then(setRead, () => { if (!leave.signal.aborted) setRead("failed"); });
    return () => leave.abort();
  }, [threadId, repo, path]);
  const patch = read === null || read === "failed" ? "" : read.patch;
  const lines = useMemo(() => patchLines(patch), [patch]);
  const [coloured, setColoured] = useState<ColouredLine[] | null>(null);
  useEffect(() => {
    let live = true;
    void colourPatch(path, lines, () => live).then((made) => { if (live) setColoured(made); }, () => {});
    return () => { live = false; };
  }, [path, lines]);
  const file = `${repo}/${path}`;
  const comments = useFileComments(threadId).filter((comment) => comment.path === file && comment.status !== "resolved");
  const whole = read !== null && read !== "failed" && read.whole;
  useEffect(() => {
    if (!whole) return;
    for (const comment of comments) {
      if (comment.status !== "queued" && madeOnPatch(comment) && !lines.some((line) => isOnLine(comment, line))) setFileCommentStatus(threadId, comment.id, "resolved");
    }
  }, [whole, lines, comments, threadId]);
  const holder = useRef<HTMLDivElement>(null);
  const [from, setFrom] = useState<number | null>(null);
  const writing = draft ? lines.findIndex((line) => isOnLine(draft, line)) : -1;
  const form = draft && <LineCommentForm draft={draft} note={note} placed={writing >= 0} onClose={() => { setFrom(writing >= 0 ? writing : null); setDraft(null); }} />;
  if (read === null || read === "failed") {
    return <p role="status" className={cn("px-2.5 pb-2", read ? "text-danger" : "text-ink-secondary")}>{t(read ? "changedFiles.failed" : "changedFiles.reading")}</p>;
  }
  return (
    <div className="border-t-[0.5px] border-hairline pb-1 text-[12px]">
      {lines.length === 0 && <p className="px-2.5 pt-1.5 text-ink-secondary">{t("changedFiles.noText")}</p>}
      {writing < 0 && form}
      <div ref={holder} dir="ltr" className="relative font-mono leading-[17px] [color-scheme:var(--code-color-scheme)]">
        {!draft && <LineCommentButton holder={holder} lines={lines} from={from} onPick={(index) => setDraft(commentOnLine(threadId, file, lines, index))} />}
        {lines.map((line, index) => line.kind === "hunk"
          ? <p key={index} dir="auto" className="px-2.5 pb-0.5 pt-1.5 font-sans text-ink-tertiary">{t("changedFiles.line", { line: line.text })}</p>
          : <Fragment key={index}><div data-line={line.kind} data-at={index} className={cn("flex min-h-[17px] px-2.5", LINE[line.kind])}>
            <span className="w-3 shrink-0">{SIGN[line.kind]}</span>
            <span className="min-w-0 flex-1 whitespace-pre-wrap [overflow-wrap:anywhere]">{coloured?.[index]?.map((part, at) => <span key={at} style={{ color: part.colour }}>{part.text}</span>) ?? line.text}</span>
          </div>
            {comments.filter((comment) => isOnLine(comment, line)).map((comment) => <LineComment key={comment.id} comment={comment} />)}
            {index === writing && form}
          </Fragment>)}
      </div>
      {!read.whole && <p className="px-2.5 pt-1.5 text-ink-tertiary">{t("changedFiles.cut")}</p>}
    </div>
  );
}

const LINE = { added: "bg-success/10 text-ink", removed: "bg-danger/10 text-ink", same: "text-ink-secondary" };
const SIGN = { added: "+", removed: "−", same: "" };

/** A patch's lines from its first hunk on, a hunk told by where it starts in the file as it is now. */
export function patchLines(patch: string): PatchLine[] {
  const start = patch.search(/^@@ /m);
  if (start < 0) return [];
  let before = 0, now = 0;
  return patch.slice(start).replace(/\n$/, "").split("\n").flatMap((line) => {
    const text = line.slice(1);
    if (line.startsWith("+")) return { kind: "added" as const, text, at: now++ };
    if (line.startsWith("-")) return { kind: "removed" as const, text, at: before++ };
    if (line.startsWith(" ")) {
      before++;
      return { kind: "same" as const, text, at: now++ };
    }
    const at = /^@@ -(\d+)\S* \+(\d+)/.exec(line);
    if (!at) return [];
    [before, now] = [Number(at[1]), Number(at[2])];
    return { kind: "hunk" as const, text: at[2]! };
  });
}
