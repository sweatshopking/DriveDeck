//! How far a sync has got: files done, files to go, and the time left, over every account.
//!
//! The client announces its work in batches, one after another ("Number of items to download from
//! Microsoft OneDrive: 1996", then the changed files going up, then the new ones, then a last look at
//! what's online), and logs each file as it finishes. So the total is what it has announced so far, and a
//! batch is over when the next one starts. Files that changed while it was watching go up without a
//! "Starting a sync" around them, and a single changed file isn't announced at all.
//!
//! Everything here comes from the log; the client is never told anything.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashSet, VecDeque};
use std::hash::{Hash, Hasher};

use crate::core::{self, BlockReason, LogEvent};

/// Why a file didn't sync, as far as the log says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Why {
    /// No room left in OneDrive
    OnlineFull,
    /// No room left on this computer
    DiskFull,
    TooBig,
    Unreadable,
    /// Another file there has the same name in other capitals
    SameName,
    Locked,
    ReadOnly,
    NotNow,
    Other,
}

/// What one log line says about the run.
#[derive(Clone, Debug, PartialEq)]
pub enum Note {
    ClientStart,
    Start,
    /// A Nextcloud's run goes on, or a new one starts: a long one stops now and then to look at both sides again
    OnWithIt,
    /// This many files are about to go up or come down
    Batch(u64),
    Done {
        up: bool,
        path: String,
    },
    Failed {
        path: String,
        why: Why,
    },
    /// The file just named as failed had no room on this computer
    NoRoomHere,
    /// Left alone without anything being wrong: gone before its turn, or view-only
    Skipped(String),
    /// Nothing is left to do for one that didn't sync: it's gone, or it's the same on both sides
    Settled(String),
    /// A large file on its way
    Moving(Moving),
    /// The run finished, whether or not every file made it
    End,
    /// The client was stopped partway
    Cut,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Moving {
    pub up: bool,
    pub path: String,
    pub percent: u8,
    /// Seconds left for this file when the client said so, and when that was
    pub eta: Option<i64>,
    pub at: i64,
}

const ANNOUNCED: [&str; 3] = [
    "Number of items to download from Microsoft OneDrive:",
    "Changed local items to upload to Microsoft OneDrive:",
    "New items to upload to Microsoft OneDrive:",
];

const LEFT_OUT: [(&str, Why); 5] = [
    (
        "Skipping uploading this new file as it exceeds the available free space on Microsoft OneDrive: ",
        Why::OnlineFull,
    ),
    (
        "Skipping uploading this new file as it exceeds the maximum size allowed by Microsoft OneDrive: ",
        Why::TooBig,
    ),
    (
        "Skipping uploading this modified file as it exceeds the maximum size allowed by Microsoft OneDrive: ",
        Why::TooBig,
    ),
    (
        "Skipping uploading this file as it cannot be read (file permissions or file corruption): ",
        Why::Unreadable,
    ),
    (
        "Skipping uploading this new file due to 'case-insensitive match': ",
        Why::SameName,
    ),
];

fn plain(path: &str) -> String {
    let path = path.trim();
    path.strip_prefix("./").unwrap_or(path).to_string()
}

fn eta_secs(eta: &str) -> Option<i64> {
    let mut parts = eta.split(':').map(|p| p.parse::<i64>().ok());
    let (h, m, s) = (parts.next()??, parts.next()??, parts.next()??);
    Some(h * 3600 + m * 60 + s)
}

/// Reads one line of the client's log; `at` is when it was logged.
pub fn parse(at: i64, msg: &str) -> Option<Note> {
    // (a Nextcloud's sync program says the same with its own service's name)
    if msg.trim() == drivedeck_sync::lines::START {
        return Some(Note::OnWithIt);
    }
    let msg = &*drivedeck_sync::lines::as_onedrive(msg.trim());
    for prefix in ANNOUNCED
        .into_iter()
        .chain([drivedeck_sync::lines::TRANSFERS])
    {
        if let Some(n) = msg.strip_prefix(prefix) {
            return n.trim().parse().ok().map(Note::Batch);
        }
    }
    if msg.starts_with("Sync with Microsoft OneDrive was interrupted") {
        return Some(Note::Cut);
    }
    if msg.starts_with("Insufficient local disk space to download file") {
        return Some(Note::NoRoomHere);
    }
    if let Some(path) = msg
        .strip_prefix("File disappeared locally before upload: ")
        .or_else(|| msg.strip_prefix("File disappeared locally before modified upload: "))
    {
        return Some(Note::Skipped(plain(path)));
    }
    for (prefix, why) in LEFT_OUT {
        if let Some(path) = msg.strip_prefix(prefix) {
            return Some(Note::Failed {
                path: plain(path),
                why,
            });
        }
    }
    if let Some(rest) = msg.strip_prefix("Skipping uploading modified file: ")
        && let Some(path) =
            rest.strip_suffix(" due to insufficient free space available on Microsoft OneDrive")
    {
        return Some(Note::Failed {
            path: plain(path),
            why: Why::OnlineFull,
        });
    }
    for prefix in [
        "Uploading new file: ",
        "Uploading modified file: ",
        "Downloading file: ",
    ] {
        // (the path can hold " ... " itself; how it went is after the last one)
        if let Some((path, how)) = msg
            .strip_prefix(prefix)
            .and_then(|r| r.rsplit_once(" ... "))
            && how.starts_with("failed")
        {
            return Some(Note::Failed {
                path: plain(path),
                why: Why::Other,
            });
        }
    }
    Some(match core::parse_log(msg)? {
        LogEvent::ClientStart => Note::ClientStart,
        LogEvent::Syncing => Note::Start,
        LogEvent::Complete | LogEvent::Partial => Note::End,
        LogEvent::Settled(path) => Note::Settled(path),
        LogEvent::File { kind: "↑", path } => Note::Done { up: true, path },
        LogEvent::File { kind: "↓", path } => Note::Done { up: false, path },
        LogEvent::Progress {
            up,
            path,
            percent,
            eta,
            done: false,
        } => Note::Moving(Moving {
            up,
            path,
            percent,
            eta: eta.as_deref().and_then(eta_secs),
            at,
        }),
        LogEvent::Blocked { path, reason } => match reason {
            // (not wrong: the sharer's choice, the person's own, or it goes on by itself)
            BlockReason::NoDownload
            | BlockReason::LeftOut
            | BlockReason::Link
            | BlockReason::Away
            | BlockReason::Open
            | BlockReason::Writing => Note::Skipped(path),
            other => Note::Failed {
                path,
                why: match other {
                    BlockReason::Locked | BlockReason::InUse => Why::Locked,
                    BlockReason::ReadOnly => Why::ReadOnly,
                    BlockReason::NotNow => Why::NotNow,
                    BlockReason::ServerFull => Why::OnlineFull,
                    BlockReason::DiskFull => Why::DiskFull,
                    BlockReason::TooBig => Why::TooBig,
                    BlockReason::SameName => Why::SameName,
                    _ => Why::Other,
                },
            },
        },
        _ => return None,
    })
}

/// Whether a run that ended with files left out left out only those the log named one by one with a reason that isn't a
/// fault of the sync (open elsewhere, shared read-only or view-only): the account is fine then, and says so about each.
#[derive(Default)]
pub struct LeftOut {
    told: HashSet<String>,
    others: bool,
}

impl LeftOut {
    pub fn note(&mut self, n: &Note) {
        match n {
            Note::ClientStart | Note::Start | Note::OnWithIt => *self = Self::default(),
            Note::Skipped(path)
            | Note::Failed {
                path,
                why: Why::Locked | Why::ReadOnly | Why::NotNow,
            } => {
                self.told.insert(path.clone());
            }
            // (each of those is followed by a plain "failed!")
            Note::Failed { path, .. } => self.others |= !self.told.contains(path),
            _ => {}
        }
    }

