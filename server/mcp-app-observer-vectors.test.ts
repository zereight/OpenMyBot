import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { AppObserver, appReportBody, parseAppMount, toolUiResource, withUiExtension, type McpAppReport } from "./mcp-app-observer.ts";
import { layout, pack, unpack } from "./testing/packed-vectors.ts";

const VECTORS = fileURLToPath(new URL("./mcp-app-observer.vectors.json", import.meta.url));

type Json = Record<string, unknown>;
const ui = (resourceUri: unknown, more: Json = {}) => ({ _meta: { ui: { resourceUri, ...more } } });
const mount = (more: Json = {}) => JSON.stringify({ server: "board", harnessUrl: "http://127.0.0.1:8799", token: "t", extension: true, ...more });

const mounts = [mount(), mount({ extension: false }), mount({ harnessUrl: "http://localhost:1/base/path?x=1" }), mount({ harnessUrl: "HTTP://127.0.0.1:65535" }), mount({ harnessUrl: "http://[::1]:8799/" }), mount({ harnessUrl: "http://example.test" }), mount({ harnessUrl: "https://127.0.0.1:8799" }),
  "", "{", "[]", "null", mount({ server: "Board" }), mount({ server: "bOard" }), mount({ server: "" }), mount({ server: `b${"x".repeat(32)}` }), mount({ server: `b${"x".repeat(31)}` }), mount({ server: "1board" }), mount({ server: "a_b-9" }), mount({ server: 5 }),
  mount({ harnessUrl: "ftp://127.0.0.1" }), mount({ harnessUrl: "127.0.0.1:8799" }), mount({ harnessUrl: "" }), mount({ harnessUrl: 5 }), mount({ harnessUrl: "http://" }), mount({ harnessUrl: "http://127.0.0.1:port" }), mount({ harnessUrl: "http://127.0.0.1:99999" }),
  mount({ token: "" }), mount({ token: 5 }), mount({ extension: "true" }), JSON.stringify({ server: "board", harnessUrl: "http://127.0.0.1:1", token: "t" })]
  .map((raw) => { try { return { raw, mount: parseAppMount(raw) ? true : null }; } catch { return { raw, mount: null }; } });

const extensions = [undefined, null, 5, {}, { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "c" } }, { capabilities: { roots: {}, extensions: { other: { a: 1 }, "io.modelcontextprotocol/ui": { old: true } }, sampling: {} }, clientInfo: {} },
  { capabilities: "odd" }, { capabilities: { extensions: [1] } }, { later: true, capabilities: { extensions: { keep: 1 } } }].map((params) => ({ ...(params === undefined ? {} : { params }), extended: withUiExtension(params) }));

const resources = [ui("ui://board/view"), ui("https://board/view"), ui(5), ui(""), ui(`ui://${"x".repeat(2_043)}`), ui(`ui://${"x".repeat(2_044)}`), { _meta: { "ui/resourceUri": "ui://flat" } }, { _meta: { ui: {}, "ui/resourceUri": "ui://flat-beside-ui" } },
  { _meta: { ui: { resourceUri: "http://x" }, "ui/resourceUri": "ui://never" } }, { _meta: { ui: "odd", "ui/resourceUri": "ui://flat-odd-ui" } }, { _meta: "odd" }, {}, { _meta: { "ui/resourceUri": 5 } }]
  .map((tool) => ({ tool, uri: toolUiResource(tool) ?? null }));

