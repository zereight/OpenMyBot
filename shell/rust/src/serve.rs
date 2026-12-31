use std::{
    fs, io,
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::tailnet::Tailnet;

const PORTS: [u16; 3] = [443, 8443, 10000];
const SETTLE: Duration = Duration::from_millis(2_500);
const STOP_WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(50);

/// A `tailscale serve` in front of this computer's server, so the person's other computers open it over HTTPS. Never
/// Funnel: nothing here is reachable from outside the tailnet. It ends with this value.
pub struct Serve {
    process: Child,
    pub name: String,
    https_port: u16,
    marker: PathBuf,
}

impl Serve {
    /// The first of Tailscale's HTTPS ports nothing holds is taken. `marker` notes the process, so the next run can end
    /// one this run could not.
    pub fn start(tailnet: &Tailnet, port: u16, marker: &Path) -> Result<Self, String> {
        let held = serve_status(&tailnet.cli);
        let https_port = PORTS
            .into_iter()
            .find(|port| !is_taken(&held, *port))
            .ok_or_else(|| format!("ports {PORTS:?} already serve something"))?;
        let process = Command::new(&tailnet.cli)
            .args(arguments(https_port, port))
            .env("TAILSCALE_BE_CLI", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // The Mac app installs its tool as a shell script that starts the real one as a child: both have to end.
            .process_group(0)
            .spawn()
            .map_err(|error| error.to_string())?;
        let mut serve = Self {
            process,
            name: tailnet.name.clone(),
            https_port,
            marker: marker.to_owned(),
        };
        let note =
            json!({ "pid": serve.process.id(), "port": port, "httpsPort": https_port }).to_string();
        if let Err(error) = write_marker(marker, &note) {
            eprintln!("omb-shell: tailscale serve is not noted: {error}");
        }
        let started = Instant::now();
        while started.elapsed() < SETTLE {
            if serve.has_ended() {
                return Err("it stopped at once".to_owned());
            }
            thread::sleep(POLL);
        }
        // It waits on a link that turns certificates on without saying so: only a listed port is served.
        if is_taken(&serve_status(&tailnet.cli), https_port) {
            Ok(serve)
        } else {
            Err("it did not take the port".to_owned())
        }
    }

    pub fn has_ended(&mut self) -> bool {
        !matches!(self.process.try_wait(), Ok(None))
    }

    /// What the server is told of its share. Away from port 443 it keeps listening on the tailnet as well, so addresses
    /// with the server's own port answer too.
    pub fn share(&self) -> Value {
        if self.https_port == 443 {
            json!({ "name": self.name, "served": format!("https://{}", self.name) })
        } else {
            json!({
                "name": self.name, "served": format!("https://{}:{}", self.name, self.https_port),
                "addresses": "interface",
            })
        }
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        end_group(self.process.id() as i32, || {
            !matches!(self.process.try_wait(), Ok(None))
        });
        let _ = fs::remove_file(&self.marker);
    }
}

fn arguments(https_port: u16, port: u16) -> [String; 3] {
    [
        "serve".to_owned(),
        format!("--https={https_port}"),
        format!("http://127.0.0.1:{port}"),
    ]
}

fn end_group(leader: i32, ended: impl FnMut() -> bool) {
    let mut ended = ended;
    unsafe { libc::killpg(leader, libc::SIGTERM) };
    let asked = Instant::now();
    while !(ended() && unsafe { libc::killpg(leader, 0) } != 0) {
        if asked.elapsed() > STOP_WAIT {
            unsafe { libc::killpg(leader, libc::SIGKILL) };
            return;
        }
        thread::sleep(POLL);
    }
}

fn write_marker(marker: &Path, note: &str) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(marker)?;
    io::Write::write_all(&mut file, note.as_bytes())
}

/// Ends the `tailscale serve` an earlier run of this app or the desktop app noted and left. Only a process that still
/// runs exactly the noted command is ended, so a number that went to another program is left alone.
pub fn end_leftover(marker: &Path) {
    let Some(note) = fs::read(marker)
        .ok()
        .and_then(|note| serde_json::from_slice::<Value>(&note).ok())
    else {
        return;
    };
    let number = |name: &str| note[name].as_u64();
    let https_port = number("httpsPort").unwrap_or(443) as u16;
    if let (Some(pid), Some(port)) = (number("pid"), number("port")) {
        let command = arguments(https_port, port as u16).join(" ");
        let pid = pid as i32;
        if pid > 1 && command_line(pid).contains(&command) {
            if unsafe { libc::getpgid(pid) } == pid {
                end_group(pid, || true);
            } else {
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
        }
    }
    let _ = fs::remove_file(marker);
}

fn command_line(pid: i32) -> String {
    Command::new("/bin/ps")
        .args(["-o", "command=", "-p", &pid.to_string()])
        .output()
        .map(|told| String::from_utf8_lossy(&told.stdout).into_owned())
        .unwrap_or_default()
}

fn serve_status(cli: &Path) -> Value {
    Command::new(cli)
        .args(["serve", "status", "--json"])
        .env("TAILSCALE_BE_CLI", "1")
        .output()
        .ok()
        .and_then(|told| serde_json::from_slice(&told.stdout).ok())
        .unwrap_or(Value::Null)
}

/// Whether Tailscale serves anything on `port`, foreground sessions included. An unreadable answer counts as taken: a
/// share the person made is never replaced on a guess.
fn is_taken(status: &Value, port: u16) -> bool {
    let Some(shares) = status.as_object() else {
        return true;
    };
    let holds = |config: &Value| config["TCP"].get(port.to_string()).is_some();
    holds(status)
        || shares
            .get("Foreground")
            .and_then(Value::as_object)
            .is_some_and(|sessions| sessions.values().any(holds))
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::Command,
    };

    use serde_json::json;

    use super::{Serve, end_leftover, is_taken, write_marker};
    use crate::tailnet::Tailnet;

    /// A stand-in for the Mac app's tool: a script that starts the real one without becoming it.
    fn tailscale(name: &str, listed: &str, real: &str) -> (PathBuf, Tailnet) {
        let folder =
            std::env::temp_dir().join(format!("omb-shell-serve-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let write = |name: &str, script: String| {
            let file = folder.join(name);
            fs::write(&file, script).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
            file
        };
        let here = folder.display();
        write(
            "real",
            format!(
                "#!/bin/sh\nif [ \"$2\" = status ]; then if [ -e {here}/up ]; then echo '{listed}'; else echo '{{\"TCP\":{{\"443\":{{}}}}}}'; fi; exit; fi\necho \"$@\" > {here}/asked; echo $$ > {here}/pid; touch {here}/up\n{real}\n"
            ),
        );
        let cli = write("tailscale", format!("#!/bin/sh\n{here}/real \"$@\"\n"));
        let name = "mac.tail1.ts.net".to_owned();
        (
            folder.clone(),
            Tailnet {
                name,
                https: true,
                cli,
            },
        )
    }

    fn runs(folder: &Path) -> bool {
        let pid = fs::read_to_string(folder.join("pid")).unwrap();
        let told = Command::new("/bin/ps")
            .args(["-o", "stat=", "-p", pid.trim()])
            .output()
            .unwrap();
        let state = String::from_utf8(told.stdout).unwrap();
        !state.trim().is_empty() && !state.trim().starts_with('Z')
    }

    const SLEEP: &str = "while :; do sleep 0.1; done";

    #[test]
    fn serves_on_the_first_free_port_and_leaves_nothing_behind() {
        let listed = r#"{"TCP":{"443":{}},"Foreground":{"a":{"TCP":{"8443":{}}}}}"#;
        let (folder, tailnet) = tailscale("ends", listed, SLEEP);
        let marker = folder.join("marker");
        let mut serve = Serve::start(&tailnet, 8799, &marker).unwrap();
        assert_eq!(
            fs::read_to_string(folder.join("asked")).unwrap().trim(),
            "serve --https=8443 http://127.0.0.1:8799"
        );
        assert_eq!(
            serve.share(),
            json!({ "name": "mac.tail1.ts.net", "served": "https://mac.tail1.ts.net:8443", "addresses": "interface" })
        );
        assert!(!serve.has_ended() && marker.exists() && runs(&folder));
        drop(serve);
        assert!(!marker.exists() && !runs(&folder));
    }

    #[test]
    fn a_serve_that_ends_or_takes_no_port_is_none() {
        let (folder, tailnet) = tailscale("stops", "{}", "exit 1");
        assert!(Serve::start(&tailnet, 8799, &folder.join("marker")).is_err());
        let (folder, tailnet) = tailscale("waits", "{}", SLEEP);
        assert!(Serve::start(&tailnet, 8799, &folder.join("marker")).is_err());
        assert!(!runs(&folder) && !folder.join("marker").exists());
    }

    #[test]
    fn ends_only_the_command_an_earlier_run_noted() {
        let listed = r#"{"TCP":{"443":{},"8443":{}}}"#;
        let (folder, tailnet) = tailscale("left", listed, SLEEP);
        let marker = folder.join("marker");
        let left = std::mem::ManuallyDrop::new(Serve::start(&tailnet, 8799, &marker).unwrap());
        let noted = fs::read_to_string(&marker).unwrap();

        write_marker(&marker, &noted.replace("8799", "8800")).unwrap();
        end_leftover(&marker);
        assert!(runs(&folder) && !marker.exists());

        write_marker(&marker, &noted).unwrap();
        end_leftover(&marker);
        assert!(!runs(&folder) && !marker.exists());
        drop(std::mem::ManuallyDrop::into_inner(left));
    }

    #[test]
    fn an_unreadable_answer_counts_as_taken() {
        assert!(is_taken(&json!(null), 443) && is_taken(&json!([]), 443));
        assert!(!is_taken(&json!({}), 443));
        assert!(!is_taken(&json!({ "TCP": { "8443": {} } }), 443));
    }
}
