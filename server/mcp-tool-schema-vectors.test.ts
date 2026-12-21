import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { fitToolList } from "./mcp-tool-schema.ts";
import { layout, pack, unpack } from "./testing/packed-vectors.ts";
import { createPageSchema } from "./testing/oversized-tool-schema.ts";
import { toolSchemaProfile } from "./tool-schema-profile.ts";

const VECTORS = fileURLToPath(new URL("./mcp-tool-schema.vectors.json", import.meta.url));

type Json = Record<string, unknown>;
const object = (properties: Json, more: Json = {}) => ({ type: "object", properties, ...more });
const tool = (name: unknown, inputSchema?: unknown, more: Json = {}) => ({ name, ...more, ...(inputSchema === undefined ? {} : { inputSchema }) });
const keyed = (key: string, value: unknown) => ({ [key]: value });
const words = (count: number, word = "word") => Array.from({ length: count }, (_, index) => `${word}${index}`).join(" ");
const fields = (count: number, field: (index: number) => unknown) => Object.fromEntries(Array.from({ length: count }, (_, index) => [`field_${index}`, field(index)]));
const nested = (depth: number, leaf: unknown): unknown => depth === 0 ? leaf : object({ down: nested(depth - 1, leaf) }, { description: `level ${depth} ${words(12)}` });

const defs = { $defs: {
  money: object({ amount: { type: "number", description: words(30) }, currency: { enum: ["usd", "eur"], title: "Currency" } }, { required: ["amount"], description: "An amount of money." }),
  node: object({ label: { type: "string" }, children: { type: "array", items: { $ref: "#/$defs/node" } } }),
  loop: { $ref: "#/$defs/loop" },
  list: { type: "array", items: { type: "integer" } },
  rows: { $ref: "#/$defs/list" },
  "a/b": { type: "boolean" },
  "t~x": { const: null },
  unused: { type: "string", description: words(40) },
}, definitions: { old: { type: "string" } } };

const alternating = (depth: number, leaf: unknown): unknown => {
  if (depth === 0) return leaf;
  const inner = alternating(depth - 1, leaf);
  return { type: "array", items: [inner, { not: inner }, { anyOf: [{ title: "any" }, inner] }, { allOf: [{ if: keyed("then", inner) }] }][depth % 4] };
};
const slots = { ...defs, ...object({
  dependent: { dependencies: { a: { title: "Dependency", description: words(40), properties: { deep: { description: words(40), examples: [1] } } } }, dependentSchemas: { b: { title: "Dependent", description: words(40) } } },
  content: { type: "string", contentSchema: { title: "Content", description: words(40), properties: { deep: { type: "array", description: words(40) } } } },
  tuple: { type: "array", items: [{ title: "First", description: words(40), type: "array" }, { $comment: "second", properties: { deep: { description: words(40) } } }], additionalItems: { title: "More", description: words(40) } },
  prefixed: { prefixItems: [{ title: "First", type: "string" }, { type: "array", prefixItems: [{ type: "number" }] }], contains: { readOnly: true, description: words(40) } },
  named: { propertyNames: { title: "Names", pattern: "^x" }, unevaluatedProperties: { writeOnly: true, type: "array" }, unevaluatedItems: { deprecated: true }, patternProperties: { "^y": { $id: "urn:y", description: words(40) } } },
  choice: { anyOf: [{ title: "A", description: words(40), properties: { a: { description: words(40), title: "Inner" } } }, { not: { title: "Never", description: words(40) } }], if: { title: "If" }, ...keyed("then", { description: words(40), items: { title: "Then item" } }), else: { example: 1 } },
  padded: { type: "array", $ref: "#/properties/prefixed/prefixItems/01" }, indexed: { type: "array", $ref: "#/properties/prefixed/prefixItems/1" }, past: { type: "array", $ref: "#/properties/prefixed/prefixItems/9" }, named_index: { type: "array", $ref: "#/properties/prefixed/prefixItems/length" },
  scalar: { $ref: "#/properties/fixed/const", description: "replaced whole" }, listRef: { $ref: "#/properties/fixed/enum" }, fixed: { const: "value", enum: ["value", 2] },
}) };
const onlyOldRefs = { definitions: { old: { type: "string", description: words(300) }, older: { $ref: "#/definitions/old" }, loop: { $ref: "#/definitions/loop" } }, $defs: { cur: { $ref: "#/$defs/next" }, next: { type: "number", description: words(300) } }, ...object({ a: { type: "string", description: `${"w".repeat(13_000)} end` } }) };

