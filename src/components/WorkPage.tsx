import { ChevronRight, RefreshCw, TriangleAlert } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState, type ReactNode, type Ref } from "react";
import { cn } from "@/lib/cn";
import { formatTime } from "@/lib/clock-time";
import { intlLocale, t } from "@/lib/i18n";
import { localizedRelativeTime } from "@/lib/relative-time";
import { useShowThreads } from "@/lib/thread-preferences";
import { api } from "@/state/api";
import { useStoreRef } from "@/state/store-ref";
import { useStoreDispatch, useStoreSelector } from "@/state/store-select";
import { openThread } from "@/state/thread-navigation";
import { BotAvatar } from "./Avatar";
import { Select } from "./Select";
import { TOOL_PAGE_TITLE, ToolPage, ToolPageActions, ToolPageHeader } from "./ToolPageShell";

interface Repo {
  path: string;
  name: string;
}

interface WorkThread {
  threadId: string;
  botId: string | null;
  title: string;
}

export interface WorkBranch {
  branch: string;
  path: string;
  main: boolean;
  at: number;
  state: "left" | "landed" | "noCommits" | null;
  base: string | null;
  ahead: number | null;
  changed: number | null;
  new: number | null;
  baseConflicts: string[];
  conflicts: Array<{ branch: string; files: string[] }>;
  threads: WorkThread[];
}

interface RepoWork {
  branches: WorkBranch[];
  detached: number;
}

type Read = { work: RepoWork; at: number };

const THREADS_SHOWN = 3;
const FILES_SHOWN = 3;

const kept: { repos: Repo[] | null; repo: string | null; read: Map<string, Read> } = { repos: null, repo: null, read: new Map() };

export function sortWork(branches: readonly WorkBranch[]) {
  const conflicts: WorkBranch[] = [], left: WorkBranch[] = [], done: WorkBranch[] = [];
  for (const branch of [...branches].sort((a, b) => b.at - a.at)) {
    if (branch.conflicts.length + branch.baseConflicts.length > 0) conflicts.push(branch);
    else if (branch.state === "left" || branch.state === null || branch.changed !== 0) left.push(branch);
    else if (!branch.main && branch.base !== `origin/${branch.branch}`) done.push(branch);
  }
  return { conflicts, left, done };
}

export function repoLabel(repo: Repo, repos: readonly Repo[], bots: ReadonlyArray<{ id: string; name: string }>): string {
  if (repos.filter((other) => other.name === repo.name).length < 2) return repo.name;
  const maker = bots.find((bot) => repo.path.includes(`/task-workspaces/${bot.id}/`));
  return `${repo.name} · ${maker?.name ?? repo.path.split("/").at(-2)}`;
}

export function WorkPage() {
  const dispatch = useStoreDispatch();
  const bots = useStoreSelector((state) => state.bots);
  const [repos, setRepos] = useState(kept.repos);
  const [repo, setRepo] = useState(kept.repo);
  const [listFailed, setListFailed] = useState(false);
  const back = useRef<HTMLButtonElement>(null);
  const load = useCallback(async () => {
    setListFailed(false);
    try {
      const { repos } = await api<{ repos: Repo[] }>("/api/work");
      kept.repos = repos;
      setRepos(repos);
      setRepo((picked) => (repos.some((one) => one.path === picked) ? picked : repos[0]?.path ?? null));
    } catch {
      setListFailed(true);
    }
  }, []);
  useEffect(() => { void load(); }, [load]);
  useEffect(() => { kept.repo = repo; }, [repo]);
  useEffect(() => { back.current?.focus({ preventScroll: true }); }, []);

  const picker = repos && repo && (
    <Select variant="pill" size="sm" className="max-w-[min(320px,60vw)]" aria-label={t("work.repository")} value={repo} onChange={(event) => setRepo(event.target.value)}>
      {repos.map((one) => <option key={one.path} value={one.path} title={one.path}>{repoLabel(one, repos, bots)}</option>)}
    </Select>
  );
  if (repo && picker) return <RepoPage key={repo} repo={repo} picker={picker} back={back} />;
  return (
    <ToolPage label={t("work.title")}>
      <ToolPageHeader backLabel={t("automations.back")} onBack={() => dispatch({ type: "showChat" })} backRef={back}>
        <h1 className={TOOL_PAGE_TITLE}>{t("work.title")}</h1>
      </ToolPageHeader>
      <div className="px-6 py-16 text-center text-[13px] leading-[18px] text-ink-secondary">
        {listFailed && !repos ? (
          <div role="alert">
            <p>{t("work.listFailed")}</p>
            <button type="button" className="ui-button mt-4" onClick={() => void load()}>{t("common.tryAgain")}</button>
          </div>
        ) : <p role="status">{t(repos ? "work.empty" : "work.reading")}</p>}
      </div>
    </ToolPage>
  );
}

