use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use hyper::body::Incoming;
use hyper::header::{RANGE, SET_COOKIE, UPGRADE};
use hyper::{Method, Request, StatusCode};
use omb_gate::json::{cut_at, is_js_space};
use rusqlite::Connection;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::access::Gate;
use crate::agents;
use crate::apps::{self, Apps};
use crate::asides::Sides;
use crate::automations::{self, Runs};
use crate::backup::Backups;
use crate::board::Board;
use crate::bot_edit;
use crate::browser::{self, Browser};
use crate::check_work::Checks;
use crate::events::{Events, Form};
use crate::fields::Fields;
use crate::goals::Goals;
use crate::inbox::{self, Marked};
use crate::jobs;
use crate::leftovers::{self, Leftovers};
use crate::mcp;
use crate::media::Links;
use crate::memory::{Edit, Look, Memory};
use crate::messages::{Error, Messages, Page, Place, Reaction};
use crate::missed_rules;
use crate::new_bot;
use crate::notifications;
use crate::pages::Pages;
use crate::pi_app;
use crate::put_back::Folders;
use crate::reactions;
use crate::reply::{self, Reply};
use crate::roster::{Bot, ModelPick, Roster, Selection, ThreadEdit, UNTITLED};
use crate::routines::unported;
use crate::runner::{Automation, Runner};
use crate::sessions::now;
use crate::settings;
use crate::skills_page;
use crate::startup;
use crate::stored::Text;
use crate::tidy::Tidying;
use crate::turns::Turns;
use crate::voice::Voice;
use crate::waits::Waits;
use crate::way::Ways;
use crate::webhooks::{Webhook, Webhooks};
use crate::work::Work;

const DEFAULT_PAGE: usize = 50;
const PAGE_MAX: f64 = 200.0;
const BODY_MAX: usize = 1_000_000;
const DELETE_MAX: usize = 500;

pub struct Server {
    pub gate: Gate,
    pub data: PathBuf,
    pub environment: String,
    pub pi_extension: Option<PathBuf>,
    pub mcp_gate: Option<PathBuf>,
    pub events: Events,
    pub last_reaction: AtomicU64,
    pub pages: Pages,
    pub roster: RwLock<Roster>,
    pub messages: Messages,
    pub turns: Turns,
    /// Held while a stored widget or page is read and changed.
    pub cards: Mutex<()>,
    /// Held while the record of files that go between bots is read and changed.
    pub passing: Mutex<()>,
    /// Held while a bot stops or continues what it handed on.
    pub handing: Mutex<()>,
    /// Held while a bot changes its own notes.
    pub noting: Mutex<()>,
    pub tidying: Tidying,
    pub waits: Waits,
    pub apps: Apps,
    pub browser: Browser,
    pub runner: Runner,
    pub webhooks: Webhooks,
    pub goals: Goals,
    pub sides: Sides,
    pub ways: Ways,
    pub backups: Backups,
    pub preflight: crate::preflight::Preflight,
    pub checks: Checks,
    pub folders: Folders,
    pub voice: Voice,
    pub media: Links,
    pub memory: Memory,
    pub board: Board,
    pub work: Work,
    pub port: u16,
}

