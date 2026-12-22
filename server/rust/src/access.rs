//! Who a request comes from, as `resolveRequestAuth` in server/request-auth.ts judges it for a self-hosted server with
//! no desktop token. Sessions are not ported: a request that presents a credential is refused, never read as the owner.

use hyper::header::{AUTHORIZATION, COOKIE, HOST, ORIGIN, UPGRADE};
use hyper::{HeaderMap, StatusCode};
use serde_json::json;
use std::net::Ipv4Addr;
use url::Url;

use crate::reply::{self, Reply};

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
    SessionsNotPorted,
    Proxied,
    HostNotLoopback,
    CrossOrigin,
    BrowserNotSignedIn,
}

impl Refusal {
    pub fn reply(self) -> Reply {
        let (status, key, error) = match self {
            Self::SessionsNotPorted => {
                return reply::error(
                    StatusCode::NOT_IMPLEMENTED,
                    "sessions are not ported to omb-server",
                );
            }
            Self::Proxied => (
                StatusCode::FORBIDDEN,
                "proxyPair",
                "forbidden: this request came through a proxy (pair this device to use the server remotely)",
            ),
            Self::HostNotLoopback => (
                StatusCode::FORBIDDEN,
                "loopbackPair",
                "forbidden: loopback host required (pair this device to use the server remotely)",
            ),
            Self::CrossOrigin => (
                StatusCode::FORBIDDEN,
                "crossOrigin",
                "forbidden: cross-origin request",
            ),
            Self::BrowserNotSignedIn => (
                StatusCode::UNAUTHORIZED,
                "browserNotSignedIn",
                "unauthorized: this browser is not signed in. Open the sign-in link that openmausbot serve or openmausbot pair prints on this computer, or pair it with a code from Settings → Devices",
            ),
        };
        reply::json(
            status,
            &json!({ "error": error, "errorKey": format!("serverError.auth.{key}") }),
        )
    }
}

/// Only for a listener bound to loopback, where every peer is this machine.
pub fn owner(headers: &HeaderMap) -> Result<(), Refusal> {
    let presents = |name: &str| headers.contains_key(name);
    if presents(AUTHORIZATION.as_str())
        || presents(COOKIE.as_str())
        || presents("x-openmausbot-companion-auth")
    {
        return Err(Refusal::SessionsNotPorted);
    }
    if PROXY_HEADERS.into_iter().any(presents) {
        return Err(Refusal::Proxied);
    }
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    if !text(HOST).is_some_and(loopback_host) {
        return Err(Refusal::HostNotLoopback);
    }
    if presents(ORIGIN.as_str()) && !text(ORIGIN).is_some_and(loopback_origin) {
        return Err(Refusal::CrossOrigin);
    }
    let socket = text(UPGRADE).is_some_and(|value| value.eq_ignore_ascii_case("websocket"));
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
        owner(
            &headers
                .iter()
                .map(|(name, value)| {
                    (
                        HeaderName::from_bytes(name.as_bytes()).unwrap(),
                        value.parse().unwrap(),
                    )
                })
                .collect(),
        )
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
            (("cookie", "a=b"), Refusal::SessionsNotPorted),
            (("authorization", "Bearer x"), Refusal::SessionsNotPorted),
            (
                ("x-openmausbot-companion-auth", "x"),
                Refusal::SessionsNotPorted,
            ),
        ] {
            assert_eq!(judged(&[local, header]), Err(why), "{header:?}");
        }
        assert_eq!(
            judged(&[local, ("origin", "http://127.0.0.1:5173")]),
            Ok(())
        );
    }
}
