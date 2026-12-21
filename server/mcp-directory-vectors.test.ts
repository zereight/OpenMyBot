import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { CALL_TOOL, DESCRIBE_BYTES, DESCRIBE_TOOL, LISTED_CHARS_MAX, LISTED_TOOLS_MAX, SEARCH_TOOL, ToolDirectory, inputSignature, schemaText, searchesCatalog, terms, toolArea, type CatalogTool } from "./mcp-directory.ts";

const VECTORS = fileURLToPath(new URL("./mcp-directory.vectors.json", import.meta.url));

type Json = Record<string, unknown>;
const RUN = /(.)\1{63,}/gsu;

function pack(value: unknown): unknown {
  if (typeof value === "string") {
    const runs: unknown[] = [];
    let last = 0;
    for (const run of value.matchAll(RUN)) {
      runs.push(value.slice(last, run.index), [run[1], run[0].length / run[1].length]);
      last = run.index + run[0].length;
    }
    return runs.length ? { $runs: [...runs, value.slice(last)] } : value;
  }
  if (Array.isArray(value)) return value.map(pack);
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries(Object.entries(value).map(([key, child]) => [key, pack(child)]));
}

function unpack(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(unpack);
  if (!value || typeof value !== "object") return value;
  const record = value as Json;
  if (Array.isArray(record.$runs)) return record.$runs.map((run) => typeof run === "string" ? run : (run[0] as string).repeat(run[1] as number)).join("");
  return Object.fromEntries(Object.entries(record).map(([key, child]) => [key, unpack(child)]));
}

function layout(value: unknown, depth: number, indent = " "): string {
  if (depth === 0 || !value || typeof value !== "object") return JSON.stringify(value);
  const inner = Array.isArray(value)
    ? value.map((child) => layout(child, depth - 1, `${indent} `))
    : Object.entries(value).map(([key, child]) => `${JSON.stringify(key)}: ${layout(child, depth - 1, `${indent} `)}`);
  const [open, close] = Array.isArray(value) ? "[]" : "{}";
  return inner.length ? `${open}\n${inner.map((line) => `${indent}${line}`).join(",\n")}\n${indent.slice(1)}${close}` : `${open}${close}`;
}

const object = (properties: Json, more: Json = {}) => ({ type: "object", properties, ...more });
const tool = (name: string, description: unknown = "", inputSchema: unknown = { type: "object" }, more: Json = {}) => ({ name, description, inputSchema, ...more });

const termTexts = [
  "", "HTTPServer", "v2Api", "getHTTPResponseCode", "ABCdef", "aB", "A1B2", "snake_case-kebab.dot/slash:colon", "ｆｕｌｌｗｉｄｔｈ ＡＢＣ ｌｉｓｔｓ", "ﬁle ﬂow", "x² ①②",
  "한 글 검색", "a b c 1 x9 é", "the list of payments", "Straße ΟΔΟΣ ΌΣΟΣ", "İstanbul", "e\u0301cole École", "naïve café", "😀 emoji-tool 😀x", "ÀÉîõ ÉCOLEnormale",
  "boxes classes churches dishes buzzes passes", "ies flies cities ties", "bus this class boss lens basis analysis status", "running sing bring kings", "used red tested bed",
  "office the ate care tree ee", "listed listing lists LIST", "I want to find where payments are", "ǅungla ǆ", "tool\u200bname\u00a0x\ufeffy", "\u0301a ा", "٣٤ items",
];

const areaNames = [
  "payments_list", "_x", " _x", "getUser", "HTTPServer", "HTTPserver", "list", "A", "Ab", "ABc", "x.y", "weird name", "😀_x", "UPPER_x", "", "__", "123abc", "aB_c",
  "-lead", "ÉCOLE", "é_x", "\u00a0_x", "a-b_c", "Zürich", "ID", "IDs", "getHTTP", "9lives", "é", `${"p".repeat(50)}_x`, `${"😀".repeat(25)}_x`, "x:y", "/a/b",
];

