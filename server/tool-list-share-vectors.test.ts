import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { layout, pack, unpack } from "./testing/packed-vectors.ts";
import { cutText, definitionListBytes, fitToolListToShare, type ListedTool } from "./tool-list-budget.ts";
import { TOOL_LIST_SHARE_ENV, toolsForSessionShare } from "./tool-list-share.ts";

const VECTORS = fileURLToPath(new URL("./tool-list-share.vectors.json", import.meta.url));

type Json = Record<string, unknown>;
const object = (properties: Json, more: Json = {}) => ({ type: "object", properties, ...more });
const tool = (name: string, description: unknown, inputSchema?: unknown, more: Json = {}) => ({ name, ...(description === undefined ? {} : { description }), ...(inputSchema === undefined ? {} : { inputSchema }), ...more });
const words = (count: number, word = "word") => Array.from({ length: count }, (_, index) => `${word}${index}`).join(" ");
const keyed = (key: string, value: unknown) => ({ [key]: value });
const safe = Number.MAX_SAFE_INTEGER;

const defs = { $defs: { list: { type: "array", items: { type: "integer" } }, rows: { $ref: "#/$defs/list" }, loop: { $ref: "#/$defs/loop" } } };
const union = (...branches: unknown[]) => ({ anyOf: branches });
const variant = (kind: unknown, properties: Json, required?: unknown[]) => ({ type: "object", properties: { kind, ...properties }, ...(required ? { required } : {}) });

const compacted: unknown[] = [
  tool("defaults", "Defaults a model is not shown.", object({
    open: { type: "object", additionalProperties: true, properties: { inner: { additionalProperties: true, maximum: safe, minimum: -safe } } }, closed: { type: "object", additionalProperties: false },
    bounded: { type: "integer", maximum: 10, minimum: -safe }, capped: { type: "integer", maximum: safe, minimum: 0 }, swapped: { maximum: -safe, minimum: safe },
    numbers: { type: "integer", enum: [1, 2] }, mixed: { enum: ["a", 1, null] }, strings: { enum: ["a", "b"] }, odd: { enum: "a" }, fixed: { const: { additionalProperties: true }, default: { maximum: safe }, examples: [{ additionalProperties: true }] },
    required: { type: "array", required: ["additionalProperties", { additionalProperties: true }] },
  }, { additionalProperties: true, required: ["open", 5] })),
  tool("choices", "Choices flattened.", object({
    nested: union({ type: "string" }, union({ type: "integer" }, union({ type: "boolean" }))), optionalNull: union({ type: "string" }, { type: "null" }), requiredNull: union({ type: "string" }, { type: "null" }),
    describedNull: union({ type: "integer" }, { type: "null", description: "kept" }), jsonText: union({ type: "object", properties: { a: {} } }, { type: "string", contentMediaType: "application/json" }),
    onlyJsonText: union({ type: "string", contentMediaType: "application/json" }, { type: "string", contentMediaType: "application/json", title: "Again" }), single: { anyOf: [{ type: "string", description: "branch words" }], description: "own words", title: "Own" },
    emptied: union({ type: "null" }), notAList: { anyOf: { type: "string" } }, scalarBranch: union(true), scalars: union(true, 5), inList: { type: "array", items: union({ type: "string" }, { type: "null" }) },
    bareInside: union({ anyOf: [{ type: "string" }], title: "not bare" }, { anyOf: "x" }, { anyOf: [{ type: "number" }, { type: "null" }] }),
  }, { required: ["requiredNull", "inList"] })),
  tool("tagged", "Objects told apart by one property.", object({
    action: union(variant({ const: "create" }, { name: { type: "string" }, when: { type: "string" } }, ["kind", "name", 1]), variant({ enum: ["remove"] }, { name: { type: "string" }, when: { type: "integer" }, force: { type: "boolean" } }, ["kind", "name", 1, "force"]),
      variant({ const: "rename" }, { name: { type: "string" }, when: { type: "string" }, to: { type: "string" } }, ["name", "kind"])),
    third: union(variant({ const: "a" }, { v: { type: "string" } }), variant({ const: "b" }, { v: { type: "number" } }), variant({ const: "c" }, { v: { anyOf: [{ type: "boolean" }, { type: "null" }] } }), variant({ const: "d" }, { v: { type: "number" } })),
    sameTag: union(variant({ const: "a" }, {}), variant({ const: "a" }, {})), numberTag: union(variant({ const: 1 }, {}), variant({ const: 2 }, {})), twoValues: union(variant({ enum: ["a", "b"] }, {}), variant({ const: "c" }, {})),
    secondKey: union({ type: "object", properties: { shared: { const: "x" }, mode: { const: "one" } } }, { type: "object", properties: { shared: { const: "x" }, mode: { const: "two" } } }),
    notObjects: union(variant({ const: "a" }, {}), { type: "string" }), untyped: union({ properties: { kind: { const: "a" } } }, { properties: { kind: { const: "b" } } }), one: union(variant({ const: "a" }, { v: {} })),
    optional: union(variant({ const: "a" }, {}), variant({ const: "b" }, {}), { type: "null" }), counted: union(variant({ const: "a" }, {}, [1, "kind", null, true, [1], "x"]), variant({ const: "b" }, {}, [true, 1, null, [1], "y"])), bothForms: union(variant({ const: "a", enum: ["z"] }, {}), variant({ enum: ["a"] }, {})),
  }, { required: ["action"] })),
  tool("arrays", "Arrays name their items.", { ...defs, ...object({
    bare: { type: "array" }, maybe: { type: ["array", "null"] }, tuple: { type: "array", prefixItems: [{ type: "array" }] }, list: { type: "array", items: [{ type: "array" }, 5] }, viaRef: { type: "array", $ref: "#/$defs/rows" }, looped: { type: "array", $ref: "#/$defs/loop" },
    inSlots: { not: { type: "array" }, if: { type: "array" }, ...keyed("then", { type: "array" }), else: { type: "array" }, contains: { type: "array" }, propertyNames: { type: "array" }, additionalItems: { type: "array" }, unevaluatedItems: { type: "array" },
      unevaluatedProperties: { type: "array" }, additionalProperties: { type: "array" }, items: { type: "array" } },
    inMaps: { patternProperties: { x: { type: "array" } }, dependentSchemas: { x: { type: "array" } }, definitions: { x: { type: "array" } }, dependencies: { x: { type: "array" } }, oneOf: [{ type: "array" }], allOf: [{ type: "array" }] },
    value: { const: { type: "array" }, default: { type: "array" } },
  }) }),
  tool("plain", undefined), tool("null_schema", null, null), tool("text_schema", 5, "x"), "junk",
];