    pub fn only_told(&self) -> bool {
        !self.told.is_empty() && !self.others
    }
}

/// The newest failed files kept by name, to show; the rest are only counted.
const MAX_NAMED: usize = 20;
/// Runs kept to add up with other accounts'.
const MAX_PAST: usize = 50;
/// Changes the client noticed while watching belong together when they come this close (seconds).
const WATCH_GAP: i64 = 60;

#[derive(Clone, Debug, Default, PartialEq)]
struct Run {
    /// Not inside a "Starting a sync": changes noticed while watching
    watching: bool,
    started: i64,
    /// When it last said anything
    last: i64,
    up: u64,
    down: u64,
    failed: u64,
    /// Announced, and nothing said about them yet
    waiting: u64,
    moving: Vec<Moving>,
    /// The newest failed files, oldest first
    named: VecDeque<(String, Why)>,
    /// Every failed file, and those of this batch already counted though the log may name them again
    /// (hashes: a full OneDrive can turn away a hundred thousand files)
    bad: HashSet<u64>,
    settled: HashSet<u64>,
    /// How many files were finished with in each second of the last two minutes of this batch
    ticks: VecDeque<(i64, u64)>,
    batch_at: i64,
    cut: bool,
    /// It goes on after a silence with announced files never mentioned: they may be online already, or still to come
    unsure: bool,
}

impl Run {
    fn new(at: i64, watching: bool) -> Self {
        Run {
            watching,
            started: at,
            last: at,
            batch_at: at,
            ..Default::default()
        }
    }

    /// Files still to come: the announced ones, or the ones on their way when that is more.
    fn left(&self) -> u64 {
        self.waiting.max(self.moving.len() as u64)
    }

    /// A file noticed while watching that turns out to be online already is never mentioned again: once the log has
    /// gone quiet, nothing is waited for. (Within a run, its end says so.)
    fn went_quiet(&self, now: i64) -> bool {
        self.watching && self.moving.is_empty() && now - self.last > WATCH_GAP
    }

    fn finished(&self) -> u64 {
        self.up + self.down + self.failed
    }

    fn batch(&mut self, at: i64, files: u64) {
        // the one before is over, whatever it left unsaid
        self.waiting = files;
        self.moving.clear();
        self.settled.clear();
        self.ticks.clear();
        self.batch_at = at;
    }

    /// One file of the batch is finished with, one way or another.
    fn tick(&mut self, at: i64, path: &str) {
        self.moving.retain(|m| m.path != path);
        self.waiting = self.waiting.saturating_sub(1);
        match self.ticks.back_mut() {
            Some((when, n)) if *when >= at => *n += 1,
            _ => self.ticks.push_back((at, 1)),
        }
        while self.ticks.front().is_some_and(|(t, _)| *t <= at - WINDOW) {
            self.ticks.pop_front();
        }
    }

    fn done(&mut self, at: i64, up: bool, path: &str) {
        let id = id(path);
        // it failed before and went through now
        if self.bad.remove(&id) {
            self.failed -= 1;
            self.named.retain(|(p, _)| p != path);
        }
        if !self.settled.remove(&id) {
            self.tick(at, path);
        }
        if up {
            self.up += 1;
        } else {
            self.down += 1;
        }
    }

    /// (A file can be said to have failed twice, and fail again in a later batch: still one file.)
    fn fail(&mut self, at: i64, path: String, why: Why) {
        let id = id(&path);
        if self.settled.insert(id) {
            self.tick(at, &path);
        } else if !self.bad.contains(&id) {
            // it was just said to be left alone (view-only): "failed!" follows, and nothing is wrong
            return;
        }
        if self.bad.insert(id) {
            self.failed += 1;
            self.named.push_back((path, why));
            if self.named.len() > MAX_NAMED {
                self.named.pop_front();
            }
        } else if let Some((_, known)) = self.named.iter_mut().find(|(p, _)| *p == path)
            && *known == Why::Other
        {
            *known = why;
        }
    }
}

fn id(path: &str) -> u64 {
    let mut h = DefaultHasher::new();
    path.hash(&mut h);
    h.finish()
}

/// The rate is taken over the last two minutes of the batch under way.
const WINDOW: i64 = 120;
/// Less than this to go on, and no time left is given.
const MIN_SECS: i64 = 30;
const MIN_FILES: u64 = 8;

impl Run {
    /// Seconds left, or None when the log doesn't allow a fair estimate. Only file counts are known, never
    /// their sizes, so an uneven pace gives none: a wrong time left is worse than none.
    fn secs_left(&self, now: i64) -> Option<i64> {
        // the large files on their way, by the client's own reckoning
        let mut large = Some(0);
        for m in &self.moving {
            let left = m.eta.map(|e| e - (now - m.at)).filter(|l| *l > 0);
            large = large.zip(left).map(|(a, b)| a.max(b));
        }
        let small = self.waiting.saturating_sub(self.moving.len() as u64);
        if small == 0 {
            return large.filter(|_| !self.moving.is_empty());
        }
        let large = large?;
        let span = (now - self.batch_at).min(WINDOW);
        let from = now - span;
        let mut quarter = [0u64; 4];
        for &(at, n) in self.ticks.iter().filter(|(at, _)| *at > from) {
            quarter[((at - from - 1) * 4 / span.max(1)).min(3) as usize] += n;
        }
        let n: u64 = quarter.iter().sum();
        if span < MIN_SECS || n < MIN_FILES {
            return None;
        }
        // the pace has to hold: files finishing all along (not in a few lumps, as large ones do), and neither
        // half with more than twice the other's
        let (early, late) = (quarter[0] + quarter[1], quarter[2] + quarter[3]);
        if quarter.contains(&0) || early > 2 * late || late > 2 * early {
            return None;
        }
        // and something has to have finished lately
        let quiet = now - self.ticks.back()?.0;
        if quiet > (span * 5 / n as i64).max(10) {
            return None;
        }
        // rounded up
        Some(((small as i64 * span + n as i64 - 1) / n as i64).max(large))
    }
}

/// A run that is over and moved something.
#[derive(Clone, Debug, PartialEq)]
struct Past {
    started: i64,
    ended: i64,
    up: u64,
    down: u64,
    failed: u64,
    named: Vec<(String, Why)>,
}

/// One account's runs, from its log lines in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tally {
    /// The log was read from a place where nothing was half-done, so the counts are whole
    whole: bool,
    run: Option<Run>,
    past: VecDeque<Past>,
}

