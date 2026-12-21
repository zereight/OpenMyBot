import { readFileSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { expect, it } from "vitest";

import { lenientToolValidator, schemaProblems } from "./mcp-schema-validator.ts";

const VECTORS = fileURLToPath(new URL("./mcp-argument-check.vectors.json", import.meta.url));

type Json = Record<string, unknown>;
const object = (properties: Json, more: Json = {}) => ({ type: "object", properties, ...more });
const page = { first: { type: "integer", minimum: 1, maximum: 100 }, after: { type: "string" } };
const payments = object({ company_id: { type: "string" }, ...page, order: { type: "string", enum: ["created_at", "updated_at"] } }, { required: ["company_id"], additionalProperties: false });

/** `false` marks a schema gate/rust leaves to the server: it holds an assertion that checker does not judge. */
const cases: Array<[unknown, Json[], false?]> = [
  [payments, [{}, { company_id: "biz_1" }, { first: "ten", surprise: true }, { company_id: 5, first: 0, order: "name" }, { company_id: "x", first: 101, after: null }, { company_id: "x", first: 2.5 }, { company_id: "x", first: 3.0 }]],
  [object({ id: { type: "string" } }, { required: ["id", "kind", "more"] }), [{}, { id: "a", kind: 1 }]],
  [object({ tags: { type: "array", items: { type: "string" }, minItems: 1, maxItems: 2 } }), [{ tags: [] }, { tags: ["a", 2, "c"] }, { tags: "a" }, { tags: ["a"] }]],
  [object({ name: { type: "string", minLength: 2, maxLength: 4 } }), [{ name: "a" }, { name: "abcde" }, { name: "😀😀" }, { name: "😀" }]],
  [object({ n: { type: "number", exclusiveMinimum: 0, exclusiveMaximum: 10 } }), [{ n: 0 }, { n: 10 }, { n: 5 }, { n: "5" }]],
  [object({ n: { type: ["string", "null"] } }), [{ n: 1 }, { n: null }, { n: "a" }]],
  [object({ kind: { const: "invoice" }, level: { enum: [1, "two", null, { a: 1 }] } }), [{ kind: "receipt", level: 3 }, { kind: "invoice", level: { a: 1 } }, { level: 1.0 }]],
  [object({ nested: object({ deep: object({ id: { type: "integer" } }, { required: ["id"] }) }, { required: ["deep"] }) }), [{ nested: {} }, { nested: { deep: {} } }, { nested: { deep: { id: "x" } } }, { nested: 5 }]],
  [object({ "a/b": { type: "integer" }, "t~x": { type: "integer" }, list: { type: "array", items: object({ id: { type: "integer" } }) } }), [{ "a/b": "x", "t~x": "y", list: [{ id: 1 }, { id: "2" }] }]],
  [object({ value: { anyOf: [{ type: "string" }, { type: "integer", minimum: 5 }] } }), [{ value: true }, { value: 3 }, { value: 7 }, { value: "a" }]],
  [object({ value: { oneOf: [{ type: "number" }, { type: "integer" }] } }), [{ value: 1 }, { value: 1.5 }, { value: "x" }]],
  [object({ value: { allOf: [{ type: "string" }, { minLength: 3 }] } }), [{ value: "ab" }, { value: 5 }, { value: "abc" }]],
  [object({ a: { type: "string" } }, { additionalProperties: { type: "integer" } }), [{ a: "x", b: 1, c: "no" }]],
  [object({ who: { $ref: "#/$defs/person" } }, { $defs: { person: object({ name: { type: "string" } }, { required: ["name"] }) } }), [{ who: {} }, { who: { name: 1 } }, { who: { name: "a" } }]],
  [object({ who: { $ref: "#/definitions/person" } }, { definitions: { person: { type: "string" } } }), [{ who: 1 }]],
  [object({ node: { $ref: "#/$defs/node" } }, { $defs: { node: object({ next: { $ref: "#/$defs/node" }, value: { type: "string" } }) } }), [{ node: { next: { next: { value: 1 } } } }]],
  [{ $ref: "#" }, [{ anything: true }]],
  [object({ id: { $ref: "#/$defs/Missing" } }), [{ id: 7 }]],
  [object({ code: { type: "string", pattern: "^(a+)+$" } }, { required: ["code"] }), [{ code: "aaa!" }, {}]],
  [object({ since: { type: "string", format: "date-time" } }, { required: ["since"] }), [{ since: "2026-10-01" }, {}]],
  [{ type: "object", additionalProperties: false, properties: { kind: { type: "string" } }, anyOf: [{ properties: { amount: { type: "number" } } }] }, [{ kind: "one-off", amount: 5 }, { kind: 1, amount: "x" }]],
  [{ type: "object", additionalProperties: false, patternProperties: { "^x-": { type: "string" } } }, [{ "x-trace": "1" }, { other: 1 }]],
  [object({ id: { type: "string", example: "note_1", "x-display": "inline" } }, { required: ["id"] }), [{}, { id: "a" }]],
  [object({ id: { type: "string" } }, { description: "x".repeat(70_000), required: ["id"] }), [{}]],
  [object({ a: { type: "strng" } }), [{ a: 1 }]],
  [object({ a: { type: "string" } }, { required: "a" }), [{}]],
  [object({ a: { not: { type: "string" } } }), [{ a: "x" }], false],
  [object({ a: { type: "array", uniqueItems: true } }), [{ a: [1, 1] }], false],
  [object({ a: { type: "integer", multipleOf: 5 } }), [{ a: 7 }], false],
  [object({ a: { type: "array", items: [{ type: "string" }] } }), [{ a: [1] }], false],
  [object({ a: JSON.parse('{"if":{"type":"string"},"then":{"minLength":2}}') }), [{ a: "x" }], false],
  [object({ a: { type: "string", nullable: true } }), [{ a: null }, { a: 1 }]],
  [object({ a: { type: "object", minProperties: 1 } }), [{ a: {} }], false],
  [object({ a: { type: "object", propertyNames: { maxLength: 1 } } }), [{ a: { long: 1 } }], false],
  [object({ a: { $ref: "https://example.test/schema.json" } }), [{ a: 1 }]],
  [{ $schema: "http://json-schema.org/draft-04/schema#", type: "object", required: ["a"] }, [{}]],
  [{ $schema: "http://json-schema.org/draft-07/schema#", type: "object", required: ["a"] }, [{}]],
  [{ $schema: "https://json-schema.org/draft/2020-12/schema", type: "object", required: ["a"], properties: { a: { type: "boolean" } } }, [{}, { a: "x" }]],
  [{}, [{ a: 1 }]],
  [{ type: "object" }, [{ a: 1 }]],
  [true, [{}]],
  ["not a schema", [{}]],
  [object({ a: {}, b: true, c: false }), [{ a: 1, b: 2 }, { c: 3 }]],
  [object({ kind: { type: "string", enum: ["a", "b"], minLength: 2 }, n: { type: "integer", minimum: 1, enum: [1, 2] }, c: { type: "integer", const: 3 } }), [{ kind: 5, n: 0.5, c: "3" }, { kind: "c", n: 7, c: 4 }]],
  [object({ box: { type: "object", required: ["a"], properties: { a: { type: "string" } }, minLength: 3, maxItems: 0 } }), [{ box: "ab" }, { box: [1] }, { box: {} }]],
  [object({ v: { oneOf: [{ type: "string" }, { type: "string", minLength: 2 }, { type: "integer" }] } }), [{ v: "abc" }, { v: "a" }, { v: true }]],
  [object({ v: { oneOf: [{ type: "integer" }, { type: "string" }, { type: "string", minLength: 2 }, { type: "boolean" }] } }), [{ v: "abc" }]],
  [object({ v: { oneOf: [{ type: "integer" }, { type: "string" }, { type: "boolean" }, { type: "string", minLength: 2 }] } }), [{ v: "abc" }]],
  [object({ v: { allOf: [{ required: ["a"] }, { anyOf: [{ required: ["b"] }, { required: ["c"] }] }] } }), [{ v: {} }, { v: { a: 1, c: 2 } }]],
  [object({ v: { $ref: "#/$defs/id", minLength: 3 } }, { $defs: { id: { type: "string", maxLength: 4 } } }), [{ v: "ab" }, { v: "abcde" }, { v: 1 }]],
  [object({ v: { type: "string" } }, { additionalProperties: false, properties: { v: { type: "string" }, "we~ird/key": { type: "integer" } } }), [{ extra: 1, "we~ird/key": "x", "an/other": 2 }]],
  [object({ title: { type: "string", title: 5 } }), [{ title: 1 }]],
  [object({ a: { type: ["string", "string"] } }), [{ a: 1 }]],
  [object({ a: { anyOf: [] } }), [{ a: 1 }]],
  [object({ a: { type: "string", minLength: -1 } }), [{ a: "" }]],
  [object({ many: object({ a: { type: "integer" }, b: { type: "integer" }, c: { type: "integer" }, d: { type: "integer" }, e: { type: "integer" } }, { required: ["v", "w", "x", "y", "z"] }) }), [{ many: { a: "1", b: "2", c: "3", d: "4", e: "5" } }]],
  [object({ limit: { type: "integer", minimum: 1.5, maximum: 1e21 }, ratio: { type: "number", minimum: -0.5 } }), [{ limit: 1, ratio: -1 }, { limit: 2e21 }]],
  [object({ flag: { type: "boolean" }, nothing: { type: "null" }, thing: { type: "object" }, list: { type: "array" } }), [{ flag: 0, nothing: 0, thing: [], list: {} }, { flag: true, nothing: null, thing: {}, list: [] }]],
  [object({ value: { anyOf: [{ type: "string", minLength: 3 }, { type: "array", items: { type: "string" } }] } }), [{ value: "a" }, { value: [1] }]],
];

function compute() {
  return cases.map(([schema, inputs, judged]) => {
    const validate = lenientToolValidator(schema);
    return {
      schema,
      ...(judged === false ? { judged: false } : {}),
      checks: inputs.map((args) => {
        if (!validate) return { args, problems: null };
        let problems: string[] | null;
        try { problems = validate(args) ? null : schemaProblems(validate.errors); } catch { problems = null; }
        return { args, problems };
      }),
    };
  });
}

it("checks a call's arguments the way the file gate/rust reads says", () => {
  const computed = compute();
  if (process.env.OMB_WRITE_VECTORS === "1") writeFileSync(VECTORS, `[\n${computed.map((entry) => ` ${JSON.stringify(entry)}`).join(",\n")}\n]\n`);
  expect(computed, "mcp-schema-validator.ts changed what a lenient check answers. Port the same change to gate/rust/src/argument_check.rs, then rewrite the vectors with "
    + "OMB_WRITE_VECTORS=1 pnpm exec vitest run server/mcp-argument-check-vectors.test.ts and run cargo test --manifest-path gate/rust/Cargo.toml.")
    .toEqual(JSON.parse(readFileSync(VECTORS, "utf8")));
});