const chain = (name: string, length: number) => Object.fromEntries(Array.from({ length }, (_, index) => [`${name}${index}`, index === length - 1 ? { type: "boolean" } : { $ref: `#/$defs/${name}${index + 1}` }]));
const fan = (to: unknown) => ({ anyOf: Array.from({ length: 17 }, () => to) });
const shapeDefs = { ...chain("near", 16), ...chain("far", 17), fan0: fan({ $ref: "#/$defs/fan1" }), fan1: fan({ $ref: "#/$defs/fan2" }), fan2: fan({ type: "number" }), few0: fan({ type: "number" }), some0: fan({ $ref: "#/$defs/some1" }), some1: fan({ type: "number" }) };
const exploding = { a: object(fields(12, () => ({ $ref: "#/$defs/b" }))), b: object(fields(12, () => ({ $ref: "#/$defs/c" }))), c: object(fields(12, () => ({ $ref: "#/$defs/d" }))), d: object(fields(12, () => ({ $ref: "#/$defs/e" }))), e: object(fields(12, () => ({ type: "string" }))) };
const shapes = {
  blank: { type: "string", description: "\uFEFF\u00A0\u2028" }, nel: { type: "string", description: "a\u0085b \u3000 c" }, accents: { description: `${"é".repeat(100)} tail` }, long: { type: "string", description: `${"é ".repeat(70)}tail` },
  huge: { enum: [1e21, "a"] }, near: { $ref: "#/$defs/near0" }, far: { $ref: "#/$defs/far0" }, fanned: { type: "array", items: { $ref: "#/$defs/fan0" } }, few: { type: "array", items: { $ref: "#/$defs/few0" } }, some: { type: "array", items: { $ref: "#/$defs/some0" } },
  emptyEnum: { enum: [], const: 5 }, emptyEnumObject: { enum: [], properties: {} }, fixed: { const: "x" }, fixedList: { const: [1] }, closed: { additionalProperties: false }, needs: { required: ["a"] }, tuple: { prefixItems: [] },
  two: { type: "array", items: { type: ["string", "number"] } }, twice: { type: "array", items: { type: ["string", "string"] } }, both: { type: ["integer", "number"], enum: [1, 2.5] }, numberInts: { type: "number", enum: [1, 2] }, wrongKind: { type: "string", enum: ["a", 1] },
  arrayEnum: { type: "array", enum: [[1]] }, sixtyFour: { type: "string", enum: Array.from({ length: 64 }, (_, index) => `${index}`) }, sixtyFive: { type: "string", enum: Array.from({ length: 65 }, (_, index) => `${index}`) },
  nullable: { anyOf: [{ type: "string" }, { type: "null" }], oneOf: [{ const: 1 }], allOf: ["junk", { type: "string" }] }, odd: { type: ["string", 5, "weird", "null"] }, not_a_schema: 5,
};
const kilobytes = { under: { type: "string", enum: ["e".repeat(1_020)] }, over: { type: "string", enum: ["e".repeat(1_021)] }, escaped: { type: "string", enum: [`<${"e".repeat(1_014)}`] }, escapedOver: { type: "string", enum: [`<${"e".repeat(1_015)}`] } };

const cyclicNested = (size: number) => ({ $defs: { node: defs.$defs.node }, ...object({ top: object({ tree: { $ref: "#/$defs/node" }, deep: object({ big: { type: "string", pattern: "p".repeat(size) } }) }) }) });

