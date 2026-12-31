import { TriangleAlert } from "lucide-react";
import { t } from "@/lib/i18n";
import { useShowThreads } from "@/lib/thread-preferences";
import { useStoreRef } from "@/state/store-ref";
import { useStoreSelector } from "@/state/store-select";
import { openThread } from "@/state/thread-navigation";
import { BotAvatar } from "./Avatar";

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

const FILES_SHOWN = 3;

export function conflictsOf(branch: WorkBranch): WorkBranch["conflicts"] {
  const base = branch.baseConflicts.length > 0 && branch.base ? [{ branch: branch.base, files: branch.baseConflicts }] : [];
  return [...base, ...branch.conflicts];
}

export function ConflictLine({ branch, files }: { branch: string; files: string[] }) {
  const names = files.slice(0, FILES_SHOWN).map((file) => file.slice(file.lastIndexOf("/") + 1));
  const rest = files.length - names.length;
  const told = rest > 0 ? [...names, t("work.moreFiles", { count: rest })] : names;
  return (
    <p title={files.join("\n")} className="mt-1 flex gap-1.5 text-ink">
      <TriangleAlert size={14} aria-hidden="true" className="mt-0.5 shrink-0 text-warning" />
      <span dir="auto" className="min-w-0 [overflow-wrap:anywhere]">{t("work.conflictsWith", { branch, files: told.join(", ") })}</span>
    </p>
  );
}

export function ThreadPill({ thread }: { thread: WorkThread }) {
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
