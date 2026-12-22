use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, MutexGuard},
    thread,
};

use serde_json::{Map, Value, json};

use crate::saved_keys::Keys;

const SERVICE: &str = include_str!("account.mjs");
const ENDED: &str = "The sign-in could not be finished. Try again.";

pub type Password = Arc<dyn Fn() -> Result<Vec<u8>, String> + Send + Sync>;
type Answer = Box<dyn FnOnce(Result<Value, String>) + Send>;

/// The MausBot sign-in phones use to reach this computer from anywhere. The work is the desktop app's own code
/// (`electron/companion-account-service.mjs`) in a Node that starts with the first question and leaves when none came
/// for a while; the sign-in itself is kept here, in the store of saved keys. The page only ever hears a state.
#[derive(Clone)]
pub struct Account(Arc<Shared>);

struct Shared {
    node: PathBuf,
    tools: PathBuf,
    version: String,
    keys: Arc<Mutex<Keys>>,
    password: Password,
    /// What the relay's token and the phones' alerts are asked for with came, changed or went.
    changed: Box<dyn Fn() + Send + Sync>,
    service: Mutex<Option<Service>>,
}

struct Service {
    run: u64,
    asks: ChildStdin,
    waiting: HashMap<u64, Answer>,
    last: u64,
}

fn held<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|held| held.into_inner())
}

/// The sign-in's own fields: nothing else in the store is told or changed.
fn is_account_field(name: &str) -> bool {
    name.starts_with("companion") || name.starts_with("managedCompanion")
}

impl Account {
    pub fn new(
        node: PathBuf,
        tools: PathBuf,
        version: String,
        keys: Arc<Mutex<Keys>>,
        password: Password,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(Shared {
            node,
            tools,
            version,
            keys,
            password,
            changed: Box::new(changed),
            service: Mutex::default(),
        }))
    }

    pub fn ask(&self, name: &str, args: &[Value], answer: Answer) {
        let mut service = held(&self.0.service);
        if service.is_none() {
            match self.start() {
                Ok(started) => *service = Some(started),
                Err(why) => {
                    eprintln!("omb-shell: the sign-in service did not start: {why}");
                    return answer(Err(ENDED.to_owned()));
                }
            }
        }
        if let Some(service) = service.as_mut() {
            service.last += 1;
            let ask = json!({ "id": service.last, "name": name, "args": args });
            service.waiting.insert(service.last, answer);
            let _ = service.say(&ask);
        }
    }

    fn start(&self) -> std::io::Result<Service> {
        let shared = &self.0;
        let mut command = Command::new(&shared.node);
        command
            .args(["--input-type=module", "-e", SERVICE])
            .arg(&shared.tools)
            .arg(&shared.version)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        for name in ["HOME", "TMPDIR", "PATH", "OMB_CONTROL_PLANE_URL"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut process = command.spawn()?;
        let (Some(asks), Some(said)) = (process.stdin.take(), process.stdout.take()) else {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        };
        let run = u64::from(process.id());
        let mut service = Service {
            run,
            asks,
            waiting: HashMap::new(),
            last: 0,
        };
        service.say(&json!({ "saved": held(&shared.keys).store.part(is_account_field) }))?;
        let this = self.clone();
        thread::spawn(move || {
            for line in BufReader::new(said).lines().map_while(Result::ok) {
                if let Ok(message) = serde_json::from_str(&line) {
                    this.hear(&message);
                }
            }
            let _ = process.wait();
            let ended = held(&this.0.service).take_if(|service| service.run == run);
            for (_, answer) in ended.into_iter().flat_map(|service| service.waiting) {
                answer(Err(ENDED.to_owned()));
            }
        });
        Ok(service)
    }

    fn hear(&self, message: &Value) {
        if let Some(changed) = message["changed"].as_object() {
            let error = self.keep(changed).err();
            if let Some(service) = held(&self.0.service).as_mut() {
                let _ = service.say(&json!({ "write": message["write"], "error": error }));
            }
            return;
        }
        let answer = message["id"].as_u64().and_then(|id| {
            held(&self.0.service)
                .as_mut()
                .and_then(|service| service.waiting.remove(&id))
        });
        if let Some(answer) = answer {
            answer(match message["error"].as_str() {
                Some(why) => Err(why.to_owned()),
                None => Ok(message["value"].clone()),
            });
        }
    }

    fn keep(&self, changed: &Map<String, Value>) -> Result<(), String> {
        if !changed.keys().all(|name| is_account_field(name)) {
            return Err("only the sign-in's own fields can be changed".to_owned());
        }
        held(&self.0.keys).change_all(changed, || (self.0.password)())?;
        let theirs = [
            "companionInstallationCredential",
            "companionAccountCleanupPending",
        ];
        if theirs.iter().any(|field| changed.contains_key(*field)) {
            (self.0.changed)();
        }
        Ok(())
    }
}

