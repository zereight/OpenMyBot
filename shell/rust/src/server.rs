use std::{
    io,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    thread,
    time::{Duration, Instant},
};

use crate::{channel::Channel, computer, keychain, saved_keys};

const BOOT_TIMEOUT: Duration = Duration::from_secs(120);
const STOP_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(50);

#[derive(Clone)]
pub struct Server {
    pid: i32,
    port: u16,
    owner_token: String,
    exit: Arc<OnceLock<Option<i32>>>,
}

impl Server {
    pub fn start(
        node: &Path,
        entry: &Path,
        ui: &Path,
        user_data: &Path,
        home: &Path,
        port: u16,
        exited: impl FnOnce(Option<i32>) + Send + 'static,
    ) -> io::Result<Self> {
        let channel = Channel::open()?;
        let saved =
            saved_keys::Store::open(user_data, || keychain::safe_storage_password(user_data));
        if let saved_keys::Store::Unreadable(why) = &saved {
            eprintln!("omb-shell: saved keys are not loaded this run: {why}");
        }
        let mut command = Command::new(node);
        command
            .arg(entry)
            .env("OMB_PORT", port.to_string())
            .env("OMB_STATIC_DIR", ui)
            .env("OMB_USER_DATA", user_data)
            .stdin(Stdio::null());
        for name in saved_keys::NEVER_INHERITED {
            command.env_remove(name);
        }
        command.envs(saved.server_env());
        channel.hand_to(&mut command);
        let mut child = command.spawn()?;
        let owner_token = {
            let home = home.to_owned();
            channel.start(saved.boat_sign_in(), computer::LOOK_EVERY, move || {
                computer::grant(&home)
            })?
        };
        let pid = child.id() as i32;
        let exit = Arc::new(OnceLock::new());
        let seen = exit.clone();
        thread::spawn(move || {
            let code = child.wait().ok().and_then(|status| status.code());
            let _ = seen.set(code);
            exited(code);
        });
        Ok(Self {
            pid,
            port,
            owner_token,
            exit,
        })
    }

    pub fn owner_token(&self) -> &str {
        &self.owner_token
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn wait_until_listening(&self) -> Result<(), String> {
        let health = format!("{}/api/health", self.origin());
        let started = Instant::now();
        while started.elapsed() < BOOT_TIMEOUT {
            if let Some(code) = self.exit.get() {
                return Err(format!("the server exited before it listened ({code:?})"));
            }
            let answer = ureq::get(&health)
                .timeout(Duration::from_secs(2))
                .call()
                .ok()
                .and_then(|response| response.into_string().ok())
                .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok());
            if answer.is_some_and(|body| body["app"] == "openmausbot") {
                return Ok(());
            }
            thread::sleep(POLL * 4);
        }
        Err(format!(
            "the server did not listen on port {} within {} s",
            self.port,
            BOOT_TIMEOUT.as_secs()
        ))
    }

    pub fn stop(&self) {
        if self.exit.get().is_some() {
            return;
        }
        unsafe { libc::kill(self.pid, libc::SIGTERM) };
        let asked = Instant::now();
        while self.exit.get().is_none() {
            if asked.elapsed() > STOP_TIMEOUT {
                unsafe { libc::kill(self.pid, libc::SIGKILL) };
                return;
            }
            thread::sleep(POLL);
        }
    }
}
