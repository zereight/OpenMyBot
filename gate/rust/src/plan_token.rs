use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use crate::json::utf16_len;

const MAX_UNITS: usize = 16_384;

/// What the run's token bridge answers to its secret: everything it sent before it closed or went quiet for
/// `quiet`, and whether the exchange ended cleanly. Nothing is answered for an empty or oversized reply.
pub fn request(socket_path: &str, secret: &str, quiet: Duration) -> (Option<String>, bool) {
    let Ok(mut socket) = UnixStream::connect(socket_path) else {
        return (None, false);
    };
    let mut clean = socket.set_read_timeout(Some(quiet)).is_ok()
        && socket.write_all(format!("{secret}\n").as_bytes()).is_ok();
    let mut reply = Vec::new();
    let mut chunk = [0u8; 4096];
    while clean {
        match socket.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                reply.extend_from_slice(&chunk[..read]);
                if utf16_len(&String::from_utf8_lossy(&reply)) > MAX_UNITS {
                    return (None, false);
                }
            }
            Err(error) => {
                clean = matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                );
                break;
            }
        }
    }
    let reply = String::from_utf8_lossy(&reply).into_owned();
    if reply.is_empty() {
        return (None, false);
    }
    (Some(reply), clean)
}