const prose = (start: string, sentences: number) => `${start} ${Array.from({ length: sentences }, (_, index) => `Sentence ${index} ${words(6)}${[".", "!", "?", ".\n", ". ", ".\u3000"][index % 6]}`).join(" ")}`;
const field = (index: number) => ({ type: "string", description: `Field ${index}. ${words(8 + index * 3)} v1.2 e.g. x`, title: `Field ${index}`, examples: [words(6)], $comment: words(4) });
const catalog = [
  tool("payments_list", prose("List payments.", 6), object({ limit: { type: "integer", description: "Page size. Up to 100 at once", maximum: 100 }, status: { enum: ["paid", "open"], description: words(12) }, after: field(1) }, { required: ["limit"] })),
  tool("payments_refund", prose("Refund a payment in full or in part!", 3), object({ id: field(2), amount: { type: "number", description: `${"é".repeat(60)} ${words(5)}` },
    reason: object({ code: { enum: ["dup", "fraud"] }, note: field(3), tags: { type: "array" } }, { description: "Why. Kept short", additionalProperties: { type: "string" } }) }, { required: ["id"], description: "Root words. More root words", deprecated: false })),
  tool("members_search", `No sentence end here ${words(40)}`, object({ query: field(4), filters: { type: "array", items: object({ field: { type: "string" }, value: {} }), description: words(20) }, sort: { anyOf: [{ type: "string" }, { type: "array" }], description: words(9) },
    page: { type: ["array", "null"], description: "A cursor" }, untyped: { properties: { a: field(5) }, description: words(7) }, scalar: 5 })),
  tool("coordinate_bots", prose("Hand work on!\nThen wait?\tOr not. Go", 8), object({ bot_ids: { type: "array", items: { type: "string" }, description: words(30) }, message: field(6), files: { type: "array", items: object({ path: { type: "string" } }) },
    options: object({ thread: field(7), rework: { type: "boolean" } }), mode: { allOf: [{ enum: ["a", "b"] }] } }, { required: ["bot_ids", "message"] })),
  tool("request_credential", `Ask for a key ${words(22)} and no stop until here. Then more`, object({ label: field(8), map: { type: "object", additionalProperties: { type: "string" } },
    listOfMaps: { type: "array", items: { additionalProperties: { type: "string" } } }, rows: { type: "array", items: { properties: { id: {} } }, enum: [[1]] }, all: { type: "string", allOf: [{ minLength: 1 }] } })),
  tool("shapes", null, object({ map: { type: "object", additionalProperties: { type: "string" } }, listOfMaps: { type: "array", items: { additionalProperties: { type: "string" } } }, rows: { type: "array", items: { properties: { id: {} } } },
    all: { type: "string", allOf: [{ minLength: 1 }] }, one: { type: "string", oneOf: [{ minLength: 1 }] }, nullableList: { type: ["array", "null"], properties: { a: {} }, minItems: 1 }, pick: { type: "object", enum: ["a"], properties: { a: {} }, minProperties: 1 },
    plainList: { type: "array", items: { type: "string", minLength: 1 }, minItems: 2 }, flag: { type: "boolean", default: true }, untypedMap: { additionalProperties: { type: "string" } }, nullableRows: { type: "array", items: { type: ["object", "null"], properties: { id: {} } } } })),
  tool("spaced", "abcd ".repeat(20), object({ a: { type: "string", description: "abcd ".repeat(20) } })),
  tool("members_ban", `${words(3)}.No space after the stop ${words(30)}`, object({ member: field(9) }), { annotations: { destructiveHint: true }, title: "Ban" }),
  tool("", "A tool with no name. It is left out first when large.", object(Object.fromEntries(Array.from({ length: 12 }, (_, index) => [`field_${index}`, field(index)])))),
  tool("payments_list", "The same name again.", object({ id: { type: "string" } })),
  tool("number_words", 5, object({ a: { type: "string", description: 7 } })), tool("blank_words", "   ", { type: "object" }), tool("no_schema", "Nothing to send."),
];
const whole = fitToolListToShare(JSON.parse(JSON.stringify(catalog)), 1_000_000_000).from;
const shares = [whole, whole - 1, ...[0.75, 0.7, 0.6, 0.5, 0.45, 0.4, 0.35, 0.3, 0.27, 0.25, 0.23, 0.22, 0.21, 0.2, 0.15, 0.1, 0.05].map((part) => Math.floor(whole * part)), 0];
const protectedOnly = catalog.filter((listed) => ["coordinate_bots", "request_credential"].includes(listed.name));

