import type { WireBot } from "../../shared/wire.ts";

export type BrowserBot = Pick<WireBot, "id" | "name" | "browserProfile" | "recordBrowserSteps"> & Partial<Pick<WireBot, "browser" | "computer">>;

export interface BrowserBots {
  readonly bots: readonly BrowserBot[];
  bot(id: string): BrowserBot | null;
  botByThread(threadId: string): BrowserBot | null;
}