impl Server {
    pub async fn answer(self: Arc<Self>, request: Request<Incoming>) -> Reply {
        let Ok(url) = Url::parse("http://localhost").and_then(|base| {
            base.join(
                request
                    .uri()
                    .path_and_query()
                    .map_or("/", |path| path.as_str()),
            )
        }) else {
            return reply::error(StatusCode::BAD_REQUEST, "invalid request URL");
        };
        let public = !url.path().starts_with("/api/") && !url.path().starts_with("/.well-known/");
        if request.method() == Method::GET && public {
            let headers = request.headers().clone();
            let read = move || self.pages.answer(url.path(), &headers);
            let read = tokio::task::spawn_blocking(read).await;
            return read
                .expect("a reading task neither panics nor is cancelled")
                .unwrap_or_else(|error| {
                    eprintln!("omb-server: reading the app's page: {error}");
                    reply::error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "could not read the app's page",
                    )
                });
        }
        if request.method() == Method::POST && [agents::PATH, browser::PATH].contains(&url.path()) {
            return self.answer_tool(request).await;
        }
        if url.path().starts_with(apps::FILES) {
            let (asked, _) = request.into_parts();
            let read = move || self.page_file(&asked.method, url.path(), &asked.headers);
            return tokio::task::spawn_blocking(read)
                .await
                .expect("a reading task neither panics nor is cancelled");
        }
        let allowed = match self.gate.judge(request.method(), request.headers()) {
            Ok(allowed) => allowed,
            Err(refusal) => return refusal.reply(),
        };
        if browser::answers(url.path()) {
            if allowed.until.is_some() {
                let why = "a bot's browser on a signed-in device is not ported to omb-server";
                return reply::error(StatusCode::NOT_IMPLEMENTED, why);
            }
            return self.browser_panel(request).await;
        }
        let stream = request.method() == Method::GET && url.path() == "/api/events";
        let mut reply = if stream {
            let asked = Asked(&url);
            if asked.raw("ticket").is_some_and(|ticket| !ticket.is_empty())
                || request.headers().contains_key(UPGRADE)
            {
                return reply::error(
                    StatusCode::NOT_IMPLEMENTED,
                    "stream tickets and event sockets are not ported to omb-server",
                );
            }
            let since = asked.raw("since");
            let form = match asked.raw("frames").as_deref() {
                Some("thread") => Form::Thread,
                _ => Form::Whole,
            };
            self.events
                .open(request.headers(), since.as_deref(), form, allowed.until)
        } else {
            self.route(request, url, allowed.session, allowed.window)
                .await
        };
        if let Some(cookie) = allowed.cookie {
            let cookie = cookie
                .parse()
                .expect("a cookie that came in a header fits one");
            reply.headers_mut().insert(SET_COOKIE, cookie);
        }
        reply
    }

    /// A bot's own call, which the secret of its running turn lets in and nothing else does.
    async fn answer_tool(self: Arc<Self>, request: Request<Incoming>) -> Reply {
        let browser = request.uri().path() == browser::PATH;
        let token = request.headers().get(agents::HEADER);
        let token = token
            .and_then(|token| token.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        if self.turns.asker(&token).is_none() {
            let why = "this turn is over, so its tools are closed";
            return reply::error(StatusCode::UNAUTHORIZED, why);
        }
        let call = match body(request).await {
            Ok(call) => call,
            Err(refused) => return refused.reply(agents::PATH),
        };
        let done = tokio::task::spawn_blocking(move || match browser {
            true => self.browser_tool(&token, &call),
            false => self.tool(&token, &call),
        })
        .await;
        match done.expect("a tool neither panics nor is cancelled") {
            Some(done) => reply::json(StatusCode::OK, &done),
            None => reply::error(
                StatusCode::UNAUTHORIZED,
                "this turn is over, so its tools are closed",
            ),
        }
    }

    pub(crate) fn roster(&self) -> RwLockReadGuard<'_, Roster> {
        self.roster.read().unwrap_or_else(PoisonError::into_inner)
    }

    async fn route(
        self: Arc<Self>,
        request: Request<Incoming>,
        url: Url,
        viewer: Option<String>,
        from_window: bool,
    ) -> Reply {
        let session = viewer.is_some();
        let method = request.method().clone();
        if method == Method::POST && ["/api/attachments", "/api/files"].contains(&url.path()) {
            if !self.messages.owned() {
                return Refused::Failed(Error::NotOwned).reply(url.path());
            }
            let asked = Asked(&url);
            let (name, id) = (asked.raw("name"), asked.raw("uploadId"));
            let picture = url.path() == "/api/attachments";
            return self.upload(request, name, id, picture).await;
        }
        if let Some(change) = Change::of(&method, &url) {
            let companion = request.headers().get("x-openmausbot-companion");
            let pinned = session || companion.is_some_and(|mark| mark == "1");
            let body = match body(request).await {
                Ok(body) => body,
                Err(refused) => return refused.reply(url.path()),
            };
            let changed = move || {
                match &change {
                    Change::OpenFile(thread, id) if body["media"] == true => {
                        self.media_link(thread, id, &body, viewer.as_deref())
                    }
                    _ => self.changed(&change, &body, pinned, from_window),
                }
                .unwrap_or_else(|refused| refused.reply(url.path()))
            };
            return tokio::task::spawn_blocking(changed)
                .await
                .expect("a writing task neither panics nor is cancelled");
        }
        if let Some(route) = Route::of(&method, url.path()) {
            if let Route::WebhookAddress(_) = route
                && session
            {
                return reply::error(
                    StatusCode::NOT_IMPLEMENTED,
                    "a signed-in device's automations are not ported to omb-server",
                );
            }
            let own_files = match &route {
                Route::Memory(_, look) => *look != Look::Capacity,
                Route::Changes(_) | Route::ChangedFile(_) => true,
                Route::Way(_) | Route::Work => true,
                Route::Learned | Route::McpServers | Route::Prompt(_) => true,
                _ => false,
            };
            if own_files && session {
                return reply::error(
                    StatusCode::NOT_IMPLEMENTED,
                    "this is not ported to omb-server for a signed-in device",
                );
            }
            if let Route::Job(thread) = route {
                let held = match jobs::Asked::read(thread, |name| Asked(&url).raw(name)) {
                    Ok(asked) => self.held_job(asked).await,
                    Err(refused) => Err(refused),
                };
                return held.unwrap_or_else(|refused| refused.reply(url.path()));
            }
            if let Route::ShownPicture(thread, id) = &route
                && let Some(link) = Asked(&url).raw("media")
            {
                let (thread, id) = (thread.clone(), id.clone());
                let range = request.headers().get(RANGE).cloned();
                let play = move || {
                    let range = range.as_ref().and_then(|range| range.to_str().ok());
                    self.play(&thread, &id, &link, viewer.as_deref(), range)
                        .unwrap_or_else(|refused| refused.reply(url.path()))
                };
                return tokio::task::spawn_blocking(play)
                    .await
                    .expect("a reading task neither panics nor is cancelled");
            }
            if let Route::Session = route {
                return startup::session(&self.environment, session);
            }
            return tokio::task::spawn_blocking(move || self.read(&route, &url))
                .await
                .expect("a reading task neither panics nor is cancelled");
        }
        let why = format!("{method} {} is not ported to omb-server", url.path());
        eprintln!("omb-server: {why}");
        reply::error(StatusCode::NOT_IMPLEMENTED, &why)
    }

    fn read(&self, route: &Route, url: &Url) -> Reply {
        let asked = Asked(url);
        let answered = match route {
            Route::Bots => self.bots(&asked),
            Route::Bot(id) => self.bot(id, &asked),
            Route::Messages(thread) => self.thread_messages(thread, &asked),
            Route::Changes(thread) => self.changes(thread),
            Route::Way(bot) => self.way_of_working(bot),
            Route::ChangedFile(thread) => {
                self.changed_file(thread, asked.raw("repo"), asked.raw("path"))
            }
            Route::Work => self.work(asked.raw("repo"), asked.raw("checkout")),
            Route::Picture(thread, id) => self.picture(thread, id),
            Route::Output(thread, id) => self.output(thread, id),
            Route::Page(thread, id) => {
                let (rev, origin) = (asked.raw("rev"), asked.raw("origin"));
                self.app_document((thread, id), rev.as_deref(), origin.as_deref())
            }
            Route::PageFile(thread, id) => {
                self.app_download(thread, id, asked.raw("rev").as_deref())
            }
            Route::Notifications => self.notifications(),
            Route::ReadAll => self.change(notifications::read_all),
            Route::ReadOne(id) => self.read_one(id),
            Route::Clear => self.clear(&asked),
            Route::Routines => self.routines(&asked),
            Route::WakeHold => self.wake_hold(),
            Route::Session | Route::Job(_) => unreachable!("answered before the data is read"),
            Route::Brand => Ok(startup::brand(&self.data)),
            Route::LiveCall => Ok(startup::live_call()),
            Route::Theme => Ok(startup::theme(&self.data)),
            Route::Config => Ok(pi_app::config(&self.data, &self.browser)),
            Route::Instances => Ok(pi_app::instances(
                &self.data,
                &self.browser,
                self.messages.owned(),
            )),
            Route::SavedPages => Ok(reply::json(StatusCode::OK, &json!({ "apps": [] }))),
            Route::PublishedApps => Ok(pi_app::published_apps()),
            Route::ConnectedApps => Ok(pi_app::connected_apps()),
            Route::Announcements => Ok(pi_app::announcements()),
            Route::AppTriggers => Ok(pi_app::app_triggers()),
            Route::LimitResets => Ok(pi_app::limit_resets()),
            Route::Storage => Ok(reply::json(StatusCode::OK, &json!({ "storage": null }))),
            Route::TerminalSignIns => Ok(reply::json(StatusCode::OK, &json!({ "requests": [] }))),
            Route::Inbox => inbox::view(&self.data, &self.messages, &self.roster())
                .map(|view| reply::json(StatusCode::OK, &view))
                .map_err(Refused::Failed),
            Route::InboxCount => inbox::view(&self.data, &self.messages, &self.roster())
                .map(|view| reply::json(StatusCode::OK, &json!({ "count": inbox::count(&view) })))
                .map_err(Refused::Failed),
            Route::InboxReadAll => self.inbox_read_all(),
            Route::InboxMark(line, mark) => self.inbox_mark(line, mark),
            Route::BotDefaults => Ok(new_bot::defaults(&self.data, &self.roster().bots)),
            Route::Health => Ok(reply::json(
                StatusCode::OK,
                &serde_json::json!({ "app": "openmausbot", "static": true }),
            )),
            Route::WebhookAddress(id) => self.webhook_address(id),
            Route::Attachment(name) => self.attachment(name),
            Route::ShownPicture(thread, id) => {
                let at = asked.raw("ref").and_then(|at| at.parse().ok());
                match at {
                    Some(at) => self.message_picture(thread, id, at),
                    None => Err(missing("the linked image is unavailable")),
                }
            }
            Route::Search => {
                let limit = asked.raw("limit").filter(|limit| !limit.is_empty());
                let limit = limit.map_or(40.0, |limit| number(&limit).unwrap_or(0.0));
                let thread = asked.raw("threadId").map(|id| id.trim().to_owned());
                let thread = thread.filter(|id| !id.is_empty());
                let words = asked.raw("q").unwrap_or_default();
                self.search(&words, thread.as_deref(), limit.clamp(1.0, 100.0) as usize)
            }
            Route::Skills(bot) => self.bot_skills(bot),
            Route::Skill(bot, name) => self.bot_skill(bot, name),
            Route::McpServers => self.mcp_servers(),
            Route::AppCatalog => Ok(pi_app::app_catalog()),
            Route::Email => Ok(pi_app::email()),
            Route::OrganizationSkills => Ok(reply::json(
                StatusCode::OK,
                &json!({ "organization": null, "skills": [] }),
            )),
            Route::Slack => Ok(reply::json(StatusCode::OK, &json!({ "available": false }))),
            Route::Prompt(bot) => self.prompt_told(bot),
            Route::Library => self.library(),
            Route::LibrarySkill(name) => self.library_skill(name),
            Route::FrequentSkills(bot) => {
                self.frequent_skills(bot, &asked.raw("threadId").unwrap_or_default())
            }
            Route::Memory(bot, look) => {
                let limit = asked.raw("limit").as_deref().and_then(number);
                self.memory_page(bot, look, asked.raw("path"), limit)
            }
            Route::Learned => self.learned(),
            Route::Webhooks => automations::webhooks(&self.data, self.ingress())
                .map(|listing| reply::json(StatusCode::OK, &listing))
                .map_err(Refused::Failed),
        };
        answered.unwrap_or_else(|refused| refused.reply(url.path()))
    }

    fn bots(&self, asked: &Asked) -> Result<Reply, Refused> {
        if asked.raw("threads").as_deref() == Some("page") {
            return Err(Refused::Asked(
                StatusCode::NOT_IMPLEMENTED,
                "threads=page is not ported to omb-server".into(),
            ));
        }
        let roster = self.roster();
        let cursor = self.events.cursor();
        let limit = asked.size("messages")?;
        let tail = asked.size("tail")?;
        let open = asked.raw("open").unwrap_or_default();
        let open: Vec<&str> = open.split(',').collect();
        let bots = roster
            .bots
            .iter()
            .map(|bot| {
                let tail = tail.filter(|_| !open.contains(&bot.id()));
                Ok(bot.with_page(&self.bot_page(bot, limit, tail)?)?)
            })
            .collect::<Result<Vec<_>, Refused>>()?;
        let rooms = roster
            .rooms
            .iter()
            .map(|room| {
                let page = self.newest(room.thread(), limit)?;
                Ok(room.wire(&page, &roster.chief_absent(room))?)
            })
            .collect::<Result<Vec<_>, Refused>>()?;
        let controls = roster
            .bots
            .iter()
            .map(|bot| {
                (
                    bot.id().to_owned(),
                    json!({ "held": false, "helpReason": null }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Snapshot<'a, B, R> {
            cursor: String,
            bots: Vec<B>,
            bot_queued_messages: Value,
            sections: &'a [String],
            department_meta: Value,
            groups: Vec<R>,
            computer_control: serde_json::Map<String, Value>,
            together: Value,
        }
        Ok(reply::json(
            StatusCode::OK,
            &Snapshot {
                cursor,
                bots,
                bot_queued_messages: self.queues()?,
                sections: &roster.sections,
                department_meta: json!({ "members": {}, "coordination": { "enabled": false, "mode": "all" } }),
                groups: rooms,
                computer_control: controls,
                together: json!({ "newBot": true }),
            },
        ))
    }

    fn bot(&self, id: &str, asked: &Asked) -> Result<Reply, Refused> {
        let roster = self.roster();
        let bot = roster.bot(id).ok_or(missing("no such bot"))?;
        let page = self.bot_page(bot, asked.size("messages")?, None)?;
        Ok(reply::json(
            StatusCode::OK,
            &One {
                bot: bot.with_page(&page)?,
            },
        ))
    }

    /// Holding the roster to the end keeps the files, what a snapshot says and the order of the events in step.
    fn changed(
        self: &Arc<Self>,
        change: &Change,
        body: &Value,
        pinned: bool,
        from_window: bool,
    ) -> Result<Reply, Refused> {
        if !self.messages.owned() {
            return Err(Refused::Failed(Error::NotOwned));
        }
        match change {
            Change::Send(bot) => return self.send(bot, body, pinned),
            Change::Page { bot, message, rpc } => return self.app_asks(bot, message, *rpc, body),
            Change::SteerQueued(bot, queued) => {
                return self.steer_queued(bot, queued, body, pinned);
            }
            Change::Fork(..)
            | Change::SideQuestion
            | Change::Progress
            | Change::Explain
            | Change::TellReply
            | Change::PutBack(_)
            | Change::ContinueAfterLimit
            | Change::ReadOut
            | Change::Way(_)
            | Change::OrderBots
            | Change::OrderSections
                if pinned =>
            {
                let why = "a signed-in device cannot do this on omb-server yet";
                return Err(Refused::Asked(StatusCode::NOT_IMPLEMENTED, why.into()));
            }
            Change::Fork(bot, thread) => return self.fork(bot, thread, body),
            Change::SideQuestion => return self.side_question(body),
            Change::Progress => return self.progress(body),
            Change::Explain => return self.explain_change(body),
            Change::TellReply => return self.explain_reply(body),
            Change::PutBack(thread) => return self.put_back(thread, body),
            Change::ReadOut => return self.read_out(body),
            Change::Way(bot) => return self.draw_way(bot, body),
            Change::SuggestReply => return self.suggest_reply(body),
            Change::RefreshModels(id) => {
                if !pi_app::is_pi(&self.data, id) {
                    return Err(Refused::Asked(
                        StatusCode::NOT_FOUND,
                        "unknown instance".into(),
                    ));
                }
                pi_app::refresh_models(&self.data, id)
                    .map_err(|why| Refused::Asked(StatusCode::BAD_GATEWAY, why))?;
                return Ok(pi_app::instances(&self.data, &self.browser, true));
            }
            Change::DropSide(id) => return Ok(self.drop_side(id)),
            Change::Noted => return Ok(reply::json(StatusCode::OK, &json!({ "ok": true }))),
            Change::OrderBots => return self.order_bots(body),
            Change::OrderSections => return self.order_sections(body),
            Change::SayAgain(bot, id) => return self.say_again(bot, id, body, pinned),
            Change::StartFresh(bot) => {
                let thread = asked_thread(&self.roster(), bot, body, pinned)?;
                return self.start_fresh(bot, &thread);
            }
            Change::Compact(bot) => {
                let thread = asked_thread(&self.roster(), bot, body, pinned)?;
                return self.compact(bot, &thread);
            }
            Change::Context(bot) => {
                let thread = asked_thread(&self.roster(), bot, body, pinned)?;
                let body = json!({ "threadId": thread, "breakdown": null });
                return Ok(reply::json(StatusCode::OK, &body));
            }
            Change::Undo(thread) => return self.undo_card(thread, body),
            Change::Respond(thread) => return self.respond(thread, body),
            Change::RespondIn(bot) => {
                let thread = asked_thread(&self.roster(), bot, body, pinned)?;
                return self.respond(&thread, body);
            }
            _ => {}
        }
        if let Change::Automation(_) | Change::Webhook(_) = change
            && pinned
        {
            let why = "a signed-in device's automations are not ported to omb-server";
            return Err(Refused::Asked(StatusCode::NOT_IMPLEMENTED, why.into()));
        }
        if let Change::Automation(change) = change {
            let view = self.view_of(&self.roster());
            return self.change_automation(&view, change, body);
        }
        match change {
            Change::Mcp(_) if pinned => {
                let why = "MCP servers on a signed-in device are not ported to omb-server";
                return Err(Refused::Asked(StatusCode::NOT_IMPLEMENTED, why.into()));
            }
            Change::Mcp(edit) => return self.edit_mcp(edit, body),
            Change::Skills(..) | Change::LibrarySkill(_) if pinned => {
                let why = "skills on a signed-in device are not ported to omb-server";
                return Err(Refused::Asked(StatusCode::NOT_IMPLEMENTED, why.into()));
            }
            Change::Skills(bot, edit) => return self.edit_skills(bot, edit, body),
            Change::LibrarySkill(name) => return self.edit_library(name, body),
            Change::Memory(..) | Change::Unlearn(_) if pinned => {
                let why = "a bot's memory on a signed-in device is not ported to omb-server";
                return Err(Refused::Asked(StatusCode::NOT_IMPLEMENTED, why.into()));
            }
            Change::Memory(bot, edit) => return self.edit_memory(bot, edit, body),
            Change::Unlearn(id) => return self.unlearn(id),
            Change::StopHandoff(thread, id) => return self.stop_handoff(thread, id),
            Change::DropAttachment(name) => return self.drop_attachment(name),
            Change::OpenFile(thread, id) => return self.message_file(thread, id, body),
            Change::ContinueAfterLimit => return self.continue_after_limit(body),
            Change::CancelCheckBack(id) => {
                let gone = missing("That check-back already ran or was cancelled.");
                return match self.cancel_check_back(id)? {
                    true => Ok(reply::json(StatusCode::OK, &json!({ "ok": true }))),
                    false => Err(gone),
                };
            }
            _ => {}
        }
        if let Change::Interrupt(bot) = change {
            let thread = asked_thread(&self.roster(), bot, body, pinned)?;
            let stopped = self.interrupt(&thread, body.get("turnId").and_then(Value::as_str));
            let waited = self.stop_waiting(&thread);
            return Ok(match waited {
                true => reply::json(StatusCode::OK, &json!({ "ok": true })),
                false => stopped,
            });
        }
        if let Change::Webhook(change) = change {
            return self.change_webhook(change, body);
        }
        let mut roster = self.roster.write().unwrap_or_else(PoisonError::into_inner);
        match change {
            Change::Page { .. }
            | Change::Undo(_)
            | Change::DropAttachment(_)
            | Change::Memory(..)
            | Change::Skills(..)
            | Change::LibrarySkill(_)
            | Change::Mcp(_)
            | Change::Unlearn(_)
            | Change::StopHandoff(..)
            | Change::OpenFile(..)
            | Change::CancelCheckBack(_)
            | Change::ContinueAfterLimit
            | Change::Interrupt(_)
            | Change::Webhook(_)
            | Change::Automation(_)
            | Change::Send(_)
            | Change::SayAgain(..)
            | Change::StartFresh(_)
            | Change::Compact(_)
            | Change::Context(_)
            | Change::Fork(..)
            | Change::SideQuestion
            | Change::Progress
            | Change::Explain
            | Change::TellReply
            | Change::PutBack(_)
            | Change::ReadOut
            | Change::Way(_)
            | Change::SuggestReply
            | Change::RefreshModels(_)
            | Change::DropSide(_)
            | Change::Noted
            | Change::OrderBots
            | Change::OrderSections
            | Change::SteerQueued(..)
            | Change::Respond(_)
            | Change::RespondIn(_) => unreachable!("answered above"),
            Change::PutAwayCard(bot, card) => {
                let thread = asked_thread(&roster, bot, body, pinned)?;
                self.put_away_card(&thread, card, body)
            }
            Change::CancelQueued(bot, queued) => {
                let thread = asked_thread(&roster, bot, body, pinned)?;
                self.cancel_queued(bot, &thread, queued)
            }
            Change::Read(bot) => {
                let thread = asked_thread(&roster, bot, body, pinned)?;
                self.mark_read(&mut roster, bot, &thread, body)
            }
            Change::Branch(bot) => {
                let thread = asked_thread(&roster, bot, body, pinned)?;
                if self.turns.is_running(&thread) {
                    return Err(Refused::Asked(
                        StatusCode::CONFLICT,
                        "wait for the answer before going to another branch".into(),
                    ));
                }
                self.go_to_branch(&mut roster, bot, &thread, body)
            }
            Change::NewThread(_) if pinned => Err(Refused::Asked(
                StatusCode::NOT_IMPLEMENTED,
                "a signed-in device's new conversation is not ported to omb-server".into(),
            )),
            Change::NewThread(bot) => self.new_thread(&mut roster, bot, body),
            Change::OpenThread {
                bot,
                thread,
                messages,
                seen,
            } => self.open_thread(&mut roster, (bot, thread), messages.as_deref(), *seen),
            Change::SaveSettings if pinned => Err(Refused::Asked(
                StatusCode::NOT_IMPLEMENTED,
                "a signed-in device's settings are not ported to omb-server".into(),
            )),
            Change::SaveSettings => self.save_settings(body),
            Change::NewBot if pinned => Err(Refused::Asked(
                StatusCode::NOT_IMPLEMENTED,
                "a signed-in device's new bot is not ported to omb-server".into(),
            )),
            Change::NewBot => self.new_bot(&mut roster, body),
            Change::EditBot(_) if pinned => Err(Refused::Asked(
                StatusCode::NOT_IMPLEMENTED,
                "a signed-in device's change of a bot is not ported to omb-server".into(),
            )),
            Change::EditBot(bot) => self.edit_bot(&mut roster, bot, body, from_window),
            Change::DeleteBot(_) if pinned => Err(Refused::Asked(
                StatusCode::NOT_IMPLEMENTED,
                "a signed-in device's deletion of a bot is not ported to omb-server".into(),
            )),
            Change::DeleteBot(bot) => self.delete_bot(&mut roster, bot),
            Change::DeleteThread(bot, thread) => self.delete_thread(&mut roster, bot, thread),
            Change::DeleteThreads(bot) => self.delete_threads(&mut roster, bot, body),
            Change::EditThread(bot, thread) => self.edit_thread(&mut roster, bot, thread, body),
            Change::React(thread, message) => self.react(&roster, thread, message, body),
        }
    }

    fn order_bots(&self, body: &Value) -> Result<Reply, Refused> {
        let wrong = |why: String| Refused::Asked(StatusCode::BAD_REQUEST, why);
        let why = "botIds must be a non-empty array of distinct bot ids";
        let ids = words(&body["botIds"]).ok_or_else(|| wrong(why.into()))?;
        let mut roster = self.held_roster();
        if let Some(id) = ids.iter().find(|id| roster.bot(id).is_none()) {
            return Err(wrong(format!("unknown bot: {id}")));
        }
        if !roster.reorder_bots(&self.data, &ids)? {
            return Err(wrong(why.into()));
        }
        let ids: Vec<&str> = roster.bots.iter().map(Bot::id).collect();
        self.events
            .tell(&json!({ "kind": "bots.order", "botIds": ids }));
        Ok(reply::json(StatusCode::OK, &json!({ "botIds": ids })))
    }

    fn order_sections(&self, body: &Value) -> Result<Reply, Refused> {
        let wrong = |why: String| Refused::Asked(StatusCode::BAD_REQUEST, why);
        let why = "sections must be a non-empty array of distinct department names";
        let names = words(&body["sections"]).ok_or_else(|| wrong(why.into()))?;
        let mut roster = self.held_roster();
        let known = |name: &&&str| !roster.sections.iter().any(|one| one == **name);
        if let Some(name) = names.iter().find(known) {
            return Err(wrong(format!("unknown department: {name}")));
        }
        let before = roster.sections.clone();
        if !roster.reorder_sections(&self.data, &names, body["first"] == true)? {
            return Err(wrong(why.into()));
        }
        let sections = &roster.sections;
        if *sections != before {
            self.events
                .tell(&json!({ "kind": "sections", "sections": sections }));
        }
        Ok(reply::json(
            StatusCode::OK,
            &json!({ "sections": sections }),
        ))
    }

    pub(crate) fn tell_thread(&self, bot: &Bot, thread: &str) -> Result<(), Error> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Partial<B> {
            kind: &'static str,
            bot: B,
            tasks_partial: bool,
        }
        let part = Partial {
            kind: "bot",
            bot: bot.wire(Some(thread))?,
            tasks_partial: true,
        };
        let whole = || {
            Ok::<_, Error>(Whole {
                kind: "bot",
                bot: bot.wire(None)?,
            })
        };
        self.events.tell_thread(&part, whole)
    }

    /// The owner starts a conversation (server/routes/tasks.ts). None is made ahead of the first message, which the Node
    /// server also answers where it starts no engine early.
    fn new_thread(&self, roster: &mut Roster, id: &str, body: &Value) -> Result<Reply, Refused> {
        let refused = |status, why: &str| Err(Refused::Asked(status, why.to_owned()));
        let Some(asked) = body.as_object() else {
            return refused(StatusCode::BAD_REQUEST, "body must be a JSON object");
        };
        let known = ["prepare", "select", "sendId"];
        if let Some(other) = asked.keys().find(|name| !known.contains(&name.as_str())) {
            let why = format!("a new conversation's {other} is not ported to omb-server");
            return refused(StatusCode::NOT_IMPLEMENTED, &why);
        }
        if let Some(prepare) = asked.get("prepare") {
            if *prepare != true || body["select"] != false {
                let why = "prepare takes select false and no cwd or approvalMode";
                return refused(StatusCode::BAD_REQUEST, why);
            }
            return Ok(reply::json(StatusCode::OK, &json!({ "prepared": null })));
        }
        let open = match asked.get("select") {
            None => true,
            Some(Value::Bool(open)) => *open,
            Some(_) => return refused(StatusCode::BAD_REQUEST, "select must be a boolean"),
        };
        let bot = roster.bot(id).ok_or(missing("no such bot"))?;
        let record = bot.record().map_err(Refused::Failed)?;
        if record.get("approvalGrant").is_some() {
            let why = "a bot whose approval level is being confirmed is not ported to omb-server";
            return refused(StatusCode::NOT_IMPLEMENTED, why);
        }
        if let Some(picked) = record.get("newThreadModel")
            && !self.runs_pi(&picked["instanceId"])
        {
            let why =
                "the model picked for new conversations is not Pi's, which omb-server does not run";
            return refused(StatusCode::NOT_IMPLEMENTED, why);
        }
        let key = match asked.get("sendId") {
            None => None,
            Some(Value::String(send)) if client_made(send) => Some(creation_key(id, send)),
            Some(_) => {
                let why = "sendId must be a client-generated id";
                return refused(StatusCode::BAD_REQUEST, why);
            }
        };
        let made = key.as_deref().map(|key| bot.made_by(key)).transpose();
        let made = made.map_err(Refused::Failed)?.flatten();
        let (status, thread) = match made {
            Some(thread) => (StatusCode::OK, thread),
            None => {
                let thread = roster
                    .add_thread(&self.data, id, key.as_deref(), open)
                    .map_err(Refused::Failed)?;
                (StatusCode::CREATED, thread)
            }
        };
        let bot = roster.bot(id).expect("a change keeps the bot");
        if status == StatusCode::CREATED {
            self.tell_bot(bot)?;
        }
        Ok(self.with_thread(status, bot, &thread)?)
    }

    pub(crate) fn tell_bot(&self, bot: &Bot) -> Result<(), Error> {
        let page = self.newest(bot.thread(), Some(DEFAULT_PAGE))?;
        self.events.tell(&Whole {
            kind: "bot",
            bot: bot.with_page(&page)?,
        });
        Ok(())
    }

    /// The bot with its open conversation's newest page, and the conversation the change was about.
    pub(crate) fn with_thread(
        &self,
        status: StatusCode,
        bot: &Bot,
        thread: &str,
    ) -> Result<Reply, Error> {
        let page = self.newest(bot.thread(), Some(DEFAULT_PAGE))?;
        let task = bot.wire_thread(thread)?;
        Ok(reply::json(
            status,
            &json!({ "bot": bot.with_page(&page)?, "task": task }),
        ))
    }

    /// The owner opens another conversation of the bot; `seen` false when the page showed it by itself.
    fn open_thread(
        &self,
        roster: &mut Roster,
        (id, thread): (&str, &str),
        messages: Option<&str>,
        seen: bool,
    ) -> Result<Reply, Refused> {
        let bot = roster.bot(id).ok_or(missing("no such bot"))?;
        let limit = messages
            .map(|raw| {
                page_size(raw).ok_or(Refused::Asked(
                    StatusCode::BAD_REQUEST,
                    "messages must be a non-negative whole number".into(),
                ))
            })
            .transpose()?;
        bot.has(thread).ok_or(missing("no such task"))?;
        roster.open_thread(&self.data, id, thread)?;
        let bot = roster.bot(id).expect("a change keeps the bot");
        self.tell_bot(bot)?;
        if seen {
            self.read_lines(thread);
            self.read_notices(thread)?;
        }
        if messages == Some("0") {
            let bot = bot.wire(None)?;
            return Ok(reply::json(StatusCode::OK, &One { bot }));
        }
        let page = self.newest(thread, limit)?;
        let bot = bot.with_page(&page)?;
        Ok(reply::json(StatusCode::OK, &One { bot }))
    }

    fn edit_thread(
        &self,
        roster: &mut Roster,
        id: &str,
        thread: &str,
        body: &Value,
    ) -> Result<Reply, Refused> {
        let refused = |status, why: &str| Refused::Asked(status, why.to_owned());
        let wrong = |why: &str| refused(StatusCode::BAD_REQUEST, why);
        let asked = body
            .as_object()
            .ok_or(wrong("body must be a JSON object"))?;
        let found = roster.bot(id).and_then(|bot| bot.has(thread));
        found.ok_or(missing("no such task"))?;
        let mut edit = ThreadEdit::default();
        for (name, value) in asked {
            match name.as_str() {
                "title" => {
                    let title = value.as_str().ok_or(wrong("title must be a string"))?;
                    let title = cut_at(title.trim_matches(is_js_space), 80).to_string();
                    let title = Some(title).filter(|title| !title.is_empty());
                    edit.title = Some(title.unwrap_or_else(|| UNTITLED[0].into()));
                }
                "archivedAt" => {
                    edit.archived = Some(match value {
                        Value::Null => None,
                        Value::Number(at) if at.as_f64().is_some_and(|at| at >= 0.0) => {
                            Some(at.clone())
                        }
                        _ => {
                            let why = "archivedAt must be a timestamp, or null to unarchive";
                            return Err(wrong(why));
                        }
                    });
                }
                "pinned" => {
                    let pinned = value.as_bool().ok_or(wrong("pinned must be a boolean"))?;
                    edit.pinned = Some(pinned);
                }
                "modelSelection" => {
                    let running = self.turns.is_running(thread);
                    let bot = roster.bot(id).expect("it was just found");
                    edit.model = Some(self.picked_model(bot, thread, body, running)?);
                }
                "updateBotDefault" | "requireAvailableModel" => {
                    if !value.is_boolean() {
                        return Err(wrong(&format!("{name} must be a boolean")));
                    }
                    if value == true && !asked.contains_key("modelSelection") {
                        return Err(wrong(&format!("{name} requires modelSelection")));
                    }
                }
                other => {
                    let why =
                        format!("changing a conversation's {other} is not ported to omb-server");
                    return Err(refused(StatusCode::NOT_IMPLEMENTED, &why));
                }
            }
        }
        roster.edit_thread(&self.data, id, thread, &edit)?;
        let bot = roster.bot(id).expect("a change keeps the bot");
        if edit.model.is_some() {
            self.events.tell(&Whole {
                kind: "bot",
                bot: bot.wire(None)?,
            });
        } else {
            self.tell_thread(bot, thread)?;
        }
        Ok(self.with_thread(StatusCode::OK, bot, thread)?)
    }

    pub(crate) fn save_settings(&self, body: &Value) -> Result<Reply, Refused> {
        let refused = |(status, why)| Refused::Asked(status, why);
        pi_app::told(&self.data, &self.browser).map_err(refused)?;
        settings::save(&self.data, body).map_err(refused)?;
        if body.get("automaticRecovery").is_some() {
            self.backups.forget();
        }
        let told = pi_app::told(&self.data, &self.browser).map_err(refused)?;
        let mut event = json!({ "kind": "config" });
        let members = event.as_object_mut().expect("it was just made");
        members.extend(
            told.as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.clone())),
        );
        self.events.tell(&event);
        Ok(reply::json(StatusCode::OK, &told))
    }

    /// The owner makes a bot (server/routes/bots-create.ts), which the app then gives the rest of its profile.
    fn new_bot(&self, roster: &mut Roster, body: &Value) -> Result<Reply, Refused> {
        let refused = |status, why: &str| Refused::Asked(status, why.to_owned());
        let wrong = |why: &str| refused(StatusCode::BAD_REQUEST, why);
        let asked = body.as_object().ok_or(wrong("bot must be a JSON object"))?;
        let defaults = match asked.get("useDefaults") {
            Some(Value::Bool(false)) => None,
            None | Some(Value::Bool(true)) => new_bot::saved_model(&self.data)
                .map_err(|why| Refused::Asked(StatusCode::NOT_IMPLEMENTED, why))?,
            Some(_) => return Err(wrong("useDefaults must be true or false")),
        };
        let profile = new_bot::read(&roster.sections, asked)
            .map_err(|(status, why)| Refused::Asked(status, why))?;
        let listed = match asked.get("requireAvailableModel") {
            None => false,
            Some(Value::Bool(on))
                if !on || defaults.is_some() || asked.contains_key("modelSelection") =>
            {
                *on
            }
            Some(Value::Bool(_)) => {
                return Err(wrong("requireAvailableModel requires modelSelection"));
            }
            Some(_) => return Err(wrong("requireAvailableModel must be true or false")),
        };
        let selection = if asked.contains_key("modelSelection") {
            let selection = Self::named_model(body)?;
            self.runs(&selection, listed)?;
            Some(selection)
        } else {
            defaults.or_else(|| new_bot::first_model(&self.data))
        };
        let selection = selection.map(|selection| new_bot::with_effort(&self.data, selection));
        if roster.bots.len() >= new_bot::MOST {
            return Err(refused(StatusCode::CONFLICT, &new_bot::full()));
        }
        let (id, greeting) = roster.add_bot(&self.data, &profile, selection)?;
        if let Err(error) = bot_edit::mirror_soul(&self.data, &id, "") {
            eprintln!("omb-server: SOUL.md of {id} was not written: {error}");
        }
        let bot = roster.bot(&id).expect("it was just made");
        self.tell_bot(bot)?;
        let stored = self.messages.append(bot.thread(), &greeting)?;
        self.said(bot.thread(), &stored);
        let page = self.messages.whole(bot.thread())?;
        let bot = bot.with_page(&page)?;
        Ok(reply::json(StatusCode::CREATED, &One { bot }))
    }

    pub(crate) fn edit_bot(
        self: &Arc<Self>,
        roster: &mut Roster,
        id: &str,
        body: &Value,
        from_window: bool,
    ) -> Result<Reply, Refused> {
        let refused = |status, why: &str| Refused::Asked(status, why.to_owned());
        let wrong = |why: &str| refused(StatusCode::BAD_REQUEST, why);
        let asked = body
            .as_object()
            .ok_or(wrong("body must be a JSON object"))?;
        let bot = roster.bot(id).ok_or(missing("no such bot"))?;
        let before = bot.record()?;
        let patch = bot_edit::read(&self.data, &roster.sections, &before, asked)
            .map_err(|(status, why)| Refused::Asked(status, why))?;
        for name in ["requireAvailableModel", "keepThreadModels"] {
            match asked.get(name) {
                Some(Value::Bool(on)) if *on && !asked.contains_key("modelSelection") => {
                    let verb = if name == "keepThreadModels" {
                        "goes with"
                    } else {
                        "requires"
                    };
                    return Err(wrong(&format!("{name} {verb} modelSelection")));
                }
                None | Some(Value::Bool(_)) => {}
                Some(_) => return Err(wrong(&format!("{name} must be true or false"))),
            }
        }
        if let Some(checker) = asked
            .get("checkWork")
            .and_then(|check| check["checker"].as_str())
            && (checker == id || roster.bot(checker).is_none())
        {
            return Err(wrong("checkWork.checker must be another bot"));
        }
        let model = if asked.contains_key("modelSelection") {
            Some(self.new_default(roster, id, body, &before)?)
        } else if asked.contains_key("threadId") {
            return Err(wrong("threadId goes with modelSelection"));
        } else {
            None
        };
        // Which department a bot is in decides whom it reaches, and any program here can ask while a bot runs one.
        let section = |of: &Value| of.as_str().unwrap_or_default().trim().to_owned();
        if let Some(to) = asked.get("section")
            && section(to) != section(&before["section"])
            && self.turns.any()
        {
            let why = "A bot is working right now, so this change has to wait. Try again once every bot is idle.";
            return Err(refused(StatusCode::CONFLICT, why));
        }
        if asked.contains_key("toolGuardrails") {
            let next = patch
                .iter()
                .find(|(name, _)| *name == "toolGuardrails")
                .and_then(|(_, value)| value.as_ref());
            if omb_gate::guardrails::tool_guardrails_widens(before.get("toolGuardrails"), next)
                && !from_window
            {
                if self.gate.window.is_some() {
                    let why = "Changing or removing enforced tool guardrails has to come from the desktop app.";
                    return Err(refused(StatusCode::FORBIDDEN, why));
                }
                if self.turns.any() {
                    let why = "A bot is working right now, so this change has to come from the desktop app or a paired device. Try again once every bot is idle.";
                    return Err(refused(StatusCode::CONFLICT, why));
                }
                eprintln!(
                    "omb-server: bot {id}: toolGuardrails loosened through the local API with no desktop window"
                );
            }
        }
        let of = |record: &Value| {
            let on = record["browser"] != false && record["computer"] != "off";
            (on, record["browserProfile"].clone())
        };
        let mut wanted = before.clone();
        for (name, value) in &patch {
            wanted[*name] = value.clone().unwrap_or_default();
        }
        let browser_changes = of(&before) != of(&wanted);
        if browser_changes && self.turns.works(id) {
            let why = "stop this bot's turn before changing its browser";
            return Err(refused(StatusCode::CONFLICT, why));
        }
        if patch.is_empty() && model.is_none() {
            return Ok(reply::json(
                StatusCode::OK,
                &One {
                    bot: bot.wire(None)?,
                },
            ));
        }
        roster.edit_bot(&self.data, id, &patch, model.as_ref())?;
        if model.is_some() {
            self.runner.look();
        }
        let bot = roster.bot(id).expect("a change keeps the bot");
        if browser_changes {
            let (server, record) = (self.clone(), bot.record()?);
            tokio::task::spawn_blocking(move || server.browser.changed(&server.data, &record));
        }
        if let Some(soul) = asked.get("soul").and_then(Value::as_str)
            && let Err(error) = bot_edit::mirror_soul(&self.data, id, soul)
        {
            eprintln!("omb-server: SOUL.md of {id} was not written: {error}");
        }
        if let Err(error) = bot_edit::record(&self.data, id, &before, &bot.record()?) {
            eprintln!("omb-server: the history of {id} was not written: {error}");
        }
        let bot = bot.wire(None)?;
        self.events.tell(&Whole {
            kind: "bot",
            bot: &bot,
        });
        Ok(reply::json(StatusCode::OK, &One { bot }))
    }

    /// The bot's own new model, and the conversation asked from when it is to follow that model.
    fn new_default(
        &self,
        roster: &Roster,
        id: &str,
        body: &Value,
        record: &Value,
    ) -> Result<(Selection, Option<String>), Refused> {
        let refused = |status, why: &str| Refused::Asked(status, why.to_owned());
        let thread = asked_thread(roster, id, body, false)?;
        let bot = roster.bot(id).expect("the caller found the bot");
        if record.get("approvalGrant").is_some() {
            let why = "wait for the approval-level change to finish before changing this setting";
            return Err(refused(StatusCode::CONFLICT, why));
        }
        // Security: these levels are one engine's own, and what the Node server puts in their place is not ported.
        let threads = record["tasks"].as_array().into_iter().flatten();
        let threads = threads.filter_map(|task| task["threadId"].as_str());
        for of in threads.map(Some).chain([None]) {
            if ["edits", "custom"].contains(&bot.level(of)?) {
                let why = "changing the model of a bot at this approval level is not ported to omb-server";
                return Err(refused(StatusCode::NOT_IMPLEMENTED, why));
            }
        }
        let tasks = record["tasks"].as_array().into_iter().flatten();
        let own = tasks
            .into_iter()
            .any(|task| task["threadId"] == *thread && task.get("modelSelection").is_some());
        let follows = !(own && body["keepThreadModels"] == true);
        let running = follows && self.turns.is_running(&thread);
        let pick = self.picked_model(bot, &thread, body, running)?;
        Ok((pick.selection, follows.then_some(thread)))
    }

    fn delete_thread(
        self: &Arc<Self>,
        roster: &mut Roster,
        id: &str,
        thread: &str,
    ) -> Result<Reply, Refused> {
        let found = roster.bot(id).and_then(|bot| bot.has(thread));
        found.ok_or(missing("no such task"))?;
        if self.turns.is_running(thread) {
            return Err(Refused::Asked(
                StatusCode::CONFLICT,
                "this task is running — stop it first".into(),
            ));
        }
        self.delete(roster, id, &[thread.to_owned()])?;
        let bot = roster.bot(id).expect("a change keeps the bot");
        let page = self.newest(bot.thread(), Some(DEFAULT_PAGE))?;
        let bot = bot.with_page(&page)?;
        Ok(reply::json(StatusCode::OK, &One { bot }))
    }

    /// Many at once (server/routes/bulk-delete.ts).
    fn delete_threads(
        self: &Arc<Self>,
        roster: &mut Roster,
        id: &str,
        body: &Value,
    ) -> Result<Reply, Refused> {
        let wrong = |why: &str| Refused::Asked(StatusCode::BAD_REQUEST, why.to_owned());
        let asked = body
            .as_object()
            .ok_or(wrong("body must be a JSON object"))?;
        let named = asked.get("threadIds").and_then(Value::as_array);
        let named = named.filter(|ids| (1..=DELETE_MAX).contains(&ids.len()));
        let named: Option<Vec<&str>> = named.and_then(|ids| {
            let ids = ids.iter().map(|id| id.as_str().filter(|id| !id.is_empty()));
            ids.collect()
        });
        let named = named.ok_or(wrong(&format!(
            "threadIds must be 1-{DELETE_MAX} thread ids"
        )))?;
        let closed = match asked.get("scope").filter(|scope| !scope.is_null()) {
            None => false,
            Some(scope) if scope == "all" => false,
            Some(scope) if scope == "closed" => true,
            Some(_) => return Err(wrong("scope must be \"all\" or \"closed\"")),
        };
        let bot = roster.bot(id).ok_or(missing("no such bot"))?;
        let (mut gone, mut refused) = (Vec::new(), Vec::new());
        let mut seen = HashSet::new();
        for thread in named.into_iter().filter(|thread| seen.insert(*thread)) {
            let reason = if bot.has(thread).is_none() {
                "not-found"
            } else if self.turns.is_running(thread) {
                "busy"
            } else if closed && !bot.closed(thread)? {
                "not-closed"
            } else {
                gone.push(thread.to_owned());
                continue;
            };
            refused.push(json!({ "threadId": thread, "reason": reason }));
        }
        if !gone.is_empty() {
            self.delete(roster, id, &gone)?;
        }
        let bot = roster.bot(id).expect("a change keeps the bot");
        let page = self.newest(bot.thread(), Some(DEFAULT_PAGE))?;
        let body = json!({ "bot": bot.with_page(&page)?, "deleted": gone, "refused": refused });
        Ok(reply::json(StatusCode::OK, &body))
    }

    /// The bot with everything it kept (`deleteBotWithLifecycle` in server/index.ts).
    fn delete_bot(self: &Arc<Self>, roster: &mut Roster, id: &str) -> Result<Reply, Refused> {
        let refused = |status, why: String| Refused::Asked(status, why);
        let bot = roster.bot(id).ok_or(missing("no such bot"))?;
        let record = bot.record()?;
        if !record["defaultBot"].is_null() {
            let name = record["name"].as_str().unwrap_or_default();
            return Err(refused(StatusCode::CONFLICT, bot_edit::kept_for_good(name)));
        }
        let gone = bot.conversations();
        if gone.iter().any(|thread| self.turns.is_running(thread)) {
            let why = "stop this bot's work before deleting the bot";
            return Err(refused(StatusCode::CONFLICT, why.into()));
        }
        if let Some(why) = leftovers::own_computer(&self.data)? {
            return Err(refused(StatusCode::NOT_IMPLEMENTED, why.into()));
        }
        let left = self.leftovers(&record, &gone)?;
        let rooms = roster.delete_bot(&self.data, id, &self.messages)?;
        self.events
            .tell(&json!({ "kind": "bot.deleted", "botId": id }));
        match self.alone_with_webhooks(|| {
            self.alone_with_book(|| automations::forget_bot(&self.data, id))
        }) {
            Ok((routines, webhooks)) => {
                for routine in routines {
                    self.events
                        .tell(&json!({ "kind": "routine.deleted", "routineId": routine }));
                }
                for webhook in webhooks {
                    self.events
                        .tell(&json!({ "kind": "webhook.deleted", "webhookId": webhook }));
                }
            }
            Err(error) => eprintln!("omb-server: automations of the deleted {id} stayed: {error}"),
        }
        for room in rooms {
            let room = &roster.rooms[room];
            let page = self.newest(room.thread(), Some(DEFAULT_PAGE))?;
            let mut group = room.wire(&page, &roster.chief_absent(room))?;
            for page in ["messages", "hasMore", "activeLeafId"] {
                group.remove(page);
            }
            self.events
                .tell(&json!({ "kind": "group", "group": group }));
        }
        let (server, id) = (self.clone(), id.to_owned());
        tokio::task::spawn_blocking(move || {
            server.memory.forget(&id);
            if let Err(error) = missed_rules::forget(&server.data, &id) {
                eprintln!("omb-server: what {id} was told for good stayed behind: {error}");
            }
            leftovers::remove_bot(&server.data, &id);
            server.forget_work(&gone);
            leftovers::remove(&server.data, &server.messages, &left);
            server.browser.erase(&server.data, &id);
        });
        Ok(reply::json(StatusCode::OK, &json!({ "ok": true })))
    }

    /// Noted while the conversations are still there.
    fn leftovers(&self, record: &Value, gone: &[String]) -> Result<Vec<Leftovers>, Refused> {
        let mut left = Vec::new();
        for thread in gone {
            if leftovers::has_worktree(&self.data, thread)? {
                return Err(Refused::Asked(
                    StatusCode::NOT_IMPLEMENTED,
                    "deleting a conversation with a git worktree is not ported to omb-server"
                        .into(),
                ));
            }
            let page = self.messages.whole(thread)?;
            let rows = page.messages.iter().map(|row| row.get());
            left.push(Leftovers::note(&self.data, record, thread, rows));
        }
        Ok(left)
    }

    fn delete(
        self: &Arc<Self>,
        roster: &mut Roster,
        id: &str,
        gone: &[String],
    ) -> Result<(), Refused> {
        let record = roster.bot(id).expect("the caller found the bot").record()?;
        let left = self.leftovers(&record, gone)?;
        roster.delete_threads(&self.data, id, gone, &self.messages)?;
        let bot = roster.bot(id).expect("a change keeps the bot");
        if record["threadId"] == bot.thread() {
            self.events.tell(&Whole {
                kind: "bot",
                bot: bot.wire(None)?,
            });
        } else {
            self.tell_bot(bot)?;
        }
        let (server, gone) = (self.clone(), gone.to_owned());
        tokio::task::spawn_blocking(move || {
            server.forget_work(&gone);
            leftovers::remove(&server.data, &server.messages, &left);
        });
        Ok(())
    }

    fn runs_pi(&self, instance: &Value) -> bool {
        let instance = instance.as_str().unwrap_or_default();
        pi_app::is_pi(&self.data, instance)
    }

    fn named_model(body: &Value) -> Result<Selection, Refused> {
        let wrong = |why: &str| Refused::Asked(StatusCode::BAD_REQUEST, why.to_owned());
        let asked = body["modelSelection"]
            .as_object()
            .ok_or(wrong("modelSelection must be an object"))?;
        let named = |name: &str| {
            let value = asked.get(name).and_then(Value::as_str).unwrap_or_default();
            let value = value.trim_matches(is_js_space);
            let why = format!("modelSelection.{name} is required");
            Some(value.to_owned())
                .filter(|value| !value.is_empty())
                .ok_or(wrong(&why))
        };
        let (instance_id, model) = (named("instanceId")?, named("model")?);
        if asked.contains_key("variant") {
            return Err(wrong("model variants are not offered by this bot's engine"));
        }
        let effort = match asked.get("effort") {
            None => None,
            Some(Value::String(effort)) if pi_app::is_effort(effort) => Some(effort.clone()),
            Some(other) => {
                let shown = other.as_str().map_or(other.to_string(), str::to_owned);
                return Err(wrong(&format!("effort \"{shown}\" is not recognized")));
            }
        };
        Ok(Selection {
            instance_id,
            model,
            effort,
            variant: None,
        })
    }

    /// Whether Pi runs it, and takes the effort; `listed` where the engine's list must have it too.
    fn runs(&self, selection: &Selection, listed: bool) -> Result<(), Refused> {
        let refused = |status, why: &str| Refused::Asked(status, why.to_owned());
        let wrong = |why: &str| refused(StatusCode::BAD_REQUEST, why);
        let Selection {
            instance_id,
            model,
            effort,
            ..
        } = selection;
        if !self.runs_pi(&instance_id.as_str().into()) {
            let why = "changing to an engine other than Pi is not ported to omb-server";
            return Err(refused(StatusCode::NOT_IMPLEMENTED, why));
        }
        let offer = pi_app::offer(&self.data, instance_id, model);
        if listed && !offer.listed {
            return Err(wrong(&format!(
                "model \"{model}\" is not offered by instance \"{instance_id}\""
            )));
        }
        if let Some(effort) = effort
            && !offer.efforts.contains(effort)
        {
            return Err(wrong(&format!(
                "effort \"{effort}\" is not offered by this bot's engine"
            )));
        }
        Ok(())
    }

    /// A Pi model named by itself, for an automation.
    pub(crate) fn pi_model(&self, body: &Value) -> Result<(), Refused> {
        self.runs(&Self::named_model(body)?, false)
    }

    /// The model a conversation is to run on (`checkedTaskModelSwitch` in server/index.ts): one of a Pi engine, from
    /// whichever engine it ran on.
    fn picked_model(
        &self,
        bot: &Bot,
        thread: &str,
        body: &Value,
        running: bool,
    ) -> Result<ModelPick, Refused> {
        let refused = |status, why: &str| Refused::Asked(status, why.to_owned());
        let wrong = |why: &str| refused(StatusCode::BAD_REQUEST, why);
        let selection = Self::named_model(body)?;
        let default = body["updateBotDefault"] == true;
        let record = bot.record()?;
        if record.get("approvalGrant").is_some() {
            let why = "the bot's approval mode is still being confirmed";
            return Err(refused(StatusCode::CONFLICT, why));
        }
        let task = record["tasks"].as_array().into_iter().flatten();
        let task = task
            .into_iter()
            .find(|task| task["threadId"] == thread)
            .expect("the caller found the conversation");
        let before = task
            .get("modelSelection")
            .unwrap_or(&record["modelSelection"]);
        let changes =
            before["instanceId"] != *selection.instance_id || before["model"] != *selection.model;
        if running && changes {
            let body = json!({
                "error": "the bot is working — stop it before changing models",
                "errorKey": "serverError.model.botBusy",
            });
            return Err(Refused::Told(StatusCode::CONFLICT, body));
        }
        self.runs(&selection, body["requireAvailableModel"] == true)?;
        // Security: these levels are one engine's own, so neither is carried to Pi.
        let levels = [
            Some(bot.level(Some(thread))?),
            default.then(|| bot.level(None)).transpose()?,
        ];
        if levels
            .iter()
            .flatten()
            .any(|level| ["edits", "custom"].contains(level))
        {
            let why =
                "Confirm switching this model with Ask permissions first (resetApprovalToAsk)";
            return Err(wrong(why));
        }
        Ok(ModelPick { selection, default })
    }

    fn read_lines(&self, thread: &str) {
        if let Err(error) = inbox::seen(&self.data, thread) {
            eprintln!("omb-server: the inbox lines of {thread} stay unread: {error}");
        }
    }

    fn read_notices(&self, thread: &str) -> Result<(), Error> {
        let ids = self
            .messages
            .write(|database| notifications::read_thread(database, thread))?;
        if !ids.is_empty() {
            let read = json!({ "kind": "notifications.read", "threadId": thread, "ids": ids });
            self.events.tell(&read);
        }
        Ok(())
    }

    fn inbox_read_all(&self) -> Result<Reply, Refused> {
        self.owned()?;
        let roster = self.roster();
        inbox::mark_all_read(&self.data, &self.messages, &roster)?;
        let view = inbox::view(&self.data, &self.messages, &roster)?;
        Ok(reply::json(StatusCode::OK, &view))
    }

    /// One line read, unread again, or done with (server/routes/inbox.ts). An ask is only ever marked read.
    fn inbox_mark(&self, line: &str, mark: &str) -> Result<Reply, Refused> {
        self.owned()?;
        let refused = |status, why: &str, key: &str| {
            let why = json!({ "error": why, "errorKey": format!("serverError.inbox.{key}") });
            Ok(reply::json(status, &why))
        };
        let unknown = || {
            let why = "That line is not in your inbox.";
            refused(StatusCode::NOT_FOUND, why, "lineMissing")
        };
        let (data, messages, roster) = (&self.data, &self.messages, self.roster());
        if mark == "done" {
            match inbox::mark_done(data, messages, &roster, line)? {
                Marked::Done => {}
                Marked::Unknown => return unknown(),
                Marked::Ask => {
                    let why = "This waits on your answer: answer it, or close it, where it asks.";
                    return refused(StatusCode::CONFLICT, why, "answerRequired");
                }
                Marked::LetGo { thread, automation } => {
                    self.mark(&thread, line, &[("automation", automation)])?;
                }
            }
        } else if !inbox::mark_read(data, messages, &roster, line, mark == "read")? {
            return unknown();
        }
        let view = inbox::view(data, messages, &roster)?;
        Ok(reply::json(StatusCode::OK, &view))
    }

    fn owned(&self) -> Result<(), Error> {
        self.messages.owned().then_some(()).ok_or(Error::NotOwned)
    }

    /// The owner chose another version of the conversation (server/routes/bot-messages.ts).
    fn go_to_branch(
        &self,
        roster: &mut Roster,
        id: &str,
        thread: &str,
        body: &Value,
    ) -> Result<Reply, Refused> {
        let message = match body.get("messageId") {
            Some(Value::String(message)) => message.clone(),
            None | Some(Value::Null) => String::new(),
            Some(other) => other.to_string(),
        };
        let leaf = self.messages.go_to(thread, &message)?;
        let leaf = leaf.ok_or(missing("no such message"))?;
        self.events
            .tell(&json!({ "kind": "thread", "threadId": thread, "activeLeafId": leaf }));
        roster.mark_rewound(&self.data, id, thread)?;
        let bot = roster.bot(id).expect("a change keeps the bot");
        self.tell_thread(bot, thread)?;
        Ok(reply::json(
            StatusCode::OK,
            &json!({ "activeLeafId": leaf }),
        ))
    }

    /// The owner's reaction to a message, where it is only noted (server/reactions.ts). One a bot must act on is
    /// refused before anything is stored.
    fn react(
        &self,
        roster: &Roster,
        thread: &str,
        id: &str,
        body: &Value,
    ) -> Result<Reply, Refused> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Target {
            role: String,
            kind: String,
            text: Option<Text>,
            from: Option<Writer>,
            card: Option<Card>,
            #[serde(default)]
            reactions: Vec<Reaction>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Writer {
            bot_id: String,
        }
        #[derive(Serialize)]
        struct Done<'a> {
            message: &'a RawValue,
            delivery: &'static str,
        }
        let asked = |why: String| Refused::Asked(StatusCode::BAD_REQUEST, why);
        let emoji = body.get("emoji").and_then(Value::as_str);
        let emoji = emoji
            .and_then(reactions::meant)
            .ok_or_else(|| asked(format!("emoji must be one of {}", reactions::all())))?;
        let on = match body.get("on") {
            None => None,
            Some(Value::Bool(on)) => Some(*on),
            Some(_) => return Err(asked("on must be true or false".into())),
        };
        let done = |message: &RawValue, delivery| {
            Ok(reply::json(StatusCode::OK, &Done { message, delivery }))
        };
        let message = self.messages.one(thread, id)?;
        let message = message.ok_or(missing("no such message"))?;
        let target: Target = serde_json::from_str(message.whole.get()).map_err(Error::Json)?;
        let owners = target.reactions.iter().find(|one| one.by == "user");
        let previous: Option<Text> = owners
            .map(|one| serde_json::from_str(one.emoji.get()))
            .transpose()
            .map_err(Error::Json)?;
        let same = previous
            .as_ref()
            .is_some_and(|previous| previous.0 == emoji);
        let sets = on == Some(true) || (on.is_none() && !same);
        if sets == same {
            return done(&message.whole, "none");
        }
        let writer = target.from.as_ref().map(|from| from.bot_id.as_str());
        let heard = target.role == "bot" && roster.hears(thread, writer);
        let open_card = target.card.as_ref().is_some_and(Card::open);
        if sets && heard && (emoji == reactions::YES || (emoji == reactions::NO && open_card)) {
            return Err(Refused::Asked(
                StatusCode::NOT_IMPLEMENTED,
                "that reaction is an answer to the bot, which omb-server does not act on yet"
                    .into(),
            ));
        }
        let mut felt: Vec<Reaction> = target.reactions.clone();
        felt.retain(|one| one.by != "user");
        if sets {
            felt.push(Reaction::of_owner(emoji, self.reaction_time()));
        }
        let message = self.messages.felt(thread, id, &felt)?;
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Patched<'a> {
            kind: &'static str,
            thread_id: &'a str,
            message: &'a RawValue,
        }
        self.events.tell(&Patched {
            kind: "message.patch",
            thread_id: thread,
            message: &message.shown,
        });
        let worded = matches!(target.kind.as_str(), "text" | "widget")
            && target.text.is_some_and(|text| !text.0.trim().is_empty());
        let noted = sets && heard && (emoji != reactions::NO || worded);
        done(&message.whole, if noted { "noted" } else { "none" })
    }

    /// Later than every reaction before it, so each has a time of its own.
    fn reaction_time(&self) -> u64 {
        let now = now() as u64;
        let last = self
            .last_reaction
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
                Some(now.max(last + 1))
            });
        now.max(last.expect("the update always gives a time") + 1)
    }

    /// The owner read a conversation of the bot (server/routes/bot-settings.ts).
    fn mark_read(
        &self,
        roster: &mut Roster,
        id: &str,
        thread: &str,
        body: &Value,
    ) -> Result<Reply, Refused> {
        let bot = roster.bot(id).expect("the caller found the bot");
        let about = bot.has(thread).expect("the caller found the conversation");
        let only_seen = body.get("reason").is_some_and(|reason| reason == "seen");
        let held = about.held_unread.as_deref();
        if only_seen
            && held.is_some_and(|held| self.messages.still_held(thread, held).unwrap_or(true))
        {
            return Ok(reply::json(
                StatusCode::OK,
                &One {
                    bot: bot.wire(None)?,
                },
            ));
        }
        self.read_lines(thread);
        let cursor = self.messages.standing(thread)?;
        let further = cursor.is_some() && about.last_read_message_id != cursor;
        let changed = about.unread || held.is_some() || further;
        if changed {
            roster.mark_read(&self.data, id, thread, cursor.as_deref())?;
            let bot = roster.bot(id).expect("a change keeps the bot");
            self.tell_thread(bot, thread)?;
        }
        self.read_notices(thread)?;
        let bot = roster.bot(id).expect("a change keeps the bot").wire(None)?;
        if changed {
            self.events.tell(&Whole {
                kind: "bot",
                bot: &bot,
            });
        }
        Ok(reply::json(StatusCode::OK, &One { bot }))
    }

    fn bot_page(
        &self,
        bot: &Bot,
        limit: Option<usize>,
        tail: Option<usize>,
    ) -> Result<Page, Error> {
        match (limit, tail) {
            (Some(limit), Some(tail)) if tail < limit => {
                self.messages
                    .held(bot.thread(), tail, limit, bot.read_cursor())
            }
            _ => self.newest(bot.thread(), limit),
        }
    }

    fn newest(&self, thread: &str, limit: Option<usize>) -> Result<Page, Error> {
        match limit {
            None => self.messages.whole(thread),
            Some(limit) => Ok(self
                .messages
                .page(thread, &Place::Newest, limit)?
                .expect("the newest page names no message")),
        }
    }

    fn thread_messages(&self, thread: &str, asked: &Asked) -> Result<Reply, Refused> {
        if !self.roster().has_thread(thread) {
            return Err(missing("no such conversation"));
        }
        let limit = asked.size("limit")?.unwrap_or(DEFAULT_PAGE);
        let given = |name| asked.raw(name).filter(|id| !id.is_empty());
        let place = match (given("before"), given("around")) {
            (Some(_), Some(_)) => {
                return Err(Refused::Asked(
                    StatusCode::BAD_REQUEST,
                    "before and around cannot be combined".into(),
                ));
            }
            (Some(id), None) => Place::Before(id),
            (None, Some(id)) => Place::Around(id),
            (None, None) => Place::Newest,
        };
        let page = self.messages.page(thread, &place, limit)?;
        Ok(reply::json(
            StatusCode::OK,
            &page.ok_or(missing("no such message"))?,
        ))
    }
}