const roots: unknown[] = [
  undefined, null, "text", [], { type: "string" }, { type: ["string", "null"] }, {}, { type: ["null", "object"], properties: { a: {} } }, { type: null },
  { additionalProperties: true, anyOf: [{ required: ["pid"] }, { properties: { allow: { const: true }, pid: { type: "string" } }, required: ["allow", "pid"] }], properties: { pid: { type: "integer" } }, required: [], type: "object" },
  { allOf: [object({ a: { type: "string" }, toString: {}, constructor: {} }, { required: ["a", "a", 3] }), { allOf: [{ properties: { deep: {} }, required: ["deep"] }] }, "junk"], required: ["z"] },
  { oneOf: [{ properties: { x: {} }, required: ["x", "both"] }, { properties: { y: {}, x: { type: "number" } }, required: ["both", "y"] }], anyOf: [], not: {}, type: "object", required: ["kept"] },
  { type: "object", not: { required: ["never"] }, required: [] },
  { type: "object", anyOf: [{ required: ["a"] }], properties: "odd" },
];

const moonshot: unknown[] = [
  roots.map((root, index) => tool(`root_${index}`, root)),
  [tool("mixed", { ...defs, ...object({
    plain: { enum: ["a", 1, null] }, floats: { enum: [1, 1.5, "x"] }, whole: { enum: [1, 2.0, 3] }, typed: { type: "string", enum: ["a", 1] }, same: { enum: ["a", "b"] },
    referenced: { $ref: "#/$defs/money", enum: ["a", 1] }, untyped: { $ref: "#/$defs/t~0x", enum: [true, []] }, looped: { $ref: "#/$defs/loop", enum: [{}, "x"] }, missing: { $ref: "#/$defs/none", enum: [1, "a"] },
    slash: { $ref: "#/$defs/a~1b", enum: [1, "a"] }, later: { $ref: "#/properties/plain", enum: [false, 0] },
  }) })],
  [tool("create_page", createPageSchema(), { description: "Create a page." }), tool("small", object({ q: { type: "string" } }))],
  [tool("deep_words", object({ top: nested(4, { type: "string", description: `${words(20)} ${"w".repeat(14_000)}` }), keep: { type: "string", description: words(20), title: "Kept", examples: ["x"], "x-order": 1 } }), { description: "  Deep words. \n" })],
  [tool("long_words", object(fields(30, (index) => ({ type: "string", description: `${index}  ${words(70)}\n\twide\u3000gap <b>&amp;</b>\u2028end` }))), { description: "" })],
  [tool("nested_fields", { ...defs, ...object(fields(22, (index) => object({ price: { $ref: "#/$defs/money" }, tree: { $ref: "#/$defs/node" }, rows: { $ref: "#/$defs/rows" }, list: { type: "array", prefixItems: [{ type: "string" }], items: false },
    choice: { anyOf: [{ type: "string" }, { type: "integer" }, { type: "number" }] }, pick: { enum: index % 2 ? ["a", "b"] : [1, 2.5] }, fixed: { const: index }, free: { additionalProperties: { type: "string" } }, any: {} },
  { description: words(20), patternProperties: { "^x": { type: "string", description: words(20) } }, additionalProperties: { $ref: "#/$defs/money" } })), { required: ["field_0", "nope", 7] }) })],
  [tool("too_wide", object(fields(14, (index) => ({ enum: [`${index}`.repeat(1), "e".repeat(990)], description: "a choice" }))), { description: "Left out." }),
    tool("request_credential", object(fields(14, () => ({ enum: ["e".repeat(1_000)] })))), tool("trigger", object(fields(11, () => ({ enum: ["e".repeat(1_000)], description: words(40) }))), { description: 5 }), "junk", { inputSchema: object(fields(14, () => ({ enum: ["e".repeat(1_000)] }))) }],
  [tool("exploding", { $defs: { a: object(fields(12, () => ({ $ref: "#/$defs/b" }))), b: object(fields(12, () => ({ $ref: "#/$defs/c" }))), c: object(fields(12, () => ({ $ref: "#/$defs/d" }))), d: object(fields(12, () => ({ $ref: "#/$defs/e" }))),
    e: object(fields(12, () => ({ type: "string" }))) }, ...object({ start: { $ref: "#/$defs/a", description: "kept words" }, plain: { type: "string" } }, { required: ["start"] }) })],
  [tool("too_deep", nested(31, { type: "string" }))],
  [tool("slots", slots), tool("slots_long", { ...slots, description: `start ${"w".repeat(11_000)}` }), tool("old_refs", onlyOldRefs)],
  [tool("shapes_inlined", { $defs: shapeDefs, ...object({ ...shapes, ...kilobytes, big: { type: "string", pattern: "p".repeat(13_000) } }, { required: ["blank", "gone", 5, "far"] }) }, { description: "Shapes.\uFEFF \n" }),
    tool("shapes_with_refs", { $defs: { ...shapeDefs, ...exploding }, ...object({ ...shapes, ...kilobytes, start: { $ref: "#/$defs/a" } }) }, { description: "\uFEFF\u00A0" }), tool("cyclic_nested", cyclicNested(13_000))],
  [tool("alternatives_30", object({ top: alternating(29, { type: "string" }) })), tool("alternatives_31", object({ top: alternating(30, { type: "string" }) })), tool("alternatives_words", object({ top: alternating(5, { type: "string", description: `${"w".repeat(14_000)} end` }) }))],
];

