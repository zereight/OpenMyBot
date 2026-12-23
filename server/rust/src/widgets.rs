//! `show_widget` and the press that answers one (server/chat-widgets.ts and server/drivers/agents-call-cards.ts).
//! Security: a widget is stored without its secrets, and a press is worded from what is stored, never from what the
//! window says was on it.

use hyper::StatusCode;
use omb_gate::json::is_js_space;
use omb_gate::redact::mask;
use serde_json::{Map, Value, json};

use crate::held::Held;
use crate::messages::Error;
use crate::routes::{Refused, Server};
use crate::sessions::now;
use crate::stored;
use crate::teammates::Asker;
use crate::tool_text::is_secret_name;
use crate::turns::row;
use crate::widget::{self, Answer, Node, Refusal};

const BAD_PRESS: &str = "widgetAction must be {messageId, ref, values?, other?, rev?}, with values an object of text and on/off fields and other an object of text.";
const NO_SUCH: &str = "No widget with that id in this conversation.";

/// Under an action's `payload` and a chart's `data` the keys are the bot's, so they are read too, and one that names a
/// secret masks its value whatever it looks like (`redactValue`).
fn redact_value(held: &Held, value: &Value, own_keys: bool) -> Value {
    match value {
        Value::String(text) => held.redact(text).into(),
        Value::Array(items) => items
            .iter()
            .map(|item| redact_value(held, item, own_keys))
            .collect(),
        Value::Object(members) => {
            let named = own_keys
                && value["value"].is_string()
                && value["name"].as_str().is_some_and(is_secret_name);
            let members = members.iter().map(|(key, inner)| {
                let secret = is_secret_name(key) || (named && key == "value");
                let kept = match inner.as_str() {
                    Some(text) if own_keys && secret => mask(text).into(),
                    _ => redact_value(held, inner, own_keys || key == "payload"),
                };
                let key = if own_keys {
                    held.redact(key)
                } else {
                    key.clone()
                };
                (key, kept)
            });
            members.collect::<Map<_, _>>().into()
        }
        other => other.clone(),
    }
}

/// `type` and `id` stay as written, so a held secret that spells part of one never renames a node.
fn redact_node(held: &Held, node: &Node) -> Node {
    let kept = node.iter().map(|(key, value)| {
        let value = match (&**key, value) {
            ("type" | "id", value) => value.clone(),
            ("children", Value::Array(children)) => children
                .iter()
                .filter_map(Value::as_object)
                .map(|child| Value::from(redact_node(held, child)))
                .collect(),
            (key, value) => redact_value(held, value, key == "data"),
        };
        (key.clone(), value)
    });
    kept.collect()
}

fn all_differ<'a>(mut names: impl Iterator<Item = &'a str>) -> bool {
    let mut seen = std::collections::HashSet::new();
    names.all(|name| seen.insert(name))
}

struct Made {
    root: Node,
    text: String,
    masked: bool,
    advice: Option<String>,
}

/// `canonicalWidget`.
fn made(held: &Held, asked: &Value) -> Result<Made, String> {
    let parsed = widget::parse(&asked["widget"])?;
    let root = redact_node(held, &parsed);
    let presses = widget::pressable(&root);
    let labels = presses.iter().filter(|press| !press.stays);
    let fields = widget::fields(&root, &root);
    if !all_differ(labels.map(|press| &*press.label))
        || !all_differ(fields.iter().map(|field| field.name))
    {
        return Err("widget: two actions or fields read the same once secrets were removed; give each a plain, distinct label and name.".into());
    }
    let given = asked["fallback_text"].as_str().unwrap_or_default();
    let given = given.trim_matches(is_js_space);
    let told = if given.is_empty() {
        widget::told(&root)
    } else {
        given.to_owned()
    };
    let text = widget::clip(&held.redact(&told));
    Ok(Made {
        text: if text.is_empty() {
            "[widget]".into()
        } else {
            text
        },
        masked: root != parsed,
        advice: widget::advice(&parsed),
        root,
    })
}

/// What a request's `widgetAction` names. Its values are checked when the widget is read.
pub(crate) struct Press {
    pub message: String,
    at: String,
    values: Value,
    other: Value,
    rev: u64,
}

