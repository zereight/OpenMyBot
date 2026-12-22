use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

const SERVICE: &str = "https://accounts.openmausbot.com";
const MINUTE: u64 = 60;
const UNAVAILABLE_RETRY: u64 = 30 * MINUTE;
const SIGN_IN_RETRY: u64 = 60 * MINUTE;
const BACKOFF: [u64; 7] = [
    MINUTE,
    2 * MINUTE,
    4 * MINUTE,
    8 * MINUTE,
    16 * MINUTE,
    32 * MINUTE,
    60 * MINUTE,
];
const MOST_RETRY_AFTER: u64 = 24 * 60 * MINUTE;

#[derive(Clone, Debug, PartialEq)]
pub struct Grant {
    pub token: String,
    pub host_id: String,
    pub nodes: Vec<String>,
    expires_at: u64,
    refresh_after: u64,
}

#[derive(Debug, PartialEq)]
pub enum Refused {
    /// Not signed in, or the credential no longer counts.
    SignIn,
    /// The service has no relay for this computer now.
    Unavailable,
    Busy(u64),
    Unreachable,
    Failed,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn url_safe(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn is_relay(node: &str) -> bool {
    node.strip_prefix("relay")
        .and_then(|rest| rest.strip_suffix(".openmausbot.com"))
        .is_some_and(|number| {
            (1..=2).contains(&number.len())
                && !number.starts_with('0')
                && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// The service's answer, or None when any field is off.
fn grant(answer: &Value) -> Option<Grant> {
    let token = answer["token"].as_str().filter(|token| {
        token.len() <= 2_048
            && token
                .split_once('.')
                .is_some_and(|(left, right)| url_safe(left) && url_safe(right))
    })?;
    let host_id = answer["hostId"]
        .as_str()
        .filter(|id| id.len() == 22 && url_safe(id))?;
    let nodes: Vec<String> = answer["nodes"]
        .as_array()
        .filter(|nodes| (1..=4).contains(&nodes.len()))?
        .iter()
        .map(|node| {
            node.as_str()
                .filter(|node| is_relay(node))
                .map(str::to_owned)
        })
        .collect::<Option<_>>()?;
    let (expires_at, refresh_after) = (
        answer["expiresAt"].as_u64()? / 1_000,
        answer["refreshAfter"].as_u64()? / 1_000,
    );
    (refresh_after <= expires_at).then(|| Grant {
        token: token.to_owned(),
        host_id: host_id.to_owned(),
        nodes,
        expires_at,
        refresh_after,
    })
}

pub fn is_installation_credential(credential: &str) -> bool {
    credential
        .strip_prefix("omb_install_")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(id, secret)| {
            id.len() == 22 && secret.len() == 43 && url_safe(id) && url_safe(secret)
        })
}

/// Where the account service is.
pub fn service() -> String {
    std::env::var("OMB_CONTROL_PLANE_URL").unwrap_or_else(|_| SERVICE.to_owned())
}

/// Asks the account service for this computer's relay token. `devices`: how many paired devices use the encrypted
/// connection and how many do not, which is all it is told of them.
pub fn fetch(credential: &str, version: &str, devices: (usize, usize)) -> Result<Grant, Refused> {
    let service = service();
    let connector = native_tls::TlsConnector::new().map_err(|_| Refused::Unreachable)?;
    let asked = ureq::AgentBuilder::new()
        .tls_connector(std::sync::Arc::new(connector))
        .redirects(0)
        .timeout(Duration::from_secs(15))
        .build()
        .post(&format!("{service}/v1/installations/self/relay-token"))
        .set("authorization", &format!("Bearer {credential}"))
        .set("accept", "application/json")
        .set("content-type", "application/json")
        .send_string(
            &json!({ "appVersion": version, "devices": { "e2e": devices.0.min(100), "legacy": devices.1.min(100) } })
                .to_string(),
        );
    let body = |answer: ureq::Response| {
        answer
            .into_string()
            .ok()
            .and_then(|body| serde_json::from_str::<Value>(&body).ok())
            .unwrap_or(Value::Null)
    };
    match asked {
        Ok(answer) => grant(&body(answer)).ok_or(Refused::Failed),
        Err(ureq::Error::Status(status, answer)) => {
            let after = answer
                .header("retry-after")
                .and_then(|after| after.trim().parse().ok())
                .unwrap_or(0)
                .min(MOST_RETRY_AFTER);
            let body = body(answer);
            let code = body["error"]["code"].as_str().or(body["error"].as_str());
            Err(match (status, code) {
                (_, Some("relay_unavailable")) => Refused::Unavailable,
                (401, _) => Refused::SignIn,
                (429, _) => Refused::Busy(after),
                (500.., _) => Refused::Unreachable,
                _ => Refused::Failed,
            })
        }
        Err(ureq::Error::Transport(_)) => Err(Refused::Unreachable),
    }
}

/// When the token is asked for again, as electron/relay-token.mjs times it. A token still valid outlives a failed
/// refresh; one refused for a sign-in is asked for again within the hour, or at once when something changed.
#[derive(Default)]
pub struct Relay {
    needed: bool,
    pub grant: Option<Grant>,
    due: Option<u64>,
    asking: bool,
    failures: usize,
    code: Option<&'static str>,
    waiting: bool,
}

impl Relay {
    pub fn need(&mut self, needed: bool) {
        if needed == self.needed {
            return;
        }
        let asking = self.asking;
        *self = Self {
            needed,
            due: needed.then_some(0),
            asking,
            ..Self::default()
        };
    }

    pub fn ask_again_now(&mut self) {
        if self.needed {
            self.due = Some(0);
        }
    }

    /// True once per request that should go out now; `answered` follows each.
    pub fn is_due(&mut self) -> bool {
        self.due_at(now())
    }

    fn due_at(&mut self, now: u64) -> bool {
        let due = self.needed && !self.asking && self.due.is_some_and(|due| due <= now);
        if due {
            self.asking = true;
            self.due = None;
        }
        due
    }

    pub fn answered(&mut self, answer: Result<Grant, Refused>) {
        self.answered_at(answer, now());
    }

    fn answered_at(&mut self, answer: Result<Grant, Refused>, now: u64) {
        self.asking = false;
        if !self.needed {
            return;
        }
        let refused = match answer {
            Ok(grant) => {
                self.failures = 0;
                self.code = None;
                self.waiting = false;
                self.again(now + grant.refresh_after.saturating_sub(now).max(MINUTE));
                self.grant = Some(grant);
                return;
            }
            Err(refused) => refused,
        };
        self.waiting = refused == Refused::SignIn;
        self.code = Some(match refused {
            Refused::SignIn => "sign_in",
            Refused::Unavailable => "unavailable",
            Refused::Busy(_) => "busy",
            Refused::Unreachable => "unreachable",
            Refused::Failed => "failed",
        });
        let wait = match refused {
            Refused::SignIn => SIGN_IN_RETRY,
            Refused::Unavailable => UNAVAILABLE_RETRY,
            Refused::Busy(after) => after.max(self.backoff()),
            Refused::Unreachable | Refused::Failed => self.backoff(),
        };
        let gone = matches!(refused, Refused::SignIn | Refused::Unavailable);
        if gone
            || self
                .grant
                .as_ref()
                .is_some_and(|held| held.expires_at <= now)
        {
            self.grant = None;
        }
        self.again(now + wait);
    }

    fn backoff(&mut self) -> u64 {
        let wait = BACKOFF[self.failures.min(BACKOFF.len() - 1)];
        self.failures += 1;
        wait
    }

    /// A request asked for while another was under way is not put off by that one's answer.
    fn again(&mut self, at: u64) {
        self.due = Some(self.due.map_or(at, |sooner| sooner.min(at)));
    }

    /// For the page's diagnosis: never the token.
    pub fn told(&self) -> Value {
        let state = if !self.needed {
            "off"
        } else if self.grant.is_some() {
            "ready"
        } else if self.waiting {
            "waiting"
        } else if self.code.is_some() {
            "failed"
        } else {
            "fetching"
        };
        json!({ "state": state, "code": self.code })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Grant, MINUTE, Refused, Relay, grant, is_installation_credential};

    fn answer() -> Value {
        json!({
            "token": "a_b.c-d", "hostId": "h".repeat(22), "nodes": ["relay2.openmausbot.com"],
            "expiresAt": 9_000_000, "refreshAfter": 3_600_000,
        })
    }

    fn held(expires_at: u64, refresh_after: u64) -> Grant {
        Grant {
            expires_at,
            refresh_after,
            ..grant(&answer()).unwrap()
        }
    }

    #[test]
    fn takes_a_grant_only_whole() {
        assert_eq!(
            (held(9_000, 3_600).expires_at, grant(&answer()).unwrap()),
            (9_000, held(9_000, 3_600))
        );
        for (field, wrong) in [
            ("token", json!("one-part")),
            ("token", json!("a.b.c")),
            ("hostId", json!("short")),
            ("nodes", json!([])),
            ("nodes", json!(["relay2.openmausbot.com.evil.test"])),
            ("nodes", json!(["relay0.openmausbot.com"])),
            ("nodes", json!(["relay.openmausbot.com"])),
            ("nodes", json!(["relay1.openmausbot.com", 5])),
            ("expiresAt", json!(1)),
            ("refreshAfter", json!("soon")),
        ] {
            let mut odd = answer();
            odd[field] = wrong.clone();
            assert_eq!(grant(&odd), None, "{field} {wrong}");
        }
    }

    #[test]
    fn asks_while_needed_and_forgets_the_token_after() {
        let mut relay = Relay::default();
        assert!(!relay.due_at(0));
        assert_eq!(relay.told(), json!({ "state": "off", "code": null }));
        relay.need(true);
        assert_eq!(relay.told()["state"], "fetching");
        assert!(relay.due_at(100));
        assert!(!relay.due_at(100), "one request at a time");
        relay.answered_at(Ok(held(9_000, 3_600)), 100);
        assert_eq!(relay.told(), json!({ "state": "ready", "code": null }));
        assert!(!relay.due_at(3_599));
        assert!(relay.due_at(3_600));
        relay.need(false);
        relay.answered_at(Ok(held(9_000, 3_600)), 3_600);
        assert!(relay.grant.is_none() && !relay.due_at(u64::MAX));
    }

    #[test]
    fn a_failed_refresh_keeps_a_valid_token_and_backs_off() {
        let mut relay = Relay::default();
        relay.need(true);
        assert!(relay.due_at(0));
        relay.answered_at(Ok(held(5_000, 100)), 0);
        assert!(relay.due_at(100));
        relay.answered_at(Err(Refused::Unreachable), 100);
        assert!(relay.grant.is_some());
        assert!(!relay.due_at(100 + MINUTE - 1) && relay.due_at(100 + MINUTE));
        relay.answered_at(Err(Refused::Busy(900)), 160);
        assert!(!relay.due_at(160 + 899) && relay.due_at(160 + 900));
        relay.answered_at(Err(Refused::Failed), 5_000);
        assert!(relay.grant.is_none(), "it has lapsed");
        assert_eq!(relay.told(), json!({ "state": "failed", "code": "failed" }));
    }

    #[test]
    fn a_refused_sign_in_waits_until_something_changed() {
        let mut relay = Relay::default();
        relay.need(true);
        assert!(relay.due_at(0));
        relay.answered_at(Err(Refused::SignIn), 0);
        assert_eq!(
            relay.told(),
            json!({ "state": "waiting", "code": "sign_in" })
        );
        assert!(!relay.due_at(59 * MINUTE));
        relay.ask_again_now();
        assert!(relay.due_at(1));
        relay.ask_again_now();
        relay.answered_at(Err(Refused::Unavailable), 1);
        assert!(relay.due_at(1), "asked for again while one was under way");
    }

    #[test]
    fn knows_an_installation_credential() {
        let sound = format!("omb_install_{}.{}", "i".repeat(22), "s".repeat(43));
        assert!(is_installation_credential(&sound));
        for odd in ["", "omb_install_a.b", &sound[4..], &format!("{sound} ")] {
            assert!(!is_installation_credential(odd), "{odd}");
        }
    }
}
