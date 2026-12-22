import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { selectReplay } from "./context-rebuild.ts";
import { contextText, isContextMessage } from "./delta-context.ts";
import { digestPromptLine } from "./digest.ts";
import { sinceFreshStart } from "./fresh-start.ts";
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
  "one too long": [you("first"), you("é😀".repeat(9_000))],
};

const computed = Object.entries(conversations).map(([name, said]) => {
  const messages = said.map((message, i) => ({ ...message, id: `m${i}`, at: i, ...(i ? { parentId: `m${i - 1}` } : {}) })) as Message[];
  const context = sinceFreshStart(messages).filter(isContextMessage).map((m) => ({
    id: m.id, role: m.role === "user" ? "user" as const : "assistant" as const,
    text: m.kind === "digest" && m.digest ? digestPromptLine(m.digest, "Bot") : contextText(m),
  }));
  const transcript = selectReplay(context).inline.map(({ role, text }) => ({ role, text }));
  const joined = context.some((m) => m.role === "user")
    ? buildTurnContext({ text: "now", transcript, rewound: false, fresh: true, externallyUpdated: false, replaysNatively: false }).turnText
    : "now";
  const rewound = buildTurnContext({ text: "now", transcript, rewound: true, fresh: false, externallyUpdated: false, replaysNatively: false }).turnText;
  return { name, messages, joined, lost: buildRecoveryText({ text: "now", transcript }) ?? "now", rewound };
});

it("replays a conversation the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(computed, "How a conversation is replayed changed. Port the same change to server/rust/src/history.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/history-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
