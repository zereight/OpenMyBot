# `omb-server` (Rust)

The app's server, being moved from Node (`server/index.ts`). **Nothing starts it yet**: the app runs the Node server until this one answers everything the app asks for. It is grown and compared on a copy of a data folder. macOS on Apple silicon is the only target.

```sh
cargo build --release --manifest-path server/rust/Cargo.toml
server/rust/target/release/omb-server --data <copy of a data folder> --port 38821
```

| Route | Status |
|---|---|
| `GET /api/threads/:id/messages` (`limit`, `before`, `around`) | ported, read only |
| `GET /api/bots` (`messages`, `tail`, `open`) and `GET /api/bots/:id` | ported, read only; `threads=page` answers 501 |
| Every other route | answers 501 naming itself |

- **Who may ask:** a local program, judged as `resolveRequestAuth` (`server/request-auth.ts`) does without a desktop token. Sessions are not ported, so a request with a cookie, a bearer token or a companion credential gets 501 and is never taken for the owner. It listens on 127.0.0.1 only.
- **What it reads:** `bots.json`, `groups.json` and `section-contexts.json` once at start, `messages.db` on every request. Rows go out as stored; no conversation is kept in memory.
- **What a snapshot does not know yet:** nothing runs here, so every bot, conversation and room is told as idle, nothing is queued, waiting or handed off, a room's usage is null, and there is no `cursor` because there is no event stream.
- **What it refuses at start:** a folder with `messages-<id>.json` files from before `messages.db`, with conversations made ahead (`prepared-threads.json`), or with department people, defaults or coordination. Open an older folder with the Node server once first: it brings the records up to date.

## Comparing with the Node server

With both running on the same copy:

```sh
node scripts/server-parity.mjs --data <the copy> --node <port> --rust <port>
```

It compares status, content type and body byte for byte, and names what it leaves out (`leftOut`). A route counts as ported when this finds no difference.
