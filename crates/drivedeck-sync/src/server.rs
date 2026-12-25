//! What the sync program needs of a server, so that it can be tried with a made-up one that loses connections and
//! answers on purpose. `dav` is the real one.

use crate::local::Hash;
use crate::plan::Can;
use std::time::Duration;

/// Why the server didn't.
#[derive(Clone, Debug, PartialEq)]
pub enum No {
    /// No answer, or none that makes sense
    Offline(String),
    /// Asked to come back later: overloaded, maintenance, a storage that's away
    Busy(Option<Duration>, String),
    SignIn,
    NotFound,
    /// It isn't the version that was expected, or there's something with that name by now
    Changed,
    Denied(String),
    /// Somebody has it open for editing
    Locked,
    /// No room left for this account
    Full,
    /// More than the server or something in front of it takes at once
    TooBig,
    Refused(u16, String),
    /// The trouble is on this computer
    Local(std::io::ErrorKind, String),
    Stopped,
}

impl From<std::io::Error> for No {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::Interrupted => No::Stopped,
            // (the system's own word: something holds it. Ours is that it's being written to)
            std::io::ErrorKind::ResourceBusy if e.raw_os_error().is_some() => {
                No::Local(std::io::ErrorKind::ExecutableFileBusy, e.to_string())
            }
            k => No::Local(k, e.to_string()),
        }
    }
}

impl No {
    /// The whole server, not only this one thing.
    pub fn everything(&self) -> bool {
        matches!(self, No::Offline(_) | No::SignIn | No::Stopped)
    }

    /// It may have been done all the same: no answer came, or one of something in between that didn't wait for it.
    pub fn unsure(&self) -> bool {
        matches!(
            self,
            No::Offline(_) | No::Busy(..) | No::Stopped | No::Refused(0 | 500.., _)
        )
    }

    /// Nothing of the server's answer could be used, which may be about the one thing that was asked for only.
    pub fn no_answer(&self) -> bool {
        matches!(self, No::Offline(_))
    }

    /// Worth another try soon.
    pub fn passing(&self) -> bool {
        self.everything() || matches!(self, No::Busy(..) | No::Changed)
    }
}

pub type Got<T> = Result<T, No>;

/// Whether that's the whole server's trouble, so that nothing else needs to be tried now: it's away, or asks to come back
/// later. One thing that never gets an answer, or a storage that's away, isn't that: then the server answers otherwise.
pub fn whole(server: &dyn Server, e: &No) -> bool {
    match e {
        No::Offline(_) => server.look("").is_err(),
        No::Busy(wait, _) => wait.is_some() || matches!(server.look(""), Err(No::Busy(..))),
        e => e.everything(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub name: String,
    pub dir: bool,
    /// Stays the same when it's renamed or moved
    pub id: i64,
    /// "": not known, and never the same as another one
    pub etag: String,
    pub size: u64,
    /// In seconds; only ever compared with other times from the server
    pub mtime: i64,
    pub hash: Option<Hash>,
    pub can: Can,
    /// "": the account's own; else how it's mounted ("shared", "group", "external")
    pub mount: String,
    /// A storage that isn't there right now
    pub away: bool,
    /// End-to-end encrypted: nothing in it can be read
    pub sealed: bool,
    /// The mark that a new file was sent with (see `Upload`), or whatever else the server took for its first day. 0: not known
    pub made: i64,
    /// When its content came to the server, by the server's clock. 0: not known
    pub came: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Listing {
    pub me: Item,
    pub items: Vec<Item>,
}

/// What has to stay the same for what was remembered to mean anything.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct About {
    /// The server's own number, and the account's
    pub instance: String,
    /// The admin gives it a new one after a restore from a backup
    pub fingerprint: String,
    pub trash: bool,
    /// Names the server never takes
    pub bad_names: Vec<String>,
    pub bad_letters: Vec<char>,
    pub bad_ends: Vec<String>,
}

impl About {
    pub fn takes(&self, name: &str) -> bool {
        let low = name.to_lowercase();
        let stem = low.split('.').next().unwrap_or(&low);
        name.chars().count() <= 250
            && !self
                .bad_names
                .iter()
                .any(|b| *b == low || b.strip_suffix(".*") == Some(stem))
            && !name
                .chars()
                .any(|c| self.bad_letters.contains(&c) || c.is_control())
            && !self.bad_ends.iter().any(|b| low.ends_with(b))
    }
}

/// How far a transfer is; false stops it.
pub type Far<'a> = &'a (dyn Fn(u64) -> bool + Sync);

pub struct Upload<'a> {
    pub path: &'a str,
    /// Only over this version; None: only where nothing is
    pub over: Option<&'a str>,
    pub file: std::fs::File,
    pub size: u64,
    pub mtime: i64,
    pub hash: Hash,
    pub far: Far<'a>,
    /// For a new file: the moment it's sent at, by the server's clock, which the server remembers as the one it was made at.
    /// Should its answer never come, that's how it's told from another one with the same text and name.
    pub mark: Option<i64>,
}

/// What the server says of something it just took.
#[derive(Clone, Debug, PartialEq)]
pub struct Made {
    pub id: i64,
    pub etag: String,
}

/// Paths are "a/b", and "" is the top.
pub trait Server: Sync {
    fn about(&self) -> Got<About>;
    fn look(&self, path: &str) -> Got<Item>;
    fn list(&self, path: &str) -> Got<Listing>;
    /// The content of just this version, from `from` on.
    fn get(
        &self,
        path: &str,
        etag: &str,
        from: u64,
        to: &mut dyn std::io::Write,
        far: Far,
    ) -> Got<()>;
    fn put(&self, up: Upload) -> Got<Made>;
    fn make_dir(&self, path: &str) -> Got<Made>;
    /// Never onto something else. `etag`: only this version (a folder can't be asked for that way).
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()>;
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()>;
    /// What time it is there, in seconds.
    fn clock(&self) -> i64 {
        crate::engine::now()
    }
}