function RepoPage({ repo, picker, back }: { repo: string; picker: ReactNode; back: Ref<HTMLButtonElement> }) {
  const dispatch = useStoreDispatch();
  const [read, setRead] = useState(kept.read.get(repo) ?? null);
  const [reading, setReading] = useState(true);
  const [failed, setFailed] = useState(false);
  const refresh = useCallback(async () => {
    setReading(true);
    try {
      const next = { work: await api<RepoWork>(`/api/work?repo=${encodeURIComponent(repo)}`), at: Date.now() };
      kept.read.set(repo, next);
      setRead(next);
      setFailed(false);
    } catch {
      setFailed(true);
    } finally {
      setReading(false);
    }
  }, [repo]);
  useEffect(() => { void refresh(); }, [refresh]);
  const groups = read && sortWork(read.work.branches);
  return (
    <ToolPage label={t("work.title")}>
      <ToolPageHeader backLabel={t("automations.back")} onBack={() => dispatch({ type: "showChat" })} backRef={back}>
        <h1 className={TOOL_PAGE_TITLE}>{t("work.title")}</h1>
        {picker}
        <ToolPageActions>
          {read && <span className="text-[12px] leading-4 tabular-nums text-ink-tertiary">{t("work.note", { time: formatTime(read.at) })}</span>}
          <button type="button" className="ui-icon-button shrink-0" aria-label={t("work.again")} title={t("work.again")} disabled={reading} aria-busy={reading} onClick={() => void refresh()}>
            <RefreshCw size={16} aria-hidden="true" className={cn(reading && "animate-spin motion-reduce:animate-none")} />
          </button>
        </ToolPageActions>
      </ToolPageHeader>
      <div className="min-h-0 flex-1 overflow-y-auto" data-work={read ? "" : "loading"}>
        <div className="mx-auto flex w-full max-w-3xl flex-col gap-8 p-4 text-[13px] leading-[18px] sm:p-6">
          {failed && <p role="alert" className="text-danger">{t("work.failed")}</p>}
          {!groups && !failed && <p role="status" className="text-ink-secondary">{t("work.reading")}</p>}
          {groups && groups.conflicts.length + groups.left.length === 0 && <p className="text-ink-secondary">{t("work.none")}</p>}
          {groups && <Group id="conflicts" title={t("work.conflicts")} branches={groups.conflicts} />}
          {groups && <Group id="left" title={t("work.left")} branches={groups.left} />}
          {groups && <Group id="done" title={t("work.done")} branches={groups.done} folded />}
          {read && read.work.detached > 0 && <p className="text-[12px] leading-4 text-ink-tertiary">{t("work.detached", { count: read.work.detached })}</p>}
        </div>
      </div>
    </ToolPage>
  );
}

function Group({ id, title, branches, folded = false }: { id: string; title: string; branches: WorkBranch[]; folded?: boolean }) {
  const [open, setOpen] = useState(!folded);
  const list = useId();
  if (branches.length === 0) return null;
  return (
    <section aria-label={title} data-work-group={id}>
      <h2 className="pb-2">
        <button type="button" aria-expanded={open} aria-controls={list} onClick={() => setOpen(!open)}
          className="flex items-center gap-1.5 rounded-md text-[17px] font-semibold leading-6 text-ink">
          {title}
          <span className="text-[13px] font-normal tabular-nums text-ink-tertiary">{branches.length}</span>
          <ChevronRight size={12} aria-hidden="true" className={cn("text-ink-tertiary", open ? "rotate-90" : "rtl:-scale-x-100")} />
        </button>
      </h2>
      <ul id={list} hidden={!open} className="divide-y divide-hairline/35 rounded-xl bg-card">
        {branches.map((branch) => <BranchRow key={branch.path} branch={branch} done={id === "done"} />)}
      </ul>
    </section>
  );
}