impl Tally {
    fn close(&mut self) {
        let Some(run) = self.run.take() else { return };
        if run.finished() == 0 {
            return;
        }
        self.past.push_back(Past {
            started: run.started,
            ended: run.last,
            up: run.up,
            down: run.down,
            failed: run.failed,
            named: run.named.into(),
        });
        if self.past.len() > MAX_PAST {
            self.past.pop_front();
        }
    }

    /// The run a file belongs to; outside one, the changes noticed while watching.
    fn current(&mut self, at: i64) -> Option<&mut Run> {
        if self.run.as_ref().is_some_and(|r| r.cut) {
            self.close();
        }
        let mut unsure = false;
        if let Some(r) = self.run.as_ref().filter(|r| r.went_quiet(at)) {
            unsure = r.waiting > 0 || r.unsure;
            self.close();
        }
        if self.run.is_none() {
            if !self.whole {
                return None;
            }
            self.run = Some(Run {
                unsure,
                ..Run::new(at, true)
            });
        }
        let run = self.run.as_mut()?;
        run.last = run.last.max(at);
        Some(run)
    }

    /// A file an earlier run couldn't sync has its turn again: what comes of it now is what counts.
    fn forget(&mut self, path: &str) {
        for p in self.past.iter_mut().filter(|p| !p.named.is_empty()) {
            let before = p.named.len();
            p.named.retain(|(n, _)| n != path);
            p.failed -= (before - p.named.len()) as u64;
        }
        self.past.retain(|p| p.up + p.down + p.failed > 0);
    }

    pub fn note(&mut self, at: i64, note: Note) {
        let note = match (note, &self.run) {
            (Note::OnWithIt, Some(r)) if !r.watching && !r.cut => return,
            (Note::OnWithIt, _) => Note::Start,
            (note, _) => note,
        };
        if let Note::Done { path, .. } | Note::Failed { path, .. } = &note {
            self.forget(path);
        }
        match note {
            Note::ClientStart => {
                self.close();
                self.whole = true;
            }
            Note::Settled(path) => {
                self.forget(&path);
                if let Some(r) = &mut self.run
                    && r.bad.remove(&id(&path))
                {
                    r.failed -= 1;
                    r.named.retain(|(p, _)| *p != path);
                }
            }
            Note::OnWithIt | Note::Start => {
                self.close();
                self.whole = true;
                self.run = Some(Run::new(at, false));
            }
            Note::End => {
                if let Some(r) = &mut self.run {
                    r.last = r.last.max(at);
                }
                // a whole run looked at everything: what failed before and still does is in its own count
                for p in &mut self.past {
                    p.failed = 0;
                    p.named.clear();
                }
                self.past.retain(|p| p.up + p.down > 0);
                self.close();
                self.whole = true;
            }
            // what was left stays known until it goes on
            Note::Cut => {
                if let Some(r) = &mut self.run {
                    if r.went_quiet(at) {
                        r.waiting = 0;
                    }
                    r.cut = true;
                }
            }
            Note::Batch(n) => {
                // what it says now is whole, whatever came before
                if self
                    .run
                    .as_ref()
                    .is_some_and(|r| r.went_quiet(at) || r.unsure)
                {
                    self.close();
                }
                if let Some(r) = self.current(at) {
                    r.batch(at, n);
                }
            }
            Note::Done { up, path } => {
                if let Some(r) = self.current(at) {
                    r.done(at, up, &path);
                }
            }
            Note::Failed { path, why } => {
                if let Some(r) = self.current(at) {
                    r.fail(at, path, why);
                }
            }
            Note::NoRoomHere => {
                if let Some(r) = self.current(at)
                    && let Some((_, why)) = r.named.back_mut()
                    && *why == Why::Other
                {
                    *why = Why::DiskFull;
                }
            }
            Note::Skipped(path) => {
                if let Some(r) = self.current(at)
                    && r.settled.insert(id(&path))
                {
                    r.tick(at, &path);
                }
            }
            Note::Moving(m) => {
                if let Some(r) = self.current(at) {
                    r.moving.retain(|o| o.path != m.path);
                    r.moving.push(m);
                }
            }
        }
    }

    /// Files are still to come, and the run wasn't cut short.
    pub fn busy(&self, now: i64) -> bool {
        self.under_way(now).is_some()
    }

    fn under_way(&self, now: i64) -> Option<&Run> {
        self.unfinished(now).filter(|r| !r.cut)
    }

    /// What it has left stops counting with time alone.
    pub fn expires(&self, now: i64) -> bool {
        // (a large file on its way has no such end)
        self.run.as_ref().is_some_and(|r| {
            r.watching
                && !r.cut
                && r.moving.is_empty()
                && (r.unsure || r.left() > 0)
                && !r.went_quiet(now)
        })
    }

    /// Files are going up, and nothing says how many more there are.
    fn unsure(&self, now: i64) -> bool {
        self.run
            .as_ref()
            .is_some_and(|r| r.unsure && !r.cut && !r.went_quiet(now))
    }

    /// Its client said it was stopped, and hasn't started again.
    fn cut(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.cut)
    }

    /// The run with files still to come, stopped or not.
    fn unfinished(&self, now: i64) -> Option<&Run> {
        self.run
            .as_ref()
            .filter(|r| r.left() > 0 && !r.unsure && (r.cut || !r.went_quiet(now)))
    }
}

/// An account as the whole sync sees it.
pub struct Part<'a> {
    pub tally: &'a Tally,
    /// Its client is running and can reach Microsoft
    pub live: bool,
}