impl Service {
    fn say(&mut self, message: &Value) -> std::io::Result<()> {
        self.asks.write_all(format!("{message}\n").as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader},
        path::Path,
        process::{Command, Stdio},
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
        time::Duration,
    };

    use serde_json::{Map, Value, json};

    use super::Account;
    use crate::{relay_token::is_installation_credential, saved_keys::Keys};

    const HERE: &str = env!("CARGO_MANIFEST_DIR");

    #[test]
    fn signs_in_and_out_and_keeps_every_other_key() {
        let folder = std::env::temp_dir().join(format!("omb-shell-account-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let mut accounts = Command::new("node")
            .arg(Path::new(HERE).join("tests/accounts.mjs"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut address = String::new();
        BufReader::new(accounts.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        // Read by no other test: only this service is handed it.
        unsafe { std::env::set_var("OMB_CONTROL_PLANE_URL", address.trim()) };

        let password = || Ok(b"a test password".to_vec());
        let mut keys = Keys::open(&folder, password);
        keys.change("openaiApiKey", "sk-kept", password).unwrap();
        let keys = Arc::new(Mutex::new(keys));
        let changes = Arc::new(AtomicUsize::new(0));
        let seen = changes.clone();
        let account = Account::new(
            "node".into(),
            Path::new(HERE).join("../../electron"),
            "0.1.205".to_owned(),
            keys.clone(),
            Arc::new(password),
            move || {
                seen.fetch_add(1, Ordering::Relaxed);
            },
        );
        let ask = |name: &str, args: Value| {
            let (answer, answered) = mpsc::channel();
            account.ask(
                name,
                args.as_array().unwrap(),
                Box::new(move |told| answer.send(told).unwrap()),
            );
            answered.recv_timeout(Duration::from_secs(20)).unwrap()
        };
        let reopened = || Keys::open(&folder, password).store;

        assert_eq!(
            ask("state", json!([])).unwrap(),
            json!({ "available": true, "status": "signed-out" })
        );
        assert!(ask("requestCode", json!(["nobody"])).is_err());
        assert_eq!(
            ask("requestCode", json!(["ada@example.com"])).unwrap()["email"],
            "ada@example.com"
        );
        assert!(ask("verifyCode", json!(["ada@example.com", "00000000"])).is_err());
        let signed_in = ask("verifyCode", json!(["ada@example.com", "1234 5678"])).unwrap();
        assert_eq!(
            signed_in,
            json!({ "available": true, "status": "ready", "email": "ada@example.com" })
        );
        let credential = reopened()
            .saved("companionInstallationCredential")
            .map(str::to_owned);
        assert!(credential.is_some_and(|credential| is_installation_credential(&credential)));
        assert_eq!(changes.load(Ordering::Relaxed), 1);

        assert_eq!(
            ask("signOut", json!([])).unwrap()["status"],
            json!("signed-out")
        );
        let left = reopened();
        assert_eq!(left.saved("companionInstallationCredential"), None);
        assert_eq!(left.saved("companionAccountToken"), None);
        assert_eq!(left.saved("openaiApiKey"), Some("sk-kept"));
        assert_eq!(changes.load(Ordering::Relaxed), 3);

        assert!(ask("constructor", json!([])).is_err());
        let foreign = Map::from_iter([("openaiApiKey".to_owned(), json!("x"))]);
        assert!(account.keep(&foreign).is_err());
        accounts.kill().unwrap();
        accounts.wait().unwrap();
    }
}