const defs = {
  $defs: {
    money: object({ amount: { type: "number" }, currency: { enum: ["usd", "eur"] } }, { required: ["amount"] }),
    "a/b": { type: "string" },
    "t~x": { type: "boolean" },
    "sp ace": { type: "integer" },
    "u~1v": { type: "null" },
    loop: { $ref: "#/$defs/loop" },
    chain1: { $ref: "#/$defs/chain2" }, chain2: { $ref: "#/$defs/chain3" }, chain3: { $ref: "#/$defs/chain4" }, chain4: { $ref: "#/$defs/chain5" }, chain5: { type: "string" },
    node: object({ value: { type: "string" }, next: { $ref: "#/$defs/node" }, kids: { type: "array", items: { $ref: "#/$defs/node" } } }),
  },
};

const signatureSchemas: unknown[] = [
  undefined, null, [], "x", 5, {}, { type: "object" }, { properties: [] }, object({}),
  object({ a: { type: "string" }, b: { type: "integer" }, c: { type: "boolean" }, d: { type: "null" }, e: { type: "object" }, f: {} }, { required: ["c", 1, "a", "zz"] }),
  object({ "not-ident": { type: "string" }, $ok: { type: "number" }, "9x": {}, "": {}, "quote\"d": {}, "한글": { type: "string" } }),
  object({ 2: { type: "string" }, b: { type: "string" }, 1: { type: "number" }, "01": {}, 4294967295: {}, 4294967294: {} }, { required: ["b"] }),
  object({ list: { type: "array", items: { type: "string" } }, grid: { type: "array", items: { type: "array", items: { type: "array", items: { type: "string" } } } }, any: { type: "array" },
    mixed: { type: "array", items: { anyOf: [{ type: "string" }, { type: "number" }] } } }),
  object({ kind: { enum: ["a", "b", 3, null, true] }, many: { enum: [1, 2, 3, 4, 5, 6, 7] }, six: { enum: [1, 2, 3, 4, 5, 6] }, dup: { enum: ["a", "a", "b"] }, none: { enum: [] },
    wide: { enum: ["x".repeat(28), "y".repeat(28), "z".repeat(28)], type: "string" }, long: { enum: ["x".repeat(40)] }, fixed: { const: "x".repeat(40) }, zero: { const: 0 }, nil: { const: null },
    obj: { const: { a: [1, 2.5, "é"] } }, exact: { const: "x".repeat(28) }, emoji: { const: "😀".repeat(15) } }),
  object({ either: { anyOf: [{ type: "string" }, { type: "null" }] }, one: { oneOf: [{ type: "integer" }, { type: "number" }] }, single: { anyOf: [{ type: "string" }] }, empty: { anyOf: [], oneOf: [{ type: "string" }], type: "boolean" },
    types: { type: ["string", "null", "integer", "number"] }, nested: { type: [["string"], "array"], items: { type: "number" } }, odd: { type: 5, properties: {} }, wrapped: { allOf: [{ type: "string" }] },
    two: { allOf: [{ type: "string" }, { type: "number" }] }, wideChoice: { anyOf: Array.from({ length: 30 }, (_, index) => ({ const: `choice-${index}` })) } }),
  { ...defs, ...object({ price: { $ref: "#/$defs/money" }, slash: { $ref: "#/$defs/a~1b" }, tilde: { $ref: "#/$defs/t~0x" }, both: { $ref: "#/$defs/u~01v" }, spaced: { $ref: "#/$defs/sp%20ace" }, bad: { $ref: "#/$defs/%zz" },
    cut: { $ref: "#/$defs/%E0%A4" }, url: { $ref: "https://example.test/schema" }, missing: { $ref: "#/$defs/none" }, loop: { $ref: "#/$defs/loop" }, far: { $ref: "#/$defs/chain1" },
    near: { $ref: "#/$defs/chain2" }, whole: { $ref: "#" }, indexed: { $ref: "#/anyOf/1" }, length: { $ref: "#/anyOf/length" }, padded: { $ref: "#/anyOf/01" } }), anyOf: [{ type: "string" }, { type: "boolean" }] },
  object({ over: { const: "x".repeat(29) }, fits: { enum: ["a".repeat(23), "b".repeat(23), "c".repeat(22)], type: "string" }, spills: { enum: ["a".repeat(23), "b".repeat(23), "c".repeat(23)], type: "string" } }),
  { ...defs, $ref: "#/$defs/money" },
  { ...defs, anyOf: [{ $ref: "#/$defs/money" }, { type: "null" }] },
  { ...defs, oneOf: [{ type: "null" }, { allOf: [{ $ref: "#/$defs/money" }] }] },
  { ...defs, anyOf: [{ $ref: "#/$defs/money" }, { type: "string" }] },
  { ...defs, $ref: "#/$defs/loop" },
  { allOf: [object({ a: {} })], properties: "x" },
  object(Object.fromEntries(Array.from({ length: 40 }, (_, index) => [`field_${index}`, { type: "string" }])), { required: ["field_39"] }),
  object({ ["k".repeat(400)]: { type: "string" } }),
  object({ ["k".repeat(400)]: { type: "string" }, b: {} }),
  object({ ["😀".repeat(160)]: { type: "string" }, b: {} }),
  object({ a: { type: "string" }, ["k".repeat(290)]: {} }),
  object({ a: { type: "string" }, ["k".repeat(268)]: {} }),
  object({ a: { type: "string" }, ["k".repeat(269)]: {}, c: {} }),
];

