use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Duration,
};

use serde_json::{Value, json};

use crate::channel::Speaker;

pub const MESSAGE: &str = "openmausbot:browser-pane";
const ANSWER_WAIT: Duration = Duration::from_secs(10);
/// The person may sit at a keychain question for a while.
const IMPORT_WAIT: Duration = Duration::from_secs(180);

type Waiting = Arc<Mutex<HashMap<u64, Sender<Value>>>>;

/// The server's private messages about the bots' browsers. A sign-in is imported from the person's own browser only when
/// their window asks here, never over HTTP, so no bot can start one. This shell shows no browser of a bot as a view of
/// its own, and says so when asked, which has the server run one itself.
pub struct BotsBrowser {
    server: Speaker,
    waiting: Waiting,
    next: AtomicU64,
}

impl BotsBrowser {
    pub fn new(server: Speaker, messages: Receiver<Value>) -> Self {
        let waiting = Waiting::default();
        let (answers, asked) = (server.clone(), waiting.clone());
        thread::spawn(move || {
            for message in messages {
                if let Some(reply) = reply(&message) {
                    let _ = answers.say(&reply);
                } else if let Some(request) = message["req"].as_u64()
                    && let Some(waiting) = asked.lock().unwrap().remove(&request)
                {
                    let _ = waiting.send(message);
                }
            }
        });
        Self {
            server,
            waiting,
            next: AtomicU64::new(1),
        }
    }

    fn ask(&self, op: &str, mut message: Value, wait: Duration) -> Option<Value> {
        let request = self.next.fetch_add(1, Ordering::Relaxed);
        message["type"] = json!(MESSAGE);
        message["op"] = json!(op);
        message["req"] = json!(request);
        let (answer, answered) = mpsc::channel();
        self.waiting.lock().unwrap().insert(request, answer);
        let told = self
            .server
            .say(&message)
            .ok()
            .and_then(|()| answered.recv_timeout(wait).ok());
        self.waiting.lock().unwrap().remove(&request);
        told
    }

    pub fn sources(&self) -> Value {
        self.ask("cookie-sources", json!({}), ANSWER_WAIT)
            .map_or(json!([]), |answer| answer["sources"].clone())
    }

    pub fn offer(&self, input: &Value) -> Result<Value, String> {
        let answer = self.ask("cookie-offer", site_of(input)?, ANSWER_WAIT);
        let Some(answer) = answer else {
            return Ok(json!({ "offered": false, "reason": "unreadable" }));
        };
        let mut told = json!({ "offered": answer["offered"] == true });
        if answer["reason"].is_string() {
            told["reason"] = answer["reason"].clone();
        }
        Ok(told)
    }

    pub fn import(&self, input: &Value) -> Result<Value, String> {
        let mut asked = site_of(input)?;
        for name in ["source", "profile"] {
            let given = input[name]
                .as_str()
                .filter(|given| (1..=512).contains(&given.len()));
            asked[name] = json!(given.ok_or("Sign-in import input is invalid")?);
        }
        Ok(self
            .ask("cookie-import", asked, IMPORT_WAIT)
            .map_or(json!({ "ok": false, "reason": "unreadable" }), |answer| {
                answer["result"].clone()
            }))
    }
}

/// What the server hears back at once; None for an answer to a request of ours.
fn reply(message: &Value) -> Option<Value> {
    match message["op"].as_str()? {
        "hello" => Some(json!({ "type": MESSAGE, "op": "hello" })),
        "open" => Some(json!({
            "type": MESSAGE, "op": "failed", "browser": message["browser"],
            "error": "This app does not show browser panes.", "reason": "no-window",
        })),
        _ => None,
    }
}

fn site_of(input: &Value) -> Result<Value, String> {
    let is_id = |id: &Value| {
        id.as_str().is_some_and(|id| {
            (1..=128).contains(&id.len())
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
        })
    };
    let site = input["site"]
        .as_str()
        .filter(|site| (1..=2048).contains(&site.len()));
    match site {
        Some(site) if is_id(&input["botId"]) => Ok(json!({
            "botId": input["botId"], "site": site,
            "threadId": if is_id(&input["threadId"]) { input["threadId"].clone() } else { Value::Null },
        })),
        _ => Err("Sign-in import input is invalid".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        sync::mpsc,
        thread,
    };

    use serde_json::{Value, json};

    use super::{BotsBrowser, MESSAGE};
    use crate::channel::Channel;

    #[test]
    fn asks_the_server_and_refuses_to_show_a_browser_itself() {
        let channel = Channel::open().unwrap();
        let server = channel.other_end();
        let (say, messages) = mpsc::channel();
        let (heard, all) = mpsc::channel();
        let answers = say.clone();
        thread::spawn(move || {
            for line in BufReader::new(server).lines().map_while(Result::ok) {
                let message: Value = serde_json::from_str(&line).unwrap();
                let answer = match message["op"].as_str().unwrap() {
                    "cookie-sources" => json!({ "sources": [{ "id": "chrome" }] }),
                    "cookie-offer" => json!({ "offered": false, "reason": "google" }),
                    "cookie-import" => json!({ "result": { "ok": true, "written": 2 } }),
                    _ => json!(null),
                };
                if let Value::Object(mut answer) = answer {
                    answer.insert("type".into(), json!(MESSAGE));
                    answer.insert("op".into(), json!("result"));
                    answer.insert("req".into(), message["req"].clone());
                    answers.send(Value::Object(answer)).unwrap();
                }
                heard.send(message).unwrap();
            }
        });
        let browser = BotsBrowser::new(channel.speaker(), messages);
        assert_eq!(browser.sources(), json!([{ "id": "chrome" }]));
        let site = json!({ "botId": "b", "threadId": "t", "site": "example.com", "source": "chrome", "profile": "Default" });
        assert_eq!(
            browser.offer(&site),
            Ok(json!({ "offered": false, "reason": "google" }))
        );
        assert_eq!(browser.import(&site).unwrap()["written"], 2);
        assert!(
            browser
                .offer(&json!({ "botId": "../b", "site": "x" }))
                .is_err()
        );
        assert!(
            browser
                .import(&json!({ "botId": "b", "site": "x" }))
                .is_err()
        );
        assert_eq!(all.try_iter().count(), 3);

        for asked in [
            json!({ "type": MESSAGE, "op": "hello" }),
            json!({ "type": MESSAGE, "op": "open", "browser": "bot:b" }),
        ] {
            say.send(asked).unwrap();
        }
        assert_eq!(all.recv().unwrap()["op"], "hello");
        let refused = all.recv().unwrap();
        assert_eq!(
            (&refused["op"], &refused["browser"], &refused["reason"]),
            (&json!("failed"), &json!("bot:b"), &json!("no-window"))
        );
    }
}