const gemini: unknown[] = [
  roots.map((root, index) => tool(`root_${index}`, root)),
  [tool("cleaned", { ...defs, ...object({
    price: { $ref: "#/$defs/money", "x-google-enum-descriptions": ["a"], title: "Price" }, tree: { $ref: "#/$defs/node" }, numbers: { enum: [1, 2], type: "integer" }, mixed: { enum: ["a", 1] }, strings: { enum: ["a", "b"] },
    bare: { type: "array" }, maybe: { type: ["array", "null"] }, tuple: { type: "array", prefixItems: [{ type: "string" }] }, viaRef: { type: "array", $ref: "#/$defs/list" }, viaChain: { type: "array", $ref: "#/$defs/rows" },
    grid: { type: "array", $ref: "#/properties/gridOf" }, gridOf: { items: { type: "array", items: { items: { type: "boolean" } } } }, either: { type: "array", $ref: "#/properties/eitherOf" }, eitherOf: { items: { anyOf: [{ type: "string" }, { type: "integer" }] } },
    one: { type: "array", $ref: "#/properties/oneOf" }, oneOf: { items: { anyOf: [{ const: "a" }, { enum: ["b"] }] } }, weird: { type: "array", $ref: "#/properties/weirdOf" }, weirdOf: { items: { type: "datetime" } },
    shaped: { type: "array", $ref: "#/properties/shapedOf" }, shapedOf: { items: { required: ["a"] } }, listed: { type: "array", $ref: "#/properties/listedOf" }, listedOf: { items: { prefixItems: [] } },
    boolItems: { type: "array", $ref: "#/properties/boolOf" }, boolOf: { items: true }, gone: { type: "array", $ref: "#/$defs/none" }, title: { type: "string", title: "A field named title", $comment: "c", deprecated: true },
  }, { $schema: "https://json-schema.org/draft/2020-12/schema", $id: "urn:x", examples: [{}] }) })],
  [tool("cyclic", { ...defs, ...object({ tree: { $ref: "#/$defs/node", "x-a": 1 }, loop: { $ref: "#/$defs/loop" }, rows: { type: "array", $ref: "#/$defs/loop" } }) })],
  [tool("words", object(fields(6, (index) => ({ type: "string", description: `${index} ${words(index === 0 ? 300 : 12)}` })), { description: words(8) }), { description: "Root words stay." }),
    tool("deep_words", object({ a: object({ b: object({ c: { type: "string", description: words(300) } }), near: { type: "string", description: words(60) } }), top: { type: "string", description: words(60) } }))],
  [tool("nested_fields", object(fields(5, (index) => object({ rows: { type: "array", items: object({ id: { type: "string" }, n: { type: "number" } }) }, pick: { enum: ["a", "b"], description: words(20) }, list: { type: "array" } },
    { description: words(index === 0 ? 40 : 4) })), { required: ["field_1"] }), { description: "Nested.\n\n" })],
  [tool("wide", object(fields(40, (index) => index % 3 ? { type: "array", items: { type: "string" }, description: words(40) } : object({ a: {} }, { description: words(4) })), { required: ["field_1", "field_2", "gone"] }), { description: "  " }),
    tool("too_wide", object(fields(120, () => ({ type: "string", enum: ["on", "off"] })))), tool("coordinate_bots", object(fields(120, () => ({ type: "string", enum: ["on", "off"] }))), { description: "Kept whatever its size." }),
    tool("", object(fields(120, () => ({ type: "string", enum: ["on", "off"] })))), 7],
  [tool("exploding", { $defs: { a: object(fields(12, () => ({ $ref: "#/$defs/b" }))), b: object(fields(12, () => ({ $ref: "#/$defs/c" }))), c: object(fields(12, () => ({ $ref: "#/$defs/d" }))), d: object(fields(12, () => ({ $ref: "#/$defs/e" }))),
    e: object(fields(12, () => ({ type: "string" }))) }, ...object({ start: { $ref: "#/$defs/a" } }) })],
  [tool("too_deep", nested(21, { type: "string" }))],
  [tool("slots", slots), tool("old_refs", onlyOldRefs)],
  [tool("shapes_inlined", { $defs: shapeDefs, ...object({ ...shapes, big: { type: "string", pattern: "p".repeat(3_000) } }, { required: ["blank", "gone", 5, "far"] }) }, { description: "Shapes.\uFEFF \n" }),
    tool("cyclic_nested", cyclicNested(3_000), { description: "\uFEFF\u00A0" }),
    tool("shapes_with_refs", { $defs: { ...shapeDefs, loop: { $ref: "#/$defs/loop" } }, ...object({ ...shapes, loop: { $ref: "#/$defs/loop" }, big: { type: "string", pattern: "p".repeat(3_000) } }) }),
    tool("kilobytes", object({ ...kilobytes, big: { type: "string", pattern: "p".repeat(3_000) } })), tool("request_credential", object({ ...kilobytes, big: { type: "string", pattern: "p".repeat(3_000) } }))],
  [tool("alternatives_20", object({ top: alternating(19, { type: "string" }) })), tool("alternatives_21", object({ top: alternating(20, { type: "string" }) })), tool("alternatives_words", object({ top: alternating(5, { type: "string", description: words(300) }) }))],
];

const lists = [...moonshot.map((tools) => ({ profile: "moonshot", tools })), ...gemini.map((tools) => ({ profile: "gemini", tools }))].map(({ profile, tools }) => {
  const log: string[] = [];
  const given = JSON.parse(JSON.stringify(tools)) as unknown[];
  return { profile, tools: given, fitted: fitToolList(structuredClone(given), toolSchemaProfile(profile)!, (line) => log.push(line)), log };
});

it("fits the shared tool lists the way the file gate/rust reads says", () => {
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `{\n "lists": ${layout(pack(lists), 2, "  ")}\n}\n`);
  expect({ lists }, "mcp-tool-schema.ts or tool-schema-profile.ts changed how a tool list is fitted to a provider's profile. Port the same change to gate/rust/src/schema_fit.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/mcp-tool-schema-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(unpack(JSON.parse(readFileSync(VECTORS, "utf8"))));
  expect(lists.flatMap((list) => list.log).length).toBeGreaterThan(15);
});