/// How far one account's run has got.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Progress {
    pub done: u64,
    /// Announced so far, those that failed included
    pub total: u64,
    pub left: u64,
}

/// The whole sync: every account's part that ran at the same time.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Whole {
    /// Files are moving now
    pub busy: bool,
    /// The counts are of a run still going on (it may be looking for more to do), not of the last one
    pub going: bool,
    /// Files are moving, but how many are to come can't be told: nothing is said about it
    pub unsure: bool,
    pub up: u64,
    pub down: u64,
    pub failed: u64,
    /// The same for each part
    pub failed_by: Vec<u64>,
    /// Each part's own run while its files are moving, and how many is known
    pub runs: Vec<Option<Progress>>,
    /// Files still to come; with `busy` unset, what a stopped sync left
    pub left: u64,
    /// Seconds left, when that can be told fairly
    pub secs: Option<i64>,
    /// The large file it's on (with `busy` unset, the one it was stopped on), and the part it belongs to
    pub now: Option<(usize, Moving)>,
    /// The newest failed files, and the part each belongs to
    pub missed: Vec<(usize, String, Why)>,
    /// When it last did something; 0 when nothing is known
    pub at: i64,
}

impl Whole {
    pub fn done(&self) -> u64 {
        self.up + self.down
    }
    pub fn total(&self) -> u64 {
        self.done() + self.failed + self.left
    }

    pub fn of(parts: &[Part], now: i64) -> Whole {
        let mut w = Whole::default();
        // what is running now, or else (with every account stopped) what was stopped partway, or else the latest run
        // that moved something
        let busy: Vec<(usize, &Run)> = parts
            .iter()
            .enumerate()
            .filter(|(_, p)| p.live)
            .filter_map(|(i, p)| Some((i, p.tally.under_way(now)?)))
            .collect();
        w.busy = !busy.is_empty();
        w.runs = vec![None; parts.len()];
        for (i, r) in &busy {
            w.runs[*i] = Some(Progress {
                done: r.up + r.down,
                total: r.finished() + r.left(),
                left: r.left(),
            });
        }
        let open: Vec<(usize, &Run)> = if w.busy || parts.iter().any(|p| p.live && !p.tally.cut()) {
            busy
        } else {
            parts
                .iter()
                .enumerate()
                .filter_map(|(i, p)| Some((i, p.tally.unfinished(now)?)))
                .collect()
        };
        // finished runs, and open ones with nothing more to come
        let mut over: Vec<(usize, Past)> = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            over.extend(p.tally.past.iter().map(|r| (i, r.clone())));
            if let Some(r) = &p.tally.run
                && r.finished() > 0
                && !open.iter().any(|(o, _)| *o == i)
            {
                let mut t = p.tally.clone();
                t.close();
                over.extend(t.past.pop_back().map(|r| (i, r)));
            }
        }
        let mut taken: Vec<(usize, Past)> = Vec::new();
        let start = open.iter().map(|(_, r)| r.started).min().or_else(|| {
            let (at, _) = over.iter().enumerate().max_by_key(|(_, (_, r))| r.ended)?;
            taken.push(over.swap_remove(at));
            Some(taken[0].1.started)
        });
        let unsure = parts.iter().any(|p| p.live && p.tally.unsure(now));
        let Some(mut start) = start else {
            (w.unsure, w.going) = (unsure, unsure);
            return w;
        };
        w.going = w.busy
            || open.is_empty()
                && parts[taken[0].0].live
                && parts[taken[0].0]
                    .tally
                    .run
                    .as_ref()
                    .is_some_and(|r| !r.watching && !r.cut && r.finished() > 0);
        // runs of different accounts that overlapped are one sync, back to where the earliest of them began
        loop {
            let (joins, rest): (Vec<_>, Vec<_>) =
                over.into_iter().partition(|(_, r)| r.ended > start);
            over = rest;
            if joins.is_empty() {
                break;
            }
            start = joins.iter().map(|(_, r)| r.started).fold(start, i64::min);
            taken.extend(joins);
        }

        w.failed_by = vec![0; parts.len()];
        let mut secs = Some(0);
        for (i, r) in &open {
            w.failed_by[*i] += r.failed;
            w.up += r.up;
            w.down += r.down;
            w.failed += r.failed;
            w.left += r.left();
            w.at = w.at.max(r.last);
            secs = secs
                .zip(r.secs_left(now))
                .map(|(a, b): (i64, i64)| a.max(b));
            w.missed
                .extend(r.named.iter().rev().map(|(p, y)| (*i, p.clone(), *y)));
            // the one heard from last
            for m in &r.moving {
                if w.now.as_ref().is_none_or(|(_, n)| m.at >= n.at) {
                    w.now = Some((*i, m.clone()));
                }
            }
        }
        taken.sort_by_key(|(_, r)| std::cmp::Reverse(r.ended));
        for (i, r) in taken {
            w.failed_by[i] += r.failed;
            w.up += r.up;
            w.down += r.down;
            w.failed += r.failed;
            w.at = w.at.max(r.ended);
            w.missed
                .extend(r.named.into_iter().rev().map(|(p, y)| (i, p, y)));
        }
        w.missed.truncate(MAX_NAMED);
        w.secs = secs.filter(|_| w.busy);
        if unsure {
            (w.unsure, w.going, w.busy) = (true, true, false);
            (w.left, w.secs, w.now) = (0, None, None);
        }
        w
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(lines: &[(i64, &str)]) -> Tally {
        let mut t = Tally::default();
        for (at, l) in lines {
            if let Some(n) = parse(*at, l) {
                t.note(*at, n);
            }
        }
        t
    }
    fn one(t: &Tally, now: i64) -> Whole {
        Whole::of(
            &[Part {
                tally: t,
                live: true,
            }],
            now,
        )
    }
    /// (done, total, failed, busy)
    fn counts(w: &Whole) -> (u64, u64, u64, bool) {
        (w.done(), w.total(), w.failed, w.busy)
    }
    const START: &str = "Starting a sync with Microsoft OneDrive";
    const END: &str = "Sync with Microsoft OneDrive is complete";
    const PARTIAL: &str =
        "Sync with Microsoft OneDrive has completed, however there are items that failed to sync.";

