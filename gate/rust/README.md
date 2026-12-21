# `omb-gate` (Rust)

A Rust port of `server/mcp-gate.ts`, the process that sits between an engine and each stdio MCP server. It is **not wired into the app**: nothing spawns it yet. It grows here until it answers everything `server/mcp-gate.ts` answers, then replaces it. macOS on Apple silicon is the only target.

## What is ported

| | Status |
|---|---|
| Relaying frames, request tracking (string and numeric ids apart), upstream environment | ported |
| `--config-env` private configuration | ported |
| Tool selection (`OMB_GATE_TOOL_SCOPE`), agents action tools and aliases, phone batch | ported |
| Result budget: trimming, spill files, `structuredContent`, `query_result` | ported |
| `OMB_GATE_DIRECTORY=1` (judging `call_tool` by the tool it runs), app-only tools, `OMB_MCP_TEXT_ONLY`, `OMB_MCP_CLOCK_DIR` | ported |
| Stopping the upstream and everything below it on SIGTERM, SIGINT and end of input | ported (macOS `ps`) |
| `OMB_GATE_GUARDRAILS_FILE`: enforced rules, read again for every call | ported |
| `OMB_GATE_GUARDRAILS_FILE`: a policy with an active log-mode rule | not ported: the gate exits 1, and a policy that gains one mid-session blocks every call |
| `OMB_GATE_SEARCH`, `OMB_GATE_APPS` | not ported: the gate exits 1 naming the setting |
| `OMB_TOOL_SCHEMA_PROFILE`, `OMB_TOOL_LIMIT`, `OMB_TOOL_LIST_SHARE`, `OMB_TOOL_LIST_RECORD`, `OMB_MCP_LIST_CACHE` | not ported: the gate exits 1 naming the setting |

A setting that is not ported never degrades to pass-through.

## Known differences from `server/mcp-gate.ts`

- `query_result` answers list object keys alphabetically (the `jmespath` crate keeps objects in a `BTreeMap`), so `keys(@)` and projected records come back in another order. The JMESPath error wording differs too.
- A held result is kept as its text and parsed when queried; `server/mcp-gate.ts` keeps the parsed value.
- Numbers are written as `serde_json` writes them, except that a whole float is written without a fraction, as `JSON.stringify` does.
- An object key that looks like an integer keeps its place in what the gate writes; `JSON.parse` moves such keys first. A guardrail reads a call's arguments in `JSON.parse`'s order.
- A guardrail's regex runs on `regress`, an ECMAScript regex engine, over UTF-8. A pattern `new RegExp` accepts and `regress` does not makes the policy invalid, which blocks; a pattern that tells the two halves of a surrogate pair apart can answer differently.

## Measured

Same harness for both gates, three runs each, macOS arm64, `phys_footprint`: 200 tools listed, then one 2 MB JSON result trimmed to 20,000 characters.

| | `server/mcp-gate.ts` (Node 24, bundled, with #126) | `omb-gate` |
|---|---:|---:|
| Idle | 22 MB | 1.4 MB |
| After the 2 MB result | 87 to 100 MB | 21 MB |

## Build and check

```bash
cargo build --release --manifest-path gate/rust/Cargo.toml
cargo test --manifest-path gate/rust/Cargo.toml
cargo fmt --manifest-path gate/rust/Cargo.toml --check
cargo clippy --manifest-path gate/rust/Cargo.toml --all-targets -- -D warnings

# The gate's own tests, run against the Rust binary. The tests for a setting that is not ported fail.
OMB_GATE_BIN=$PWD/gate/rust/target/release/omb-gate pnpm exec vitest run server/mcp-gate.test.ts

# The same generated frames through both gates, compared byte for byte.
node scripts/gate-parity.mjs
```

Tool selection and guardrails are decided by two implementations until the TypeScript ones are deleted. A vectors file holds the answers both must give, checked on each side:

| | TypeScript | Rust |
|---|---|---|
| `shared/tool-scope.vectors.json` | `tool-scope-vectors.test.ts` checks `tool-scope.ts` | `tests/tool_scope_vectors.rs` checks `src/scope.rs` |
| `shared/tool-guardrails.vectors.json` | `tool-guardrails-vectors.test.ts` checks `tool-guardrails.ts` | `tests/guardrail_vectors.rs` checks `src/guardrails.rs` |
