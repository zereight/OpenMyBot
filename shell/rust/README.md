# omb-shell

A desktop shell for OpenMyBot in Rust: one window on the system web view (WKWebView through `wry`) around the same
server and the same built UI. The Electron shell is still what ships.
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
| `--user-data <dir>` | The desktop app's own folder, where its saved keys are. Default `~/Library/Application Support/openmausbot`. |

`--rust-server <omb-server> --pi-extension <file> [--browser <dist-server/browser-desk.js>]` runs the Rust server
(`server/rust`) in the Node server's place, for an app that runs Pi alone. It is a trial: most writes answer 501, approvals, phones and saved keys are not handed to it,
and every program on this computer is let in, where the Node server under this shell lets in only its window.

`node scripts/package-rust-shell.mjs --rust-server --out <folder>` packages such an app: the Rust server, Pi's
extension and what drives the bots' browsers in place of Node, the Node server and the tools
only they use. It needs `pi` installed, and a data folder the
Node server has opened before.

The server reads its data folder from `OMB_DATA_DIR` as always, so the shell opens the same data the app does.

## As an app

```sh
node scripts/local-release.mjs build --rust --no-pull   # this checkout as it is, into release/local-stage/
node scripts/local-release.mjs install --rust           # from Terminal, with the app quit
```

`release/rust-shell/OpenMyBot Rust.app` opens from Finder. Its program is the shell; in `Contents/Resources` are the
server, the built UI and what `electron-builder.yml` ships beside them, and the Node that packaged it, which runs the
server. It needs no options there, and it shares the desktop app's data folder and saved keys, so only one of the two
can be open. What it and its server print goes to `~/Library/Logs/OpenMyBot Rust/server.log`, and when it cannot start
it says why in a dialog. The app is not notarized, so it is for the Mac that built it.

- Closing the window hides it and bots keep working (a full-screen one first leaves full screen); a click on its Dock icon brings the window back. Cmd+Q stops
  the server and the bots with it.
- A bot's notification is a macOS banner, and a click on it opens its thread. macOS asks once, at the first one. Run
  outside an app bundle the shell shows none: only an app has a notification center.
- Dictation runs the app's speech helper, which has a microphone and speech recognition permission of its own; calls
  use the page's microphone, which macOS asks about for this app. Hiding the window stops dictation. Built with
  `TINYASR_DIR=<folder> pnpm build:speech`, the helper recognizes with tinyasr instead of Apple's recognizer; tinyasr is
  GPL-3.0, so that build is for your own Mac (see `electron/build-speech-helper.mjs`).
- Phones connect as they do to the desktop app: the shell runs the same sidecar (`companion/index.js`) with the same
  settings and paired phones, and starts it at launch when a way in is on and something is paired.
- The person's other computers open this one over Tailscale: behind `tailscale serve` at an https address where the
  tailnet hands out certificates and one of ports 443, 8443 and 10000 is free, else at `http://<name>:<port>`. The serve
  ends with the app, and one a crash left is ended at the next start.
- A phone whose app is closed is woken for an approval, a question, a sign-in or a finished reply: the shell hands the
  server what it asks the push relay with, at start and whenever the sign-in changes.
- The MausBot sign-in for reaching this computer from anywhere works in Settings. It is the desktop app's own code
  (`electron/companion-account-service.mjs`) in a Node that leaves after ten minutes without a question; the sign-in is
  kept in the store of saved keys, and the page hears its state only.
- A bot's approval level changes over the server's private channel, in the desktop app's steps; a raise that was not
  answered to the end is put back to Ask.
- What you chose for the desktop app itself is read and kept in its files: sharing usage data, the language, notices
  seen, the window's place, waking for routines. A bug report and a skill folder are read by the desktop app's own
  scripts (`Resources/shell-tools`), run with the app's Node.
- The first start brings over what the desktop app's page kept for itself: the sidebar's order, sizes, unsent drafts.
  Its files are read from a copy. What you change afterwards here stays here.
- Check for updates (Settings) looks for commits on `main` that this build does not have, builds them in the checkout the
  app was built from with `node scripts/local-release.mjs build --rust`, and swaps the new app in when you restart it.
  The checkout must be on `main` with nothing uncommitted. Nothing is looked for or built until you ask.
