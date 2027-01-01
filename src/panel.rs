//! The panel's words: what the card, the accounts, and the files in it say, from the accounts' status and the
//! tray's count of the whole sync. (The window itself is src/popup.rs.)

use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{DateTime, Local, TimeZone};
use slint::SharedString;

use crate::core::{
    self, AccountInfo, AppSettings, BlockReason, FileActivity, Phase, Status, Transfer,
};
use crate::syncrun::{Whole, Why};
use crate::syncstatus::{Report, State};
use crate::ui::{PanelAccount, PanelFile, PanelSync};

/// An account's storage, as last read.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Space {
    pub used: u64,
    pub total: u64,
    /// When it was read (Unix time)
    pub at: i64,
}

/// One read of everything the panel shows.
#[derive(Clone, Default)]
pub struct Data {
    pub infos: Vec<AccountInfo>,
    pub statuses: Vec<Status>,
    pub settings: AppSettings,
    /// per account, as in `infos`
    pub files: Vec<(Vec<FileActivity>, Vec<Transfer>)>,
    /// The tray's count; None when no tray answers
    pub report: Option<Report>,
    /// By AccountInfo::key
    pub spaces: HashMap<String, Space>,
    /// DriveDeck Photos is installed
    pub photos: bool,
}

fn ss(s: impl AsRef<str>) -> SharedString {
    s.as_ref().into()
}

/// 2070 as "2,070", with the separator the language uses.
pub fn digits(n: u64) -> String {
    digits_in(crate::i18n::language(), n)
}

fn digits_in(language: &str, n: u64) -> String {
    let (between, from) = match language.split('_').next().unwrap_or_default() {
        "de" | "it" | "nl" | "pt" | "tr" => ('.', 4),
        "es" => ('.', 5),
        "fr" => ('\u{202f}', 4),
        "cs" | "ru" | "sv" | "uk" => ('\u{a0}', 4),
        "pl" => ('\u{a0}', 5),
        _ => (',', 4),
    };
    let plain = n.to_string();
    if plain.len() < from {
        return plain;
    }
    let mut out = String::new();
    for (i, c) in plain.chars().enumerate() {
        if i > 0 && (plain.len() - i).is_multiple_of(3) {
            out.push(between);
        }
        out.push(c);
    }
    out
}

/// "982 GB", "9.8 GB": the decimal only where it says something.
fn size(bytes: u64) -> String {
    let text = crate::graph::human_size(bytes);
    match text.split_once('.') {
        Some((whole, rest)) if whole.len() >= 3 => {
            // rounded, not cut (999.9 GB may say 1000 GB)
            let value: f64 = text
                .split(' ')
                .next()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0.0);
            format!("{value:.0} {}", rest.split_once(' ').map_or("", |r| r.1))
        }
        _ => text,
    }
}

pub fn eta_words(secs: i64) -> String {
    if secs < 60 {
        return crate::tr!("less than a minute left");
    }
    // rounded up to whole minutes, so 59:59 is "1 h left", not "60 min left"
    let mins = (secs + 59) / 60;
    match (mins / 60, mins % 60) {
        (0, m) => crate::tr!("1 min left" | "{n} min left" % m),
        (h, 0) => crate::tr!("1 h left" | "{n} h left" % h),
        (h, m) => crate::tr!("1 h {0} min left" | "{n} h {0} min left" % h, m),
    }
}

fn clock(at: i64) -> Option<String> {
    Some(core::short_time(Local.timestamp_opt(at, 0).single()?))
}

fn did_not_sync(n: u64) -> String {
    crate::tr!(
        "{0} file did not sync" | "{0} files did not sync" % n,
        digits(n)
    )
}

/// Which accounts are paused by the user (not by a schedule, or switched off for good).
fn paused(d: &Data) -> Vec<bool> {
    d.infos
        .iter()
        .map(|i| d.settings.prefs(&i.confdir).paused())
        .collect()
}

/// The accounts the pause switch is for: signed in, and syncing in the background.
fn pausable(d: &Data) -> Vec<bool> {
    d.infos
        .iter()
        .zip(&d.statuses)
        .map(|(i, s)| i.signed_in && s.unit.enabled)
        .collect()
}

pub fn can_pause(d: &Data) -> bool {
    pausable(d).contains(&true)
}

/// A pause of `secs` (as core::pause) the way `paused_for` says it.
pub fn pause_code(secs: i64) -> i32 {
    match secs {
        0 => -1,
        3600 => 1,
        14400 => 2,
        -1 => 3,
        _ => 0,
    }
}

