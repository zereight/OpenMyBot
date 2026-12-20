import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { startThreadAutoArchive, type AutoArchiveHostDeps } from "./auto-archive.ts";

const DAY = 24 * 60 * 60 * 1000;
const NOW = 1_800_000_000_000;

function sweep(over: Partial<AutoArchiveHostDeps> = {}): { archived: string[]; cardsRead: string[] } {
  const archived: string[] = [];
  const cardsRead: string[] = [];
  startThreadAutoArchive({
    cloud: () => false,
    days: () => 5,
    bots: () => [{ id: "b" }],
    tasks: () => [{ threadId: "t", updatedAt: NOW - 6 * DAY } as ReturnType<AutoArchiveHostDeps["tasks"]>[number]],
    busy: () => false,
    waitingOnYou: () => false,
    queued: () => false,
    parked: () => false,
    awaitingTeammate: () => false,
    openDirectHandoff: () => false,
    openPersonCard: (threadId) => { cardsRead.push(threadId); return false; },
    hasWait: () => false,
    routineRun: () => false,
    routineResults: () => false,
    mainThread: () => undefined,
    archive: (_botId, threadId) => archived.push(threadId),
    ...over,
  });
  vi.advanceTimersByTime(60_000);
  return { archived, cardsRead };
}

describe("startThreadAutoArchive", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: NOW });
    vi.spyOn(console, "log").mockImplementation(() => {});
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it("archives an idle thread nothing holds", () => {
    expect(sweep()).toEqual({ archived: ["t"], cardsRead: ["t"] });
  });

  const reasons: Array<[string, Partial<AutoArchiveHostDeps>]> = [
    ["busy", { busy: () => true }],
    ["waiting on you", { waitingOnYou: () => true }],
    ["queued", { queued: () => true }],
    ["parked", { parked: () => true }],
    ["awaiting a teammate", { awaitingTeammate: () => true }],
    ["an open direct handoff", { openDirectHandoff: () => true }],
    ["waiting on a condition", { hasWait: () => true }],
    ["a routine's run", { routineRun: () => true }],
    ["a routine's results", { routineResults: () => true }],
    ["the bot's main thread", { mainThread: () => "t" }],
  ];
  it.each(reasons)("keeps a thread that is %s without reading its transcript for a card", (_label, over) => {
    expect(sweep(over)).toEqual({ archived: [], cardsRead: [] });
  });

  it("keeps a thread with an open card for the person", () => {
    expect(sweep({ openPersonCard: () => true }).archived).toEqual([]);
  });

  it("never reads the transcript of a thread that is not idle long enough", () => {
    const fresh = { threadId: "t", updatedAt: NOW - DAY } as ReturnType<AutoArchiveHostDeps["tasks"]>[number];
    expect(sweep({ tasks: () => [fresh] })).toEqual({ archived: [], cardsRead: [] });
  });
});