impl Server {
    fn message(&self, thread: &str, id: &str) -> Result<Option<String>, Refused> {
        Ok(self.messages.message(thread, id)?)
    }

    fn picture(&self, thread: &str, id: &str) -> Result<Reply, Refused> {
        #[derive(Deserialize)]
        struct Picture {
            png: Option<String>,
            mime: Option<String>,
        }
        if !self.roster().has_thread(thread) {
            return Err(missing("no such conversation"));
        }
        let none = || missing("no image on that message");
        let message = self.message(thread, id)?.ok_or_else(none)?;
        let picture: Picture = serde_json::from_str(&message).map_err(Error::Json)?;
        let encoded = picture.png.filter(|png| !png.is_empty()).ok_or_else(none)?;
        let bytes = STANDARD.decode(encoded).map_err(|_| none())?;
        let mime = picture.mime.as_deref().unwrap_or("image/png");
        Ok(reply::private(mime, bytes))
    }

    fn output(&self, thread: &str, id: &str) -> Result<Reply, Refused> {
        if !self.roster().has_thread(thread) {
            let body = json!({ "error": "no such conversation", "errorKey": "serverError.chat.missingConversation" });
            return Ok(reply::json(StatusCode::NOT_FOUND, &body));
        }
        let none = || missing("no tool output on that message");
        let message = self.message(thread, id)?.ok_or_else(none)?;
        let message: Fields = serde_json::from_str(&message).map_err(Error::Json)?;
        let tool = message
            .get("tool")
            .filter(|tool| tool.starts_with('{'))
            .ok_or_else(none)?;
        let tool: Fields = serde_json::from_str(tool).map_err(Error::Json)?;
        let output = tool.get("output").ok_or_else(none)?;
        let output: &RawValue = serde_json::from_str(output).map_err(Error::Json)?;
        #[derive(Serialize)]
        struct Output<'a> {
            output: &'a RawValue,
        }
        Ok(reply::json(StatusCode::OK, &Output { output }))
    }

    fn notifications(&self) -> Result<Reply, Refused> {
        let notifications = self.messages.snapshot(notifications::recent)?;
        #[derive(Serialize)]
        struct Feed<N> {
            notifications: Vec<N>,
        }
        Ok(reply::json(StatusCode::OK, &Feed { notifications }))
    }

    fn change(
        &self,
        writing: impl FnOnce(&Connection) -> Result<(), Error>,
    ) -> Result<Reply, Refused> {
        self.messages.write(writing)?;
        Ok(reply::json(StatusCode::OK, &json!({ "ok": true })))
    }

    fn read_one(&self, id: &str) -> Result<Reply, Refused> {
        if self
            .messages
            .write(|database| notifications::read(database, id))?
        {
            return Ok(reply::json(StatusCode::OK, &json!({ "ok": true })));
        }
        let body = json!({ "error": "no such notification", "errorKey": "serverError.notification.missing" });
        Ok(reply::json(StatusCode::NOT_FOUND, &body))
    }

    fn clear(&self, asked: &Asked) -> Result<Reply, Refused> {
        let before = asked
            .raw("before")
            .map(|raw| {
                number(&raw).ok_or(Refused::Asked(
                    StatusCode::BAD_REQUEST,
                    "before must be a time in milliseconds".into(),
                ))
            })
            .transpose()?;
        self.change(|database| notifications::clear(database, before))
    }

    fn routines(&self, asked: &Asked) -> Result<Reply, Refused> {
        let time = |name| asked.raw(name).as_deref().and_then(number);
        let runs = match (
            asked.raw("thread").filter(|id| !id.is_empty()),
            time("since"),
        ) {
            (Some(thread), _) => Runs::In(thread),
            (None, Some(since)) => Runs::Window(since),
            (None, None) => Runs::Between(time("from"), time("to")),
        };
        let view = self.view_of(&self.roster());
        let left_alone = |routine: &Value| unported(routine, &view);
        let history = asked.raw("history");
        let listing = automations::routines(&self.data, &runs, history.as_deref(), &left_alone)?;
        let listing = listing.ok_or(Refused::Asked(
            StatusCode::NOT_IMPLEMENTED,
            "a routine's history is not ported to omb-server".into(),
        ))?;
        Ok(reply::json(StatusCode::OK, &listing))
    }
}

