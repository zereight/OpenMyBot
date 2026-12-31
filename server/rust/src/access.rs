//! Who a request comes from, as `resolveRequestAuth` in server/request-auth.ts judges it for a self-hosted server with
//! no desktop token. A credential this server cannot judge is refused, never read as the owner.

use hyper::header::{AUTHORIZATION, COOKIE, HOST, HeaderName, ORIGIN, UPGRADE};
use hyper::{HeaderMap, Method, StatusCode};
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use url::Url;

use crate::reply::{self, Reply};
use crate::sessions::{End, Session, Sessions, now};

const PROXY_HEADERS: [&str; 8] = [
    "x-forwarded-for",
    "x-forwarded-proto",
    "x-forwarded-host",
    "forwarded",
    "x-real-ip",
    "cf-connecting-ip",
    "true-client-ip",
    "x-client-ip",
];

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Refusal {
    NotPorted,
    Ended(End),
    BrowsersOwn,
    NotOwnPage,
    LacksChat,
    Proxied,
    HostNotLoopback,
    CrossOrigin,
    BrowserNotSignedIn,
}

impl Refusal {
    pub fn reply(self) -> Reply {
        const EXPIRED: &str =
            "unauthorized: this session has expired or was revoked; pair this device again";
        let (forbidden, unauthorized) = (StatusCode::FORBIDDEN, StatusCode::UNAUTHORIZED);
        let (status, key, error, more) = match self {
            Self::NotPorted => {
                return reply::error(
                    StatusCode::NOT_IMPLEMENTED,
                    "this kind of sign-in is not ported to omb-server",
                );
            }
            Self::Ended(end) => {
                let (key, error, code) = match end {
                    End::Expired => ("sessionExpired", EXPIRED, "session_expired"),
                    End::Unknown => ("sessionExpired", EXPIRED, "session_unknown"),
                    End::Revoked => ("sessionExpired", EXPIRED, "session_revoked"),
                    End::RoleChanged => (
                        "roleChanged",
                        "unauthorized: your role in this team changed; pair this device again",
                        "session_role_changed",
                    ),
                    End::InstallationRemoved => (
                        "installationRemoved",
                        "unauthorized: this copy of MausBot was removed from this place; connect it again from the app",
                        "installation_removed",
                    ),
                    End::TeamLeft => (
                        "teamLeft",
                        "unauthorized: you are no longer in this team",
                        "team_left",
                    ),
                };
                (unauthorized, key, error, json!({ "code": code }))
            }
            Self::BrowsersOwn => (
                unauthorized,
                "browserSessionBearer",
                "unauthorized: this session belongs to a browser; sign in with a pairing code",
                json!({}),
            ),
            Self::NotOwnPage => (
                forbidden,
                "browserSessionOwnPage",
                "forbidden: this browser's session makes changes only from its own page",
                json!({}),
            ),
            Self::LacksChat => (
                forbidden,
                "lacksScope",
                "forbidden: this session lacks the client scope",
                json!({ "errorParams": { "scope": "client" } }),
            ),
            Self::Proxied => (
                forbidden,
                "proxyPair",
                "forbidden: this request came through a proxy (pair this device to use the server remotely)",
                json!({}),
            ),
            Self::HostNotLoopback => (
                forbidden,
                "loopbackPair",
                "forbidden: loopback host required (pair this device to use the server remotely)",
                json!({}),
            ),
            Self::CrossOrigin => (
                forbidden,
                "crossOrigin",
                "forbidden: cross-origin request",
                json!({}),
            ),
            Self::BrowserNotSignedIn => (
                unauthorized,
                "browserNotSignedIn",
                "unauthorized: this browser is not signed in. Open the sign-in link that openmausbot serve or openmausbot pair prints on this computer, or pair it with a code from Settings → Devices",
                json!({}),
            ),
        };
        let mut body = json!({ "error": error, "errorKey": format!("serverError.auth.{key}") });
        let fields = body.as_object_mut().expect("the body is an object");
        if let Value::Object(more) = more {
            fields.extend(more);
        }
        reply::json(status, &body)
    }
}

