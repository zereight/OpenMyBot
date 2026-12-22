//! Which conversation is a bot's main one, as server/main-thread.ts chooses it.

use std::cmp::Reverse;

pub struct Candidate<'a> {
    pub thread: &'a str,
    pub created: f64,
    pub asked: Option<f64>,
    pub archived: bool,
    pub run: bool,
    pub opened_by_bot: bool,
}

impl Candidate<'_> {
    fn open(&self) -> bool {
        !self.run && !self.archived
    }
}

fn oldest<'a>(threads: impl Iterator<Item = &'a Candidate<'a>>) -> Option<&'a str> {
    threads
        .min_by(|a, b| a.created.total_cmp(&b.created))
        .map(|thread| thread.thread)
}

fn oldest_open<'a>(threads: &'a [Candidate<'a>]) -> Option<&'a str> {
    let open = || threads.iter().filter(|thread| thread.open());
    oldest(open().filter(|thread| !thread.opened_by_bot)).or_else(|| oldest(open()))
}

/// `chosen` is the one saved for the bot, `selected` the conversation it has open.
pub fn main_thread<'a>(
    threads: &'a [Candidate<'a>],
    chosen: Option<&str>,
    selected: &str,
) -> Option<&'a str> {
    let open = |id: &str| {
        threads
            .iter()
            .find(|thread| thread.thread == id && thread.open())
            .map(|thread| thread.thread)
    };
    let last_asked = || {
        threads
            .iter()
            .enumerate()
            .filter(|(_, thread)| thread.open())
            .filter_map(|(at, thread)| Some((thread.asked?, Reverse(at), thread.thread)))
            .max_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .map(|(_, _, thread)| thread)
    };
    let kept = match chosen {
        Some(chosen) => open(chosen),
        None => last_asked().or_else(|| open(selected)),
    };
    kept.or_else(|| oldest_open(threads))
        .or_else(|| oldest(threads.iter().filter(|thread| !thread.run)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(thread: &str, created: f64) -> Candidate<'_> {
        Candidate {
            thread,
            created,
            asked: None,
            archived: false,
            run: false,
            opened_by_bot: false,
        }
    }

    #[test]
    fn the_saved_one_stays_until_it_is_closed() {
        let mut threads = vec![
            Candidate {
                opened_by_bot: true,
                ..thread("work", 1.0)
            },
            thread("a", 2.0),
            Candidate {
                asked: Some(9.0),
                ..thread("b", 3.0)
            },
            Candidate {
                run: true,
                ..thread("run", 0.0)
            },
        ];
        assert_eq!(main_thread(&threads, Some("work"), "a"), Some("work"));
        assert_eq!(main_thread(&threads, Some("gone"), "b"), Some("a"));
        assert_eq!(main_thread(&threads, None, "a"), Some("b"));
        threads[2].asked = None;
        assert_eq!(main_thread(&threads, None, "b"), Some("b"));
        assert_eq!(main_thread(&threads, None, "run"), Some("a"));
        threads.iter_mut().for_each(|thread| thread.archived = true);
        assert_eq!(main_thread(&threads, Some("a"), "a"), Some("work"));
    }
}
