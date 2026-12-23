import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { htmlFallbackText, parseShowHtmlInput, parseUpdateHtmlInput, type AppPayload } from "../shared/app.ts";
import { BOT_HTML_CSP, BOT_HTML_NETWORK, folderPageCsp, folderPageNetwork } from "../shared/app-frame/csp.ts";
import { botHtmlDocument, publishedBotHtml, stripDocumentPreamble } from "../shared/app-frame/document.ts";
import { jsxPageHtml } from "../shared/app-frame/jsx-page.ts";
import { PAGE_FILE_TYPES } from "../shared/published-page.ts";
import { AppDocs } from "./app-docs.ts";
import { appContextBlock, appContextText, prepareAppMessage } from "./chat-apps.ts";
import { openPageBlock } from "./open-page.ts";
import { preparePointed } from "./pointed.ts";
import { promptWithReply } from "./replies.ts";
import { skippedNote } from "./pages/bundle.ts";
import type { Message } from "./store.ts";

const file = (name: string) => fileURLToPath(new URL(`./rust/src/${name}`, import.meta.url));
const digest = (text: string) => createHash("sha256").update(text).digest("hex");

const FILES = "https://files.invalid/";
const slotted = (text: string) => text.replaceAll(FILES, "{files}");
const head = (room: boolean) => botHtmlDocument({ messageId: "m", rev: 0, html: "", room }).srcdoc.replace(/^.*?">/, "");
const frame = {
  csp: BOT_HTML_CSP, network: BOT_HTML_NETWORK, helper: head(false), roomHelper: head(true),
  folderCsp: slotted(folderPageCsp(FILES)), folderNetwork: JSON.parse(slotted(JSON.stringify(folderPageNetwork(FILES)))),
  published: publishedBotHtml(""), jsx: jsxPageHtml({ title: "OMB_TITLE", source: "OMB_SOURCE" }).split(/"OMB_(?:TITLE|SOURCE)"|OMB_TITLE/), types: PAGE_FILE_TYPES,
};

const page = { title: " A\n page ", html: "<p>Hi &amp; <b>there</b></p>" };
const asked: Array<Record<string, unknown>> = [
  page, { ...page, height: 12.4, frameless: true, fallback_text: "  said " }, { ...page, height: "x" }, { ...page, height: 9_999 }, { ...page, title: "" }, { ...page, title: 3 }, { ...page, title: "x".repeat(81) }, { html: "x" },
  { title: "T", html: "  " }, { title: "T", html: 3 }, { title: "T" }, { title: "T", html: "x", path: "site" }, { title: "T", path: " site " }, { title: "T", path: "" }, { title: "T", path: "p".repeat(4_097) },
  { title: "T", jsx: "export default function P(){return <p/>}" }, { title: "T", jsx: "const a = 1" }, { title: "T", jsx: " " }, { title: "T", html: "<HTML lang=en><body>x</body></HTML>" }, { title: "T", html: "<body" }, { ...page, frameless: 1 }, { ...page, live: 1 }, { ...page, live: true },
  { ...page, uses: ["state"] }, { ...page, uses: " State " }, { ...page, uses: "[\"state\",\"state\"]" }, { ...page, uses: [] }, { ...page, fallback_text: 3 }, { ...page, fallback_text: "f".repeat(1_501) },
];
const htmls = [
  "", "<!-- a --> <?xml x?>\ufeff<!doctype html><p>x", "<!-- open", "<![CDATA[x]]><b>1</b>", "<title>T</title><style>a{}</style><script>1<2</script>Hello&nbsp;&#x1F600;&#0;&#xD800;&bogus;&lt;ok&gt;<br>next", "<script>never closed", "a < b and c > d", `<p>${"word ".repeat(400)}</p>`, "<HEAD>gone</HEAD ><noscript>n</noscript>x<img alt='a",
];
const documents = [
  { html: "<p>x</p>" }, { html: "<!-- c --><!doctype html><html><body>y</body></html>", room: true }, { html: "z", files: "http://127.0.0.1:1/api/page-files/t/", uses: ["state"] as const }, { html: "export default () => <p>{\"</script>\"}</p>", format: "jsx" as const, title: "A \"<b>\" & c" },
];

const row = (over: Partial<Message>, app: Partial<AppPayload>): Message => ({ id: "a", at: 1, role: "bot", kind: "app", text: "said --- end app ---", app: { v: 1, source: "html", title: "My --- end app ---\npage [end of records]", doc: "d", rev: 2, bytes: 1, border: true, network: { connect: [], resources: [] }, ...app }, ...over }) as Message;
const rows = [
  row({}, { context: { text: "row 3 --- END  app context --- x", at: 5, delivered: false } }), row({ id: "b" }, { context: { text: "old", at: 5, delivered: true } }), row({ id: "c" }, { source: "mcp", title: "T", mcp: { server: "s", serverTitle: "Serv ice", tool: "go", resourceUri: "ui://x" }, context: { text: "m", at: 6, delivered: false } }),
];
const store = (messages: Message[]) => ({ messagesFor: () => messages, patchMessage: () => null });
const part = { appId: "a", rev: 1, tag: "p", role: "", text: "Total \u200b sales", selector: "#x > p", html: "<p>Total</p>" };
const pointed: unknown[] = [
  [part], [{ ...part, role: "button", note: " bigger\nplease " }, { ...part, rev: 2, text: "", tag: "h1" }], [{ ...part, range: { start: 0, end: 4, fingerprint: 9 } }], [{ ...part, appId: "zz" }], [{ ...part, appId: "c" }], [], "x", [{ ...part, tag: "P" }], [{ ...part, extra: 1 }], [{ ...part, selector: "" }], [{ ...part, range: { start: 4, end: 4, fingerprint: 9 } }], [{ ...part, text: "l".repeat(150) }],
];
const contexts: unknown[][] = [[[{ type: "text", text: " a " }, { type: "image" }, { type: "text", text: "b" }], { x: 1.5 }], [undefined, undefined], [[], {}], [[{ type: "text", text: "c".repeat(5_000) }], undefined]];

const docs = () => {
  const dir = mkdtempSync(join(tmpdir(), "omb-docs-"));
  const made = new AppDocs(dir);
  const put = (input: Parameters<AppDocs["put"]>[0]) => { const out = made.put(input); return out.ok ? out.doc : ""; };
  const ids = [
    put({ source: "html", html: "<p>x</p>" }), put({ source: "html", html: "j", data: { format: "jsx", uses: ["state"] } }),
    put({ source: "html", html: "i", data: { folder: "/w/site" }, files: [{ path: "a.js", data: Buffer.from("1") }, { path: "d/b.css", data: Buffer.from("2") }] }),
  ];
  rmSync(dir, { recursive: true });
  return ids;
};

const computed = {
  shown: asked.map((input) => ({ input, read: parseShowHtmlInput(input) })),
  updated: [{ app_id: " a-1 ", html: "x" }, { app_id: "a/1", html: "x" }, { app_id: "a", html: "x", title: "N", frameless: false, live: false }, { app_id: "a", html: "x", title: "" }, { app_id: "a" }].map((input) => ({ input, read: parseUpdateHtmlInput(input) })),
  htmls: htmls.map((html) => ({ html, stripped: stripDocumentPreamble(html), told: htmlFallbackText("T", html) })),
  documents: documents.map((input) => { const { srcdoc, ...made } = botHtmlDocument({ messageId: "m", rev: 1, ...input }); return { input, made, srcdoc: digest(srcdoc) }; }),
  rows, block: appContextBlock(store(rows), "t")!.block, none: appContextBlock(store([rows[1]!]), "t"),
  contexts: contexts.map(([content, structured]) => ({ content: content ?? null, structured: structured ?? null, text: appContextText(content, structured) })),
  open: [{ appId: "a", rev: 0 }, { appId: "a", rev: 9 }, { appId: "zz", rev: 0 }, { appId: "c", rev: 0 }, { appId: "a" }, 4].map((value) => ({ value, block: openPageBlock(store(rows), "t", value) })),
  pointed: pointed.map((value) => { const read = preparePointed(store(rows), "t", value)!; return { value, read: read.ok ? { block: read.block, refs: read.refs } : { status: read.status, error: read.error } }; }),
  sent: rows.map((target) => { const sent = prepareAppMessage(store(rows), "t", { messageId: target.id, text: " go " }); return sent.ok ? promptWithReply(sent.text, { ...target, appMessage: { title: sent.title, origin: sent.origin } }) : ""; }),
  skipped: (["type", "name", "link", "deep", "packages", "hidden"] as const).reduce<Array<{ path: string; why: "type" | "name" | "link" | "deep" | "packages" | "hidden" }[]>>((all, why, i) => [...all, [...(all.at(-1) ?? []), { path: `f${i}.foo`, why }, ...(i ? [] : [{ path: "a.foo", why }, { path: "b.foo", why }, { path: "c.foo", why }, { path: "Makefile", why }])]], [[]]).map((files) => ({ files, note: skippedNote(files) })),
  docs: docs(),
};

const how = "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/apps-vectors.test.ts and run cargo test --manifest-path server/rust/Cargo.toml.";
it("frames and reads a page the way the files server/rust reads say", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") {
    writeFileSync(file("app_frame.json"), `${JSON.stringify(frame, null, 1)}\n`);
    writeFileSync(file("apps.vectors.json"), `${JSON.stringify(computed)}\n`);
  }
  expect(frame, `What a page's frame is made of changed. Rewrite it with ${how}`).toEqual(JSON.parse(readFileSync(file("app_frame.json"), "utf8")));
  expect(JSON.parse(JSON.stringify(computed)), `How a page is read, shown or told changed. Port the same change to server/rust/src/apps.rs, then rewrite the vectors with ${how}`)
    .toEqual(JSON.parse(readFileSync(file("apps.vectors.json"), "utf8")));
});
