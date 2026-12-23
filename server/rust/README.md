# `omb-server` (Rust)

The app's server, being moved from Node (`server/index.ts`). **The app does not start it yet**: it runs the Node server until this one answers everything it asks for. It is grown and compared on a copy of a data folder. macOS on Apple silicon is the only target.

```sh
cargo build --release --manifest-path server/rust/Cargo.toml
server/rust/target/release/omb-server --data <copy of a data folder> --port 38821 --pages dist
```

| Route | Status |
|---|---|
| `GET /api/threads/:id/messages` (`limit`, `before`, `around`) | ported, read only |
| `GET /api/bots` (`messages`, `tail`, `open`) and `GET /api/bots/:id` | ported, read only; `threads=page` answers 501 |
| `GET /api/events` (`since`, `Last-Event-ID`, `frames=thread`) | ported: hello, the cursor, the 15-second heartbeat, what changed, and what a returning stream missed. The events so far are `bot`, `thread`, `message.patch` and `notifications.read`. Event sockets and stream tickets answer 501 |
| The app's page and its files (every GET outside `/api/` and `/.well-known/`) | ported |
| `GET /api/threads/:id/messages/:id/image` and `/tool` | ported |
| `GET /api/notifications` | ported |
| `POST /api/attachments` and `/api/files`, `GET` and `DELETE /api/attachments/:name`, `POST` and `GET /api/threads/:id/messages/:id/file`, `POST /api/check-backs/:id/cancel` | ported; the writes only with `--own`. Playing a video or a sound, a folder a message links to and a picture inside a linked file answer 501. No limit on what the folder keeps in all |
| `GET /api/routines` (`since`, `from`, `to`, `thread`) | ported, with each routine's health; `history` answers 501. The run limits are the defaults, whatever `OMB_ROUTINE_*_LIMIT_HOURS` says |
| `POST /api/routines`, `PATCH` and `DELETE /api/routines/:id`, `POST …/run`, `POST /api/routine-runs/:id/cancel`, `…/seen` and `/seen-all`, `GET /api/routines/wake` | ported; the changes only with `--own`. An automation this server does not run (below) can be renamed, turned off and deleted, and answers 501 to the rest |
| `GET` and `POST /api/webhooks`, `PATCH` and `DELETE /api/webhooks/:id`, `POST …/rotate` and `…/test`, `GET …/address` | ported; the changes only with `--own`. A webhook for a room or a cloud computer cannot be made or turned on here: 501 |
| `POST /api/notifications/read-all`, `/clear` (`before`) and `/:id/read` | ported; answered only with `--own` |
| `POST /api/bots/:id/read` | ported; answered only with `--own` |
| `POST /api/bots/:id/active-branch` | ported; answered only with `--own` |
| `POST /api/threads/:id/messages/:id/reactions` | ported where the reaction is only noted; answered only with `--own`. A thumbs up on a bot's message, or a thumbs down on an open card, is an answer a bot must act on: 501, with nothing stored |
| `POST /api/bots/:id/messages` (`text`, `threadId`, `sendId`, `replyToId`, `mentions`, `followUp`) | one Pi turn for a bot with no limits set (below); answered only with `--own`. While it answers, a message goes into the running turn, or waits for its end with `followUp` `queue`, or stops the turn and runs next with `restart`; stop words alone stop it |
| `POST /api/threads/:id/respond`, `/api/bots/:id/respond` and `PATCH /api/bots/:id/cards/:card` | ported: the owner answers a bot's question, declines it or puts it away; answered only with `--own`. Once the turn that asked is over, the answer is their next message. A card that asks to change something (a skill, a routine, a profile) and a card in a room answer 501 |
| `DELETE /api/bots/:id/queue/:queued` and `POST .../steer` | ported: takes a waiting message back, or puts all of the owner's that wait into the running turn; answered only with `--own` |
| `POST /api/bots/:id/interrupt` | ported: stops the turn; answered only with `--own` |
| `POST /api/bots/:id/tasks/:thread` (`messages`, `seen`) | ported: opens another conversation; answered only with `--own` |
| `PATCH /api/bots/:id/tasks/:thread` (`title`, `archivedAt`, `pinned`, `modelSelection` with `updateBotDefault` and `requireAvailableModel`) | ported; answered only with `--own`. A model is one of a Pi engine, whichever engine the conversation ran on before. Any other setting of a conversation answers 501 |
| `POST /api/bots` and `GET /api/bot-defaults` | ported for a Pi bot: name, title, description, department (an existing one) and model (`src/new_bot.rs`); answered only with `--own`. The greeting offers no setup card, which needs tools Pi has not got here. A preset, `settings`, and saved New bot defaults that set more than a model answer 501, as does a signed-in device |
| `PATCH /api/bots/:id` | ported for who a bot is and how it looks: name, title, description, standing instructions, notifications, picture and look, pins, hidden, department (an existing one), folder and a Pi model (`src/bot_edit.rs`); answered only with `--own`. A request naming anything else, such as an approval level, guardrails or tools, answers 501 whole, as does a signed-in device |
| `DELETE /api/bots/:id` | ported: the bot with its conversations, memory, skills, history, routines and webhooks, and out of its rooms; answered only with `--own`. What its conversations made in `task-workspaces` stays, as on the Node server. A bot at work answers 409, where Node stops it first. 501 where a bot may have a computer of its own (Boat, a VPS, a Local VM each), or a conversation has a git worktree. Saved logins shared with the bot alone stay in the Vault, and records that only count it stay as they are |
| `DELETE /api/bots/:id/tasks/:thread` and `POST /api/bots/:id/tasks/delete` (`threadIds`, `scope`) | ported, with what the conversation kept on disk (`src/leftovers.rs`): its logs, notes, Pi sessions, and uploads nothing else names. Files the bot made stay. Answered only with `--own`; one with a git worktree answers 501 |
| `POST /api/bots/:id/tasks` (`select`, `sendId`, `prepare`) | ported: starts a conversation, once per `sendId`; answered only with `--own`. None is made ahead (`prepare` answers null). A title, folder, project or approval level of its own, a signed-in device, and a bot whose `newThreadModel` is not Pi's answer 501 |
| `GET /api/auth/session`, `/api/brand`, `/api/live/call`, `/api/themes/active` | ported for a local program; a signed-in device's session, a brand file and a worn theme answer 501 |
| `PUT` and `PATCH /api/config` | ported for the language, computer name, profile, onboarding, conversations, privacy, prices, the default Pi model, the new-bot effort, the pinned skills and five display switches (`src/settings.rs`); answered only with `--own`. A dated copy is kept first, as the Node server does. A request naming anything else, such as a key, a budget or a rule, answers 501 and saves nothing |
| `GET /api/inbox` and `/count`, `POST /api/inbox/read-all` and `/:id/read`, `/unread`, `/done` | ported (`src/inbox.rs`); the writes answered only with `--own`. Open cards are listed as they are. Which bot handed an ask's work on (`workingFor`) is not told, since the runtime records are not read. A file that cannot be read is never replaced: the inbox answers 500, where Node starts a fresh one |
| `GET /api/config` and `GET /api/instances` | ported for an app that runs Pi alone (`src/pi_app.rs`): only Pi engines are listed, and every feature this server does not have is told as off, whatever `config.json` holds. No AI check (`aiTest`). A cloud server or a managed policy answers 501 |
| `GET /api/published-apps`, `/api/connectors/connected`, `/api/announcements` | answered as empty: an app that runs Pi alone has none of them |
| Every other route | answers 501 naming itself |