- Saved apps open in windows of their own, and as launchers in `~/Applications/MausBot Apps`. A live desktop has a window
  whose cookies go with it; up to two Local VM desktops lie over the page, looked at until one is taken over.
- A sign-in is imported from your own browser into a bot's only when the window asks, over the private channel. A bot's
  browser is streamed or run by the server; asked for a pane of its own, the shell says it has none.
- The USB phone panel runs the desktop app's own script once per question.
- `openmausbot:` links to chats, bots, apps and GitHub packages open here when macOS picks this app for them.
- The talk shortcut (⌃⌥Space unless chosen otherwise) works from any app: hold it, speak, let go. The box and the asking
  are the desktop app's own code (`electron/talk-*.mjs`), run by the main window's page, which goes on while hidden.
- Show and tell (`features.pointAndAsk`, off unless turned on) runs the app's pointer helper: hold ⌃⌥ and point, let go,
  and an input opens there, in a panel that takes typing without bringing this app forward. What it does is the desktop
  app's own code (`electron/point-*.mjs`), run by the main window's page. The helper has this app's Accessibility and
  Screen Recording permissions, which macOS asks about anew: the desktop app's do not carry over.
- With "Use this computer as an always-on home" turned on in the desktop app, the computer stays awake on power.

## The port is the shell's

The shell listens on the server's port itself (`127.0.0.1`, or every IPv4 address with `OMB_LAN=1`) and the server
listens on nothing there. Once the server says it serves, the shell accepts each connection and hands it over the
private channel without reading a byte of it, so the server sees the caller's own address and decides who is local
exactly as when it accepts connections itself. Connections that arrive while the server starts wait in the listen queue.

- The hand-over is Node's own way of passing a socket to a child process (`subprocess.send(message, socket)`), which
  is not a documented format. `cargo test` runs it against the `node` on `PATH` and `server/parent-port.ts`.
- The shell keeps its copy of a connection open until the server says it has it.
- Addresses the server opens for itself (a tailnet address, a home network address, the tunnel socket) are still its
  own listeners.

## The window is the owner

The shell marks each connection its own window made as it hands it over, and the server takes a request on such a
connection for the desktop owner's when the browser says it came from the server's own page. There is no cookie, header
or token for it: every request of a web view leaves from one WebKit process, the web view says which
(`_networkProcessIdentifier`), and the kernel says whether that process, run from the system's own copy, holds the other
end of the connection.

- Another site's page in a frame shares the connections but is not the server's own page, so it is refused.
- A program on this computer that sends the same headers is refused: the connection is its own.
- When WebKit replaces the process, the shell asks for the new one at the next connection.
- `_networkProcessIdentifier` is not a public API. On a macOS without it the shell says so and does not start.

## Trying it on your own data

```sh
node scripts/try-rust-shell.mjs --dry-run   # what would run
node scripts/try-rust-shell.mjs             # quit the desktop app first
```

The script runs this checkout's builds on your data folder (`OMB_DATA_DIR`, or `~/.openmausbot`). It refuses while
another OpenMyBot has the folder open or the port is taken, and names the build command for whatever is not built.
Before the shell starts, the folder's top-level `.json` files are copied to `backups/try-rust-shell-<time>` inside it.
Quitting the shell (Cmd+Q), or stopping the script, stops the shell and its server; open the desktop app again to go back.

- The server is this checkout's, not the installed app's: starting it is the same step as updating the app.
  Routines due at start run, and idle threads are archived, as at any start.
- The app's bundled tools (`OMB_RESOURCES_PATH`: browser engine, DuckDB, Android tools) are not handed over; the
  server falls back as it does when run from source.
- Everything under "What it does not do yet" applies to your own data too.

## Saved keys

The desktop app keeps pasted keys in `credentials.bin` in its own folder, encrypted by Electron's `safeStorage`
(`v10`: AES-128-CBC under a PBKDF2-SHA1 key derived from a password in the login keychain). The shell opens that file
when it starts and hands the server the same variables the app does. It writes the file only when a key is saved or
removed in its window, in the same format, so the desktop app opens what the shell wrote.

- The keychain item is `<folder name> Safe Storage`, account `<folder name> Key`: the folder is named after the app,
  as Electron names both. macOS lets the program that made the item read it without asking; this shell is another
  program, so the first read of the app's item asks for the login password, and a rebuilt binary asks again unless it
  is signed with the same identity each time.
