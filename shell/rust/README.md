# omb-shell

A desktop shell for OpenMyBot in Rust: one window on the system web view (WKWebView through `wry`) around the same
server and the same built UI. It is not wired into the app or the packaging; the Electron shell is still what ships.
Apple silicon Macs only.

```sh
pnpm build && pnpm build:server
cargo run --release --manifest-path shell/rust/Cargo.toml -- --server dist-server/index.js --ui dist
```

| Option | Meaning |
| --- | --- |
| `--server <file>` | The server's entry point, run with `node`. Required. |
| `--ui <dir>` | The built UI the server serves. Required. |
| `--port <n>` | The server's port. Default 8799, the app's own: stop the app first, or pass another. |
| `--node <path>` | The Node to run the server with. Default `node` from `PATH`. |

The server reads its data folder from `OMB_DATA_DIR` as always, so the shell opens the same data the app does.

## What it does

1. Starts the server as its child and waits for `/api/health` to answer as OpenMyBot.
2. Signs the window in: asks the server for a pairing code, redeems it for a session cookie, and puts that cookie in
   the web view before the first page loads. A cookie left by an earlier run is sent along, so the server replaces
   that session instead of keeping both.
3. Loads the UI. The page sees no `window.ogb`, so it runs as it does in a browser.
4. A link that asks for a new window opens in the default browser when it is an `http` or `https` address without
   credentials, and is refused otherwise.
5. When the window itself lands on a page that is not the server's, the shell loads the UI again. `wry` reports a
   navigation without saying which frame asked, and the UI embeds other sites in frames, so the navigation cannot be
   refused up front; the page load it reports is the window's own.
6. Closing the window, `SIGINT` or `SIGTERM` stops the server (`SIGTERM`, then `SIGKILL` after 10 s). When the server
   exits on its own the shell exits with code 1.

## What it does not do yet

- None of the desktop bridge (`window.ogb`): no folder picker, keychain, permissions, updater, tray, companion.
- The window is a session, not the desktop owner, so what the server grants only to the desktop app is off: the
  terminal sign-in for Claude, local computer control, phone secrets, the sign-in import from your own browsers.
- `mailto:` and `obsidian:` links are refused.
- Microphone and camera are not granted.

## Probing a run

A build with `--features probe` reads `OMB_SHELL_PROBE=<file.js>`, runs that script in every page before its own
scripts, and prints what the script passes to `window.ipc.postMessage` on standard output. The shipped build has
neither.