/// The pause the switch shows: -1 none, 1 an hour, 2 four hours, 3 until tomorrow,
/// 0 one whose length isn't known, or not the same for all. One paused account is enough: the switch is then the way
/// to go on, as "Resume syncing" in the tray's menu is.
pub fn paused_for(d: &Data) -> i32 {
    let (can, is) = (pausable(d), paused(d));
    let mut length = None;
    for i in (0..can.len()).filter(|i| can[*i] && is[*i]) {
        let this = match d.settings.prefs(&d.infos[i].confdir).pause_secs {
            // (one from before its length was kept)
            0 => 0,
            secs => pause_code(secs),
        };
        length = match length {
            None => Some(this),
            Some(l) if l == this => Some(l),
            _ => Some(0),
        };
    }
    length.unwrap_or(-1)
}

/// Runs that only ended with files left out: the log's own "some files didn't sync", and nothing worse.
fn only_files_missed(d: &Data, w: &Whole) -> bool {
    w.failed > 0
        && d.statuses
            .iter()
            .filter(|s| crate::ui::tone(s) == 2)
            .all(|s| matches!(s.phase, Phase::Error | Phase::UpToDate))
}

/// The line under the title, and its tone (as in AccountRow).
pub fn summary(d: &Data) -> (String, i32) {
    let empty = Report::default();
    let r = d.report.as_ref().unwrap_or(&empty);
    let text = |i: usize| d.statuses[i].text(&d.settings.prefs(&d.infos[i].confdir));
    if d.infos.is_empty() {
        return (crate::tr!("No accounts yet"), 3);
    }
    let problems: Vec<usize> = (0..d.infos.len())
        .filter(|i| crate::ui::tone(&d.statuses[*i]) == 2)
        .collect();
    if !r.whole.busy && only_files_missed(d, &r.whole) {
        return (did_not_sync(r.whole.failed), 2);
    }
    // one file's error in the middle of a run isn't the end of it
    if !(r.whole.busy && only_files_missed(d, &r.whole)) {
        match problems[..] {
            [] => {}
            [i] if d.infos.len() == 1 => return (text(i), 2),
            _ => {
                return (
                    crate::tr!(
                        "1 account needs attention"
                            | "{n} accounts need attention" % problems.len()
                    ),
                    2,
                );
            }
        }
    }
    let phases: Vec<Phase> = d.statuses.iter().map(|s| s.phase).collect();
    if r.whole.busy
        || r.whole.unsure
        || phases
            .iter()
            .any(|p| matches!(p, Phase::Syncing | Phase::Resyncing | Phase::Unknown))
    {
        return (crate::tr!("Syncing"), 1);
    }
    if phases.iter().all(|p| NOT_SYNCING.contains(p)) {
        // in the words they all share, if they do
        let first = text(0);
        return match (1..d.infos.len()).all(|i| text(i) == first) {
            true => (first, 3),
            false => (crate::tr!("Not syncing right now"), 3),
        };
    }
    (
        match last_complete(d) {
            Some(t) => crate::tr!("Up to date ({})", core::short_time(t)),
            None => crate::tr!("Up to date"),
        },
        0,
    )
}

fn last_complete(d: &Data) -> Option<DateTime<Local>> {
    d.statuses.iter().filter_map(|s| s.last_complete).max()
}

/// Why the failed files failed, in one line: the commonest reason among them.
fn reason(d: &Data, w: &Whole) -> String {
    let count = |y: Why| w.missed.iter().filter(|(.., o)| *o == y).count();
    let most = w.missed.iter().map(|(.., y)| *y).max_by_key(|y| count(*y));
    match most {
        Some(Why::OnlineFull) => crate::tr!("Your storage is full"),
        Some(Why::DiskFull) => crate::tr!("This computer has no room left"),
        Some(Why::TooBig) => crate::tr!("Too large for OneDrive"),
        Some(Why::Unreadable) => crate::tr!("They can't be read"),
        Some(Why::SameName) => crate::tr!("Another file there has the same name"),
        Some(Why::Locked) => crate::tr!("Open for editing elsewhere"),
        Some(Why::ReadOnly) => crate::tr!("Shared with you read-only"),
        Some(Why::NotNow) => crate::tr!("OneDrive turned them away for now"),
        // what the client last said, where it said something
        Some(Why::Other) | None => d
            .statuses
            .iter()
            .filter(|s| s.phase == Phase::Error)
            .find_map(|s| s.last_error.clone())
            .map(|e| core::shown_path(&e))
            .unwrap_or_else(|| crate::tr!("Some files didn't sync")),
    }
}

/// In the words of the service whose files they are, when it's only one.
fn about(d: &Data, w: &Whole, text: String) -> String {
    let mut theirs = (0..d.infos.len()).filter(|i| missed_of(d, *i, w) > 0);
    match (theirs.next(), theirs.next()) {
        (Some(i), None) => d.infos[i].words(text),
        _ => text,
    }
}