#[derive(Serialize)]
struct One<B> {
    bot: B,
}

#[derive(Serialize)]
struct Whole<B> {
    kind: &'static str,
    bot: B,
}

/// A change that says more in its body.
enum Change {
    /// Takes back what a card in a conversation says was done.
    Undo(String),
    /// A page asks for something, or says what it shows.
    Page {
        bot: String,
        message: String,
        rpc: bool,
    },
    Read(String),
    Branch(String),
    React(String, String),
    Send(String),
    Interrupt(String),
    NewThread(String),
    OpenThread {
        bot: String,
        thread: String,
        messages: Option<String>,
        seen: bool,
    },
    EditThread(String, String),
    /// To a card of a conversation, or of a bot's.
    Respond(String),
    RespondIn(String),
    PutAwayCard(String, String),
    CancelQueued(String, String),
    SteerQueued(String, String),
    DeleteBot(String),
    DeleteThread(String, String),
    DeleteThreads(String),
    EditBot(String),
    NewBot,
    SaveSettings,
    Automation(Automation),
    Webhook(Webhook),
    DropAttachment(String),
    /// One piece of work the conversation handed to another bot.
    StopHandoff(String, String),
    Memory(String, Edit),
    Skills(String, skills_page::Edit),
    LibrarySkill(String),
    Mcp(mcp::Edit),
    /// A fact bots learned about the owner.
    Unlearn(String),
    /// A file a message shows or links to: the path is in the body, so it never is in an address.
    OpenFile(String, String),
    CancelCheckBack(String),
    ContinueAfterLimit,
    /// An earlier message of the owner's, said again.
    SayAgain(String, String),
    StartFresh(String),
    Compact(String),
    /// What fills the context, which Pi does not tell.
    Context(String),
    Fork(String, String),
    SideQuestion,
    Progress,
    Explain,
    TellReply,
    PutBack(String),
    ReadOut,
    Way(String),
    SuggestReply,
    RefreshModels(String),
    DropSide(String),
    OrderBots,
    OrderSections,
    /// What the window tells of itself, which nothing here reads.
    Noted,
}

