//! One server per data folder: the lease of electron/data-dir-lease.mjs, in the same file and by the same rules, so this
//! server and a Node one keep each other out. macOS only. Two things are refused here that the original can settle:
//! a record of an older build that names no machine, from another host name, and a delegated start.

use std::ffi::CStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::sessions::now;

const NAME: &str = "openmausbot-server.lease";
const CHILD: &str = ".openmausbot-server-child";
const MAX_REAPERS: usize = 128;

#[derive(Debug)]
pub struct Lease {
    path: PathBuf,
    owner: Record,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    version: u8,
    pid: i32,
    host: String,
    token: String,
    created_at: f64,
    boot: Option<String>,
    uptime: Option<u64>,
    ns: Option<String>,
    start: Option<u64>,
    machine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_token: Option<String>,
}

impl Record {
    fn own(target: Option<&str>) -> Result<Self, String> {
        Ok(Self {
            version: 1,
            pid: std::process::id().cast_signed(),
            host: host_name(),
            token: uuid().map_err(|error| format!("no random token: {error}"))?,
            created_at: now(),
            boot: boot_session(),
            uptime: Some(uptime().as_secs() * 1000),
            ns: None,
            start: None,
            machine: machine_id(),
            target_token: target.map(str::to_owned),
        })
    }

    fn read(path: &Path) -> Result<Option<Self>, String> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        let valid = |record: &Self| {
            record.version == 1
                && record.pid > 0
                && !record.host.is_empty()
                && is_uuid(&record.token)
                && record.created_at > 0.0
        };
        serde_json::from_str(&text)
            .ok()
            .filter(valid)
            .map(Some)
            .ok_or_else(|| {
                format!("{} is not a lease this server understands; not starting, to protect the folder", path.display())
            })
    }

    fn of_this_machine(&self) -> bool {
        if let (Some(theirs), Some(ours)) = (&self.machine, machine_id()) {
            return *theirs == ours;
        }
        self.host == host_name() || (self.boot.is_some() && self.boot == boot_session())
    }

    /// A process number means nothing after a restart, so a record from an earlier one is dead whoever has it now.
    fn alive(&self) -> bool {
        let earlier = match (&self.boot, boot_session()) {
            (Some(theirs), Some(ours)) => *theirs != ours,
            _ => self
                .uptime
                .is_some_and(|then| uptime().as_millis() < u128::from(then)),
        };
        let found = unsafe { libc::kill(self.pid, 0) } == 0;
        !earlier && (found || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH))
    }
}

/// Puts the record at `path` whole or not at all; false when another is there.
fn publish(path: &Path, record: &Record) -> Result<bool, String> {
    let candidate = PathBuf::from(format!(
        "{}.candidate-{}-{}",
        path.display(),
        record.pid,
        record.token
    ));
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&candidate)
        .and_then(|mut file| {
            let text = serde_json::to_string(record).expect("a record is plain JSON");
            writeln!(file, "{text}")?;
            file.sync_all()
        });
    let linked = written.and_then(|()| fs::hard_link(&candidate, path));
    let _ = fs::remove_file(&candidate);
    match linked {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(format!("cannot take {}: {error}", path.display())),
    }
}

impl Lease {
    pub fn take(data: &Path) -> Result<Self, String> {
        let path = data.join(NAME);
        no_live_child(data)?;
        let owner = Record::own(None)?;
        while !publish(&path, &owner)? {
            let Some(current) = Record::read(&path)? else {
                continue;
            };
            if !current.of_this_machine() {
                return Err(format!(
                    "this data folder belongs to a server on another machine ({}); its lease is {}",
                    current.host,
                    path.display()
                ));
            }
            if current.alive() {
                return Err(format!(
                    "OpenMyBot is already using this data folder (process {}); close it first",
                    current.pid
                ));
            }
            if !retire(&path, &current)? {
                return Err(
                    "another server is taking over a stale lease; try again shortly".into(),
                );
            }
        }
        Ok(Self { path, owner })
    }

    pub fn release(self) -> Result<(), String> {
        let held = Record::read(&self.path)?;
        if held.is_none_or(|held| held.token != self.owner.token) {
            return Err(format!(
                "{} is no longer this server's",
                self.path.display()
            ));
        }
        fs::remove_file(&self.path).map_err(|error| format!("cannot release the lease: {error}"))
    }
}

fn no_live_child(data: &Path) -> Result<(), String> {
    let path = data.join(CHILD).join(NAME);
    match Record::read(&path)? {
        Some(child) if !child.of_this_machine() || child.alive() => Err(format!(
            "an earlier OpenMyBot server (process {}) still holds {}",
            child.pid,
            path.display()
        )),
        _ => Ok(()),
    }
}

/// Removes a dead owner's lease, once this process alone is elected to. Election records stay, so nobody removes a newer
/// lease between looking and removing.
fn retire(path: &Path, dead: &Record) -> Result<bool, String> {
    if !elected(path, &dead.token)? {
        return Ok(false);
    }
    let Some(current) = Record::read(path)?.filter(|current| current.token == dead.token) else {
        return Ok(true);
    };
    if !current.of_this_machine() || current.alive() {
        return Ok(false);
    }
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(format!("cannot retire the stale lease: {error}"))
        }
        _ => Ok(true),
    }
}