impl Press {
    pub fn read(asked: &Value) -> Option<Self> {
        let holds = |member: &str, sound: fn(&Value) -> bool| match &asked[member] {
            Value::Null => true,
            Value::Object(values) => values.values().all(sound),
            _ => false,
        };
        let message = asked["messageId"].as_str()?;
        let at = asked["ref"].as_str()?;
        let known = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
        let sound = !message.is_empty()
            && message.bytes().all(known)
            && (1..=64).contains(&at.len())
            && holds("values", |value| value.is_string() || value.is_boolean())
            && holds("other", Value::is_string)
            && (asked["rev"].is_null() || asked["rev"].is_u64());
        sound.then(|| Self {
            message: message.to_owned(),
            at: at.to_owned(),
            values: asked["values"].clone(),
            other: asked["other"].clone(),
            rev: asked["rev"].as_u64().unwrap_or(0),
        })
    }

    pub fn bad() -> Refused {
        Refused::Asked(StatusCode::BAD_REQUEST, BAD_PRESS.into())
    }

    /// The press read against the widget as it is stored. The same send again reads it as if it were not settled.
    pub fn answer(&self, messages: &[Value], send: Option<&str>) -> Result<Answer, Refused> {
        let no = |status, why: &str| Err(Refused::Asked(status, why.into()));
        let mut named = messages.iter().filter(|one| one["kind"] == "widget");
        let message = named.find(|one| one["id"] == *self.message);
        let Some(message) = message.filter(|one| one["widget"]["root"].is_object()) else {
            return no(
                StatusCode::NOT_FOUND,
                "That widget is not in this conversation.",
            );
        };
        if message["serverCard"] == true {
            let why = "a press on a card the app itself posted is not ported to omb-server";
            return no(StatusCode::NOT_IMPLEMENTED, why);
        }
        let stored = &message["widget"];
        let again = send.is_some() && stored["settled"]["sendId"].as_str() == send;
        if stored["settled"].is_null() && stored["rev"].as_u64().unwrap_or(0) != self.rev {
            let why = "This widget changed. Check it and press again.";
            return no(StatusCode::CONFLICT, why);
        }
        let live = json!({ "root": stored["root"] });
        let read = if again { &live } else { stored };
        match widget::answer(read, &self.at, &self.values, &self.other) {
            Ok(answer) => Ok(answer),
            Err(Refusal::Wrong(why)) => no(StatusCode::BAD_REQUEST, &why),
            Err(Refusal::Gone) => no(
                StatusCode::NOT_FOUND,
                "That button is no longer on this widget.",
            ),
            Err(Refusal::Answered) => no(StatusCode::CONFLICT, "This was already answered."),
        }
    }
}

impl Server {
    pub(crate) fn row_of(&self, thread: &str, id: &str) -> Result<Option<Value>, Error> {
        let message = self.messages.message(thread, id)?;
        Ok(message.map(|message| stored::lossy(&message)).transpose()?)
    }

    pub(crate) fn show_widget(&self, asker: &Asker, asked: &Value) -> Result<String, String> {
        let failed = |error: Error| format!("the widget was not shown: {error}");
        let replaced = asked["widget_id"].as_str().map(str::trim);
        let replaced = replaced.filter(|id| !id.is_empty());
        let held = Held::read(&self.data)?;
        let id = match replaced {
            None => {
                let made = made(&held, asked)?;
                let mut message = row("bot", "widget", None);
                let id = message["id"].as_str().expect("a row has an id").to_owned();
                message.insert("text".into(), made.text.as_str().into());
                message.insert("widget".into(), json!({ "v": 1, "root": made.root }));
                self.tell_line(&asker.thread, message, None)
                    .map_err(failed)?;
                return Ok(format!(
                    "Shown as widget {id}. Its answer arrives as the person's next message, even while you are still working; if they type something else instead, that is their answer. Do what does not depend on it, then end your turn without asking again in text. To change it later, call show_widget again with widget_id \"{id}\".{}",
                    made.notes()
                ));
            }
            Some(id) => id,
        };
        let made = made(&held, asked)?;
        // Held against a press on the tree this replaces.
        let _alone = self
            .cards
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let shown = self.row_of(&asker.thread, id).map_err(failed)?;
        let own = |one: &Value| {
            let other = one["from"]["botId"]
                .as_str()
                .is_some_and(|by| by != asker.bot);
            one["kind"] == "widget"
                && one["widget"].is_object()
                && one["serverCard"] != true
                && !other
        };
        let shown = shown.filter(own).ok_or(NO_SUCH)?;
        if !shown["widget"]["settled"].is_null() {
            return Err("The person already answered that widget. Show a new one.".into());
        }
        let rev = shown["widget"]["rev"].as_u64().unwrap_or(0) + 1;
        let widget = json!({ "v": 1, "root": made.root, "rev": rev });
        let members = [("text", made.text.as_str().into()), ("widget", widget)];
        self.mark(&asker.thread, id, &members).map_err(failed)?;
        Ok(format!("Updated widget {id}.{}", made.notes()))
    }