/// What a file's own line says about why.
fn missed_words(why: Why) -> String {
    match why {
        Why::OnlineFull => crate::tr!("Not synced, storage full"),
        Why::DiskFull => crate::tr!("Not synced, no room on this computer"),
        Why::TooBig => crate::tr!("Not synced, too large for OneDrive"),
        Why::Unreadable => crate::tr!("Not synced, can't be read"),
        Why::SameName => crate::tr!("Not synced, same name as another file there"),
        Why::Locked => crate::tr!("Not synced, open for editing elsewhere"),
        Why::ReadOnly => crate::tr!("Not synced, shared with you read-only"),
        Why::NotNow => crate::tr!("Not synced, OneDrive turned it away for now"),
        Why::Other => crate::tr!("Not synced"),
    }
}

fn blocked_words(why: BlockReason) -> String {
    match why {
        BlockReason::Locked | BlockReason::InUse => missed_words(Why::Locked),
        BlockReason::ReadOnly => missed_words(Why::ReadOnly),
        BlockReason::NotNow => missed_words(Why::NotNow),
        BlockReason::NoDownload => crate::tr!("Not downloaded, view-only"),
        BlockReason::ServerFull => missed_words(Why::OnlineFull),
        BlockReason::DiskFull => missed_words(Why::DiskFull),
        BlockReason::TooBig => missed_words(Why::TooBig),
        BlockReason::SameName => missed_words(Why::SameName),
        BlockReason::Name => crate::tr!("Not synced, the server doesn't allow this name"),
        BlockReason::BothChanged => crate::tr!("Not synced, changed here and online"),
        BlockReason::Link => crate::tr!("Not synced, it's a link to somewhere else"),
        BlockReason::Away => crate::tr!("Not synced, its drive isn't connected"),
        BlockReason::LeftOut => crate::tr!("Not synced, your settings leave it out"),
        BlockReason::Open => crate::tr!("Waiting, a program has it open"),
        BlockReason::Writing => crate::tr!("Waiting, something keeps writing to it"),
        BlockReason::Refused => crate::tr!("Not synced, the server refused it"),
    }
}

/// One line of words in place of the count.
fn line(words: String, right: String, bad: bool) -> PanelSync {
    PanelSync {
        before: ss(words),
        right: ss(right),
        bad,
        ..Default::default()
    }
}

/// The card for the whole sync, and the line with this run's files.
pub fn sync(d: &Data) -> PanelSync {
    let empty = Report::default();
    let r = d.report.as_ref().unwrap_or(&empty);
    let w = &r.whole;
    let stopped = w.left > 0 && !w.busy && !matches!(r.state, State::Idle | State::Checking);
    let missed = w.failed > 0 && !w.busy && !w.going && w.left == 0;
    let mut card = if w.busy || stopped || missed {
        // the number of files done is bold, wherever the language puts it
        let words = crate::tr!(
            "{0} of {1} file" | "{0} of {1} files" % w.total(),
            "\u{1}",
            digits(w.total())
        );
        let (before, after) = words.split_once('\u{1}').unwrap_or((&words, ""));
        let part = |n: u64| n as f32 / w.total().max(1) as f32;
        PanelSync {
            counting: true,
            before: ss(before),
            done: ss(digits(w.done())),
            after: ss(after),
            right: ss(if w.busy {
                w.secs.map(eta_words).unwrap_or_default()
            } else if stopped {
                crate::tr!("{} to go", digits(w.left))
            } else {
                crate::tr!("{} failed", digits(w.failed))
            }),
            done_part: part(w.done()),
            failed_part: part(w.failed),
            going: w.busy || missed,
            note: ss(if w.busy {
                now_words(d, w)
            } else if stopped {
                clock(r.paused_until)
                    .filter(|_| r.paused_until > 0)
                    .map(|t| crate::tr!("Goes on at {}", t))
                    .unwrap_or_else(|| summary(d).0)
            } else {
                about(d, w, reason(d, w))
            }),
            bad: missed,
            ..Default::default()
        }
    } else {
        let (words, tone) = summary(d);
        let at = last_complete(d).map(core::short_time).unwrap_or_default();
        match (tone, r.state) {
            (2, _) => line(problem_words(d).unwrap_or(words), String::new(), true),
            (1, _) => match first(d, &[Phase::Resyncing]) {
                Some(words) => line(words, String::new(), false),
                None => line(crate::tr!("Looking for changes"), String::new(), false),
            },
            // (not everything, while an account isn't syncing)
            (0, _) if let Some(words) = first(d, &NOT_SYNCING) => line(words, String::new(), false),
            (0, _) => line(crate::tr!("Everything is synced"), at, false),
            (_, State::Paused) if r.paused_until > 0 => line(
                crate::tr!("Goes on at {}", clock(r.paused_until).unwrap_or_default()),
                String::new(),
                false,
            ),
            _ => line(words, String::new(), false),
        }
    };
    if w.total() > 0 {
        card.run = ss(if w.busy || w.going || stopped {
            crate::tr!("This run")
        } else {
            crate::tr!("Last run")
        });
        card.up = ss(digits(w.up));
        card.down = ss(digits(w.down));
        if w.failed > 0 {
            card.failed = ss(digits(w.failed));
        }
    }
    card
}

