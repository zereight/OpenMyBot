import { describe, expect, it } from "vitest";
import { visibleMessages } from "@/state/snapshot-navigation";
import { HELD_IN_BACKGROUND } from "@/state/message-history";
import { initialState, reducer, type AppState, type Bot, type Message } from "@/state/store";

describe("review: the background cap", () => {
  const row = (i: number): Message => ({ id: `w${i}`, at: i, parentId: i ? `w${i - 1}` : null, role: "bot", kind: "text", text: `l${i}` }) as Message;
  const reader = { id: "reader", threadId: "read", name: "Reader", messages: [], hasMore: false, tasks: [] } as unknown as Bot;
  it("still holds when the conversation has a pinned message more than 600 rows back", () => {
    const messages = Array.from({ length: HELD_IN_BACKGROUND }, (_, i) => row(i));
    const worker = { id: "worker", threadId: "work", name: "Worker", messages, hasMore: false, activeLeafId: messages.at(-1)!.id, pinnedMessageId: "w5", tasks: [] } as unknown as Bot;
    let state: AppState = { ...initialState, bots: [worker, reader], selectedId: "reader", activeView: "chat" };
    for (let i = HELD_IN_BACKGROUND; i < HELD_IN_BACKGROUND + 500; i++) state = reducer(state, { type: "messageAdded", threadId: "work", message: row(i) });
    expect(state.bots[0]!.messages.length).toBeLessThanOrEqual(HELD_IN_BACKGROUND);
  });
});

describe("review: a queued frame older than the snapshot's tail", () => {
  it("lands where it belongs, not after the newest row", () => {
    const row = (i: number, kind = "activity"): Message => ({ id: `r${i}`, at: i, parentId: i ? `r${i - 1}` : null, role: i === 0 ? "user" : "bot", kind,
      text: `r${i}`, ...(kind === "activity" ? { tool: { name: `step ${i}`, ok: true, input: "{}" } } : {}) }) as Message;
    // The snapshot sent r11..r30; r5 was queued from the stream while it was read.
    const tail = Array.from({ length: 20 }, (_, k) => row(11 + k));
    const bot = { id: "b", threadId: "t", name: "B", messages: tail, hasMore: true, activeLeafId: "r30", tasks: [] } as unknown as Bot;
    const other = { id: "o", threadId: "ot", name: "O", messages: [], hasMore: false, tasks: [] } as unknown as Bot;
    let state: AppState = { ...initialState, bots: [bot, other], selectedId: "o", activeView: "chat" };
    state = reducer(state, { type: "messageAdded", threadId: "t", message: row(5) });
    const held = state.bots[0]!;
    expect(held.messages.findLast((m) => m.kind === "activity" && m.tool)?.id).toBe("r30");
  });
});

describe("a selected tail while its older page is still loading", () => {
  it("does not append a queued historical frame after the newest reply", () => {
    const rows = Array.from({ length: 31 }, (_, index) => ({ id: `r${index}`, at: index, parentId: index ? `r${index - 1}` : null,
      role: index === 0 ? "user" : "bot", kind: "text", text: `r${index}` }) as Message);
    const bot = { id: "b", threadId: "t", name: "B", messages: rows.slice(11), hasMore: true, activeLeafId: "r30", tasks: [] } as unknown as Bot;
    let state: AppState = { ...initialState, bots: [bot], selectedId: "b", activeView: "chat", loadingOlder: { t: true } };
    state = reducer(state, { type: "messageAdded", threadId: "t", message: rows[5]! });
    expect(state.bots[0]!.messages.at(-1)?.id).toBe("r30");
    expect(state.bots[0]!.activeLeafId).toBe("r30");
    state = reducer(state, { type: "olderMessages", threadId: "t", generation: 0, before: "r11", messages: rows.slice(0, 11), hasMore: false });
    expect(state.bots[0]!.messages).toEqual(rows);
    expect(visibleMessages(state.bots[0]!)).toEqual(rows);
  });
});

describe("review: a genuinely new row whose server time is behind the tail's first row", () => {
  const rows = Array.from({ length: 20 }, (_, k) => ({ id: `r${k}`, at: 1_000_000 + k, parentId: k ? `r${k - 1}` : "r-1", role: "bot", kind: "text", text: `r${k}` }) as Message);
  const bot = { id: "b", threadId: "t", name: "B", messages: rows, hasMore: true, activeLeafId: "r19", tasks: [] } as unknown as Bot;
  const other = { id: "o", threadId: "ot", name: "O", messages: [], hasMore: false, tasks: [] } as unknown as Bot;
  const land = (message: Partial<Message>) => reducer({ ...initialState, bots: [bot, other], selectedId: "o", activeView: "chat" },
    { type: "messageAdded", threadId: "t", message: { id: "new", at: 999_000, role: "bot", kind: "text", text: "NEW REPLY", ...message } as Message }).bots[0]!;

  it("is kept (server clock stepped back a second)", () => {
    expect(land({ parentId: "r19" }).messages.at(-1)?.id).toBe("new");
  });

  it("is kept when it continues any held row, or names no parent at all", () => {
    expect(land({ parentId: "r7" }).messages.at(-1)?.id).toBe("new");
    expect(land({ parentId: null }).messages.at(-1)?.id).toBe("new");
    expect(land({}).messages.at(-1)?.id).toBe("new");
  });
});
