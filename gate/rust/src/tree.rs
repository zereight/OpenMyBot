use std::collections::{HashMap, HashSet};
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TreeProcess {
    pub pid: i32,
    pub start: String,
}

struct Row {
    pid: i32,
    parent: i32,
    start: String,
    gone: bool,
}

fn rows() -> Vec<Row> {
    let listing = Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,ppid=,stat=,lstart="])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let Ok(listing) = listing else {
        return Vec::new();
    };
    String::from_utf8_lossy(&listing.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let pid = fields.next()?.parse().ok()?;
            let parent = fields.next()?.parse().ok()?;
            let gone = fields.next()?.starts_with('Z');
            let start = fields.collect::<Vec<_>>().join(" ");
            (!start.is_empty()).then_some(Row {
                pid,
                parent,
                start,
                gone,
            })
        })
        .collect()
}

pub fn descendants_of(root: i32) -> Vec<TreeProcess> {
    let own = std::process::id() as i32;
    let mut children: HashMap<i32, Vec<Row>> = HashMap::new();
    for row in rows() {
        children.entry(row.parent).or_default().push(row);
    }
    let mut found = Vec::new();
    let mut parents = vec![root];
    let mut seen: HashSet<i32> = HashSet::from([root]);
    let mut next = 0;
    while next < parents.len() {
        for row in children
            .get(&parents[next])
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            if row.pid == own || row.pid <= 1 || !seen.insert(row.pid) {
                continue;
            }
            parents.push(row.pid);
            if !row.gone {
                found.push(TreeProcess {
                    pid: row.pid,
                    start: row.start.clone(),
                });
            }
        }
        next += 1;
    }
    found
}

fn still_running(tree: &[TreeProcess]) -> Vec<TreeProcess> {
    if tree.is_empty() {
        return Vec::new();
    }
    let now: HashMap<i32, String> = rows()
        .into_iter()
        .filter(|row| !row.gone)
        .map(|row| (row.pid, row.start))
        .collect();
    tree.iter()
        .filter(|one| now.get(&one.pid) == Some(&one.start))
        .cloned()
        .collect()
}

pub fn signal_tree(tree: &[TreeProcess], signal: i32) {
    let own = std::process::id() as i32;
    for one in tree.iter().rev() {
        if one.pid > 1 && one.pid != own {
            unsafe { libc::kill(one.pid, signal) };
        }
    }
}

pub fn stop_tree(tree: &[TreeProcess], grace: Duration) {
    let mut left = still_running(tree);
    if left.is_empty() {
        return;
    }
    signal_tree(&left, libc::SIGTERM);
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        sleep(Duration::from_millis(250));
        left = still_running(&left);
        if left.is_empty() {
            return;
        }
    }
    signal_tree(&left, libc::SIGKILL);
}