pub struct Allowed {
    /// The cookie to send again, so the browser keeps it as long as its session lasts.
    pub cookie: Option<String>,
    /// When the session it came with ends.
    pub until: Option<f64>,
    /// That session; none for the owner on this computer.
    pub session: Option<String>,
    pub window: bool,
}

pub struct Gate {
    pub sessions: Sessions,
    pub cookie_name: String,
    /// What the desktop shell gave this run's own window, which is the owner as no other browser page is.
    pub window: Option<String>,
}

impl Gate {
    pub fn judge(&self, method: &Method, headers: &HeaderMap) -> Result<Allowed, Refusal> {
        if headers.contains_key("x-openmausbot-companion-auth") {
            return Err(Refusal::NotPorted);
        }
        let shown = cookie(headers, WINDOW_COOKIE);
        if let (Some(own), Some(shown)) = (&self.window, shown)
            && matches(own, &shown)
        {
            return own_page(method, headers).map(|()| Allowed {
                cookie: None,
                until: None,
                session: None,
                window: true,
            });
        }
        if let Some(token) = bearer(headers).filter(|token| token.starts_with("omb_sess_")) {
            let session = self.sessions.authenticate(token).map_err(Refusal::Ended)?;
            if session.cookie_only {
                return Err(Refusal::BrowsersOwn);
            }
            self.scoped(session)?;
            return Ok(Allowed {
                cookie: None,
                until: Some(session.expires_at),
                session: Some(session.key().to_owned()),
                window: false,
            });
        }
        if let Some(token) = cookie(headers, &self.cookie_name).filter(|token| !token.is_empty()) {
            let session = self.sessions.authenticate(&token).map_err(Refusal::Ended)?;
            if !same_origin(headers) {
                return Err(Refusal::CrossOrigin);
            }
            let changes = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
            if session.cookie_only && changes && !proves_same_origin(headers) {
                return Err(Refusal::NotOwnPage);
            }
            self.scoped(session)?;
            let seconds = ((session.expires_at - now()) / 1000.0).floor().max(1.0);
            let secure = scheme(headers) == "https";
            let cookie = format!(
                "{}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={seconds}{}",
                self.cookie_name,
                if secure { "; Secure" } else { "" }
            );
            return Ok(Allowed {
                cookie: Some(cookie),
                until: Some(session.expires_at),
                session: Some(session.key().to_owned()),
                window: false,
            });
        }
        local_program(headers).map(|()| Allowed {
            cookie: None,
            until: None,
            session: None,
            window: false,
        })
    }

    fn scoped(&self, session: &Session) -> Result<(), Refusal> {
        if !session.owners_own() {
            return Err(Refusal::NotPorted);
        }
        if !session.chats() {
            return Err(Refusal::LacksChat);
        }
        Ok(())
    }
}

pub const WINDOW_COOKIE: &str = "omb_window";

/// Compares in the same time whatever the first difference is.
fn matches(own: &str, shown: &str) -> bool {
    own.len() == shown.len()
        && own
            .bytes()
            .zip(shown.bytes())
            .fold(0, |differs, (a, b)| differs | (a ^ b))
            == 0
}

fn own_page(method: &Method, headers: &HeaderMap) -> Result<(), Refusal> {
    if PROXY_HEADERS.iter().any(|name| headers.contains_key(*name)) {
        return Err(Refusal::Proxied);
    }
    if !text(headers, HOST).is_some_and(loopback_host) {
        return Err(Refusal::HostNotLoopback);
    }
    if !same_origin(headers) {
        return Err(Refusal::CrossOrigin);
    }
    let changes = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if changes && !proves_same_origin(headers) {
        return Err(Refusal::NotOwnPage);
    }
    Ok(())
}

fn text(headers: &HeaderMap, name: impl Into<HeaderName>) -> Option<&str> {
    headers.get(name.into())?.to_str().ok()
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = text(headers, AUTHORIZATION)?
        .trim()
        .split_once(char::is_whitespace)?;
    let token = token.trim_start();
    (scheme.eq_ignore_ascii_case("bearer") && !token.contains(char::is_whitespace)).then_some(token)
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|line| line.to_str().ok())
        .flat_map(|line| line.split(';'))
        .filter_map(|part| part.split_once('='))
        .rfind(|(key, _)| key.trim() == name)
        .map(|(_, value)| value.trim().to_owned())
}