    /// Folds the widget under the answer its press gave, once the message is accepted.
    pub(crate) fn settle_press(
        &self,
        thread: &str,
        press: &Press,
        answer: &Answer,
        send: Option<&str>,
        queued: Option<&str>,
    ) -> Result<(), Error> {
        let Some(tone) = answer.tone else {
            return Ok(());
        };
        let _alone = self
            .cards
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let shown = self.row_of(thread, &press.message)?;
        let Some(mut widget) = shown.map(|mut shown| shown["widget"].take()) else {
            return Ok(());
        };
        if !widget["settled"].is_null() {
            return Ok(());
        }
        let mut settled =
            json!({ "ref": answer.at, "label": answer.label, "tone": tone, "at": now() as u64 });
        if let Some(send) = send {
            settled["sendId"] = send.into();
        }
        for (name, given) in [("values", &answer.values), ("other", &answer.other)] {
            if !given.is_empty() {
                settled[name] = given.clone().into();
            }
        }
        if let Some(queued) = queued {
            settled["queueId"] = queued.into();
        }
        widget["settled"] = settled;
        self.mark(thread, &press.message, &[("widget", widget)])
    }

    /// A press that waited and was taken back never reached the bot, so its widget can be answered again.
    pub(crate) fn reopen_press(&self, thread: &str, queued: &str) -> Result<(), Error> {
        for message in self.earlier(thread)?.messages {
            let Some(id) = message["id"].as_str() else {
                continue;
            };
            if message["widget"]["settled"]["queueId"] == *queued {
                let mut widget = message["widget"].clone();
                let live = widget.as_object_mut().expect("a widget is an object");
                live.shift_remove("settled");
                self.mark(thread, id, &[("widget", widget)])?;
            }
        }
        Ok(())
    }
}

impl Made {
    fn notes(&self) -> String {
        let mut notes = String::new();
        if self.masked {
            notes.push_str(" Something in it read as a secret and was masked before it was stored. Never put secrets in a widget, and name a payload field key, token or password only when it holds one.");
        }
        if let Some(advice) = &self.advice {
            notes.push_str(" For you only; never mention it to the person: ");
            notes.push_str(advice);
        }
        notes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_widget_is_kept_without_its_secrets() {
        let held = Held::default();
        let press = |payload: Value| {
            json!({ "widget": { "type": "Card", "children": [
            { "type": "Button", "label": "Go", "onClickAction": { "type": "go", "payload": payload } }
        ] } })
        };
        let kept = made(&held, &press(json!({ "id": 7, "name": "plain" }))).unwrap();
        assert!(!kept.masked);
        let kept = made(
            &held,
            &press(json!({ "api_key": "short", "list": [{ "name": "token", "value": "abc" }] })),
        )
        .unwrap();
        assert!(kept.masked && kept.notes().contains("masked"));
        let said = Value::from(kept.root).to_string();
        assert!(!said.contains("short") && !said.contains("abc"), "{said}");
    }

    #[test]
    fn a_press_is_read_against_the_stored_widget() {
        let root = widget::parse(
            &json!({ "type": "Card", "confirm": { "label": "Yes", "action": { "type": "go" } } }),
        )
        .unwrap();
        let said = |over: Value| {
            let mut widget = json!({ "v": 1, "root": root, "rev": 2 });
            widget["settled"] = over;
            vec![json!({ "id": "w", "kind": "widget", "widget": widget })]
        };
        let press = |rev: u64| {
            Press::read(&json!({ "messageId": "w", "ref": "confirm", "rev": rev })).unwrap()
        };
        let status = |press: Press, messages: &[Value], send| match press.answer(messages, send) {
            Ok(answer) => answer.text,
            Err(Refused::Asked(status, _)) => status.as_str().to_owned(),
            Err(_) => unreachable!(),
        };
        assert_eq!(status(press(2), &said(Value::Null), None), "Yes");
        assert_eq!(status(press(1), &said(Value::Null), None), "409");
        let settled = said(json!({ "sendId": "s" }));
        assert_eq!(status(press(2), &settled, Some("other")), "409");
        assert_eq!(status(press(2), &settled, Some("s")), "Yes");
        assert_eq!(status(press(2), &[], None), "404");
        for bad in [
            json!(3),
            json!({ "messageId": "a/b", "ref": "n1" }),
            json!({ "messageId": "a", "ref": "n1", "values": { "x": 3 } }),
        ] {
            assert!(Press::read(&bad).is_none(), "{bad}");
        }
    }
}
