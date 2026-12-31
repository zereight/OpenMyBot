use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Condvar, LazyLock, Mutex, PoisonError};
use std::time::Duration;

const MOST_WAITING: usize = 1024;

/// Replaces the standard macro in the whole server: that one writes on the thread that calls it, and when the disk
/// is busy the write stops the one thread every request is answered on.
macro_rules! eprintln {
    ($($told:tt)*) => { $crate::log::tell(format!($($told)*)) };
}

#[derive(Default)]
struct Waiting {
    lines: VecDeque<String>,
    left_out: usize,
    writing: bool,
}

#[derive(Default)]
struct Log {
    waiting: Mutex<Waiting>,
    told: Condvar,
    written: Condvar,
}

static LOG: LazyLock<Log> = LazyLock::new(|| {
    std::thread::spawn(write);
    Log::default()
});

fn write() {
    let mut waiting = LOG.waiting.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        waiting.writing = false;
        LOG.written.notify_all();
        waiting = LOG
            .told
            .wait_while(waiting, |waiting| waiting.lines.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        let lines = std::mem::take(&mut waiting.lines);
        let left_out = std::mem::take(&mut waiting.left_out);
        waiting.writing = true;
        drop(waiting);
        let mut stderr = std::io::stderr();
        for line in lines {
            let _ = stderr.write_all(format!("{line}\n").as_bytes());
        }
        if left_out > 0 {
            let told = format!("omb-server: {left_out} log lines were left out\n");
            let _ = stderr.write_all(told.as_bytes());
        }
        waiting = LOG.waiting.lock().unwrap_or_else(PoisonError::into_inner);
    }
}

/// Never waits for the disk. While `MOST_WAITING` lines are still to be written, further ones are only counted.
pub fn tell(line: String) {
    let mut waiting = LOG.waiting.lock().unwrap_or_else(PoisonError::into_inner);
    if waiting.lines.len() == MOST_WAITING {
        waiting.left_out += 1;
        return;
    }
    waiting.lines.push_back(line);
    LOG.told.notify_one();
}

/// Waits until every line told is written, or for `longest`.
pub fn finish(longest: Duration) {
    let waiting = LOG.waiting.lock().unwrap_or_else(PoisonError::into_inner);
    let _ = LOG.written.wait_timeout_while(waiting, longest, |waiting| {
        waiting.writing || !waiting.lines.is_empty()
    });
}