const fittedInto = (tools: readonly unknown[], share: number) => {
  const log: string[] = [];
  return { share, fitted: toolsForSessionShare(structuredClone(tools), { [TOOL_LIST_SHARE_ENV]: String(share) }, (line) => log.push(line)), log };
};
const bytesLeft = (tools: readonly unknown[], share: number) => definitionListBytes(fittedInto(tools, share).fitted as ListedTool[]);
const lists = [{ tools: compacted.slice(0, -1), shares: [1_000_000] }, { tools: compacted, shares: [1_000_000] }, { tools: catalog, shares: [...shares, bytesLeft(catalog, Math.floor(whole * 0.1)), bytesLeft(catalog, Math.floor(whole * 0.15))] },
  { tools: protectedOnly, shares: [300, bytesLeft(protectedOnly, 300)] }, { tools: [], shares: [0] }].map(({ tools, shares }) => {
  const given = JSON.parse(JSON.stringify(tools)) as unknown[];
  return { tools: given, shares: shares.map((share) => fittedInto(given, share)) };
});

const cutTexts = ["", "a", "ab", "abc", " abc", "  ", ". leading stop", "One. Two! Three? Four", "One.\nTwo.\u3000Three.\uFEFFFour", "v1.2 is e.g. here", "no stop at all in these words", "word", "end. ", "a.b c.d",
  "stop.\u0085next", "한글 문장. 다음 문장! 끝", "é".repeat(12), "tail   spaces   here", "x. y. z."];
const cuts = cutTexts.flatMap((text) => [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12, 16, 20].map((max) => ({ text, max, cut: cutText(text, max) ?? null })));

it("fits the shared tool lists into their shares the way the file gate/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `{\n "cuts": ${layout(cuts, 1, "  ")},\n "lists": ${layout(pack(lists), 4, "  ")}\n}\n`);
  expect({ cuts, lists }, "tool-list-share.ts, tool-list-budget.ts or advertised-schema.ts changed how a relayed list is fitted into its share. Port the same change to gate/rust/src/list_share.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/tool-list-share-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(unpack(JSON.parse(readFileSync(VECTORS, "utf8"))));
  expect(lists.flatMap((list) => list.shares).filter((fit) => fit.log.length).length).toBeGreaterThan(3);
});
