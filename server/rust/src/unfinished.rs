use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveChild {
    pub pid: u32,
    pub args: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    LiveChildren(Vec<LiveChild>),
    EmptyReply,
    Both(Vec<LiveChild>),
}

impl Signal {
    pub fn of(children: Vec<LiveChild>, empty_reply: bool) -> Option<Self> {
        match (children.is_empty(), empty_reply) {
            (true, false) => None,
            (true, true) => Some(Self::EmptyReply),
            (false, false) => Some(Self::LiveChildren(children)),
            (false, true) => Some(Self::Both(children)),
        }
    }
}

struct ProcRow {
    pid: u32,
    ppid: u32,
    pgid: u32,
    stat: String,
    args: String,
}

fn parse_row(line: &str) -> Option<ProcRow> {
    let mut parts = line.split_whitespace();
    let pid = parts.next()?.parse().ok()?;
    let ppid = parts.next()?.parse().ok()?;
    let pgid = parts.next()?.parse().ok()?;
    let stat = parts.next()?.to_owned();
    let rest_offset = line.find(&stat)? + stat.len();
    let args = line[rest_offset..].trim().to_owned();
    Some(ProcRow {
        pid,
        ppid,
        pgid,
        stat,
        args,
    })
}

fn is_fallback_mcp_args(args: &str) -> bool {
    let mut parts = args.split_whitespace();
    let Some(program) = parts.next() else {
        return false;
    };
    let name = program.rsplit('/').next().unwrap_or(program);
    if name == "omb-gate" {
        return true;
    }
    name == "omb-server" && matches!(parts.next(), Some("agents" | "browser"))
}

pub fn parse_ps(table: &str, pi_pid: u32, ignored_roots: &[u32]) -> Vec<LiveChild> {
    let rows: Vec<ProcRow> = table.lines().filter_map(parse_row).collect();
    let mut by_parent: HashMap<u32, Vec<u32>> = HashMap::new();
    for row in &rows {
        by_parent.entry(row.ppid).or_default().push(row.pid);
    }

    let mut excluded: HashSet<u32> = HashSet::new();
    let mut queue: VecDeque<u32> = ignored_roots.iter().copied().collect();
    if ignored_roots.is_empty() {
        for row in &rows {
            if row.ppid == pi_pid && is_fallback_mcp_args(&row.args) {
                queue.push_back(row.pid);
            }
        }
    }
    while let Some(pid) = queue.pop_front() {
        if excluded.insert(pid)
            && let Some(children) = by_parent.get(&pid)
        {
            queue.extend(children.iter().copied());
        }
    }

    rows.into_iter()
        .filter(|row| {
            row.pgid == pi_pid
                && row.pid != pi_pid
                && !row.stat.starts_with('Z')
                && !excluded.contains(&row.pid)
        })
        .map(|row| LiveChild {
            pid: row.pid,
            args: row.args.chars().take(160).collect(),
        })
        .collect()
}

pub fn live_children(pi_pid: u32, ignored_roots: &[u32]) -> Vec<LiveChild> {
    let Ok(output) = Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,pgid=,stat=,args="])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let table = String::from_utf8_lossy(&output.stdout);
    parse_ps(&table, pi_pid, ignored_roots)
}

pub fn nudge_prompt(signal: &Signal) -> String {
    let describe_children = |children: &[LiveChild]| {
        children
            .iter()
            .take(5)
            .map(|child| format!("- pid {}: {}", child.pid, child.args))
            .collect::<Vec<_>>()
            .join("\n")
    };
    match signal {
        Signal::LiveChildren(children) => format!(
            "[OpenMyBot] Before this turn ends, the following background process(es) started in this turn are still running in the turn's process group and will be killed when the turn closes:\n{}\nWait for them to finish and report the final result, stop them if they are no longer needed, or if you intentionally wait for them later set up wait_until/check_back (or detach a daemon into its own session). This reminder is sent at most once per turn.",
            describe_children(children)
        ),
        Signal::EmptyReply => "[OpenMyBot] Your turn ended with no visible text reply, card, or file for the person. Write a concise final response summarizing what you did or what is blocked. This reminder is sent at most once per turn.".into(),
        Signal::Both(children) => format!(
            "[OpenMyBot] Your turn ended with no visible reply and the following background process(es) are still running in this turn's process group and will be killed when the turn closes:\n{}\nFinish or stop the work and write a concise final response for the person (or use wait_until/check_back if waiting). This reminder is sent at most once per turn.",
            describe_children(children)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_background_children_and_excludes_mcp_zombies_and_detached_daemons() {
        let ps = "\
  100   1 100 S   /usr/local/bin/pi --mode rpc
  101 100 100 S   /app/omb-server agents
  102 100 100 S   /app/omb-gate
  103 102 100 S   python3 /tmp/custom_mcp.py
  104 100 100 S   sleep 30
  105 100 100 Z   defunct_cmd
  106   1 106 S   node dev-server.js
";
        let found = parse_ps(ps, 100, &[101, 102]);
        assert_eq!(
            found,
            vec![LiveChild {
                pid: 104,
                args: "sleep 30".into()
            }]
        );

        let found_fallback = parse_ps(ps, 100, &[]);
        assert_eq!(found_fallback, found);
    }

    #[test]
    fn excludes_custom_mcp_server_recorded_by_pid_regardless_of_binary_name() {
        let ps = "\
  200   1 200 S   pi --mode rpc
  201 200 200 S   /opt/custom/my-mcp-binary --stdio
  202 201 200 S   /opt/custom/helper-worker
";
        assert!(parse_ps(ps, 200, &[201]).is_empty());
    }

    #[test]
    fn signal_builder_and_nudge_messages_cover_all_variants() {
        assert_eq!(Signal::of(vec![], false), None);
        assert_eq!(Signal::of(vec![], true), Some(Signal::EmptyReply));
        let child = LiveChild {
            pid: 555,
            args: "cargo build".into(),
        };
        let both = Signal::of(vec![child.clone()], true).unwrap();
        assert_eq!(both, Signal::Both(vec![child]));
        let text = nudge_prompt(&both);
        assert!(text.contains("pid 555: cargo build"));
        assert!(text.contains("at most once"));
    }
}