    #[test]
    fn a_run_adds_up_its_batches() {
        let mut l = vec![
            (0, START),
            (1, "Number of items to download from Microsoft OneDrive: 3"),
            (2, "Downloading file: ./a ... b.txt ... done"),
            (3, "Downloading file: c.txt ... done"),
        ];
        let w = one(&read(&l), 3);
        assert_eq!(counts(&w), (2, 3, 0, true));
        assert_eq!((w.up, w.down, w.left, w.going), (0, 2, 1, true));
        l.push((4, "Downloading file: d.txt ... done"));
        // between two batches: nothing moves, and the counts are still this run's
        let w = one(&read(&l), 4);
        assert_eq!((counts(&w), w.going), ((3, 3, 0, false), true));
        l.push((5, "Changed local items to upload to Microsoft OneDrive: 1"));
        l.push((6, "Uploading modified file: e.txt ... done"));
        l.push((7, "New items to upload to Microsoft OneDrive: 2"));
        l.push((8, "Uploading new file: f.txt ... done"));
        let w = one(&read(&l), 8);
        assert_eq!(counts(&w), (5, 6, 0, true));
        assert_eq!((w.up, w.down), (2, 3));
        l.push((9, "Uploading new file: g.txt ... done"));
        l.push((10, END));
        let w = one(&read(&l), 10);
        assert_eq!((counts(&w), w.going, w.at), ((6, 6, 0, false), false, 10));
    }

    #[test]
    fn a_nextcloud_counts_as_well() {
        use drivedeck_sync::engine::{Block, Event};
        let new = |p: &str| Event::Uploaded {
            path: p.into(),
            new: true,
        };
        let all = [
            Event::Starting,
            Event::Transfers(4),
            new("a"),
            Event::Downloaded("b".into()),
            Event::Blocked("c".into(), Block::TooBig),
            Event::Blocked("d".into(), Block::Open),
        ];
        let mut lines: Vec<String> = all.iter().flat_map(drivedeck_sync::lines::line).collect();
        let at = |lines: &[String], n: usize| {
            let lines: Vec<(i64, &str)> = lines[..n].iter().map(|l| (10, l.as_str())).collect();
            one(&read(&lines), 11)
        };
        let w = at(&lines, 3);
        assert_eq!((w.busy, w.up, w.left), (true, 1, 3));
        // (one that waits for a program to close it hasn't failed)
        let w = at(&lines, 6);
        assert_eq!((w.up, w.down, w.failed, w.left), (1, 1, 1, 0));
        assert_eq!(w.missed, [(0, "c".to_string(), Why::TooBig)]);
        // it looks at both sides again in between: still the same run
        lines.extend(
            [Event::Starting, Event::Transfers(2)]
                .iter()
                .flat_map(drivedeck_sync::lines::line),
        );
        let w = at(&lines, 8);
        assert_eq!((w.up, w.down, w.failed, w.left), (1, 1, 1, 2));
        lines.extend(drivedeck_sync::lines::line(&Event::Settled("c".into())));
        let w = at(&lines, 9);
        assert_eq!((w.up, w.down, w.failed, w.missed.len()), (1, 1, 0, 0));
        lines.push(drivedeck_sync::lines::DONE.into());
        assert!(!at(&lines, 10).busy);
        lines.extend(drivedeck_sync::lines::line(&Event::Starting));
        assert_eq!(at(&lines, 11).up, 1, "the last one that moved something");
    }

    #[test]
    fn a_quiet_check_keeps_the_last_run_that_moved_something() {
        let w = one(
            &read(&[
                (0, START),
                (1, "New items to upload to Microsoft OneDrive: 1"),
                (2, "Uploading new file: f.txt ... done"),
                (3, END),
                (300, START),
                (301, END),
                (600, START),
            ]),
            601,
        );
        assert_eq!((counts(&w), w.going, w.at), ((1, 1, 0, false), false, 3));
        let nothing = one(&Tally::default(), 5);
        assert_eq!((counts(&nothing), nothing.at), ((0, 0, 0, false), 0));
    }

    #[test]
    fn a_failed_file_counts_once() {
        let mut l = vec![
            (0, START),
            (1, "Number of items to download from Microsoft OneDrive: 3"),
            // no room here: the client says it twice
            (2, "Downloading file: big.iso ... failed!"),
            (2, "Insufficient local disk space to download file"),
            (2, "Downloading file: big.iso ... failed!"),
            (3, "Downloading file: a.txt ... failed!"),
            (4, "Downloading file: b.txt ... done"),
        ];
        let w = one(&read(&l), 4);
        assert_eq!(counts(&w), (1, 3, 2, false));
        // the newest first
        assert_eq!(
            w.missed,
            [
                (0, "a.txt".into(), Why::Other),
                (0, "big.iso".into(), Why::DiskFull)
            ]
        );
        // the last look at the end tries both again: one makes it
        l.push((5, "Number of items to download from Microsoft OneDrive: 2"));
        l.push((6, "Downloading file: a.txt ... done"));
        let w = one(&read(&l), 6);
        assert_eq!((w.done(), w.failed, w.left), (2, 1, 1));
        l.push((7, "Downloading file: big.iso ... failed!"));
        l.push((8, PARTIAL));
        let w = one(&read(&l), 8);
        assert_eq!(counts(&w), (2, 3, 1, false));
        assert_eq!(w.missed, [(0, "big.iso".into(), Why::DiskFull)]);
    }

    #[test]
    fn files_left_out_say_why() {
        for (line, why) in [
            (
                "Skipping uploading modified file: ./V/w.mp4 due to insufficient free space available on Microsoft OneDrive",
                Why::OnlineFull,
            ),
            (
                "Skipping uploading this new file as it exceeds the available free space on Microsoft OneDrive: ./V/w.mp4",
                Why::OnlineFull,
            ),
            (
                "Skipping uploading this new file as it exceeds the maximum size allowed by Microsoft OneDrive: V/w.mp4",
                Why::TooBig,
            ),
            (
                "Skipping uploading this modified file as it exceeds the maximum size allowed by Microsoft OneDrive: V/w.mp4",
                Why::TooBig,
            ),
            (
                "Skipping uploading this file as it cannot be read (file permissions or file corruption): V/w.mp4",
                Why::Unreadable,
            ),
            (
                "Skipping uploading this new file due to 'case-insensitive match': V/w.mp4",
                Why::SameName,
            ),
            (
                "Unable to upload this modified file as this is currently checked out or locked for editing by another user: V/w.mp4",
                Why::Locked,
            ),
            ("Uploading new file: V/w.mp4 ... failed!", Why::Other),
            (
                "Uploading new file: V/w.mp4 ... failed (Graph destination mismatch)!",
                Why::Other,
            ),
        ] {
            assert_eq!(
                parse(1, line),
                Some(Note::Failed {
                    path: "V/w.mp4".into(),
                    why
                }),
                "{line}"
            );
        }
        // a reason given after the plain failure is the one kept
        let w = one(
            &read(&[
                (0, START),
                (1, "New items to upload to Microsoft OneDrive: 2"),
                (2, "Uploading new file: x ... failed!"),
                (
                    2,
                    "Skipping uploading this new file as it exceeds the available free space on Microsoft OneDrive: x",
                ),
                // gone before its turn: nothing is wrong, and it's no longer waited for
                (3, "File disappeared locally before upload: y"),
            ]),
            3,
        );
        assert_eq!(counts(&w), (0, 1, 1, false));
        assert_eq!(w.missed, [(0, "x".into(), Why::OnlineFull)]);
        // sent as a changed file instead: the line that follows settles it
        assert_eq!(
            parse(
                1,
                "Skipping uploading this item as a new file, will upload as a modified file (online file already exists): a"
            ),
            None
        );
    }