impl Change {
    fn of(method: &Method, url: &Url) -> Option<Self> {
        let parts: Vec<&str> = url.path().strip_prefix("/api/")?.split('/').collect();
        if method == Method::PATCH
            && let ["bots", bot, "tasks", thread] = parts[..]
        {
            return Some(Self::EditThread(word(bot)?, word(thread)?));
        }
        if method == Method::PATCH
            && let ["bots", bot, "cards", card] = parts[..]
        {
            return Some(Self::PutAwayCard(word(bot)?, word(card)?));
        }
        if [Method::PUT, Method::PATCH].contains(method) && parts[..] == ["config"] {
            return Some(Self::SaveSettings);
        }
        if method == Method::PATCH
            && let ["bots", bot] = parts[..]
        {
            return Some(Self::EditBot(word(bot)?));
        }
        if method == Method::DELETE
            && let ["bots", bot] = parts[..]
        {
            return Some(Self::DeleteBot(word(bot)?));
        }
        if method == Method::DELETE
            && let ["bots", bot, "queue", queued] = parts[..]
        {
            return Some(Self::CancelQueued(word(bot)?, word(queued)?));
        }
        if method == Method::DELETE
            && let ["bots", bot, "tasks", thread] = parts[..]
        {
            return Some(Self::DeleteThread(word(bot)?, word(thread)?));
        }
        match (method.as_str(), &parts[..]) {
            ("POST", ["suggested-reply"]) => return Some(Self::SuggestReply),
            ("POST", ["instances", id, "refresh-models"]) => {
                return word(id).map(Self::RefreshModels);
            }
            ("POST", ["side-question"]) => return Some(Self::SideQuestion),
            ("POST", ["side-question", "progress"]) => return Some(Self::Progress),
            ("POST", ["explain-change"]) => return Some(Self::Explain),
            ("POST", ["explain-reply"]) => return Some(Self::TellReply),
            ("POST", ["threads", thread, "put-back"]) => return word(thread).map(Self::PutBack),
            ("POST", ["read-out"]) => return Some(Self::ReadOut),
            ("POST", ["bots", bot, "way-of-working"]) => return word(bot).map(Self::Way),
            ("DELETE", ["side-question", id]) => return word(id).map(Self::DropSide),
            ("PUT", ["bots", "order"]) => return Some(Self::OrderBots),
            ("PUT", ["sidebar-sections", "order"]) => return Some(Self::OrderSections),
            ("PUT", ["window-prefs"])
            | ("POST", ["presence", "active"] | ["diagnostics", "launch"]) => {
                return Some(Self::Noted);
            }
            ("POST", ["profile", "learned", id, "remove"]) => return word(id).map(Self::Unlearn),
            ("PATCH", ["mcp", "servers", name]) => {
                return word(name).map(mcp::Edit::Change).map(Self::Mcp);
            }
            ("DELETE", ["mcp", "servers", name]) => {
                return word(name).map(mcp::Edit::Remove).map(Self::Mcp);
            }
            ("PATCH", ["skills-library", name]) => return word(name).map(Self::LibrarySkill),
            (_, ["bots", bot, "skills", name]) => {
                let edit = match method.as_str() {
                    "PATCH" => skills_page::Edit::Switch(word(name)?),
                    "DELETE" => skills_page::Edit::Remove(word(name)?),
                    _ => return None,
                };
                return Some(Self::Skills(word(bot)?, edit));
            }
            ("PUT", ["bots", bot, "skills-library"]) => {
                return Some(Self::Skills(word(bot)?, skills_page::Edit::Assign));
            }
            ("DELETE", ["bots", bot, "skills-library", name]) => {
                let edit = skills_page::Edit::Unassign(word(name)?);
                return Some(Self::Skills(word(bot)?, edit));
            }
            (_, ["bots", bot, "memory", rest @ ..]) => {
                let edit = match (method.as_str(), rest) {
                    ("PUT", ["file"]) => Edit::Save,
                    ("DELETE", ["file"]) => {
                        Edit::Delete(Asked(url).raw("path").unwrap_or_default())
                    }
                    ("PUT", ["thread", thread]) => Edit::SaveThread(word(thread)?),
                    ("DELETE", ["thread", thread]) => Edit::DeleteThread(word(thread)?),
                    ("POST", ["journal", id, "revert"]) => Edit::Revert(word(id)?),
                    ("POST", ["tidy"]) => Edit::Tidy,
                    ("POST", ["open"]) => Edit::Open,
                    _ => return None,
                };
                return Some(Self::Memory(word(bot)?, edit));
            }
            ("DELETE", ["attachments", name]) => {
                return Some(Self::DropAttachment((*name).to_owned()));
            }
            ("POST", ["threads", thread, "messages", id, "file"]) => {
                return Some(Self::OpenFile(word(thread)?, word(id)?));
            }
            ("POST", ["threads", thread, "job", id, "stop"]) => {
                return Some(Self::StopHandoff(word(thread)?, word(id)?));
            }
            ("POST", ["limit-resets", "continue"]) => return Some(Self::ContinueAfterLimit),
            ("POST", ["check-backs", id, "cancel"]) => return word(id).map(Self::CancelCheckBack),
            _ => {}
        }
        let automation = match (method.as_str(), &parts[..]) {
            ("POST", ["routines"]) => Some(Automation::New),
            ("PATCH", ["routines", id]) => Some(Automation::Edit(word(id)?)),
            ("DELETE", ["routines", id]) => Some(Automation::Delete(word(id)?)),
            ("POST", ["routines", id, "run"]) => Some(Automation::RunNow(word(id)?)),
            ("POST", ["routine-runs", "seen-all"]) => Some(Automation::AllSeen),
            ("POST", ["routine-runs", id, "cancel"]) => Some(Automation::Cancel(word(id)?)),
            ("POST", ["routine-runs", id, "seen"]) => Some(Automation::Seen(word(id)?)),
            _ => None,
        };
        if automation.is_some() {
            return automation.map(Self::Automation);
        }
        let webhook = match (method.as_str(), &parts[..]) {
            ("POST", ["webhooks"]) => Some(Webhook::New),
            ("PATCH", ["webhooks", id]) => Some(Webhook::Edit(word(id)?)),
            ("DELETE", ["webhooks", id]) => Some(Webhook::Delete(word(id)?)),
            ("POST", ["webhooks", id, "rotate"]) => Some(Webhook::Rotate(word(id)?)),
            ("POST", ["webhooks", id, "test"]) => Some(Webhook::Test(word(id)?)),
            _ => None,
        };
        if webhook.is_some() {
            return webhook.map(Self::Webhook);
        }
        if method != Method::POST {
            return None;
        }
        match parts[..] {
            ["bots"] => Some(Self::NewBot),
            ["bots", bot, "read"] => word(bot).map(Self::Read),
            ["bots", bot, "active-branch"] => word(bot).map(Self::Branch),
            ["bots", bot, "apps", message, asks @ ("rpc" | "context")] => Some(Self::Page {
                bot: word(bot)?,
                message: word(message)?,
                rpc: asks == "rpc",
            }),
            ["bots", bot, "messages"] => word(bot).map(Self::Send),
            ["bots", bot, "messages", id, "edit"] => Some(Self::SayAgain(word(bot)?, word(id)?)),
            ["bots", bot, "start-fresh"] => word(bot).map(Self::StartFresh),
            ["bots", bot, "compact"] => word(bot).map(Self::Compact),
            ["bots", bot, "context"] => word(bot).map(Self::Context),
            ["bots", bot, "interrupt"] => word(bot).map(Self::Interrupt),
            ["bots", bot, "respond"] => word(bot).map(Self::RespondIn),
            ["threads", thread, "undo"] => word(thread).map(Self::Undo),
            ["threads", thread, "respond"] => word(thread).map(Self::Respond),
            ["bots", bot, "queue", queued, "steer"] => {
                Some(Self::SteerQueued(word(bot)?, word(queued)?))
            }
            ["bots", bot, "tasks"] => word(bot).map(Self::NewThread),
            ["bots", bot, "tasks", "delete"] => word(bot).map(Self::DeleteThreads),
            ["bots", bot, "tasks", thread, "forks"] => Some(Self::Fork(word(bot)?, word(thread)?)),
            ["bots", bot, "tasks", thread] => {
                let asked = Asked(url);
                Some(Self::OpenThread {
                    bot: word(bot)?,
                    thread: word(thread)?,
                    messages: asked.raw("messages"),
                    seen: asked.raw("seen").as_deref() != Some("0"),
                })
            }
            ["threads", thread, "messages", id, "reactions"] => {
                Some(Self::React(word(thread)?, word(id)?))
            }
            _ => None,
        }
    }
}

