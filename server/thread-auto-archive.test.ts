import { describe, expect, it } from "vitest";
import { autoArchiveDue, sweepAutoArchive, type AutoArchiveThread } from "./thread-auto-archive.ts";

const DAY = 24 * 60 * 60 * 1000;
const NOW = 1_800_000_000_000;

function thread(over: Partial<AutoArchiveThread> = {}): AutoArchiveThread {
  return { botId: "b", threadId: "t", lastActivityAt: NOW - 6 * DAY, ...over };
}

describe("autoArchiveDue", () => {
  it("archives a thread idle for more than the window", () => {
    expect(autoArchiveDue(thread(), 5, NOW)).toBe(true);
  });

  it("archives a thread idle for exactly the window", () => {
    expect(autoArchiveDue(thread({ lastActivityAt: NOW - 5 * DAY }), 5, NOW)).toBe(true);
  });

  it("keeps a thread idle for one millisecond less than the window", () => {
    expect(autoArchiveDue(thread({ lastActivityAt: NOW - 5 * DAY + 1 }), 5, NOW)).toBe(false);
  });

  const kept: Array<[string, Partial<AutoArchiveThread>]> = [
    ["already archived", { archivedAt: NOW - DAY }],
    ["pinned", { pinned: true }],
    ["unread", { unread: true }],
    ["a room lane", { roomLane: true }],
    ["a shared chat", { sharedChat: true }],
    ["a bot API thread", { botApi: true }],
    ["an outside thread", { outside: true }],
    ["an open work thread", { openedByKind: "work" }],
    ["an open pair thread", { openedByKind: "pair" }],
    ["snoozed until a time", { snoozedUntil: NOW + DAY }],
    ["snoozed indefinitely", { snoozedUntil: 0 }],
    ["parked at the computer", { activity: "parked.computer" }],
    ["waiting on you", { activity: "waiting-on-you" }],
  ];
  it.each(kept)("keeps a thread that is %s", (_label, over) => {
    expect(autoArchiveDue(thread(over), 5, NOW)).toBe(false);
  });

  it("archives a work thread once it has closed", () => {
    expect(autoArchiveDue(thread({ openedByKind: "work", closedAt: NOW - 6 * DAY }), 5, NOW)).toBe(true);
  });

  it("archives a thread whose snooze already lapsed", () => {
    expect(autoArchiveDue(thread({ snoozedUntil: NOW - DAY }), 5, NOW)).toBe(true);
  });
});

describe("sweepAutoArchive", () => {
  it("archives only the due threads and reports how many", () => {
    const archived: string[] = [];
    const count = sweepAutoArchive({
      days: () => 5,
      threads: () => [thread({ threadId: "old" }), thread({ threadId: "fresh", lastActivityAt: NOW - DAY })],
      held: () => false,
      archive: (_botId, threadId) => archived.push(threadId),
      now: () => NOW,
      log: () => {},
    });
    expect(archived).toEqual(["old"]);
    expect(count).toBe(1);
  });

  it("does nothing when the setting is off", () => {
    const archived: string[] = [];
    const count = sweepAutoArchive({
      days: () => null,
      threads: () => [thread()],
      held: () => false,
      archive: (_botId, threadId) => archived.push(threadId),
      now: () => NOW,
    });
    expect(count).toBe(0);
    expect(archived).toEqual([]);
  });

  it("keeps a due thread that is held", () => {
    const archived: string[] = [];
    const count = sweepAutoArchive({
      days: () => 5,
      threads: () => [thread({ threadId: "held" }), thread({ threadId: "free" })],
      held: (one) => one.threadId === "held",
      archive: (_botId, threadId) => archived.push(threadId),
      now: () => NOW,
      log: () => {},
    });
    expect(archived).toEqual(["free"]);
    expect(count).toBe(1);
  });

  it("asks what holds a thread only when the thread itself is due", () => {
    const asked: string[] = [];
    sweepAutoArchive({
      days: () => 5,
      threads: () => [
        thread({ threadId: "archived", archivedAt: NOW - DAY }),
        thread({ threadId: "pinned", pinned: true }),
        thread({ threadId: "fresh", lastActivityAt: NOW - DAY }),
        thread({ threadId: "due" }),
      ],
      held: (one) => { asked.push(one.threadId); return false; },
      archive: () => {},
      now: () => NOW,
      log: () => {},
    });
    expect(asked).toEqual(["due"]);
  });
});