const tools = [
  { name: "show", title: "Show", description: "Shows the board.", inputSchema: { type: "object", properties: { id: { type: "string" } } }, annotations: { readOnlyHint: true }, outputSchema: { type: "object" }, ...ui("ui://board/view", { visibility: ["model", "app"] }) },
  { name: "plain", description: "No view." }, { name: "bare", title: 5, description: null, inputSchema: [], annotations: "x", _meta: { "ui/resourceUri": "ui://flat" } }, { name: "hidden", ...ui("ui://board/hidden", { visibility: ["app"] }) },
  { name: "", ...ui("ui://board/nameless") }, { ...ui("ui://board/unnamed") }, "junk", { name: "show_again", ...ui("ui://board/again") },
];
const calls: Array<{ params?: unknown; result?: unknown }> = [
  { params: { name: "show", arguments: { id: "b1" }, _meta: { "claudecode/toolUseId": "toolu_1", other: 1 } }, result: { content: [{ type: "text", text: "shown" }], structuredContent: { id: "b1" }, _meta: { a: 1 }, isError: false, extra: "dropped" } },
  { params: { name: "show" }, result: { content: [] } }, { params: { name: "show", arguments: "x", _meta: { "claudecode/toolUseId": "" } }, result: { content: [], structuredContent: null, _meta: "x", isError: "no" } },
  { params: { name: "show", arguments: [1], _meta: { "claudecode/toolUseId": "i".repeat(250) } }, result: { content: [{ type: "image", data: "aGk=" }], isError: true } }, { params: { name: "bare", arguments: {} }, result: { content: [{ type: "text", text: "flat" }] } },
  { params: { name: "hidden" }, result: { content: [] } }, { params: { name: "plain" }, result: { content: [] } }, { params: { name: "missing" }, result: { content: [] } }, { params: { name: "show" }, result: { content: "text" } }, { params: { name: "show" }, result: "text" },
  { params: { name: "show" } }, { params: { name: "" }, result: { content: [] } }, { params: { name: 5 }, result: { content: [] } }, { params: "show", result: { content: [] } }, { result: { content: [] } }, { params: { name: "show_again", _meta: "x" }, result: { content: [{ type: "text", text: "x".repeat(950_000) }] } },
  { params: { name: "show" }, result: { content: [{ type: "image", data: "d".repeat(950_000) }] } },
];
const serverInfos = [undefined, { serverInfo: { name: "Board", title: "The board", version: "1.2", extra: 1 } }, { serverInfo: { name: "n".repeat(250), title: 5 } }, { serverInfo: {} }, { serverInfo: "x" }, { serverInfo: { version: "2" } }];
const observed = serverInfos.map((initialized) => {
  const bodies: Array<string | null> = [];
  const log: string[] = [];
  let sent: string | undefined;
  const observer = new AppObserver(parseAppMount(mount())!, { post: async (body) => { sent = body; }, log: (line) => log.push(line) });
  if (initialized !== undefined) observer.initialized(initialized);
  observer.listed({ tools });
  for (const call of calls) {
    sent = undefined;
    observer.returned(call.params, call.result);
    bodies.push(sent ?? null);
  }
  return { ...(initialized === undefined ? {} : { initialized }), bodies, log };
});

const block = (text: string, more: Json = {}) => ({ type: "text", text, ...more });
const report = (content: unknown[], structuredContent?: unknown): McpAppReport => ({ tool: "mcp_app", server: "board", definition: { name: "show", _meta: {} }, call: { arguments: {} },
  result: { content, ...(structuredContent === undefined ? {} : { structuredContent }), _meta: { kept: true } } });
const sized = [
  { report: report([block("small")], { a: 1 }), max: 10_000 }, { report: report([block("small")], { big: "s".repeat(2_000) }), max: 1_000 }, { report: report([block("t".repeat(600)), { type: "image", data: "d".repeat(2_000) }, block("u".repeat(300), { annotations: { a: 1 } })], { big: "s".repeat(2_000) }), max: 1_200 },
  { report: report([block("t".repeat(3_000)), { type: "image", data: "d".repeat(2_000) }, block("u".repeat(1_000), { annotations: { a: 1 } }), block("")], { big: "s".repeat(2_000) }), max: 1_500 },
  { report: report([block("\"".repeat(3_000)), block("é".repeat(800)), block("한".repeat(400))]), max: 2_000 }, { report: report([block("t".repeat(3_000))]), max: 150 }, { report: report([{ type: "image", data: "d".repeat(3_000) }]), max: 500 },
  { report: report([block("t".repeat(100))]), max: 250 }, { report: report([block("\\".repeat(2_000))]), max: 400 }, { report: report([block("\u0001".repeat(900)), block("ok")]), max: 700 }, { report: report([block(`${"\u0001".repeat(1_000)}${"a".repeat(6_000)}`)]), max: 5_300 }, { report: report([block("é".repeat(3_000))]), max: 2_000 },
  { report: report([block("t".repeat(900)), { type: "text", text: 5, data: "d".repeat(900) }, { type: "text" }]), max: 1_300 },
].map(({ report, max }) => ({ report, max, body: appReportBody(structuredClone(report), max) }));

const computed = { mounts, extensions, resources, tools, calls, observed, sized };

it("reports the shared app calls the way the file gate/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `{\n${Object.entries(pack(computed) as Json).map(([key, cases]) => ` ${JSON.stringify(key)}: ${layout(cases, key === "observed" ? 3 : 1, "  ")}`).join(",\n")}\n}\n`);
  expect(JSON.parse(JSON.stringify(computed)), "mcp-app-observer.ts changed what the gate reports of an MCP app. Port the same change to gate/rust/src/apps.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/mcp-app-observer-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(unpack(JSON.parse(readFileSync(VECTORS, "utf8"))));
  expect(observed.flatMap((run) => run.bodies).filter(Boolean).length).toBeGreaterThan(10);
});
