//! What can't be done for now: since when, when it may be tried again, and why. Every step that doesn't work ends here,
//! and nothing else decides how often something is tried, or whether that's worth telling.

use super::Block;
use crate::server::No;
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// One thing on one side (true: the server), by its path there before anything was carried out.
pub(super) type What = (bool, String);

const MINUTE: Duration = Duration::from_secs(60);

/// What the server lists and doesn't find.
const LOST: &str = "the server lists it, but doesn't find it";
const NEVER: &str = "it's another version each time that it's looked at";

struct Wait {
    tries: u32,
    until: Instant,
    last: Instant,
    /// In which pass it was still waited for
    pass: u64,
    /// What the person knows it by, and should know of it
    shown: String,
    why: Block,
}

/// A file that some program writes to all the time.
struct Writing {
    tries: u32,
    since: Instant,
    pass: u64,
    /// How often it was read for nothing: a big one isn't read again and again for that
    read: u32,
    until: Instant,
}

#[derive(Default)]
pub struct Waits {
    steps: HashMap<What, Wait>,
    writing: HashMap<PathBuf, Writing>,
    /// Sent again, as the server has them in another size
    sizes: HashMap<String, u32>,
    pass: u64,
}

/// How often something like that may be tried again at once, as it was only bad luck, and how often it isn't worth telling.
fn patience(no: &No) -> (u32, u32) {
    match no {
        // (it was only just deleted, or its folder was: the next look tells)
        No::Local(ErrorKind::NotFound, _) => (5, 6),
        No::NotFound => (1, 1),
        // (another version by now: that happens, but not all the time)
        No::Changed => (4, 4),
        // (cut off once may be anything)
        No::Refused(0, _) | No::Offline(_) => (0, 1),
        _ => (0, 0),
    }
}

/// `there`: it's something that was to be done online.
fn told(no: &No, there: bool) -> Block {
    match no {
        // (what the server says may not be changed isn't even tried: so this is about something else)
        No::Denied(w) if there => Block::Refused(w.clone()),
        No::Denied(_) => Block::NoDownload,
        No::Locked => Block::Locked,
        No::Full => Block::ServerFull,
        No::TooBig => Block::TooBig,
        No::NotFound => Block::Refused(LOST.into()),
        No::Changed => Block::Refused(NEVER.into()),
        No::Refused(_, w) | No::Busy(_, w) => Block::Refused(w.clone()),
        No::Local(ErrorKind::StorageFull | ErrorKind::QuotaExceeded, _) => Block::DiskFull,
        No::Local(ErrorKind::AlreadyExists, _) => Block::SameName,
        No::Local(ErrorKind::ExecutableFileBusy, _) => Block::Open,
        No::Local(ErrorKind::ResourceBusy, _) => Block::Writing,
        No::Local(ErrorKind::InvalidFilename | ErrorKind::InvalidInput, _) => Block::BadName,
        No::Local(_, w) => Block::Refused(w.clone()),
        No::Offline(_) | No::SignIn | No::Stopped => Block::Refused("it didn't get through".into()),
    }
}

impl Waits {
    /// A new pass begins. What nobody asked for lately is over.
    pub fn next(&mut self) {
        self.pass += 1;
        let pass = self.pass;
        self.writing.retain(|_, w| w.pass + 1 >= pass);
        self.steps.retain(|_, w| w.last.elapsed() < MINUTE * 180);
    }

    /// Something didn't work. Each time it waits longer: a minute, two, four, up to an hour. Answers what's to be told now.
    pub fn failed(&mut self, what: What, shown: &str, no: &No) -> Option<Block> {
        let most = match no {
            // (a lock is let go of without a word, at the latest after an hour)
            No::Locked => MINUTE * 5,
            _ => MINUTE * 64,
        };
        let why = told(no, what.0);
        self.wait(what, shown, why, patience(no), most)
    }

    /// The same, when something that nobody sees here has its name.
    pub fn taken(&mut self, what: What, shown: &str) -> Option<Block> {
        self.wait(what, shown, Block::SameName, (0, 1), MINUTE * 64)
    }