    #[test]
    fn a_file_already_online_is_not_waited_for_all_day() {
        // while watching, the client announces new files but says nothing of one it finds online already
        let mut l = vec![
            (0, START),
            (1, END),
            (10, "New items to upload to Microsoft OneDrive: 3"),
            (11, "Uploading new file: a ... done"),
        ];
        assert_eq!(counts(&one(&read(&l), 12)), (1, 3, 0, true));
        assert_eq!(counts(&one(&read(&l), 71)), (1, 3, 0, true));
        assert_eq!(counts(&one(&read(&l), 72)), (1, 1, 0, false));
        // nor by a service stopped long after
        let stopped = |l: &[(i64, &str)], now| {
            let t = read(l);
            counts(&Whole::of(
                &[Part {
                    tally: &t,
                    live: false,
                }],
                now,
            ))
        };
        assert_eq!(stopped(&l, 15), (1, 3, 0, false));
        assert_eq!(stopped(&l, 500), (1, 1, 0, false));
        l.push((
            500,
            "Sync with Microsoft OneDrive was interrupted (SIGTERM) before completion",
        ));
        assert_eq!(stopped(&l, 501), (1, 1, 0, false));
        l.pop();
        // one more file, minutes later: the rest of those (Microsoft can ask for quiet), or a change of its own? Nothing
        // is said about what's left, nor that it's all done
        l.push((300, "Uploading modified file: b ... done"));
        let w = one(&read(&l), 301);
        assert_eq!((counts(&w), w.unsure), ((1, 1, 0, false), true));
        l.push((301, "Uploading: v.mp4 ... 50%  |  ETA    00:00:10"));
        let w = one(&read(&l), 302);
        assert_eq!((w.unsure, w.secs, w.left), (true, None, 0));
        l.pop();
        assert!(read(&l).expires(302) && !read(&l).expires(400));
        assert!(!one(&read(&l), 400).unsure);
        // the same when it's the first thing ever heard of
        let first = [
            (0, END),
            (10, "New items to upload to Microsoft OneDrive: 2"),
            (90, "Uploading: v.mp4 ... 5%  |  ETA    00:10:00"),
        ];
        let w = one(&read(&first), 200);
        assert_eq!((w.unsure, w.going, w.busy), (true, true, false));
        assert_eq!(w.runs, [None]);
        // a new announcement, or a whole run, is sure again
        l.push((302, "New items to upload to Microsoft OneDrive: 2"));
        let w = one(&read(&l), 303);
        assert_eq!((w.unsure, w.busy, w.left), (false, true, 2));
        l.pop();
        l.push((302, START));
        assert!(!one(&read(&l), 303).unsure);
        l.pop();
        l.pop();
        // newly announced changes are a run of their own
        l.push((600, "New items to upload to Microsoft OneDrive: 2"));
        assert_eq!(counts(&one(&read(&l), 601)), (0, 2, 0, true));
        // within a run, a large batch can be quiet for longer: its end is what counts
        let l = [
            (0, START),
            (1, "New items to upload to Microsoft OneDrive: 3"),
        ];
        assert!(one(&read(&l), 900).busy);
    }

    #[test]
    fn what_failed_before_is_over_when_it_is() {
        let failed = [
            (0, START),
            (1, "New items to upload to Microsoft OneDrive: 2"),
            (2, "Uploading new file: big ... failed!"),
            (3, "Uploading new file: a ... done"),
            (4, PARTIAL),
        ];
        let after = |more: &[(i64, &str)], now| {
            let w = one(&read(&[&failed[..], more].concat()), now);
            (counts(&w), w.missed.len())
        };
        assert_eq!(after(&[], 5), ((1, 2, 1, false), 1));
        // still there while the next run looks
        assert_eq!(after(&[(300, START)], 301), ((1, 2, 1, false), 1));
        // gone once a whole run found nothing wrong
        assert_eq!(
            after(&[(300, START), (301, END)], 302),
            ((1, 1, 0, false), 0)
        );
        // or once the file went through by itself
        assert_eq!(
            after(&[(200, "Uploading modified file: big ... done")], 201),
            ((1, 1, 0, false), 0)
        );
    }

    #[test]
    fn a_file_that_fails_in_every_run_is_one_file() {
        let a = read(&[
            (0, START),
            (1, "Number of items to download from Microsoft OneDrive: 9"),
            (2000, "Downloading file: x ... done"),
        ]);
        let mut l = Vec::new();
        for n in 0..10 {
            let at = 10 + n * 300;
            l.push((at, START));
            l.push((at + 1, "New items to upload to Microsoft OneDrive: 1"));
            l.push((
                at + 2,
                "Skipping uploading this new file as it exceeds the maximum size allowed by Microsoft OneDrive: big",
            ));
            l.push((at + 3, PARTIAL));
        }
        let b = read(&l);
        let parts = [&a, &b].map(|tally| Part { tally, live: true });
        let w = Whole::of(&parts, 2900);
        assert_eq!(counts(&w), (1, 10, 1, true));
        assert_eq!((w.missed.len(), w.failed_by), (1, vec![0, 1]));
    }

    #[test]
    fn what_a_paused_account_left_is_not_added_to_the_others() {
        let a = read(&[
            (0, START),
            (1, "Number of items to download from Microsoft OneDrive: 50"),
            (2, "Downloading file: x ... done"),
        ]);
        let mut l = Vec::new();
        for n in 1..=10 {
            l.push((n * 300, START));
            l.push((n * 300 + 1, "New items to upload to Microsoft OneDrive: 1"));
            l.push((n * 300 + 2, "Uploading new file: y ... done"));
            l.push((n * 300 + 3, END));
        }
        let b = read(&l);
        let parts = [
            Part {
                tally: &a,
                live: false,
            },
            Part {
                tally: &b,
                live: true,
            },
        ];
        assert_eq!(counts(&Whole::of(&parts, 3100)), (1, 1, 0, false));
    }