fn scheme(headers: &HeaderMap) -> &'static str {
    let forwarded = text(headers, HeaderName::from_static("x-forwarded-proto"));
    let first = forwarded
        .and_then(|value| value.split(',').next())
        .unwrap_or_default();
    if first.trim().eq_ignore_ascii_case("https") {
        "https"
    } else {
        "http"
    }
}

fn same_origin(headers: &HeaderMap) -> bool {
    if !headers.contains_key(ORIGIN) {
        return true;
    }
    let Some(origin) = text(headers, ORIGIN) else {
        return false;
    };
    let host = text(headers, HOST)
        .map(str::trim)
        .filter(|host| !host.is_empty());
    origin.is_empty()
        || host.is_some_and(|host| {
            let own = format!("{}://{}", scheme(headers), host.to_lowercase());
            origin.trim().to_lowercase() == own
        })
}

/// Unlike `same_origin`, a request that says nothing of where it comes from fails.
fn proves_same_origin(headers: &HeaderMap) -> bool {
    if text(headers, ORIGIN).is_some_and(|origin| !origin.is_empty()) {
        return same_origin(headers);
    }
    let site = text(headers, HeaderName::from_static("sec-fetch-site"));
    site.is_some_and(|site| site.trim().eq_ignore_ascii_case("same-origin"))
}

/// Only for a listener bound to loopback, where every peer is this machine.
fn local_program(headers: &HeaderMap) -> Result<(), Refusal> {
    let presents = |name: &str| headers.contains_key(name);
    if PROXY_HEADERS.into_iter().any(presents) {
        return Err(Refusal::Proxied);
    }
    if !text(headers, HOST).is_some_and(loopback_host) {
        return Err(Refusal::HostNotLoopback);
    }
    if presents(ORIGIN.as_str()) && !text(headers, ORIGIN).is_some_and(loopback_origin) {
        return Err(Refusal::CrossOrigin);
    }
    let socket =
        text(headers, UPGRADE).is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
    if presents("sec-fetch-site")
        || presents("sec-fetch-dest")
        || (socket && presents(ORIGIN.as_str()))
    {
        return Err(Refusal::BrowserNotSignedIn);
    }
    Ok(())
}

fn loopback_origin(origin: &str) -> bool {
    origin.is_empty()
        || Url::parse(origin).is_ok_and(|origin| {
            matches!(origin.scheme(), "http" | "https")
                && origin.host_str().is_some_and(loopback_host)
        })
}