/// The bot's conversation a request means: the one it names, or the open one where that cannot be another.
pub(crate) fn asked_thread(
    roster: &Roster,
    id: &str,
    body: &Value,
    pinned: bool,
) -> Result<String, Refused> {
    let bot = roster.bot(id).ok_or(missing("no such bot"))?;
    let thread = match body.get("threadId") {
        None if pinned && bot.threads().len() > 1 => {
            return Err(Refused::Asked(
                StatusCode::CONFLICT,
                "This bot has more than one thread. Update the OpenMyBot app on this device, then choose a thread and try again.".into(),
            ));
        }
        None => bot.thread().to_owned(),
        Some(asked) => asked.as_str().and_then(word).ok_or(Refused::Asked(
            StatusCode::BAD_REQUEST,
            "threadId must be a task id".into(),
        ))?,
    };
    match bot.has(&thread) {
        Some(_) => Ok(thread),
        None => Err(missing("no such task")),
    }
}

/// What tells whether a card still waits (`liveCardKind` in packages/phone-protocol/src/live-approval.ts).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Card {
    request_id: Option<IgnoredAny>,
    answered: Option<Value>,
    dismissed: Option<bool>,
    expired: Option<bool>,
}

impl Card {
    fn open(&self) -> bool {
        let answered = match &self.answered {
            Some(Value::String(answer)) => !answer.is_empty(),
            Some(Value::Bool(answered)) => *answered,
            other => other.is_some(),
        };
        self.request_id.is_some()
            && !answered
            && self.dismissed != Some(true)
            && self.expired != Some(true)
    }
}