    #[test]
    fn a_view_only_file_has_not_failed() {
        let lines = [
            (0, START),
            (1, "Number of items to download from Microsoft OneDrive: 2"),
            (
                2,
                "Unable to download this file as this was shared as read-only without download permission: x.pdf",
            ),
            (2, "Downloading file: x.pdf ... failed!"),
            (3, "Downloading file: y ... done"),
            (4, PARTIAL),
        ];
        assert_eq!(counts(&one(&read(&lines), 5)), (1, 1, 0, false));
        // and the account is fine, unless something else failed too
        let only = |lines: &[(i64, &str)]| {
            let mut o = LeftOut::default();
            for n in lines.iter().filter_map(|(at, l)| parse(*at, l)) {
                o.note(&n);
            }
            o.only_told()
        };
        assert!(only(&lines));
        let mut more = lines.to_vec();
        more.insert(4, (3, "Downloading file: z ... failed!"));
        assert!(!only(&more));
        assert!(!only(&[(0, START), (1, PARTIAL)]));
        // the run after that starts clean
        more.extend([(9, START), lines[2], lines[3]]);
        assert!(only(&more));
    }

    #[test]
    fn what_a_stopped_sync_left_is_kept() {
        let mut l = vec![
            (0, START),
            (1, "Number of items to download from Microsoft OneDrive: 5"),
            (2, "Downloading file: a ... done"),
            (3, "Downloading: big ... 40%  |  ETA    00:00:09"),
            (
                4,
                "Sync with Microsoft OneDrive was interrupted (SIGTERM) before completion",
            ),
        ];
        let w = one(&read(&l), 5);
        assert_eq!(
            (counts(&w), w.going, w.secs),
            ((1, 5, 0, false), false, None)
        );
        // older clients say nothing: the service not running says the same
        l.pop();
        let t = read(&l);
        let w = Whole::of(
            &[Part {
                tally: &t,
                live: false,
            }],
            5,
        );
        assert_eq!(counts(&w), (1, 5, 0, false));
        // the file it was on waits with the rest
        assert_eq!(w.now.unwrap().1.path, "big");
        // the next run announces afresh what is still to do
        l.extend([
            (90, "Reading configuration file: /x/config"),
            (91, START),
            (92, "Number of items to download from Microsoft OneDrive: 4"),
        ]);
        assert_eq!(counts(&one(&read(&l), 92)), (0, 4, 0, true));
    }

    #[test]
    fn a_batch_that_leaves_files_unsaid_is_over_when_the_next_starts() {
        let w = one(
            &read(&[
                (0, START),
                (1, "Number of items to download from Microsoft OneDrive: 10"),
                (2, "Downloading file: a ... done"),
                (3, "New items to upload to Microsoft OneDrive: 1"),
            ]),
            3,
        );
        assert_eq!(counts(&w), (1, 2, 0, true));
    }

    #[test]
    fn a_log_cut_off_at_the_start_says_nothing() {
        let mut l = vec![
            (1, "Downloading file: a ... done"),
            (2, "Downloading file: b ... done"),
        ];
        let w = one(&read(&l), 2);
        assert_eq!(
            (counts(&w), w.at, &w.runs[..]),
            ((0, 0, 0, false), 0, &[None][..])
        );
        // until a run ends, or starts
        l.push((3, END));
        l.push((4, "Uploading modified file: c ... done"));
        assert_eq!(counts(&one(&read(&l), 4)), (1, 1, 0, false));
    }

    #[test]
    fn changes_noticed_while_watching() {
        let mut l = vec![
            (0, START),
            (1, END),
            // a single changed large file isn't announced
            (10, "Uploading: v.mp4 ... 0%   |  ETA    --:--:--"),
        ];
        let w = one(&read(&l), 10);
        assert_eq!((counts(&w), w.secs), ((0, 1, 0, true), None));
        l.push((20, "Uploading: v.mp4 ... 50%  |  ETA    00:00:10"));
        let w = one(&read(&l), 22);
        assert_eq!(w.secs, Some(8));
        assert_eq!(w.now.unwrap().1.percent, 50);
        l.push((30, "Uploading modified file: v.mp4 ... done"));
        assert_eq!(counts(&one(&read(&l), 30)), (1, 1, 0, false));
        // more soon after belongs with it, later changes don't
        l.push((50, "New items to upload to Microsoft OneDrive: 2"));
        assert_eq!(counts(&one(&read(&l), 50)), (1, 3, 0, true));
        l.push((51, "Uploading new file: a ... done"));
        l.push((51, "Uploading new file: b ... done"));
        l.push((500, "Uploading modified file: c ... done"));
        assert_eq!(counts(&one(&read(&l), 500)), (1, 1, 0, false));
    }

    #[test]
    fn accounts_that_ran_together_add_up() {
        let a = read(&[
            (100, START),
            (
                101,
                "Number of items to download from Microsoft OneDrive: 10",
            ),
            (102, "Downloading file: a ... done"),
        ]);
        let b = read(&[
            // on its own, before the other began
            (10, START),
            (11, "New items to upload to Microsoft OneDrive: 1"),
            (12, "Uploading new file: old ... done"),
            (13, END),
            (90, START),
            (91, "New items to upload to Microsoft OneDrive: 2"),
            (95, "Uploading new file: x ... done"),
            (105, "Uploading new file: y ... done"),
            (106, END),
            // a check that finds nothing doesn't take them away again
            (400, START),
            (401, END),
        ]);
        let both = |live| {
            Whole::of(
                &[
                    Part { tally: &a, live },
                    Part {
                        tally: &b,
                        live: true,
                    },
                ],
                402,
            )
        };
        let w = both(true);
        assert_eq!(counts(&w), (3, 12, 0, true));
        assert_eq!((w.up, w.down), (2, 1));
        // and each on its own, while it moves files
        let own = Progress {
            done: 1,
            total: 10,
            left: 9,
        };
        assert_eq!(w.runs, [Some(own), None]);
        assert_eq!(both(false).runs, [None, None]);
        // the first one paused: the other has nothing more to do, and what was moved still adds up
        assert_eq!(counts(&both(false)), (3, 3, 0, false));
    }

    #[test]
    fn what_one_account_has_left_waits_while_another_syncs() {
        let paused = read(&[
            (0, START),
            (1, "Number of items to download from Microsoft OneDrive: 10"),
        ]);
        let b = read(&[
            (50, START),
            (51, "New items to upload to Microsoft OneDrive: 2"),
        ]);
        let w = Whole::of(
            &[
                Part {
                    tally: &paused,
                    live: false,
                },
                Part {
                    tally: &b,
                    live: true,
                },
            ],
            52,
        );
        assert_eq!(counts(&w), (0, 2, 0, true));
    }