const schemaTexts: unknown[] = [
  undefined, "x", {}, { description: "top", enum: ["a", 1, 1.5, -0, true, null, { x: 1 }], const: 7 },
  object({ amount: { description: "How much", type: "number" }, when: { description: 12 } }, { additionalProperties: { description: "extra" }, items: { description: "item" } }),
  { ...defs, ...object({ price: { $ref: "#/$defs/money", description: "after ref" }, again: { $ref: "#/$defs/money" }, loop: { $ref: "#/$defs/loop" }, tree: { $ref: "#/$defs/node" } }) },
  { anyOf: [{ description: "any" }], oneOf: [{ description: "one" }], allOf: [{ description: "all" }], prefixItems: [{ description: "prefix" }], not: { description: "skipped" } },
  Array.from({ length: 11 }, (_, index) => index).reduceRight<unknown>((inner, index) => ({ description: `level ${index}`, items: inner }), { description: "floor" }),
  { description: "long ".repeat(900), enum: ["never reached"] },
  { description: "x".repeat(3_998), enum: ["ab", "cd"] },
  { description: "😀".repeat(1_999), enum: ["😀b", "cd"] },
];

const payments: unknown[] = [
  tool("payments_list", "List payments, newest first.", object({ limit: { type: "integer", description: "Page size" }, status: { enum: ["paid", "open"] } }), { annotations: { readOnlyHint: true } }),
  tool("payments_retrieve", "Get one payment by its id.", object({ id: { type: "string" } }, { required: ["id"] }), { annotations: { readOnlyHint: true, destructiveHint: true } }),
  tool("payments_refund", "Refund a payment in full or in part.", object({ id: { type: "string" }, amount: { type: "number" } }, { required: ["id"] }), { annotations: { destructiveHint: true } }),
  tool("refunds_list", "Shows every refund.", object({ payment: { type: "string", description: "The payment refunded" } })),
  tool("members_list", null, undefined, { title: "List   the members\nof a company" }),
  tool("members_ban", "Ban a member.", object({ member: { type: "string" } }), { title: null, annotations: null }),
  tool("getCompanyReport", "Download the company's   report as CSV.\n", object({ year: { type: "integer" } }), { annotations: { readOnlyHint: "yes" } }),
  tool("HTTPFetch", "Fetch\u0085a\uFEFFURL\u2028now.\u0085", object({ url: { type: "string" } })),
  tool("pay_\uFFE5"), tool("pay_😀"), tool("\uFFE5_a"), tool("😀_a"),
  tool("list", "All of it."),
  tool("cut_after_space", `${"w".repeat(198)} tail that is cut away`),
  tool("Payments_List", "A second spelling.", object({})),
  tool("결제_조회", "결제 내역을 조회합니다.", object({ 기간: { type: "string" } })),
  { name: "bare" },
  tool("members_list", "A later tool with a taken name is dropped."),
  tool("numbered", "Keys that look like numbers.", object({ b: { type: "string" }, 10: { type: "string" }, 9: { type: "number" } }, { 1: "one" })),
];

