use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(10);

struct Running {
    server: Child,
    port: u16,
    home: PathBuf,
}

impl Running {
    fn start() -> Self {
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let home = std::env::temp_dir().join(format!("omb-log-{}-{port}", std::process::id()));
        std::fs::create_dir_all(home.join("data")).unwrap();
        let server = Command::new(env!("CARGO_BIN_EXE_omb-server"))
            .args(["--own", "--port", &port.to_string(), "--data"])
            .arg(home.join("data"))
            .arg("--pages")
            .arg(&home)
            .env("HOME", &home)
            .env("OMB_WEBHOOK_PORT", "0")
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let running = Self { server, port, home };
        let asked = Instant::now();
        while TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            assert!(asked.elapsed() < PATIENCE, "the server never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
        running
    }

    fn status(&self, path: &str) -> std::io::Result<String> {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port))?;
        stream.set_read_timeout(Some(PATIENCE))?;
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nhost: 127.0.0.1:{}\r\nconnection: close\r\n\r\n",
            self.port
        )?;
        let mut answer = String::new();
        stream.read_to_string(&mut answer)?;
        Ok(answer.split(' ').nth(1).unwrap_or_default().to_owned())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

#[test]
fn a_log_nobody_takes_holds_up_neither_requests_nor_the_end() {
    let mut running = Running::start();
    let unported = format!("/api/unported/{}", "x".repeat(1000));
    for _ in 0..3000 {
        assert_eq!(running.status(&unported).expect("still answered"), "501");
    }
    assert_eq!(running.status("/api/auth/session").unwrap(), "200");

    let pid = running.server.id().to_string();
    assert!(Command::new("kill").arg(pid).status().unwrap().success());
    let asked = Instant::now();
    while running.server.try_wait().unwrap().is_none() {
        assert!(asked.elapsed() < PATIENCE, "the server never ended");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_log_taken_again_goes_on_and_says_how_much_it_left_out() {
    let mut running = Running::start();
    let unported = format!("/api/unported/{}", "x".repeat(1000));
    for _ in 0..3000 {
        assert_eq!(running.status(&unported).expect("still answered"), "501");
    }
    let log = BufReader::new(running.server.stderr.take().unwrap());
    let mut kept = 0;
    let mut left_out = None;
    for line in log.lines() {
        let line = line.unwrap();
        kept += usize::from(line.contains("/api/unported/"));
        if let Some(told) = line.strip_suffix(" log lines were left out") {
            left_out = told.rsplit(' ').next().unwrap().parse::<usize>().ok();
            break;
        }
    }
    let left_out = left_out.expect("the log says how much it left out");
    assert!(kept > 0 && left_out > 0 && kept + left_out <= 3000);
}

#[test]
fn a_server_that_cannot_start_says_why() {
    let ended = Command::new(env!("CARGO_BIN_EXE_omb-server"))
        .args(["--port", "1"])
        .output()
        .unwrap();
    assert!(!ended.status.success());
    let why = String::from_utf8(ended.stderr).unwrap();
    assert_eq!(why, "omb-server: --data is required; see --help\n");
}