const NOT_SYNCING: [Phase; 5] = [
    Phase::Paused,
    Phase::Off,
    Phase::Stopped,
    Phase::Offline,
    Phase::NoDrive,
];

/// The first account with a problem, and what it is.
fn problem_words(d: &Data) -> Option<String> {
    let i = d.statuses.iter().position(|s| crate::ui::tone(s) == 2)?;
    let s = &d.statuses[i];
    Some(match (&s.last_error, s.phase) {
        (Some(e), Phase::Error) => named(d, i, core::shown_path(e)),
        _ => named(d, i, s.text(&d.settings.prefs(&d.infos[i].confdir))),
    })
}

/// The first account in one of these phases, in its own words.
fn first(d: &Data, phases: &[Phase]) -> Option<String> {
    let i = d.statuses.iter().position(|s| phases.contains(&s.phase))?;
    let what = d.statuses[i].text(&d.settings.prefs(&d.infos[i].confdir));
    Some(named(d, i, what))
}

/// With more than one account, whose it is.
fn named(d: &Data, i: usize, what: String) -> String {
    if d.infos.len() > 1 {
        crate::tr!("{}: {}", d.infos[i].name, what)
    } else {
        what
    }
}

/// The large file it's on, or else the last one through (small ones only show once they're done).
fn now_words(d: &Data, w: &Whole) -> String {
    if let Some((_, m)) = &w.now {
        return crate::tr!("Now: {}, {}%", core::shown_name(&m.path), m.percent);
    }
    d.files
        .iter()
        .flat_map(|(recent, _)| recent)
        .filter(|f| matches!(f.kind, "↑" | "↓"))
        .max_by_key(|f| f.when)
        .map(|f| crate::tr!("Latest: {}", core::shown_name(&f.path)))
        .unwrap_or_default()
}

/// How many of the whole sync's failed files are this account's.
fn missed_of(d: &Data, i: usize, w: &Whole) -> u64 {
    let key = d.infos[i].key();
    let part = d
        .report
        .as_ref()
        .and_then(|r| r.keys.iter().position(|k| *k == key));
    part.and_then(|p| w.failed_by.get(p).copied()).unwrap_or(0)
}

pub fn accounts(d: &Data) -> Vec<PanelAccount> {
    d.infos
        .iter()
        .zip(&d.statuses)
        .enumerate()
        .map(|(i, (info, s))| {
            let prefs = d.settings.prefs(&info.confdir);
            let words = s.text(&prefs);
            let files = match s.phase {
                Phase::Error => d.report.as_ref().map_or(0, |r| missed_of(d, i, &r.whole)),
                Phase::UpToDate => s.unsynced_changes() as u64,
                _ => 0,
            };
            let when = if files > 0 {
                crate::tr!("1 file" | "{n} files" % files)
            } else {
                match s.phase {
                    Phase::UpToDate => s.last_complete.map(core::short_time).unwrap_or_default(),
                    Phase::Syncing | Phase::Resyncing => crate::tr!("Syncing"),
                    Phase::Paused if prefs.paused() => {
                        crate::tr!("Until {}", clock(prefs.pause_until).unwrap_or_default())
                    }
                    _ => words.clone(),
                }
            };
            let space = d.spaces.get(&info.key()).filter(|q| q.total > 0);
            PanelAccount {
                name: ss(&info.name),
                initial: ss(info
                    .name
                    .trim()
                    .chars()
                    .next()
                    .map(|c| c.to_uppercase().to_string())
                    .unwrap_or_default()),
                status: ss(words),
                when: ss(when),
                tone: crate::ui::tone(s),
                personal: info.kind == "personal",
                nextcloud: info.is_nextcloud(),
                space: ss(space
                    .map(|q| crate::tr!("{} of {}", size(q.used), size(q.total)))
                    .unwrap_or_default()),
                space_part: space.map_or(0.0, |q| (q.used as f64 / q.total as f64) as f32),
                full: space.is_some_and(|q| q.used >= q.total),
            }
        })
        .collect()
}