fn loopback_host(host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    let port = |port: &str| !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit());
    let name = if let Some(inner) = host.strip_prefix('[') {
        match inner.split_once(']') {
            Some((name, "")) => name,
            Some((name, rest)) if rest.strip_prefix(':').is_some_and(port) => name,
            _ => return false,
        }
    } else {
        match host.split_once(':') {
            Some((_, rest)) if rest.contains(':') => &host,
            Some((name, rest)) if port(rest) => name,
            Some(_) => return false,
            None => &host,
        }
    };
    matches!(name, "localhost" | "localhost." | "::1" | "0:0:0:0:0:0:0:1")
        || name
            .parse::<Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper::header::HeaderName;

    fn judged(headers: &[(&str, &str)]) -> Result<(), Refusal> {
        judged_method(&Method::GET, headers).map(|_| ())
    }

    fn judged_method(method: &Method, headers: &[(&str, &str)]) -> Result<Allowed, Refusal> {
        let gate = Gate {
            sessions: Sessions::default(),
            cookie_name: "omb_session_1_x".into(),
            window: Some("the-window".into()),
        };
        let headers = headers
            .iter()
            .map(|(name, value)| {
                let name = HeaderName::from_bytes(name.as_bytes()).unwrap();
                (name, value.parse().unwrap())
            })
            .collect();
        gate.judge(method, &headers)
    }

    #[test]
    fn window_flag_is_only_set_for_verified_desktop_window() {
        let from_window = judged_method(
            &Method::PATCH,
            &[
                ("host", "127.0.0.1:8799"),
                ("origin", "http://127.0.0.1:8799"),
                ("cookie", "omb_window=the-window"),
            ],
        )
        .unwrap();
        assert!(from_window.window);

        let missing_origin = judged_method(
            &Method::PATCH,
            &[
                ("host", "127.0.0.1:8799"),
                ("cookie", "omb_window=the-window"),
            ],
        );
        assert_eq!(missing_origin.err(), Some(Refusal::NotOwnPage));

        let forged_origin = judged_method(
            &Method::PATCH,
            &[
                ("host", "127.0.0.1:8799"),
                ("origin", "http://127.0.0.1:8799"),
            ],
        )
        .unwrap();
        assert!(!forged_origin.window);
    }

    #[test]
    fn only_the_shells_own_window_is_let_in_from_a_browser() {
        let page = |cookie: &'static str| {
            [
                ("host", "127.0.0.1:8799"),
                ("sec-fetch-site", "same-origin"),
                ("cookie", cookie),
            ]
        };
        assert!(judged(&page("omb_window=the-window")).is_ok());
        for cookie in ["omb_window=the-windoW", "omb_window=", "other=the-window"] {
            assert!(judged(&page(cookie)).is_err(), "{cookie}");
        }
        for extra in [
            ("host", "evil.example"),
            ("origin", "http://evil.example"),
            ("x-forwarded-for", "1.2.3.4"),
        ] {
            let mut headers = page("omb_window=the-window").to_vec();
            headers.retain(|(name, _)| *name != extra.0);
            headers.push(extra);
            assert!(judged(&headers).is_err(), "{extra:?}");
        }
    }

    #[test]
    fn a_local_program_is_the_owner() {
        for host in [
            "localhost:8799",
            "127.0.0.1",
            "127.9.9.9:1",
            "[::1]:80",
            "::1",
            "LOCALHOST.",
        ] {
            assert_eq!(judged(&[("host", host)]), Ok(()), "{host}");
        }
    }

    #[test]
    fn another_name_for_this_machine_is_not() {
        for host in [
            "",
            "evil.test",
            "127.0.0.1.evil.test",
            "localhost:8x",
            "localhost:",
            "[::1",
            "[::1]x",
            "10.0.0.1",
        ] {
            assert_eq!(
                judged(&[("host", host)]),
                Err(Refusal::HostNotLoopback),
                "{host}"
            );
        }
        assert_eq!(judged(&[]), Err(Refusal::HostNotLoopback));
    }

    #[test]
    fn a_page_a_proxy_and_a_credential_are_refused() {
        let local = ("host", "localhost:1");
        for (header, why) in [
            (("origin", "https://evil.test"), Refusal::CrossOrigin),
            (("origin", "null"), Refusal::CrossOrigin),
            (("sec-fetch-site", "none"), Refusal::BrowserNotSignedIn),
            (("sec-fetch-dest", "empty"), Refusal::BrowserNotSignedIn),
            (("x-real-ip", "127.0.0.1"), Refusal::Proxied),
            (("forwarded", ""), Refusal::Proxied),
            (
                ("cookie", "omb_session_1_x=t"),
                Refusal::Ended(End::Unknown),
            ),
            (
                ("authorization", "Bearer omb_sess_x"),
                Refusal::Ended(End::Unknown),
            ),
            (("x-openmausbot-companion-auth", "x"), Refusal::NotPorted),
        ] {
            assert_eq!(judged(&[local, header]), Err(why), "{header:?}");
        }
        assert_eq!(
            judged(&[local, ("origin", "http://127.0.0.1:5173")]),
            Ok(())
        );
    }

    #[test]
    fn another_servers_cookie_or_token_is_no_credential_here() {
        for header in [
            ("cookie", "a=b"),
            ("cookie", "omb_session_2_x=t"),
            ("cookie", "omb_session_1_x="),
            ("authorization", "Bearer x"),
            ("authorization", "Basic omb_sess_x"),
        ] {
            assert_eq!(
                judged(&[("host", "localhost"), header]),
                Ok(()),
                "{header:?}"
            );
        }
    }
}
