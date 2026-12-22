import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { automationContextText } from "./automation-reports.ts";
import { selectReplay } from "./context-rebuild.ts";
import { isContextMessage } from "./delta-context.ts";
import { digestPromptLine } from "./digest.ts";
import { sinceFreshStart } from "./fresh-start.ts";
import { transcriptText } from "./replies.ts";
import type { Message } from "./store.ts";
import { buildRecoveryText, buildTurnContext } from "./turn-context.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/history.vectors.json", import.meta.url));

const digest = (over: Record<string, unknown>) => ({ turnId: "t", botId: "b", threadId: "c", at: 1, durationMs: 1, tools: [], toolCalls: 0, memory: [], reply: "", hookCoverage: "full", ...over });
const cite = "<!--omb-citation-v1:abc_-1-->\n";

type Said = Partial<Message> & Pick<Message, "role" | "kind">;
const you = (text: string): Said => ({ role: "user", kind: "text", text });
const bot = (text: string, over: Partial<Message> = {}): Said => ({ role: "bot", kind: "text", text, ...over });

const conversations: Record<string, Said[]> = {
  empty: [],
  "a bot line only": [bot("hello")],
  plain: [you("hi"), bot(`${cite}there ${cite}friend`), { role: "bot", kind: "activity", tool: { name: "bash" } }, you("😀 again")],
  "voice notes": [you("hi"), bot("  text  ", { attachments: [{ kind: "audio", text: " spoken " }, { kind: "image", text: "no" }] as Message["attachments"] })],
  digests: [you("go"), ...[
    {}, { hookCoverage: "none" }, { error: "boom\n  now", reply: "done  here" },
    { tools: [{ name: "bash", count: 2, failed: 1 }, { name: "read", count: 1, failed: 0 }], toolsDropped: 3, hookCoverage: "preview" },
    { files: { changed: ["a", "b"], added: [], deleted: ["c"], truncated: 2 }, memory: [{ kind: "added", path: "memory/x.md" }], memoryDropped: 1 },
    { files: { changed: [], added: [], deleted: [] } }, { reply: "가".repeat(900) },
  ].map((over): Said => ({ role: "bot", kind: "digest", text: "[digest]", digest: digest(over) as Message["digest"] }))],
  "over the count": Array.from({ length: 47 }, (_, i) => (i % 2 ? bot(`answer ${i}`) : you(`question ${i}`))),
  "over the bytes": Array.from({ length: 12 }, (_, i) => you(`${i} ${"가".repeat(1_000)}`)),
  "started fresh": [you("gone"), bot("gone too"), { role: "bot", kind: "compaction", compaction: { summary: "", firstKeptId: "", foldedThroughId: "m1", tokensBefore: 0, by: "person", fresh: true } }, you("after"), bot("here")],
  "nothing since fresh": [you("gone"), { role: "bot", kind: "compaction", compaction: { summary: "", firstKeptId: "", foldedThroughId: "m0", tokensBefore: 0, by: "person", fresh: true } }],
  summarized: [you("old"), bot("older"), you("kept"), { role: "bot", kind: "compaction", compaction: { summary: `They "agreed" ${"가".repeat(3_000)}`, firstKeptId: "m2", foldedThroughId: "m1", tokensBefore: 9, by: "harness" } }, bot("after")],
  "summarized whole": [you("old"), bot("older"), { role: "bot", kind: "compaction", compaction: { summary: "All of it.", firstKeptId: "", foldedThroughId: "m1", tokensBefore: 9, by: "person" } }],
  "a summary of another branch": [you("old"), { role: "bot", kind: "compaction", compaction: { summary: "x", firstKeptId: "zz", foldedThroughId: "m0", tokensBefore: 9, by: "harness" } }, bot("after")],
  answers: [bot("Which one?"), { ...you("this"), replyToId: "m0" }, { ...bot("noted"), replyToId: "m1" }, { role: "bot", kind: "widget", text: "pick" }, { ...you("a"), replyToId: "m3" }],
  automations: [you("go"), ...[{ name: "Daily \"q\"" }, { name: "", failed: true }, { name: "D", needsYou: true }, { name: "D", partial: true }, { name: "D", recovered: true }]
    .map((line): Said => bot("report", { automation: { routineId: "r", runId: "1", ...line } as Message["automation"] }))],
  "one too long": [you("first"), you("é😀".repeat(9_000))],
};

const timeless = (text: string) => text.replace(/ at \d{4}-\d\d-\d\d \d\d:\d\d · /g, " at <time> · ");
const computed = Object.entries(conversations).map(([name, said]) => {
  const messages = said.map((message, i) => ({ ...message, id: `m${i}`, at: i, ...(i ? { parentId: `m${i - 1}` } : {}) })) as Message[];
  const byId = new Map(messages.map((m) => [m.id, m]));
  const last = messages.findLast((m) => m.compaction && !m.compaction.fresh);
  const compaction = last?.compaction ? { ...last.compaction, id: last.id } : undefined;
  const context = sinceFreshStart(messages).filter(isContextMessage).map((m) => ({
    id: m.id, role: m.role === "user" ? "user" as const : "assistant" as const,
    text: m.kind === "compaction" ? "" : m.kind === "digest" && m.digest ? digestPromptLine(m.digest, "Bot")
      : m.automation ? automationContextText(m.automation, m.at, transcriptText(m, byId)) : transcriptText(m, byId),
  }));
  const transcript = selectReplay(context, { compaction }).inline.map(({ role, text }) => ({ role, text }));
  const joined = context.some((m) => m.role === "user")
    ? buildTurnContext({ text: "now", transcript, rewound: false, fresh: true, externallyUpdated: false, replaysNatively: false }).turnText
    : "now";
  const rewound = buildTurnContext({ text: "now", transcript, rewound: true, fresh: false, externallyUpdated: false, replaysNatively: false }).turnText;
  return { name, messages, joined: timeless(joined), lost: timeless(buildRecoveryText({ text: "now", transcript }) ?? "now"), rewound: timeless(rewound) };
});

it("replays a conversation the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(computed, "How a conversation is replayed changed. Port the same change to server/rust/src/history.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/history-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
