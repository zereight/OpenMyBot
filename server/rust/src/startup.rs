//! Small things the app asks as it starts (`/api/auth/session` in server/index.ts, `loadBrand` in server/brand.ts,
//! server/routes/live.ts and server/themes/routes.ts). Each answers only where the data alone settles it.

use std::fs;
use std::path::Path;

use hyper::StatusCode;
use serde_json::{Value, json};

use crate::reply::{self, Reply};

fn not_ported(why: &str) -> Reply {
    reply::error(StatusCode::NOT_IMPLEMENTED, why)
}

/// What a local program is told. A signed-in device is told more, which is not ported.
pub fn session(environment: &str, signed_in: bool) -> Reply {
    if signed_in {
        return not_ported("what a signed-in device is told is not ported to omb-server");
    }
    reply::json(
        StatusCode::OK,
        &json!({ "kind": "loopback", "scopes": ["admin", "client"], "environmentId": environment }),
    )
}

pub fn brand(data: &Path) -> Reply {
    let file = data.join("brand.json");
    if file.exists() || std::env::var_os("OMB_BRAND_FILE").is_some() {
        return not_ported("a brand file is not ported to omb-server");
    }
    reply::json(
        StatusCode::OK,
        &json!({ "brand": { "name": "OpenMyBot" }, "source": "default", "file": file.to_string_lossy() }),
    )
}

/// No call runs on this server.
pub fn live_call() -> Reply {
    reply::json(StatusCode::OK, &json!({ "call": Value::Null }))
}

/// Whether anyone wears a theme of their own.
fn worn(themes: &Path) -> bool {
    let Ok(people) = fs::read_dir(themes) else {
        return false;
    };
    people.flatten().any(|person| {
        let active = fs::read(person.path().join("active.json")).ok();
        let active = active.and_then(|json| serde_json::from_slice::<Value>(&json).ok());
        active.is_some_and(|active| active["id"].is_string())
    })
}

pub fn theme(data: &Path) -> Reply {
    if worn(&data.join("themes")) {
        return not_ported("a theme of your own is not ported to omb-server");
    }
    reply::json(StatusCode::OK, &json!({ "id": null, "theme": null }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_data_does_not_settle_is_not_answered() {
        let data = std::env::temp_dir().join(format!("omb-start-{}", crate::engine::uuid()));
        fs::create_dir_all(data.join("themes/owner")).unwrap();
        assert_eq!(theme(&data).status(), StatusCode::OK);
        assert_eq!(brand(&data).status(), StatusCode::OK);
        fs::write(data.join("themes/owner/active.json"), r#"{"id":null}"#).unwrap();
        assert_eq!(theme(&data).status(), StatusCode::OK);
        fs::write(data.join("themes/owner/active.json"), r#"{"id":"neon"}"#).unwrap();
        fs::write(data.join("brand.json"), "{}").unwrap();
        assert_eq!(theme(&data).status(), StatusCode::NOT_IMPLEMENTED);
        assert_eq!(brand(&data).status(), StatusCode::NOT_IMPLEMENTED);
        assert_eq!(session("e", true).status(), StatusCode::NOT_IMPLEMENTED);
        fs::remove_dir_all(data).unwrap();
    }
}