const ask = (name: string, args?: unknown) => ({ tool: name, ...(args === undefined ? {} : { arguments: args }) });

const paymentAsks = [
  ...["list payments", "payments_list", " Payments_List ", "show refunds", "which members", "refund a payment", "what payments are newest", "ban", "company report csv", "fetch http url",
    "결제 조회", "all", "list", "zzzz nothing", "the of and", "members members list", "retrieve payment id", "numbered keys", "pay", "cut after space"].map((query) => ask(SEARCH_TOOL, { query })),
  ...[1, 2.9, 0, -3, 100, 0.5, "3", null, true, 1e300].map((limit) => ask(SEARCH_TOOL, { query: "payments members list", limit })),
  ask(SEARCH_TOOL), ask(SEARCH_TOOL, {}), ask(SEARCH_TOOL, { query: " \n\ufeff " }), ask(SEARCH_TOOL, { query: 5 }), ask(SEARCH_TOOL, ["payments"]), ask(SEARCH_TOOL, "payments"),
  ask(SEARCH_TOOL, { query: "a".repeat(1_000) }), ask(SEARCH_TOOL, { query: "a".repeat(1_001) }), ask(SEARCH_TOOL, { query: "😀".repeat(501) }),
  ...["payments_list", "members_list", "members_ban", "bare", "numbered", "결제_조회"].map((name) => ask(DESCRIBE_TOOL, { name })),
  ask(DESCRIBE_TOOL), ask(DESCRIBE_TOOL, {}), ask(DESCRIBE_TOOL, { name: 5 }), ask(DESCRIBE_TOOL, ["payments_list"]), ask(DESCRIBE_TOOL, { name: "nope" }),
  ask(DESCRIBE_TOOL, { name: `  spaced \n "quoted"  ${"n".repeat(120)}` }), ask(DESCRIBE_TOOL, { name: "😀".repeat(60) }), ask(DESCRIBE_TOOL, { name: "" }),
  ask(CALL_TOOL, { name: "payments_list", arguments: { limit: 3, 2: "b", 1: "a" } }), ask(CALL_TOOL, { name: "payments_list" }), ask(CALL_TOOL, { name: "payments_list", arguments: null }),
  ask(CALL_TOOL, { name: "payments_list", arguments: [] }), ask(CALL_TOOL, { name: "payments_list", arguments: "x" }), ask(CALL_TOOL, { name: "nope", arguments: {} }),
  ask(CALL_TOOL, { arguments: {} }), ask(CALL_TOOL), ask(CALL_TOOL, []), ask(CALL_TOOL, { name: ["payments_list"] }), ask(CALL_TOOL, { name: SEARCH_TOOL }),
];

const small = (count: number) => Array.from({ length: count }, (_, index) => tool(`${["alpha", "beta", "gamma", "delta"][index % 4]}_${index}`));
const fill = (size: number) => {
  const base = JSON.stringify(tool("a", "")).length + 1 + JSON.stringify(tool("b", "")).length + 1;
  return [tool("a", "x".repeat(Math.floor((size - base) / 2))), tool("b", "x".repeat(Math.ceil((size - base) / 2)))];
};
const areaTools = (count: number, longer: number) => Array.from({ length: count }, (_, index) => ({ name: `area${String(index).padStart(3, "0")}${"x".repeat(index < longer ? 11 : 10)}_${index % 7 ? "one" : "two"}` }));
const areas = [...areaTools(100, 1), { name: "area000xxxxxxxxxxx_more" }, { name: "Solo" }];
const ranked = [
  tool("invoice_a"), tool("b_invoice_long_name_with_many_words"), tool("c1", "invoice"), tool("d1", "invoice invoice invoice plus several other words here"),
  tool("e1", "send it", object({ invoice: { type: "string" } })), tool("f1", "", object({ invoice: { description: "invoice invoice" }, other: { description: "many more words about nothing at all" } })),
  tool("invoice_invoice", "invoice"), tool("h1", `${"filler words go on and on ".repeat(6)}invoice`), tool("i1", "invoice", object({ invoice: {} })), tool("invoices_j", "an invoice"),
  tool("k1", "invoice tax"), tool("tax_k2", "send", object({ invoice: {}, tax: {} })), tool("m1", "tax tax send"),
  tool("p0", `${"-".repeat(37)} lists gadgets`), tool("p1", `lists gadgets ${"-".repeat(37)}`),
];
const words = (name: string, description: string, ...fields: string[]) => tool(name, description, object(Object.fromEntries(fields.map((field) => [field, {}]))));
const close = [
  words("customer_t0", "void void", "invoice", "order"), words("void_t1", "void send export invoice export tax", "void", "order"), words("draft_t2", "void order send send order", "draft"),
  words("void_t3", "invoice draft", "draft"), words("void_t4", "export", "order", "send"), words("invoice_t5", "order tax", "invoice", "void"), words("export_t6", "invoice customer void tax", "send", "tax"),
];
const nine = Array.from({ length: 9 }, (_, index) => index).reduceRight<unknown>((inner, index) => object({ [`level${index}`]: inner }), { type: "string" });

