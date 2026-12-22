use std::{
    sync::{Mutex, mpsc::Receiver},
    time::{Duration, Instant},
};

use serde_json::{Map, Value, json};

use crate::channel::Speaker;

pub const REPLIES: &str = "approval-trusted-mode-";
const ANSWER_WAIT: Duration = Duration::from_secs(10);
const SILENT: &str = "The embedded bot server did not answer the approval-mode request";
const STEPS: [(&str, &str); 3] = [
    ("confirm", "confirm-result"),
    ("activate", "activate-result"),
    ("finalize", "finalize-result"),
];

/// Changes a bot's approval level over the server's private channel, the only way it takes Full or Custom. One change
/// at a time, in the steps of electron/approval-trusted-mode.cjs: a raised level whose steps were not all answered is
/// put back to Ask before the page hears that it failed.
pub struct Approvals {
    server: Speaker,
    replies: Mutex<Receiver<Value>>,
    wait: Duration,
}

enum Failed {
    /// The server said no; nothing changed.
    Refused(String),
    /// It may have taken effect.
    Unsure(String),
}

impl Approvals {
    pub fn new(server: Speaker, replies: Receiver<Value>) -> Self {
        Self {
            server,
            replies: Mutex::new(replies),
            wait: ANSWER_WAIT,
        }
    }

    pub fn set(&self, bot: &Value, mode: &Value, options: &Value) -> Result<Value, String> {
        let asked = request(bot, mode, options)?;
        let replies = self.replies.lock().unwrap_or_else(|held| held.into_inner());
        match self.change(&replies, &asked) {
            Ok(bot) => Ok(bot),
            Err(Failed::Refused(why)) => Err(why),
            Err(Failed::Unsure(why)) if !is_raised(&asked) => Err(why),
            Err(Failed::Unsure(why)) => {
                let mut ask = json!({ "botId": asked["botId"], "mode": "ask" });
                for scope in ["threadOnly", "allThreads"] {
                    if asked[scope] == true {
                        ask[scope] = json!(true);
                    }
                }
                if asked["threadOnly"] == true {
                    ask["threadId"] = asked["threadId"].clone();
                }
                Err(match self.change(&replies, &ask) {
                    Ok(_) => why,
                    Err(Failed::Refused(again) | Failed::Unsure(again)) => format!(
                        "{why}; the pending {} selection could not be cleared: {again}",
                        asked["mode"].as_str().unwrap_or_default()
                    ),
                })
            }
        }
    }

    fn change(&self, replies: &Receiver<Value>, asked: &Value) -> Result<Value, Failed> {
        let id = request_id();
        let mut message = asked.clone();
        message["type"] = json!("approval-trusted-mode-set");
        message["requestId"] = json!(id);
        self.server
            .say(&message)
            .map_err(|_| Failed::Refused("The embedded bot server is unavailable".to_owned()))?;
        let result = self.reply(replies, &id, "result")?;
        let raised = is_raised(asked);
        let thread_only = asked["threadOnly"] == true;
        // A raised thread is only prepared here; its commit says what it became.
        let became = if raised && thread_only {
            &asked["mode"]
        } else if asked["threadId"].is_string()
            && (thread_only || !asked["modelSelection"].is_null())
        {
            thread_mode(&result["bot"], &asked["threadId"])
        } else {
            &result["bot"]["approvalMode"]
        };
        if result["bot"]["id"] != asked["botId"] || became != &asked["mode"] {
            return Err(Failed::Unsure(
                "Approval-mode result did not match the request".to_owned(),
            ));
        }
        if !raised {
            return Ok(result["bot"].clone());
        }
        let step = |step: &str| {
            json!({
                "type": format!("{REPLIES}{step}"), "requestId": id,
                "botId": asked["botId"], "mode": asked["mode"],
            })
        };
        let unsent = |_| Failed::Unsure("The embedded bot server is unavailable".to_owned());
        for (say, answer) in STEPS {
            self.server.say(&step(say)).map_err(unsent)?;
            self.reply(replies, &id, answer)?;
        }
        self.server.say(&step("commit")).map_err(unsent)?;
        if !thread_only && asked["allThreads"] != true {
            return Ok(result["bot"].clone());
        }
        let committed =
            self.reply(replies, &id, "commit-result")
                .map_err(|failed| match failed {
                    Failed::Refused(why) | Failed::Unsure(why) => Failed::Unsure(why),
                })?;
        let bot = &committed["bot"];
        let took = if asked["allThreads"] == true {
            bot["approvalMode"] == asked["mode"]
                && bot["tasks"].as_array().is_some_and(|tasks| {
                    tasks
                        .iter()
                        .all(|task| task["approvalMode"] == asked["mode"])
                })
        } else {
            thread_mode(bot, &asked["threadId"]) == &asked["mode"]
        };
        if bot["id"] == asked["botId"] && took {
            Ok(bot.clone())
        } else {
            Err(Failed::Unsure(
                "The thread approval change was not committed".to_owned(),
            ))
        }
    }

