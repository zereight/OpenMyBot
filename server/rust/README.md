# `omb-server` (Rust)

The app's server, being moved from Node (`server/index.ts`). **Nothing starts it yet**: the app runs the Node server until this one answers everything the app asks for. It is grown and compared on a copy of a data folder. macOS on Apple silicon is the only target.

```sh
cargo build --release --manifest-path server/rust/Cargo.toml
server/rust/target/release/omb-server --data <copy of a data folder> --port 38821
```

| Route | Status |
|---|---|
| `GET /api/threads/:id/messages` (`limit`, `before`, `around`) | ported, read only |
| Every other route | answers 501 naming itself |

- **Who may ask:** a local program, judged as `resolveRequestAuth` (`server/request-auth.ts`) does without a desktop token. Sessions are not ported, so a request with a cookie, a bearer token or a companion credential gets 501 and is never taken for the owner. It listens on 127.0.0.1 only.
- **What it reads:** `bots.json` and `groups.json` once at start, `messages.db` on every request. Rows go out as stored; no conversation is kept in memory.
- **What it refuses:** a folder that still has `messages-<id>.json` files from before `messages.db`, because moving them in is a write.

## Comparing with the Node server

With both running on the same copy:

```sh
node scripts/server-parity.mjs --data <the copy> --node <port> --rust <port>
```

It compares status, content type and body byte for byte. A route counts as ported when this finds no difference.