/// The request's JSON, or an empty object when it sends none.
async fn body(request: Request<Incoming>) -> Result<Value, Refused> {
    let refused = |status, why: &str| Refused::Asked(status, why.into());
    let sent = Limited::new(request.into_body(), BODY_MAX).collect().await;
    let sent = sent.map_err(|error| {
        if error.is::<LengthLimitError>() {
            refused(StatusCode::PAYLOAD_TOO_LARGE, "body too large")
        } else {
            refused(StatusCode::BAD_REQUEST, "the request ended early")
        }
    })?;
    let sent = sent.to_bytes();
    if sent.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_str(&String::from_utf8_lossy(&sent))
        .map_err(|_| refused(StatusCode::BAD_REQUEST, "invalid JSON body"))
}

pub(crate) enum Refused {
    Asked(StatusCode, String),
    Told(StatusCode, Value),
    Failed(Error),
}

impl Refused {
    fn reply(self, path: &str) -> Reply {
        match self {
            Self::Asked(status, why) => reply::error(status, &why),
            Self::Told(status, body) => reply::json(status, &body),
            Self::Failed(Error::NotOwned) => reply::error(
                StatusCode::NOT_IMPLEMENTED,
                "this omb-server only reads; start it with --own to change the folder",
            ),
            Self::Failed(error) => {
                eprintln!("omb-server: {path}: {error}");
                reply::error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not use the data folder",
                )
            }
        }
    }
}

