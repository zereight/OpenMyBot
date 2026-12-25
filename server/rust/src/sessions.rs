//! Signed-in devices, as sessions.json holds them (server/sessions.ts). Read once at start: this server opens, renews and
//! ends none of them.

use std::fs;
use std::path::Path;
use std::time::SystemTime;

use serde::Deserialize;
use sha2::{Digest, Sha256};

const ENDED_KEEP_MS: f64 = 30.0 * 24.0 * 3_600_000.0;

#[derive(Default, Deserialize)]
pub struct Sessions {
    sessions: Vec<Session>,
    #[serde(default)]
    ended: Vec<Ended>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    token_hash: String,
    scopes: Vec<String>,
    pub expires_at: f64,
    #[serde(default)]
    pub cookie_only: bool,
    audience: Option<String>,
    email: Option<String>,
    user_id: Option<String>,
    membership_authority: Option<String>,
    team_role: Option<String>,
    owner: Option<String>,
    move_in: Option<String>,
    installation: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ended {
    token_hash: String,
    reason: String,
    at: f64,
}

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum End {
    Expired,
    RoleChanged,
    Revoked,
    InstallationRemoved,
    TeamLeft,
    Unknown,
}

pub fn now() -> f64 {
    let since = SystemTime::UNIX_EPOCH.elapsed();
    since.expect("the clock is past 1970").as_millis() as f64
}

pub struct LocalTime {
    pub weekday: &'static str,
    /// As `YYYY-MM-DD`.
    pub date: String,
    pub hour: i32,
    pub minute: i32,
    /// Seconds east of UTC.
    pub offset: i64,
}

/// `at` in milliseconds, on this computer's clock.
pub fn local_time(at: f64) -> LocalTime {
    let seconds = (at / 1_000.0) as libc::time_t;
    // SAFETY: localtime_r writes only the struct it is given, and every member of an all-zero `tm` is valid.
    let local = unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        libc::localtime_r(&seconds, &mut local);
        local
    };
    let days = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    LocalTime {
        weekday: days[local.tm_wday as usize],
        date: format!(
            "{:04}-{:02}-{:02}",
            local.tm_year + 1900,
            local.tm_mon + 1,
            local.tm_mday
        ),
        hour: local.tm_hour,
        minute: local.tm_min,
        offset: local.tm_gmtoff,
    }
}

/// The name of this computer's time zone, such as `Asia/Seoul`, where it says.
pub fn time_zone() -> Option<String> {
    let set = std::env::var("TZ").ok();
    let link = || Some(fs::read_link("/etc/localtime").ok()?.to_str()?.to_owned());
    let zone = set.filter(|zone| !zone.is_empty()).or_else(link)?;
    let zone = zone
        .split_once("zoneinfo/")
        .map_or(&*zone, |(_, name)| name);
    Some(zone.trim_start_matches(':').to_owned())
}

fn digest(token: &str) -> String {
    let bytes = Sha256::digest(token);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn same(a: &str, b: &str) -> bool {
    let differing = a
        .bytes()
        .zip(b.bytes())
        .fold(0, |all, (a, b)| all | (a ^ b));
    a.len() == b.len() && differing == 0
}

impl Sessions {
    pub fn read(data: &Path) -> Result<Self, String> {
        let file = data.join("sessions.json");
        if !file.exists() {
            return Ok(Self::default());
        }
        let text = fs::read(&file).map_err(|error| format!("{}: {error}", file.display()))?;
        serde_json::from_slice(&text).map_err(|error| format!("{}: {error}", file.display()))
    }

    pub fn authenticate(&self, token: &str) -> Result<&Session, End> {
        let (hash, now) = (digest(token), now());
        if let Some(session) = self
            .sessions
            .iter()
            .find(|one| same(&one.token_hash, &hash))
        {
            return if session.expires_at > now {
                Ok(session)
            } else {
                Err(End::Expired)
            };
        }
        let ended = self
            .ended
            .iter()
            .rev()
            .find(|one| same(&one.token_hash, &hash));
        Err(match ended {
            Some(ended) if now - ended.at < ENDED_KEEP_MS => match ended.reason.as_str() {
                "session_expired" => End::Expired,
                "session_role_changed" => End::RoleChanged,
                "installation_removed" => End::InstallationRemoved,
                "team_left" => End::TeamLeft,
                _ => End::Revoked,
            },
            _ => End::Unknown,
        })
    }
}

impl Session {
    /// Tells this session from every other one.
    pub fn key(&self) -> &str {
        &self.token_hash
    }

    /// The server's own person on another device, who sees everything. What anyone else sees is narrowed by rules that
    /// are not ported.
    pub fn owners_own(&self) -> bool {
        self.scopes.iter().any(|scope| scope == "admin")
            && self.audience.as_deref() != Some("guest")
            && [
                &self.email,
                &self.user_id,
                &self.membership_authority,
                &self.team_role,
                &self.owner,
                &self.move_in,
                &self.installation,
            ]
            .into_iter()
            .all(Option::is_none)
    }

    pub fn chats(&self) -> bool {
        self.scopes.iter().any(|scope| scope == "client")
    }
}

/// `sessionCookieName` in server/request-auth.ts: a cookie belongs to a host, not to a port, so its name carries both the
/// port and this server's id.
pub fn cookie_name(port: u16, environment: &str) -> String {
    let id: String = environment
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(12)
        .collect();
    format!("omb_session_{port}_{id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(more: &str) -> Session {
        let json = format!(r#"{{"tokenHash":"","scopes":["admin","client"],"expiresAt":1{more}}}"#);
        serde_json::from_str(&json).unwrap()
    }

    #[test]
    fn only_the_owners_own_device_sees_everything() {
        for own in [
            "",
            r#","audience":"own""#,
            r#","cookieOnly":true"#,
            r#","token":true"#,
        ] {
            assert!(session(own).owners_own(), "{own}");
        }
        for other in [
            r#","audience":"guest""#,
            r#","email":"a@b.test""#,
            r#","userId":"x""#,
            r#","membershipAuthority":"team""#,
            r#","teamRole":"owner""#,
            r#","owner":"a@b.test""#,
            r#","moveIn":"bot""#,
            r#","installation":"mbx_x""#,
        ] {
            assert!(!session(other).owners_own(), "{other}");
        }
        let chat = r#"{"tokenHash":"","scopes":["client"],"expiresAt":1}"#;
        assert!(!serde_json::from_str::<Session>(chat).unwrap().owners_own());
    }

    #[test]
    fn a_cookie_is_named_for_the_port_and_the_server() {
        assert_eq!(
            cookie_name(8799, "8e51ecc7-94ab-404f-b2d1"),
            "omb_session_8799_8e51ecc794ab"
        );
    }
}
