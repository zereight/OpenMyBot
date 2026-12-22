use std::{
    io,
    net::{IpAddr, Ipv4Addr, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use objc2::{msg_send, runtime::NSObjectProtocol, sel};
use wry::{WebView, WebViewExtMacOS};

const LOOK_AGAIN_FOR: Duration = Duration::from_secs(1);
const SYSTEM: &str = "/System/";
const NETWORKING: &str = "/com.apple.WebKit.Networking";

/// Which connections to the server's port are this window's own. A web view's requests all leave from one WebKit
/// process, whose number the web view gives; the kernel says whether that process holds the other end of a connection.
/// Nothing is presented, so there is nothing a page, another local server or a file could give away.
#[derive(Clone, Default)]
pub struct OwnWindow(Arc<AtomicI32>);

impl OwnWindow {
    /// Asked on the main thread, once the web view has started its networking process and again after that one died.
    pub fn look(&self, webview: &WebView) -> Result<(), String> {
        let store = unsafe { webview.webview().configuration().websiteDataStore() };
        if !store.respondsToSelector(sel!(_networkProcessIdentifier)) {
            return Err(
                "this macOS does not say which process the window connects from".to_owned(),
            );
        }
        let pid: i32 = unsafe { msg_send![&*store, _networkProcessIdentifier] };
        if pid <= 0 {
            return Err("the window's networking process is not running".to_owned());
        }
        self.0.store(pid, Ordering::Relaxed);
        Ok(())
    }

    /// `look_again` has the main thread look; a window whose networking process was replaced is found by it.
    pub fn made(&self, connection: &TcpStream, look_again: impl FnOnce()) -> bool {
        let (Ok(from), Ok(to)) = (connection.peer_addr(), connection.local_addr()) else {
            return false;
        };
        if from.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
            return false;
        }
        let mut pid = self.0.load(Ordering::Relaxed);
        if pid == 0 {
            return false;
        }
        if !webkit_networking(pid) {
            look_again();
            let asked = Instant::now();
            while self.0.load(Ordering::Relaxed) == pid && asked.elapsed() < LOOK_AGAIN_FOR {
                thread::sleep(Duration::from_millis(10));
            }
            pid = self.0.load(Ordering::Relaxed);
        }
        webkit_networking(pid) && holds(pid, from.port(), to.port()).unwrap_or(false)
    }
}

/// The number alone could since have gone to another program; only the system's own copy lives under /System.
fn webkit_networking(pid: i32) -> bool {
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    let path = String::from_utf8_lossy(&path[..length.max(0) as usize]);
    path.starts_with(SYSTEM) && path.ends_with(NETWORKING)
}

/// `struct socket_fdinfo` of <sys/proc_info.h>, as far as a TCP socket's ports.
#[repr(C)]
struct SocketInfo {
    before_kind: [u8; 256],
    kind: i32,
    _reserved: u32,
    foreign_port: i32,
    local_port: i32,
    rest: [u8; 520],
}

const PROC_PIDFDSOCKETINFO: i32 = 3;
const SOCKINFO_TCP: i32 = 2;
const _: () = assert!(size_of::<SocketInfo>() == 792);

fn holds(pid: i32, local_port: u16, foreign_port: u16) -> io::Result<bool> {
    let port = |raw: i32| u16::from_be(raw as u16);
    Ok(descriptors(pid)?.into_iter().any(|descriptor| {
        let mut info: SocketInfo = unsafe { std::mem::zeroed() };
        let size = size_of::<SocketInfo>() as i32;
        let read = unsafe {
            libc::proc_pidfdinfo(
                pid,
                descriptor,
                PROC_PIDFDSOCKETINFO,
                (&raw mut info).cast(),
                size,
            )
        };
        read == size
            && info.kind == SOCKINFO_TCP
            && port(info.local_port) == local_port
            && port(info.foreign_port) == foreign_port
    }))
}

fn descriptors(pid: i32) -> io::Result<Vec<i32>> {
    const EACH: usize = size_of::<libc::proc_fdinfo>();
    let mut room = 256;
    loop {
        let mut listed = Vec::<libc::proc_fdinfo>::with_capacity(room);
        let bytes = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                listed.as_mut_ptr().cast(),
                (room * EACH) as i32,
            )
        };
        if bytes <= 0 {
            return Err(io::Error::last_os_error());
        }
        let count = bytes as usize / EACH;
        if count == room {
            room *= 2;
            continue;
        }
        unsafe { listed.set_len(count) };
        return Ok(listed.into_iter().map(|one| one.proc_fd).collect());
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::{TcpListener, TcpStream},
        sync::atomic::Ordering,
    };

    use super::{OwnWindow, holds, webkit_networking};

    #[test]
    fn tells_which_process_holds_the_other_end() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap();
        let caller = TcpStream::connect(to).unwrap();
        let from = caller.local_addr().unwrap().port();
        let _accepted = listener.accept().unwrap();
        let me = std::process::id() as i32;
        assert!(holds(me, from, to.port()).unwrap());
        assert!(!holds(me, from, to.port() ^ 1).unwrap());
        assert!(!holds(me, from ^ 1, to.port()).unwrap());

        let mut other = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert!(!holds(other.id() as i32, from, to.port()).unwrap_or(false));
        other.kill().unwrap();
        other.wait().unwrap();
    }

    #[test]
    fn a_program_that_is_not_webkits_is_never_the_window() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let _caller = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        let me = std::process::id() as i32;
        assert!(!webkit_networking(me));

        let window = OwnWindow::default();
        assert!(!window.made(&accepted, || panic!("there is no window to look at yet")));
        window.0.store(me, Ordering::Relaxed);
        let mut looked = false;
        assert!(!window.made(&accepted, || looked = true));
        assert!(looked);
    }
}