- **Who may ask:** a local program, or the owner's own signed-in device by its cookie or bearer token, judged as `resolveRequestAuth` (`server/request-auth.ts`) does without a desktop token. `sessions.json` is read once at start: no session is opened, renewed or ended here, and its last use is not written. It listens on 127.0.0.1 only.
- **Who may not yet:** guests, chat-only devices, email, team and MausBot-copy sign-ins (what they see is narrowed by rules that are not ported), and the desktop's phone link. Each gets 501 and is never taken for the owner.
- **Who owns the folder:** without `--own` nothing in it changes, and it can run beside the Node server. With `--own` it takes `openmausbot-server.lease` by the rules of `electron/data-dir-lease.mjs` (`src/lease.rs`) before it reads anything, so it and a Node server refuse each other, and either takes over from the other's crash. It gives the lease back on SIGTERM and SIGINT, after every write that began is done.
- **How a change goes out:** the roster stays locked while `bots.json` is replaced, memory follows and the events are numbered, so a snapshot's cursor never lies about what it holds. `registry.db`, Node's shadow of `bots.json`, is left alone: a Node server finds it behind and brings it up to date at its next start.
- **What it reads:** `bots.json`, `groups.json` and `section-contexts.json` once at start, `messages.db`, `routines.json` and `webhooks.json` on every request. Message rows go out as stored; no conversation is kept in memory. The JSON files are respelled as `JSON.stringify` would write them (`src/stored.rs`), because one edited by hand or by a script is not. Text somebody wrote is read as `stored::Text`, never as `String`: JavaScript stores half an emoji, which a `String` refuses.
- **What a snapshot does not know yet:** only turns run here are told as working. Rooms are idle, nothing is handed off, and a room's usage is null.
- **Which turns run (`src/admission.rs`):** it refuses a bot the Node server would run sandboxed, holds `threads.maxConcurrentPerBot` by queueing what is past it (unset, nothing is counted), and applies none of the other limits a person can put on a bot, so it lists what `config.json`, the engine, the bot and the conversation may name, and refuses anything else with 501 before storing it. Settings of other engines and of tools it mounts none of are listed and passed over (`UNUSED_CONFIG`). Refused: an approval mode other than full, budgets, switched-off skills, rules for every bot, a safety floor, the bots' sandbox, a bot that works on another computer. Saved logins and secrets (`logins.json.enc`) are opened with `logins-key` and masked by value in everything a turn stores, whoever they are kept to (`src/held.rs`); a Vault it cannot read whole runs no turn. It also refuses a folder with secrets it does not open yet (`member-secrets.json.enc`, `email.json.enc`, `boat-sign-in.json`). A new limit added to the Node server is refused here without a change. It also refuses the app's own commands (`/goal`, `/burst` and the like) and a bot whose memory holds a link. An open card does not stop a message.
- **What `/` and `@` do (`src/commands.rs`):** `/name` names the SKILL.md of one of the bot's or the library's skills, or of the person's own in `~/.agents/skills`; `server/commands-vectors.test.ts` writes what Node says. Unlike Node, it counts anywhere in the message whoever on this computer sent it, and a project's skills are not found. A tagged bot cannot be reached here, so Pi is told to say so.
- **What waits (`src/followups.rs`):** in `chat_followups`, as on the Node server, so either server goes on with it after a restart; a line leaves it in the transaction that makes it part of the conversation. A line another bot or an app queued is left for a Node server. Unlike Node, a message pi took is not sent again when the turn is stopped before pi read it, and a turn that ignores one is not cut short.
- **What a bot asks (`src/questions.rs`):** each question is a card the turn waits on. A tap answers it, and so does what the owner types, once the card has shown for a second and a half. `server/questions-vectors.test.ts` writes how Node reads an answer. What pi asks to confirm is allowed at once, as at full access on the Node server; its two events are not sent.
- **Where `pi` is found (`src/programs.rs`):** on this server's PATH, then the login shell's, asked once at start, then the usual folders. An app opened from Finder has a bare PATH.
- **What a turn stores (`src/tool_text.rs`):** each tool call as a step with what it was given and what came back, and the words between calls as messages of their own, masked by the patterns the gate already uses (`gate/rust/src/redact.rs`). `server/tool-summary-vectors.test.ts` writes what Node keeps, and `cargo test` compares.
- **Tool limits (`src/limits.rs`):** a tool selection and guardrails are enforced inside Pi by the extension the Node server loads, so every turn loads it (`--pi-extension`), with the same rules and flags. Nothing is sent to Pi until the extension has written that it applied them; rules it cannot read stop Pi from starting. Unlike Node, which refuses invalid rules before storing the message, the message is stored and the turn fails. Pi may ask the owner (`ask_user`) unless the selection leaves it out.
- **A conversation with no session (`src/history.rs`):** the newest lines go before the person's words, cut as the Node server cuts them. A teammate's line keeps the note saying it is not the person's instruction, and no text inside a line can open a note (`src/notes.rs`). The Node server's runtime records are not read, so a teammate's result reads as no longer retained and a request as untraced. A summary the conversation was compacted to goes first and stands for what it covers; none is made here. What answers another line quotes it, and a routine's report is dated (`src/replies.rs`, `src/notes.rs`). Lines from another app are not ported, so such a conversation is refused.
- **What Pi is told (`src/prompt.rs`):** the bot's name, title and description, its standing instructions, About me, how to keep its memory with its file tools, how to talk with the person, `MEMORY.md` and the index of its topic notes, in the words the Node server uses. The time leads each message, without what people call the zone. This server only reads memory. `server/prompt-vectors.test.ts` writes what Node says, and `cargo test` compares. Topic names are ordered by their lowercase spelling, not by Node's locale order.
- **Which skills Pi is told of (`src/skills.rs`):** the bot's own, then the library's (assigned, for every bot, or its department's), checked by hash as the Node server checks them; `server/skills-vectors.test.ts` writes what Node lists. A learned skill cannot be changed here, so Pi is told to keep a correction in a topic note instead. A bot's copy of a skill on all bots is always listed as given, not learned. Not listed: skills brought in from other AI apps, linked folders, skills a project ships, and saved workflows while the library is off.
- **What Pi is told for its department (`src/team.rs`):** the instructions the person wrote for it and the same accepted team notes Node picks, told as read-only. `server/team-vectors.test.ts` writes what Node says.
- **Automations (`src/routines.rs`, `src/runner.rs`, `src/schedule.rs`):** with `--own`, one task starts what is due, once, interval, daily and cron alike, and brings its last words to the chat it reports to. Left as they are, with a warning in the list, for the Node server to run: one with a script or checks, a room's goal, one on another computer, for several bots, for the daily brief, limited to drafts or waiting for a usage limit, and one whose bot does not run on Pi. A failed run starts once more whatever the failure; Node tells usage limits and sign-outs apart. The occurrence ledger is not written: the Node server makes it again from the runs.
- **Bots calling each other (`src/agents.rs`, `src/teammates.rs`, `src/board.rs`, `src/envelope.rs`):** Pi starts `omb-server agents` as an MCP server for each turn; it passes calls on with a secret made for that turn. Handed work is kept in the Node server's `runtime.db`, in its records, so either server goes on with what the other left. A question a teammate ends on goes to the bot that asked it, never to a card. Not ported: work in a room, files passed along, a Chief's level passed down, one answer shared by two askers, the stall and expiry clocks.
- **The app's tools a bot has (`src/agents.rs`):** `list_bots`, `coordinate_bots`, `assignment_status`, `attach_file`, `session_search`, `trigger`, `trigger_info`, `delete_trigger` and `check_back`. A bot sets up only its own automations, and only in a turn the owner's own words started. Search has no team notes. Pi writes memory into its files itself.
- **Outside events (`src/webhooks.rs`):** with `--own`, webhooks come in on the port after the app's (`OMB_WEBHOOK_PORT`), which answers nothing else. The public address, the Unix socket and a bot's own API of the Node server are not ported.
- **What a turn here lacks, next to Node's:** Of the app's tools Pi gets only those `src/agents.rs` runs, and it is not told the rules that name the others. No recall or file notes. A tool step has no parsed target line. No digest, live progress line, usage ledger, event or native log, memory note or checkpoint is written. An engine that stops answering is ended only by Stop.
- **What reaches Pi:** its environment is a short list (`src/engine.rs`) and what the engine's own entry sets, never the rest of the server's. It uses the agent folder the Node server made for the instance.
- **What it refuses at start:** a folder in another data format than 2 (`data-format.json`: format 3 keeps conversations elsewhere), a folder with `messages-<id>.json` files from before `messages.db`, with conversations made ahead (`prepared-threads.json`), or with department people, defaults or coordination. Open an older folder with the Node server once first: it brings the records up to date.

With a signed-in cookie the app opens on this server alone: the bots, their faces and the conversations show, and what asks for an unported route stays empty.

## Comparing with the Node server

With both running on the same copy:

```sh
node scripts/server-parity.mjs --data <the copy> --node <port> --rust <port>
```

`--tokens` adds signed-in requests and `--pages` the app's files. It compares status, content type and body byte for byte, and names what it leaves out (`leftOut`). A route counts as ported when this finds no difference.

## One turn, as Node runs it

```sh
node scripts/turn-record.ts --out turn.json
```

It starts the Node server on a throwaway folder with a fake pi (with `--rust <binary>`, sends the message to `omb-server` on that folder instead), sends one message, and writes down the answer, the events a window hears, the changed files and database rows, and what pi was started with and told. Ids and times are numbered or blanked, so two runs write the same bytes. Step 1 below is done when both write the same file. It leaves out what belongs to a process and not to the turn: `UNCOMPARED` names those files.

## What is left

17 of about 700 routes answer, and only the plain Pi turn above runs. The app cannot start this server until the third step below is done, and nothing is saved by starting it sooner: Node's 200 MB of loaded code goes only when Node does.

Lines are what `esbuild` bundles from an entry point, other modules it imports included, so each figure is the most a step can need, and each holds the one before it.

| Step | Done when | Lines of TypeScript behind it |
|---|---|---|
| 1. One turn of one engine: add a line to a conversation, start Pi, stream its answer, stop it, survive a restart | the same message to both servers on two copies leaves the same rows, files and events | 100,250 (`store.ts`, `coordinator.ts`, `drivers/pi.ts`) |
| 2. The other engines in use, Codex and Claude, with approvals and hand-offs between bots | the same for each | 136,425 (with `drivers/codex.ts`, `drivers/claude.ts`) |
| 3. What works without anyone looking: routines, webhooks, the browser, the phone link, memory and skills | the app runs on this server alone for a day | about 305,000 |
| 4. The app starts this server; `server/` and the bundled Node are deleted | no Node process runs while the app is open | |

Left out of step 3 unless somebody asks: engines nobody here uses, the Cloud and VPS homes, connected apps, teams and licences, and live calls, about 107,000 of the 412,125 lines `server/index.ts` reaches.

**In what order inside a step:** a write goes in only with the route that uses it, and a route counts as ported when the same requests to both servers differ in nothing that is not named. A route that needs what is missing answers 501 before it stores anything.