    // ---- time left, against made-up syncs whose real end is known

    /// A sync as the client runs it: `threads` files at a time, the next ones only when all are through.
    /// Returns each second's (estimate, what was really left).
    fn race(
        secs_per_file: impl Fn(usize) -> f64,
        files: usize,
        threads: usize,
    ) -> Vec<(Option<i64>, i64)> {
        let mut lines: Vec<(f64, usize)> = Vec::new();
        let (mut at, mut i) = (1.0, 0);
        while i < files {
            let chunk: Vec<(f64, usize)> = (i..(i + threads).min(files))
                .map(|n| (at + secs_per_file(n), n))
                .collect();
            at = chunk.iter().map(|c| c.0).fold(at, f64::max);
            lines.extend(chunk);
            i += threads;
        }
        lines.sort_by(|a, b| a.0.total_cmp(&b.0));
        let end = lines.last().unwrap().0 as i64;
        let mut t = read(&[(0, START)]);
        t.note(1, Note::Batch(files as u64));
        let mut out = Vec::new();
        let mut next = lines.into_iter().peekable();
        for now in 1..end {
            while let Some((_, n)) = next.next_if(|l| l.0 as i64 <= now) {
                t.note(
                    now,
                    Note::Done {
                        up: false,
                        path: format!("f{n}"),
                    },
                );
            }
            out.push((one(&t, now).secs, end - now));
        }
        out
    }
    /// A repeatable spread of numbers from 0 to 1
    fn dice(n: usize) -> f64 {
        ((n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40) as f64 / (1u64 << 24) as f64
    }
    /// How far off the shown times were, worst first, and how much of the sync had one
    fn judge(name: &str, r: &[(Option<i64>, i64)]) -> (f64, f64) {
        let mut off: Vec<f64> = r
            .iter()
            .filter_map(|(e, real)| {
                Some((e.as_ref()? - real).abs() as f64 / (*real).max(60) as f64)
            })
            .collect();
        off.sort_by(|a, b| b.total_cmp(a));
        let shown = off.len() as f64 / r.len() as f64;
        let p = |q: f64| {
            off.get((off.len() as f64 * q) as usize)
                .copied()
                .unwrap_or(0.0)
        };
        println!(
            "{name}: shown {:.0}%, worst {:.0}%, 1 in 20 over {:.0}%, half over {:.0}%",
            shown * 100.0,
            p(0.0) * 100.0,
            p(0.05) * 100.0,
            p(0.5) * 100.0
        );
        (p(0.05), shown)
    }

    #[test]
    fn time_left_is_close_or_not_given() {
        let even = race(|_| 2.0, 2000, 8);
        let (off, shown) = judge("even", &even);
        assert!(off < 0.1 && shown > 0.9);
        assert!(
            even[..28].iter().all(|e| e.0.is_none()),
            "too early to tell"
        );
        // like photos: sizes differ up to ten times
        let (off, shown) = judge("photos", &race(|n| 0.5 + 4.5 * dice(n), 2000, 8));
        assert!(off < 0.25 && shown > 0.8);
        // slow: one at a time
        let (off, _) = judge("one by one", &race(|n| 3.0 + 8.0 * dice(n), 200, 1));
        assert!(off < 0.35);
        // the awkward one: a thousand small files, then twenty that take two minutes each. Nothing in the
        // log says they're big until the pace drops; then the time goes away
        let r = race(|n| if n < 1000 { 1.0 } else { 120.0 }, 1020, 8);
        judge("small, then huge", &r);
        let slow = 125 + 25;
        assert!(
            r[slow..].iter().all(|e| e.0.is_none()),
            "still guessing in the slow part"
        );
        // the other way round
        let r = race(|n| if n < 16 { 100.0 } else { 1.0 }, 3000, 8);
        let (off, _) = judge("huge, then small", &r);
        assert!(off < 0.35);
        // large ones in lumps never pass for a steady pace
        assert!(r[..205].iter().all(|e| e.0.is_none()));
        // and a mix where every fiftieth file is large
        let (off, _) = judge(
            "one in fifty large",
            &race(|n| if n % 50 == 49 { 25.0 } else { 1.0 }, 2000, 8),
        );
        assert!(off < 0.35);
    }

    #[test]
    fn a_sync_that_stands_still_has_no_time_left() {
        let mut t = read(&[(0, START)]);
        t.note(0, Note::Batch(1000));
        for s in 1..=100 {
            t.note(
                s,
                Note::Done {
                    up: true,
                    path: format!("{s}"),
                },
            );
        }
        assert_eq!(one(&t, 100).secs, Some(900));
        assert!(one(&t, 109).secs.is_some());
        assert_eq!(one(&t, 125).secs, None);
        // a new batch starts over
        t.note(101, Note::Batch(50));
        assert_eq!(one(&t, 102).secs, None);
    }

    #[test]
    fn a_large_file_can_take_longer_than_the_rest() {
        let mut t = read(&[(0, START)]);
        t.note(0, Note::Batch(101));
        for s in 1..=60 {
            t.note(
                s,
                Note::Done {
                    up: true,
                    path: format!("{s}"),
                },
            );
        }
        let line =
            |eta: &str| parse(60, &format!("Uploading: v.mp4 ... 5%   |  ETA    {eta}")).unwrap();
        t.note(60, line("00:30:00"));
        assert_eq!(one(&t, 60).secs, Some(1800));
        t.note(60, line("00:00:05"));
        assert_eq!(one(&t, 60).secs, Some(40));
        t.note(60, line("--:--:--"));
        assert_eq!(one(&t, 60).secs, None);
    }

    #[test]
    fn the_slowest_account_gives_the_time_left() {
        let run = |files: u64| {
            let mut t = read(&[(0, START)]);
            t.note(0, Note::Batch(files));
            for s in 1..=60 {
                t.note(
                    s,
                    Note::Done {
                        up: true,
                        path: format!("{s}"),
                    },
                );
            }
            t
        };
        let (a, b) = (run(100), run(660));
        let mut early = read(&[(0, START)]);
        early.note(50, Note::Batch(9));
        let secs = |t: &[&Tally]| {
            let parts: Vec<Part> = t
                .iter()
                .map(|t| Part {
                    tally: t,
                    live: true,
                })
                .collect();
            Whole::of(&parts, 60).secs
        };
        assert_eq!(secs(&[&a, &b]), Some(600));
        // one that can't be told yet leaves the whole untold
        assert_eq!(secs(&[&a, &early]), None);
    }
}
