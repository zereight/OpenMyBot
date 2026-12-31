use std::collections::HashSet;
use std::fs;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use url::Url;

use crate::{backup, usage_limit};

const DEFAULT_RETRY_DELAY: Duration = Duration::from_secs(3);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const STOP_POLL: Duration = Duration::from_millis(50);

const CONNECTION_REFUSED: [&str; 3] = [
    "econnrefused",
    "connection refused",
    "err_connection_refused",
];

const EXTRA_SIGN_INS: [&str; 5] = [
    "invalid_api_key",
    "401 unauthorized",
    "account is logged out",
    "session has expired",
    "please log in",
];

const EXTRA_PLANS: [&str; 5] = [
    "not included in your",
    "plan does not include",
    "insufficient_quota",
    "credit balance is too low",
    "billing hard limit",
];

const MODEL_UNSUPPORTED: [&str; 8] = [
    "model not found",
    "model_not_found",
    "unknown model",
    "invalid model",
    "unsupported model",
    "no such model",
    "pi did not confirm the selected model",
    "is not available for your account",
];

const MODEL_PHRASES: [&str; 4] = [
    "does not exist",
    "not supported",
    "not available",
    "is unavailable",
];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Cause {
    ConnectionRefused,
    SignedOut,
    PlanOrQuota,
    ModelUnsupported,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum IncidentKey {
    ConnectionRefused(String),
    SignedOut(String, String, String),
    PlanOrQuota(String, String, String),
    ModelUnsupported(String, String, String),
}

impl IncidentKey {
    pub fn of(
        cause: Cause,
        target: Option<&str>,
        instance: &str,
        provider: &str,
        model: &str,
    ) -> Self {
        match cause {
            Cause::ConnectionRefused => Self::ConnectionRefused(
                target
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{instance}:{provider}")),
            ),
            Cause::SignedOut => {
                Self::SignedOut(instance.to_owned(), provider.to_owned(), model.to_owned())
            }
            Cause::PlanOrQuota => {
                Self::PlanOrQuota(instance.to_owned(), provider.to_owned(), model.to_owned())
            }
            Cause::ModelUnsupported => {
                Self::ModelUnsupported(instance.to_owned(), provider.to_owned(), model.to_owned())
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoopbackCheck {
    Connected,
    RecoveredAfterRetry,
    Refused,
    Stopped,
}

#[derive(Default)]
pub struct Preflight(Mutex<HashSet<IncidentKey>>);

impl Preflight {
    pub fn record_failure(&self, key: IncidentKey) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key)
    }

    pub fn clear_target(&self, target: &str) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&IncidentKey::ConnectionRefused(target.to_owned()));
    }

    pub fn clear_model(&self, instance: &str, provider: &str, model: &str) {
        let mut active = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        active.retain(|key| match key {
            IncidentKey::SignedOut(i, p, m)
            | IncidentKey::PlanOrQuota(i, p, m)
            | IncidentKey::ModelUnsupported(i, p, m) => {
                !(i == instance && p == provider && m == model)
            }
            IncidentKey::ConnectionRefused(t) => t != &format!("{instance}:{provider}"),
        });
    }
}

pub fn retry_delay() -> Duration {
    std::env::var("OMB_PREFLIGHT_RETRY_MS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_RETRY_DELAY)
}

pub fn classify(raw: &str, now: i64) -> Option<Cause> {
    let lower = raw.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if has(&CONNECTION_REFUSED) {
        return Some(Cause::ConnectionRefused);
    }
    if has(&backup::SIGN_INS) || has(&EXTRA_SIGN_INS) {
        return Some(Cause::SignedOut);
    }
    let short_retry =
        usage_limit::names_a_time(&lower) && usage_limit::resets_at(raw, now).is_none();
    if !short_retry && (has(&backup::LIMITS) || has(&EXTRA_PLANS)) {
        return Some(Cause::PlanOrQuota);
    }
    if has(&MODEL_UNSUPPORTED) || (lower.contains("model") && has(&MODEL_PHRASES)) {
        return Some(Cause::ModelUnsupported);
    }
    None
}

pub fn guidance(language: &str, cause: Cause, target: Option<&str>) -> String {
    let ko = language.trim().to_ascii_lowercase().starts_with("ko");
    match (ko, cause) {
        (true, Cause::ConnectionRefused) => match target {
            Some(addr) => format!(
                "모델 중계({addr})에 연결할 수 없습니다(재시도 1회 후 실패). 로컬 중계 서버(magpie/bili 등)가 실행 중인지 확인한 뒤 다시 시도하세요."
            ),
            None => "모델 서버에 연결할 수 없습니다(재시도 1회 후 실패). 모델 중계나 네트워크 상태를 확인한 뒤 다시 시도하세요.".into(),
        },
        (false, Cause::ConnectionRefused) => match target {
            Some(addr) => format!(
                "Could not connect to the model proxy at {addr} after 1 retry. Check that the local proxy (e.g. magpie/bili) is running, then try again."
            ),
            None => "Could not connect to the model server after 1 retry. Check the model proxy or network connection, then try again.".into(),
        },
        (true, Cause::SignedOut) => {
            "모델 제공자 인증이 만료되었거나 로그아웃되었습니다. 자동 재시도를 중단했습니다. 해당 제공자에 다시 로그인하거나 API 키를 확인하세요.".into()
        }
        (false, Cause::SignedOut) => {
            "Model provider authentication expired or signed out. Automatic retry is skipped. Sign in again or check your API key.".into()
        }
        (true, Cause::PlanOrQuota) => {
            "현재 요금제 또는 사용량 한도로 인해 모델 호출이 거절되었습니다. 자동 재시도를 중단했습니다. 요금제/한도를 확인하거나 다른 모델로 전환하세요.".into()
        }
        (false, Cause::PlanOrQuota) => {
            "Model call was refused due to plan or usage quota limits. Automatic retry is skipped. Check your plan/quota or switch to another model.".into()
        }
        (true, Cause::ModelUnsupported) => {
            "선택한 모델을 이 계정 또는 제공자에서 사용할 수 없습니다. 자동 재시도를 중단했습니다. 봇 설정에서 지원되는 모델로 변경하세요.".into()
        }
        (false, Cause::ModelUnsupported) => {
            "The selected model is not supported or unavailable for this provider/account. Automatic retry is skipped. Choose a supported model in bot settings.".into()
        }
    }
}

pub fn format_with_guidance(
    language: &str,
    cause: Cause,
    target: Option<&str>,
    raw: &str,
) -> String {
    format!("{} ({raw})", guidance(language, cause, target))
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

pub fn loopback_target(agent_dir: Option<&Path>, provider: &str) -> Option<(String, u16)> {
    let dir = agent_dir?;
    let text = fs::read_to_string(dir.join("models.json")).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    let base = parsed["providers"][provider]["baseUrl"].as_str()?;
    let url = Url::parse(base).ok()?;
    let host = url.host_str()?;
    if !is_loopback_host(host) {
        return None;
    }
    let port = url.port_or_known_default()?;
    Some((host.to_owned(), port))
}

pub fn wait_interruptible(delay: Duration, should_stop: impl Fn() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < delay {
        if should_stop() {
            return false;
        }
        let left = delay.saturating_sub(start.elapsed());
        thread::sleep(left.min(STOP_POLL));
    }
    !should_stop()
}

fn tcp_reachable(host: &str, port: u16) -> bool {
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    let addrs: Vec<SocketAddr> = addrs.collect();
    addrs
        .into_iter()
        .any(|addr| TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).is_ok())
}

pub fn check_loopback(
    target: &(String, u16),
    retry_delay: Duration,
    should_stop: impl Fn() -> bool,
) -> LoopbackCheck {
    if tcp_reachable(&target.0, target.1) {
        return LoopbackCheck::Connected;
    }
    if !wait_interruptible(retry_delay, should_stop) {
        return LoopbackCheck::Stopped;
    }
    if tcp_reachable(&target.0, target.1) {
        LoopbackCheck::RecoveredAfterRetry
    } else {
        LoopbackCheck::Refused
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn classifies_four_causes_and_ignores_transient_or_unrelated_errors() {
        let now = 1_700_000_000_000;
        assert_eq!(
            classify("fetch failed: connect ECONNREFUSED 127.0.0.1:3425", now),
            Some(Cause::ConnectionRefused)
        );
        assert_eq!(
            classify("HTTP 401: not signed in, please sign in again", now),
            Some(Cause::SignedOut)
        );
        assert_eq!(
            classify("This model is not included in your weekly usage.", now),
            Some(Cause::PlanOrQuota)
        );
        assert_eq!(
            classify("Pi did not confirm the selected model", now),
            Some(Cause::ModelUnsupported)
        );
        assert_eq!(
            classify("The model `foo/bar` does not exist", now),
            Some(Cause::ModelUnsupported)
        );
        assert_eq!(classify("429 quota exceeded, retry in 12s", now), None);
        assert_eq!(
            classify("This chat's working folder no longer exists: /tmp/x", now),
            None
        );
        assert_eq!(classify("This option is not supported by bash", now), None);
        assert_eq!(classify("HTTP 500 internal server error", now), None);
    }

    #[test]
    fn guidance_supports_korean_and_english_and_keeps_raw_error() {
        let raw = "429 usage limit reached, resets in 2 hours";
        let ko = format_with_guidance("ko-KR", Cause::PlanOrQuota, None, raw);
        let en = format_with_guidance("en", Cause::PlanOrQuota, None, raw);
        assert!(ko.contains("요금제") && ko.contains(raw));
        assert!(en.contains("quota") && en.contains(raw));
        assert!(usage_limit::resets_at(&ko, 1_700_000_000_000).is_some());
        assert!(usage_limit::resets_at(&en, 1_700_000_000_000).is_some());
    }

    #[test]
    fn preflight_deduplicates_incidents_and_resets_after_recovery() {
        let state = Preflight::default();
        let conn = IncidentKey::of(
            Cause::ConnectionRefused,
            Some("127.0.0.1:3425"),
            "pi",
            "magpie",
            "m1",
        );
        assert!(state.record_failure(conn.clone()));
        assert!(!state.record_failure(conn.clone()));
        state.clear_target("127.0.0.1:3425");
        assert!(state.record_failure(conn));

        let sign_a = IncidentKey::of(Cause::SignedOut, None, "pi", "magpie", "m1");
        let sign_b = IncidentKey::of(Cause::SignedOut, None, "pi", "magpie", "m2");
        assert!(state.record_failure(sign_a.clone()));
        assert!(state.record_failure(sign_b.clone()));
        assert!(!state.record_failure(sign_a.clone()));
        state.clear_model("pi", "magpie", "m2");
        assert!(!state.record_failure(sign_a.clone()));
        assert!(state.record_failure(sign_b));
        state.clear_model("pi", "magpie", "m1");
        assert!(state.record_failure(sign_a));
    }

    #[test]
    fn loopback_check_retries_once_and_honors_stop() {
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);

        let target = ("127.0.0.1".to_owned(), port);
        assert_eq!(
            check_loopback(&target, Duration::from_millis(60), || false),
            LoopbackCheck::Refused
        );

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            stop_bg.store(true, Ordering::Relaxed);
        });
        let started = Instant::now();
        assert_eq!(
            check_loopback(&target, Duration::from_secs(5), || {
                stop.load(Ordering::Relaxed)
            }),
            LoopbackCheck::Stopped
        );
        assert!(started.elapsed() < Duration::from_secs(1));

        let open = TcpListener::bind("127.0.0.1:0").unwrap();
        let open_port = open.local_addr().unwrap().port();
        assert_eq!(
            check_loopback(
                &("127.0.0.1".to_owned(), open_port),
                Duration::from_millis(50),
                || { false }
            ),
            LoopbackCheck::Connected
        );
    }

    #[test]
    fn loopback_target_reads_only_loopback_base_urls() {
        let dir =
            std::env::temp_dir().join(format!("omb-preflight-test-{}", crate::engine::uuid()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("models.json"),
            r#"{"providers":{"magpie":{"baseUrl":"http://127.0.0.1:3425/v1"},"remote":{"baseUrl":"https://api.example.com/v1"}}}"#,
        )
        .unwrap();
        assert_eq!(
            loopback_target(Some(&dir), "magpie"),
            Some(("127.0.0.1".into(), 3425))
        );
        assert_eq!(loopback_target(Some(&dir), "remote"), None);
        let _ = fs::remove_dir_all(&dir);
    }
}