fn elected(path: &Path, dead: &str) -> Result<bool, String> {
    let mut record = PathBuf::from(format!("{}.reap-{dead}", path.display()));
    for _ in 0..MAX_REAPERS {
        if publish(&record, &Record::own(Some(dead))?)? {
            return Ok(true);
        }
        let Some(current) = Record::read(&record)? else {
            continue;
        };
        if current.target_token.as_deref() != Some(dead) || !current.of_this_machine() {
            return Err(format!("{} belongs to another takeover", record.display()));
        }
        if current.alive() {
            return Ok(false);
        }
        let after = hex(&Sha256::digest(&current.token));
        record = PathBuf::from(format!("{}.reap-{dead}-{}", path.display(), &after[..32]));
    }
    Err("the stale lease could not be recovered after repeated interrupted attempts".into())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn dashed(bytes: [u8; 16]) -> String {
    let text = hex(&bytes);
    [
        &text[..8],
        &text[8..12],
        &text[12..16],
        &text[16..20],
        &text[20..],
    ]
    .join("-")
}

fn uuid() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    if unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    Ok(dashed(bytes))
}

fn is_uuid(text: &str) -> bool {
    let shape = |(at, byte): (usize, u8)| match at {
        8 | 13 | 18 | 23 => byte == b'-',
        14 => byte == b'4',
        19 => matches!(byte, b'8' | b'9' | b'a' | b'b'),
        _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
    };
    text.len() == 36 && text.bytes().enumerate().all(shape)
}

fn host_name() -> String {
    let mut name = [0u8; 256];
    unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) };
    let name = CStr::from_bytes_until_nul(&name).expect("the last byte is left zero");
    name.to_string_lossy().into_owned()
}

/// This boot's own id, `kern.bootsessionuuid`.
fn boot_session() -> Option<String> {
    let mut id = [0u8; 64];
    let mut length = id.len();
    let done = unsafe {
        libc::sysctlbyname(
            c"kern.bootsessionuuid".as_ptr(),
            id.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    let id = CStr::from_bytes_until_nul(&id).ok()?.to_str().ok()?.trim();
    (done == 0 && !id.is_empty()).then(|| id.to_owned())
}

/// The Mac's hardware id, hashed as the original records it.
fn machine_id() -> Option<String> {
    let mut id = [0u8; 16];
    let wait = libc::timespec {
        tv_sec: 5,
        tv_nsec: 0,
    };
    if unsafe { libc::gethostuuid(id.as_mut_ptr(), &wait) } != 0 {
        return None;
    }
    let hash = hex(&Sha256::digest(format!(
        "openmausbot-machine:{}",
        dashed(id)
    )));
    Some(hash[..32].to_owned())
}

fn uptime() -> Duration {
    let mut since = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut since) };
    Duration::from_secs(since.tv_sec.cast_unsigned())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("omb-lease-{}", uuid().unwrap()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn holds(&self, record: &Record) {
            fs::write(self.0.join(NAME), serde_json::to_string(record).unwrap()).unwrap();
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn dead_process() -> i32 {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        child.wait().unwrap();
        child.id().cast_signed()
    }

    #[test]
    fn a_held_folder_is_refused_and_a_released_one_is_free() {
        let folder = Folder::new();
        let lease = Lease::take(&folder.0).unwrap();
        assert!(
            Lease::take(&folder.0)
                .unwrap_err()
                .contains("already using")
        );
        lease.release().unwrap();
        Lease::take(&folder.0).unwrap().release().unwrap();
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 0);
    }

    #[test]
    fn only_a_dead_owner_on_this_machine_gives_way() {
        let own = Record::own(None).unwrap();
        let dead = Record {
            pid: dead_process(),
            ..own.clone()
        };
        let earlier = Record {
            boot: Some("EARLIER".into()),
            ..own.clone()
        };
        for gone in [&dead, &earlier] {
            let folder = Folder::new();
            folder.holds(gone);
            Lease::take(&folder.0).unwrap().release().unwrap();
        }
        let elsewhere = Record {
            machine: Some("0".repeat(32)),
            ..dead.clone()
        };
        let folder = Folder::new();
        folder.holds(&elsewhere);
        assert!(
            Lease::take(&folder.0)
                .unwrap_err()
                .contains("another machine")
        );
        fs::write(folder.0.join(NAME), "{}").unwrap();
        assert!(Lease::take(&folder.0).unwrap_err().contains("not a lease"));
    }

    #[test]
    fn a_takeover_waits_for_a_live_one_and_replaces_a_dead_one() {
        let dead = Record {
            pid: dead_process(),
            ..Record::own(None).unwrap()
        };
        let folder = Folder::new();
        folder.holds(&dead);
        let election = folder.0.join(format!("{NAME}.reap-{}", dead.token));
        let live = Record::own(Some(&dead.token)).unwrap();
        fs::write(&election, serde_json::to_string(&live).unwrap()).unwrap();
        assert!(Lease::take(&folder.0).unwrap_err().contains("try again"));
        let gone = Record {
            pid: dead.pid,
            ..live
        };
        fs::write(&election, serde_json::to_string(&gone).unwrap()).unwrap();
        Lease::take(&folder.0).unwrap().release().unwrap();
    }

    #[test]
    fn a_lease_that_changed_hands_is_not_released() {
        let folder = Folder::new();
        let lease = Lease::take(&folder.0).unwrap();
        folder.holds(&Record::own(None).unwrap());
        assert!(lease.release().unwrap_err().contains("no longer"));
        assert!(folder.0.join(NAME).exists());
    }
}