const describedWhole = (name: string, letter: string, bytes: number) => {
  const empty = Buffer.byteLength(JSON.stringify({ name, description: "", inputSchema: { type: "object" } }));
  return tool(name, letter.repeat(bytes - empty));
};
const deep = { ...defs, ...object({
  top: { type: "string", description: "kept until the last step", default: "d" },
  nest: object({ inner: { type: "string", description: "nested words", title: "Nested", examples: ["e"], $comment: "c" }, list: { type: "array", items: object({ leaf: { description: "leaf words", example: 1 } }) } },
    { description: "one level down", patternProperties: { "^x": { description: "pattern words" } } }),
  title: { type: "string", description: "a field named title" },
  price: { $ref: "#/$defs/money" },
  tree: { $ref: "#/$defs/node" },
  maybe: { anyOf: [{ $ref: "#/$defs/node" }, { type: "null" }] },
  rows: { type: "array", items: { $ref: "#/$defs/money" } },
  ["wide".repeat(60)]: object({ ["path".repeat(20)]: { anyOf: Array.from({ length: 30 }, (_, index) => ({ const: `choice-${index}` })) } }),
}, { required: ["top", "price", 3], description: "the schema's own words", examples: [{ top: "x" }], not: { description: "not words", default: 1 }, if: [{ description: "listed words" }] }) };
const bulk = (keyword: string, at: "top" | "nested" | "root", size: number) => ({
  ...deep,
  ...(at === "root" ? { [keyword]: "w".repeat(size) } : {}),
  properties: { ...deep.properties,
    ...(at === "top" ? { big: { type: "string", [keyword]: "w".repeat(size) } } : {}),
    ...(at === "nested" ? { holder: object({ big: { type: "string", [keyword]: "w".repeat(size) } }) } : {}) },
});
const wideType = { anyOf: Array.from({ length: 30 }, (_, index) => ({ const: `choice-${index}` })) };
const outlineOnly = { ...deep, properties: { ...deep.properties, big: { enum: ["w".repeat(DESCRIBE_BYTES)] } } };
const manyFields = { $defs: { wide: wideType }, ...object({
  big: { enum: ["w".repeat(DESCRIBE_BYTES)] },
  ["h".repeat(190)]: object(Object.fromEntries(Array.from({ length: 220 }, (_, index) => [`k${index}`, index === 5 ? { $ref: "#/$defs/wide" } : { type: "string" }])), { required: ["k3"] }),
}) };

const describedTools = [
  describedWhole("whole", "x", DESCRIBE_BYTES), describedWhole("over", "x", DESCRIBE_BYTES + 1), describedWhole("wide", "é", 30_000),
  tool("examples", "d ".repeat(3), bulk("examples", "nested", DESCRIBE_BYTES), { title: "Kept title", annotations: { readOnlyHint: true } }),
  tool("nested_words", "words two levels down", bulk("description", "nested", DESCRIBE_BYTES)),
  tool("top_words", "words one level down", bulk("description", "top", DESCRIBE_BYTES)),
  tool("root_words", "the schema's own description", bulk("description", "root", DESCRIBE_BYTES)),
  tool("outline", "  too \n large  ", outlineOnly), tool("many_fields", null, manyFields), tool("no_fields", "nothing to outline", { enum: ["w".repeat(DESCRIBE_BYTES)] }),
  tool("nine_levels", "", object({ big: { enum: ["w".repeat(DESCRIBE_BYTES)] }, down: nine })),
];