- No `credentials.bin` is an empty store and the keychain is not touched. A file that cannot be opened (the keychain
  refused, another key, not the app's format) is reported on standard error and to the server as unreadable, never as
  empty: MCP sign-ins sealed by the app stay locked instead of being kept in plain text beside them.
- The file is read once. A key changed in the desktop app reaches this shell's server at the next start.
- Saving or removing a key in this window (`window.ogb.setCredential`) follows the desktop app's order: the store is
  written first (a temporary file, mode 0600, renamed over it), then the server is asked to use the key and told it is
  kept outside its settings file (`PUT /api/config?secretStorage=external` with the owner capability). When the server
  refuses, the store is put back as it was, or removed when it did not exist. Every other key in the store is kept.
- A store that could not be opened at start is never written: saving is refused, since a write would replace every key
  in it with one.
- A Mac where the desktop app never saved anything has no keychain item for the store, and the shell does not make one:
  a first key is refused there.
- A refused save reaches the page worded as the desktop app's (`Error invoking remote method 'credential:set': …`),
  which is how the page tells a key the provider rejected from another failure.
- The cloud computer sign-in is read from the store, and what the server hands over later (a new sign-in, a renewed
  one, or none after signing out) is written to it the same way a key is, so it is there at the next start in the shell
  and in the desktop app. A sign-in the store could not take is answered as not kept; the reason goes to standard error,
  the sign-in never does.
- A store that was read and holds no key for MCP sign-ins gets one (32 random bytes) before the server starts, as the
  desktop app gives it one, so the server seals sign-ins. When that write fails the server is told to keep no sign-in
  on disk this run. No store is made for the key where there is none: sign-ins are then kept in the owner-only plain
  file, as when the app runs from source.
- A sign-in key, cloud computer sign-in or connected-apps token in the shell's own environment is not passed on.

## Connected apps without a key of your own

The desktop app registers itself with OpenMyBot's connected-apps service and keeps the token in the same store. The
shell hands the server that service's address and the app's token, so connected apps work here as they do in the app.

- The address is `OMB_COMPOSIO_BROKER_URL` from the shell's environment, or the service's own
  (`https://mcp.mausbot.com`): https, or http on this computer, with no credentials, query or fragment.
  `OMB_COMPOSIO_BROKER=off` hands over nothing.
- The shell registers nothing. A store with no token from the desktop app gives the server the address alone, and
  connected apps without a key of your own then report the service as unavailable.
- A token that the service no longer takes is not replaced here; the desktop app does that at its next start.

## Secrets from a paired phone

A paired phone seals a secret to a key the desktop app made and keeps in the store. The shell hands the server the
private half over the private channel, right after the owner capability, as the app does; the server checks the key
before it trusts it. When the server has opened a phone's secret and asks for it to be kept, the shell saves it as it
saves a key from its own window (see Saved keys) and answers whether it was kept.

- A retry of a save that went through gets the same answer and nothing is written twice; a retry while the save is
  under way is answered by that save; the same operation with another secret or target is refused. Only the target is
  remembered with an answer, never the secret, and a save that failed can be tried again.
- The shell does not make the key. A store without one hands over none, and the server then tells a phone that secure
  entry is not ready on this computer.

## This computer

A bot works on this Mac through CuaDriver (`/Applications/CuaDriver.app`), the same separate program the desktop app
attaches to when it runs from source. CuaDriver is running when its socket in `~/Library/Caches/cua-driver` accepts a
connection. The shell looks when it starts and every 15 seconds after, and tells the server each time the answer
changes: a running driver is handed over as This computer (the first time right after the owner capability, so the
server offers it from its first request), a stopped one as "CuaDriver is not running", which a bot that asks for this
computer hears.

- The shell never starts CuaDriver. Opening it brings This computer back within 15 seconds.
- A turn already working on this computer keeps the driver it started with; a driver that stops under it fails that
  turn's next screen call, and the server stops offering This computer within 15 seconds.
- A driver that still accepts connections but no longer answers counts as running.
- Screen Recording and Accessibility belong to CuaDriver, not to this shell.
- The driver is not built into the shell, so a Mac without CuaDriver has no This computer here.

## What it does

1. Starts the server as its child, as the desktop app's server (`OMB_DESKTOP_PARENT=1`), over Node's child channel on
   a socket pair only the two of them hold (`NODE_CHANNEL_FD`, `OMB_DESKTOP_CHANNEL=child`). The first thing written
   to it is the owner capability, 32 random bytes made for this run. From then on the server lets a local program
   change something only when it presents that capability, so a `curl` from a bot's shell is refused where it was
   let through. Then it waits for `/api/health` to answer as OpenMyBot.
2. Makes the window the desktop owner, as the desktop app's window is; see The window is the owner. A session cookie an
   earlier version of the shell left in the web view is removed first, since a session would count before the owner.
3. Loads the UI with a small `window.ogb`, put only in the window's own frame on the server's own pages. A call is
   answered only when the frame that sent it is one of the server's pages.

   | Member | In this shell |
   | --- | --- |
   | `platform`, `getCapabilities` | A Mac with a native title bar; screen preview, dictation and local computer control reported as unavailable. |
   | `confirm(message)` | A native warning with Cancel as the default button; true only for OK. A blank or over-long message is false without a dialog. Without this the page falls back to `window.confirm`, which the web view answers false without showing anything. |
   | `pickFolder(current)` | The system folder picker, opened at `current`; the chosen path, or null. |
   | `openExternal(url)` | Opens an `http` or `https` address without credentials in the default browser; rejects anything else. |
   | `permOpenSettings(pane)` | Opens Privacy & Security at `mic`, `screen`, `speech` or `accessibility`; any other name opens the section itself. |
   | `setCredential(name, value, options)` | Saves or removes a key; see Saved keys. Resolves to the server's settings status, as in the desktop app. |
   | `permStatus`, `permRequestMic`, `speech*`, `screenFrame`, `localControl`, `beginScreenPreviewIntent`, `onCapabilitiesChanged` | Present because the page expects them; they report unknown, false, nothing, or reject. |
4. A link that asks for a new window opens in the default browser when it is an `http` or `https` address without
   credentials, and is refused otherwise.
5. When the window itself lands on a page that is not the server's, the shell loads the UI again. `wry` reports a
   navigation without saying which frame asked, and the UI embeds other sites in frames, so the navigation cannot be
   refused up front; the page load it reports is the window's own.
6. Closing the window, `SIGINT` or `SIGTERM` stops the server (`SIGTERM`, then `SIGKILL` after 10 s), also while a
   dialog is open. When the server
   exits on its own the shell exits with code 1. When the shell is killed outright its end of the private channel
   closes, and the server stops itself as it does on `SIGTERM`.

## What it does not do yet

- The rest of the desktop bridge (`window.ogb`): nothing of a MausBot account, a
  Cloud, an organization or another server. A notification has no picture of its bot.
- Allowing the browser extension to sign in. The desktop app as packaged lets no extension in either: the store has not
  given it an ID yet (`MAUSBOT_PRODUCTION_ID` in `electron/extension-grants.mjs`).
- What the server asks its desktop parent for is named on standard error and left unanswered, apart from the cloud
  computer sign-in store and a phone's secret: the browser pane, the sign-in import from your own browsers.
- No keychain item, and so no store, is made where the desktop app left none.
- What the desktop app tells its server about your MausBot account and your other places (published pages,
  X research, commands from your other places, the app's own listening ports) is not
  told: the shell has none of those, and the server's answer without them is the same as theirs with nothing to offer.
- No registration with the managed connected-apps service, and no phone secret key, is made here: each comes from
  the desktop app's store.
- Phones: no web address of this computer's own for older phone apps (the desktop app's Cloudflare tunnel), which the
  account service has stopped giving out. Settings from before the desktop app had a switch for each way in read as all off.
- A keychain that is busy at launch is not retried, as the desktop app does.
- `mailto:` and `obsidian:` links are refused.
- Its login item is its own: with the desktop app also set to open at login, whichever starts second says the first is open.

## Probing a run

A build with `--features probe` reads `OMB_SHELL_PROBE=<file.js>`, runs that script in every page before its own
scripts, and prints what the script passes to `window.ipc.postMessage` on standard output unless it is a bridge call. The
message `close` closes the window as its close button does. The shipped build has none of this.
