use std::{os::unix::net::UnixStream, path::Path, time::Duration};

use serde_json::{Value, json};

const DRIVER: &str = "/Applications/CuaDriver.app/Contents/MacOS/cua-driver";
const SOCKET: &str = "Library/Caches/cua-driver/cua-driver.sock";

pub const LOOK_EVERY: Duration = Duration::from_secs(15);

pub fn grant(home: &Path) -> Value {
    let socket = home.join(SOCKET);
    let running = Path::new(DRIVER).exists() && UnixStream::connect(&socket).is_ok();
    describe(home, running)
}

fn describe(home: &Path, running: bool) -> Value {
    let connection = if running {
        json!({
            "mode": "standalone",
            "socketPath": home.join(SOCKET),
            "mcpCommand": DRIVER,
            "mcpArgs": ["mcp"],
            "mcpEnv": {
                "CUA_DRIVER_RS_TELEMETRY_ENABLED": "false",
                "CUA_DRIVER_RS_UPDATE_CHECK": "false",
            },
        })
    } else {
        json!({
            "mode": "unavailable",
            "reason": "CuaDriver is not running. Open CuaDriver, then ask again in a moment",
        })
    };
    json!({ "type": "openmausbot:local-computer", "connection": connection })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::Value;

    use super::describe;

    #[test]
    fn says_what_the_server_is_tested_to_read() {
        let shared: Value =
            serde_json::from_str(include_str!("../tests/vectors/local-computer/grants.json"))
                .unwrap();
        let home = Path::new(shared["home"].as_str().unwrap());
        assert_eq!(describe(home, true), shared["running"]);
        assert_eq!(describe(home, false), shared["stopped"]);
    }
}