const catalogs: Array<{ tools: unknown[]; asked: Array<{ tool: string; arguments?: unknown }>; listed?: true }> = [
  { tools: payments, asked: paymentAsks, listed: true },
  { tools: small(LISTED_TOOLS_MAX), asked: [ask(SEARCH_TOOL, { query: "alpha" })] },
  { tools: small(LISTED_TOOLS_MAX + 1), asked: [ask(SEARCH_TOOL, { query: "beta", limit: 20 }), ask(SEARCH_TOOL, { query: "beta", limit: 21 }), ask(SEARCH_TOOL, { query: "nothing here" })] },
  { tools: fill(LISTED_CHARS_MAX), asked: [] },
  { tools: fill(LISTED_CHARS_MAX + 1), asked: [] },
  { tools: [tool("read"), tool(CALL_TOOL, "A tool the server itself calls call_tool.")], asked: [ask(CALL_TOOL, { name: CALL_TOOL, arguments: { name: "read" } }), ask(SEARCH_TOOL, { query: "call" })] },
  { tools: [], asked: [ask(SEARCH_TOOL, { query: "anything" }), ask(DESCRIBE_TOOL, { name: "x" })], listed: true },
  { tools: areas, asked: [ask(SEARCH_TOOL, { query: "nothing here" }), ask(SEARCH_TOOL, { query: "two" }), ask(SEARCH_TOOL, { query: "solo" })], listed: true },
  { tools: areaTools(40, 4), asked: [ask(SEARCH_TOOL, { query: "nothing here" })] },
  { tools: ranked, asked: ["invoice", "invoice tax", "invoice send", "tax", "show gadgets", "send invoices"].map((query) => ask(SEARCH_TOOL, { query, limit: 20 })) },
  { tools: close, asked: [ask(SEARCH_TOOL, { query: "send invoice" })] },
  { tools: describedTools, asked: describedTools.map((described) => ask(DESCRIBE_TOOL, { name: described.name })) },
];

const answered = (directory: ToolDirectory, asked: { tool: string; arguments?: unknown }) =>
  asked.tool === SEARCH_TOOL ? directory.search(asked.arguments) : asked.tool === DESCRIBE_TOOL ? directory.describe(asked.arguments) : directory.call(asked.arguments);

async function compute() {
  return JSON.parse(JSON.stringify({
    terms: termTexts.map((text) => ({ text, terms: terms(text) })),
    areas: areaNames.map((name) => ({ name, area: toolArea(name) })),
    signatures: signatureSchemas.map((schema) => ({ schema, signature: inputSignature(schema) })),
    schemaTexts: schemaTexts.map((schema) => ({ schema, text: schemaText(schema) })),
    catalogs: await Promise.all(catalogs.map(async ({ tools, asked, listed }) => {
      const directory = new ToolDirectory(JSON.parse(JSON.stringify(tools)) as CatalogTool[]);
      return {
        tools,
        searches: searchesCatalog(tools as CatalogTool[]),
        kept: directory.tools.map((kept) => kept.name),
        ...(listed ? { listed: directory.listed({ server: "srv" }) } : {}),
        asked: await Promise.all(asked.map(async (one) => ({ ...one, answer: await answered(directory, one) }))),
      };
    })),
  })) as Record<string, unknown[]>;
}

it("searches the shared catalogs the way the file gate/rust reads says", async () => {
  const computed = await compute();
  if (process.env.OMB_WRITE_VECTORS === "1") {
    const packed = pack(computed) as Record<string, unknown[]>;
    writeFileSync(VECTORS, `{\n${Object.entries(packed).map(([key, cases]) => ` ${JSON.stringify(key)}: ${layout(cases, key === "catalogs" ? 3 : 1, "  ")}`).join(",\n")}\n}\n`);
  }
  expect(computed, "mcp-directory.ts changed what a catalog search answers. Port the same change to gate/rust/src/directory.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/mcp-directory-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(unpack(JSON.parse(readFileSync(VECTORS, "utf8"))));
});
