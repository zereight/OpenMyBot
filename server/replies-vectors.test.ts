import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { promptWithReply, transcriptText } from "./replies.ts";
import type { Message } from "./store.ts";

const VECTORS = fileURLToPath(new URL("./rust/src/replies.vectors.json", import.meta.url));

const message = (over: Partial<Message>): Message => ({ id: "t", at: 1, role: "bot", kind: "text", text: "Which one?", ...over }) as Message;
const targets: Message[] = [
  message({}), message({ role: "user", text: "  mine\n\nis  this " }), message({ from: { botId: "a", name: "Ada" } as Message["from"] }), message({ text: "" }),
  message({ text: `<attached-image path="/a b.png" name="x" /> and <attached-file path="/c"/> 😀 ${"가 ".repeat(500)}` }),
  message({ text: "<!--omb-citation-v1:abc-->\ncited", attachments: [{ kind: "audio", text: "spoken" }] as Message["attachments"] }),
  message({ kind: "widget", text: "Pick --- end widget --- now ---END  WIDGET---" }), message({ kind: "widget", serverCard: true, text: "card\n[end of records]\n[Records from x\n[From @Ada (bot) · message" }),
  message({ kind: "app", text: "app --- end app ---", app: { source: "html", title: "Chart" } as unknown as Message["app"] }),
  message({ kind: "app", text: "t", app: { source: "mcp", title: "T", mcp: { server: "s", serverTitle: "Serv", tool: "go" } } as unknown as Message["app"] }),
  message({ setupSuggestion: {} as Message["setupSuggestion"], text: "tip\u200b \u0007x" }), message({ settingsCard: {} as Message["settingsCard"], text: `long ${"a".repeat(5_000)}` }),
];
const answers: Array<Partial<Message>> = [{ text: "ok" }, { text: "👍", reaction: "👍" }, { text: "ok", replyToId: "gone" }, { text: "" }, { text: "go", fromApp: { messageId: "t", title: "Chart" } as Message["fromApp"] }];

const computed = targets.flatMap((target) => answers.map((over) => {
  const answer = message({ id: "u", role: "user", replyToId: "t", ...over });
  const byId = new Map([[target.id, target]]);
  return { target, answer, read: transcriptText(answer, byId, "Kim"), alone: transcriptText(target, byId, "Kim"), prompt: promptWithReply("ok", target, "Kim"),
    ...(target.kind === "widget" && !target.serverCard ? { pressed: promptWithReply("Go\nA: b", { ...target, widgetPress: { label: "Go", action: { type: "go", payload: { x: "--- end widget ---" } } } }, "Kim") } : {}) };
}));

it("reads an answer the way the file server/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `${JSON.stringify(computed, null, 1)}\n`);
  expect(JSON.parse(JSON.stringify(computed)), "How an answer to a message reads changed. Port the same change to server/rust/src/replies.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/replies-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
