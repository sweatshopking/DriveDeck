//! One pass: look at both sides, let `plan` decide, and carry it out. Each step is remembered only once it's known to
//! have worked, so a pass may stop anywhere; the next one finds out what's left.

mod carry;
mod look;
// (the newest Rust calls `fetch_update` something else, which older ones don't know)
#[cfg(test)]
#[allow(deprecated, clippy::type_complexity, clippy::redundant_closure_call)]
pub(crate) mod tests;
mod waits;

use crate::local::{Disk, Found, Hash, Stat, What};
use crate::names::{composed as nfc, fold};
use crate::plan::{self, Forest, Id, Node, ROOT, Rules, Seen, Side, Step, TooMany};
use crate::scope::{In, Scope};
use crate::server::{About, Got, Item, Listing, No, Server, whole};
use crate::store::{Change, History, Kind, Row, Sent, Store, TOP};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Whatever happens, said to whoever listens: the program prints it (see `lines`), tests collect it.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// There's something to do
    Starting,
    /// So many files go up or come down next
    Transfers(usize),
    MakingDir(Side, String),
    Moved(Side, String, String),
    Uploaded {
        path: String,
        new: bool,
    },
    Downloaded(String),
    Deleted(Side, String),
    Progress {
        up: bool,
        path: String,
        percent: u8,
        left: Option<u64>,
    },
    /// Changed on both sides: this computer's version has the second name now
    KeptBoth(String, String),
    /// One thing that doesn't sync, and why
    Blocked(String, Block),
    /// Nothing is left to do for that one: it's gone by now, on both sides, or can be read again
    Settled(String),
    Trouble(String),
    /// What a dry run would do
    Would(Step, String),
}

/// So often, with less than an hour in between, something has to leave a place before it's two services that chase each other (see `calm`). A
/// person can do the same a few times, too, and that's followed: a file switched off and on by its name, or two versions of
/// it tried in turn.
const CHASE: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Block {
    ReadOnly,
    /// It's only online, with a name that can't be asked for
    NameThere,
    /// Shared without the permission to download it
    NoDownload,
    Locked,
    /// A link (or something else that's no file) where a file or folder was
    Link,
    BadName,
    SameName,
    BothChanged,
    ServerFull,
    DiskFull,
    TooBig,
    /// A drive that belongs at this place isn't connected
    Away,
    /// It did sync, and the settings leave it out as it is now
    LeftOut,
    /// It isn't deleted here as long as a program has it open
    Open,
    /// It's written to all the time
    Writing,
    Refused(String),
}

pub struct Settings {
    pub rules: Rules,
    /// This many deletes at once stop it
    pub many: usize,
    pub threads: usize,
    /// Leave this much of the drive free, in bytes
    pub reserve: u64,
    /// A file changed less long ago than this may still be written to
    pub settle: Duration,
    /// After this long the rest of the transfers wait for the next pass
    pub slice: Duration,
    /// With a `guest`: how long two versions of a file have to stand against each other before both are kept
    pub patience: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            rules: Rules::default(),
            many: 1000,
            // (as many as the settings show for it)
            threads: 8,
            reserve: 50 << 20,
            settle: Duration::from_secs(3),
            slice: Duration::from_secs(600),
            patience: Duration::from_secs(180),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum End {
    /// Both sides are the same, but for what was said to be blocked. true: something wasn't finished and should be
    /// looked at again soon.
    Done(bool),
    /// Nothing was done: this many would have been deleted
    TooMany(TooMany, String),
}

/// What's known of a node's last common state, and what each side has now.
#[derive(Default)]
struct Facts {
    row: Option<Row>,
    /// Only when it isn't as in the row
    stat: Option<Stat>,
    hash: Option<Hash>,
    /// On another drive than its folder, as far as it was looked at
    drive: Option<bool>,
    disk: Option<OsString>,
    item: Option<Item>,
    /// What's there is only a part of what was sent
    cut: bool,
}

/// Where the nodes are at this moment, while steps are carried out.
struct Now {
    here: Vec<Option<(Id, OsString)>>,
    there: Vec<Option<(Id, String)>>,
}

pub struct Engine<'a> {
    pub disk: Arc<Disk>,
    pub server: &'a dyn Server,
    pub store: Store,
    pub history: Option<History>,
    pub scope: Scope,
    pub set: Settings,
    pub stop: &'a AtomicBool,
    pub say: &'a (dyn Fn(Event) + Sync),
    /// Folders in which something changed here; None: all have to be looked at
    pub dirty: Option<HashSet<PathBuf>>,
    /// Drives in the folder, by their place, and whether they ignore capital letters
    pub(super) blind: HashMap<String, bool>,
    /// Changed on both sides, and still waited for whether another service brings one of them
    pub(super) coming: HashSet<String>,
    /// When it last said that it's still at it
    beat: std::cell::Cell<Instant>,
    /// What the last look didn't find, here and there
    gone: [HashSet<i64>; 2],
    /// Called with each folder that syncs, as it's looked at
    pub watch: Option<Arc<crate::watch::Watch>>,
    /// Whether the last pass had something to do
    pub began: bool,
    /// Since when something online can't be looked into
    dark: Option<i64>,
    /// It stopped for time, not because it was done: the next pass should follow at once
    pub more: bool,
    /// How long looking at both sides took
    looked: Duration,
    /// Both sides were never the same yet: what's found isn't news
    joining: bool,
    /// For a dry run of a resync: what's remembered counts for nothing
    pub fresh: bool,
    about: Option<(Instant, About)>,
    /// What failed, or can't be read just now
    waits: waits::Waits,
    said: HashMap<String, HashSet<Block>>,
    /// What was deleted, how often, and when last (only with a `guest`)
    went: HashMap<(String, Option<Hash>), (u32, Instant)>,
    /// Two versions of a file against each other: which, and since when (only with a `guest`)
    clash: HashMap<String, ((String, u64, i64), Instant)>,
    /// What was deleted in the last hour, by side: when, and how many that had been there for longer than that
    deleted: [Vec<(Instant, usize)>; 2],
    /// What was there to delete when the person said that it's fine, by row: that isn't asked about again
    agreed: HashSet<i64>,
    /// Folders on the server in which something waits, as they were listed last, by path: they aren't asked for again as
    /// long as nothing changes there
    lists: HashMap<String, Listing>,
    /// Something wasn't there as it was listed: no list from before counts
    stale: bool,
    /// For a dry run with other rules: nothing's deleted for what isn't there
    doubting: bool,
    /// The highest number that anything had an hour ago or more, and now, and since when
    ages: (i64, i64, Instant),
    /// Files that were written to, on a drive that doesn't tell
    touched: HashSet<PathBuf>,
    /// The synced folder's own number at the last pass
    root: u64,
    /// Before the two sides were joined anew: what each file was when they were last the same, by path
    old: HashMap<String, (Option<Hash>, String)>,
    /// Folders here that don't sync
    skipped: HashSet<PathBuf>,
    /// Things here that can't sync under the name they have now, by file number. What they were before isn't gone.
    /// Where the storages are that are only connected to the server
    far: HashSet<String>,
    /// (by the drive that it's on, and its mark there)
    stuck: HashMap<(u64, u64), PathBuf>,
    /// What's being done right now (its number in the record)
    doing: Option<i64>,
    /// Those of which nobody could say whether something was done to them: for now they're left alone
    dim: HashSet<i64>,
    /// Folders with something in them that's known to be new, moved, or changed, but couldn't be carried over yet. Only a
    /// look tells: they belong to every pass.
    unfinished: HashSet<PathBuf>,
}

/// One thing in a folder on the server: its name, number, etag, and sum
type There = (String, i64, String, Option<Hash>);

/// What a pass works with.
struct Pass {
    f: Forest,
    facts: Vec<Facts>,
    /// Row number to node
    key: HashMap<i64, Id>,
    /// Folders listed on the server in this pass, with what was in them
    listed: HashMap<Id, (String, Vec<There>)>,
    /// The same as the server told it, by path, for the next pass
    lists: HashMap<String, Listing>,
    /// Remembered from before the rules were others (see `let_go`)
    doubt: HashSet<i64>,
    /// Something couldn't be looked at that may well be there in a moment
    unsure: [bool; 2],
    /// Known ones that nobody could say anything about, as their folder on the server couldn't be looked into
    lost: HashSet<Id>,
    /// Storages that are connected to the server and out of its reach right now
    away: HashSet<Id>,
    /// Folders on the server that hold one that couldn't be looked into: they aren't deleted for now
    murky: HashSet<Id>,
    /// What was taken for new where it had moved to, by what it was: only once the new one is settled may the old one go
    twins: HashMap<Id, Id>,
    /// Folders with something in them that doesn't sync
    bare: HashSet<Id>,
    /// The server told of a storage that nobody knew of, and here is something in it: all is looked at once more
    far: bool,
    /// On which drive the folders here are (see `drive_of`)
    devs: std::cell::RefCell<HashMap<PathBuf, u64>>,
    /// Every folder on the server is to be listed
    all: bool,
    /// Downloads that wait for another try: what's there of them stays
    keep: HashSet<String>,
    /// The same, by folder
    looked: HashMap<Id, Stat>,
    /// Folders that weren't where they were thought to be, and the one that's to be looked at once more for that
    twice: HashSet<Id>,
    anew: Option<Id>,
    /// No folder here can have been missed
    all_here: bool,
    /// Something that's missing waits for another look
    held: bool,
    /// The folders that were looked at here, as they were right before
    times: Vec<(PathBuf, Stat)>,
    /// Drives mounted in the folder that aren't what they were, or new, and what tells them from others
    drives: Vec<(String, String)>,
    /// Names that were only meant for a moment, and the right ones
    odd: HashMap<String, String>,
    /// And whose they are
    whose: HashMap<String, i64>,
    /// Folders here with something in them that's just being written
    busy: HashSet<Id>,
    /// What tells all that's remembered from others on this drive
    marks: HashSet<u64>,
    /// What's replaced here goes to the trash
    careful: HashSet<Id>,
    /// Something has to be looked at again soon
    again: bool,
    /// Something online can't be looked into
    dark: bool,
    about: About,
    dry: bool,
    /// New folders here with nothing in them that syncs, by place: they're only of interest if the server has them, too
    left: HashMap<(Id, String), Id>,
    /// Known ones that are here under a name that can't sync
    stuck: Vec<Id>,
    /// Downloads that weren't finished
    parts: Vec<(Id, PathBuf)>,
    /// Where somebody is just writing a new file here
    wet: HashSet<(Id, String)>,
    /// What couldn't be moved, so it's still where it was. true: and that may be so for long
    stayed: Vec<(Side, Id, bool)>,
    /// Files whose content is still there under a hidden name, which couldn't be changed
    hidden: Vec<Id>,
}

