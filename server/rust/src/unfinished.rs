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
    etime_secs: u64,
    stat: String,
    args: String,
}

pub fn parse_etime(text: &str) -> Option<u64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, rest)) => (days.parse::<u64>().ok()?, rest),
        None => (0, text),
    };
    let mut parts = clock.split(':');
    let first = parts.next()?.parse::<u64>().ok()?;
    let second = parts.next()?.parse::<u64>().ok()?;
    let (hours, minutes, seconds) = match parts.next() {
        Some(third) => {
            if parts.next().is_some() {
                return None;
            }
            (first, second, third.parse::<u64>().ok()?)
        }
        None => (0, first, second),
    };
    Some(days * 86_400 + hours * 3_600 + minutes * 60 + seconds)
}

fn parse_row(line: &str) -> Option<ProcRow> {
    let mut parts = line.split_whitespace();
    let pid_raw = parts.next()?;
    let ppid_raw = parts.next()?;
    let pgid_raw = parts.next()?;
    let etime_raw = parts.next()?;
    let stat_raw = parts.next()?;
    let pid: u32 = pid_raw.parse().ok()?;
    let ppid: u32 = ppid_raw.parse().ok()?;
    let pgid: u32 = pgid_raw.parse().ok()?;
    let etime_secs = parse_etime(etime_raw)?;
    let mut cursor = 0usize;
    for token in [pid_raw, ppid_raw, pgid_raw, etime_raw, stat_raw] {
        let found = line[cursor..].find(token)?;
        cursor += found + token.len();
    }
    let args = line[cursor..].trim().to_owned();
    Some(ProcRow {
        pid,
        ppid,
        pgid,
        etime_secs,
        stat: stat_raw.to_owned(),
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

pub fn parse_ps(
    table: &str,
    pi_pid: u32,
    extra_pgids: &[u32],
    ignored_roots: &[u32],
    max_age_secs: Option<u64>,
) -> Vec<LiveChild> {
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

    let mut tracked: HashSet<u32> = HashSet::new();
    tracked.insert(pi_pid);
    for &pgid in extra_pgids {
        if pgid > 1 {
            tracked.insert(pgid);
        }
    }

    rows.into_iter()
        .filter(|row| {
            tracked.contains(&row.pgid)
                && row.pid != pi_pid
                && !row.stat.starts_with('Z')
                && !excluded.contains(&row.pid)
                && max_age_secs.is_none_or(|limit| row.etime_secs <= limit)
        })
        .map(|row| LiveChild {
            pid: row.pid,
            args: row.args.chars().take(160).collect(),
        })
        .collect()
}

pub fn live_children(
    pi_pid: u32,
    extra_pgids: &[u32],
    ignored_roots: &[u32],
    max_age_secs: u64,
) -> Vec<LiveChild> {
    let Ok(output) = Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,pgid=,etime=,stat=,args="])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let table = String::from_utf8_lossy(&output.stdout);
    parse_ps(
        &table,
        pi_pid,
        extra_pgids,
        ignored_roots,
        Some(max_age_secs),
    )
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
            "[OpenMyBot] Before this turn ends, the following background process(es) started in this turn are still running:\n{}\nWait for them to finish and report the final result, stop them if they are no longer needed, or if you intentionally leave them running/waiting set up wait_until/check_back (or detach a daemon into its own session). This reminder is sent at most once per turn.",
            describe_children(children)
        ),
        Signal::EmptyReply => "[OpenMyBot] Your turn ended with no visible text reply, card, or file for the person. Write a concise final response summarizing what you did or what is blocked. This reminder is sent at most once per turn.".into(),
        Signal::Both(children) => format!(
            "[OpenMyBot] Your turn ended with no visible reply and the following background process(es) started in this turn are still running:\n{}\nFinish or stop the work and write a concise final response for the person (or use wait_until/check_back if waiting). This reminder is sent at most once per turn.",
            describe_children(children)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ps_etime_formats() {
        assert_eq!(parse_etime("00:05"), Some(5));
        assert_eq!(parse_etime("12:34"), Some(754));
        assert_eq!(parse_etime("01:02:03"), Some(3_723));
        assert_eq!(parse_etime("2-03:04:05"), Some(183_845));
        assert_eq!(parse_etime("bad"), None);
    }

    #[test]
    fn detects_separate_pgid_bash_children_and_excludes_mcp_zombies_daemons_and_old_procs() {
        let ps = "\
  100   1 100 00:10 S   /usr/local/bin/pi --mode rpc
  101 100 100 00:10 S   /app/omb-server agents
  102 100 100 00:10 S   /app/omb-gate
  103 102 100 00:10 S   python3 /tmp/custom_mcp.py
  104   1 500 00:03 S   sleep 47
  105   1 500 00:03 Z   defunct_cmd
  106   1 106 00:03 Ss  node dev-server.js
  107   1 501 05:00 S   unrelated-old-process
";
        let found = parse_ps(ps, 100, &[500, 501], &[101, 102], Some(15));
        assert_eq!(
            found,
            vec![LiveChild {
                pid: 104,
                args: "sleep 47".into()
            }]
        );

        let found_fallback = parse_ps(ps, 100, &[500, 501], &[], Some(15));
        assert_eq!(found_fallback, found);
    }

    #[test]
    fn excludes_custom_mcp_server_recorded_by_pid_regardless_of_binary_name() {
        let ps = "\
  200   1 200 00:05 S   pi --mode rpc
  201 200 200 00:05 S   /opt/custom/my-mcp-binary --stdio
  202 201 200 00:05 S   /opt/custom/helper-worker
";
        assert!(parse_ps(ps, 200, &[], &[201], Some(15)).is_empty());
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
        assert!(!text.contains("will be killed"));
    }
}