    /// The same for a folder that can't be looked into. true: that's news.
    pub fn dark(&mut self, path: &str) -> bool {
        let why = Block::Refused("it can't be looked into for now".into());
        let what = (true, format!("{path}\0dark"));
        let first = !self.steps.contains_key(&what);
        self.wait(what, path, why, (0, 0), MINUTE * 64);
        first
    }

    pub fn not_dark(&mut self, path: &str) {
        self.done(&(true, format!("{path}\0dark")));
    }

    fn wait(
        &mut self,
        what: What,
        shown: &str,
        why: Block,
        (luck, silent): (u32, u32),
        most: Duration,
    ) -> Option<Block> {
        let now = Instant::now();
        let new = Wait {
            tries: 0,
            until: now,
            last: now,
            pass: self.pass,
            shown: String::new(),
            why: why.clone(),
        };
        let w = self.steps.entry(what).or_insert(new);
        (w.tries, w.last, w.pass) = (w.tries + 1, now, self.pass);
        (w.shown, w.why) = (shown.into(), why.clone());
        if let Some(n) = w.tries.checked_sub(luck + 1) {
            w.until = now + (MINUTE * (1 << n.min(6))).min(most);
        }
        (w.tries > silent).then_some(why)
    }

    /// Whether it may be tried now.
    pub fn may_try(&self, what: &What) -> bool {
        self.steps
            .get(what)
            .is_none_or(|w| Instant::now() >= w.until)
    }

    /// It isn't tried now, and still has to be.
    pub fn still(&mut self, what: &What) {
        if let Some(w) = self.steps.get_mut(what) {
            (w.pass, w.last) = (self.pass, Instant::now());
        }
    }

    /// It worked.
    pub fn done(&mut self, what: &What) {
        self.steps.remove(what);
    }

    /// Somebody writes to a file just now. `read`: while it was read, which was for nothing. Answers how often that was, and
    /// whether it's been so for long.
    pub fn writing(&mut self, at: &Path, read: bool) -> (u32, bool) {
        let now = Instant::now();
        let new = Writing {
            tries: 0,
            since: now,
            pass: self.pass,
            read: 0,
            until: now,
        };
        let w = self.writing.entry(at.to_path_buf()).or_insert(new);
        (w.tries, w.pass) = (w.tries + 1, self.pass);
        if read {
            w.read += 1;
            if let Some(n) = w.read.checked_sub(3) {
                w.until = now + MINUTE * (1 << n.min(5));
            }
        }
        (w.tries, w.since.elapsed() > MINUTE * 10)
    }

    /// Whether it's worth reading it now. (It is when nobody has written to it for a while: `quiet` says for how long.)
    pub fn may_read(&self, at: &Path, quiet: Duration) -> bool {
        let Some(w) = self.writing.get(at) else {
            return true;
        };
        let left = w.until.saturating_duration_since(Instant::now());
        quiet >= left / 4
    }

    /// A file was sent again, as only a part of it was there.
    pub fn sent_again(&mut self, path: &str) {
        *self.sizes.entry(path.into()).or_insert(0) += 1;
    }

    /// Whether that was for nothing. Once or twice may help.
    pub fn never_whole(&self, path: &str) -> bool {
        self.sizes.get(path).is_some_and(|n| *n >= 2)
    }

    pub fn whole(&mut self, path: &str) {
        self.sizes.remove(path);
    }

    /// All that still waited in the last pass, and why.
    pub fn all(&self) -> Vec<(String, Block)> {
        let steps = self.steps.values().filter(|w| w.pass == self.pass);
        let steps = steps.map(|w| (w.shown.clone(), w.why.clone()));
        let writing = self.writing.iter().filter(|(_, w)| w.pass == self.pass);
        let writing = writing.map(|(at, _)| {
            let path = crate::names::composed(&at.to_string_lossy());
            (path, Block::Writing)
        });
        steps.chain(writing).collect()
    }

    /// As if enough time had gone by.
    #[cfg(test)]
    pub fn all_now(&mut self) {
        let now = Instant::now();
        self.steps.values_mut().for_each(|w| w.until = now);
        self.writing.values_mut().for_each(|w| w.until = now);
    }
}