    /// The answer to `id` of this kind; late answers to other requests are passed over.
    fn reply(&self, replies: &Receiver<Value>, id: &str, kind: &str) -> Result<Value, Failed> {
        let kind = format!("{REPLIES}{kind}");
        let asked = Instant::now();
        loop {
            let left = self.wait.saturating_sub(asked.elapsed());
            let answer = replies
                .recv_timeout(left)
                .map_err(|_| Failed::Unsure(SILENT.to_owned()))?;
            if answer["requestId"] != id || answer["type"] != kind.as_str() {
                continue;
            }
            return match answer["ok"].as_bool() {
                Some(true) => Ok(answer),
                Some(false) => Err(Failed::Refused(
                    answer["error"]
                        .as_str()
                        .map(str::trim)
                        .filter(|why| !why.is_empty())
                        .unwrap_or("The approval mode could not be enabled")
                        .chars()
                        .take(300)
                        .collect(),
                )),
                None => Err(Failed::Unsure(
                    "invalid trusted approval-mode result".to_owned(),
                )),
            };
        }
    }
}

fn is_raised(asked: &Value) -> bool {
    asked["mode"] == "full" || asked["mode"] == "custom"
}

fn thread_mode<'a>(bot: &'a Value, thread: &Value) -> &'a Value {
    bot["tasks"]
        .as_array()
        .and_then(|tasks| tasks.iter().find(|task| task["threadId"] == *thread))
        .map_or(&Value::Null, |task| &task["approvalMode"])
}