function standing(branch: WorkBranch, done: boolean): string {
  const base = branch.base ?? "";
  const said = [
    branch.state === null ? t("work.unread")
      : branch.state === "left" ? t("work.ahead", { base, count: branch.ahead ?? 0 })
        : branch.state === "landed" ? t("work.landed", { base }) : t("work.noCommits"),
    branch.changed ? t("work.uncommitted", { count: branch.changed }) : "",
    done && branch.new ? t("work.new", { count: branch.new }) : "",
    localizedRelativeTime(branch.at, intlLocale()),
  ];
  return said.filter(Boolean).join(" · ");
}

function BranchRow({ branch, done }: { branch: WorkBranch; done: boolean }) {
  const [all, setAll] = useState(false);
  const threads = all ? branch.threads : branch.threads.slice(0, THREADS_SHOWN);
  const hidden = branch.threads.length - THREADS_SHOWN;
  const conflicts = [...(branch.baseConflicts.length && branch.base ? [{ branch: branch.base, files: branch.baseConflicts }] : []), ...branch.conflicts];
  return (
    <li data-work-branch={branch.branch} className="px-4 py-3">
      <p dir="auto" title={`${branch.branch}\n${branch.path}`} className="truncate font-medium text-ink">{branch.branch}</p>
      <p className="text-[12px] leading-4 text-ink-tertiary">{standing(branch, done)}</p>
      {conflicts.map((conflict) => <ConflictLine key={conflict.branch} {...conflict} />)}
      <div className="mt-2 flex flex-wrap items-center gap-1.5">
        {threads.map((thread) => <ThreadPill key={thread.threadId} thread={thread} />)}
        {hidden > 0 && (
          <button type="button" aria-expanded={all} onClick={() => setAll(!all)} className="ui-button ui-button-sm ui-button-ghost">
            {all ? t("work.fewer") : t("work.more", { count: hidden })}
          </button>
        )}
        {branch.threads.length === 0 && <span className="text-[12px] leading-4 text-ink-tertiary">{t("work.noThread")}</span>}
      </div>
    </li>
  );
}

function ConflictLine({ branch, files }: { branch: string; files: string[] }) {
  const names = files.slice(0, FILES_SHOWN).map((file) => file.slice(file.lastIndexOf("/") + 1));
  const rest = files.length - names.length;
  const told = rest > 0 ? [...names, t("work.moreFiles", { count: rest })] : names;
  return (
    <p title={files.join("\n")} className="mt-1 flex gap-1.5 text-ink-secondary">
      <TriangleAlert size={14} aria-hidden="true" className="mt-0.5 shrink-0 text-warning" />
      <span dir="auto" className="min-w-0 [overflow-wrap:anywhere]">{t("work.conflictsWith", { branch, files: told.join(", ") })}</span>
    </p>
  );
}

function ThreadPill({ thread }: { thread: WorkThread }) {
  const store = useStoreRef();
  const showThreads = useShowThreads();
  const bot = useStoreSelector((state) => state.bots.find((one) => one.id === thread.botId));
  const title = bot && bot.name !== thread.title ? `${bot.name} · ${thread.title}` : thread.title;
  return (
    <button type="button" className="ui-pill max-w-[min(280px,100%)]" title={title} aria-label={t("work.openThread", { title })}
      onClick={() => openThread(store.dispatch, { botId: thread.botId ?? "", threadId: thread.threadId }, store.state(), showThreads)}>
      {bot && <BotAvatar bot={bot} state="happy" size={16} motion="none" motionKey={0} animated={false} />}
      <span dir="auto" className="min-w-0 truncate">{thread.title}</span>
    </button>
  );
}