/// A row in the list of files, with what the UI doesn't show but acting on it needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub account: usize,
    pub path: String,
    pub folder: bool,
    pub deleted: bool,
    /// Not (or not yet) whole on this computer: shown in its folder rather than opened
    pub partial: bool,
}

/// "Documents/Reports" for a file in it, or "" at the top of the sync folder.
fn folder_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

/// The files: those that didn't sync, those on their way, then the recent ones, newest first. `only` is the one
/// account whose recent files are wanted.
pub fn files(d: &Data, only: Option<usize>, max: usize) -> Vec<(Row, PanelFile)> {
    let mut out: Vec<(Row, PanelFile)> = Vec::new();
    let mut push = |row: Row, detail: Vec<String>, missed: bool| {
        if out
            .iter()
            .any(|(r, _)| r.account == row.account && r.path == row.path)
        {
            return;
        }
        let file = PanelFile {
            name: ss(core::shown_name(&row.path)),
            detail: ss(detail.join(" · ")),
            kind: core::file_kind(&row.path, row.folder),
            can_open: !row.deleted,
            missed,
            // (it starts the client afresh, which would cut off what's under way)
            can_retry: missed && d.statuses[row.account].phase != Phase::Syncing,
        };
        out.push((row, file));
    };
    let place = |path: &str| match folder_of(path) {
        "" => None,
        dir => Some(crate::tr!("in {}", core::shown_path(dir))),
    };
    let partial = |account: usize, path: &str| Row {
        account,
        path: path.to_string(),
        folder: false,
        deleted: false,
        partial: true,
    };

    for (ai, s) in d.statuses.iter().enumerate() {
        for b in &s.blocked {
            let words = d.infos[ai].words(blocked_words(b.reason));
            // (a view-only file is the sharer's choice: trying again wouldn't help)
            push(
                partial(ai, &b.path),
                vec![words],
                b.reason.needs_attention(),
            );
        }
    }
    if let Some(r) = &d.report {
        let index = |p: usize| {
            let key = r.keys.get(p)?;
            d.infos.iter().position(|i| i.key() == *key)
        };
        for (p, path, why) in &r.whole.missed {
            if let Some(ai) = index(*p) {
                let words = d.infos[ai].words(missed_words(*why));
                push(partial(ai, path), vec![words], true);
            }
        }
        // the large file a stopped sync was on
        if !r.whole.busy
            && let Some((p, m)) = &r.whole.now
            && let Some(ai) = index(*p)
        {
            let mut detail = vec![crate::tr!("Waiting")];
            detail.extend(place(&m.path));
            push(partial(ai, &m.path), detail, false);
        }
    }
    for (ai, (_, moving)) in d.files.iter().enumerate() {
        for t in moving {
            let what = if t.up {
                crate::tr!("Uploading")
            } else {
                crate::tr!("Downloading")
            };
            let mut detail = vec![crate::tr!("{} {}", what, format!("{}%", t.percent))];
            detail.extend(place(&t.path));
            push(partial(ai, &t.path), detail, false);
        }
    }
    let mut recent: Vec<(&FileActivity, usize)> = d
        .files
        .iter()
        .enumerate()
        .filter(|(ai, _)| only.is_none_or(|o| o == *ai))
        .flat_map(|(ai, f)| f.0.iter().map(move |r| (r, ai)))
        .collect();
    recent.sort_by_key(|r| std::cmp::Reverse(r.0.when));
    recent.truncate(max);
    for (r, ai) in recent {
        let what = match r.kind {
            "↑" => crate::tr!("Uploaded"),
            "↓" => crate::tr!("Downloaded"),
            "✕" => crate::tr!("Deleted"),
            _ => crate::tr!("New folder"),
        };
        let mut detail = vec![crate::tr!("{} {}", what, core::short_time(r.when))];
        detail.extend(place(&r.path));
        push(
            Row {
                account: ai,
                path: r.path.clone(),
                folder: r.kind == "+",
                deleted: r.kind == "✕",
                partial: false,
            },
            detail,
            false,
        );
    }
    out
}

// ---------------------------------------------------------------- storage

/// How old the storage shown may be before it's read again (seconds).
const SPACE_FRESH: i64 = 15 * 60;

fn spaces_file() -> PathBuf {
    core::runtime_dir().join("storage.json")
}