impl From<Error> for Refused {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

fn client_made(send: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_-".contains(&byte);
    (16..=80).contains(&send.len()) && send.bytes().all(plain)
}

/// `taskCreationKey` in server/send-idempotency.ts for a program on this computer.
fn creation_key(bot: &str, send: &str) -> String {
    let named = json!([bot, ["loopback", null, null], send]).to_string();
    URL_SAFE_NO_PAD.encode(Sha256::digest(named))
}

pub(crate) fn missing(why: &str) -> Refused {
    Refused::Asked(StatusCode::NOT_FOUND, why.into())
}

/// A list of words, at least one.
fn words(list: &Value) -> Option<Vec<&str>> {
    let list = list.as_array().filter(|list| !list.is_empty())?;
    list.iter().map(Value::as_str).collect()
}

struct Asked<'a>(&'a Url);

impl Asked<'_> {
    fn raw(&self, name: &str) -> Option<String> {
        let mut pairs = self.0.query_pairs();
        pairs
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    }

    fn size(&self, name: &str) -> Result<Option<usize>, Refused> {
        self.raw(name)
            .map(|raw| {
                page_size(&raw).ok_or_else(|| {
                    Refused::Asked(
                        StatusCode::BAD_REQUEST,
                        format!("{name} must be a non-negative whole number"),
                    )
                })
            })
            .transpose()
    }
}

fn word(id: &str) -> Option<String> {
    let kept = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    (!id.is_empty() && id.bytes().all(kept)).then(|| id.to_owned())
}

#[derive(Debug, PartialEq)]
enum Route {
    SavedPages,
    /// A page a message shows, for its frame and as a file.
    Page(String, String),
    PageFile(String, String),
    Bots,
    Bot(String),
    Messages(String),
    /// What the conversation's checkouts changed, and one file's patch.
    Changes(String),
    Way(String),
    ChangedFile(String),
    /// The repositories conversations worked in, or one's branches.
    Work,
    Picture(String, String),
    Output(String, String),
    Notifications,
    Routines,
    WakeHold,
    WebhookAddress(String),
    Memory(String, Look),
    Learned,
    Job(String),
    Storage,
    TerminalSignIns,
    Attachment(String),
    ShownPicture(String, String),
    Webhooks,
    Session,
    Brand,
    LiveCall,
    Theme,
    Config,
    Instances,
    PublishedApps,
    ConnectedApps,
    Announcements,
    AppTriggers,
    LimitResets,
    Inbox,
    InboxCount,
    InboxReadAll,
    InboxMark(String, String),
    Health,
    BotDefaults,
    ReadAll,
    ReadOne(String),
    Clear,
    Search,
    /// The skills `/` offers.
    Skills(String),
    Skill(String, String),
    McpServers,
    AppCatalog,
    Email,
    OrganizationSkills,
    Slack,
    /// What Pi would be told of the bot.
    Prompt(String),
    Library,
    LibrarySkill(String),
    FrequentSkills(String),
}

impl Route {
    fn of(method: &Method, path: &str) -> Option<Self> {
        match *method {
            Method::GET => Self::read(path),
            Method::POST => Self::write(path),
            _ => None,
        }
    }

    fn write(path: &str) -> Option<Self> {
        if path == "/api/inbox/read-all" {
            return Some(Self::InboxReadAll);
        }
        if let Some(line) = path.strip_prefix("/api/inbox/") {
            let (line, mark) = line.split_once('/')?;
            let known = ["read", "unread", "done"].contains(&mark);
            return known.then(|| Some(Self::InboxMark(word(line)?, mark.to_owned())))?;
        }
        match path.strip_prefix("/api/notifications/")? {
            "read-all" => Some(Self::ReadAll),
            "clear" => Some(Self::Clear),
            one => word(one.strip_suffix("/read")?).map(Self::ReadOne),
        }
    }

    fn read(path: &str) -> Option<Self> {
        match path {
            "/api/bots" => return Some(Self::Bots),
            "/api/notifications" => return Some(Self::Notifications),
            "/api/routines" => return Some(Self::Routines),
            "/api/routines/wake" => return Some(Self::WakeHold),
            "/api/webhooks" => return Some(Self::Webhooks),
            "/api/auth/session" => return Some(Self::Session),
            "/api/brand" => return Some(Self::Brand),
            "/api/live/call" => return Some(Self::LiveCall),
            "/api/themes/active" => return Some(Self::Theme),
            "/api/config" => return Some(Self::Config),
            "/api/instances" => return Some(Self::Instances),
            "/api/local-apps" => return Some(Self::SavedPages),
            "/api/published-apps" => return Some(Self::PublishedApps),
            "/api/connectors/connected" => return Some(Self::ConnectedApps),
            "/api/announcements" => return Some(Self::Announcements),
            "/api/app-triggers" => return Some(Self::AppTriggers),
            "/api/limit-resets" => return Some(Self::LimitResets),
            "/api/inbox" => return Some(Self::Inbox),
            "/api/inbox/count" => return Some(Self::InboxCount),
            "/api/search" => return Some(Self::Search),
            "/api/health" => return Some(Self::Health),
            "/api/bot-defaults" => return Some(Self::BotDefaults),
            "/api/diagnostics/storage" => return Some(Self::Storage),
            "/api/auth/cli-login" => return Some(Self::TerminalSignIns),
            "/api/mcp/servers" => return Some(Self::McpServers),
            "/api/connectors/catalog" => return Some(Self::AppCatalog),
            "/api/email" => return Some(Self::Email),
            "/api/org-library/skills" => return Some(Self::OrganizationSkills),
            "/api/skills-library" => return Some(Self::Library),
            "/api/profile/learned" => return Some(Self::Learned),
            "/api/work" => return Some(Self::Work),
            _ => {}
        }
        if let Some(id) = path.strip_prefix("/api/bots/") {
            if let Some(id) = id.strip_suffix("/skills") {
                return word(id).map(Self::Skills);
            }
            if let Some(id) = id.strip_suffix("/system-prompt") {
                return word(id).map(Self::Prompt);
            }
            if id.ends_with("/slack-management") {
                return Some(Self::Slack);
            }
            if let Some((id, name)) = id.split_once("/skills/") {
                return Some(Self::Skill(word(id)?, word(name)?));
            }
            if let Some(id) = id.strip_suffix("/frequent-skills") {
                return word(id).map(Self::FrequentSkills);
            }
            if let Some(id) = id.strip_suffix("/way-of-working") {
                return word(id).map(Self::Way);
            }
            if let Some((id, rest)) = id.split_once("/memory") {
                let look = match rest {
                    "" => Look::Overview,
                    "/capacity" => Look::Capacity,
                    "/file" => Look::File,
                    "/journal" => Look::Journal,
                    "/upkeep" => Look::Upkeep,
                    _ => Look::Thread(word(rest.strip_prefix("/thread/")?)?),
                };
                return Some(Self::Memory(word(id)?, look));
            }
            return word(id).map(Self::Bot);
        }
        if let Some(name) = path.strip_prefix("/api/skills-library/") {
            return word(name).map(Self::LibrarySkill);
        }
        if let Some(name) = path.strip_prefix("/api/attachments/") {
            return Some(Self::Attachment(name.to_owned()));
        }
        if let Some(rest) = path.strip_prefix("/api/webhooks/") {
            return word(rest.strip_suffix("/address")?).map(Self::WebhookAddress);
        }
        let parts: Vec<&str> = path.strip_prefix("/api/threads/")?.split('/').collect();
        match parts[..] {
            [thread, "job"] => word(thread).map(Self::Job),
            [thread, "messages"] => word(thread).map(Self::Messages),
            [thread, "changes"] => word(thread).map(Self::Changes),
            [thread, "changes", "file"] => word(thread).map(Self::ChangedFile),
            [thread, "messages", id, "image"] => Some(Self::Picture(word(thread)?, word(id)?)),
            [thread, "messages", id, "file"] => Some(Self::ShownPicture(word(thread)?, word(id)?)),
            [thread, "messages", id, "app"] => Some(Self::Page(word(thread)?, word(id)?)),
            [thread, "messages", id, "app", "download"] => {
                Some(Self::PageFile(word(thread)?, word(id)?))
            }
            [thread, "messages", id, "tool"] => Some(Self::Output(word(thread)?, word(id)?)),
            _ => None,
        }
    }
}

/// A whole number from 0, at most a page.
fn page_size(raw: &str) -> Option<usize> {
    let size = number(raw)?;
    (size.fract() == 0.0 && size >= 0.0).then(|| size.min(PAGE_MAX) as usize)
}

/// `Number(raw)` in JavaScript, when it is finite.
pub fn number(raw: &str) -> Option<f64> {
    let raw = raw.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let digits = |prefix: [&str; 2], radix| {
        prefix
            .iter()
            .find_map(|prefix| raw.strip_prefix(prefix))
            .filter(|digits| !digits.starts_with('+'))
            .map(|digits| {
                u128::from_str_radix(digits, radix)
                    .ok()
                    .map(|size| size as f64)
            })
    };
    let decimal = |byte| matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-');
    if raw.is_empty() {
        return Some(0.0);
    }
    digits(["0x", "0X"], 16)
        .or_else(|| digits(["0o", "0O"], 8))
        .or_else(|| digits(["0b", "0B"], 2))
        .unwrap_or_else(|| raw.bytes().all(decimal).then(|| raw.parse().ok())?)
        .filter(|number: &f64| number.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retried_request_names_the_conversation_the_node_server_would() {
        let send = "11111111-2222-4333-8444-555555555555";
        assert!(client_made(send));
        assert_eq!(
            creation_key("bot", send),
            "SPVLLpkbiByX6sWMj9lgeY_95UpGYTzhEge2tegHgT8"
        );
        for send in ["short", "has a space in it", "", &"a".repeat(81)] {
            assert!(!client_made(send), "{send}");
        }
    }

    #[test]
    fn what_the_app_asks_of_a_dropped_feature_is_answered() {
        for path in [
            "/api/published-apps",
            "/api/connectors/connected",
            "/api/announcements",
        ] {
            assert!(Route::of(&Method::GET, path).is_some(), "{path}");
            assert!(Route::of(&Method::POST, path).is_none(), "{path}");
        }
    }

    #[test]
    fn a_page_size_reads_as_javascript_reads_a_number() {
        for (raw, size) in [
            ("", Some(0)),
            ("0", Some(0)),
            ("-0", Some(0)),
            (" 7 ", Some(7)),
            ("1e1", Some(10)),
            ("0x10", Some(16)),
            ("0b11", Some(3)),
            ("5.0", Some(5)),
            ("5.", Some(5)),
            ("+5", Some(5)),
            ("201", Some(200)),
            ("1e999", None),
            ("1.5", None),
            ("-1", None),
            ("x", None),
            ("Infinity", None),
            ("nan", None),
            ("1_0", None),
            ("0x", None),
            ("0x+1", None),
            (".", None),
        ] {
            assert_eq!(page_size(raw), size, "{raw:?}");
        }
    }

    #[test]
    fn a_path_names_a_route_only_whole() {
        assert_eq!(Route::of(&Method::GET, "/api/bots"), Some(Route::Bots));
        assert_eq!(
            Route::of(&Method::GET, "/api/bots/a-B_1"),
            Some(Route::Bot("a-B_1".into()))
        );
        assert_eq!(
            Route::of(&Method::GET, "/api/threads/a/messages"),
            Some(Route::Messages("a".into()))
        );
        for path in [
            "/api/bots/",
            "/api/bots/a/threads",
            "/api/threads//messages",
            "/api/threads/a/b/messages",
            "/api/threads/a%20/messages",
            "/api/threads/a/messages/",
        ] {
            assert_eq!(Route::of(&Method::GET, path), None, "{path}");
        }
    }
}
