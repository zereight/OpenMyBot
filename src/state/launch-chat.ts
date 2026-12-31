import { useEffect, useRef } from "react";
import { useUnsentSendsShown } from "@/lib/drafts";
import { reopenUnsentNewChat } from "./new-chat";
import { launchNavigation } from "./read-visible";
import type { Action, AppState } from "./store";
import { botOpensTo, openBot } from "./thread-navigation";

export function useLaunchChat(state: AppState, showThreads: boolean, dispatch: (action: Action) => void): void {
  const unsentShown = useUnsentSendsShown();
  const launch = useRef<{ openedOn: string; settled: boolean } | null>(null);
  useEffect(() => {
    if (!state.hydrated || !state.config || launch.current?.settled) return;
    const first = !launch.current;
    if (!first && !unsentShown) return;
    launch.current = { openedOn: launch.current?.openedOn ?? state.selectedId, settled: unsentShown };
    const bot = state.bots.find((candidate) => candidate.id === state.selectedId);
    if (!bot || bot.id !== launch.current.openedOn || state.activeView !== "chat") return;
    launchNavigation(() => {
      if (!state.newChat && reopenUnsentNewChat(dispatch, bot)) return;
      if (first && botOpensTo(bot, showThreads) !== bot.threadId) openBot(dispatch, bot, showThreads);
    });
  }, [state.hydrated, state.config, state.bots, state.selectedId, state.activeView, state.newChat, showThreads, unsentShown, dispatch]);
}