fn is_id(id: &Value) -> bool {
    id.as_str().is_some_and(|id| {
        (1..=120).contains(&id.len())
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

/// A version 4 UUID, the form the server takes.
fn request_id() -> String {
    let mut bytes = [0u8; 16];
    unsafe { libc::arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len()) };
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The page's request in the only shapes the server takes, without its type and id.
fn request(bot: &Value, mode: &Value, options: &Value) -> Result<Value, String> {
    let none = Map::new();
    let options = match options {
        Value::Null => &none,
        Value::Object(options) => options,
        _ => return Err("invalid trusted approval-mode options".to_owned()),
    };
    if !is_id(bot) {
        return Err("invalid bot id for trusted approval mode".to_owned());
    }
    let named = mode.as_str().unwrap_or_default();
    if !["ask", "edits", "auto", "full", "custom"].contains(&named) {
        return Err("invalid trusted approval mode".to_owned());
    }
    let given = |name: &str| options.get(name).filter(|value| !value.is_null());
    let flag = |name: &str| match given(name) {
        None => Ok(false),
        Some(Value::Bool(on)) => Ok(*on),
        Some(_) => Err(format!("invalid {name} for trusted approval mode")),
    };
    let (thread_only, all_threads) = (flag("threadOnly")?, flag("allThreads")?);
    let (acknowledged, refresh) = (flag("acknowledgeLocalAuto")?, flag("refreshPermissions")?);
    let (thread, model, default) = (
        given("threadId"),
        given("modelSelection"),
        given("updateBotDefault"),
    );
    if all_threads
        && (thread.is_some()
            || thread_only
            || model.is_some()
            || default.is_some()
            || named == "custom")
    {
        return Err("invalid all-threads approval selection".to_owned());
    }
    if thread_only && (thread.is_none() || model.is_some() || default.is_some()) {
        return Err("invalid thread-only approval selection".to_owned());
    }
    if let Some(model) = model
        && (named != "ask"
            || !model["instanceId"].is_string()
            || !model["model"].is_string()
            || !default.is_some_and(Value::is_boolean)
            || thread.is_none())
    {
        return Err("invalid confirmed model switch".to_owned());
    }
    if let Some(thread) = thread
        && (!is_id(thread)
            || (!thread_only && !matches!(named, "full" | "custom") && model.is_none()))
    {
        return Err("invalid thread for trusted approval mode".to_owned());
    }
    if refresh && (!thread_only || model.is_some()) {
        return Err("invalid permission refresh".to_owned());
    }
    let mut asked = json!({ "botId": bot, "mode": mode });
    for (name, on) in [
        ("acknowledgeLocalAuto", acknowledged),
        ("threadOnly", thread_only),
        ("allThreads", all_threads),
        ("refreshPermissions", refresh),
    ] {
        if on {
            asked[name] = json!(true);
        }
    }
    if let Some(thread) = thread {
        asked["threadId"] = thread.clone();
    }
    if let (Some(model), Some(default)) = (model, default) {
        asked["modelSelection"] = model.clone();
        asked["updateBotDefault"] = default.clone();
    }
    Ok(asked)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        sync::mpsc,
        thread,
        time::Duration,
    };

    use serde_json::{Value, json};

    use super::{Approvals, request};
    use crate::channel::Channel;

    /// A server that answers each message with what `answer` makes of it, and every message it was sent.
    fn asked(
        answer: impl Fn(&Value) -> Option<Value> + Send + 'static,
        call: (Value, Value, Value),
    ) -> (Result<Value, String>, Vec<Value>) {
        let channel = Channel::open().unwrap();
        let server = channel.other_end();
        let (reply, replies) = mpsc::channel();
        let (heard, all) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(server).lines().map_while(Result::ok) {
                let message: Value = serde_json::from_str(&line).unwrap();
                if let Some(mut answer) = answer(&message) {
                    answer["requestId"] = message["requestId"].clone();
                    let _ = reply.send(
                        json!({ "type": answer["type"], "requestId": "another", "ok": false }),
                    );
                    let _ = reply.send(answer);
                }
                let _ = heard.send(message);
            }
        });
        let mut approvals = Approvals::new(channel.speaker(), replies);
        approvals.wait = Duration::from_millis(300);
        let result = approvals.set(&call.0, &call.1, &call.2);
        thread::sleep(Duration::from_millis(50));
        (result, all.try_iter().collect())
    }

    fn kind(message: &Value) -> &str {
        message["type"]
            .as_str()
            .unwrap()
            .trim_start_matches("approval-trusted-mode-")
    }

    fn kinds(messages: &[Value]) -> Vec<(&str, &str)> {
        messages
            .iter()
            .map(|message| (kind(message), message["mode"].as_str().unwrap()))
            .collect()
    }

    fn agreeable(message: &Value) -> Option<Value> {
        let bot = json!({
            "id": message["botId"], "approvalMode": message["mode"],
            "tasks": [{ "threadId": "t", "approvalMode": message["mode"] }],
        });
        let step = match kind(message) {
            "set" => "result".to_owned(),
            step => format!("{step}-result"),
        };
        Some(json!({ "type": format!("approval-trusted-mode-{step}"), "ok": true, "bot": bot }))
    }

    #[test]
    fn raises_a_bot_in_every_step_and_lowers_it_in_one() {
        let (raised, said) = asked(agreeable, (json!("b"), json!("full"), json!(null)));
        assert_eq!(raised.unwrap()["approvalMode"], "full");
        assert_eq!(
            kinds(&said),
            ["set", "confirm", "activate", "finalize", "commit"].map(|step| (step, "full"))
        );
        let (lowered, said) = asked(agreeable, (json!("b"), json!("ask"), json!({})));
        assert_eq!(lowered.unwrap()["approvalMode"], "ask");
        assert_eq!(kinds(&said), [("set", "ask")]);
        let thread = json!({ "threadId": "t", "threadOnly": true });
        let (raised, said) = asked(agreeable, (json!("b"), json!("full"), thread));
        assert_eq!(raised.unwrap()["tasks"][0]["approvalMode"], "full");
        assert_eq!(said.len(), 5);
    }

    #[test]
    fn a_silent_or_odd_server_never_leaves_a_bot_raised() {
        for step in ["set", "confirm", "activate", "finalize"] {
            let quiet = move |message: &Value| {
                (kind(message) != step || message["mode"] == "ask").then(|| agreeable(message))?
            };
            let (result, said) = asked(quiet, (json!("b"), json!("full"), json!(null)));
            assert!(result.unwrap_err().contains("did not answer"), "{step}");
            assert_eq!(kinds(&said).last(), Some(&("set", "ask")), "{step}");
        }
        let other = |message: &Value| {
            let mut answer = agreeable(message)?;
            if message["mode"] == "full" {
                answer["bot"]["id"] = json!("another");
            }
            Some(answer)
        };
        let (result, said) = asked(other, (json!("b"), json!("full"), json!(null)));
        assert!(result.unwrap_err().contains("did not match"));
        assert_eq!(kinds(&said), [("set", "full"), ("set", "ask")]);
    }

    #[test]
    fn a_refusal_is_told_and_changes_nothing() {
        let refuses = |_: &Value| {
            Some(
                json!({ "type": "approval-trusted-mode-result", "ok": false, "error": " A task runs " }),
            )
        };
        let (result, said) = asked(refuses, (json!("b"), json!("full"), json!(null)));
        assert_eq!(result, Err("A task runs".to_owned()));
        assert_eq!(said.len(), 1);
    }

    #[test]
    fn takes_only_the_shapes_the_server_takes() {
        let model = json!({ "instanceId": "pi", "model": "m" });
        for (mode, options, sound) in [
            ("full", json!({ "threadId": "t" }), true),
            ("auto", json!({ "acknowledgeLocalAuto": true }), true),
            ("full", json!({ "allThreads": true }), true),
            (
                "full",
                json!({ "threadId": "t", "threadOnly": true, "refreshPermissions": true }),
                true,
            ),
            (
                "ask",
                json!({ "threadId": "t", "modelSelection": model, "updateBotDefault": false }),
                true,
            ),
            ("root", json!({}), false),
            ("ask", json!({ "threadId": "t" }), false),
            ("custom", json!({ "allThreads": true }), false),
            ("full", json!({ "threadOnly": true }), false),
            (
                "full",
                json!({ "threadOnly": "yes", "threadId": "t" }),
                false,
            ),
            ("full", json!({ "refreshPermissions": true }), false),
            ("full", json!({ "threadId": "../t" }), false),
            (
                "full",
                json!({ "threadId": "t", "modelSelection": model, "updateBotDefault": true }),
                false,
            ),
            ("full", json!([]), false),
        ] {
            let read = request(&json!("b"), &json!(mode), &options);
            assert_eq!(read.is_ok(), sound, "{mode} {options}");
        }
        assert!(request(&json!("a/b"), &json!("ask"), &json!(null)).is_err());
    }
}