fn now_exact() -> u128 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    t.map_or(0, |d| d.as_nanos())
}

fn join(a: &str, b: &str) -> String {
    match a.is_empty() {
        true => b.to_string(),
        false => format!("{a}/{b}"),
    }
}

/// How long ago that was, for a time in nanoseconds. (One that's still to come: not at all.)
fn age(time: i64) -> Duration {
    let now = now_exact() as i64;
    Duration::from_nanos(now.saturating_sub(time).max(0) as u64)
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn broken(e: rusqlite::Error) -> No {
    No::Local(
        std::io::ErrorKind::Other,
        format!("the record of what's in sync: {e}"),
    )
}

const STILL: &str = "Still looking at what's there";

/// Its name as it's written here, when that's not just as the server has it.
fn own_name(r: &Row) -> Option<&str> {
    r.disk.as_ref()?.to_str()
}

impl<'a> Engine<'a> {
    pub fn new(
        disk: Disk,
        server: &'a dyn Server,
        store: Store,
        scope: Scope,
        stop: &'a AtomicBool,
        say: &'a (dyn Fn(Event) + Sync),
    ) -> Self {
        let newest = store.newest().unwrap_or(0);
        let old = store.was().unwrap_or_default();
        let touched = store.about("touched").unwrap_or_default();
        let touched = touched.split('\0').filter(|t| !t.is_empty());
        let touched = touched.map(PathBuf::from).collect();
        Engine {
            disk: Arc::new(disk),
            server,
            store,
            history: None,
            scope,
            set: Settings::default(),
            stop,
            say,
            dirty: None,
            gone: Default::default(),
            blind: HashMap::new(),
            coming: HashSet::new(),
            beat: std::cell::Cell::new(Instant::now()),
            watch: None,
            began: false,
            dark: None,
            more: false,
            looked: Duration::ZERO,
            joining: false,
            fresh: false,
            about: None,
            waits: Default::default(),
            said: HashMap::new(),
            went: HashMap::new(),
            clash: HashMap::new(),
            deleted: Default::default(),
            agreed: HashSet::new(),
            lists: HashMap::new(),
            stale: false,
            doubting: false,
            ages: (newest, newest, Instant::now()),
            touched,
            root: 0,
            old,
            skipped: HashSet::new(),
            stuck: HashMap::new(),
            far: HashSet::new(),
            doing: None,
            dim: HashSet::new(),
            unfinished: HashSet::new(),
        }
    }

    /// Asked all the time while anything is looked at. That can take hours (a first sync reads all that's on both sides),
    /// and who says nothing for that long is taken for stuck.
    fn stopped(&self) -> bool {
        if self.beat.get().elapsed() > Duration::from_secs(600) {
            self.beat.set(Instant::now());
            (self.say)(Event::Trouble(STILL.into()));
        }
        self.stop.load(Ordering::Relaxed)
    }

    /// Whether the two sides may be told apart from what's remembered at all: another server, another account, or one
    /// that was restored from a backup has nothing to do with it any more.
    fn meet(&mut self, dry: bool) -> Got<About> {
        let about = self.server.about()?;
        let was = (
            self.store.about("instance").map_err(broken)?,
            self.store.about("fingerprint").map_err(broken)?,
        );
        let other = was != (about.instance.clone(), about.fingerprint.clone());
        let older = !was.0.is_empty() && self.disk.token().is_some() && self.other_token();
        if other || older {
            if !was.0.is_empty() {
                let what = match older {
                    true => {
                        "The folder here is an older copy of itself (a restored backup, or a copy of the drive)"
                    }
                    false => "The server isn't as it was (a restored backup, or another one)",
                };
                (self.say)(Event::Trouble(format!(
                    "{what}. Both sides are joined, and nothing is deleted."
                )));
            }
            if dry {
                self.fresh = true;
                return Ok(about);
            }
            self.join(false)?;
            // (on a server that was set up anew, the numbers in what changed when are those of other files)
            if was.0 != about.instance
                && let Some(h) = &self.history
            {
                let _ = h.trim(i64::MAX);
            }
            self.store
                .set_about("instance", &about.instance)
                .map_err(broken)?;
            self.store
                .set_about("fingerprint", &about.fingerprint)
                .map_err(broken)?;
            self.dirty = None;
        }
        self.about = Some((Instant::now(), about.clone()));
        Ok(about)
    }

    /// What was about to be done when the answer didn't come, or this program ended: if it was done, that's how both sides
    /// were last. So it's not taken for something that somebody else did.
    fn what_was_done(&mut self) -> Got<()> {
        self.dim.clear();
        let all = self.store.all_doing().map_err(broken)?;
        for d in &all {
            let rows = self.store.all().map_err(broken)?;
            let rows: HashMap<i64, Row> = rows.into_iter().map(|r| (r.key, r)).collect();
            let known = d.keys.first().and_then(|k| rows.get(k));
            // (to where it was to go, as that's called now)
            // (here a name may be written in another way, as on a Mac)
            let own = |r| own_name(r).filter(|_| !d.there);
            let to = d.to.as_ref().and_then(|(up, name)| {
                let same = known.and_then(own).filter(|n| nfc(n) == *name);
                let (mut at, mut path) = (*up, same.unwrap_or(name).to_string());
                while at != TOP {
                    let r = rows.get(&at)?;
                    path = join(own(r).unwrap_or(&r.name), &path);
                    at = r.parent;
                }
                Some(path)
            });
            let done = match (&d.to, to, known) {
                (_, _, None) | (Some(_), None, _) => Some(false),
                (None, _, _) if !d.there => Some(self.disk.stat(Path::new(&d.path)).is_err()),
                // (a file's own content is looked at as always)
                (_, Some(to), Some(r)) if !d.there => Some(
                    self.disk.stat(Path::new(&d.path)).is_err()
                        && self.disk.is(&r.stat, Path::new(&to)) != crate::gate::Is::Another,
                ),
                (_, to, Some(r)) => match self.server.look(to.as_ref().unwrap_or(&d.path)) {
                    // (another one may have its name by now)
                    Ok(i) => Some(to.is_some() == (i.id == r.id)),
                    Err(No::NotFound) => Some(to.is_none()),
                    Err(e) if whole(self.server, &e) => return Err(e),
                    Err(_) => None,
                },
            };
            match (done, &d.to, known) {
                (None, ..) => {
                    self.dim.extend(&d.keys);
                    continue;
                }
                (Some(true), None, _) => self
                    .store
                    .together(|| {
                        // (whoever puts it back online later on means it)
                        self.store.arrived(0, &d.path)?;
                        // (and somebody may have moved it away before it could be deleted: then it's new where it is)
                        d.keys.iter().try_for_each(|k| {
                            if let Some(r) = rows.get(k) {
                                self.store.list_again(r.parent)?;
                            }
                            self.store.arrived(*k, "")?;
                            self.store.forget(*k)
                        })
                    })
                    .map_err(broken)?,
                (Some(true), Some((up, name)), Some(r)) => {
                    let mut r = r.clone();
                    (r.parent, r.name) = (*up, name.clone());
                    r.disk = r.disk.filter(|n| nfc(&n.to_string_lossy()) == *name);
                    // (what's new there is only found where it's looked for)
                    self.store.list_again(rows[&r.key].parent).map_err(broken)?;
                    self.store.list_again(*up).map_err(broken)?;
                    self.store.put(&r).map_err(broken)?;
                }
                _ => {}
            }
            if done == Some(true) {
                self.dirty = None;
            }
            self.store.did(d.n).map_err(broken)?;
        }
        Ok(())
    }

    /// New files that were sent and never got an answer: if they're there, both sides had them. So what happened to them
    /// since, on either side, is seen as with all others.
    fn new_ones_that_arrived(&mut self) -> Got<()> {
        let sent = self.store.sent_new().map_err(broken)?;
        if sent.is_empty() || self.store.about("joined").map_err(broken)?.is_empty() {
            return Ok(());
        }
        let mut dirs: HashMap<i64, String> = HashMap::from([(TOP, String::new())]);
        let mut numbers: HashSet<i64> = HashSet::new();
        for r in self.store.all().map_err(broken)? {
            numbers.insert(r.id);
            let path = dirs.get(&r.parent).map(|up| join(up, &r.name));
            dirs.extend(path.filter(|_| r.dir).map(|p| (r.key, p)));
        }
        let by_path: HashMap<String, i64> = dirs.into_iter().map(|(k, p)| (p, k)).collect();
        for (path, at, sent) in &sent {
            let (up, name) = path.rsplit_once('/').unwrap_or(("", path));
            let item = match self.server.look(path) {
                Ok(i) => Some(i),
                // (a server may still be at it, long after anybody waited for its answer)
                Err(No::NotFound) if now() - at < 86_400 => continue,
                Err(No::NotFound) => None,
                Err(e) if whole(self.server, &e) => return Err(e),
                Err(_) => continue,
            };
            // (whatever had that name before is somewhere else there by now, as this one has it)
            if let (Some(i), Some(up)) = (item, by_path.get(up))
                && let Some((s, whole)) = match i.dir {
                    // (an empty folder by that name: whoever made it, it's the same one)
                    true => sent.iter().find(|s| s.hash == [0; 20]).map(|s| (s, false)),
                    false => {
                        let whole = sent.iter().find(|s| look::is_sent(s, &i));
                        // (by its mark it's ours, and somebody went on with it since. With another service around, two
                        // computers send the same new files in the same moments: then nobody can be that sure)
                        let guest = self.set.rules.guest;
                        let ours = || sent.iter().find(|s| s.at == i.made && !guest);
                        let ours = || ours().filter(|s| s.till != -1 && s.hash != [0; 20]);
                        whole.map(|s| (s, true)).or_else(|| Some((ours()?, false)))
                    }
                }
                && !(i.away || i.sealed || numbers.contains(&i.id))
                && (!i.dir || self.server.list(path).is_ok_and(|l| l.items.is_empty()))
            {
                let r = Row {
                    key: 0,
                    parent: *up,
                    name: name.into(),
                    disk: None,
                    dir: i.dir,
                    stat: s.stat,
                    hash: (!i.dir).then_some(s.hash),
                    sum: if whole {
                        i.hash
                    } else {
                        (!i.dir).then_some(s.hash)
                    },
                    drive: false,
                    id: i.id,
                    size: if i.dir { 0 } else { s.stat.size },
                    etag: if whole { i.etag } else { String::new() },
                    mtime: i.mtime,
                    can: i.can,
                    extra: false,
                    mount: i.mount,
                    top: false,
                };
                self.store.put(&r).map_err(broken)?;
                // (it may be gone here by now, which nobody will tell of again)
                self.dirty = None;
                if r.dir {
                    self.store.set_about("top", "").map_err(broken)?;
                }
            }
            self.store.arrived(0, path).map_err(broken)?;
        }
        Ok(())
    }

    /// Whether another service syncs the same folder. It may start to at any time.
    pub fn guest(&mut self, on: bool) {
        if self.set.rules.guest != on {
            (self.set.rules.guest, self.scope.guest) = (on, on);
            self.dirty = None;
        }
    }

    /// Forgets what was the same: both sides are joined from scratch.
    pub fn resync(&mut self) -> Got<()> {
        self.join(true)
    }

    /// `same`: both sides are the ones that they were, so what was last the same still tells which one changed since.
    fn join(&mut self, same: bool) -> Got<()> {
        if !same {
            self.old.clear();
        } else {
            let mut paths: HashMap<i64, String> = HashMap::from([(TOP, String::new())]);
            for r in self.store.all().map_err(broken)? {
                let Some(path) = paths.get(&r.parent).map(|up| join(up, &r.name)) else {
                    continue;
                };
                if r.dir {
                    paths.insert(r.key, path);
                } else {
                    self.old.insert(path, (r.hash, r.etag));
                }
            }
        }
        // (whether it's still the same server is asked next: see `meet`)
        let names = ["instance", "fingerprint"];
        let is = names.map(|n| self.store.about(n).unwrap_or_default());
        let rules = self.store.about("rules").map_err(broken)?;
        self.store.clear(same).map_err(broken)?;
        // (this program may be stopped before they're joined)
        self.store.set_was(&self.old).map_err(broken)?;
        for (name, is) in names.iter().zip(is).filter(|x| same && !x.1.is_empty()) {
            self.store.set_about(name, &is).map_err(broken)?;
        }
        // (the rules that it began with: else nobody sees that they become others)
        if !rules.is_empty() {
            self.store.set_about("rules", &rules).map_err(broken)?;
        }
        self.dirty = None;
        Ok(())
    }

    /// Other rules for what syncs, or another folder: then "it isn't there" doesn't mean that somebody deleted it.
    fn same_rules(&mut self, dry: bool) -> Got<()> {
        // (which way it syncs, too: what was deleted on a side that didn't count isn't carried out years later)
        let r = self.set.rules;
        let is = format!(
            "{}\n{} {} {}\n{}",
            // (it may be a link to where it really is)
            self.disk
                .root
                .canonicalize()
                .unwrap_or(self.disk.root.clone())
                .display(),
            r.up,
            r.down,
            r.delete_there,
            self.scope.text()
        );
        let was = self.store.about("rules").map_err(broken)?;
        if was == is {
            return Ok(());
        }
        if dry {
            self.doubting |= !was.is_empty();
            return Ok(());
        }
        if !was.is_empty() {
            match was.lines().next() == is.lines().next() {
                true => self.store.doubt_all().map_err(broken)?,
                // (in another folder nothing is as it was)
                false => self.join(false)?,
            }
            (self.about, self.dirty) = (None, None);
        }
        self.store.set_about("rules", &is).map_err(broken)
    }

    /// Whether anything was deleted, or agreed to be
    pub fn has_deleted(&self) -> bool {
        !self.agreed.is_empty() || self.deleted.iter().any(|d| !d.is_empty())
    }

    /// How many were deleted on each side within the last hour. A slow delete is one, too.
    fn lately(&mut self) -> [usize; 2] {
        let hour = Duration::from_secs(3600);
        if self.ages.2.elapsed() >= hour {
            let top = self.store.newest().unwrap_or(i64::MAX);
            self.ages = (self.ages.1, top, Instant::now());
        }
        self.deleted.each_mut().map(|d| {
            d.retain(|(t, _)| t.elapsed() < hour);
            d.iter().map(|(_, n)| n).sum()
        })
    }

    /// What happened here since the last pass.
    pub fn heard(&mut self, news: crate::watch::News) {
        if !self.disk.steady {
            let before = self.touched.len();
            let may = |p: &PathBuf| {
                let path = nfc(&p.to_string_lossy());
                [In::Yes, In::Through]
                    .iter()
                    .any(|how| self.scope.file(&path, 0, *how))
            };
            self.touched.extend(news.files.into_iter().filter(may));
            if self.touched.len() != before {
                self.note_touched();
            }
        }
        match (news.all, &mut self.dirty) {
            (true, _) => self.dirty = None,
            (_, Some(d)) => d.extend(news.dirs),
            _ => {}
        }
    }

    /// (this program may be stopped before it gets to them)
    pub(super) fn note_touched(&self) {
        let all: Vec<&str> = self.touched.iter().filter_map(|p| p.to_str()).collect();
        let _ = self.store.set_about("touched", &all.join("\0"));
    }

    /// A file is being written to, and the person should know when that never ends. `read`: that showed while it was read.
    fn writing(&mut self, at: &Path, read: bool) -> u32 {
        let (n, long) = self.waits.writing(at, read);
        if long {
            self.blocked(&nfc(&at.to_string_lossy()), Block::Writing);
        }
        n
    }

    /// Whether a file that's written to again and again is read once more now.
    fn may_read(&self, at: &Path, is: &Stat) -> bool {
        self.waits.may_read(at, age(is.mtime))
    }

    /// What's still waiting for another try, for one that isn't going to be there for that.
    pub fn tell_waiting(&mut self) {
        let mut all = self.waits.all();
        let coming = std::mem::take(&mut self.coming);
        all.extend(coming.into_iter().map(|path| (path, Block::BothChanged)));
        for (path, why) in all {
            if !self.said.contains_key(&path) {
                self.blocked(&path, why);
            }
        }
    }

    /// Whether everything there has to be looked at: some storages don't tell of all changes. Once a day is enough.
    fn all_there(&self) -> Got<bool> {
        let last = self.store.about("listed").map_err(broken)?;
        let ago = last.parse::<i64>().map_or(i64::MAX, |t| now() - t);
        Ok(!(0..86_400).contains(&ago))
    }

    /// `force`: deletes any number. `dry`: only says what it would do.
    pub fn pass(&mut self, force: bool, dry: bool) -> Got<End> {
        // (first of all: a drive that isn't there yet says nothing about anything)
        if !self.disk.root.is_dir() && self.store.newest().map_err(broken)? > 0 {
            return Err(No::Local(
                std::io::ErrorKind::NotFound,
                format!("{} isn't there", self.disk.root.display()),
            ));
        }
        self.same_rules(dry)?;
        if !dry {
            self.look_after();
        }
        // (nothing new anywhere: one small question is all it takes)
        let top = self.store.about("top").map_err(broken)?;
        let idle = self.dirty.as_ref().is_some_and(HashSet::is_empty);
        let fresh = self
            .about
            .as_ref()
            .is_some_and(|(t, _)| t.elapsed() < Duration::from_secs(3600));
        self.beat.set(Instant::now());
        self.began = false;
        self.more = false;
        if idle
            && fresh
            && !top.is_empty()
            && !dry
            && !self.all_there()?
            && self.server.look("")?.etag == top
        {
            return Ok(End::Done(false));
        }
        self.waits.next();
        let about = self.meet(dry)?;
        if !dry && !self.fresh {
            self.what_was_done()?;
            self.new_ones_that_arrived()?;
        }
        let mut p = self.load(about, dry)?;
        // (what's done from here on is found by the next look)
        let dirty = self.dirty.replace(HashSet::new());
        let dirty = dirty.map(|d| &d | &self.unfinished);
        self.joining = self.store.about("joined").map_err(broken)?.is_empty();
        let r = self.inner(&mut p, dirty, force, dry);
        // (all that could be done was: what still waits, for whatever reason, doesn't hold back the rest)
        let done = matches!(r, Ok(End::Done(_))) && !self.more && !p.held;
        if !dry && done && !self.old.is_empty() {
            let there: HashSet<String> = (1..p.f.nodes.len())
                .filter(|id| p.facts[*id].row.is_some())
                .filter_map(|id| p.f.path(Side::Here, id))
                .collect();
            // (what's left out meanwhile may be ticked again next year)
            let quiet = r == Ok(End::Done(false));
            let mut old = std::mem::take(&mut self.old);
            let n = old.len();
            old.retain(|path, _| !there.contains(path) && (!quiet || self.left_out(path)));
            self.old = old;
            if self.old.len() != n {
                self.store.set_was(&self.old).map_err(broken)?;
            }
        }
        if !dry && self.joining && done {
            self.store.set_about("joined", "1").map_err(broken)?;
            let top = self.store.newest().map_err(broken)?;
            self.ages = (top, top, Instant::now());
        }
        // (nor is it known where what was left for want of time is)
        if dry || self.more || !self.dim.is_empty() || !matches!(r, Ok(End::Done(_))) {
            self.dirty = None;
        }
        if !dry && done {
            self.settled(&p);
        }
        r
    }

    /// What was told of as not synced, and is settled without a line of its own: it's gone by now, on both sides, or it's the
    /// same on both. (All else is settled by the line of what was done with it.)
    fn settled(&mut self, p: &Pass) {
        // (a name that isn't plain text is told of as well as that goes: nobody can look for it. And what's only online and
        // can't come here isn't among what's known)
        let told = self
            .said
            .iter()
            .filter(|(path, why)| !why.contains(&Block::NameThere) && !path.contains('\u{fffd}'));
        let mut told: HashSet<String> = told.map(|s| s.0.clone()).collect();
        told.remove("");
        if told.is_empty() {
            return;
        }
        // (`dark`: folders that nobody could look into)
        let (mut done, mut dark) = (Vec::new(), HashSet::new());
        for id in 1..p.f.nodes.len() {
            let n = &p.f.nodes[id];
            let here = p.f.path(Side::Here, id);
            if n.dir && (n.here == Seen::Unknown || n.there == Seen::Unknown) {
                // (what's unknown is where it was)
                let mut at = Some(id);
                let mut names = Vec::new();
                while let Some((x, b)) = at.and_then(|x| Some((x, p.f.nodes[x].base.as_ref()?))) {
                    names.push(&b.name[..]);
                    at = (b.parent != ROOT && x != b.parent).then_some(b.parent);
                }
                names.reverse();
                dark.insert(names.join("/"));
            }
            let is = here.as_ref().is_some_and(|x| told.remove(x));
            if let Some(there) = p.f.path(Side::There, id) {
                told.remove(&there);
            }
            let same = n.base.is_some() && !n.dir && n.here == Seen::Same && n.there == Seen::Same;
            if let (true, true, Some(path), Some(r)) = (is, same, here, &p.facts[id].row) {
                // (looked at once more: not each folder is, at each pass)
                let now = self.disk.stat(&p.disk_path(id));
                let as_known = now.is_ok_and(|s| r.stat.like(&s, self.disk.steady));
                // (é written in two ways, or an edit under a hidden name: it's another one that's told of)
                let other = self.said[&path].iter().any(|b| match b {
                    Block::SameName => true,
                    Block::Refused(w) => w.starts_with(look::HIDDEN),
                    _ => false,
                });
                if as_known && !other && !self.waits.never_whole(&path) {
                    done.push(path);
                }
            }
        }
        let mut lists = HashMap::new();
        let away = |up: &str| self.said.get(up).is_some_and(|w| w.contains(&Block::Away));
        for path in told {
            let mut ups = path.match_indices('/').map(|(end, _)| &path[..end]);
            if !ups.any(|up| dark.contains(up) || away(up))
                && !self.disk.is_there(&path, &mut lists)
            {
                done.push(path);
            }
        }
        for path in done {
            self.said.remove(&path);
            (self.say)(Event::Settled(path));
        }
    }

    /// Replaced files that some program has open, or had.
    pub(super) fn look_after(&mut self) -> Vec<PathBuf> {
        let (kept, done) = self.disk.look_after();
        let copies = kept.iter().map(|k| k.1.clone()).collect();
        for (name, copy) in kept {
            let text = |p: PathBuf| p.to_string_lossy().into_owned();
            (self.say)(Event::KeptBoth(text(name), text(copy)));
        }
        if let Some(d) = &mut self.dirty {
            d.extend(done);
        }
        copies
    }

    /// What somebody did here in a place that can't be reached online for now: that can last, and nothing else tells of it.
    fn tell_out_of_reach(&mut self, p: &Pass) {
        // (one folder that can't be listed may be in the next minute)
        let long = self.dark.is_some_and(|since| now() - since > 3600);
        if p.away.is_empty() && !(long && !p.lost.is_empty()) {
            return;
        }
        for id in 1..p.f.nodes.len() {
            if !matches!(p.f.nodes[id].here, Seen::At { .. }) {
                continue;
            }
            let ups =
                std::iter::successors(Some(id), |x| Some(p.f.nodes[*x].at(Side::Here)?.parent));
            let mut ups = ups.take_while(|x| *x != ROOT).take(p.f.nodes.len());
            if ups.any(|x| p.away.contains(&x) || long && p.lost.contains(&x))
                && let Some(path) = p.f.path(Side::Here, id)
            {
                let why = "the server can't reach the place that it's in for now";
                self.blocked(&path, Block::Refused(why.into()));
            }
        }
    }

    fn inner(
        &mut self,
        p: &mut Pass,
        dirty: Option<HashSet<PathBuf>>,
        force: bool,
        dry: bool,
    ) -> Got<End> {
        let begin = Instant::now();
        self.coming.clear();
        self.look_here(p, dirty)?;
        let all = self.all_there()? || self.doubting;
        self.look_there(p, all)?;
        if std::mem::take(&mut p.far) {
            *p = self.load(p.about.clone(), dry)?;
            self.look_here(p, None)?;
            self.look_there(p, all)?;
        }
        for side in [Side::Here, Side::There] {
            p.again |= p.f.untie(side);
        }
        // (what couldn't be looked at is asked for again by itself)
        if all && !dry {
            let now = now().to_string();
            self.store.set_about("listed", &now).map_err(broken)?;
        }
        // (names that were only meant for a moment)
        for id in 1..p.f.nodes.len() {
            for (i, side) in [Side::Here, Side::There].into_iter().enumerate() {
                let n = &mut p.f.nodes[id];
                // (a new one that has such a name gets the right one once it's on both sides)
                if n.base.is_some()
                    && let Some(at) = n.at(side)
                    && let Some(name) = p.odd.get(&at.name)
                {
                    let (parent, name) = (at.parent, name.clone());
                    // (one whose name another one has taken is remembered without: then it hasn't moved, either)
                    let lost = n.base.clone().filter(|b| b.name.starts_with('/'));
                    n.right = lost.is_some().then(|| name.clone());
                    n.meant[i] = Some(lost.unwrap_or(plan::Place { parent, name }));
                }
            }
        }
        if self.set.rules.guest {
            Self::apart(p, &|_, _, _| true);
        } else if !self.disk.steady {
            // (without lasting numbers, the same move on both sides looks like that, too)
            let kids = p.kids();
            Self::apart(p, &|p, id, twin| {
                let r = p.facts[id].row.as_ref();
                let same = match p.f.nodes[id].dir {
                    true => self.same_inside(p, &kids, id, &p.disk_path(twin)),
                    false => r
                        .zip(p.stat(twin))
                        .is_some_and(|(r, s)| r.stat.like(&s, false)),
                };
                p.f.nodes[id].here == Seen::Gone && same
            });
        }
        self.compare(p)?;
        self.tell_out_of_reach(p);
        self.looked = begin.elapsed();
        if !self.dim.is_empty() {
            for id in 1..p.f.nodes.len() {
                let key = p.facts[id].row.as_ref().map(|r| r.key);
                if key.is_some_and(|k| self.dim.contains(&k)) {
                    let n = &mut p.f.nodes[id];
                    (n.here, n.there) = (Seen::Unknown, Seen::Unknown);
                }
            }
            p.again = true;
        }
        // (something moved while everything was looked at may have been missed in both places. So when anything happened
        // meanwhile, only what the look before didn't find, either, is gone)
        let gone = |p: &Pass, s: usize| -> HashSet<i64> {
            let all = (1..p.f.nodes.len()).filter(|id| {
                let n = &p.f.nodes[*id];
                let is = [&n.here, &n.there];
                *is[s] == Seen::Gone && *is[1 - s] != Seen::Gone
            });
            all.filter_map(|id| Some(p.facts[id].row.as_ref()?.key))
                .collect()
        };
        let all = [gone(p, 0), gone(p, 1)];
        let stirred = match dry {
            true => [false; 2],
            false => [
                self.stirred_here(p) && !all[0].is_empty(),
                !all[1].is_empty() && self.stirred_there(p)?,
            ],
        };
        let before = match dry {
            true => all,
            false => std::mem::replace(&mut self.gone, all),
        };
        for (s, before) in before.iter().enumerate() {
            for id in 1..p.f.nodes.len() {
                let far = s == 1 && self.far_away(p, id);
                let Some(key) = p.facts[id].row.as_ref().map(|r| r.key) else {
                    continue;
                };
                let n = &mut p.f.nodes[id];
                let up = n.base.as_ref().map(|b| b.parent);
                let seen = if s == 0 { &mut n.here } else { &mut n.there };
                // (gone on both sides: nothing is deleted for that)
                let new = self.gone[s].contains(&key) && !before.contains(&key);
                if *seen != Seen::Gone || !new || !(stirred[s] || far && !dry) {
                    continue;
                }
                *seen = Seen::Unknown;
                (p.again, p.held) = (true, true);
                let up = up.map(|up| p.disk_path(up));
                if let (0, Some(up), Some(d)) = (s, up, &mut self.dirty) {
                    d.insert(up);
                }
            }
        }
        // (gone from where it was, while some other place couldn't be looked at: it may have moved there)
        if p.unsure != [false; 2] {
            let long = self.dark.is_some_and(|since| now() - since > 3600);
            for id in 1..p.f.nodes.len() {
                let n = &p.f.nodes[id];
                let mine = matches!(n.here, Seen::At { changed: true, .. });
                if long && p.unsure[1] && mine && n.there == Seen::Gone && n.base.is_some() {
                    let path = p.f.path(Side::Here, id).unwrap_or_default();
                    let why = "it isn't online any more, or it's in a folder there that can't be looked into for now";
                    self.blocked(&path, Block::Refused(why.into()));
                }
                for (s, unsure) in p.unsure.into_iter().enumerate() {
                    let n = &mut p.f.nodes[id];
                    let seen = if s == 0 { &mut n.here } else { &mut n.there };
                    if unsure
                        && *seen == Seen::Gone
                        && let Some(b) = &n.base
                    {
                        let up = b.parent;
                        *seen = Seen::Unknown;
                        p.held = true;
                        // (it has to be seen again that it's gone)
                        let up = p.disk_path(up);
                        if let (0, Some(d)) = (s, &mut self.dirty) {
                            d.insert(up);
                        }
                    }
                }
            }
            p.again = true;
        }
        for id in std::mem::take(&mut p.hidden) {
            if p.f.nodes[id].here == Seen::Gone {
                p.f.nodes[id].here = Seen::Unknown;
            }
        }
        for id in std::mem::take(&mut p.stuck) {
            let n = &mut p.f.nodes[id];
            if n.there == Seen::Gone {
                n.here = Seen::Gone;
            }
        }
        // (gone there, but not to be deleted here yet)
        for id in &p.busy {
            let n = &mut p.f.nodes[*id];
            if n.there == Seen::Gone && n.base.is_some() {
                n.there = Seen::Unknown;
            }
        }
        for id in &p.murky {
            let n = &mut p.f.nodes[*id];
            if n.here == Seen::Gone {
                n.there = Seen::Unknown;
            }
        }
        // (of what's in a folder that nobody can say anything about, nobody can say that it's gone)
        for side in [Side::Here, Side::There] {
            for id in 1..p.f.nodes.len() {
                let (mut at, mut dark) = (id, false);
                for _ in 0..p.f.nodes.len() {
                    match (p.f.nodes[at].seen(side), &p.f.nodes[at].base) {
                        (Seen::Gone, Some(b)) if b.parent != ROOT => at = b.parent,
                        (seen, _) => {
                            dark = at != id && *seen == Seen::Unknown;
                            break;
                        }
                    }
                }
                if dark {
                    match side {
                        Side::Here => p.f.nodes[id].here = Seen::Unknown,
                        Side::There => p.f.nodes[id].there = Seen::Unknown,
                    }
                }
            }
        }
        // (and what was taken for gone until now may turn out to be inside something that's in it)
        for side in [Side::Here, Side::There] {
            p.again |= p.f.untie(side);
        }
        self.let_go(p)?;
        if self.set.rules.guest {
            self.calm(p);
        }
        if self.set.rules.guest {
            self.put_aside(p);
            self.brought_late(p);
        }
        let mut plan = plan::plan(&p.f, self.set.rules);
        let number = self.disk.number().unwrap_or_default();
        let was = self.store.about("root").map_err(broken)?;
        // (a folder that isn't the one it was, with something missing in it: its drive may be away)
        let is = self
            .disk
            .stat(std::path::Path::new(""))
            .map_or(0, |s| s.ino);
        let gone = std::mem::replace(&mut self.root, is);
        // (on a drive without lasting numbers they still tell as long as this runs)
        let other =
            !was.is_empty() && (was != number && !number.is_empty() || gone != 0 && gone != is);
        let other = other || self.other_token();
        let lately = self.lately();
        if force && !dry {
            let goes = (1..p.f.nodes.len()).filter(|id| {
                let n = &p.f.nodes[*id];
                plan.place[*id].is_none() && (n.here != Seen::Gone || n.there != Seen::Gone)
            });
            let goes = goes.filter_map(|id| Some(p.facts[id].row.as_ref()?.key));
            self.agreed.extend(goes);
            // (and what's looked at once more before it goes)
            self.agreed.extend(self.gone.iter().flatten());
        }
        let agreed = |id: Id| {
            let r = p.facts[id].row.as_ref();
            r.is_some_and(|r| self.agreed.contains(&r.key))
        };
        if let Some(t) = plan::too_many(&p.f, &plan, self.set.many, lately, other, &agreed)
            && !force
        {
            let path = p.f.path(t.side, t.first).unwrap_or_default();
            if !dry {
                self.root = if gone != 0 { gone } else { is };
                return Ok(End::TooMany(t, path));
            }
        }
        if dry {
            for s in &plan.steps {
                self.would(p, &plan, s);
            }
            return Ok(End::Done(false));
        }
        // (an older copy of the folder is in its place, from a backup perhaps: that's not somebody's newest work. Or of a
        // drive that's mounted in it)
        let another = |mut id: Id| {
            while id != ROOT && !p.f.nodes[id].swapped {
                id = p.f.nodes[id].at(Side::Here).map_or(ROOT, |b| b.parent);
            }
            other || id != ROOT
        };
        let over = |s: &Step| matches!(s, Step::Upload(id) if p.f.nodes[*id].there != Seen::Gone && another(*id));
        if !dry && plan.steps.iter().any(over) {
            self.join(false)?;
            return Ok(End::Done(true));
        }
        // (what's missing isn't asked about yet: then it's still the other one the next time)
        if p.held && gone != 0 {
            self.root = gone;
        }
        if p.held {
            p.drives.clear();
            for id in 1..p.f.nodes.len() {
                if p.f.nodes[id].swapped {
                    p.facts[id].drive = None;
                }
            }
        }
        if was != number && !number.is_empty() && !dry && !p.held {
            self.store.set_about("root", &number).map_err(broken)?;
        }
        for (path, number) in &p.drives {
            let name = format!("drive:{path}");
            self.store.set_about(&name, number).map_err(broken)?;
        }
        while self.live_on(p, &plan)? {
            plan = plan::plan(&p.f, self.set.rules);
        }
        #[cfg(test)]
        if !plan.steps.is_empty() {
            let all: Vec<String> = (1..p.f.nodes.len())
                .filter(|i| {
                    let n = &p.f.nodes[*i];
                    n.here != Seen::Same || n.there != Seen::Same
                })
                .map(|i| {
                    let n = &p.f.nodes[i];
                    let path = |s| p.f.path(s, i);
                    format!(
                        "{i}: {:?} {:?} / {:?} {:?}",
                        path(Side::Here),
                        n.here,
                        path(Side::There),
                        n.there
                    )
                })
                .collect();
            (self.say)(Event::Trouble(format!(
                "{:?}\n    {}",
                plan.steps,
                all.join("\n    ")
            )));
        }
        if self.has_work(p, &plan) {
            self.began = true;
            (self.say)(Event::Starting);
        }
        let r = self.carry(p, &plan);
        if r.is_ok() && !p.held {
            self.new_token()?;
        }
        r
    }

    /// Files that were deleted online, but what's here in their place may be another one that was moved there: it has the
    /// same text and date, and that one is missing. (A drive that keeps a file's number tells which it is.)
    fn came_here(&self, p: &Pass, plan: &plan::Plan) -> Vec<Id> {
        let gone = |id: &Id| {
            let n = &p.f.nodes[*id];
            plan.place[*id].is_none() && n.here == Seen::Same && n.there == Seen::Gone && !n.dir
        };
        if self.disk.steady || !(1..p.f.nodes.len()).any(|id| gone(&id)) {
            return Vec::new();
        }
        let what = |id: Id| {
            let r = p.facts[id].row.as_ref().filter(|r| r.stat.size > 0)?;
            // (its date as it is now: that's the one it came with, when it was another one)
            let is = p.stat(id).unwrap_or(r.stat);
            Some((r.hash?, r.stat.size, is.mtime))
        };
        let missing: HashSet<_> = (1..p.f.nodes.len())
            .filter(|id| {
                let n = &p.f.nodes[*id];
                !n.dir && matches!(n.here, Seen::Gone | Seen::Unknown) && n.there != Seen::Gone
            })
            .filter_map(what)
            .collect();
        (1..p.f.nodes.len())
            .filter(|id| gone(id) && what(*id).is_some_and(|x| missing.contains(&x)))
            .collect()
    }

    /// What was deleted on one side and lives on all the same (it was renamed on the other, say, or it's in a folder that
    /// somebody shares) is brought back as something new. From here on it is new: else, should this pass end before all of
    /// it is there, what's missing in a folder that's back would look as if somebody had deleted it from there.
    fn live_on(&mut self, p: &mut Pass, plan: &plan::Plan) -> Got<bool> {
        let only_on = |p: &Pass, id: Id| {
            let n = &p.f.nodes[id];
            p.facts[id].row.as_ref()?;
            match (&n.here, &n.there) {
                (Seen::Unknown, _) | (_, Seen::Unknown) | (Seen::Gone, Seen::Gone) => None,
                (Seen::Gone, _) => Some(Side::There),
                (_, Seen::Gone) => Some(Side::Here),
                _ => None,
            }
        };
        let mut inside: HashMap<Id, Vec<Id>> = HashMap::new();
        for (id, place) in plan.place.iter().enumerate().skip(1) {
            if let Some(at) = place {
                inside.entry(at.parent).or_default().push(id);
            }
        }
        let mut all: HashSet<Id> = HashSet::new();
        for s in &plan.steps {
            match s {
                Step::Upload(id) if only_on(p, *id) == Some(Side::Here) => drop(all.insert(*id)),
                Step::MakeDir(side, id) if only_on(p, *id) == Some(side.other()) => {
                    let mut todo = vec![*id];
                    while let Some(id) = todo.pop() {
                        if all.insert(id) {
                            let kids = inside.get(&id).into_iter().flatten().copied();
                            todo.extend(kids.filter(|x| only_on(p, *x) == Some(side.other())));
                        }
                    }
                }
                _ => {}
            }
        }
        all.extend(self.came_here(p, plan));
        if all.is_empty() {
            return Ok(false);
        }
        // (a folder is still known as long as anything known was in it)
        loop {
            let known = (1..p.f.nodes.len()).filter(|id| !all.contains(id));
            let known = known.filter(|id| p.facts[*id].row.is_some());
            let up: HashSet<Id> = known
                .filter_map(|id| Some(p.f.nodes[id].base.as_ref()?.parent))
                .collect();
            let before = all.len();
            all.retain(|id| !up.contains(id));
            if all.len() == before {
                break;
            }
        }
        if all.is_empty() {
            return Ok(false);
        }
        self.new_from_now(p, &all)?;
        Ok(true)
    }

    /// These are on one side only, and new there: that they were on both is forgotten.
    fn new_from_now(&mut self, p: &mut Pass, all: &HashSet<Id>) -> Got<()> {
        // (what's new online is only found where it's looked for. This pass may not get to bring it here)
        let mut look: HashSet<Id> = HashSet::new();
        for id in all.iter().filter(|id| p.f.nodes[**id].here == Seen::Gone) {
            let mut at = *id;
            while let Some(up) = p.f.nodes[at].at(Side::There).map(|x| x.parent)
                && look.insert(up)
                && up != ROOT
            {
                at = up;
            }
        }
        let mut rows = Vec::new();
        for id in look.iter().filter(|id| !all.contains(id)) {
            if let Some(r) = &mut p.facts[*id].row {
                r.etag.clear();
                rows.push(r.clone());
            }
        }
        let keys: Vec<i64> = all
            .iter()
            .filter_map(|id| Some(p.facts[*id].row.as_ref()?.key))
            .collect();
        let s = &self.store;
        if !p.dry {
            s.together(|| {
                if !look.is_empty() {
                    s.set_about("top", "")?;
                }
                rows.iter().try_for_each(|r| s.put(r).map(drop))?;
                keys.iter().try_for_each(|k| s.forget(*k))
            })
            .map_err(broken)?;
        }
        all.iter().for_each(|id| p.is_new(*id));
        Ok(())
    }

    /// With a `guest`: the OneDrive client finds a version here that it has never heard of, as it came through this service, and
    /// gives it the name of a kept copy. Then it puts the one in place that's online there, which may be older. Nobody wished
    /// to go back, or to delete it: as long as it may still come, nothing is done, and then both are kept, the newest with the
    /// name. But what somebody puts there is followed, however old it is, and so is what comes a second time.
    fn brought_late(&mut self, p: &mut Pass) {
        if !self.set.rules.up || !self.set.rules.down || p.dry {
            return;
        }
        // (it may only come with the client's next round, of which there's one every two hours at the least)
        let (soon, late) = (self.set.patience, self.set.patience * 50);
        let within = |t: i64, d: Duration| (0..d.as_secs() as i64).contains(&(now() - t));
        let mut copies: HashMap<PathBuf, Vec<Found>> = HashMap::new();
        for id in 1..p.f.nodes.len() {
            let n = &p.f.nodes[id];
            let (Some(old), false, Seen::Same) = (n.base.clone(), n.dir, &n.there) else {
                continue;
            };
            let is = match &n.here {
                Seen::Gone => None,
                Seen::At {
                    place,
                    changed: true,
                } if *place == old => p.stat(id),
                _ => continue,
            };
            let Some(r) = p.facts[id].row.as_ref() else {
                continue;
            };
            // (it gives it its date only after it has read it whole once more)
            let young = is.is_some_and(|s| within(s.seconds(), soon));
            if is.is_some_and(|s| !young && s.seconds() >= r.mtime) {
                continue;
            }
            let was = r.stat;
            let dir = p.disk_path(old.parent);
            let near = copies.entry(dir.clone()).or_insert_with(|| {
                let mut all = self.disk.list(&dir).unwrap_or_default();
                all.retain(|f| {
                    f.what == What::File && crate::scope::is_copy(&f.name.to_string_lossy())
                });
                all
            });
            // (the very file that was there, and not only the same in it: somebody may have put an older one there since)
            let same = |f: &&Found| f.stat.like(&was, false) && f.stat.ino == was.ino;
            let Some(copy) = near.iter().find(same) else {
                continue;
            };
            let Some(is) = is.filter(|_| !young) else {
                // (since it got that name)
                if within(copy.stat.ctime / 1_000_000_000, late) {
                    if let Some(d) = &mut self.dirty {
                        d.insert(dir);
                    }
                    self.coming
                        .insert(p.f.path(Side::There, id).unwrap_or_default());
                    p.f.nodes[id].here = Seen::Unknown;
                    p.again = true;
                }
                continue;
            };
            let hash = |rel: &Path| self.disk.hash(rel, &|| self.stopped()).ok().map(|h| h.0);
            let alike = |f: &&Found| f.stat.size == is.size && !same(f);
            let mut alike = near.iter().filter(alike).peekable();
            if alike.peek().is_some() {
                let is = hash(&p.disk_path(id));
                if is.is_none() || alike.any(|f| hash(&dir.join(&f.name)) == is) {
                    continue;
                }
            }
            p.f.nodes[id].there = Seen::At {
                place: old,
                changed: true,
            };
        }
    }

    /// With a `guest`: a file has another name on one side, and on the other there's something else in it. That may be an edit
    /// of it. But most often somebody put the old one aside and began a new one with its name, and each service has brought
    /// only half of that yet. So it waits for a while, and then they're two: neither may be lost for the other.
    fn put_aside(&mut self, p: &mut Pass) {
        for id in 1..p.f.nodes.len() {
            let n = &p.f.nodes[id];
            let side = [Side::Here, Side::There]
                .into_iter()
                .find(|s| n.moved(*s) && !n.changed(*s) && n.changed(s.other()));
            let (Some(side), Some(old), false) = (side, n.base.clone(), n.dir) else {
                continue;
            };
            let other = side.other();
            let (Some(to), true) = (n.at(side).cloned(), n.at(other) == Some(&old)) else {
                continue;
            };
            if !p.dry && self.still_coming(p, id) {
                let dirs = [&to, &old].map(|at| p.disk_path(at.parent));
                if let Some(d) = &mut self.dirty {
                    d.extend(dirs);
                }
                let n = &mut p.f.nodes[id];
                (n.here, n.there) = (Seen::Unknown, Seen::Unknown);
                p.again = true;
                continue;
            }
            let at = |place: &plan::Place| Seen::At {
                place: place.clone(),
                changed: true,
            };
            // (a new one with the old name may be there, too)
            let new = (1..p.f.nodes.len()).find(|x| {
                let x = &p.f.nodes[*x];
                let is = x.base.is_none() && !x.dir && *x.seen(other) == Seen::Gone;
                is && x.at(side) == Some(&old)
            });
            let (stat, item) = (p.stat(id), carry::wanted(p, id));
            let twin = p.add(false);
            p.twins.insert(id, twin);
            let n = p.f.nodes[id].clone();
            let t = &mut p.f.nodes[twin];
            (t.can, t.mount) = (n.can, n.mount);
            let mut give = |to: Id, side: Side, place: &plan::Place| {
                *p.f.nodes[to].seen_mut(side) = at(place);
                *p.f.nodes[id].seen_mut(side) = Seen::Gone;
                match side {
                    Side::Here => {
                        p.facts[to].stat = stat;
                        p.facts[to].hash = p.facts[id].hash.take();
                        p.facts[to].disk = p.facts[id].disk.take();
                    }
                    Side::There => {
                        p.facts[to].item = item.clone().map(|i| Item { dir: false, ..i });
                        p.facts[id].item = None;
                    }
                }
            };
            give(twin, side, &to);
            if let Some(new) = new {
                give(new, other, &old);
            }
        }
    }

    /// Of what's gone here and in doubt, that which has only moved: something new here is just the same. (Where numbers
    /// last that's known already. Elsewhere only the content tells.)
    fn went_elsewhere(&self, p: &mut Pass) -> Got<HashSet<Id>> {
        let gone = |p: &Pass, id: Id| {
            let n = &p.f.nodes[id];
            let r = p.facts[id].row.as_ref();
            n.here == Seen::Gone && r.is_some_and(|r| p.doubt.contains(&r.key))
        };
        let mut out = HashSet::new();
        let all: Vec<Id> = (1..p.f.nodes.len()).filter(|id| gone(p, *id)).collect();
        let row = |p: &Pass, id: Id| p.facts[id].row.as_ref().map(|r| (r.stat.size, r.hash));
        let sizes: HashSet<u64> = all.iter().filter_map(|id| Some(row(p, *id)?.0)).collect();
        let mut new: HashSet<Hash> = HashSet::new();
        let last = self.store.about("doubted").map_err(broken)?;
        let last = last.parse().unwrap_or(0);
        for id in 1..p.f.nodes.len() {
            let n = &p.f.nodes[id];
            // (or it was brought over since. One that was there already is only another one with the same text)
            let r = p.facts[id].row.as_ref();
            if let Some(r) = r.filter(|r| r.key > last && n.here != Seen::Gone) {
                new.extend(r.hash.filter(|_| r.stat.size > 0));
            }
            let is = n.base.is_none() && !n.dir && matches!(n.here, Seen::At { .. });
            let size = p.stat(id).filter(|_| is).map(|s| s.size);
            if size.is_none_or(|s| s == 0 || !sizes.contains(&s)) {
                continue;
            }
            match self.disk.hash(&p.disk_path(id), &|| self.stopped()) {
                Ok((h, _)) => drop(new.insert(h)),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Err(No::Stopped),
                Err(_) => {}
            }
        }
        if new.is_empty() {
            return Ok(out);
        }
        // (and a folder when that's so with all that was in it. What's in one comes after it)
        let mut had: HashMap<Id, bool> = HashMap::new();
        for id in all.into_iter().rev() {
            let is = match p.f.nodes[id].dir {
                true => had.get(&id) == Some(&true),
                false => row(p, id).is_some_and(|r| r.1.is_some_and(|h| new.contains(&h))),
            };
            if is {
                out.insert(id);
            }
            if let Some(b) = &p.f.nodes[id].base {
                *had.entry(b.parent).or_insert(true) &= is;
            }
        }
        Ok(out)
    }

    /// After the rules became others: what's only on one side wasn't deleted on the other, as far as anybody knows. It's
    /// new there. What's on both sides is what it was, so a rename, or an edit that waits, is still known for what it is.
    fn let_go(&mut self, p: &mut Pass) -> Got<()> {
        let (mut sure, mut new) = (Vec::new(), HashSet::new());
        let went = self.went_elsewhere(p)?;
        for id in 1..p.f.nodes.len() {
            let key = p.facts[id].row.as_ref().map(|r| r.key);
            let Some(key) = key.filter(|k| p.doubt.contains(k)) else {
                continue;
            };
            let n = &p.f.nodes[id];
            if n.here == Seen::Unknown || n.there == Seen::Unknown {
                continue;
            }
            sure.push(key);
            let (here, there) = (n.here != Seen::Gone, n.there != Seen::Gone);
            // (nobody can be sure: what's replaced goes to the trash)
            p.careful.insert(id);
            if here == there || went.contains(&id) {
                continue;
            }
            new.insert(id);
        }
        self.new_from_now(p, &new)?;
        if !p.dry && !sure.is_empty() {
            self.store.sure(&sure).map_err(broken)?;
        }
        Ok(())
    }

    /// Whether the folder is an older copy of itself (a clone of the drive, or one that was put back).
    fn other_token(&self) -> bool {
        let ours = ["token", "token next"].map(|n| self.store.about(n).unwrap_or_default());
        let is = self.disk.token().unwrap_or_default();
        !ours[0].is_empty() && !ours.contains(&is) && !self.disk.half_marked()
    }

    /// After work was done, or when there's none yet: only then something would be missing in an older copy.
    fn new_token(&mut self) -> Got<()> {
        let was = self.store.about("token").map_err(broken)?;
        if !self.began && !was.is_empty() && !self.other_token() && !self.disk.half_marked() {
            return Ok(());
        }
        let next = format!("{:x}", now_exact());
        // (stopped in between, both count)
        // (and after a power cut the record mustn't be older than the folder)
        self.store
            .set_about_for_good("token next", &next)
            .map_err(broken)?;
        if self.disk.set_token(&next) {
            self.store.set_about("token", &next).map_err(broken)?;
        }
        Ok(())
    }

    /// Whether anything happened in the folders here since the look began.
    fn stirred_here(&mut self, p: &Pass) -> bool {
        let mut any = false;
        for (dir, was) in &p.times {
            let is = self.disk.stat(dir).ok();
            // (on some drives a time is only good to two seconds)
            let rough = !self.disk.steady && now() - was.seconds() < 3;
            if rough || is.is_none_or(|i| (i.ctime, i.mtime) != (was.ctime, was.mtime)) {
                any = true;
                if let Some(d) = &mut self.dirty {
                    d.insert(dir.clone());
                    d.extend(dir.parent().map(Path::to_path_buf));
                }
            }
        }
        if let Some(w) = self.watch.clone() {
            let news = w.wait(Duration::ZERO);
            any |= news != crate::watch::News::default();
            self.heard(news);
        }
        any
    }

    fn stirred_there(&self, p: &Pass) -> Got<bool> {
        let Some((etag, _)) = p.listed.get(&ROOT) else {
            return Ok(true);
        };
        Ok(self.server.look("")?.etag != *etag)
    }

    /// In a storage outside, of which the server doesn't always notice when something changes.
    fn far_away(&self, p: &Pass, id: Id) -> bool {
        p.facts[id]
            .row
            .as_ref()
            .is_some_and(|r| r.mount == "external")
    }

    /// Something was moved on one side, while the other side has a new one right there: with a `guest` that's no
    /// coincidence, but the same move, brought by the other service as something new. So it's taken for that: gone from
    /// where it was, and new in both places alike. (Else the two would get in each other's way, and one of them another
    /// name, which the other service brings to the next computer, and so on without end.)
    /// `is`: whether the two are really one.
    fn apart(p: &mut Pass, is: &dyn Fn(&Pass, Id, Id) -> bool) {
        // (a folder's own folders may be such pairs once it's one itself)
        while Self::apart_once(p, is) {}
    }

    fn apart_once(p: &mut Pass, is: &dyn Fn(&Pass, Id, Id) -> bool) -> bool {
        let mut new: HashMap<(plan::Place, bool), [Option<Id>; 2]> = HashMap::new();
        for (id, n) in p.f.nodes.iter().enumerate().skip(1) {
            let side = match (&n.base, &n.here, &n.there) {
                (None, Seen::At { .. }, Seen::Gone) => Side::Here,
                (None, Seen::Gone, Seen::At { .. }) => Side::There,
                _ => continue,
            };
            let place = n.at(side).expect("it's there").clone();
            new.entry((place, n.dir)).or_default()[(side == Side::There) as usize] = Some(id);
        }
        let mut again = false;
        for id in 1..p.f.nodes.len() {
            if new.is_empty() {
                return false;
            }
            for side in [Side::There, Side::Here] {
                let n = &p.f.nodes[id];
                if !n.moved(side) {
                    continue;
                }
                let (place, dir) = (n.at(side).expect("it's there").clone(), n.dir);
                let twin = new
                    .get_mut(&(place.clone(), dir))
                    .and_then(|t| t[(side == Side::Here) as usize].take_if(|t| is(p, id, *t)));
                let Some(twin) = twin else {
                    continue;
                };
                let (can, mount, extra) = (n.can, n.mount, n.extra);
                p.twins.insert(id, twin);
                let seen = Seen::At {
                    place,
                    changed: !dir,
                };
                if side == Side::There {
                    let Some(item) = carry::wanted(p, id) else {
                        continue;
                    };
                    p.facts[id].item = None;
                    // (what's in it was only known in the other one: it's still to be listed, though a move is no news to a
                    // folder's own ETag)
                    let etag = match dir && !p.listed.contains_key(&id) {
                        true => String::new(),
                        false => item.etag.clone(),
                    };
                    p.facts[twin].item = Some(Item { dir, etag, ..item });
                    if let Some(l) = p.listed.remove(&id) {
                        p.listed.insert(twin, l);
                    }
                    p.f.nodes[id].there = Seen::Gone;
                    let t = &mut p.f.nodes[twin];
                    (t.there, t.can, t.mount, t.extra) = (seen, can, mount, extra);
                } else {
                    let Some(stat) = p.stat(id) else {
                        continue;
                    };
                    let disk = p.facts[id].disk.take();
                    p.facts[id].stat = None;
                    (p.facts[twin].stat, p.facts[twin].disk) = (Some(stat), disk);
                    p.f.nodes[id].here = Seen::Gone;
                    p.f.nodes[twin].here = seen;
                    let own = p.parts.iter_mut().filter(|x| x.0 == id);
                    own.for_each(|x| x.0 = twin);
                }
                if !dir {
                    continue;
                }
                // (what's in it moved out of the old one into the new one)
                for n in &mut p.f.nodes[1..] {
                    let inside = n.at(side).filter(|at| at.parent == id);
                    let Some(name) = inside.map(|at| at.name.clone()) else {
                        continue;
                    };
                    let changed = n.changed(side);
                    let seen = match side {
                        Side::Here => &mut n.here,
                        Side::There => &mut n.there,
                    };
                    if *seen != Seen::Unknown {
                        *seen = Seen::At {
                            place: plan::Place { parent: twin, name },
                            changed,
                        };
                        again = true;
                    }
                }
            }
        }
        again
    }

    /// Two services in one folder, each a step behind the other on some computer, can chase one another forever: what one
    /// deletes comes back from the other, which hears of the delete just as it's back in the first. What left a place `CHASE`
    /// times within the hour and is there again, the same as before, isn't followed once more: it stays, on both sides. What
    /// goes back and forth between two places ends in the one that all computers pick alike.
    fn calm(&mut self, p: &mut Pass) {
        self.went
            .retain(|_, (_, t)| t.elapsed() < Duration::from_secs(3600));
        if self.went.values().all(|(n, _)| *n < CHASE) {
            return;
        }
        for id in 1..p.f.nodes.len() {
            let n = &p.f.nodes[id];
            if n.base.is_none() || n.here == Seen::Unknown || n.there == Seen::Unknown {
                continue;
            }
            let hash = p.facts[id].row.as_ref().and_then(|r| r.hash);
            let often = |path: &str| {
                let w = self.went.get(&(path.to_string(), hash));
                w.is_some_and(|(n, _)| *n >= CHASE)
            };
            let (here, there) = (p.f.path(Side::Here, id), p.f.path(Side::There, id));
            match (here, there) {
                (Some(path), None) | (None, Some(path)) if often(&path) => {
                    let n = &mut p.f.nodes[id];
                    let place = n.base.take().expect("checked");
                    for seen in [&mut n.here, &mut n.there] {
                        if *seen == Seen::Same {
                            *seen = Seen::At {
                                place: place.clone(),
                                changed: true,
                            };
                        }
                    }
                }
                (Some(a), Some(b)) if a == b && !n.dir && often(&a) => {
                    let (here, there) = (n.changed(Side::Here), n.changed(Side::There));
                    let Some((was, r)) = hash.zip(p.facts[id].row.as_ref()) else {
                        continue;
                    };
                    if here == there {
                        continue;
                    }
                    // (the newer one stays; of the same second, whichever: only all have to pick the same)
                    let is = match here {
                        true => p.stat(id).map(|s| s.seconds()),
                        false => p.facts[id].item.as_ref().map(|i| i.mtime),
                    };
                    let old = match here {
                        true => r.mtime,
                        false => r.stat.seconds(),
                    };
                    let back = match is.map(|is| is.cmp(&old)) {
                        Some(std::cmp::Ordering::Less) => true,
                        Some(std::cmp::Ordering::Equal) => {
                            let new = match here {
                                true => {
                                    let rel = p.disk_path(id);
                                    self.disk.hash(&rel, &|| self.stopped()).ok().map(|h| h.0)
                                }
                                false => p.facts[id].item.as_ref().and_then(|i| i.hash),
                            };
                            new.is_some_and(|new| new < was)
                        }
                        _ => false,
                    };
                    // (only what has been here before. Anything else may be nowhere else)
                    let new = match here {
                        true => {
                            let rel = p.disk_path(id);
                            self.disk.hash(&rel, &|| self.stopped()).ok().map(|h| h.0)
                        }
                        false => p.facts[id].item.as_ref().and_then(|i| i.hash),
                    };
                    let seen = new.is_some() && self.went.contains_key(&(a.clone(), new));
                    if back && seen {
                        p.careful.insert(id);
                        if here {
                            p.facts[id].hash = new;
                        }
                        let n = &mut p.f.nodes[id];
                        for (seen, changed) in [(&mut n.here, there), (&mut n.there, here)] {
                            let place = match &seen {
                                Seen::At { place, .. } => place.clone(),
                                _ => n.base.clone().expect("checked"),
                            };
                            *seen = Seen::At { place, changed };
                        }
                    }
                }
                (Some(a), Some(b)) if a != b => {
                    let (here, there) = (n.moved(Side::Here), n.moved(Side::There));
                    let (to, from) = if here { (a, b) } else { (b, a) };
                    if here == there || !often(&from) || to < from {
                        continue;
                    }
                    // (as if the other side had moved it back)
                    let n = &mut p.f.nodes[id];
                    let was = n.base.take().expect("checked");
                    let (moved, still) = match here {
                        true => (&mut n.here, &mut n.there),
                        false => (&mut n.there, &mut n.here),
                    };
                    if let Seen::At { place, .. } = &moved {
                        n.base = Some(place.clone());
                    }
                    let changed = matches!(still, Seen::At { changed: true, .. });
                    *still = Seen::At {
                        place: was,
                        changed,
                    };
                }
                _ => {}
            }
        }
    }

    fn would(&self, p: &Pass, plan: &plan::Plan, s: &Step) {
        let id = match s {
            Step::MakeDir(_, i) | Step::Move(_, i, _) | Step::Aside(_, i) | Step::Delete(_, i) => {
                *i
            }
            Step::Upload(i) | Step::Download(i) | Step::Compare(i) | Step::KeepBoth(i) => *i,
            Step::Same(i) | Step::Forget(i) | Step::Blocked(i, _) => *i,
        };
        let side = match s {
            Step::Move(side, ..) | Step::Delete(side, _) => *side,
            _ => Side::Here,
        };
        let path =
            p.f.path(side, id)
                .or_else(|| p.f.path(side.other(), id))
                .unwrap_or_default();
        if let Step::Delete(side, top) = s {
            // (each one that goes, as the app counts them)
            for id in 1..p.f.nodes.len() {
                let mut at = id;
                while at != *top && at != ROOT {
                    at = p.f.nodes[at].at(*side).map_or(ROOT, |x| x.parent);
                }
                if at == *top && plan.place[id].is_none() {
                    (self.say)(Event::Would(
                        s.clone(),
                        p.f.path(*side, id).unwrap_or_default(),
                    ));
                }
            }
            return;
        }
        (self.say)(Event::Would(s.clone(), path));
    }

    /// The last common state as a forest in which nothing has changed.
    fn load(&mut self, about: About, dry: bool) -> Got<Pass> {
        let odd = self.store.odd().map_err(broken)?;
        let mut p = Pass {
            f: Forest::new(),
            facts: vec![Facts::default()],
            key: HashMap::from([(TOP, ROOT)]),
            listed: HashMap::new(),
            lists: HashMap::new(),
            doubt: self.store.doubt().map_err(broken)?,
            unsure: [false; 2],
            again: false,
            dark: false,
            about,
            dry,
            left: HashMap::new(),
            lost: HashSet::new(),
            away: HashSet::new(),
            murky: HashSet::new(),
            twins: HashMap::new(),
            bare: HashSet::new(),
            devs: Default::default(),
            far: false,
            busy: HashSet::new(),
            all: false,
            marks: HashSet::new(),
            careful: HashSet::new(),
            stuck: Vec::new(),
            parts: Vec::new(),
            hidden: Vec::new(),
            stayed: Vec::new(),
            wet: HashSet::new(),
            keep: HashSet::new(),
            times: Vec::new(),
            looked: HashMap::new(),
            twice: HashSet::new(),
            anew: None,
            all_here: false,
            held: false,
            drives: Vec::new(),
            odd: odd.iter().map(|(o, n)| (o.clone(), n.0.clone())).collect(),
            whose: odd.into_iter().map(|(o, n)| (o, n.1)).collect(),
        };
        // (and the storage that it's in, if it's one that's only connected)
        let mut paths: HashMap<Id, (String, In, Option<String>)> =
            HashMap::from([(ROOT, (String::new(), self.scope.top(), None))]);
        let rows = match self.fresh {
            true => Vec::new(),
            false => self.store.all().map_err(broken)?,
        };
        if self.doubting {
            p.doubt = rows.iter().map(|r| r.key).collect();
        }
        // (what's left out by now stays on both sides, and may change there. When it's ticked again, this tells on which)
        let (mut names, mut forgotten) = (HashMap::from([(TOP, String::new())]), Vec::new());
        // (and where that is here)
        let mut places = HashMap::from([(TOP, PathBuf::new())]);
        let (mut folders, mut files) = (Vec::new(), HashMap::new());
        for r in rows {
            let name = names.get(&r.parent).map(|up: &String| join(up, &r.name));
            if let (true, Some(n)) = (r.dir, &name) {
                names.insert(r.key, n.clone());
            }
            let named = !r.name.starts_with('/');
            let own = || r.disk.clone().unwrap_or_else(|| r.name.clone().into());
            let place = places.get(&r.parent).filter(|_| named);
            let place = place.map(|up: &PathBuf| up.join(own()));
            if let (true, Some(at)) = (r.dir, &place) {
                places.insert(r.key, at.clone());
            }
            let up = p
                .key
                .get(&r.parent)
                .and_then(|x| Some((*x, paths.get(x)?.clone())));
            let inside = up.as_ref().map(|(_, (dir, how, storage))| {
                let path = join(dir, &r.name);
                let storage = match r.top {
                    true => (r.mount == "external").then(|| path.clone()),
                    false => storage.clone(),
                };
                let of = storage.as_deref();
                let own = match r.dir {
                    _ if r.name.starts_with('/') => In::Yes,
                    true => self.scope.folder_in(&path, of),
                    false if self.scope.file_in(&path, r.size, *how, of) => In::Yes,
                    false => In::No,
                };
                (path, own, storage)
            });
            let up_id = up.as_ref().map(|u| u.0);
            if let (true, "external", Some(i)) = (r.top, &r.mount[..], &inside) {
                self.far.insert(i.0.clone());
            }
            let inside = inside.filter(|i| i.1 != In::No);
            let (Some((parent, _)), Some((path, how, storage))) = (up, inside) else {
                // (left out by now: it stays on both sides, and isn't looked after any more. The folder it's in has to be
                // looked into, as that can't just be deleted online then)
                if !dry {
                    forgotten.push(r.key);
                    match (r.dir, place) {
                        (true, at) => folders.extend(at),
                        (false, at) => files.extend(at.map(|at| (r.id, (at, r.hash)))),
                    }
                    if let (false, Some(name)) = (r.dir, name) {
                        self.old.insert(name, (r.hash, r.etag));
                    }
                }
                match up_id {
                    Some(ROOT) if !dry => self.store.set_about("top", "").map_err(broken)?,
                    Some(up) if up != ROOT => {
                        p.f.nodes[up].extra = true;
                        if let Some(r) = p.facts[up].row.as_mut() {
                            r.etag.clear();
                        }
                    }
                    _ => {}
                }
                continue;
            };
            p.marks.insert(self.disk.mark(&r.stat));
            let id = p.f.nodes.len();
            p.key.insert(r.key, id);
            if r.dir {
                paths.insert(id, (path, how, storage));
            }
            let drive = r.drive;
            p.f.nodes.push(Node {
                dir: r.dir,
                base: Some(plan::Place {
                    parent,
                    name: r.name.clone(),
                }),
                here: Seen::Same,
                there: Seen::Same,
                alike: None,
                can: r.can,
                extra: r.extra,
                mount: r.top,
                other: false,
                drive,
                swapped: false,
                blind: false,
                meant: [None, None],
                right: None,
            });
            p.facts.push(Facts {
                row: Some(r),
                ..Facts::default()
            });
        }
        for folder in folders {
            self.last_look(&folder, &files);
        }
        if !forgotten.is_empty() {
            self.store.set_was(&self.old).map_err(broken)?;
            let all = || forgotten.iter().try_for_each(|k| self.store.forget(*k));
            self.store.together(all).map_err(broken)?;
        }
        Ok(p)
    }

    fn keep(&mut self, p: &mut Pass, r: &Row) -> Got<i64> {
        let (key, other) = self.store.put(r).map_err(broken)?;
        if let Some(o) = other {
            // (it has to be found again, on both sides)
            self.dirty = None;
            p.again = true;
            for (k, name) in [(o, Some(format!("/{o}"))), (r.parent, None)] {
                if let Some(x) = p.key.get(&k).and_then(|i| p.facts[*i].row.as_mut()) {
                    match name {
                        Some(n) => x.name = n,
                        None => x.etag = String::new(),
                    }
                }
            }
        }
        Ok(key)
    }

    fn blocked(&mut self, path: &str, why: Block) {
        if self
            .said
            .entry(path.to_string())
            .or_default()
            .insert(why.clone())
        {
            (self.say)(Event::Blocked(path.to_string(), why));
        }
    }

    fn note(&self, kind: Kind, side: Side, r: &Row, path: &str, from: Option<String>) {
        if let Some(h) = self.history.as_ref().filter(|_| !self.joining) {
            // (going back in time is worth less without a line, but syncing goes on)
            let _ = h.add(&Change {
                when: now(),
                kind,
                side,
                dir: r.dir,
                id: r.id,
                path: path.into(),
                from,
                size: r.stat.size,
                mtime: r.mtime,
                etag: r.etag.clone(),
                hash: r.hash,
            });
        }
    }
}

impl Pass {
    fn add(&mut self, dir: bool) -> Id {
        self.f.nodes.push(Node {
            dir,
            here: Seen::Gone,
            there: Seen::Gone,
            ..Forest::new().nodes[0].clone()
        });
        self.facts.push(Facts::default());
        self.f.nodes.len() - 1
    }

    /// Something that's only on one side by now is new there: that it was on both is forgotten.
    fn is_new(&mut self, id: Id) {
        let here = self.f.nodes[id].here.clone();
        let stat = self.stat(id);
        let item = carry::wanted(self, id);
        let f = &mut self.facts[id];
        let r = f.row.take().expect("it has a key");
        if here != Seen::Gone {
            f.stat = stat;
            f.disk = f.disk.take().or(r.disk);
        } else {
            let dir = r.dir;
            f.item = item.map(|i| Item { dir, ..i });
        }
        let n = &mut self.f.nodes[id];
        let base = n.base.take();
        for seen in [&mut n.here, &mut n.there] {
            *seen = match std::mem::take(seen) {
                Seen::At { place, .. } => Seen::At {
                    place,
                    changed: !r.dir,
                },
                Seen::Same => Seen::At {
                    place: base.clone().expect("what's remembered has a place"),
                    changed: !r.dir,
                },
                gone => gone,
            };
        }
        self.key.remove(&r.key);
    }

    /// The last common children of each folder.
    fn kids(&self) -> HashMap<Id, HashMap<String, Id>> {
        let mut kids: HashMap<Id, HashMap<String, Id>> = HashMap::new();
        for (id, n) in self.f.nodes.iter().enumerate() {
            if let Some(b) = &n.base {
                kids.entry(b.parent).or_default().insert(b.name.clone(), id);
            }
        }
        kids
    }

    /// The number that a folder is remembered by; None: it isn't yet. (That's not the same as the synced folder itself.)
    fn row_key(&self, id: Id) -> Option<i64> {
        match id {
            ROOT => Some(TOP),
            id => self.facts[id].row.as_ref().map(|r| r.key),
        }
    }

    /// All below it, as it last was; itself too.
    fn below(kids: &HashMap<Id, HashMap<String, Id>>, id: Id) -> Vec<Id> {
        let (mut out, mut at) = (vec![id], 0);
        while at < out.len() {
            out.extend(kids.get(&out[at]).into_iter().flat_map(HashMap::values));
            at += 1;
        }
        out
    }

    /// Where it is on this computer now, by its real names. (Before anything is carried out.)
    fn disk_path(&self, id: Id) -> PathBuf {
        let (mut names, mut at) = (Vec::new(), id);
        while at != ROOT {
            let Some(p) = self.f.nodes[at].at(Side::Here) else {
                break;
            };
            names.push(self.disk_name(at, &p.name));
            at = p.parent;
            // (as long as not all was looked at, two folders may seem to be inside each other: see `untie`)
            if names.len() > self.f.nodes.len() {
                return Path::new(crate::scope::PART).join("nowhere");
            }
        }
        names.iter().rev().collect()
    }

    fn disk_name(&self, id: Id, name: &str) -> OsString {
        // (its place was taken by another one: see `Store::put`. That's no name, and must not lead out of the folder)
        if let Some(n) = name.strip_prefix('/') {
            return format!("{}{n}", crate::scope::PART).into();
        }
        let f = &self.facts[id];
        let own = f.disk.clone();
        own.or_else(|| f.row.as_ref().filter(|r| r.name == name)?.disk.clone())
            .unwrap_or_else(|| name.into())
    }

    fn stat(&self, id: Id) -> Option<Stat> {
        self.facts[id]
            .stat
            .or(self.facts[id].row.as_ref().map(|r| r.stat))
    }
}
