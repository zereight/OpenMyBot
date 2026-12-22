# `omb-gate` (Rust)

The process that sits between an engine and each stdio MCP server: `gateServer()` in `server/mcp-gate-config.ts` starts it from `gate/rust/target/release/omb-gate` in a checkout (`pnpm build:gate`) and from `Contents/Resources/omb-gate` in the packaged app. It replaced `server/mcp-gate.ts`. macOS on Apple silicon is the only target.

## What it does

| | Status |
|---|---|
| Relaying frames, request tracking (string and numeric ids apart), upstream environment | ported |
| `--config-env` private configuration | ported |
| Tool selection (`OMB_GATE_TOOL_SCOPE`), agents action tools and aliases, phone batch | ported |
| Result budget: trimming, spill files, `structuredContent`, `query_result` | ported |
| `OMB_GATE_DIRECTORY=1` (judging `call_tool` by the tool it runs), app-only tools, `OMB_MCP_TEXT_ONLY`, `OMB_MCP_CLOCK_DIR` | ported |
| Stopping the upstream and everything below it on SIGTERM, SIGINT and end of input | ported (macOS `ps`) |
| `OMB_GATE_GUARDRAILS_FILE`: enforced rules, read again for every call | ported |
| `OMB_GATE_GUARDRAILS_FILE`: log-mode rules, each matching call written to the month's file under the policy's log folder, secrets masked | ported |
| `OMB_MCP_LIST_CACHE`, `OMB_MCP_LIST_WAIT_MS`: answering the handshake and lists from the server's last answers while it starts | ported |
| `OMB_GATE_SEARCH`: reading every page of the tool list, listing `search_tools`, `describe_tool` and `call_tool` in place of a large catalog, answering them, and judging `call_tool` by the tool it runs | ported |
| `OMB_GATE_RECORD`: the tool list kept for the next turn | ported |
| `OMB_TOOL_LIMIT`: the first tools of the list, up to the model's tool limit, as one page | ported |
| `OMB_GATE_APPS`: asking the server for the MCP Apps extension (and again without it when refused), and posting each call of a tool with a view to the app's server, sized to 900 KB | ported for an `http:` harness; an `https:` one makes the gate exit 1 naming it |
| `OMB_TOOL_SCHEMA_PROFILE` (`moonshot`, `gemini`): each listed tool's parameters given a plain object root and fitted to the provider's size and depth, or the tool left out | ported |
| `OMB_TOOL_LIST_SHARE`: the list fitted into the session's share in bytes (schemas compacted, annotations, parameter and tool descriptions shortened, nested fields left out, then the largest tools left out) | ported |
| `OMB_TOOL_LIST_RECORD`: the list as relayed, kept for the next session to size the share | ported |
| `OMB_GATE_UPSTREAM` naming a URL server (`{"remote":{"type":"http"\|"sse","url":…,"headers":…}}`): the gate speaks streamable HTTP or the legacy event stream to it itself, with its own handshake, and no Node process runs | this is how `server/mcp-gate-config.ts` mounts every URL server; `server/mcp-remote-proxy.ts` is gone |
| `OMB_GATE_UPSTREAM` with both a command and `remote` (one of OpenMyBot's own servers: agents, browser, computer, data, Email, phone; for Pi, the connected apps too): the gate reaches `remote`, the server's endpoint in the app, and starts nothing; `envHeaders` names settings of the gate's own environment (`OMB_TOOL_LIMIT`, `OMB_TOOL_SCHEMA_PROFILE`) to send as headers, which a child process would have inherited | `server/mcp-gate-config.ts` writes it for a harness on this computer, both behind a selection or guardrails and, for an ACP engine that only starts commands, as the gate alone (`ownServerAsGate`); `OMB_OWN_MCP_STDIO=1` keeps the Node proxy |
| `omb-gate phone`: the Android phone tools as an MCP server on stdio (`src/phone.rs`): USB phones and the paired wireless phone `PH_ANDROID_SERIAL` names, through adb, each command after a claim on the phone from the app (`OMB_HARNESS_URL`, `OMB_PHONE_TOKEN`) | the server itself, not a gate; `server/drivers/phone-proxy.ts` is gone, and `tests/phone.rs` holds its tests |
| `omb-gate dweb`: dweb's HTTP API (the local OpenMaus network daemon at `DWEB_URL`) as four MCP tools on stdio (`src/dweb.rs`, its tool list in `src/dweb_tools.json`) | the server itself, not a gate; `server/drivers/dweb-proxy.ts` is gone |
| `call_tool` arguments checked against the tool's own schema before the call, the misfits told in Ajv's words | ported for the keywords below |

Every setting `server/mcp-gate.ts` read is read.

## A URL server as the upstream

With `"remote"` in `OMB_GATE_UPSTREAM` the gate does what `server/mcp-remote-proxy.ts` did: its own `initialize` (the engine's is never forwarded; the MCP Apps extension is offered only when `OMB_GATE_APPS` asks, and again without it when refused), requests relayed with the client's `_meta` protocol revision taken out (`server/discover` keeps it), `ping` from the server answered and its other requests refused, `notifications/cancelled` passed on, a tool call given two minutes when the gate serves a search (an engine that searches through it cannot cancel the tool it runs), and every failure told in words that carry no configured address part or header value. Before the script was deleted, the same 30 frames sent to both against one fake server in each of the three transports gave the same replies, exit code and requests at the server.

- HTTP/1.1 is written by hand in `src/http.rs`, one connection per request (`connection: close`, `user-agent: node`); Node's fetch keeps connections alive. Redirects are followed up to twenty, and `Authorization` and `Cookie` are not carried to another origin.
- TLS is rustls with the platform's verifier: what this computer trusts (the keychain on macOS), and with `NODE_EXTRA_CA_CERTS` the certificates in that file too. Node trusts its bundled Mozilla roots and that file; `SSL_CERT_FILE` and `SSL_CERT_DIR` are read by neither. On macOS a self-signed certificate marked as a CA is accepted as the server's own when that file names it; on Linux the verifier is webpki, which refuses a CA certificate as a server's, and that was not tried. A certificate whose EC key spells out its curve's parameters instead of naming the curve (LibreSSL's `req -newkey ec` default) is refused on macOS.
- `HTTPS_PROXY` is tunnelled through (`CONNECT`); `HTTP_PROXY` gets a plain `http:` request whole, as curl sends it. `NO_PROXY` follows curl's rules for both, and loopback is never proxied. The proxy itself must be an `http://` address.
- A cancelled or timed-out request is answered at once and the server is told; the exchange itself is left to end on its own thread, where Node aborts the connection.
- A refused request's JSON reason is read within the request's own deadline; `server/mcp-http.ts` gives it one second.

## The search, for a URL server and a command alike

`OMB_GATE_SEARCH` now does what the script's own tool directory did, for every upstream:

- a `search_tools`, `describe_tool` or `call_tool` that arrives before any `tools/list` makes the gate read the catalog itself and answer when it has it; `notifications/tools/list_changed` makes the next one read it again;
- a `tools/list` that names a cursor is refused (`-32602`, the gate lists one page), and a catalog whose cursor repeats, is not a string, or runs past a hundred pages fails with `-32603 Invalid tool catalog` (the script said `Remote MCP request failed`);
- a tool the selection leaves out is refused by `describe_tool` with `isError`, in place of "no tool named"; run through `call_tool` it is refused as any call outside the selection is, with `-32602` (the script answered with `isError`);
- the server's `instructions` are cut to 2,000 characters in the handshake, and the search tool's description names the server's title and the first 400 characters of them.

## Checking a call's arguments

`src/argument_check.rs` answers what `lenientToolValidator` and `schemaProblems` of `server/mcp-schema-validator.ts` answer, for 110 calls kept in `server/mcp-argument-check.vectors.json` (written from Ajv itself by `server/mcp-argument-check-vectors.test.ts`): the same lines, in the same order, at most eight.

- Judged: `type` (and `nullable`), `enum`, `const`, `required`, `properties`, `additionalProperties`, `items` (one schema), `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `minLength`, `maxLength`, `minItems`, `maxItems`, `anyOf`, `oneOf`, `allOf`, and a `$ref` to a place in the same schema. `pattern`, `patternProperties` and `format` are never judged, and `additionalProperties: false` is not beside `patternProperties` or a combinator, as in the script.
- Left to the server (nothing is checked, the call goes through): a schema holding `not`, `if`, `contains`, `uniqueItems`, `multipleOf`, `minProperties`, `maxProperties`, `propertyNames`, `dependencies`, `dependentRequired`, `dependentSchemas`, `unevaluatedProperties`, `unevaluatedItems`, `prefixItems`, `additionalItems`, tuple `items`, `$id`, `$anchor` or a dynamic reference; one with a malformed keyword, an unresolvable or external `$ref`, a dialect other than draft-07 or 2020-12, or more than 64,000 characters. Ajv judges the first group; the script left the rest to the server too.

## `omb-hook`

The same crate builds `omb-hook`, the helper Claude Code runs for the hooks in the private settings file (`claudeHookSettings()` in `server/drivers/claude-hooks.ts`). It reads the hook's JSON on stdin, posts it to the harness at `OMB_HOOK_URL` with the token in `OMB_HOOK_TOKEN_FILE`, prints the harness's `hookSpecificOutput` (or its `context` on `SessionStart` and `UserPromptSubmit`), and always exits 0 within `OMB_HOOK_TIMEOUT_MS` (four seconds at most). It replaced `server/hooks/omb-hook.ts`.

Differences from `server/hooks/omb-hook.ts`:

- The payload is posted as the text Claude Code wrote with the spacing between its tokens removed, not parsed and written again, so the harness reads the same values; a payload nested more than 5,000 levels deep is not posted.
- `OMB_HOOK_URL` must be `http://127.0.0.1` with an optional port. `https://127.0.0.1`, which the script accepted and the harness never serves, posts nothing.
- A token with a space, a control character or a character outside ASCII posts nothing.
- `OMB_HOOK_TIMEOUT_MS` is read as a decimal number; `0x320` and other forms only `Number()` reads count as unset.

### `omb-hook tool-guard`, `freehand-guard` and `browser-guard`

With a first argument `omb-hook` checks one call instead of posting to the harness. `tool-guard` and `freehand-guard` check it against a bot's guardrail policy file (`--rules <path>`, written by `turnGuardrailFiles()` in `server/drivers/tool-guardrails-runtime.ts`). Any other first argument exits 2.

- `tool-guard` reads a Claude Code or Codex `PreToolUse` payload. A blocked call prints the deny `hookSpecificOutput` and exits 0; an allowed call, another event or a payload that names no tool prints nothing. A payload or policy that cannot be read is denied, and so is a panic.
- `freehand-guard` reads the `pre_bash` payload the freehand and mini-swe-agent engines send. A blocked command writes the reason to stderr and exits 1; anything that is not a `pre_bash` event with a command is refused the same way.

- `browser-guard` reads a Claude Code `PreToolUse` payload and denies a `Bash`, `PowerShell` or `Monitor` command that opens a browser window on the desktop (`src/browser_launch.rs`). It fails open: whatever it cannot read is let through, a panic exits 0, and a payload over 1,048,576 UTF-16 units is let through, the limit the script had.

`browser-guard` replaced `server/hooks/omb-browser-guard.ts` and `server/hooks/browser-launch-guard.ts`. `tests/fixtures/browser_launch_vectors.json` holds what that script answered for 1,082 calls, its own test lists among them, written once before it was deleted; `tests/browser_launch_vectors.rs` reads it. A new case goes into that file by hand.

`tool-guard` and `freehand-guard` replaced `server/hooks/omb-tool-guard.ts` and `server/hooks/omb-freehand-guard.ts`. `shared/tool-guardrails-vectors.test.ts` writes the calls both sides must answer alike (`hookPolicies`, `hookCalls`, `hookVerdicts`), and `tests/guardrail_vectors.rs` reads them. One difference: a `freehand-guard` payload of JSON `null` is refused with the invalid-payload reason on stderr, where the script exited 1 with nothing written.

### `omb-hook plan-token`

Codex runs it as the ChatGPT plan provider's `auth.command` (`chatgptPlanCodexArgs()` in `server/drivers/codex-plan-token.ts`). It sends `OMB_CODEX_AUTH_SECRET` to the run's token bridge at the Unix socket `OMB_CODEX_AUTH_SOCKET` and prints what the bridge answers, the current token and nothing else. It exits 1 without printing when either name is unset, the bridge refuses or is gone, or the answer is empty or longer than 16,384 UTF-16 units. It replaced `server/drivers/chatgpt-plan-token-command.ts`, which also reached a Windows named pipe; this one does not.

## Differences from `server/mcp-gate.ts`, which it replaced

- `query_result` answers list object keys alphabetically (the `jmespath` crate keeps objects in a `BTreeMap`), so `keys(@)` and projected records come back in another order. The JMESPath error wording differs too.
- A held result is kept as its text and parsed when queried; `server/mcp-gate.ts` keeps the parsed value.
- Numbers are written as `serde_json` writes them, except that a whole float is written without a fraction, as `JSON.stringify` does.
- An object key that looks like an integer keeps its place in what the gate writes; `JSON.parse` moves such keys first. A guardrail reads a call's arguments in `JSON.parse`'s order.
- A request that waits for a slow server gives up on the gate's own clock, read in whole milliseconds; a wait over 2^31 ms is kept as given, where `setTimeout` fires at once.
- A log-mode rule's excerpt is cut in UTF-16 units, as `String.prototype.slice` cuts it. A character outside the BMP that the cut would split is dropped; `server/mcp-gate.ts` writes its half as a lone surrogate.
- A catalog search ranks with the system's `ln` and splits words with the Unicode tables of the `unicode-normalization` crate and of Rust; `server/mcp-directory.ts` uses V8's `Math.log` and ICU. Two tools whose scores differ only in the last bit, or a character one table knows and the other does not, can come back in another order.
- A frame, or a result's JSON text, nested more than 5,000 levels deep is not read: it is relayed as it came, and on a restricted connection the gate exits as for any unreadable frame. `server/mcp-gate.ts` reads any depth and fails writing one somewhere past 5,000, where `JSON.stringify` runs out of stack. A held result queried with `query_result` is still read to 128 levels.
- Fitting a list into `OMB_TOOL_LIST_SHARE` tries many cut lengths, so a description that holds a character outside the BMP is likely to meet a cut that splits it: the Rust gate drops the character, `server/tool-list-budget.ts` keeps its half, and since sizes then differ the two lists can differ beyond that description. In a tagged union a field named like a member of `Object.prototype` (`constructor`, `toString`) is merged as any other field; `server/advertised-schema.ts` lists a `null` choice for it.
- Fitting a schema to `OMB_TOOL_SCHEMA_PROFILE`: a description cut where it would split a character outside the BMP drops that character, where `server/tool-schema-profile.ts` keeps its half; a key named `__proto__` is an ordinary key, where JavaScript assigns the object's prototype; a schema whose refs inline more than 1,000 levels deep counts as one that cannot be inlined, where JavaScript decides that by running out of stack; and a schema whose root `$ref` points at a JSON `null` is fitted as one that cannot be inlined, where `server/mcp-gate.ts` throws.
- An app report is posted over a plain TCP connection with `Connection: close`, on its own thread; `server/mcp-app-observer.ts` posts with `node:http`. The words after `app report failed:` are the operating system's, not Node's. A harness URL that `new URL` reads and this gate's reader does not (user info, a port outside 0 to 65535 written oddly) makes the gate exit 1 as for any unreadable apps setting.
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

# The gate's own tests start the built binary.
pnpm exec vitest run server/mcp-gate.test.ts server/mcp-gate-lifetime.test.ts server/mcp-list-front.proxies.test.ts
```

Tool selection, guardrails, the saved lists, the masking of secrets, the catalog search, the fitting of schemas and lists and the app reports are decided by two implementations: this gate, and the TypeScript modules the server and its other proxies still use. A vectors file holds the answers both must give, checked on each side:

| | TypeScript | Rust |
|---|---|---|
| `shared/tool-scope.vectors.json` | `tool-scope-vectors.test.ts` checks `tool-scope.ts` | `tests/tool_scope_vectors.rs` checks `src/scope.rs` |
| `shared/tool-guardrails.vectors.json` | `tool-guardrails-vectors.test.ts` checks `tool-guardrails.ts` | `tests/guardrail_vectors.rs` checks `src/guardrails.rs` |
| `server/mcp-list-front.vectors.json` | `mcp-list-front-vectors.test.ts` checks `mcp-list-front.ts` | `tests/list_front_vectors.rs` checks `src/list_front.rs` |
| `server/tool-guardrail-log.vectors.json` | `tool-guardrail-log-vectors.test.ts` checks `tool-guardrail-log.ts` | `tests/guardrail_log_vectors.rs` checks `src/guardrail_log.rs` |
| `shared/redact.vectors.json` | `redact-vectors.test.ts` checks `redact.ts` | `tests/redact_vectors.rs` checks `src/redact.rs` |
| `server/mcp-directory.vectors.json` | `mcp-directory-vectors.test.ts` checks `mcp-directory.ts` | `tests/directory_vectors.rs` checks `src/directory.rs` |
| `server/mcp-tool-schema.vectors.json` | `mcp-tool-schema-vectors.test.ts` checks `mcp-tool-schema.ts` and `tool-schema-profile.ts` | `tests/schema_fit_vectors.rs` checks `src/schema_fit.rs` |
| `server/tool-list-share.vectors.json` | `tool-list-share-vectors.test.ts` checks `tool-list-share.ts`, `tool-list-budget.ts` and `advertised-schema.ts` | `tests/list_share_vectors.rs` checks `src/list_share.rs` |
| `server/mcp-app-observer.vectors.json` | `mcp-app-observer-vectors.test.ts` checks `mcp-app-observer.ts` | `tests/apps_vectors.rs` checks `src/apps.rs` |
