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

1. Starts the server as its child, as the desktop app's server (`OMB_DESKTOP_PARENT=1`), over Node's child channel on
   a socket pair only the two of them hold (`NODE_CHANNEL_FD`, `OMB_DESKTOP_CHANNEL=child`). The first thing written
   to it is the owner capability, 32 random bytes made for this run. From then on the server lets a local program
   change something only when it presents that capability, so a `curl` from a bot's shell is refused where it was
   let through. Then it waits for `/api/health` to answer as OpenMyBot.
2. Signs the window in: asks the server for a pairing code with the capability, redeems it for a session cookie, and
   puts that cookie in the web view before the first page loads. The page never holds the capability. A cookie left by an earlier run is sent along, so the server replaces
   that session instead of keeping both.
3. Loads the UI with a small `window.ogb`, put only in the window's own frame on the server's own pages. A call is
   answered only when the frame that sent it is one of the server's pages.

   | Member | In this shell |
   | --- | --- |
   | `platform`, `getCapabilities` | A Mac with a native title bar; screen preview, dictation and local computer control reported as unavailable. |
   | `confirm(message)` | A native warning with Cancel as the default button; true only for OK. A blank or over-long message is false without a dialog. Without this the page falls back to `window.confirm`, which the web view answers false without showing anything. |
   | `pickFolder(current)` | The system folder picker, opened at `current`; the chosen path, or null. |
   | `openExternal(url)` | Opens an `http` or `https` address without credentials in the default browser; rejects anything else. |
   | `permOpenSettings(pane)` | Opens Privacy & Security at `mic`, `screen`, `speech` or `accessibility`; any other name opens the section itself. |
   | `permStatus`, `permRequestMic`, `speech*`, `screenFrame`, `localControl`, `beginScreenPreviewIntent`, `onCapabilitiesChanged` | Present because the page expects them; they report unknown, false, nothing, or reject. |
4. A link that asks for a new window opens in the default browser when it is an `http` or `https` address without
   credentials, and is refused otherwise.
5. When the window itself lands on a page that is not the server's, the shell loads the UI again. `wry` reports a
   navigation without saying which frame asked, and the UI embeds other sites in frames, so the navigation cannot be
   refused up front; the page load it reports is the window's own.
6. Closing the window, `SIGINT` or `SIGTERM` stops the server (`SIGTERM`, then `SIGKILL` after 10 s), also while a
   dialog is open. When the server
   exits on its own the shell exits with code 1.

## What it does not do yet

- The rest of the desktop bridge (`window.ogb`): no keychain, updater, tray, companion, dictation, screen preview.
- The window is a session, not the desktop owner, so what the server grants only to the app's own window is off:
  the terminal sign-in for Claude, the browser extension's sign-in list.
- What the server asks its desktop parent for is named on standard error and left unanswered: local computer control, phone secrets, the cloud computer sign-in store, the browser pane, the sign-in
  import from your own browsers.
- The server takes saved keys from the desktop app's credential store, which this shell does not read: an engine key
  set in the environment is ignored, and connected apps report the service as unavailable instead of not set up.
- The server is not stopped when the shell is killed outright.
- `mailto:` and `obsidian:` links are refused.
- Microphone and camera are not granted.

## Probing a run

A build with `--features probe` reads `OMB_SHELL_PROBE=<file.js>`, runs that script in every page before its own
scripts, and prints what the script passes to `window.ipc.postMessage` on standard output unless it is a bridge call. The shipped build has
neither.