/// The storage last read, which can be a little old (the files going up say more than a new figure would).
pub fn known_spaces() -> HashMap<String, Space> {
    std::fs::read(spaces_file())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Reads the accounts' storage from their services where it isn't fresh, and remembers it for the next panel.
pub fn refresh_spaces(infos: &[AccountInfo]) {
    let now = Local::now().timestamp();
    let mut known = known_spaces();
    for i in infos.iter().filter(|i| i.signed_in) {
        if known
            .get(&i.key())
            .is_some_and(|s| (0..SPACE_FRESH).contains(&(now - s.at)))
        {
            continue;
        }
        // (offline, say: the last figure stays)
        let Ok(q) = crate::service::Online::of(i).and_then(|o| o.quota()) else {
            continue;
        };
        known.insert(
            i.key(),
            Space {
                used: q.used,
                total: q.total,
                at: now,
            },
        );
        if let Ok(text) = serde_json::to_vec(&known) {
            let _ = core::atomic_write(&spaces_file(), &text);
        }
    }
}

// ---------------------------------------------------------------- made-up data, for tests and pictures

/// Two accounts, the same as in the mock-ups: 0 all synced, 1 syncing, 2 paused, 3 some files failed.
#[cfg(any(test, feature = "test-driver"))]
pub fn made_up(state: i32) -> Data {
    use crate::core::UnitState;
    use crate::syncrun::Moving;
    let at = |h: u32, m: u32| {
        let day = Local::now().date_naive().and_hms_opt(h, m, 0).unwrap();
        day.and_local_timezone(Local).earliest().unwrap()
    };
    let info = |name: &str, kind: &str| AccountInfo {
        name: name.into(),
        kind: kind.into(),
        confdir: format!("/made-up/{name}").into(),
        sync_dir: format!("/made-up/files/{name}").into(),
        signed_in: true,
        unit: None,
        managed: true,
        drive_id: None,
    };
    let infos = vec![info("Personal", "personal"), info("Studio", "business")];
    let status = |phase, done| Status {
        phase,
        last_complete: Some(done),
        stalled_since: None,
        last_error: None,
        blocked: Vec::new(),
        big_delete: None,
        unit: UnitState {
            enabled: true,
            active: phase != Phase::Paused,
            ..Default::default()
        },
    };
    let phase = [Phase::UpToDate, Phase::Syncing, Phase::Paused, Phase::Error][state as usize];
    let file = |kind, path: &str, when| FileActivity {
        when,
        kind,
        path: path.into(),
    };
    let walk = "Videos/2026/Orchard walk.mp4";
    let mut settings = AppSettings::default();
    if state == 2 {
        for i in &infos {
            let p = settings.prefs_mut(&i.confdir);
            p.pause_until = at(23, 59).timestamp();
            p.pause_secs = 14400;
        }
    }
    let tb = 1u64 << 40;
    let gb = 1u64 << 30;
    let space = |used, total| Space { used, total, at: 0 };
    let (up, down, failed, left) = [
        (74, 1996, 0, 0),
        (46, 1238, 0, 786),
        (46, 1238, 0, 786),
        (71, 1996, 3, 0),
    ][state as usize];
    Data {
        statuses: vec![
            status(phase, at(9, 41)),
            status(
                if state == 2 {
                    Phase::Paused
                } else {
                    Phase::UpToDate
                },
                at(9, 38),
            ),
        ],
        settings,
        files: vec![
            (
                vec![
                    file("↑", "Documents/Garden/Orchard map.pdf", at(9, 41)),
                    file("↓", "Pictures/Ferry trip/IMG_3107.jpg", at(9, 40)),
                    file("↑", "Documents/Money/Seed budget.ods", at(9, 38)),
                    file("↓", "Documents/House/Paint colours.docx", at(9, 31)),
                    file("↓", "Pictures/Ferry trip/IMG_3106.jpg", at(9, 30)),
                ],
                (state == 1)
                    .then(|| Transfer {
                        up: true,
                        path: walk.into(),
                        percent: 35,
                        eta: None,
                        when: at(9, 41),
                    })
                    .into_iter()
                    .collect(),
            ),
            (Vec::new(), Vec::new()),
        ],
        report: Some(Report {
            state: [State::Idle, State::Syncing, State::Paused, State::Failed][state as usize],
            whole: Whole {
                busy: state == 1,
                going: state == 1,
                unsure: false,
                up,
                down,
                failed,
                failed_by: vec![failed, 0],
                runs: Vec::new(),
                left,
                secs: (state == 1).then_some(200),
                now: (left > 0).then(|| {
                    (
                        0,
                        Moving {
                            up: true,
                            path: walk.into(),
                            percent: 35,
                            eta: None,
                            at: 0,
                        },
                    )
                }),
                missed: if state == 3 {
                    vec![(0, walk.into(), Why::OnlineFull)]
                } else {
                    Vec::new()
                },
                at: at(9, 41).timestamp(),
            },
            keys: infos.iter().map(|i| i.key()).collect(),
            paused_until: if state == 2 {
                at(23, 59).timestamp()
            } else {
                0
            },
        }),
        spaces: HashMap::from([
            (
                infos[0].key(),
                space(if state == 3 { tb } else { 982 * gb }, tb),
            ),
            (infos[1].key(), space(310 * gb, tb)),
        ]),
        photos: false,
        infos,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(s: &PanelSync) -> String {
        format!(
            "{}{}{} | {} | {} | {} {} {} {}",
            s.before, s.done, s.after, s.right, s.note, s.run, s.up, s.down, s.failed
        )
    }

    #[test]
    fn the_four_states_read_as_drawn() {
        let of = |s| {
            let d = made_up(s);
            (summary(&d), said(&sync(&d)))
        };
        assert_eq!(
            of(0),
            (
                ("Up to date (09:41)".into(), 0),
                "Everything is synced | 09:41 |  | Last run 74 1,996 ".into()
            )
        );
        assert_eq!(
            of(1),
            (
                ("Syncing".into(), 1),
                "1,284 of 2,070 files | 4 min left | Now: Orchard walk.mp4, 35% | This run 46 1,238 "
                    .into()
            )
        );
        assert_eq!(
            of(2),
            (
                ("Paused until 23:59".into(), 3),
                "1,284 of 2,070 files | 786 to go | Goes on at 23:59 | This run 46 1,238 ".into()
            )
        );
        assert_eq!(
            of(3),
            (
                ("3 files did not sync".into(), 2),
                "2,067 of 2,070 files | 3 failed | Your storage is full | Last run 71 1,996 3"
                    .into()
            )
        );
        let card = sync(&made_up(3));
        assert!(card.bad && card.counting && (card.failed_part * 2070.0).round() == 3.0);
    }

    #[test]
    fn accounts_say_how_they_are_and_how_full() {
        let row = |s: i32, i: usize| {
            let a = accounts(&made_up(s)).swap_remove(i);
            format!("{} {} {} {} {}", a.initial, a.when, a.tone, a.space, a.full)
        };
        assert_eq!(row(0, 0), "P 09:41 0 982 GB of 1.0 TB false");
        assert_eq!(row(1, 0), "P Syncing 1 982 GB of 1.0 TB false");
        assert_eq!(row(1, 1), "S 09:38 0 310 GB of 1.0 TB false");
        assert_eq!(row(2, 0), "P Until 23:59 3 982 GB of 1.0 TB false");
        assert_eq!(row(3, 0), "P 3 files 2 1.0 TB of 1.0 TB true");
        // storage that isn't known (or has no limit) has no bar
        let mut d = made_up(0);
        d.spaces.remove(&d.infos[1].key());
        d.spaces.get_mut(&d.infos[0].key()).unwrap().total = 0;
        assert!(accounts(&d).iter().all(|a| a.space.is_empty()));
    }

    #[test]
    fn files_that_need_something_come_first() {
        let list = |s: i32, only| {
            files(&made_up(s), only, 200)
                .iter()
                .take(2)
                .map(|(r, f)| format!("{} / {} / {}{}", f.name, f.detail, f.missed, r.partial))
                .collect::<Vec<_>>()
        };
        let map = "Orchard map.pdf / Uploaded 09:41 · in Documents/Garden / falsefalse";
        let walk = |w: &str| format!("Orchard walk.mp4 / {w} · in Videos/2026 / falsetrue");
        assert_eq!(list(0, None)[0], map);
        assert_eq!(list(1, None), [&walk("Uploading 35%"), map]);
        assert_eq!(list(2, None), [&walk("Waiting"), map]);
        assert_eq!(
            list(3, None),
            [
                "Orchard walk.mp4 / Not synced, storage full / truetrue",
                map
            ]
        );
        // the picker is for the recent ones
        assert_eq!(list(3, Some(1)).len(), 1);
        // one both blocked and failed is there once
        let mut d = made_up(3);
        d.statuses[0].blocked = vec![core::Blocked {
            path: "Videos/2026/Orchard walk.mp4".into(),
            reason: BlockReason::Locked,
        }];
        let rows = files(&d, None, 200);
        assert_eq!(rows.iter().filter(|(_, f)| f.missed).count(), 1);
    }

    #[test]
    fn without_a_count_nothing_is_made_up() {
        for s in 0..4 {
            let mut d = made_up(s);
            d.report = None;
            let c = sync(&d);
            assert!(
                !c.counting && c.run.is_empty() && !c.before.is_empty(),
                "{s}"
            );
        }
        // a sync that has found nothing to do yet, and one between two batches
        let mut d = made_up(1);
        d.report.as_mut().unwrap().state = State::Checking;
        d.report.as_mut().unwrap().whole = Whole::default();
        assert_eq!(said(&sync(&d)), "Looking for changes |  |  |    ");
        // no time left that couldn't be told
        let mut d = made_up(1);
        d.report.as_mut().unwrap().whole.secs = None;
        assert_eq!(sync(&d).right, "");
        // and no accounts at all
        let d = Data::default();
        assert_eq!(said(&sync(&d)), "No accounts yet |  |  |    ");
        assert!(accounts(&d).is_empty() && files(&d, None, 9).is_empty());
        assert_eq!((paused_for(&d), can_pause(&d)), (-1, false));
    }

    #[test]
    fn a_problem_that_stops_an_account_is_said() {
        let mut d = made_up(1);
        d.statuses[1].phase = Phase::SignedOut;
        // the other one goes on, and its count stays
        assert_eq!(summary(&d), ("1 account needs attention".into(), 2));
        assert!(sync(&d).counting);
        let mut d = made_up(0);
        d.statuses[1].phase = Phase::SignedOut;
        let c = sync(&d);
        assert_eq!((c.before.as_str(), c.bad), ("Studio: Signed out", true));
        // one file's error in the middle of a run isn't the end of it
        let mut d = made_up(1);
        d.statuses[0].phase = Phase::Error;
        d.report.as_mut().unwrap().whole.failed = 1;
        assert_eq!(summary(&d).1, 1);
        assert_eq!(sync(&d).failed, "1");
    }

    #[test]
    fn not_everything_is_synced_while_an_account_waits() {
        let mut d = made_up(0);
        d.statuses[1].phase = Phase::Stopped;
        let c = sync(&d);
        assert!(c.before.starts_with("Studio: "), "{}", c.before);
        assert!(!c.bad);
    }

    #[test]
    fn what_cannot_be_counted_is_not() {
        let mut d = made_up(0);
        let r = d.report.as_mut().unwrap();
        (r.state, r.whole.unsure) = (State::Checking, true);
        assert_eq!(summary(&d), ("Syncing".into(), 1));
        let c = sync(&d);
        assert!(
            !c.counting && c.before == "Looking for changes",
            "{}",
            c.before
        );
    }

    #[test]
    fn trying_again_waits_for_the_run_to_end() {
        let d = made_up(3);
        assert!(files(&d, None, 9).iter().any(|(_, f)| f.can_retry));
        let mut d = made_up(3);
        for s in &mut d.statuses {
            s.phase = Phase::Syncing;
        }
        assert!(files(&d, None, 9).iter().all(|(_, f)| !f.can_retry));
    }

    #[test]
    fn the_switch_shows_the_pause() {
        let with = |secs: [i64; 2], paused: [bool; 2]| {
            let mut d = made_up(0);
            for i in 0..2 {
                let dir = d.infos[i].confdir.clone();
                let p = d.settings.prefs_mut(&dir);
                p.pause_secs = secs[i];
                p.pause_until = if paused[i] {
                    Local::now().timestamp() + 999
                } else {
                    0
                };
            }
            paused_for(&d)
        };
        let both = [true, true];
        assert_eq!(with([3600; 2], both), 1);
        assert_eq!(with([14400; 2], both), 2);
        assert_eq!(with([-1; 2], both), 3);
        // from an older version, or not the same for both
        assert_eq!(with([0; 2], both), 0);
        assert_eq!(with([3600, -1], both), 0);
        // one of two paused: the switch lets it go on; none paused
        assert_eq!(with([3600; 2], [true, false]), 1);
        assert_eq!(with([3600; 2], [false, false]), -1);
        assert_eq!(pause_code(0), -1);
    }

    #[test]
    fn numbers_and_sizes() {
        for (l, text) in [
            ("en", "1,234,567"),
            ("de", "1.234.567"),
            ("pt_BR", "1.234.567"),
            ("fr", "1\u{202f}234\u{202f}567"),
            ("ru", "1\u{a0}234\u{a0}567"),
            ("zh_CN", "1,234,567"),
        ] {
            assert_eq!(digits_in(l, 1_234_567), text);
        }
        assert_eq!(
            [999, 1000, 2070].map(|n| digits_in("en", n)),
            ["999", "1,000", "2,070"]
        );
        // four figures stay together in Spanish and Polish
        assert_eq!(digits_in("es", 2070), "2070");
        assert_eq!(digits_in("pl", 12070), "12\u{a0}070");
        let gb = 1u64 << 30;
        assert_eq!(
            [0, 5 * gb, 99 * gb + gb / 2, 310 * gb, 1024 * gb].map(size),
            ["0 B", "5.0 GB", "99.5 GB", "310 GB", "1.0 TB"]
        );
    }

    #[test]
    fn time_left() {
        assert_eq!(eta_words(30), "less than a minute left");
        assert_eq!(eta_words(80), "2 min left");
        assert_eq!(eta_words(3599), "1 h left");
        assert_eq!(eta_words(5400), "1 h 30 min left");
    }
}
