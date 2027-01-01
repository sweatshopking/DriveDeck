//! The settings window: accounts, sign-in, folders, options, activity and the resync preview.
//!
//! All slow work (systemctl, the client, Microsoft Graph) runs on worker threads via [`bg`];
//! results come back to the UI thread, where the shared [`Ctx`] lives.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use slint::{ComponentHandle, Model, ModelRc, SharedString, StandardListViewItem, VecModel};

use crate::advanced::{self, Effect, Kind};
use crate::clientinstall;
use crate::core::{self, AccountInfo, AppSettings, ClientConfig, LogEvent, Phase, Status};
use crate::graph;
use crate::localfolders;

slint::include_modules!();

/// Signing in to a Nextcloud server.
mod cloud;
use crate::service::Online;

const INTERVALS: [u32; 6] = [300, 600, 900, 1800, 3600, 7200];
const RATES_MB: [u64; 7] = [0, 1, 2, 5, 10, 25, 50];
const DEFAULT_SKIP_FILE: &str = "~*|.~*|*.tmp|*.swp|*.partial";

// ---------------------------------------------------------------- shared state

#[derive(Default)]
struct Tree {
    rows: Vec<Node>,
    /// What's inside each listed folder: online, and only on this computer
    cache: HashMap<String, Vec<localfolders::Entry>>,
    selected: BTreeSet<String>,
    original: BTreeSet<String>,
    extra_rules: Vec<String>,
    /// Folders left out inside a ticked one (sync_list "!/A/B/*"): path -> the rule as it is in the file
    excluded: BTreeMap<String, String>,
    excluded_original: BTreeSet<String>,
    /// Storages that are only connected to a Nextcloud server: a ticked folder around one doesn't count for it
    apart: BTreeSet<String>,
    sync_all_original: bool,
    root_files_original: bool,
    /// The list as it was read: Photos may add a folder to it while the window is open
    rules: Vec<String>,
    /// Said under the list once it has been read again
    said: String,
    loaded_for: Option<String>,
    generation: u64,
    loading_requests: usize,
}

#[derive(Clone)]
struct Node {
    path: String,
    name: String,
    depth: usize,
    expanded: bool,
    has_children: bool,
    loading: bool,
    size: Option<u64>,
    /// On this computer, not in OneDrive yet (ticking it uploads it)
    local_only: bool,
    /// Shared by someone else
    shared: bool,
    /// Why the client wouldn't sync it even when ticked
    blocked: Option<localfolders::Blocked>,
}

impl Node {
    fn from_entry(e: &localfolders::Entry, path: String, depth: usize) -> Self {
        Node {
            path,
            name: e.name.clone(),
            depth,
            expanded: false,
            has_children: e.has_children,
            loading: false,
            size: e.size,
            local_only: e.local_only,
            shared: e.shared,
            blocked: e.blocked,
        }
    }
}

impl Tree {
    /// The ticked and left-out folders a sync_list stands for.
    fn from_rules(rules: Vec<String>) -> Self {
        let mut t = Tree {
            rules: rules.clone(),
            ..Tree::default()
        };
        for r in rules {
            if let Some(out) = core::sync_list_exclusion(&r) {
                t.excluded.insert(out, r);
                continue;
            }
            match core::sync_list_folder(&r) {
                Some(f) if !core::patterns_of(&r).contains('*') || r.ends_with("/*") => {
                    t.selected.insert(f);
                }
                _ => t.extra_rules.push(r),
            }
        }
        t.original = t.selected.clone();
        t.excluded_original = t.excluded.keys().cloned().collect();
        // (a list that only leaves things out syncs nothing: the client wants each folder named, or all of them)
        let all = |r: &String| core::is_everything(r);
        t.sync_all_original =
            t.rules.is_empty() || t.selected.is_empty() && t.extra_rules.iter().any(all);
        t
    }

    fn invalidate_requests(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.loading_requests = 0;
        self.generation
    }

    fn begin_request(&mut self) -> u64 {
        self.loading_requests += 1;
        self.generation
    }

    fn finish_request(&mut self, generation: u64) -> Option<usize> {
        if generation != self.generation {
            return None;
        }
        self.loading_requests = self.loading_requests.saturating_sub(1);
        Some(self.loading_requests)
    }

    /// Whether `path` is in what syncs: a ticked folder at or above it, and none left out at or above it (the client lets
    /// an exclusion win over an inclusion).
    fn covered(&self, path: &str) -> bool {
        let out = |p: &str| self.excluded.contains_key(p);
        covered_in(&self.selected, out, &self.apart, path)
    }
    /// Whether a folder above `path` is ticked (so `path` comes with it)
    fn under_selected(&self, path: &str) -> bool {
        path.rsplit_once('/')
            .is_some_and(|(parent, _)| !parent.is_empty() && self.covered(parent))
            && !self.apart.contains(path)
    }
    /// Whether something inside `path` is different from `path` itself: ticked inside an unticked folder, or left out inside
    /// a ticked one. Clicking such a folder ticks all of it.
    fn partial(&self, path: &str) -> bool {
        let prefix = format!("{path}/");
        if self.covered(path) {
            self.excluded
                .range(prefix.clone()..)
                .next()
                .is_some_and(|(k, _)| k.starts_with(&prefix))
        } else {
            self.selected
                .range(prefix.clone()..)
                .next()
                .is_some_and(|k| k.starts_with(&prefix))
        }
    }

    /// Takes away every choice at or inside `path`.
    fn drop_rules_under(&mut self, path: &str) {
        let prefix = format!("{path}/");
        self.selected
            .retain(|s| s != path && !s.starts_with(&prefix));
        self.excluded
            .retain(|e, _| e != path && !e.starts_with(&prefix));
    }

    /// The nearest folder above `path` that is left out.
    fn excluded_above(&self, path: &str) -> Option<String> {
        at_and_above(path)
            .skip(1)
            .find(|p| self.excluded.contains_key(*p))
            .map(str::to_string)
    }

    /// Folders that were left out and were opened up to tick a folder inside them: their own files sync now too (the
    /// client can't leave out a folder's files while a folder inside it syncs), though some folders in them stay out.
    fn opened_up(&self) -> Vec<String> {
        self.excluded_original
            .iter()
            .filter(|f| !self.excluded.contains_key(*f) && self.covered(f) && self.partial(f))
            .cloned()
            .collect()
    }

    /// Whether the edits only add to what syncs: everything that synced before still does, and no folder is newly left
    /// out. Such a change can't make the sync engine remove or stop syncing anything (see adds_only for when it still
    /// gets a dry run first).
    fn only_adds(&self) -> bool {
        // a folder newly left out is fine only where it didn't sync anyway (ticking a folder inside a left-out one leaves
        // out its neighbours, which were out already)
        self.original.iter().all(|s| self.covered(s))
            && self
                .excluded
                .keys()
                .all(|e| self.excluded_original.contains(e) || !self.covered_before(e))
    }

    /// Whether `path` synced as loaded: a folder ticked at or above it, none left out at or above it.
    fn covered_before(&self, path: &str) -> bool {
        let out = |p: &str| self.excluded_original.contains(p);
        covered_in(&self.original, out, &self.apart, path)
    }

    /// The folders that sync now and didn't as loaded: newly ticked ones, and left-out ones ticked again.
    fn newly_added(&self) -> Vec<&str> {
        self.selected
            .iter()
            .chain(self.excluded_original.iter())
            .map(String::as_str)
            .filter(|p| self.covered(p) && !self.covered_before(p))
            .collect()
    }

    /// The sync_list this tree stands for: the client wants exclusions before inclusions.
    fn rule_lines(&self) -> Vec<String> {
        let (exclusions, other): (Vec<&String>, Vec<&String>) = self
            .extra_rules
            .iter()
            .partition(|r| r.starts_with('!') || r.starts_with('-'));
        let mut lines: Vec<String> = exclusions.into_iter().cloned().collect();
        lines.extend(self.excluded.values().cloned());
        lines.extend(self.selected.iter().map(|f| {
            // ("Photos" without a slash is a folder of that name anywhere: it stays that)
            let own =
                |r: &&String| !r.starts_with('/') && core::sync_list_folder(r).as_ref() == Some(f);
            let own = self.rules.iter().find(own).cloned();
            own.unwrap_or_else(|| core::as_rule(f))
        }));
        lines.extend(other.into_iter().cloned());
        lines
    }

    /// A click on a folder's box flips what the box shows. Unticked (also with ticked folders inside): tick all of it.
    /// Ticked (also with folders left out inside): untick all of it, which inside a ticked folder means leaving it out
    /// (the rest of that folder, and anything new in it, keeps syncing).
    fn click(&mut self, path: &str) {
        if !self.covered(path) {
            self.tick(path);
        } else {
            self.drop_rules_under(path);
            if self.covered(path) {
                self.excluded
                    .insert(path.to_string(), format!("!{}/*", core::as_rule(path)));
            }
        }
    }

    /// Whether `path` was listed as only on this computer (also when its row is folded away).
    fn local_only(&self, path: &str) -> bool {
        let Some((parent, name)) = path.rsplit_once('/') else {
            return false;
        };
        let parent = if parent.is_empty() { "/" } else { parent };
        self.rows.iter().any(|n| n.path == path && n.local_only)
            || self
                .cache
                .get(parent)
                .is_some_and(|kids| kids.iter().any(|k| k.name == name && k.local_only))
    }

    /// A click from the Folders tab: as `click`, except that a folder the client would skip anyway (`blocked`) can be
    /// unticked but not ticked, since a tick would do nothing.
    fn click_row(&mut self, path: &str, blocked: bool) {
        if blocked && !self.covered(path) {
            return;
        }
        self.click(path);
    }

    /// Whether `path` is listed as a shared folder that the client leaves out, or as something inside one.
    fn in_left_out_share(&self, path: &str) -> bool {
        let out = Some(localfolders::Blocked::SharedOff);
        self.rows.iter().any(|n| n.path == path && n.blocked == out)
    }

    fn tick(&mut self, path: &str) {
        // (what's ticked in a storage of its own syncs only for that)
        let apart = |s: &String| {
            let mut ways = at_and_above(s).take_while(|p| *p != path);
            ways.any(|p| self.apart.contains(p))
        };
        let below = format!("{path}/");
        let below = self.selected.iter().filter(|s| s.starts_with(&below));
        let keep: Vec<String> = below.filter(|s| apart(s)).cloned().collect();
        let out = self
            .excluded
            .iter()
            .filter(|(e, _)| at_and_above(e).any(|p| keep.iter().any(|k| k == p)));
        let out: Vec<(String, String)> = out.map(|(e, r)| (e.clone(), r.clone())).collect();
        self.drop_rules_under(path);
        self.selected.extend(keep);
        self.excluded.extend(out);
        // inside a folder that is left out: bring back only the way down to this one, leaving out its other neighbours
        // (when a folder's list isn't known the whole folder comes back, which is the safe side)
        while let Some(out) = self.excluded_above(path) {
            self.excluded.remove(&out);
            let mut dir = out;
            while dir != path {
                let from = if dir == "/" { 1 } else { dir.len() + 1 };
                let next =
                    path[..path[from..].find('/').map_or(path.len(), |i| from + i)].to_string();
                let Some(kids) = self.cache.get(&dir) else {
                    break;
                };
                let leave: Vec<String> = kids
                    .iter()
                    .map(|k| join_path(&dir, &k.name))
                    .filter(|child| *child != next)
                    .collect();
                for child in leave {
                    let rule = format!("!{}/*", core::as_rule(&child));
                    self.excluded.insert(child, rule);
                }
                dir = next;
            }
        }
        if !self.covered(path) {
            self.selected.insert(path.to_string());
        }
    }
}

/// Whether `path` is in what syncs with these ticked and left-out folders: one ticked at or above it, none left out
/// at or above it. (With a storage of its own in between, only what's ticked in there counts.)
fn covered_in(
    selected: &BTreeSet<String>,
    excluded: impl Fn(&str) -> bool,
    apart: &BTreeSet<String>,
    path: &str,
) -> bool {
    let (mut in_list, mut inside) = (false, true);
    for p in at_and_above(path) {
        if excluded(p) {
            return false;
        }
        in_list |= inside && selected.contains(p);
        inside &= !apart.contains(p);
    }
    in_list
}

/// `path`, then each folder above it, down to the top-level one ("/A/B/C", "/A/B", "/A").
fn at_and_above(path: &str) -> impl Iterator<Item = &str> {
    let mut next = Some(path);
    std::iter::from_fn(move || {
        let now = next?;
        next = match now.rfind('/') {
            Some(i) if i > 0 => Some(&now[..i]),
            _ => None,
        };
        Some(now)
    })
}

fn join_path(dir: &str, name: &str) -> String {
    if dir == "/" {
        format!("/{name}")
    } else {
        format!("{dir}/{name}")
    }
}

struct SignIn {
    key: String,
    confdir: PathBuf,
    unit: Option<String>,
    child: Child,
    stdin: Option<ChildStdin>,
    out: Arc<Mutex<String>>,
    readers: Vec<std::thread::JoinHandle<()>>,
    /// polls since the client exited, while the last of its output comes in
    exited_polls: u32,
    url: Option<String>,
    url_file: Option<PathBuf>,
    enable_after: bool,
    was_active: bool,
    finished: bool,
    _busy: core::BusyMarker,
}

struct Preview {
    key: String,
    title: String,
    unit: Option<String>,
    was_active: bool,
    snapshot: Vec<(PathBuf, Option<Vec<u8>>)>,
    out: Arc<Mutex<PreviewLog>>,
    cancelled: Arc<AtomicBool>,
    running: bool,
    folders_changed: bool,
    mode: PreviewMode,
    note: String,
    _busy: core::BusyMarker,
}

pub(crate) struct Snapshot {
    pub(crate) settings: AppSettings,
    pub(crate) infos: Vec<AccountInfo>,
    pub(crate) statuses: Vec<Status>,
    /// Where each account's folder is now, if its drive has a new place
    pub(crate) moved: Vec<Option<PathBuf>>,
}

struct Ctx {
    win: slint::Weak<AppWindow>,
    settings: AppSettings,
    accounts: Vec<AccountInfo>,
    statuses: Vec<Status>,
    moved: Vec<Option<PathBuf>>,
    current: Option<String>, // config dir of the open account
    tree: Tree,
    tokens: HashMap<String, Online>,
    activity: Vec<String>,
    libraries: Vec<graph::Library>,
    signin: Option<SignIn>,
    signin_starting: Option<Arc<AtomicBool>>,
    /// Signing in to a Nextcloud server, in place of `signin`.
    cloud: Option<cloud::Asking>,
    preview_starting: Option<Arc<AtomicBool>>,
    preview: Option<Preview>,
    /// What the client's installer has printed so far, while it runs.
    install_out: Option<Arc<Mutex<String>>>,
    /// The client's package source is still the previous system version's: the next
    /// "Update it for me" switches it (the confirmation says so first).
    switch_source: bool,
    /// "Not now" on the offer to update the client: don't offer again while the window is open.
    update_dismissed: bool,
    refreshing: bool,
    /// asked for again while one was running, so that one may be out of date
    refresh_again: bool,
    /// The user closed the window while a dry run was still stopping; close once it has.
    close_when_idle: bool,
    preview_finishing: bool,
    rows: Rc<VecModel<FolderRow>>,
    /// The folder backup waiting for the user to confirm it
    backup_ask: Option<BackupAsk>,
    /// What each row of the Status tab's backup card stands for, in order
    backup_items: Vec<BackupItem>,
    /// Conflicting copies found in the open account's folder
    conflicts: Vec<crate::conflict::Conflict>,
    /// How much the open account holds online, once its quota has loaded
    quota_used: Option<u64>,
}

/// A row of the backup card.
#[derive(Clone)]
enum BackupItem {
    /// One of the desktop's own folders ("DOCUMENTS"...)
    Known(&'static str),
    /// A folder the user chose, backed up to this account (its key)
    Custom(String),
    /// A folder in the home folder that could be backed up
    Candidate(PathBuf),
}

enum BackupAsk {
    Start(AccountInfo, crate::backup::Plan),
    Stop(AccountInfo, String),
}

type Shared = Rc<RefCell<Ctx>>;

thread_local! {
    static CTX: RefCell<Option<Shared>> = const { RefCell::new(None) };
}

fn with_ctx(f: impl FnOnce(&Shared)) {
    let ctx = CTX.with(|c| c.borrow().clone());
    if let Some(c) = ctx {
        f(&c);
    }
}

/// Runs `work` on a worker thread, then `done` back on the UI thread.
fn bg<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&Shared, T) + Send + 'static,
) {
    std::thread::spawn(move || {
        let r = work();
        let _ = slint::invoke_from_event_loop(move || with_ctx(|c| done(c, r)));
    });
}

impl Ctx {
    fn ui(&self) -> AppWindow {
        self.win.upgrade().expect("window gone")
    }
    fn account(&self, key: &str) -> Option<&AccountInfo> {
        self.accounts.iter().find(|a| a.key() == key)
    }
    fn current_account(&self) -> Option<AccountInfo> {
        self.current
            .as_deref()
            .and_then(|k| self.account(k))
            .cloned()
    }
    fn token(&self, key: &str) -> Option<Online> {
        self.tokens.get(key).filter(|t| t.fresh()).cloned()
    }
}

/// The open account. A function rather than `ctx.borrow().current_account()` inline so the borrow
/// ends here: inside `if let` a temporary borrow would otherwise last for the whole block.
fn current(ctx: &Shared) -> Option<AccountInfo> {
    ctx.borrow().current_account()
}

fn online(acc: &AccountInfo, cached: Option<Online>) -> Result<Online, String> {
    cached.map_or_else(|| Online::of(acc), Ok)
}

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

// ---------------------------------------------------------------- status refresh

struct LogState {
    phase: Phase,
    last_complete: Option<chrono::DateTime<Local>>,
    last_error: Option<String>,
    blocked: Vec<core::Blocked>,
    big_delete: Option<core::BigDelete>,
}

fn log_state(unit: Option<&str>) -> LogState {
    let Some(unit) = unit else {
        return LogState {
            phase: Phase::Unknown,
            last_complete: None,
            last_error: None,
            blocked: Vec::new(),
            big_delete: None,
        };
    };
    let (mut phase, mut last, mut err) = (Phase::Unknown, None, None);
    let mut run_error = false;
    let mut files_left = None;
    for line in core::journal_status_lines(unit) {
        let Some((when, msg)) = core::split_journal_line(&line) else {
            continue;
        };
        match core::parse_log(msg) {
            Some(LogEvent::Syncing) => {
                phase = Phase::Syncing;
                run_error = false;
                files_left = None;
            }
            Some(LogEvent::Complete) => {
                phase = Phase::UpToDate;
                last = Some(when);
                err = None;
            }
            Some(LogEvent::Partial) => {
                phase = Phase::Error;
                if !run_error {
                    err = Some(crate::tr!("Some files didn't sync"));
                }
                files_left = Some(when);
            }
            Some(LogEvent::Error(e)) => {
                phase = Phase::Error;
                run_error = true;
                files_left = None;
                err = Some(e);
            }
            Some(LogEvent::Offline(e)) => {
                phase = Phase::Offline;
                if !e.is_empty() {
                    err = Some(e);
                }
            }
            Some(LogEvent::Reachable) if phase == Phase::Offline => {
                phase = Phase::Syncing;
                err = None;
            }
            Some(LogEvent::Signal) if phase == Phase::Offline => {
                phase = Phase::UpToDate;
                err = None;
            }
            Some(LogEvent::NeedsResync) => phase = Phase::NeedsResync,
            Some(LogEvent::BigDelete) => phase = Phase::BigDelete,
            // a new run checks again; until it says otherwise, the old big delete no longer applies
            Some(LogEvent::ClientStart) if phase == Phase::BigDelete => phase = Phase::Unknown,
            Some(LogEvent::NeedsLogin) => {
                phase = Phase::SignedOut;
                err = Some(crate::tr!("Microsoft needs you to sign in again."));
            }
            Some(LogEvent::NewCertificate) => {
                phase = Phase::SignedOut;
                err = Some(drivedeck_core::trust::Odd::Another.words());
            }
            _ => {}
        }
    }
    // as the tray has it: nothing is wrong when they're only open elsewhere, or view-only
    if phase == Phase::Error && files_left.is_some() && core::only_told_files_left(unit) {
        (phase, last, err) = (Phase::UpToDate, files_left, None);
    }
    LogState {
        phase,
        last_complete: last,
        last_error: err,
        blocked: core::blocked_files(unit),
        big_delete: (phase == Phase::BigDelete).then(|| core::big_delete(unit)),
    }
}

pub(crate) fn take_snapshot() -> Snapshot {
    // Refresh desktop power and network state here, off the UI event loop. Status text is then
    // rendered from the cached answer without waiting on D-Bus.
    let _ = core::device_hold();
    let settings = AppSettings::load();
    let (infos, mut unit_states) = core::discover_with_states(&settings);
    let stalls = core::read_stalls();
    let statuses = infos
        .iter()
        .map(|i| {
            let unit = i
                .unit
                .as_deref()
                .map(|u| core::cached_unit_state(&mut unit_states, u, core::unit_state))
                .unwrap_or_default();
            let resyncing = core::resync_running(&i.confdir); // (today's job name or 1.7.6's)
            let log = log_state(i.unit.as_deref());
            let prefs = settings.prefs(&i.confdir);
            let stalled_since = stalls.get(&i.confdir).copied();
            Status {
                phase: core::with_stall(
                    core::compose_phase(i, &prefs, &unit, resyncing, log.phase),
                    stalled_since,
                ),
                last_complete: log.last_complete,
                stalled_since,
                last_error: log.last_error,
                blocked: log.blocked,
                big_delete: log.big_delete,
                unit,
            }
        })
        .collect();
    let moved = infos.iter().map(core::moved_folder).collect();
    Snapshot {
        settings,
        infos,
        statuses,
        moved,
    }
}

pub(crate) fn tone(s: &Status) -> i32 {
    match s.phase {
        // the account is fine, but a file the user changed isn't online
        Phase::UpToDate if s.unsynced_changes() > 0 => 2,
        Phase::UpToDate => 0,
        Phase::Syncing | Phase::Resyncing | Phase::Unknown => 1,
        Phase::Error
        | Phase::NeedsResync
        | Phase::SignedOut
        | Phase::BigDelete
        | Phase::Stalled => 2,
        // waiting for the network: nothing wrong with the account, nothing moving either
        Phase::Off | Phase::Stopped | Phase::Paused | Phase::Offline | Phase::NoDrive => 3,
    }
}

fn refresh(ctx: &Shared) {
    if !interrupted_preview_pending() {
        release_recovery_pins(); // (put right meanwhile, by the tray: our hold goes too)
    }
    // demo screenshots fill the window with made-up data that live refreshes would overwrite
    #[cfg(feature = "test-driver")]
    if std::env::var_os("LODG_DEMO").is_some() {
        return;
    }
    let mut c = ctx.borrow_mut();
    if c.refreshing {
        // what's being read now may already be out of date (an account was just added, say)
        c.refresh_again = true;
        return;
    }
    c.refreshing = true;
    drop(c);
    read_and_apply_snapshot();
}

/// The timer's regular refresh. Unlike a refresh after a change, it doesn't ask for the one
/// being read to be read again: on a slow computer every read would be thrown away, and the
/// window would stop updating.
fn refresh_tick(ctx: &Shared) {
    let visible = ctx.borrow().ui().window().is_visible();
    if refresh_due(visible, ctx.borrow().refreshing) {
        refresh(ctx);
    }
    if visible {
        cloud::tailscale(ctx);
    }
}

fn refresh_due(visible: bool, refreshing: bool) -> bool {
    visible && !refreshing
}

fn read_and_apply_snapshot() {
    bg(take_snapshot, |ctx, snap| {
        if std::mem::take(&mut ctx.borrow_mut().refresh_again) {
            // something changed while this was being read: read again rather than show it
            read_and_apply_snapshot();
            return;
        }
        ctx.borrow_mut().refreshing = false;
        apply_snapshot(ctx, snap);
    });
}

// ---------------------------------------------------------------- look

/// What the window's look depends on, read off the desktop.
#[derive(Clone, Copy, Debug, Default)]
struct Look {
    appearance: crate::dbus::Appearance,
    /// the desktop blurs what's behind see-through windows
    blurs: bool,
}

static LOOK: Mutex<Look> = Mutex::new(Look {
    appearance: crate::dbus::Appearance {
        dark: None,
        high_contrast: false,
        reduce_motion: false,
    },
    blurs: false,
});
static GLASS: AtomicBool = AtomicBool::new(false);
static BLUR_SENT: AtomicBool = AtomicBool::new(false);
/// the desktop has told us of a change since the window opened (see read_look)
static APPEARANCE_CHANGED: AtomicBool = AtomicBool::new(false);

/// Call before the window hides. On Wayland hiding destroys the window and showing makes a new
/// one, so its blur is dropped now and asked for again once the new one exists.
fn window_hiding() {
    crate::glass::forget();
    BLUR_SENT.store(false, Ordering::Relaxed);
}

/// Reads the desktop's settings, waiting at most `wait` (the window is opening meanwhile). An
/// answer that comes later (the desktop's settings service can be slow to start) is applied
/// to `ui` when it arrives.
fn read_look(ui: &AppWindow, wait: Duration) -> Look {
    // None while waiting; Some(None) once the wait is over and the answer should go to the window
    let shared = Arc::new((Mutex::new(None::<Option<Look>>), std::sync::Condvar::new()));
    let theirs = shared.clone();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let look = Look {
            appearance: crate::dbus::appearance(),
            blurs: crate::glass::desktop_blurs(),
        };
        let (slot, ready) = &*theirs;
        let mut slot = slot.lock().unwrap();
        if slot.is_some() {
            drop(slot);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    // a change the desktop reported meanwhile is newer than this answer
                    let look = if APPEARANCE_CHANGED.load(Ordering::Relaxed) {
                        Look {
                            blurs: look.blurs,
                            ..*LOOK.lock().unwrap()
                        }
                    } else {
                        look
                    };
                    apply_look(&ui, AppSettings::load().glass, look);
                }
            });
        } else {
            *slot = Some(Some(look));
            ready.notify_one();
        }
    });
    let (slot, ready) = &*shared;
    let (mut slot, _) = ready
        .wait_timeout_while(slot.lock().unwrap(), wait, |s| s.is_none())
        .unwrap();
    // takes the answer, or marks the wait over so a late one goes to the window
    slot.replace(None).flatten().unwrap_or_default()
}

/// Whether the window is see-through: as set, or by default wherever the desktop blurs what's
/// behind it and hasn't asked for high contrast. Without the blur, glass just looks washed out.
fn glass_wanted(setting: Option<bool>, look: Look) -> bool {
    setting.unwrap_or(look.blurs && !look.appearance.high_contrast)
}

fn glass_note(setting: Option<bool>, look: Look) -> String {
    match setting {
        None if glass_wanted(None, look) => {
            crate::tr!(
                "Glass is on: your desktop blurs what's behind windows, so the window is see-through."
            )
        }
        None if look.appearance.high_contrast => {
            crate::tr!("Glass is off because your desktop asks for high contrast.")
        }
        None => {
            crate::tr!(
                "Glass is off: your desktop doesn't blur what's behind windows, so the window stays solid and easy to read. If yours does (Hyprland with blur switched on, for example), choose On."
            )
        }
        Some(true) => {
            crate::tr!(
                "Always see-through. If the window looks washed out, your desktop doesn't blur behind it: choose Automatic."
            )
        }
        Some(false) => crate::tr!("Always solid."),
    }
}

fn apply_look(ui: &AppWindow, setting: Option<bool>, look: Look) {
    *LOOK.lock().unwrap() = look;
    if let Some(dark) = look.appearance.dark {
        ui.set_dark(dark);
    }
    let theme = ui.global::<Theme>();
    theme.set_contrast(look.appearance.high_contrast);
    theme.set_reduce_motion(look.appearance.reduce_motion);
    let glass = glass_wanted(setting, look);
    theme.set_glass(glass);
    GLASS.store(glass, Ordering::Relaxed);
    {
        use slint::winit_030::WinitWindowAccessor;
        ui.window()
            .with_winit_window(|w| crate::glass::set(w, glass));
    }
    ui.set_app_glass(match setting {
        None => 0,
        Some(true) => 1,
        Some(false) => 2,
    });
    ui.set_app_glass_note(ss(glass_note(setting, look)));
}

/// The colour of the icon in the app menu, in App settings.
fn show_icon_colour(ui: &AppWindow, chosen: Option<&str>) {
    ui.set_app_icon_colour(crate::share::menu_colour(chosen) as i32);
}

/// What App settings offers for the size of the interface.
fn show_sizes(ui: &AppWindow, size: Option<u32>) {
    let sizes = crate::scale::offered(ui.window(), size);
    let names = sizes.iter().map(|s| ss(format!("{s}%")));
    let names: Vec<_> = std::iter::once(ss(crate::tr!("Automatic")))
        .chain(names)
        .collect();
    let at = size.and_then(|s| sizes.iter().position(|o| *o == s));
    ui.set_app_sizes(ModelRc::new(VecModel::from(names)));
    ui.set_app_size(at.map_or(0, |i| i as i32 + 1));
}

/// The letter on an account's badge: the first letter or digit of its name, as a capital.
pub fn initial(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".into())
}

fn apply_snapshot(ctx: &Shared, snap: Snapshot) {
    // a service that keeps restarting into big-delete protection is stopped while it waits to
    // restart (the tray does this too, but it may not be running). A run that just started is
    // left alone: its log may not have caught up yet, and the user may have fixed things.
    for (a, s) in snap.infos.iter().zip(&snap.statuses) {
        if s.phase == Phase::BigDelete
            && s.unit.retrying
            && let Some(u) = &a.unit
        {
            core::hold_for_big_delete(u);
        }
    }
    let mut c = ctx.borrow_mut();
    c.settings = snap.settings;
    c.accounts = snap.infos;
    c.statuses = snap.statuses;
    c.moved = snap.moved;
    let ui = c.ui();
    let rows: Vec<AccountRow> = c
        .accounts
        .iter()
        .zip(&c.statuses)
        .map(|(a, s)| AccountRow {
            name: ss(&a.name),
            initial: ss(initial(&a.name)),
            kind: ss(a.kind_label()),
            status: ss(s.text(&c.settings.prefs(&a.confdir))),
            tone: tone(s),
        })
        .collect();
    ui.set_accounts(ModelRc::new(VecModel::from(rows)));
    // keep the selection on the same account even if the list order changed
    match c.current.clone() {
        Some(k) => match c.accounts.iter().position(|a| a.key() == k) {
            Some(i) => {
                ui.set_current(i as i32);
                show_status(&c, i);
            }
            None => {
                c.current = None;
                ui.set_current(-1);
            }
        },
        None if ui.get_current() >= 0 => ui.set_current(-1),
        None => {}
    }
}

/// For the windows' own texts.
pub fn words_of(text: SharedString, nextcloud: bool) -> SharedString {
    match nextcloud {
        true => core::about_nextcloud(&text).into(),
        false => text,
    }
}

fn show_status(c: &Ctx, i: usize) {
    let (a, s) = (&c.accounts[i], &c.statuses[i]);
    let prefs = c.settings.prefs(&a.confdir);
    let ui = c.ui();
    ui.set_s_kind(ss(a.kind_label()));
    ui.set_s_folder(ss(a.sync_dir.to_string_lossy()));
    ui.set_mv_from(ss(core::a_name(&a.sync_dir.to_string_lossy())));
    ui.set_s_personal(a.kind == "personal");
    ui.global::<Words>().set_nextcloud(a.is_nextcloud());
    ui.set_s_status(ss(s.text(&prefs)));
    ui.set_f_resync_needed(needs_resync(c));
    ui.set_s_tone(tone(s));
    ui.set_s_last(ss(s
        .last_complete
        .map(core::short_time)
        .unwrap_or_else(|| "—".into())));
    let err = match s.phase {
        Phase::Error => s.last_error.clone().unwrap_or_else(|| {
            crate::tr!("The sync service stopped with an error. Try \"Sync now\".")
        }),
        Phase::NeedsResync => crate::tr!(
            "The sync engine needs a full resync before it can continue. Open the Folders tab and press \"Apply changes…\", or turn on \"Allow full resyncs\" in Options and save."
        ),
        Phase::SignedOut
            if a.signed_in && s.last_error == Some(drivedeck_core::trust::Odd::Another.words()) =>
        {
            drivedeck_core::trust::Odd::Another.words()
        }
        Phase::SignedOut if a.signed_in && a.is_nextcloud() => crate::tr!(
            "The server no longer accepts the saved sign-in (this happens after a password change, or when it's taken off the server's list of devices). Sign in again to continue."
        ),
        Phase::SignedOut if a.signed_in => crate::tr!(
            "Microsoft no longer accepts the saved sign-in (this happens after a password change, or when access is revoked). Sign in again to continue."
        ),
        Phase::BigDelete => core::big_delete_text(&s.big_delete.clone().unwrap_or_default()),
        Phase::Stalled => crate::tr!(
            "The sync engine is running but has stopped making progress, so changes aren't syncing. Press \"Sync now\" to restart it. If this keeps happening, check your network connection."
        ),
        _ => String::new(),
    };
    let blocked = core::blocked_text(&s.blocked);
    let err = match (err.is_empty(), blocked.is_empty()) {
        (_, true) => err,
        (true, false) => blocked,
        (false, false) => format!("{err}\n{blocked}"),
    };
    ui.set_s_error(ss(err));
    ui.set_s_signed_in(a.signed_in && s.phase != Phase::SignedOut);
    ui.set_s_bg_enabled(s.unit.enabled);
    ui.set_s_big_delete(s.phase == Phase::BigDelete);
    ui.set_s_big_delete_here(s.big_delete.as_ref().is_some_and(|b| b.here));
    ui.set_s_drive_moved(ss(match c.moved.get(i) {
        Some(Some(p)) => crate::tr!(
            "The drive with your OneDrive folder has a new location, so syncing is waiting. Your folder is here now: {}",
            core::a_name(&p.display().to_string())
        ),
        _ => String::new(),
    }));
    ui.set_s_allow_resync(prefs.allow_resync.unwrap_or(true));
}

// ---------------------------------------------------------------- selecting an account

fn select(ctx: &Shared, i: i32) {
    let ui = ctx.borrow().ui();
    ui.set_current(i);
    ui.set_s_msg(ss(""));
    if i < 0 {
        ctx.borrow_mut().current = None;
        if i == -1 {
            prepare_add_page(ctx);
        } else {
            prepare_app_page(ctx);
        }
        return;
    }
    let Some(acc) = ctx.borrow().accounts.get(i as usize).cloned() else {
        return;
    };
    {
        let mut c = ctx.borrow_mut();
        c.current = Some(acc.key());
        c.quota_used = None;
    }
    ui.set_s_name(ss(&acc.name));
    ui.set_s_quota(ss(""));
    ui.set_s_owner(ss(""));
    show_status(&ctx.borrow(), i as usize);
    load_options(ctx, &acc);
    load_backups(ctx, &acc);
    load_conflicts(ctx, &acc);
    load_folder_notes(ctx, &acc);
    load_folders(ctx, &acc, false);
    load_activity(ctx, &acc);
    load_quota(ctx, &acc);
}

/// The open account, from an already borrowed context
fn current_ctx(c: &Ctx) -> Option<AccountInfo> {
    let key = c.current.as_deref()?;
    c.accounts.iter().find(|a| a.key() == key).cloned()
}

/// The line about folders found on this computer that aren't in OneDrive yet (among those listed so
/// far), or "" when there are none.
fn local_note(t: &Tree, sync_all: bool) -> String {
    let found: Vec<&Node> = t
        .rows
        .iter()
        .filter(|n| n.local_only && n.blocked.is_none())
        .collect();
    if found.is_empty() {
        return String::new();
    }
    if sync_all {
        return crate::tr!(
            "1 folder on this computer isn't in OneDrive yet. With \"Sync everything\" on it uploads at the next sync."
                | "{n} folders on this computer aren't in OneDrive yet. With \"Sync everything\" on they upload at the next sync."
                    % found.len()
        );
    }
    let waiting = found.iter().filter(|n| !t.covered(&n.path)).count();
    if waiting == 0 {
        return String::new();
    }
    crate::tr!(
        "1 folder on this computer isn't in OneDrive yet (marked \"only on this computer\"). Tick it to upload it, then press \"Apply changes…\"."
            | "{n} folders on this computer aren't in OneDrive yet (marked \"only on this computer\"). Tick the ones to upload, then press \"Apply changes…\"."
                % waiting
    )
}

/// What newly ticked folders add up to, against the free space where they'll go. Only the
/// top of each new choice counts (a ticked folder inside another is already in it); folders
/// whose size isn't known yet make it "at least". Turning on "Sync everything" counts the whole
/// account. Returns the line to show and whether it won't fit.
fn space_note(
    t: &Tree,
    sync_all: bool,
    quota_used: Option<u64>,
    sync_dir: &Path,
) -> (String, bool) {
    let (new, unknown) = if sync_all {
        if t.sync_all_original {
            return (String::new(), false);
        }
        match quota_used {
            Some(used) => (used, false),
            None => return (String::new(), false),
        }
    } else {
        let size_of = |path: &str| t.rows.iter().find(|n| n.path == path).and_then(|n| n.size);
        let fresh: Vec<&String> = t
            .selected
            .iter()
            .filter(|p| !t.original.contains(*p) && !t.under_selected(p))
            // a folder only on this computer uploads; nothing comes down
            .filter(|p| !t.local_only(p))
            .collect();
        if fresh.is_empty() {
            return (String::new(), false);
        }
        let sizes: Vec<Option<u64>> = fresh.iter().map(|p| size_of(p)).collect();
        (
            sizes.iter().flatten().sum(),
            sizes.iter().any(|s| s.is_none()),
        )
    };
    let Some(free) = core::free_space(sync_dir) else {
        return (String::new(), false);
    };
    let (what, comes) = if sync_all {
        (
            crate::tr!("Everything in this account"),
            crate::tr!("comes"),
        )
    } else {
        (crate::tr!("Newly ticked folders"), crate::tr!("come"))
    };
    let amount = if unknown {
        crate::tr!("at least {}", graph::human_size(new))
    } else {
        graph::human_size(new)
    };
    if new > free {
        (
            crate::tr!(
                "{} {} to {}, more than the {} free on this drive. Some files won't fit; free up space or tick less.",
                what,
                comes,
                amount,
                graph::human_size(free)
            ),
            true,
        )
    } else {
        (
            crate::tr!(
                "{}: {}. Free on this drive: {}.",
                what,
                amount,
                graph::human_size(free)
            ),
            false,
        )
    }
}

fn load_quota(ctx: &Shared, acc: &AccountInfo) {
    if !acc.signed_in {
        return;
    }
    let (key, acc) = (acc.key(), acc.clone());
    let cached = ctx.borrow().token(&key);
    let needs_kind = acc.kind.is_empty();
    bg(
        move || {
            let t = online(&acc, cached)?;
            let q = t.quota()?;
            let kind = if needs_kind { t.kind().ok() } else { None };
            Ok::<_, String>((t, q, kind))
        },
        move |ctx, r| {
            let mut c = ctx.borrow_mut();
            match r {
                Ok((t, q, kind)) => {
                    c.tokens.insert(key.clone(), t);
                    if let Some(k) = kind
                        && let Some(a) = c.account(&key)
                    {
                        let confdir = a.confdir.clone();
                        if let Ok(s) = AppSettings::update(|s| s.prefs_mut(&confdir).kind = Some(k))
                        {
                            c.settings = s;
                        }
                    }
                    if c.current.as_deref() != Some(key.as_str()) {
                        return;
                    }
                    let ui = c.ui();
                    if q.total > 0 {
                        ui.set_s_quota(ss(crate::tr!(
                            "{} of {} used",
                            graph::human_size(q.used),
                            graph::human_size(q.total)
                        )));
                        ui.set_s_quota_frac((q.used as f64 / q.total as f64) as f32);
                        c.quota_used = Some(q.used);
                    } else if q.used > 0 {
                        // SharePoint libraries often report usage without a total
                        ui.set_s_quota(ss(crate::tr!("{} used", graph::human_size(q.used))));
                        ui.set_s_quota_frac(0.0);
                    }
                    ui.set_s_owner(ss(q.owner));
                }
                Err(e) => {
                    if c.current.as_deref() == Some(key.as_str()) {
                        c.ui().set_s_msg(ss(e));
                    }
                }
            }
        },
    );
}

// ---------------------------------------------------------------- options tab

/// The `INTERVALS` entry shown for the account's `monitor_interval`: the nearest one up.
fn interval_choice(cfg: &ClientConfig) -> usize {
    let interval: u32 = cfg
        .get("monitor_interval")
        .and_then(|v| v.parse().ok())
        .unwrap_or(300);
    INTERVALS
        .iter()
        .position(|v| *v >= interval)
        .unwrap_or(INTERVALS.len() - 1)
}

/// The `RATES_MB` entry shown for the account's `rate_limit`: the nearest one up.
fn rate_choice(cfg: &ClientConfig) -> usize {
    let rate: u64 = cfg
        .get("rate_limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    if rate == 0 {
        0
    } else {
        RATES_MB
            .iter()
            .position(|m| *m * 1_048_576 >= rate)
            .unwrap_or(RATES_MB.len() - 1)
    }
}

fn load_options(ctx: &Shared, acc: &AccountInfo) {
    let c = ctx.borrow();
    let ui = c.ui();
    let cfg = ClientConfig::load(&acc.confdir);
    let prefs = c.settings.prefs(&acc.confdir);
    ui.set_o_interval(interval_choice(&cfg) as i32);
    ui.set_o_rate(rate_choice(&cfg) as i32);
    ui.set_o_sched_on(prefs.schedule.enabled);
    ui.set_o_from(ss(if prefs.schedule.from.is_empty() {
        "23:00"
    } else {
        &prefs.schedule.from
    }));
    ui.set_o_to(ss(if prefs.schedule.to.is_empty() {
        "07:00"
    } else {
        &prefs.schedule.to
    }));
    let recycle = cfg.get_bool("use_recycle_bin");
    ui.set_o_recycle(recycle);
    ui.set_o_recycle_offered(
        recycle || core::client_knows("use_recycle_bin", core::client_numbers_cached()),
    );
    ui.set_o_notify(!cfg.get_bool("disable_notifications"));
    ui.set_o_skip_hidden(cfg.get_bool("skip_dotfiles"));
    ui.set_o_skip_files(ss(cfg
        .get("skip_file")
        .unwrap_or_else(|| DEFAULT_SKIP_FILE.into())));
    ui.set_o_allow_resync(prefs.allow_resync.unwrap_or(true));
    ui.set_o_direction(if cfg.get_bool("download_only") {
        1
    } else if cfg.get_bool("upload_only") {
        2
    } else {
        0
    });
    ui.set_o_push(match drivedeck_sync::push::Is::of(&acc.confdir) {
        Some(drivedeck_sync::push::Is::Here) => 1,
        Some(drivedeck_sync::push::Is::Missing) => 2,
        Some(drivedeck_sync::push::Is::Silent) => 3,
        None => 0,
    });
    ui.set_o_cleanup(cfg.get_bool("cleanup_local_files"));
    ui.set_o_keep_online(cfg.get_bool("no_remote_delete"));
    ui.set_o_skip_dirs(ss(cfg.get_joined("skip_dir").unwrap_or_default()));
    ui.set_o_skip_symlinks(cfg.get_bool("skip_symlinks"));
    ui.set_o_nosync(cfg.get_bool("check_nosync"));
    // OneDrive for work or school only (not personal, and not a SharePoint library)
    ui.set_o_is_business(acc.kind == "business");
    ui.set_o_shared(cfg.get_bool("sync_business_shared_items"));
    ui.set_o_ipv4(cfg.get("ip_protocol_version").as_deref() == Some("1"));
    ui.set_o_big_delete(ss(advanced::current(&advanced::BIG_DELETE, &cfg)));
    ui.set_o_adv(ModelRc::new(VecModel::from(adv_rows(acc, &cfg))));
    ui.set_o_adv_groups(ModelRc::new(VecModel::from(adv_groups(acc))));
    ui.set_o_adv_tab(0);
    ui.set_o_adv_query(ss(""));
    ui.set_o_adv_any_match(true);
    ui.set_o_msg(ss(""));
}

thread_local! {
    /// The advanced options shown now, and for which account: fixed when its options load, so the rows,
    /// the search and saving all go by the same list even if the client changes meanwhile
    static ADV_SHOWN: std::cell::RefCell<(String, Vec<&'static advanced::Spec>)> =
        const { std::cell::RefCell::new((String::new(), Vec::new())) };
}

/// The advanced options for an account, worked out again (when its options load)
fn adv_specs_fresh(acc: &AccountInfo) -> Vec<&'static advanced::Spec> {
    // an option the installed client doesn't know would stop it from starting: not offered. (The version
    // asked at start, off this thread; until then the newer options wait.)
    let client = core::client_numbers_cached();
    let specs: Vec<&'static advanced::Spec> = advanced::SPECS
        .iter()
        .filter(|s| {
            advanced::applies(s, &acc.kind)
                && (acc.is_nextcloud() || core::client_knows(s.key, client))
        })
        .collect();
    ADV_SHOWN.with(|a| *a.borrow_mut() = (acc.key(), specs.clone()));
    specs
}

/// The advanced options shown for an account: those that apply to its kind and its client.
fn adv_specs(acc: &AccountInfo) -> Vec<&'static advanced::Spec> {
    let shown = ADV_SHOWN.with(|a| {
        let a = a.borrow();
        (a.0 == acc.key()).then(|| a.1.clone())
    });
    shown.unwrap_or_else(|| adv_specs_fresh(acc))
}

fn adv_rows(acc: &AccountInfo, cfg: &ClientConfig) -> Vec<AdvRow> {
    let specs = adv_specs_fresh(acc);
    specs
        .iter()
        .map(|s| {
            let value = advanced::current(s, cfg);
            let (kind, unit, placeholder, mut choices, choice, default_choice) = match &s.kind {
                Kind::Bool => (0, "", "", Vec::new(), 0, 0),
                Kind::Number { unit, .. } => (1, *unit, s.default, Vec::new(), 0, 0),
                Kind::Text { placeholder, .. } => (2, "", *placeholder, Vec::new(), 0, 0),
                Kind::Choice(list) => (
                    3,
                    "",
                    "",
                    list.iter()
                        .map(|(_, words)| ss(crate::tr!(*words)))
                        .collect(),
                    list.iter()
                        .position(|(v, _)| *v == value)
                        .unwrap_or(list.len()),
                    list.iter().position(|(v, _)| *v == s.default).unwrap_or(0),
                ),
            };
            // a value set by hand that isn't one of the choices stays selectable (and unchanged)
            if kind == 3 && choice == choices.len() {
                choices.push(ss(crate::tr!("{} (set by hand)", value)));
            }
            let is_text = kind == 1 || kind == 2;
            AdvRow {
                group: ss(crate::tr!(s.group)),
                label: ss(crate::tr!(s.label)),
                hint: ss(crate::tr!(s.hint)),
                kind,
                checked: kind == 0 && value == "true",
                text: ss(if is_text { value.as_str() } else { "" }),
                unit: ss(crate::tr!(unit)),
                placeholder: ss(placeholder),
                choices: ModelRc::new(VecModel::from(choices)),
                choice: choice as i32,
                default_checked: false,
                default_text: ss(if is_text { s.default } else { "" }),
                default_choice: default_choice as i32,
                risky: s.risky,
                effect: match s.effect {
                    Effect::Restart => 0,
                    Effect::Resync => 1,
                    Effect::SignIn => 2,
                },
                needs: match s.needs {
                    None => -1,
                    Some("use_recycle_bin") => -2,
                    Some(k) => specs
                        .iter()
                        .position(|o| o.key == k)
                        .map_or(-1, |i| i as i32),
                },
                matched: true,
                error: ss(""),
            }
        })
        .collect()
}

/// The advanced groups in table order, for the tabs above the settings.
fn adv_groups(acc: &AccountInfo) -> Vec<SharedString> {
    let mut groups: Vec<&str> = Vec::new();
    for s in adv_specs(acc) {
        if !groups.contains(&s.group) {
            groups.push(s.group);
        }
    }
    groups
        .into_iter()
        .map(|group| ss(crate::tr!(group)))
        .collect()
}

/// Marks the advanced settings whose name, explanation, group or config key holds every word
/// typed in the search box.
fn adv_search(ctx: &Shared, query: &str) {
    let Some(acc) = current(ctx) else { return };
    let ui = ctx.borrow().ui();
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let specs = adv_specs(&acc);
    let model = ui.get_o_adv();
    let mut any = false;
    for (i, s) in specs.iter().enumerate() {
        let Some(mut row) = model.row_data(i) else {
            break;
        };
        let hay = format!(
            "{} {} {} {}",
            s.label,
            s.hint,
            s.group,
            s.key.replace('_', " ")
        )
        .to_lowercase();
        let m = words.iter().all(|w| hay.contains(w.as_str()));
        any |= m;
        if row.matched != m {
            row.matched = m;
            model.set_row_data(i, row);
        }
    }
    ui.set_o_adv_any_match(any);
}

/// A changed advanced option, checked and ready to write.
struct AdvChange {
    key: &'static str,
    value: Option<String>,
    effect: Effect,
}

/// Reads and checks the Advanced section. Problems are shown under the rows they're about.
fn adv_collect(
    acc: &AccountInfo,
    ui: &AppWindow,
    cfg: &ClientConfig,
) -> Result<Vec<AdvChange>, ()> {
    let specs = adv_specs(acc);
    let model = ui.get_o_adv();
    if model.row_count() != specs.len() {
        // not loaded for this account (shouldn't happen): change nothing
        return Ok(Vec::new());
    }
    let mut values: HashMap<&'static str, String> = HashMap::new();
    let mut changes = Vec::new();
    let mut errors: Vec<(usize, String)> = Vec::new();
    for (i, s) in specs.iter().enumerate() {
        let row = model.row_data(i).unwrap();
        let cur = advanced::current(s, cfg);
        let raw = match &s.kind {
            Kind::Bool => row.checked.to_string(),
            Kind::Number { .. } | Kind::Text { .. } => row.text.trim().to_string(),
            Kind::Choice(list) => list
                .get(row.choice.max(0) as usize)
                .map_or_else(|| cur.clone(), |(v, _)| v.to_string()),
        };
        // an untouched value set by hand is left alone, even one the client would reject
        if raw == cur {
            values.insert(s.key, cur);
            continue;
        }
        match advanced::check(s, &raw) {
            Ok(v) => {
                let v = if s.key == "log_dir" || s.key == "recycle_bin_path" {
                    advanced::expand_home(&v)
                } else {
                    v
                };
                values.insert(s.key, v.clone());
                if let Some(value) = advanced::change(s, cfg, &v) {
                    changes.push(AdvChange {
                        key: s.key,
                        value,
                        effect: s.effect,
                    });
                }
            }
            Err(e) => errors.push((i, e)),
        }
    }
    let on = |k: &str| values.get(k).is_some_and(|v| v == "true");
    let pos = |k: &str| specs.iter().position(|s| s.key == k);
    if on("mirror_local_state") {
        if !on("local_first") {
            errors.extend(pos("mirror_local_state").map(|i| {
                (
                    i,
                    crate::tr!("needs \"Treat this computer as the source of truth\" on too"),
                )
            }));
        } else if ui.get_o_direction() == 2 {
            errors.extend(
                pos("mirror_local_state")
                    .map(|i| (i, crate::tr!("can't be used with Upload only"))),
            );
        }
    }
    if on("webhook_enabled")
        && values
            .get("webhook_public_url")
            .is_none_or(|v| v.is_empty())
    {
        errors.extend(pos("webhook_public_url").map(|i| (i, crate::tr!("needs an address"))));
    }
    // the client's default log folder (/var/log/onedrive) isn't writable by you: use our own
    if on("enable_logging") && values.get("log_dir").is_none_or(|v| v.is_empty()) {
        let name = acc
            .confdir
            .file_name()
            .map_or_else(|| "onedrive".into(), |n| n.to_string_lossy().to_string());
        let dir = core::data_home().join(core::APP_ID).join("logs").join(name);
        changes.retain(|c| c.key != "log_dir");
        changes.push(AdvChange {
            key: "log_dir",
            value: Some(dir.to_string_lossy().to_string()),
            effect: Effect::Restart,
        });
        if let Some(i) = pos("log_dir")
            && let Some(mut row) = model.row_data(i)
        {
            row.text = ss(dir.to_string_lossy());
            model.set_row_data(i, row);
        }
    }
    for c in &changes {
        if c.key == "log_dir"
            && let Some(d) = &c.value
            && let Err(e) = fs::create_dir_all(d)
        {
            errors.extend(pos("log_dir").map(|i| (i, crate::tr!("couldn't create it: {}", e))));
        }
    }
    for i in 0..model.row_count() {
        let mut row = model.row_data(i).unwrap();
        let err = errors
            .iter()
            .filter(|(j, _)| *j == i)
            .map(|(_, e)| e.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        if row.error.as_str() != err {
            row.error = ss(err);
            model.set_row_data(i, row);
        }
    }
    if errors.is_empty() {
        Ok(changes)
    } else {
        // show the tab holding the first problem
        ui.set_o_adv_open(true);
        ui.set_o_adv_query(ss(""));
        let first = errors.iter().map(|(i, _)| *i).min().unwrap_or(0);
        if let Some(t) = adv_groups(acc)
            .iter()
            .position(|g| g.as_str() == specs[first].group)
        {
            ui.set_o_adv_tab(t as i32);
        }
        Err(())
    }
}

/// Shows the client's own view of every setting (`--display-config`).
fn show_client_config(ctx: &Shared) {
    let Some(acc) = current(ctx) else { return };
    let ui = ctx.borrow().ui();
    ui.set_cfg_text(ss(""));
    ui.set_cfg_busy(true);
    ui.set_cfg_visible(true);
    bg(
        move || {
            if core::sync_program(&acc.confdir).is_none() {
                return crate::tr!("The OneDrive Client for Linux isn't installed.").to_string();
            }
            match core::sync_command(&acc.confdir)
                .arg("--confdir")
                .arg(&acc.confdir)
                .arg("--display-config")
                .stdin(Stdio::null())
                .output()
            {
                Ok(o) => {
                    let mut t = String::from_utf8_lossy(&o.stdout).to_string();
                    t.push_str(&String::from_utf8_lossy(&o.stderr));
                    t.trim().to_string()
                }
                Err(e) => crate::tr!("Couldn't run the client: {}", e),
            }
        },
        |ctx, text| {
            let ui = ctx.borrow().ui();
            ui.set_cfg_text(ss(text));
            ui.set_cfg_busy(false);
        },
    );
}

/// Opens the folder the client writes its log file to, once logging is on.
fn open_log_folder(ctx: &Shared) {
    let Some(acc) = current(ctx) else { return };
    let ui = ctx.borrow().ui();
    let cfg = ClientConfig::load(&acc.confdir);
    if !cfg.get_bool("enable_logging") {
        ui.set_o_adv_open(true);
        ui.set_o_msg(ss(crate::tr!(
            "Turn on \"Write a log file\" under Advanced and save first. Until then the app reads the system journal instead."
        )));
        return;
    }
    let dir = cfg
        .get("log_dir")
        .filter(|d| !d.trim().is_empty())
        .map_or_else(
            || PathBuf::from("/var/log/onedrive"),
            |d| PathBuf::from(advanced::expand_home(d.trim())),
        );
    if !dir.is_dir() {
        ui.set_o_msg(ss(crate::tr!(
            "{} doesn't exist yet. The client creates it when it next writes to the log.",
            dir.display()
        )));
        return;
    }
    core::open_path(&dir);
}

/// Checks the folders to skip, as the client would: `|`-separated names or patterns, none empty,
/// and not `.*` (the client refuses it: it would hide every change).
fn clean_skip_dirs(text: &str) -> Result<Option<String>, String> {
    let parts: Vec<&str> = text.split('|').map(str::trim).collect();
    if parts.iter().all(|p| p.is_empty()) {
        return Ok(None);
    }
    if parts.iter().any(|p| p.is_empty()) {
        return Err(crate::tr!(
            "Folders to skip: remove the empty entry (two | in a row, or one at an end)."
        ));
    }
    if parts.contains(&".*") {
        return Err(crate::tr!(
            "Folders to skip: \".*\" isn't allowed (it would hide all your changes). To skip hidden folders, use \"Don't sync hidden files and folders\"."
        ));
    }
    Ok(Some(parts.join("|")))
}

fn append_developer_skip_dirs(existing: &str, selected: &[&str]) -> String {
    let mut names = Vec::new();
    for name in existing
        .split('|')
        .map(str::trim)
        .chain(selected.iter().map(|name| name.trim()))
    {
        if !name.is_empty() && !names.iter().any(|existing| existing == name) {
            names.push(name.to_string());
        }
    }
    names.join("|")
}

#[derive(Clone)]
struct ScreenshotToolConfig {
    tool: core::ScreenshotTool,
    program: &'static str,
    group: &'static str,
    key: &'static str,
}

fn screenshot_tool() -> Option<ScreenshotToolConfig> {
    let spectacle = core::which("spectacle").is_some();
    let flameshot = core::which("flameshot").is_some();
    let spectacle_config = screenshot_config_path(&core::ScreenshotTool::Spectacle).is_file();
    let flameshot_config = screenshot_config_path(&core::ScreenshotTool::Flameshot).is_file();
    let tool = match (spectacle, flameshot, spectacle_config, flameshot_config) {
        (true, true, false, true) => core::ScreenshotTool::Flameshot,
        (true, _, _, _) => core::ScreenshotTool::Spectacle,
        (false, true, _, _) => core::ScreenshotTool::Flameshot,
        _ => return None,
    };
    Some(match tool {
        core::ScreenshotTool::Spectacle => ScreenshotToolConfig {
            tool,
            program: "Spectacle",
            group: "ImageSave",
            key: "imageSaveLocation",
        },
        core::ScreenshotTool::Flameshot => ScreenshotToolConfig {
            tool,
            program: "Flameshot",
            group: "General",
            key: "savePath",
        },
    })
}

fn screenshot_config_path(tool: &core::ScreenshotTool) -> PathBuf {
    match tool {
        core::ScreenshotTool::Spectacle => core::config_home().join("spectaclerc"),
        core::ScreenshotTool::Flameshot => core::config_home().join("flameshot/flameshot.ini"),
    }
}

fn ini_value(text: &str, group: &str, key: &str) -> Option<String> {
    let mut in_group = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') && line.ends_with(']') {
            in_group = &line[1..line.len() - 1] == group;
        } else if in_group
            && !line.starts_with(['#', ';'])
            && let Some((name, value)) = line.split_once('=')
            && name.trim() == key
        {
            let value = value.trim();
            let comment_at = value
                .find([';', '#'])
                .filter(|&comment| comment > 0 && value[..comment].ends_with(char::is_whitespace));
            return Some(
                comment_at
                    .map_or(value, |comment| &value[..comment])
                    .trim_end()
                    .to_string(),
            );
        }
    }
    None
}

fn set_ini_value(text: &str, group: &str, key: &str, value: Option<&str>) -> String {
    if value.is_none() {
        let exists = ini_value(text, group, key).is_some();
        if !exists {
            return text.to_string();
        }
    }
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut in_group = false;
    let mut group_at = None;
    let mut end_group_at = lines.len();

    for (index, line) in lines.iter().enumerate() {
        let body = line.trim_end_matches(['\n', '\r']).trim();
        if body.starts_with('[') && body.ends_with(']') {
            if in_group {
                end_group_at = index;
                break;
            }
            in_group = &body[1..body.len() - 1] == group;
            if in_group {
                group_at = Some(index);
            }
            continue;
        }
        if in_group
            && !body.starts_with(['#', ';'])
            && let Some((name, _)) = body.split_once('=')
            && name.trim() == key
        {
            let Some(value) = value else {
                return lines
                    .iter()
                    .enumerate()
                    .filter_map(|(line_index, line)| (line_index != index).then_some(*line))
                    .collect();
            };
            let ending = if line.ends_with("\r\n") {
                "\r\n"
            } else if line.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            let raw_body = line.trim_end_matches(['\n', '\r']);
            let equals = raw_body.find('=').unwrap();
            let prefix = &raw_body[..=equals];
            let remainder = &raw_body[equals + 1..];
            let leading_len = remainder.len() - remainder.trim_start().len();
            let content = &remainder[leading_len..];
            let comment_at = content.find([';', '#']).filter(|&comment| {
                comment > 0 && content[..comment].ends_with(char::is_whitespace)
            });
            let (trailing, comment) = if let Some(comment_at) = comment_at {
                let before_comment = &content[..comment_at];
                let spacing_at = before_comment
                    .rfind(|character: char| !character.is_whitespace())
                    .map_or(0, |index| index + 1);
                (&before_comment[spacing_at..], &content[comment_at..])
            } else {
                let trailing_at = content.trim_end().len();
                (&content[trailing_at..], "")
            };
            let mut output = String::new();
            for (line_index, existing) in lines.iter().enumerate() {
                if line_index == index {
                    output.push_str(prefix);
                    output.push_str(&remainder[..leading_len]);
                    output.push_str(value);
                    output.push_str(trailing);
                    output.push_str(comment);
                    output.push_str(ending);
                } else {
                    output.push_str(existing);
                }
            }
            return output;
        }
    }

    let Some(group_at) = group_at else {
        if value.is_none() {
            return text.to_string();
        }
        let mut output = text.to_string();
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        if !output.is_empty() && !output.ends_with("\n\n") {
            output.push('\n');
        }
        output.push_str(&format!("[{group}]\n{key}={}\n", value.unwrap()));
        return output;
    };
    if value.is_none() {
        return text.to_string();
    }
    let newline = if lines[group_at].ends_with("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut insertion_at = end_group_at;
    while insertion_at > group_at + 1
        && lines[insertion_at - 1]
            .trim_matches(['\r', '\n'])
            .trim()
            .is_empty()
    {
        insertion_at -= 1;
    }
    let mut output = String::new();
    for (index, line) in lines.iter().enumerate() {
        if index == insertion_at {
            output.push_str(&format!("{key}={}{}", value.unwrap(), newline));
        }
        output.push_str(line);
    }
    if insertion_at == lines.len() {
        if !lines.is_empty() && !lines.last().unwrap().ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&format!("{key}={}{}", value.unwrap(), newline));
    }
    output
}

fn restored_ini_value(
    text: &str,
    group: &str,
    key: &str,
    applied: &str,
    previous: Option<&str>,
) -> Option<String> {
    (ini_value(text, group, key).as_deref() == Some(applied))
        .then(|| set_ini_value(text, group, key, previous))
}

fn file_url(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut url = String::from("file://");
    for byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(byte) {
            url.push(*byte as char);
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

fn screenshot_setting_message(program: &str) -> String {
    crate::tr!(
        "Changes {}'s save folder. Turning this off puts it back.",
        program
    )
}

fn set_screenshot_saving(ctx: &Shared, enabled: bool) {
    let (accounts, selected_index, ui) = {
        let c = ctx.borrow();
        let ui = c.ui();
        let selected_index = usize::try_from(ui.get_app_screenshot_account()).unwrap_or_default();
        (c.accounts.clone(), selected_index, ui)
    };
    let mut settings = AppSettings::load();
    let was_enabled = settings.screenshot_save.is_some();
    let result = if enabled {
        match (screenshot_tool(), accounts.get(selected_index)) {
            (Some(tool), Some(account)) => enable_screenshot_saving(&mut settings, &tool, account),
            (None, _) => Err(crate::tr!("No supported screenshot tool was found.")),
            (_, None) => Err(crate::tr!("Add a OneDrive account before turning this on.")),
        }
    } else {
        disable_screenshot_saving(&mut settings)
    };
    ui.set_app_screenshot_enabled(settings.screenshot_save.is_some());
    ui.set_app_msg(ss(match result {
        Ok(Some(message)) => message,
        Ok(None) => String::new(),
        Err(error) => {
            ui.set_app_screenshot_enabled(was_enabled);
            crate::tr!("Couldn't change the screenshot folder: {}", error)
        }
    }));
}

fn prepare_screenshot_settings(ctx: &Shared, settings: &AppSettings) {
    let c = ctx.borrow();
    let ui = c.ui();
    let accounts = &c.accounts;
    let account_names: Vec<SharedString> =
        accounts.iter().map(|account| ss(&account.name)).collect();
    ui.set_app_screenshot_accounts(ModelRc::new(VecModel::from(account_names)));
    let selected_account = settings
        .screenshot_save
        .as_ref()
        .and_then(|saved| {
            accounts
                .iter()
                .position(|account| account.key() == saved.account)
        })
        .or_else(|| {
            c.current
                .as_ref()
                .and_then(|key| accounts.iter().position(|account| &account.key() == key))
        })
        .unwrap_or_default();
    ui.set_app_screenshot_account(selected_account as i32);
    let supported = settings.screenshot_save.is_some() || screenshot_tool().is_some();
    ui.set_app_screenshot_supported(supported);
    ui.set_app_screenshot_enabled(settings.screenshot_save.is_some());
    let program = settings
        .screenshot_save
        .as_ref()
        .map(|saved| match &saved.tool {
            core::ScreenshotTool::Spectacle => "Spectacle",
            core::ScreenshotTool::Flameshot => "Flameshot",
        })
        .or_else(|| screenshot_tool().map(|tool| tool.program))
        .unwrap_or("screenshot tool");
    ui.set_app_screenshot_hint(ss(screenshot_setting_message(program)));
}

fn enable_screenshot_saving(
    settings: &mut AppSettings,
    tool: &ScreenshotToolConfig,
    account: &AccountInfo,
) -> Result<Option<String>, String> {
    let path = screenshot_config_path(&tool.tool);
    let current = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(crate::tr!("Couldn't read {}: {}", path.display(), error)),
    };
    let screenshots = account.sync_dir.join("Pictures/Screenshots");
    fs::create_dir_all(&screenshots)
        .map_err(|error| crate::tr!("Couldn't create {}: {}", screenshots.display(), error))?;
    let target = match tool.tool {
        core::ScreenshotTool::Spectacle => file_url(&screenshots),
        core::ScreenshotTool::Flameshot => screenshots.to_string_lossy().to_string(),
    };
    if target.chars().any(char::is_control) {
        return Err(crate::tr!(
            "The screenshot folder path contains a character the tool can't save."
        ));
    }
    let updated = set_ini_value(&current, tool.group, tool.key, Some(&target));
    let saved = core::ScreenshotSave {
        tool: tool.tool.clone(),
        config_file: path.clone(),
        account: account.key(),
        previous_value: ini_value(&current, tool.group, tool.key),
        applied_value: target,
    };
    let next = AppSettings::update(|s| s.screenshot_save = Some(saved))
        .map_err(|error| crate::tr!("Couldn't save the setting: {}", error))?;
    if let Err(error) = write_ini_if_unchanged(&path, &current, &updated) {
        if let Err(rollback) = AppSettings::update(|s| s.screenshot_save = None) {
            return Err(crate::tr!(
                "{}. Couldn't clear the saved setting either: {}",
                error,
                rollback
            ));
        }
        return Err(error);
    }
    *settings = next;
    Ok(Some(crate::tr!(
        "Screenshots will be saved in {}.",
        screenshots.display()
    )))
}

fn disable_screenshot_saving(settings: &mut AppSettings) -> Result<Option<String>, String> {
    let Some(saved) = settings.screenshot_save.clone() else {
        return Ok(None);
    };
    let path = saved.config_file;
    let current = match fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(crate::tr!("Couldn't read {}: {}", path.display(), error)),
    };
    let (group, key) = screenshot_tool_keys(&saved.tool);
    let message = match current {
        Some(current) => {
            if let Some(updated) = restored_ini_value(
                &current,
                group,
                key,
                &saved.applied_value,
                saved.previous_value.as_deref(),
            ) {
                write_ini_if_unchanged(&path, &current, &updated).map_err(|error| {
                    crate::tr!("Couldn't restore {}: {}", path.display(), error)
                })?;
                None
            } else {
                Some(
                    crate::tr!(
                        "The screenshot tool's save folder was changed since, so it was left as it is."
                    )
                    .to_string(),
                )
            }
        }
        None => Some(
            crate::tr!(
                "The screenshot tool's save folder was changed since, so it was left as it is."
            )
            .to_string(),
        ),
    };
    let next = AppSettings::update(|s| s.screenshot_save = None)
        .map_err(|error| crate::tr!("Couldn't save the setting: {}", error))?;
    *settings = next;
    Ok(message)
}

fn screenshot_tool_keys(tool: &core::ScreenshotTool) -> (&'static str, &'static str) {
    match tool {
        core::ScreenshotTool::Spectacle => ("ImageSave", "imageSaveLocation"),
        core::ScreenshotTool::Flameshot => ("General", "savePath"),
    }
}

fn write_ini_if_unchanged(path: &Path, expected: &str, updated: &str) -> Result<(), String> {
    let current = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(crate::tr!("Couldn't read {}: {}", path.display(), error)),
    };
    if current != expected {
        return Err(crate::tr!(
            "{} changed while DriveDeck was updating it, so it was left as it is.",
            path.display()
        ));
    }
    if updated == current {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| crate::tr!("Couldn't create {}: {}", parent.display(), error))?;
    }
    if let Ok(metadata) = fs::symlink_metadata(path)
        && !metadata.file_type().is_file()
    {
        return Err(crate::tr!("{} isn't a regular file.", path.display()));
    }
    core::atomic_write(path, updated.as_bytes())
        .map_err(|error| crate::tr!("Couldn't write {}: {}", path.display(), error))
}

fn open_developer_skip_dirs(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    ui.set_o_dev_git(true);
    ui.set_o_dev_node_modules(true);
    ui.set_o_dev_target(true);
    ui.set_o_dev_pycache(true);
    ui.set_o_dev_venv(true);
    ui.set_o_dev_venv_alt(true);
    ui.set_o_dev_gradle(true);
    ui.set_o_dev_idea(true);
    ui.set_o_dev_cache(true);
    ui.set_o_dev_build(false);
    ui.set_o_dev_dist(false);
    ui.set_o_dev_visible(true);
}

fn add_developer_skip_dirs(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    let selected = [
        (ui.get_o_dev_git(), ".git"),
        (ui.get_o_dev_node_modules(), "node_modules"),
        (ui.get_o_dev_target(), "target"),
        (ui.get_o_dev_pycache(), "__pycache__"),
        (ui.get_o_dev_venv(), ".venv"),
        (ui.get_o_dev_venv_alt(), "venv"),
        (ui.get_o_dev_gradle(), ".gradle"),
        (ui.get_o_dev_idea(), ".idea"),
        (ui.get_o_dev_cache(), ".cache"),
        (ui.get_o_dev_build(), "build"),
        (ui.get_o_dev_dist(), "dist"),
    ];
    let selected: Vec<_> = selected
        .into_iter()
        .filter_map(|(checked, name)| checked.then_some(name))
        .collect();
    ui.set_o_skip_dirs(ss(append_developer_skip_dirs(
        &ui.get_o_skip_dirs(),
        &selected,
    )));
    ui.set_o_dev_visible(false);
}

fn save_options(ctx: &Shared) {
    let Some(acc) = current(ctx) else { return };
    let ui = ctx.borrow().ui();
    let sched_on = ui.get_o_sched_on();
    let (from, to) = (
        ui.get_o_from().trim().to_string(),
        ui.get_o_to().trim().to_string(),
    );
    let (a, b) = (core::parse_hhmm(&from), core::parse_hhmm(&to));
    if sched_on && (a.is_none() || b.is_none() || a == b) {
        ui.set_o_msg(ss(crate::tr!(
            "Schedule times must be two different 24-hour times like 23:00 and 07:00."
        )));
        return;
    }
    let skip_dirs = match clean_skip_dirs(&ui.get_o_skip_dirs()) {
        Ok(v) => v,
        Err(e) => {
            ui.set_o_msg(ss(e));
            return;
        }
    };
    let cfg = ClientConfig::load(&acc.confdir);
    let big_delete = {
        let raw = ui.get_o_big_delete().trim().to_string();
        let raw = if raw.is_empty() {
            advanced::BIG_DELETE.default.to_string()
        } else {
            raw
        };
        if raw == advanced::current(&advanced::BIG_DELETE, &cfg) {
            None
        } else {
            match advanced::check(&advanced::BIG_DELETE, &raw) {
                Ok(v) => advanced::change(&advanced::BIG_DELETE, &cfg, &v),
                Err(e) => {
                    ui.set_o_msg(ss(crate::tr!(
                        "The number of items for a big delete {}.",
                        e
                    )));
                    return;
                }
            }
        }
    };
    let Ok(adv) = adv_collect(&acc, &ui, &cfg) else {
        ui.set_o_msg(ss(crate::tr!(
            "Nothing was saved: fix the settings marked in red under Advanced."
        )));
        return;
    };

    // our own settings first: they never need the sync engine restarted
    let s = match AppSettings::update(|s| {
        let p = s.prefs_mut(&acc.confdir);
        p.schedule = core::Schedule {
            enabled: sched_on,
            from,
            to,
        };
        p.allow_resync = Some(ui.get_o_allow_resync());
    }) {
        Ok(s) => s,
        Err(e) => {
            ui.set_o_msg(ss(crate::tr!("Couldn't save settings: {}", e)));
            return;
        }
    };
    ctx.borrow_mut().settings = s.clone();
    ui.set_f_allowed(ui.get_o_allow_resync());
    render_tree(ctx);

    let mut plain: Vec<(String, Option<String>)> = Vec::new();
    let mut resync: Vec<(String, Option<String>)> = Vec::new();
    let want = |list: &mut Vec<(String, Option<String>)>, key: &str, val: Option<String>| {
        if cfg.get(key) != val {
            list.push((key.to_string(), val));
        }
    };
    // the menus only offer a few values: leave a hand-set one alone unless its menu was changed
    let choice = ui.get_o_interval().clamp(0, 5) as usize;
    if choice != interval_choice(&cfg) {
        let interval = INTERVALS[choice];
        want(
            &mut plain,
            "monitor_interval",
            (interval != 300)
                .then(|| interval.to_string())
                .or_else(|| cfg.get("monitor_interval").map(|_| "300".into())),
        );
    }
    let choice = ui.get_o_rate().clamp(0, 6) as usize;
    if choice != rate_choice(&cfg) {
        let rate = RATES_MB[choice] * 1_048_576;
        want(
            &mut plain,
            "rate_limit",
            (rate > 0).then(|| rate.to_string()),
        );
    }
    want(
        &mut plain,
        "use_recycle_bin",
        ui.get_o_recycle().then(|| "true".into()),
    );
    want(
        &mut plain,
        "disable_notifications",
        (!ui.get_o_notify()).then(|| "true".into()),
    );
    // off removes only our "IPv4 only"; another value set by hand (2, IPv6 only) is kept
    want(
        &mut plain,
        "ip_protocol_version",
        if ui.get_o_ipv4() {
            Some("1".into())
        } else {
            cfg.get("ip_protocol_version").filter(|v| v != "1")
        },
    );
    let direction = ui.get_o_direction();
    // only meaningful when uploading only; kept off otherwise so it can't surprise later
    want(
        &mut plain,
        "no_remote_delete",
        (direction == 2 && ui.get_o_keep_online()).then(|| "true".into()),
    );
    // which way changes go: checked with a dry run first, as it can delete files here
    let mut direction_changes: Vec<(String, Option<String>)> = Vec::new();
    want(
        &mut direction_changes,
        "download_only",
        (direction == 1).then(|| "true".into()),
    );
    want(
        &mut direction_changes,
        "upload_only",
        (direction == 2).then(|| "true".into()),
    );
    want(
        &mut direction_changes,
        "cleanup_local_files",
        (direction == 1 && ui.get_o_cleanup()).then(|| "true".into()),
    );
    want(
        &mut resync,
        "skip_dotfiles",
        ui.get_o_skip_hidden().then(|| "true".into()),
    );
    if cfg.get_joined("skip_dir") != skip_dirs {
        resync.push(("skip_dir".into(), skip_dirs));
    }
    want(
        &mut resync,
        "skip_symlinks",
        ui.get_o_skip_symlinks().then(|| "true".into()),
    );
    want(
        &mut resync,
        "check_nosync",
        ui.get_o_nosync().then(|| "true".into()),
    );
    if acc.kind == "business" {
        want(
            &mut resync,
            "sync_business_shared_items",
            ui.get_o_shared().then(|| "true".into()),
        );
    }
    if let Some(v) = big_delete {
        plain.push(("classify_as_big_delete".into(), v));
    }
    let signin_changed = adv.iter().any(|c| c.effect == Effect::SignIn);
    for c in adv {
        let list = if c.effect == Effect::Resync {
            &mut resync
        } else {
            &mut plain
        };
        list.push((c.key.to_string(), c.value));
    }
    let skip = ui.get_o_skip_files().trim().to_string();
    want(
        &mut resync,
        "skip_file",
        (!skip.is_empty() && skip != DEFAULT_SKIP_FILE).then_some(skip),
    );
    // treat "absent" and "the default" as the same thing so we don't trigger needless resyncs
    let is_default = |(k, v): &(String, Option<String>)| match k.as_str() {
        "skip_file" => v.is_none() && cfg.get("skip_file").is_none_or(|x| x == DEFAULT_SKIP_FILE),
        "skip_dotfiles"
        | "skip_symlinks"
        | "check_nosync"
        | "sync_business_shared_items"
        | "download_only"
        | "upload_only"
        | "cleanup_local_files" => v.is_none() && !cfg.get_bool(k),
        _ => false,
    };
    resync.retain(|ch| !is_default(ch));
    direction_changes.retain(|ch| !is_default(ch));

    let mut no_trash = None;
    if !plain.is_empty() {
        let mut cfg = ClientConfig::load(&acc.confdir);
        for (k, v) in &plain {
            cfg.set(k, v.as_deref());
        }
        // just ticked, and no Trash folder typed along: one that works for this folder's drive (the
        // one kept from before may be for another)
        let ticked = plain
            .iter()
            .any(|(k, v)| k == "use_recycle_bin" && v.is_some());
        if ticked && !plain.iter().any(|(k, _)| k == "recycle_bin_path") {
            no_trash = crate::trash::follow(&mut cfg, &acc.sync_dir);
        }
        if let Err(e) = cfg.save() {
            ui.set_o_msg(ss(crate::tr!("Couldn't save: {}", e)));
            return;
        }
        if ticked {
            ui.set_o_recycle(no_trash.is_none());
            show_trash_folder(&acc, &ui, &cfg);
        }
    }
    let say =
        |said: String| ui.set_o_msg(ss(both(Some(said), no_trash.clone()).unwrap_or_default()));
    if resync.is_empty() && direction_changes.is_empty() {
        if !plain.is_empty() {
            restart_if_running(acc.clone());
        }
        say(crate::tr!(if signin_changed {
            "Saved. Sign out and in again for the settings marked † to take effect."
        } else if plain.is_empty() {
            "Saved."
        } else {
            "Saved. The sync engine restarts to pick up the changes."
        }));
        refresh(ctx);
        return;
    }
    if !resync.is_empty() && !ui.get_o_allow_resync() {
        if direction_changes.is_empty() {
            if !plain.is_empty() {
                restart_if_running(acc.clone());
            }
            say(crate::tr!(
                "Saved, except the settings marked * — they need a full resync, which is turned off for this account."
            ));
            return;
        }
        // the direction can still change; the * settings stay as they were
        say(crate::tr!(
            "The settings marked * weren't saved: they need a full resync, which is turned off for this account. Check the preview for the new direction."
        ));
        resync.clear();
    }
    if resync.is_empty() {
        let mut note = None;
        if direction_changes
            .iter()
            .any(|(k, v)| k == "cleanup_local_files" && v.is_some())
        {
            note = Some(crate::tr!(
                "Files here that aren't online are deleted, including new files you put in this folder from now on."
            ));
        }
        start_preview(
            ctx,
            &acc,
            &crate::tr!("Change sync direction"),
            PreviewChange {
                busy: None,
                sync_list: None,
                config: direction_changes,
                mode: PreviewMode::Check,
                dry_run: true,
                checks: None,
                note: both(note, no_trash).unwrap_or_default(),
            },
        );
        return;
    }
    // a full resync's dry run covers a new direction too
    resync.extend(direction_changes);
    say(crate::tr!(
        "Saved. The settings marked * need a full resync — check the preview."
    ));
    start_preview(
        ctx,
        &acc,
        &crate::tr!("Apply file settings"),
        PreviewChange {
            busy: None,
            sync_list: None,
            config: resync,
            mode: PreviewMode::Resync,
            dry_run: true,
            checks: None,
            note: no_trash.unwrap_or_default(),
        },
    );
}

/// After a big delete: let the deletions go ahead online, or get the deleted items back. Both
/// start with a dry run, like any resync.
fn big_delete_choose(ctx: &Shared, delete_online: bool) {
    let Some(acc) = current(ctx) else { return };
    let big = {
        let c = ctx.borrow();
        c.accounts
            .iter()
            .position(|a| a.key() == acc.key())
            .and_then(|i| c.statuses.get(i))
            .filter(|s| s.phase == Phase::BigDelete)
            .and_then(|s| s.big_delete.clone())
    };
    let Some(big) = big else {
        // it was dealt with meanwhile (the status is about to change)
        return;
    };
    if delete_online {
        let mut note = match big.count {
            Some(n) => {
                crate::tr!(
                    "Counting everything inside the deleted folders, that's {} items in all.",
                    n
                )
            }
            None => String::new(),
        };
        if !ClientConfig::load(&acc.confdir).get_bool("permanent_delete") {
            note.push(' ');
            note.push_str(&match big.here {
                false => crate::tr!(
                    "Items deleted online go to the OneDrive recycle bin, where they can be restored for a while."
                ),
                true => crate::tr!("Items deleted here go to this computer's Trash."),
            });
        }
        start_preview(
            ctx,
            &acc,
            &match big.here {
                false => crate::tr!("Delete them online too"),
                true => crate::tr!("Delete them here too"),
            },
            PreviewChange {
                busy: None,
                sync_list: None,
                config: Vec::new(),
                mode: PreviewMode::ForceDelete,
                dry_run: true,
                checks: None,
                note: note.trim().to_string(),
            },
        );
    } else {
        start_preview(
            ctx,
            &acc,
            &match big.here {
                false => crate::tr!("Download them again"),
                true => crate::tr!("Put them back online"),
            },
            PreviewChange {
                busy: None,
                sync_list: None,
                config: Vec::new(),
                mode: PreviewMode::Resync,
                dry_run: true,
                checks: None,
                note: match big.here {
                    false => crate::tr!("The deleted items are downloaded again from OneDrive."),
                    true => crate::tr!("What's on this computer is uploaded again."),
                },
            },
        );
    }
}

/// The Advanced section's "Trash folder" as it is saved now (else the next save would put back what
/// its row still says).
fn show_trash_folder(acc: &AccountInfo, ui: &AppWindow, cfg: &ClientConfig) {
    let specs = adv_specs(acc);
    let rows = ui.get_o_adv();
    if let Some(i) = specs.iter().position(|s| s.key == "recycle_bin_path")
        && rows.row_count() == specs.len()
        && let Some(mut row) = rows.row_data(i)
    {
        row.text = ss(advanced::current(specs[i], cfg));
        rows.set_row_data(i, row);
    }
}

fn restart_if_running(acc: AccountInfo) {
    let Some(unit) = acc.unit else { return };
    // counted from now, so a window closed at once still waits for the check and the restart
    let pending = core::UnitActionPending::new();
    std::thread::spawn(move || {
        let _pending = pending;
        if core::unit_state(&unit).active {
            core::unit_action("restart", &unit);
        }
    });
}

// ---------------------------------------------------------------- folders tab

fn load_folders(ctx: &Shared, acc: &AccountInfo, force: bool) {
    let key = acc.key();
    let generation = {
        let mut c = ctx.borrow_mut();
        if !force && c.tree.loaded_for.as_deref() == Some(key.as_str()) {
            // (changed by someone else, and nothing is ticked here that would be lost: read again)
            let same = core::read_sync_list(&acc.confdir).map_or(true, |r| r == c.tree.rules);
            if same || c.preview.is_some() || folder_changes(&c, &c.ui()).is_some() {
                return;
            }
        }
        let generation = c.tree.invalidate_requests();
        c.ui().set_f_loading(false);
        generation
    };
    let rules = match core::read_sync_list(&acc.confdir) {
        Ok(rules) => rules,
        Err(e) => {
            ctx.borrow().ui().set_f_msg(ss(crate::tr!(
                "Couldn't read the folder-selection rules: {}",
                e
            )));
            return;
        }
    };
    {
        let mut c = ctx.borrow_mut();
        let mut t = Tree {
            loaded_for: Some(key.clone()),
            generation,
            ..Tree::from_rules(rules)
        };
        t.root_files_original = ClientConfig::load(&acc.confdir).get_bool("sync_root_files");
        c.tree = t;
        let ui = c.ui();
        ui.set_f_sync_all(c.tree.sync_all_original);
        ui.set_f_root_files(c.tree.root_files_original);
        ui.set_f_allowed(c.settings.prefs(&acc.confdir).allow_resync.unwrap_or(true));
    }
    render_tree(ctx);
    if !acc.signed_in {
        ctx.borrow()
            .ui()
            .set_f_msg(ss(crate::tr!("Sign in to choose folders.")));
        return;
    }
    fetch_children(ctx, acc, "/".into(), false);
}

/// Lists what's inside `path`: the online folders (unless it is only on this computer), with the
/// folders that are only on this computer added.
fn fetch_children(ctx: &Shared, acc: &AccountInfo, path: String, local_only: bool) {
    let (key, acc) = (acc.key(), acc.clone());
    let (cached, generation, in_shared) = {
        let mut c = ctx.borrow_mut();
        if c.tree.loaded_for.as_deref() != Some(key.as_str()) {
            return;
        }
        let cached = c.token(&key);
        c.tree.begin_request();
        c.ui().set_f_loading(true);
        (cached, c.tree.generation, c.tree.in_left_out_share(&path))
    };
    bg(
        {
            let path = path.clone();
            move || {
                // a folder only on this computer is read from the disk: no sign-in (or network) needed
                let (t, online) = if local_only {
                    (cached, Vec::new())
                } else {
                    let t = online(&acc, cached)?;
                    let online = t.folders(&path)?;
                    (Some(t), online)
                };
                let rules = localfolders::Rules::load(&acc.confdir);
                let local = localfolders::list(&acc.sync_dir, &path, &rules);
                // (those that the settings name sync like all others)
                let scope = drivedeck_sync::scope::Scope::load(&acc.confdir).unwrap_or_default();
                let named = |p: &String| scope.names_storage(p.trim_start_matches('/'));
                let apart = online.iter().filter(|f| f.apart);
                let apart: Vec<String> = apart
                    .map(|f| join_path(&path, &f.name))
                    .filter(|p| !named(p))
                    .collect();
                let mut all = localfolders::merge(&online, local, rules.nextcloud);
                if in_shared || localfolders::shared_off(&acc.kind, &acc.confdir) {
                    localfolders::leave_out_shared(&mut all, in_shared);
                }
                Ok::<_, String>((t, all, apart))
            }
        },
        move |ctx, r| {
            {
                let mut c = ctx.borrow_mut();
                let Some(pending) = c.tree.finish_request(generation) else {
                    return; // user moved on to another account
                };
                c.ui().set_f_loading(pending > 0);
                if c.tree.loaded_for.as_deref() != Some(key.as_str()) {
                    return;
                }
                match r {
                    Ok((t, folders, apart)) => {
                        c.tree.apart.extend(apart);
                        if let Some(t) = t {
                            c.tokens.insert(key.clone(), t);
                        }
                        c.tree.cache.insert(path.clone(), folders.clone());
                        let tree = &mut c.tree;
                        if path == "/" {
                            tree.rows = folders
                                .iter()
                                .map(|f| Node::from_entry(f, format!("/{}", f.name), 0))
                                .collect();
                        } else if let Some(i) = tree.rows.iter().position(|n| n.path == path) {
                            tree.rows[i].loading = false;
                            tree.rows[i].expanded = true;
                            tree.rows[i].has_children = !folders.is_empty();
                            let depth = tree.rows[i].depth + 1;
                            let kids: Vec<Node> = folders
                                .iter()
                                .map(|f| Node::from_entry(f, format!("{path}/{}", f.name), depth))
                                .collect();
                            tree.rows.splice(i + 1..i + 1, kids);
                        }
                        let said = std::mem::take(&mut c.tree.said);
                        c.ui().set_f_msg(ss(said));
                    }
                    Err(e) => {
                        if let Some(n) = c.tree.rows.iter_mut().find(|n| n.path == path) {
                            n.loading = false;
                        }
                        c.ui()
                            .set_f_msg(ss(crate::tr!("Couldn't load folders: {}", e)));
                    }
                }
            }
            render_tree(ctx);
        },
    );
}

fn render_tree(ctx: &Shared) {
    let c = ctx.borrow();
    let t = &c.tree;
    let rows: Vec<FolderRow> = t
        .rows
        .iter()
        .map(|n| FolderRow {
            name: ss(&n.name),
            depth: n.depth as i32,
            expanded: n.expanded,
            has_children: n.has_children,
            loading: n.loading,
            checked: t.covered(&n.path),
            inherited: t.partial(&n.path),
            size: ss(n.size.map(graph::human_size).unwrap_or_default()),
            local_only: n.local_only,
            blocked: n.blocked.is_some(),
            note: ss(match n.blocked {
                Some(b) => b.text(),
                None if n.local_only => crate::tr!("only on this computer"),
                None if n.shared => crate::tr!("shared with you"),
                None => String::new(),
            }),
        })
        .collect();
    c.rows.set_vec(rows);
    let ui = c.ui();
    let (space, warn) = match current_ctx(&c) {
        Some(acc) => space_note(t, ui.get_f_sync_all(), c.quota_used, &acc.sync_dir),
        None => (String::new(), false),
    };
    ui.set_f_space(ss(space));
    ui.set_f_space_warn(warn);
    ui.set_f_local(ss(local_note(t, ui.get_f_sync_all())));
    let dirty = folder_changes(&c, &ui).is_some();
    ui.set_f_dirty(dirty);
    let resync = needs_resync(&c);
    ui.set_f_resync_needed(resync);
    let msg = if !ui.get_f_allowed() {
        crate::tr!(
            "Full resyncs are turned off for this account (Options), so folder choices are locked."
        )
    } else if !ui.get_f_sync_all() && t.selected.is_empty() && !t.rows.is_empty() {
        crate::tr!("Tick at least one folder, or choose \"Sync everything\".")
    } else if resync && !dirty {
        crate::tr!(
            "The sync engine needs a full resync. Press \"Apply changes…\" to review it and run it; your folder choices stay as they are."
        )
    } else if let opened = t.opened_up()
        && !ui.get_f_sync_all()
        && !opened.is_empty()
    {
        crate::tr!(
            "The files directly in {} will sync too: a folder's own files can't be left out while a folder inside it syncs.",
            opened.join(", ")
        )
    } else {
        String::new()
    };
    if !msg.is_empty() || dirty || resync {
        ui.set_f_msg(ss(msg));
    }
}

/// What "Apply changes…" on the Folders tab does.
#[derive(Debug, PartialEq, Eq)]
enum ApplyAction {
    /// Write the edited folder choices (a resync with a preview)
    Folders,
    /// No folder was edited but the sync engine asked for a full resync (changed settings or lists on disk): run that, keeping
    /// the folders as they are. Before this the button stayed grey and the message told people to press it.
    ResyncOnly,
    Nothing,
}

fn apply_action(has_edits: bool, needs_resync: bool) -> ApplyAction {
    if has_edits {
        ApplyAction::Folders
    } else if needs_resync {
        ApplyAction::ResyncOnly
    } else {
        ApplyAction::Nothing
    }
}

/// Whether the account is up to date. Otherwise (still syncing, signed out, an error, stopped) a change goes through the
/// dry run: changes still on their way (a file deleted online, not yet here) would be lost to a resync without it, and
/// a sync engine that can't run is found and the old settings put back.
fn syncing_normally(c: &Ctx) -> bool {
    let Some(key) = c.current.as_deref() else {
        return false;
    };
    c.accounts
        .iter()
        .position(|a| a.key() == key)
        .and_then(|i| c.statuses.get(i))
        .is_some_and(|s| s.phase == Phase::UpToDate)
}

/// Whether the account on screen is waiting for a full resync.
fn needs_resync(c: &Ctx) -> bool {
    let Some(key) = c.current.as_deref() else {
        return false;
    };
    c.accounts
        .iter()
        .position(|a| a.key() == key)
        .and_then(|i| c.statuses.get(i))
        .is_some_and(|s| s.phase == Phase::NeedsResync)
}

/// What the Folders tab would write, or None when nothing changed.
fn folder_changes(c: &Ctx, ui: &AppWindow) -> Option<(Vec<String>, Option<bool>)> {
    let t = &c.tree;
    let sync_all = ui.get_f_sync_all();
    let root_files = ui.get_f_root_files();
    let excluded_now: BTreeSet<String> = t.excluded.keys().cloned().collect();
    let list_changed = sync_all != t.sync_all_original
        || (!sync_all && (t.selected != t.original || excluded_now != t.excluded_original));
    let root_changed = !sync_all && root_files != t.root_files_original;
    if !list_changed && !root_changed {
        return None;
    }
    if !sync_all && t.selected.is_empty() {
        return None;
    }
    // "Everything" means no sync_list at all: the client excludes everything a sync_list doesn't
    // include, so the user's own rules can't stay on their own (they're saved aside instead).
    if sync_all {
        return Some((Vec::new(), root_changed.then_some(root_files)));
    }
    let lines = t.rule_lines();
    Some((lines, root_changed.then_some(root_files)))
}

fn folder_expand(ctx: &Shared, i: usize) {
    let Some(acc) = current(ctx) else { return };
    let action = {
        let mut c = ctx.borrow_mut();
        let Some(n) = c.tree.rows.get(i).cloned() else {
            return;
        };
        if n.expanded {
            // collapse: drop everything deeper that follows
            let end = c.tree.rows[i + 1..]
                .iter()
                .position(|r| r.depth <= n.depth)
                .map(|p| i + 1 + p)
                .unwrap_or(c.tree.rows.len());
            c.tree.rows.drain(i + 1..end);
            c.tree.rows[i].expanded = false;
            None
        } else if let Some(kids) = c.tree.cache.get(&n.path).cloned() {
            let nodes: Vec<Node> = kids
                .iter()
                .map(|f| Node::from_entry(f, format!("{}/{}", n.path, f.name), n.depth + 1))
                .collect();
            c.tree.rows.splice(i + 1..i + 1, nodes);
            c.tree.rows[i].expanded = true;
            None
        } else {
            if n.loading {
                return;
            }
            c.tree.rows[i].loading = true;
            Some((n.path, n.local_only))
        }
    };
    render_tree(ctx);
    if let Some((p, local_only)) = action {
        fetch_children(ctx, &acc, p, local_only);
    }
}

fn folder_check(ctx: &Shared, i: usize) {
    {
        let mut c = ctx.borrow_mut();
        let Some(n) = c.tree.rows.get(i) else {
            return;
        };
        let path = n.path.clone();
        let blocked = n.blocked.is_some();
        c.tree.click_row(&path, blocked);
    }
    render_tree(ctx);
}

fn folders_apply(ctx: &Shared) {
    let Some(acc) = current(ctx) else { return };
    let ui = ctx.borrow().ui();
    let changes = folder_changes(&ctx.borrow(), &ui);
    let resync = needs_resync(&ctx.borrow());
    let (lines, root_files) = match (apply_action(changes.is_some(), resync), changes) {
        (ApplyAction::Folders, Some(c)) => c,
        (ApplyAction::ResyncOnly, _) => {
            start_preview(
                ctx,
                &acc,
                &crate::tr!("Run the full resync"),
                PreviewChange {
                    busy: None,
                    sync_list: None,
                    config: Vec::new(),
                    mode: PreviewMode::Resync,
                    dry_run: true,
                    checks: None,
                    note: String::new(),
                },
            );
            return;
        }
        _ => return,
    };
    // (never over what someone else put in it since: Photos adds folders too)
    if core::read_sync_list(&acc.confdir).is_ok_and(|now| now != ctx.borrow().tree.rules) {
        load_folders(ctx, &acc, true);
        let said = crate::tr!(
            "The folder list was changed outside this window, so nothing was applied. This is how it is now: make your changes again."
        );
        ui.set_f_msg(ss(&said));
        ctx.borrow_mut().tree.said = said;
        return;
    }
    let config = root_files
        .map(|r| vec![("sync_root_files".to_string(), r.then(|| "true".to_string()))])
        .unwrap_or_default();
    let c = ctx.borrow();
    let t = &c.tree;
    // adding folders only: the full resync the client needs can start straight away (a dry run would scan everything
    // once more just to say "nothing goes"), if the disk checks agree (made once the preview has started, off this
    // thread: the folder may be on a slow or stuck drive); anything else is shown first
    let adds = adds_only(
        t,
        ui.get_f_sync_all(),
        root_files,
        resync || !syncing_normally(&c) || ui.get_f_space_warn(),
    );
    let size = adds.then(|| new_folders_size(t)).flatten();
    // only adding folders, but a new folder's size isn't known yet (its contents never listed): say why the dry run comes
    let note = if adds && size.is_none() {
        crate::tr!(
            "A new folder's size wasn't known yet, so this was checked first instead of starting straight away."
        )
    } else {
        String::new()
    };
    let checks = size.map(|size| SkipChecks {
        size,
        added: t.newly_added().into_iter().map(String::from).collect(),
        selected: t.original.clone(),
        excluded: t.excluded_original.clone(),
        apart: t.apart.clone(),
        account: acc.clone(),
    });
    // the state is borrowed again while the preview starts
    drop(c);
    start_preview(
        ctx,
        &acc,
        &crate::tr!("Change synced folders"),
        PreviewChange {
            busy: None,
            sync_list: Some(lines),
            config,
            mode: PreviewMode::Resync,
            dry_run: checks.is_none(),
            checks,
            note,
        },
    );
}

/// What the skip checks found
#[derive(Debug, PartialEq)]
enum SkipOutcome {
    /// Start without a dry run
    Pass,
    /// Show the dry run first
    Show,
    /// The drive didn't answer within 30 s: a dry run would hang on it too
    NotResponding,
    /// Cancel was pressed
    Cancelled,
}

/// What decides, off the window's thread, whether added folders can start without a dry run.
struct SkipChecks {
    /// What the added folders hold in all
    size: u64,
    added: Vec<String>,
    /// The ticked and left-out folders as loaded
    selected: BTreeSet<String>,
    excluded: BTreeSet<String>,
    /// Storages of their own, in which only what's ticked there syncs
    apart: BTreeSet<String>,
    account: AccountInfo,
}

impl SkipChecks {
    /// As pass, on a thread of its own so a stuck drive can't hold up Cancel. Past `slow`, `on_slow` runs once (to say
    /// the drive is slow: a network drive reconnecting or a disk spinning up still answers - review 2026-12-11). Checks
    /// that take more than `limit` mean the drive isn't answering: a dry run would read the same drive and hang as well,
    /// so that's said instead (the thread is left to finish on its own if the drive ever answers).
    fn pass_unless(
        self,
        cancelled: &AtomicBool,
        slow: Duration,
        limit: Duration,
        on_slow: impl FnOnce(),
    ) -> SkipOutcome {
        skip_check_wait(move || self.pass(), cancelled, slow, limit, on_slow)
    }

    /// The drive is there, the folders fit with room to spare, and none of them already holds things on this computer.
    fn pass(&self) -> bool {
        let dir = &self.account.sync_dir;
        core::drive_missing(&self.account).is_none()
            && fits_with_room(self.size, core::free_space(dir))
            && !self.added.iter().any(|p| {
                local_items_in(dir, p, &|q| {
                    covered_in(
                        &self.selected,
                        |p| self.excluded.contains(p),
                        &self.apart,
                        q,
                    )
                })
            })
    }
}

/// Runs `check` on a thread of its own and waits for it, giving way to Cancel, for at most `limit`.
fn skip_check_wait(
    check: impl FnOnce() -> bool + Send + 'static,
    cancelled: &AtomicBool,
    slow: Duration,
    limit: Duration,
    on_slow: impl FnOnce(),
) -> SkipOutcome {
    let mut on_slow = Some(on_slow);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(check());
    });
    let started = std::time::Instant::now();
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return SkipOutcome::Cancelled;
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(true) => return SkipOutcome::Pass,
            Ok(false) => return SkipOutcome::Show,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if started.elapsed() < limit => {
                if started.elapsed() >= slow
                    && let Some(f) = on_slow.take()
                {
                    f();
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                return SkipOutcome::NotResponding;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return SkipOutcome::Show,
        }
    }
}

/// Whether the Folders tab's edits only add folders to an existing folder list (no "Sync everything" either way, the
/// files at the top unchanged, nothing unticked), so they can start without a dry run.
/// `root_files`: the new "files at the top" choice, when it changed. `show_first`: something else asks for the dry run
/// (the sync engine wants a resync of its own, or the new folders may not fit on the disk). The disk checks come later,
/// off the window's thread (SkipChecks).
fn adds_only(tree: &Tree, sync_all: bool, root_files: Option<bool>, show_first: bool) -> bool {
    !sync_all && !tree.sync_all_original && root_files.is_none() && !show_first && tree.only_adds()
}

#[cfg(test)]
/// Whether every newly added folder's size is known and they all fit in `free` (bytes free where they'll go, None when
/// that can't be read). Anything unknown counts as not fitting, so the dry run shows it first.
fn new_folders_fit(tree: &Tree, free: Option<u64>) -> bool {
    new_folders_size(tree).is_some_and(|n| fits_with_room(n, free))
}

/// What the newly added folders hold in all, or None when a size isn't known.
fn new_folders_size(tree: &Tree) -> Option<u64> {
    let mut total: u64 = 0;
    for p in tree.newly_added() {
        let (parent, name) = p.rsplit_once('/').unwrap_or(("", p));
        let parent = if parent.is_empty() { "/" } else { parent };
        let size = tree
            .cache
            .get(parent)
            .and_then(|kids| kids.iter().find(|e| e.name == name))
            .and_then(|e| e.size);
        total = total.saturating_add(size?);
    }
    Some(total)
}

/// Whether `total` bytes fit in `free` (None: not known) with room to spare: a nearly full disk still gets the dry run
/// and its space warning.
fn fits_with_room(total: u64, free: Option<u64>) -> bool {
    free.is_some_and(|free| total.saturating_add((total / 20).max(1 << 30)) <= free)
}

#[cfg(test)]
/// Whether the folder `path` (as in the tree, "/A/B") holds anything on this computer that didn't sync before. OneDrive
/// ignores letter case and this computer doesn't, so a name on the way there that differs only in case ("docs" next to
/// the online "Docs") counts too: the sync engine would meet it. Anything that can't be read counts as well.
fn has_unsynced_local_items(tree: &Tree, sync_dir: &Path, path: &str) -> bool {
    local_items_in(sync_dir, path, &|p| tree.covered_before(p))
}

/// As has_unsynced_local_items, with `covered_before` telling which folders synced before.
fn local_items_in(sync_dir: &Path, path: &str, covered_before: &dyn Fn(&str) -> bool) -> bool {
    let mut dir = sync_dir.to_path_buf();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        let kids = match fs::read_dir(&dir) {
            Ok(k) => k,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        };
        let mut exact = false;
        for k in kids {
            let Ok(k) = k else { return true };
            let name = k.file_name();
            let Some(name) = name.to_str() else {
                return true;
            };
            if name == part {
                exact = true;
            } else if name.to_lowercase() == part.to_lowercase() {
                return true;
            }
        }
        if !exact {
            return false;
        }
        dir.push(part);
    }
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    entries.into_iter().any(|e| {
        let Ok(e) = e else { return true };
        let name = e.file_name();
        let Some(name) = name.to_str() else {
            return true;
        };
        // a folder that synced already (the rule moved up to its parent) is not new
        !(e.file_type().is_ok_and(|t| t.is_dir()) && covered_before(&format!("{path}/{name}")))
    })
}

// ---------------------------------------------------------------- one folder more, without the window (--add-folder)

/// Why a folder wasn't added. Nothing was changed.
#[derive(Debug, PartialEq)]
pub enum NotAdded {
    /// No such folder in OneDrive, or OneDrive can't be asked
    Unknown(String),
    /// Signed out, still syncing, an error, a resync running or a preview open: not now
    NotNow,
    /// The folder list has rules of its own that decide about it, or full resyncs are turned off: the Folders tab's work
    ByHand,
    /// Files that don't sync are in that folder on this computer: the Folders tab shows first what happens to them
    FilesThere,
    NoSpace,
    NoDrive,
    Failed(String),
}

impl NotAdded {
    /// One word for programs that ask (Photos).
    pub fn word(&self) -> &'static str {
        match self {
            NotAdded::Unknown(_) => "unknown",
            NotAdded::NotNow => "not-now",
            NotAdded::ByHand => "by-hand",
            NotAdded::FilesThere => "files-there",
            NotAdded::NoSpace => "no-space",
            NotAdded::NoDrive => "no-drive",
            NotAdded::Failed(_) => "failed",
        }
    }
}

/// The folder list with `path` added, or None when it syncs already.
fn with_folder(rules: Vec<String>, path: &str) -> Result<Option<Tree>, NotAdded> {
    let mut t = Tree::from_rules(rules);
    // a rule for files by their ending ("!*.tmp") says nothing about folders; any other pattern might
    let about_files = |r: &String| {
        r.strip_prefix(['!', '-'])
            .and_then(|r| r.strip_prefix("*."))
            .is_some_and(|end| !end.contains(['/', '*', '?', '[']))
    };
    let everything = |r: &String| core::is_everything(r);
    if !(t.extra_rules.iter()).all(|r| about_files(r) || everything(r))
        || t.excluded_above(path).is_some()
    {
        return Err(NotAdded::ByHand);
    }
    // (all of it, but what's left out by name)
    if t.covered(path)
        || (t.sync_all_original || t.extra_rules.iter().any(everything))
            && !t.excluded.contains_key(path)
    {
        return Ok(None);
    }
    // (or a list that only leaves things out, which syncs nothing: most likely not what was meant)
    if t.sync_all_original || t.selected.is_empty() {
        return Err(NotAdded::ByHand);
    }
    t.tick(path);
    if !(t.covered(path) && t.only_adds()) {
        return Err(NotAdded::ByHand);
    }
    Ok(Some(t))
}

/// Adds one online folder ("/A/B") to what syncs, as the Folders tab does when folders are only added: the same checks,
/// recovery record, safety copy and full resync. `more`: bytes about to be moved into it. `check`: only says whether it
/// could be. Ok(false): it syncs already.
pub fn add_folder(
    acc: &AccountInfo,
    phase: Phase,
    path: &str,
    more: u64,
    check: bool,
) -> Result<bool, NotAdded> {
    let failed = |e: std::io::Error| NotAdded::Failed(e.to_string());
    // (held from before the list is read, so that nobody else changes it meanwhile)
    if core::account_busy(&acc.confdir) || interrupted_preview_pending() {
        return Err(NotAdded::NotNow);
    }
    let busy = if check {
        None
    } else {
        Some(core::BusyMarker::try_new(&acc.confdir).map_err(|_| NotAdded::NotNow)?)
    };
    let settings = localfolders::Rules::load(&acc.confdir);
    if settings.leaves_out(path) {
        return Err(NotAdded::ByHand);
    }
    // (asked before "it syncs already": the sync engine leaves these out of "Sync everything" too)
    if localfolders::shared_off(&acc.kind, &acc.confdir) && shared_online(acc, path)? {
        return Err(NotAdded::ByHand);
    }
    let rules = core::read_sync_list(&acc.confdir).map_err(failed)?;
    // (in a storage that's only connected to the server just what's ticked in it syncs, not what's ticked around it)
    if acc.is_nextcloud() {
        let unknown = |e: String| NotAdded::Unknown(e);
        let cloud = acc.nextcloud().map_err(unknown)?;
        if let Some(top) = cloud.storage_of(path).map_err(|e| unknown(e.words))? {
            let scope = drivedeck_sync::scope::Scope::load(&acc.confdir).map_err(failed)?;
            return match scope.folder_in(path.trim_matches('/'), Some(&top)) {
                drivedeck_sync::scope::In::Yes => Ok(false),
                _ => Err(NotAdded::ByHand),
            };
        }
    }
    let Some(mut tree) = with_folder(rules.clone(), path)? else {
        return Ok(false);
    };
    let prefs = AppSettings::load().prefs(&acc.confdir);
    if !prefs.allow_resync.unwrap_or(true) {
        return Err(NotAdded::ByHand);
    }
    if core::drive_missing(acc).is_some() {
        return Err(NotAdded::NoDrive);
    }
    if !acc.signed_in || phase != Phase::UpToDate || core::resync_running(&acc.confdir) {
        return Err(NotAdded::NotNow);
    }
    let size = match online_folder(acc, path) {
        // (OneDrive doesn't mind capitals, but the client's folder list does)
        Ok((n, Some(written))) if written != path => {
            if settings.leaves_out(&written) {
                return Err(NotAdded::ByHand);
            }
            match with_folder(rules, &written)? {
                Some(t) => tree = t,
                None => return Ok(false),
            }
            n
        }
        Ok((n, _)) => n,
        // (one that is about to be made)
        Err((404, _)) if check => 0,
        Err((_, e)) => return Err(NotAdded::Unknown(e)),
    };
    // (what syncs already is here already)
    let here: u64 = inside(&tree.original, path)
        .filter_map(|p| Some(online_folder(acc, p).ok()?.0))
        .sum();
    let size = size.saturating_sub(here);
    let checks = SkipChecks {
        size: size.saturating_add(more),
        added: tree.newly_added().into_iter().map(String::from).collect(),
        selected: tree.original.clone(),
        excluded: tree.excluded_original.clone(),
        apart: tree.apart.clone(),
        account: acc.clone(),
    };
    let limit = Duration::from_secs(60);
    let size = checks.size;
    match checks.pass_unless(&AtomicBool::new(false), limit, limit, || {}) {
        SkipOutcome::Pass => {}
        // (the drive answered, so it can be asked)
        SkipOutcome::Show if !fits_with_room(size, core::free_space(&acc.sync_dir)) => {
            return Err(NotAdded::NoSpace);
        }
        SkipOutcome::Show => return Err(NotAdded::FilesThere),
        SkipOutcome::NotResponding | SkipOutcome::Cancelled => return Err(NotAdded::NoDrive),
    }
    let Some(busy) = busy else { return Ok(true) };

    let mut snapshot = Vec::with_capacity(SNAPSHOT_FILES.len());
    for name in SNAPSHOT_FILES {
        let file = acc.confdir.join(name);
        let data = match fs::read(&file) {
            Ok(d) => Some(d),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(failed(e)),
        };
        snapshot.push((file, data));
    }
    let p = Preview {
        key: acc.key(),
        title: "Change synced folders".into(),
        unit: acc.unit.clone(),
        was_active: acc
            .unit
            .as_deref()
            .is_some_and(|u| core::unit_state(u).active),
        snapshot,
        out: Arc::default(),
        cancelled: Arc::default(),
        running: false,
        folders_changed: true,
        mode: PreviewMode::Resync,
        note: String::new(),
        _busy: busy,
    };
    save_pending_preview(&p).map_err(NotAdded::Failed)?;
    let ready = match &p.unit {
        Some(u) => match core::systemctl(&["stop", u]) {
            (true, _) => Ok(()),
            (false, e) => Err(e.trim().to_string()),
        },
        None => Ok(()),
    }
    .and_then(|()| {
        core::write_sync_list(&acc.confdir, &tree.rule_lines()).map_err(|e| e.to_string())
    });
    let done = match ready {
        Ok(()) => apply_preview_in_background(p, Some(acc.clone())),
        Err(e) => {
            let r = rollback_preview_apply(p, e);
            if matches!(r, PreviewApplyResult::Failed(_)) {
                let _ = clear_pending_preview();
            }
            r
        }
    };
    match done {
        PreviewApplyResult::Started { .. } => Ok(true),
        PreviewApplyResult::Failed(e) => Err(NotAdded::Failed(e)),
        // (nobody has a preview open here: back to how it was. If even that fails, its record stays, and
        // the tray or the window puts it right)
        PreviewApplyResult::KeepPreview(p, e) => match rollback_preview_apply(p, e) {
            PreviewApplyResult::KeepPreview(_, e) => Err(NotAdded::Failed(e)),
            PreviewApplyResult::Failed(e) => {
                let _ = clear_pending_preview();
                Err(NotAdded::Failed(e))
            }
            _ => Err(NotAdded::Failed(String::new())),
        },
        PreviewApplyResult::Restored => Err(NotAdded::Failed(String::new())),
    }
}

/// The outermost of these folders that are inside `path`.
fn inside<'a>(
    folders: &'a std::collections::BTreeSet<String>,
    path: &'a str,
) -> impl Iterator<Item = &'a str> {
    let below = |p: &str, top: &str| p.strip_prefix(top).is_some_and(|r| r.starts_with('/'));
    folders
        .iter()
        .filter(move |p| below(p, path) && !folders.iter().any(|q| below(p, q) && below(q, path)))
        .map(String::as_str)
}

/// Whether an online folder is one that somebody shared, or is inside one.
fn shared_online(acc: &AccountInfo, path: &str) -> Result<bool, NotAdded> {
    use drivedeck_core::cloud;
    let token = graph::token(&acc.confdir).map_err(NotAdded::Unknown)?;
    let drive = cloud::drive(&token, acc.drive_id.as_deref());
    in_share(path, |above| {
        let url = format!("{drive}/root:/{above}?$select=id,remoteItem");
        cloud::json(&token, &url).map_err(|e| (e.status, e.words))
    })
    .map_err(NotAdded::Unknown)
}

/// Looks at each folder on the way down to `path`, from the top: one that somebody shared is a shortcut there, and what's
/// inside it isn't.
fn in_share(
    path: &str,
    mut look: impl FnMut(&str) -> Result<serde_json::Value, (u16, String)>,
) -> Result<bool, String> {
    let mut above = String::new();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        if !above.is_empty() {
            above.push('/');
        }
        above.push_str(&drivedeck_core::cloud::part(part));
        match look(&above) {
            Ok(item) if graph::is_shared(&item) => return Ok(true),
            Ok(_) => {}
            // (not there yet, and so nothing below it)
            Err((404, _)) => return Ok(false),
            Err((_, e)) => return Err(e),
        }
    }
    Ok(false)
}

/// How much an online folder holds and its path as OneDrive writes it, or the reply's number and why not.
fn online_folder(acc: &AccountInfo, path: &str) -> Result<(u64, Option<String>), (u16, String)> {
    use drivedeck_core::cloud;
    if acc.is_nextcloud() {
        let a = acc.nextcloud().map_err(|e| (0, e))?;
        let size = a.folder_size(path.trim_matches('/'));
        return size
            .map(|n| (n, Some(path.to_string())))
            .map_err(|e| (e.status, e.words));
    }
    let token = graph::token(&acc.confdir).map_err(|e| (0, e))?;
    let parts: Vec<String> = path
        .split('/')
        .filter(|p| !p.is_empty())
        .map(cloud::part)
        .collect();
    let url = format!(
        "{}/root:/{}?$select=size,folder,name,parentReference,remoteItem",
        cloud::drive(&token, acc.drive_id.as_deref()),
        parts.join("/")
    );
    let v = cloud::json(&token, &url).map_err(|e| (e.status, e.words))?;
    match graph::folder_details(&v) {
        Some((_, Some(n))) => Ok((n, as_written(path, &v))),
        _ => Err((400, "that isn't a folder".into())),
    }
}

/// The folder's path from Microsoft's reply. None when that isn't the same one but for capitals.
fn as_written(path: &str, v: &serde_json::Value) -> Option<String> {
    let up = v["parentReference"]["path"]
        .as_str()?
        .split_once("root:")?
        .1;
    let up = String::from_utf8(core::percent_decode(up)).ok()?;
    let there = format!("{}/{}", up.trim_end_matches('/'), v["name"].as_str()?);
    (there.to_lowercase() == path.to_lowercase()).then_some(there)
}

// ---------------------------------------------------------------- resync preview

struct PreviewChange {
    sync_list: Option<Vec<String>>,
    config: Vec<(String, Option<String>)>,
    mode: PreviewMode,
    /// Show what it would do first. Without one the change is made and the sync started at once (the same safety copy,
    /// recovery record and drive check as after a dry run).
    dry_run: bool,
    /// Without a dry run: what must hold for that, else the dry run is made after all
    checks: Option<SkipChecks>,
    /// Added to the dry run's summary
    note: String,
    /// Held since before: nothing else may start the account's sync until the preview has it
    busy: Option<core::BusyMarker>,
}

#[derive(Clone, Copy, PartialEq)]
enum PreviewMode {
    /// A full resync (changed settings or folders, or getting deleted items back)
    Resync,
    /// Letting a big delete go ahead online
    ForceDelete,
    /// An ordinary sync with changed settings (the direction)
    Check,
}

impl PreviewMode {
    fn client_args(self) -> &'static [&'static str] {
        match self {
            PreviewMode::Resync => &["--sync", "--resync", "--resync-auth"],
            PreviewMode::ForceDelete => &["--sync", "--force"],
            PreviewMode::Check => &["--sync"],
        }
    }
}

const SNAPSHOT_FILES: [&str; 5] = [
    "config",
    "sync_list",
    ".config.hash",
    ".sync_list.hash",
    ".config.backup",
];

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

const MAX_PREVIEW_LINE: usize = 8192;
const MAX_CAPTURE_BYTES: usize = 1024 * 1024;
const CAPTURE_HEAD_BYTES: usize = 4096;
const CAPTURE_TAIL_BYTES: usize = MAX_CAPTURE_BYTES / 2;
const CAPTURE_OMITTED: &str = "\n[…earlier output omitted…]\n";

#[derive(Clone, Default)]
struct PreviewLog {
    last_line: String,
    tail: std::collections::VecDeque<String>,
    downloads: u64,
    uploads: u64,
    online_deletions: u64,
    local_deletions: u64,
    moves: u64,
    online_samples: Vec<String>,
    local_samples: Vec<String>,
    /// Folders that go to the Trash: the client only names the folder (without the Trash it names
    /// each item in it)
    trashed_folders: Vec<String>,
    errors: u64,
    first_error: Option<String>,
}

impl PreviewLog {
    fn observe(&mut self, line: &str) {
        let line = drivedeck_sync::lines::as_onedrive(line.trim());
        let line = line.as_ref();
        if !line.is_empty() {
            self.last_line = line.chars().take(110).collect();
            if self.tail.len() == 6 {
                self.tail.pop_front();
            }
            self.tail.push_back(line.chars().take(512).collect());
        }
        let number = |prefix: &str| {
            line.strip_prefix(prefix)
                // (ours says which one after it: "1 (Trips/a.jpg)")
                .and_then(|n| n.split_whitespace().next()?.parse::<u64>().ok())
        };
        if let Some(n) = number("Number of items to download from Microsoft OneDrive:") {
            self.downloads = self.downloads.saturating_add(n);
        } else if let Some(n) = number("New items to upload to Microsoft OneDrive:") {
            self.uploads = self.uploads.saturating_add(n);
        } else if let Some(path) = line.strip_prefix("Deleting item from Microsoft OneDrive: ") {
            self.online_deletions = self.online_deletions.saturating_add(1);
            add_preview_sample(&mut self.online_samples, path);
        } else if let Some(path) = line
            .strip_prefix("Deleting local file: ")
            .or_else(|| line.strip_prefix("Deleting local directory: "))
            // with the Trash on
            .or_else(|| {
                line.strip_prefix("Moving this local file to the configured 'Recycle Bin': ")
            })
            .or_else(|| line.strip_prefix(FOLDER_TO_TRASH))
            // "download only" cleaning up what isn't online
            .or_else(|| line.strip_prefix("Attempting removal of local file: "))
            .or_else(|| line.strip_prefix("Attempting removal of local directory: "))
        {
            self.local_deletions = self.local_deletions.saturating_add(1);
            if line.starts_with(FOLDER_TO_TRASH) {
                self.trashed_folders.push(path.to_string());
            }
            add_preview_sample(&mut self.local_samples, path);
        } else if line.starts_with("Would move: ") {
            self.moves = self.moves.saturating_add(1);
        } else if line.starts_with("ERROR") {
            self.errors = self.errors.saturating_add(1);
            if self.first_error.is_none() {
                self.first_error = Some(line.chars().take(512).collect());
            }
        }
    }
}

const FOLDER_TO_TRASH: &str = "Moving this local directory to the configured 'Recycle Bin': ";

/// Counts what's inside the folders that go to the Trash as deleted too. Once the dry run has ended:
/// a big folder takes a while, and nothing may wait on the log meanwhile.
fn count_trashed_folders(out: &Mutex<PreviewLog>, sync_dir: &Path, cancelled: &AtomicBool) {
    fn count(dir: &Path, cancelled: &AtomicBool) -> u64 {
        let Ok(items) = fs::read_dir(dir) else {
            return 0;
        };
        items
            .flatten()
            .take_while(|_| !cancelled.load(Ordering::SeqCst))
            .map(|e| match e.file_type() {
                Ok(t) if t.is_dir() => 1 + count(&e.path(), cancelled),
                _ => 1,
            })
            .sum()
    }
    let folders = std::mem::take(&mut out.lock().unwrap().trashed_folders);
    let inside: u64 = folders
        .iter()
        .map(|f| count(&sync_dir.join(f), cancelled))
        .sum();
    let mut out = out.lock().unwrap();
    out.local_deletions = out.local_deletions.saturating_add(inside);
}

fn add_preview_sample(samples: &mut Vec<String>, path: &str) {
    if samples.len() < 8 {
        let path = path.split(" ... ").next().unwrap_or(path).trim();
        let path = path.strip_prefix("./").unwrap_or(path);
        let path: String = path.chars().take(512).collect();
        samples.push(core::a_name(&path));
    }
}

/// Captures a dry run as totals and a short tail instead of keeping one line per file.
fn spawn_preview_capture(
    mut cmd: Command,
    out: Arc<Mutex<PreviewLog>>,
) -> std::io::Result<(Child, Vec<std::thread::JoinHandle<()>>)> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|p| Box::new(p) as _),
        child.stderr.take().map(|p| Box::new(p) as _),
    ];
    let mut readers = Vec::new();
    for mut pipe in pipes.into_iter().flatten() {
        let out = out.clone();
        readers.push(std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut line = Vec::new();
            let mut lines = Vec::new();
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                for byte in &buf[..n] {
                    if *byte == b'\n' {
                        lines.push(String::from_utf8_lossy(&line).trim_end().to_string());
                        line.clear();
                    } else if line.len() < MAX_PREVIEW_LINE {
                        line.push(*byte);
                    }
                }
                if !lines.is_empty() {
                    let mut out = out.lock().unwrap();
                    for line in lines.drain(..) {
                        out.observe(&line);
                    }
                }
            }
            if !line.is_empty() {
                out.lock().unwrap().observe(&String::from_utf8_lossy(&line));
            }
        }));
    }
    Ok((child, readers))
}

/// Starts `cmd`, appending everything it prints (stdout and stderr) to `out` as it arrives.
/// Keeps the start and a bounded tail: sign-in prompts/errors and installer failures remain
/// available without retaining an installer's full build log. Reads raw chunks so prompts
/// without a newline show up too.
fn append_capture(out: &mut String, chunk: &str) {
    out.push_str(chunk);
    if out.len() <= MAX_CAPTURE_BYTES {
        return;
    }
    let head_end = out
        .char_indices()
        .find_map(|(i, _)| (i >= CAPTURE_HEAD_BYTES).then_some(i))
        .unwrap_or(out.len());
    let tail_at = out.len().saturating_sub(CAPTURE_TAIL_BYTES);
    let tail_start = out
        .char_indices()
        .find_map(|(i, _)| (i >= tail_at).then_some(i))
        .unwrap_or(out.len());
    let head = out[..head_end].to_string();
    let tail = out[tail_start..].to_string();
    out.clear();
    out.reserve(head.len() + CAPTURE_OMITTED.len() + tail.len());
    out.push_str(&head);
    out.push_str(CAPTURE_OMITTED);
    out.push_str(&tail);
}

/// The reader threads come back as well: a caller that reads `out` once the program has ended
/// lets them finish first (`finish_reading`), or the last lines may not be in yet.
fn spawn_capture(
    mut cmd: Command,
    out: Arc<Mutex<String>>,
    with_stdin: bool,
) -> std::io::Result<(Child, Option<ChildStdin>, Vec<std::thread::JoinHandle<()>>)> {
    let stdin = if with_stdin {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    let mut child = cmd
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|p| Box::new(p) as _),
        child.stderr.take().map(|p| Box::new(p) as _),
    ];
    let mut readers = Vec::new();
    for mut pipe in pipes.into_iter().flatten() {
        let out = out.clone();
        readers.push(std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 {
                    break;
                }
                append_capture(
                    &mut out.lock().unwrap(),
                    &String::from_utf8_lossy(&buf[..n]),
                );
            }
        }));
    }
    let stdin = child.stdin.take();
    Ok((child, stdin, readers))
}

/// Gives the reader threads up to two seconds to take in the last of the output. Not longer: a
/// program the command left running in the background can hold the pipes open for good.
fn finish_reading(readers: Vec<std::thread::JoinHandle<()>>) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    for r in readers {
        while !r.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if r.is_finished() {
            let _ = r.join();
        }
    }
}

fn start_preview(ctx: &Shared, acc: &AccountInfo, title: &str, change: PreviewChange) {
    if ctx.borrow().preview.is_some()
        || ctx.borrow().preview_starting.is_some()
        || ctx.borrow().preview_finishing
    {
        return;
    }
    // the drive with the OneDrive folder is away: the client would see an empty folder
    if let Some(drive) = core::drive_missing(acc) {
        ctx.borrow().ui().set_s_msg(ss(crate::tr!(
            "The drive with this account's OneDrive folder ({}) isn't connected. Syncing starts again by itself when it is back.",
            drive.display()
        )));
        return;
    }
    let unit = acc.unit.clone();
    let cancelled = Arc::new(AtomicBool::new(false));
    let acc = acc.clone();
    let title = title.to_string();
    ctx.borrow_mut().preview_starting = Some(cancelled.clone());
    let ui = ctx.borrow().ui();
    ui.set_p_title(ss(crate::tr!(title)));
    ui.set_p_text(ss(crate::tr!("Preparing the preview…")));
    ui.set_p_live(ss(crate::tr!("Checking the sync service…")));
    ui.set_p_busy(true);
    ui.set_p_can_apply(false);
    ui.set_p_visible(true);
    let cancel_for_done = cancelled.clone();
    bg(
        move || unit.as_deref().is_some_and(|u| core::unit_state(u).active),
        move |ctx, was_active| {
            let current = ctx
                .borrow()
                .preview_starting
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &cancel_for_done));
            if !current {
                return;
            }
            ctx.borrow_mut().preview_starting = None;
            if cancel_for_done.load(Ordering::Acquire) {
                ctx.borrow().ui().set_p_visible(false);
                return;
            }
            start_preview_ready(ctx, &acc, &title, change, was_active);
        },
    );
}

/// The preview couldn't start: its "Preparing…" overlay goes, so the reason (on the page) can be
/// read and the window used; Cancel would have had nothing to cancel.
fn close_preview_overlay(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    ui.set_p_busy(false);
    ui.set_p_visible(false);
}

fn start_preview_ready(
    ctx: &Shared,
    acc: &AccountInfo,
    title: &str,
    mut change: PreviewChange,
    was_active: bool,
) {
    let unit = acc.unit.clone();
    // set when it goes ahead without a dry run
    let skipped = Arc::new(AtomicBool::new(false));
    let skipped_seen = skipped.clone();
    let out = Arc::new(Mutex::new(PreviewLog::default()));
    let cancelled = Arc::new(AtomicBool::new(false));
    let confdir = acc.confdir.clone();
    let sync_dir = acc.sync_dir.clone();
    let held = change.busy.take().map(Ok);
    let busy = match held.unwrap_or_else(|| core::BusyMarker::try_new(&confdir)) {
        Ok(marker) => marker,
        Err(e) => {
            ctx.borrow().ui().set_s_msg(ss(crate::tr!(
                "Couldn't protect this account from a second sync process, so the preview was not started: {}",
                e
            )));
            close_preview_overlay(ctx);
            return;
        }
    };
    let mut snapshot = Vec::with_capacity(SNAPSHOT_FILES.len());
    for name in SNAPSHOT_FILES {
        let path = confdir.join(name);
        let data = match fs::read(&path) {
            Ok(data) => Some(data),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                ctx.borrow().ui().set_s_msg(ss(crate::tr!(
                    "Couldn't safely prepare the preview because {} couldn't be read: {}",
                    path.display(),
                    e
                )));
                close_preview_overlay(ctx);
                return;
            }
        };
        snapshot.push((path, data));
    }
    {
        let ui = ctx.borrow().ui();
        ui.set_p_title(ss(crate::tr!(title)));
        ui.set_p_text(ss(crate::tr!(match change.mode {
            PreviewMode::Resync if !change.dry_run => "Adding the folders. You are only adding folders, so there is no dry run first: syncing starts in a moment. Large accounts can take several minutes.",
            PreviewMode::Resync => "Checking what a full resync would do. Nothing is changed while this runs — it's a dry run. Large accounts can take several minutes.",
            PreviewMode::ForceDelete => "Checking what syncing with the deletions would do. Nothing is changed while this runs — it's a dry run.",
            PreviewMode::Check => "Checking what syncing with the new settings would do. Nothing is changed while this runs — it's a dry run.",
        })));
        ui.set_p_warn(ss(""));
        ui.set_p_live(ss(crate::tr!(if was_active {
            "Pausing background sync…"
        } else {
            "Starting…"
        })));
        ui.set_p_busy(true);
        ui.set_p_can_apply(false);
        ui.set_p_visible(true);
    }
    ctx.borrow_mut().preview = Some(Preview {
        key: acc.key(),
        title: title.into(),
        unit: unit.clone(),
        was_active,
        snapshot,
        out: out.clone(),
        cancelled: cancelled.clone(),
        running: true,
        folders_changed: change.sync_list.is_some(),
        mode: change.mode,
        note: change.note.clone(),
        _busy: busy,
    });
    let save_result = ctx
        .borrow()
        .preview
        .as_ref()
        .map(save_pending_preview)
        .unwrap_or_else(|| {
            Err(crate::tr!(
                "Preview state disappeared before it could be saved."
            ))
        });
    if let Err(e) = save_result {
        ctx.borrow_mut().preview.take();
        let ui = ctx.borrow().ui();
        ui.set_p_visible(false);
        ui.set_p_busy(false);
        ui.set_s_msg(ss(crate::tr!(
            "Couldn't safely start the preview because its recovery record couldn't be saved: {}",
            e
        )));
        return;
    }
    bg(
        move || -> Result<bool, String> {
            if let Some(u) = &unit {
                let (ok, err) = core::systemctl(&["stop", u]);
                if !ok {
                    return Err(crate::tr!(
                        "Couldn't pause the sync engine, so no preview was run: {}",
                        err.trim()
                    ));
                }
            }
            if cancelled.load(Ordering::SeqCst) {
                return Ok(false);
            }
            if let Some(list) = &change.sync_list {
                core::write_sync_list(&confdir, list)
                    .map_err(|e| crate::tr!("Couldn't write the folder list: {}", e))?;
            }
            if !change.config.is_empty() {
                let mut cfg = ClientConfig::load(&confdir);
                for (k, v) in &change.config {
                    cfg.set(k, v.as_deref());
                }
                cfg.save()
                    .map_err(|e| crate::tr!("Couldn't write the settings: {}", e))?;
            }
            if !change.dry_run {
                match change.checks.map_or(SkipOutcome::Pass, |c| {
                    c.pass_unless(
                        &cancelled,
                        Duration::from_secs(30),
                        Duration::from_secs(300),
                        || {
                            let _ = slint::invoke_from_event_loop(|| {
                                with_ctx(|c| {
                                    c.borrow().ui().set_p_live(ss(crate::tr!(
                                        "Still checking: the drive with your OneDrive folder is slow to answer…"
                                    )))
                                })
                            });
                        },
                    )
                }) {
                    SkipOutcome::Pass => {
                        skipped.store(true, Ordering::SeqCst);
                        return Ok(true);
                    }
                    SkipOutcome::Show => {}
                    SkipOutcome::Cancelled => return Ok(false),
                    SkipOutcome::NotResponding => {
                        return Err(crate::tr!(
                            "The drive with your OneDrive folder isn't responding, so nothing was changed. Your previous settings come back when you close this. Check the drive, then try again."
                        ));
                    }
                }
                // the checks want it shown first after all
                let _ = slint::invoke_from_event_loop(|| {
                    with_ctx(|c| {
                        c.borrow().ui().set_p_text(ss(crate::tr!(
                            "Checking what a full resync would do. Nothing is changed while this runs — it's a dry run. Large accounts can take several minutes."
                        )))
                    })
                });
            }
            let mut cmd = core::sync_command(&confdir);
            cmd.arg("--confdir")
                .arg(&confdir)
                .args(change.mode.client_args())
                .args(["--dry-run", "--verbose"]);
            let (mut child, readers) = spawn_preview_capture(cmd, out.clone())
                .map_err(|e| crate::tr!("Couldn't start the sync engine: {}", e))?;
            let child_pid = child.id();
            let raw_fd =
                unsafe { libc::syscall(libc::SYS_pidfd_open, child_pid as libc::pid_t, 0) };
            let pidfd = if raw_fd >= 0 {
                // SAFETY: pidfd_open returned a new owned file descriptor.
                Some(unsafe { OwnedFd::from_raw_fd(raw_fd as i32) })
            } else {
                None
            };
            let mut cancel_sent = false;
            let ok = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status.success(),
                    Err(_) => {
                        let _ = child.wait();
                        break false;
                    }
                    Ok(None) => {}
                }
                if cancelled.load(Ordering::SeqCst) && !cancel_sent {
                    if let Some(fd) = &pidfd {
                        // SAFETY: this pidfd refers to this child, even if it has just exited.
                        unsafe {
                            libc::syscall(
                                libc::SYS_pidfd_send_signal,
                                fd.as_raw_fd(),
                                libc::SIGTERM,
                                std::ptr::null::<libc::siginfo_t>(),
                                0,
                            );
                        }
                    } else {
                        // This worker is the only code that reaps the child. Since try_wait just
                        // reported it still running, its PID cannot have been reused.
                        unsafe {
                            libc::kill(child_pid as libc::pid_t, libc::SIGTERM);
                        }
                    }
                    cancel_sent = true;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            finish_reading(readers);
            count_trashed_folders(&out, &sync_dir, &cancelled);
            Ok(ok)
        },
        move |ctx, r| {
            let mut c = ctx.borrow_mut();
            let Some(p) = c.preview.as_mut() else { return };
            p.running = false;
            if p.cancelled.load(Ordering::SeqCst) {
                drop(c);
                finish_cancel(ctx);
                return;
            }
            // nothing to show: go ahead as if Apply had been pressed
            if skipped_seen.load(Ordering::SeqCst) && matches!(r, Ok(true)) {
                drop(c);
                preview_apply(ctx);
                return;
            }
            let output = p.out.lock().unwrap().clone();
            let folders_changed = p.folders_changed;
            let note = p.note.clone();
            let ui = c.ui();
            ui.set_p_busy(false);
            match r {
                Ok(ok) => {
                    let mut s = summarize_preview(&output, ok, folders_changed);
                    if s.can_apply && !note.is_empty() {
                        s.text = format!("{}\n\n{note}", s.text.trim_end());
                    }
                    ui.set_p_text(ss(s.text));
                    ui.set_p_warn(ss(s.warn));
                    ui.set_p_can_apply(s.can_apply);
                }
                Err(e) => {
                    ui.set_p_text(ss(e));
                    ui.set_p_can_apply(false);
                }
            }
        },
    );
}

struct Summary {
    text: String,
    warn: String,
    can_apply: bool,
}

#[cfg(test)]
fn summarize(output: &str, ok: bool, folders_changed: bool) -> Summary {
    let mut log = PreviewLog::default();
    for line in output.lines() {
        log.observe(line);
    }
    summarize_preview(&log, ok, folders_changed)
}

fn summarize_preview(output: &PreviewLog, ok: bool, folders_changed: bool) -> Summary {
    if !ok {
        let detail = output.first_error.as_deref().map_or_else(
            || {
                output
                    .tail
                    .iter()
                    .filter(|l| !l.is_empty())
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            },
            str::to_string,
        );
        return Summary {
            text: "The dry run failed, so nothing was changed. Your previous settings will be restored when you close this.".into(),
            warn: detail,
            can_apply: false,
        };
    }
    let mut text = String::from(
        "Dry run finished — nothing has changed yet. If you apply this, the sync engine will:\n",
    );
    text.push_str(&format!(
        "  •  download {} item(s) to this computer\n",
        output.downloads
    ));
    text.push_str(&format!(
        "  •  upload {} item(s) to OneDrive\n",
        output.uploads
    ));
    // (the OneDrive client doesn't tell of these)
    if output.moves > 0 {
        text.push_str(&format!("  •  move or rename {} item(s)\n", output.moves));
    }
    text.push_str(&format!(
        "  •  delete {} item(s) online\n",
        output.online_deletions
    ));
    text.push_str(&format!(
        "  •  delete {} item(s) on this computer\n",
        output.local_deletions
    ));
    if folders_changed {
        text.push_str(
            "\nFolders you stop syncing stay on this computer; they just stop being kept in sync.",
        );
    }
    let mut warn = String::new();
    for (label, count, samples) in [
        (
            "Online deletions",
            output.online_deletions,
            &output.online_samples,
        ),
        (
            "Deletions on this computer",
            output.local_deletions,
            &output.local_samples,
        ),
    ] {
        if count > 0 {
            warn.push_str(&format!("{label}:\n"));
            for p in samples {
                warn.push_str(&format!("  {p}\n"));
            }
            if count > samples.len() as u64 {
                warn.push_str(&format!("  …and {} more\n", count - samples.len() as u64));
            }
        }
    }
    if output.errors > 0 {
        warn.push_str(&format!(
            "{} warning(s) during the check, e.g.: {}\n",
            output.errors,
            output.first_error.as_deref().unwrap_or("see the sync log")
        ));
    }
    Summary {
        text,
        warn: warn.trim_end().to_string(),
        can_apply: true,
    }
}

fn restore_snapshot(p: &Preview) -> Result<(), String> {
    restore_files(&p.snapshot)?;
    clear_pending_preview().map_err(|e| crate::tr!("Couldn't clear the recovery record: {}", e))
}

fn restore_files(files: &[(PathBuf, Option<Vec<u8>>)]) -> Result<(), String> {
    let mut errors = Vec::new();
    for (path, data) in files {
        match data {
            Some(d) => {
                if let Err(e) = core::atomic_write(path, d) {
                    errors.push(crate::tr!("{}: {}", path.display(), e));
                }
            }
            None => {
                if let Err(e) = fs::remove_file(path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    errors.push(crate::tr!("{}: {}", path.display(), e));
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(crate::tr!(
            "Couldn't restore preview settings: {}",
            errors.join("; ")
        ))
    }
}

/// A preview's trial settings, written down until it's applied or cancelled, so a crash or a
/// logout in the middle doesn't leave them in place (the client would then demand a resync).
#[derive(serde::Serialize, serde::Deserialize)]
struct PendingPreview {
    window_pid: u32,
    #[serde(default)]
    window_start_time: u64,
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
    unit: Option<String>,
    was_active: bool,
    #[serde(default)]
    committed: bool,
}

fn pending_preview_file() -> PathBuf {
    core::app_dir().join("preview-in-progress.json")
}

/// The same once more: one that's damaged can't tell the way back.
fn pending_preview_copy() -> PathBuf {
    pending_preview_file().with_extension("copy")
}

/// None: there is none. The copy counts only while the record itself is there.
fn read_pending_preview() -> Option<Result<PendingPreview, String>> {
    let read = |f: PathBuf| {
        let data = fs::read(f).map_err(|e| (e.kind(), e.to_string()))?;
        serde_json::from_slice::<PendingPreview>(&data)
            .map_err(|e| (std::io::ErrorKind::InvalidData, e.to_string()))
    };
    match read(pending_preview_file()) {
        Ok(p) => Some(Ok(p)),
        Err((std::io::ErrorKind::NotFound, _)) => None,
        Err((_, e)) => Some(read(pending_preview_copy()).map_err(|_| e)),
    }
}

fn write_pending_preview(p: &PendingPreview) -> Result<(), String> {
    let json = serde_json::to_vec(p).map_err(|e| e.to_string())?;
    core::atomic_write(&pending_preview_copy(), &json).map_err(|e| e.to_string())?;
    core::atomic_write(&pending_preview_file(), &json).map_err(|e| e.to_string())
}

fn pending_for(p: &Preview, committed: bool) -> PendingPreview {
    PendingPreview {
        window_pid: std::process::id(),
        window_start_time: core::process_start_time(std::process::id()).unwrap_or(0),
        files: p.snapshot.clone(),
        unit: p.unit.clone(),
        was_active: p.was_active,
        committed,
    }
}

fn save_pending_preview(p: &Preview) -> Result<(), String> {
    // never over another window's record that isn't recovered yet (its account would lose its
    // way back)
    if let Some(Ok(old)) = read_pending_preview()
        && (old.window_pid != std::process::id()
            || old.window_start_time != core::process_start_time(std::process::id()).unwrap_or(0))
    {
        return Err("another preview's recovery isn't finished yet".to_string());
    }
    core::create_private_dir(&core::app_dir()).map_err(|e| e.to_string())?;
    write_pending_preview(&pending_for(p, false))
}

fn mark_pending_committed(p: &Preview) -> Result<(), String> {
    write_pending_preview(&pending_for(p, true))
}

fn clear_pending_preview() -> std::io::Result<()> {
    match fs::remove_file(pending_preview_file()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let _ = fs::remove_file(pending_preview_copy()); // (it says nothing on its own)
    Ok(())
}

/// Puts back the settings of a preview whose window went away without applying or cancelling
/// it. Does nothing while that window is still running.
pub fn recover_interrupted_preview() -> Result<(), String> {
    recover_interrupted_preview_with_states(None)
}

pub(crate) fn recover_interrupted_preview_with_states(
    states: Option<&HashMap<String, core::UnitState>>,
) -> Result<(), String> {
    // one recovery at a time, the tray's and the window's: never one putting back a stale record's
    // files over a new preview the other has started since
    let _lock = fs::create_dir_all(core::app_dir())
        .and_then(|()| {
            fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(core::app_dir().join("preview-recovery.lock"))
        })
        .and_then(|f| f.lock().map(|()| f))
        .map_err(|e| format!("Couldn't lock the preview recovery: {e}"))?;
    let p = match read_pending_preview() {
        None => {
            release_recovery_pins();
            return Ok(());
        }
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            // (the copy is damaged too: there's no way back in them, and as long as it's there no account
            // starts or stops. The client itself asks for a resync where a folder list isn't the one it knows)
            let file = pending_preview_file();
            if let Err(e) = fs::rename(&file, file.with_extension("damaged")) {
                eprintln!("drivedeck: couldn't put the damaged record aside: {e}");
            }
            release_recovery_pins();
            return Err(crate::tr!("The preview recovery record is damaged: {}", e));
        }
    };
    if p.window_pid != std::process::id()
        && let Some(current_start) = core::process_start_time(p.window_pid)
        && (p.window_start_time == 0 || current_start == p.window_start_time)
    {
        return Ok(());
    }
    if p.committed {
        let r = clear_pending_preview()
            .map_err(|e| crate::tr!("Couldn't clear the committed preview record: {}", e));
        if r.is_ok() {
            release_recovery_pins();
        }
        return r;
    }
    let confdir = p.files.first().and_then(|(path, _)| path.parent());
    if let Some(confdir) = confdir {
        let jobs = states.map_or_else(
            || core::running_resync_units(confdir),
            |states| core::running_resync_units_cached(confdir, states),
        );
        for job in jobs {
            let (ok, err) = core::systemctl(&["stop", &job]);
            if !ok {
                pin_recovery_busy(&p);
                return Err(format!(
                    "Couldn't stop the one-time sync job for recovery: {}",
                    err.trim()
                ));
            }
        }
    }
    if let Some(u) = &p.unit
        && (states.and_then(|s| s.get(u).cloned()))
            .unwrap_or_else(|| core::unit_state(u))
            .active
    {
        let (ok, err) = core::systemctl(&["stop", u]);
        if !ok {
            pin_recovery_busy(&p);
            return Err(format!(
                "Couldn't pause syncing to recover preview settings: {}",
                err.trim()
            ));
        }
    }
    if let Err(e) = restore_files(&p.files) {
        pin_recovery_busy(&p);
        return Err(e);
    }
    if let Err(e) = clear_pending_preview() {
        pin_recovery_busy(&p);
        return Err(format!(
            "Settings were restored, but the recovery record couldn't be cleared: {e}"
        ));
    }
    release_recovery_pins();
    if p.was_active
        && let Some(u) = &p.unit
    {
        let (ok, err) = core::systemctl(&["start", u]);
        if !ok {
            return Err(format!(
                "Settings were restored, but syncing couldn't be restarted: {}",
                err.trim()
            ));
        }
    }
    Ok(())
}

fn pin_recovery_busy(p: &PendingPreview) {
    if let Some((path, _)) = p.files.first()
        && let Some(confdir) = path.parent()
        && let Ok(marker) = core::BusyMarker::try_new(confdir)
    {
        // kept until a later recovery succeeds (release_recovery_pins), never for the whole life of
        // the process: the tray retries recovery each round
        if let Ok(mut pins) = RECOVERY_PINS.lock() {
            pins.push(marker);
        }
    }
}

/// Busy markers held for an account whose interrupted preview couldn't be put right yet.
static RECOVERY_PINS: std::sync::Mutex<Vec<core::BusyMarker>> = std::sync::Mutex::new(Vec::new());

pub fn release_recovery_pins() {
    if let Ok(mut pins) = RECOVERY_PINS.lock() {
        pins.clear();
    }
}

/// A preview record left behind whose window is gone (crashed or killed mid dry run) - its trial
/// settings may still be in place: true when there is one to recover.
pub fn interrupted_preview_pending() -> bool {
    pending_preview_file().exists()
}

/// Whose settings a preview has changed for now. Neither: it can't be read, so it may be anyone's.
pub(crate) struct PendingOf {
    confdir: Option<PathBuf>,
    unit: Option<String>,
}

impl PendingOf {
    pub(crate) fn is_about(&self, confdir: &Path, unit: Option<&str>) -> bool {
        match (&self.confdir, &self.unit) {
            (None, None) => true,
            (c, u) => c.as_deref() == Some(confdir) || u.is_some() && u.as_deref() == unit,
        }
    }
}

pub(crate) fn pending_preview_of() -> Option<PendingOf> {
    let p = read_pending_preview()?.ok();
    let first = p.as_ref().and_then(|p| p.files.first());
    Some(PendingOf {
        confdir: first.and_then(|(path, _)| Some(path.parent()?.to_path_buf())),
        unit: p.and_then(|p| p.unit),
    })
}

pub(crate) fn pending_preview_units() -> Vec<String> {
    let Some(Ok(pending)) = read_pending_preview() else {
        return Vec::new();
    };
    let mut units = Vec::new();
    if let Some(unit) = pending.unit {
        units.push(unit);
    }
    if let Some(confdir) = pending.files.first().and_then(|(path, _)| path.parent()) {
        units.push(core::resync_unit(confdir));
        units.push(core::legacy_resync_unit(confdir));
    }
    units
}

fn finish_cancel(ctx: &Shared) {
    let Some(mut p) = ctx.borrow_mut().preview.take() else {
        return;
    };
    p.running = false;
    ctx.borrow_mut().preview_finishing = true;
    let ui = ctx.borrow().ui();
    ui.set_p_busy(true);
    ui.set_p_can_apply(false);
    ui.set_p_live(ss(crate::tr!("Restoring the previous settings…")));
    bg(
        move || {
            let key = p.key.clone();
            match restore_snapshot(&p) {
                Err(e) => PreviewCancelResult::Failed(
                    p,
                    format!(
                        "Settings couldn't be fully restored. Syncing remains paused until recovery succeeds. {e}"
                    ),
                ),
                Ok(()) => {
                    let restart_error = if p.was_active {
                        p.unit.as_deref().and_then(|u| {
                            let (ok, err) = core::systemctl(&["start", u]);
                            (!ok).then_some(err)
                        })
                    } else {
                        None
                    };
                    PreviewCancelResult::Restored { key, restart_error }
                }
            }
        },
        |ctx, result| {
            ctx.borrow_mut().preview_finishing = false;
            let ui = ctx.borrow().ui();
            ui.set_p_busy(false);
            match result {
                PreviewCancelResult::Failed(p, message) => {
                    ui.set_p_can_apply(false);
                    ui.set_p_text(ss(message));
                    ui.set_p_live(ss(""));
                    ctx.borrow_mut().preview = Some(p);
                    ctx.borrow_mut().close_when_idle = false;
                }
                PreviewCancelResult::Restored { key, restart_error } => {
                    ui.set_p_visible(false);
                    if let Some(err) = restart_error {
                        ui.set_s_msg(ss(format!(
                            "Preview settings were restored, but syncing couldn't be restarted: {}",
                            err.trim()
                        )));
                    }
                    let acc = ctx.borrow().account(&key).cloned();
                    if let Some(acc) = acc {
                        load_options(ctx, &acc);
                        load_folders(ctx, &acc, true);
                    }
                    refresh(ctx);
                    if ctx.borrow().close_when_idle {
                        window_hiding();
                        let _ = ctx.borrow().ui().hide();
                    }
                }
            }
        },
    );
}

enum PreviewCancelResult {
    Restored {
        key: String,
        restart_error: Option<String>,
    },
    Failed(Preview, String),
}

fn preview_cancel(ctx: &Shared) {
    if let Some(cancelled) = ctx.borrow_mut().preview_starting.take() {
        cancelled.store(true, Ordering::Release);
        ctx.borrow().ui().set_p_visible(false);
        return;
    }
    let running = {
        let c = ctx.borrow();
        let Some(p) = c.preview.as_ref() else { return };
        p.cancelled.store(true, Ordering::SeqCst);
        p.running
    };
    if running {
        ctx.borrow().ui().set_p_live(ss(crate::tr!("Cancelling…")));
    } else {
        finish_cancel(ctx);
    }
}

fn preview_apply(ctx: &Shared) {
    let Some(p) = ctx.borrow_mut().preview.take() else {
        return;
    };
    let ui = ctx.borrow().ui();
    ui.set_p_busy(true);
    ui.set_p_applying(true);
    ui.set_p_can_apply(false);
    ui.set_p_live(ss(if p.mode == PreviewMode::Resync {
        crate::tr!("Making a safety copy, then starting…")
    } else {
        crate::tr!("Starting sync…")
    }));
    let acc = ctx.borrow().account(&p.key).cloned();
    bg(
        move || apply_preview_in_background(p, acc),
        |ctx, result| {
            let ui = ctx.borrow().ui();
            ui.set_p_busy(false);
            ui.set_p_applying(false);
            match result {
                PreviewApplyResult::Started {
                    title,
                    mode,
                    cleanup,
                    account,
                    safety,
                } => {
                    ui.set_p_visible(false);
                    let mut msg = format!(
                        "{}: {} The status shows when it's done.",
                        title,
                        match mode {
                            PreviewMode::Resync => "full resync started.",
                            PreviewMode::ForceDelete | PreviewMode::Check => "started.",
                        }
                    );
                    if let Err(e) = cleanup {
                        msg.push_str(&format!(" The committed settings are safe, but the recovery record couldn't be cleared: {e}"));
                    }
                    if let Some(copy) = safety {
                        msg.push_str(&format!(
                            " A safety copy of the folder as it was is in {} (it takes no extra space until files change; delete it once you're happy).",
                            copy.display()
                        ));
                    }
                    ui.set_s_msg(ss(msg));
                    ui.set_o_msg(ss(""));
                    if mode == PreviewMode::Resync {
                        ui.set_f_msg(ss(crate::tr!("Resync started.")));
                    }
                    load_folders(ctx, &account, true);
                    refresh(ctx);
                }
                PreviewApplyResult::Failed(message) => {
                    ui.set_p_visible(false);
                    ui.set_s_msg(ss(message));
                    refresh(ctx);
                }
                PreviewApplyResult::Restored => {
                    ui.set_p_visible(false);
                    refresh(ctx);
                }
                PreviewApplyResult::KeepPreview(p, message) => {
                    ui.set_p_visible(true);
                    ui.set_p_busy(false);
                    ui.set_p_can_apply(false);
                    ui.set_p_text(ss(message));
                    ctx.borrow_mut().preview = Some(p);
                }
            }
        },
    );
}

enum PreviewApplyResult {
    Started {
        title: String,
        mode: PreviewMode,
        cleanup: Result<(), String>,
        account: AccountInfo,
        /// Where the safety copy made just before went, if one was
        safety: Option<PathBuf>,
    },
    Failed(String),
    Restored,
    KeepPreview(Preview, String),
}

fn apply_preview_in_background(p: Preview, account: Option<AccountInfo>) -> PreviewApplyResult {
    let Some(acc) = account else {
        return match restore_snapshot(&p) {
            Ok(()) => PreviewApplyResult::Restored,
            Err(e) => PreviewApplyResult::KeepPreview(
                p,
                crate::tr!(
                    "The account disappeared and preview settings couldn't be restored: {}",
                    e
                ),
            ),
        };
    };
    // the drive with the OneDrive folder went while the preview was open: nothing is run
    if let Some(drive) = core::drive_missing(&acc) {
        return PreviewApplyResult::KeepPreview(
            p,
            crate::tr!(
                "The drive with this account's OneDrive folder ({}) isn't connected. Syncing starts again by itself when it is back.",
                drive.display()
            ),
        );
    }
    let job = core::resync_unit(&acc.confdir);
    // and if it goes while the job runs, systemd stops the job, as it does the sync service
    let drive_binding: Vec<String> = core::drive_guard_of(&acc)
        .map(|point| {
            // systemd-run reads -p values with C escapes: the name's own backslashes (\x2d) are doubled
            let unit = crate::driveguard::mount_unit(&point).replace('\\', "\\\\");
            vec![
                "-p".to_string(),
                format!("BindsTo={unit}"),
                "-p".to_string(),
                format!("After={unit}"),
            ]
        })
        .unwrap_or_default();
    // a full resync re-decides every file: keep a quick reflink copy first where the drive can
    let safety = if p.mode == PreviewMode::Resync {
        let others: Vec<PathBuf> = core::discover_including_hidden(&AppSettings::load())
            .into_iter()
            .filter(|a| a.confdir != acc.confdir)
            .map(|a| a.sync_dir)
            .collect();
        crate::folderchecks::safety_copy(&acc.sync_dir, &others).unwrap_or(None)
    } else {
        None
    };
    let (client, first) =
        core::sync_program(&acc.confdir).unwrap_or_else(|| (PathBuf::from("onedrive"), &[]));
    let mut script = format!(
        "{}{} --confdir {} {}",
        sh_quote(&client.to_string_lossy()),
        first.iter().map(|f| format!(" {f}")).collect::<String>(),
        sh_quote(&acc.confdir.to_string_lossy()),
        p.mode.client_args().join(" ")
    );
    if let Some(u) = &p.unit {
        if p.was_active {
            script.push_str(&format!("; systemctl --user start {}", sh_quote(u)));
        } else {
            // enabled by the time the job ends (also when turned on while it ran: that start waited
            // for this job, so there are never two clients): started then
            script.push_str(&format!(
                "; systemctl --user -q is-enabled {u} && systemctl --user start {u}",
                u = sh_quote(u)
            ));
        }
    }
    if let Some(u) = &p.unit {
        // a big delete is being dealt with: schedules may start it again
        core::release_hold(u);
    }
    core::systemctl(&["reset-failed", &job]);
    let result = Command::new("systemd-run")
        .args(["--user", "--collect", "--quiet"])
        .args(&drive_binding)
        .args([
            &format!("--unit={job}"),
            &format!(
                "--description={} ({})",
                match p.mode {
                    PreviewMode::Resync => "OneDrive full resync",
                    PreviewMode::ForceDelete => "OneDrive sync with deletions",
                    PreviewMode::Check => "OneDrive sync with new settings",
                },
                core::unit_text(&acc.name)
            ),
            "/bin/sh",
            "-c",
            &script,
        ])
        .output();
    match result {
        Ok(o) if o.status.success() => {
            if let Err(e) = mark_pending_committed(&p) {
                let (stopped, stop_error) = core::systemctl(&["stop", &job]);
                if stopped {
                    return rollback_preview_apply(
                        p,
                        crate::tr!(
                            "The recovery record couldn't be committed: {}; the sync job was stopped",
                            e
                        ),
                    );
                }
                // Keep the account blocked until process exit; startup recovery will stop the
                // one-time job before it restores the saved files.
                std::mem::forget(p);
                return PreviewApplyResult::Failed(crate::tr!(
                    "The sync job started, but its recovery state couldn't be saved or stopped: {}; {}. Restart this app to retry recovery. No other sync operation will start for this account in this session.",
                    e,
                    stop_error.trim()
                ));
            }
            let title = p.title.clone();
            let mode = p.mode;
            let cleanup = clear_pending_preview().map_err(|e| e.to_string());
            PreviewApplyResult::Started {
                title,
                mode,
                cleanup,
                account: acc,
                safety,
            }
        }
        Ok(o) => rollback_preview_apply(
            p,
            crate::tr!(
                "Couldn't start the sync engine: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            ),
        ),
        Err(e) => rollback_preview_apply(p, crate::tr!("Couldn't start the sync engine: {}", e)),
    }
}

fn rollback_preview_apply(mut p: Preview, cause: String) -> PreviewApplyResult {
    // The apply did not start; make sure recovery still describes an uncommitted preview.
    if let Err(e) = save_pending_preview(&p) {
        return PreviewApplyResult::KeepPreview(
            p,
            crate::tr!(
                "{}. The recovery record couldn't be refreshed, so syncing remains paused: {}",
                cause,
                e
            ),
        );
    }
    if let Err(e) = restore_snapshot(&p) {
        p.running = false;
        return PreviewApplyResult::KeepPreview(
            p,
            crate::tr!(
                "{}. Preview settings couldn't be fully restored; syncing remains paused. {}",
                cause,
                e
            ),
        );
    }
    let restart = if p.was_active {
        p.unit.as_deref().map(|u| core::systemctl(&["start", u]))
    } else {
        None
    };
    let msg = match restart {
        Some((false, e)) => crate::tr!(
            "{}. The previous sync service couldn't be restarted: {}",
            cause,
            e.trim()
        ),
        _ => cause,
    };
    PreviewApplyResult::Failed(msg)
}

fn update_preview_live(ctx: &Shared) {
    let c = ctx.borrow();
    let Some(p) = c.preview.as_ref().filter(|p| p.running) else {
        return;
    };
    let out = p.out.lock().unwrap();
    if !out.last_line.is_empty() {
        c.ui().set_p_live(ss(out.last_line.clone()));
    }
}

// ---------------------------------------------------------------- activity tab

fn load_activity(ctx: &Shared, acc: &AccountInfo) {
    let ui = ctx.borrow().ui();
    ui.set_a_current(-1);
    let Some(unit) = acc.unit.clone() else {
        ui.set_a_rows(ModelRc::new(
            VecModel::<ModelRc<StandardListViewItem>>::default(),
        ));
        ctx.borrow_mut().activity.clear();
        return;
    };
    let key = acc.key();
    bg(
        move || {
            let mut rows: Vec<(String, &'static str, String)> = Vec::new();
            for line in core::journal_tail(&unit, 8000).iter().rev() {
                let Some((when, msg)) = core::split_journal_line(line) else {
                    continue;
                };
                if let Some(LogEvent::File { kind, path }) = core::parse_log(msg) {
                    let what = match kind {
                        "↑" => "Uploaded",
                        "↓" => "Downloaded",
                        "✕" => "Deleted",
                        _ => "New folder",
                    };
                    rows.push((when.format("%b %-d  %H:%M").to_string(), what, path));
                    if rows.len() >= 500 {
                        break;
                    }
                }
            }
            rows
        },
        move |ctx, rows| {
            let mut c = ctx.borrow_mut();
            if c.current.as_deref() != Some(key.as_str()) {
                return;
            }
            c.activity = rows.iter().map(|r| r.2.clone()).collect();
            let model: Vec<ModelRc<StandardListViewItem>> = rows
                .into_iter()
                .map(|(t, w, p)| {
                    ModelRc::new(VecModel::from(vec![
                        StandardListViewItem::from(ss(t)),
                        StandardListViewItem::from(ss(w)),
                        StandardListViewItem::from(ss(p)),
                    ]))
                })
                .collect();
            c.ui().set_a_rows(ModelRc::new(VecModel::from(model)));
        },
    );
}

// ---------------------------------------------------------------- sign in / out

fn sign_in(ctx: &Shared, acc: &AccountInfo, enable_after: Option<bool>) {
    if signing_in(ctx) {
        return;
    }
    if acc.is_nextcloud() {
        cloud::again(ctx, acc);
        return;
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    let acc = acc.clone();
    ctx.borrow_mut().signin_starting = Some(cancelled.clone());
    let ui = ctx.borrow().ui();
    ui.set_si_title(ss(crate::tr!("Sign in to Microsoft")));
    ui.set_si_ask(false);
    ui.set_si_text(ss(crate::tr!("Preparing sign-in…")));
    ui.set_si_need_paste(false);
    ui.set_si_has_url(false);
    ui.set_si_done(false);
    ui.set_si_paste(ss(""));
    ui.set_si_visible(true);
    let cancel_for_work = cancelled.clone();
    bg(
        move || begin_sign_in(acc, enable_after, cancel_for_work),
        move |ctx, result| {
            let is_current = ctx
                .borrow()
                .signin_starting
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &cancelled));
            if !is_current {
                if let SignInStart::Ready(si) = result {
                    close_sign_in(*si);
                }
                return;
            }
            ctx.borrow_mut().signin_starting = None;
            match result {
                SignInStart::Ready(si) if !cancelled.load(Ordering::Acquire) => {
                    ctx.borrow().ui().set_si_text(ss(crate::tr!("Opening the Microsoft sign-in page in your browser…\n\nLog in and approve access. This window updates by itself when you're done.")));
                    ctx.borrow_mut().signin = Some(*si);
                }
                SignInStart::Ready(si) => close_sign_in(*si),
                SignInStart::Failed(message, client_blocked) => {
                    let ui = ctx.borrow().ui();
                    ui.set_si_visible(false);
                    ui.set_s_msg(ss(message));
                    if client_blocked {
                        check_client();
                    }
                }
                SignInStart::Cancelled => ctx.borrow().ui().set_si_visible(false),
            }
        },
    );
}

fn signing_in(ctx: &Shared) -> bool {
    let c = ctx.borrow();
    c.signin.is_some() || c.signin_starting.is_some() || c.cloud.is_some()
}

/// The page to sign in on.
fn sign_in_page(ctx: &Shared) -> Option<String> {
    let c = ctx.borrow();
    match &c.cloud {
        Some(a) => a.page.clone(),
        None => c.signin.as_ref().and_then(|s| s.url.clone()),
    }
}

enum SignInStart {
    Ready(Box<SignIn>),
    Failed(String, bool),
    Cancelled,
}

fn begin_sign_in(
    acc: AccountInfo,
    enable_after: Option<bool>,
    cancelled: Arc<AtomicBool>,
) -> SignInStart {
    if let Some(why) = client_blocker() {
        return SignInStart::Failed(why, true);
    }
    if cancelled.load(Ordering::Acquire) {
        return SignInStart::Cancelled;
    }
    // Cover the whole transition so the tray cannot restart this account between stop and spawn.
    let busy = match core::BusyMarker::try_new(&acc.confdir) {
        Ok(marker) => marker,
        Err(e) => {
            return SignInStart::Failed(
                crate::tr!(
                    "Couldn't protect this account from a second sync process, so sign-in was not started: {}",
                    e
                ),
                false,
            );
        }
    };
    let unit_state = acc
        .unit
        .as_deref()
        .map(core::unit_state)
        .unwrap_or_default();
    let was_active = unit_state.active;
    let enable_after =
        enable_after.unwrap_or_else(|| acc.unit.as_ref().is_none_or(|_| !unit_state.enabled));
    if cancelled.load(Ordering::Acquire) {
        return SignInStart::Cancelled;
    }
    if let Some(u) = &acc.unit {
        let (ok, err) = core::systemctl(&["stop", u]);
        if !ok {
            return SignInStart::Failed(
                crate::tr!(
                    "Couldn't stop the sync engine before signing in: {}",
                    err.trim()
                ),
                false,
            );
        }
    }
    if cancelled.load(Ordering::Acquire) {
        return match restore_signin_service(&acc, was_active) {
            Some(e) => SignInStart::Failed(
                crate::tr!(
                    "The sign-in was cancelled, but the previously running sync engine couldn't be restarted: {}",
                    e.trim()
                ),
                false,
            ),
            None => SignInStart::Cancelled,
        };
    }
    let out = Arc::new(Mutex::new(String::new()));
    let mut cmd = core::client_command();
    cmd.arg("--confdir").arg(&acc.confdir);
    // a saved sign-in Microsoft no longer accepts (password changed, revoked) must be replaced,
    // not retried
    if acc.confdir.join("refresh_token").exists() {
        cmd.arg("--reauth");
    }
    let url_file = browser_shim(&mut cmd);
    core::activate(&mut cmd);
    match spawn_capture(cmd, out.clone(), true) {
        Ok((child, stdin, readers)) => SignInStart::Ready(Box::new(SignIn {
            key: acc.key(),
            confdir: acc.confdir.clone(),
            unit: acc.unit.clone(),
            child,
            stdin,
            out,
            readers,
            exited_polls: 0,
            url: None,
            url_file,
            enable_after,
            was_active,
            finished: false,
            _busy: busy,
        })),
        Err(e) => {
            let restore = restore_signin_service(&acc, was_active);
            SignInStart::Failed(
                if let Some(err) = restore {
                    crate::tr!(
                        "Couldn't start the sign-in process: {}. The previously running sync engine also couldn't be restarted: {}",
                        e,
                        err.trim()
                    )
                } else {
                    crate::tr!("Couldn't start the sign-in process: {}", e)
                },
                false,
            )
        }
    }
}

fn restore_signin_service(acc: &AccountInfo, was_active: bool) -> Option<String> {
    if was_active {
        acc.unit.as_deref().and_then(|u| {
            let (ok, err) = core::systemctl(&["start", u]);
            (!ok).then_some(err)
        })
    } else {
        None
    }
}

fn close_sign_in(mut si: SignIn) {
    bg(
        move || {
            let unit = (!si.finished && si.was_active)
                .then(|| si.unit.clone())
                .flatten();
            let _ = si.child.kill();
            let _ = si.child.wait();
            drop(si); // release the busy marker before restoring the previous service
            unit.and_then(|u| {
                let (ok, err) = core::systemctl(&["start", &u]);
                (!ok).then_some(err)
            })
        },
        |ctx, restart_error| {
            if let Some(err) = restart_error {
                ctx.borrow().ui().set_s_msg(ss(crate::tr!(
                    "The sign-in window closed, but the previously running sync engine couldn't be restarted: {}",
                    err.trim()
                )));
            }
        },
    );
}

/// Called on a timer while a sign-in is running.
fn sign_in_folder_removed(confdir: &Path) -> bool {
    !confdir.is_dir()
}

fn poll_signin(ctx: &Shared) {
    let mut c = ctx.borrow_mut();
    let ui = c.ui();
    let Some(si) = c.signin.as_mut() else { return };
    if si.finished {
        return;
    }
    if sign_in_folder_removed(&si.confdir) {
        let Some(mut si) = c.signin.take() else {
            return;
        };
        ui.set_si_text(ss(crate::tr!(
            "This account's settings folder was removed during sign-in. Add the account again to sign in."
        )));
        ui.set_si_done(true);
        ui.set_si_need_paste(false);
        ui.set_si_has_url(false);
        c.tokens.remove(&si.key);
        drop(c);
        bg(
            move || {
                let _ = si.child.kill();
                let _ = si.child.wait();
                finish_reading(std::mem::take(&mut si.readers));
                drop(si); // release the busy marker; don't restart a service for a removed account
            },
            |_, ()| {},
        );
        return;
    }
    let text = si.out.lock().unwrap().clone();
    if si.url.is_none() {
        let from_shim = si
            .url_file
            .as_ref()
            .and_then(|f| fs::read_to_string(f).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| s.starts_with("https://"));
        si.url = from_shim.or_else(|| {
            text.split_whitespace()
                .find(|w| w.starts_with("https://login.") && w.contains("authorize"))
                .map(String::from)
        });
        ui.set_si_has_url(si.url.is_some());
    }
    if !ui.get_si_need_paste() && text.contains("Paste redirect URI here") {
        ui.set_si_need_paste(true);
        ui.set_si_text(ss(crate::tr!("Your browser couldn't hand the sign-in back automatically.\n\nAfter you log in you'll end up on a blank page. Copy that page's full address from the address bar and paste it below.")));
    }
    let exited = si.child.try_wait().ok().flatten();
    if exited.is_none() {
        return;
    }
    // let the last of its output (often the error) come in first, for up to about 2 s
    si.exited_polls += 1;
    if si.exited_polls < 5 && !si.readers.iter().all(|r| r.is_finished()) {
        return;
    }
    let text = si.out.lock().unwrap().clone();
    let key = si.key.clone();
    let enable_after = si.enable_after;
    let was_active = si.was_active;
    // a quick sign-in can end before the account list (refreshed in the background) has the
    // account it just made: keep waiting for it rather than leave the dialog hanging
    let Some(acc) = c.account(&key).cloned() else {
        return;
    };
    if let Some(si) = c.signin.as_mut() {
        si.finished = true;
    }
    if acc.confdir.join("refresh_token").exists() {
        let text = if enable_after {
            crate::tr!("Signed in. Your files will start syncing in a moment.")
        } else {
            crate::tr!("Signed in.")
        };
        ui.set_si_text(ss(text));
        ui.set_si_done(true);
        ui.set_si_need_paste(false);
        c.tokens.remove(&key);
        drop(c);
        after_sign_in(acc, enable_after, was_active);
    } else {
        let detail = text
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("Paste"))
            .map(str::to_string)
            .unwrap_or_else(|| crate::tr!("The sign-in didn't finish."));
        ui.set_si_text(ss(crate::tr!(
            "Sign-in didn't complete.\n\n{}",
            friendly_signin_error(&detail)
        )));
        let restart_unit = was_active.then(|| acc.unit.clone()).flatten();
        ui.set_si_done(true);
        ui.set_si_need_paste(false);
        drop(c);
        if let Some(unit) = restart_unit {
            bg(
                move || {
                    let (ok, err) = core::systemctl(&["start", &unit]);
                    (!ok).then_some(err)
                },
                |ctx, restart_error| {
                    if let Some(err) = restart_error {
                        ctx.borrow().ui().set_s_msg(ss(crate::tr!(
                            "Sign-in failed, and the previously running sync engine couldn't be restarted: {}",
                            err.trim()
                        )));
                    }
                },
            );
        }
    }
}

/// Turns the client's command-line oriented errors into something a person can act on.
fn friendly_signin_error(detail: &str) -> String {
    let d = detail.to_lowercase();
    if d.contains("--reauth") || d.contains("invalid_grant") || d.contains("authorisation code") {
        crate::tr!(
            "Microsoft didn't accept the sign-in. Please try again, and make sure you finish logging in in the browser."
        )
    } else if d.contains("timed out") || d.contains("timeout") {
        crate::tr!("The sign-in timed out. Please try again.")
    } else if d.contains("aadsts") {
        crate::tr!("Microsoft reported a problem: {}", detail)
    } else if d.contains("unable to reach")
        || d.contains("network")
        || d.contains("could not resolve")
    {
        crate::tr!("Couldn't reach Microsoft. Check your internet connection and try again.")
    } else {
        detail.to_string()
    }
}

/// Puts a small `xdg-open` wrapper first on the client's PATH that records the sign-in address
/// before opening the browser, so we can offer "open again" and "copy link".
fn browser_shim(cmd: &mut Command) -> Option<PathBuf> {
    let dir = core::runtime_dir().join("shim");
    fs::create_dir_all(&dir).ok()?;
    let url_file = dir.join("last-url");
    let _ = fs::remove_file(&url_file);
    let real = std::env::var_os("PATH")
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$1\" > {}\nPATH={}\nexec xdg-open \"$@\"\n",
        sh_quote(&url_file.to_string_lossy()),
        sh_quote(&real)
    );
    let shim = dir.join("xdg-open");
    fs::write(&shim, script).ok()?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o700)).ok()?;
    cmd.env("PATH", format!("{}:{real}", dir.display()));
    Some(url_file)
}

fn after_sign_in(acc: AccountInfo, enable: bool, was_active: bool) {
    let mut acc = acc;
    acc.signed_in = true;
    bg(
        move || {
            // detect personal vs work/school, then switch on background sync
            if !acc.is_nextcloud()
                && let Ok(t) = graph::token(&acc.confdir)
                && let Ok(kind) = graph::account_kind(&t)
            {
                let confdir = acc.confdir.clone();
                let _ = AppSettings::update(|s| {
                    if s.prefs(&confdir).kind.is_none() {
                        s.prefs_mut(&confdir).kind = Some(kind);
                    }
                });
            }
            let unit = core::ensure_unit(&acc).map_err(|e| e.to_string())?;
            // just signed in on purpose: a hold from an old big delete no longer applies
            core::release_hold(&unit);
            if enable || core::unit_state(&unit).enabled {
                // (ours goes on by itself, but after a refused sign-in it only looks for a new one now and then)
                let waits = acc.is_nextcloud() && core::unit_state(&unit).active;
                let (ok, msg) = core::systemctl(&["enable", "--now", &unit]);
                if !ok {
                    return Err(msg);
                }
                if waits {
                    let (ok, msg) = core::systemctl(&["restart", &unit]);
                    if !ok {
                        return Err(msg);
                    }
                }
                let autostart = set_autostart(true);
                start_tray();
                autostart.map_err(|e| {
                    crate::tr!(
                        "Sync was enabled, but the tray couldn't be set to start at login: {}",
                        e
                    )
                })?;
            } else if was_active {
                let (ok, msg) = core::systemctl(&["start", &unit]);
                if !ok {
                    return Err(msg);
                }
            }
            Ok(())
        },
        |ctx, r: Result<(), String>| {
            if let Err(e) = r {
                ctx.borrow().ui().set_s_msg(ss(crate::tr!(
                    "Sign-in finished, but setup wasn't fully completed: {}",
                    e
                )));
            }
            refresh(ctx);
        },
    );
}

fn signin_submit(ctx: &Shared) {
    let mut c = ctx.borrow_mut();
    let ui = c.ui();
    let url = ui.get_si_paste().trim().to_string();
    if !url.contains("code=") {
        ui.set_si_text(ss(crate::tr!("That doesn't look like the right address — it should contain \"code=\". Copy the whole address of the blank page you land on after logging in.")));
        return;
    }
    if let Some(si) = c.signin.as_mut() {
        if let Some(stdin) = si.stdin.as_mut() {
            let _ = writeln!(stdin, "{url}");
            let _ = stdin.flush();
        }
        ui.set_si_text(ss(crate::tr!("Finishing sign-in…")));
        ui.set_si_need_paste(false);
    }
}

fn signin_close(ctx: &Shared) {
    let (cancelled, si) = {
        let mut c = ctx.borrow_mut();
        if let Some(a) = c.cloud.take() {
            a.cancel();
        }
        (c.signin_starting.take(), c.signin.take())
    };
    if let Some(cancelled) = cancelled {
        cancelled.store(true, Ordering::Release);
    }
    if let Some(si) = si {
        close_sign_in(si);
    }
    ctx.borrow().ui().set_si_visible(false);
    refresh(ctx);
    let i = ctx.borrow().ui().get_current();
    if i >= 0 {
        select(ctx, i);
    }
}

fn sign_out(ctx: &Shared) {
    let Some(acc) = current(ctx) else { return };
    ctx.borrow().ui().set_s_busy(true);
    bg(
        move || -> Result<(String, Option<String>), String> {
            core::validate_confdir(&acc.confdir)
                .map_err(|e| crate::tr!("Couldn't find this account's settings folder: {}", e))?;
            let _busy = core::BusyMarker::try_new(&acc.confdir).map_err(|e| {
                crate::tr!(
                    "Couldn't protect this account from another sync operation: {}",
                    e
                )
            })?;
            if let Some(u) = &acc.unit {
                let (ok, err) = core::systemctl(&["disable", "--now", u]);
                if !ok {
                    return Err(crate::tr!(
                        "Couldn't stop background syncing, so you weren't signed out: {}",
                        err.trim()
                    ));
                }
            }
            if acc.is_nextcloud() {
                acc.forget_sign_in();
                return Ok((acc.key(), None));
            }
            // people often sign out because the sign-in is broken, so a client that can't
            // log out cleanly doesn't stop the saved sign-in from being removed
            let logout = core::client_command()
                .arg("--confdir")
                .arg(&acc.confdir)
                .arg("--logout")
                .stdin(Stdio::null())
                .output();
            let note = match logout {
                Ok(o) if o.status.success() => None,
                Ok(o) => Some(String::from_utf8_lossy(&o.stderr).trim().to_string()),
                Err(e) => Some(e.to_string()),
            };
            match fs::remove_file(acc.confdir.join("refresh_token")) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(crate::tr!("Couldn't remove the saved sign-in: {}", e));
                }
            }
            Ok((acc.key(), note))
        },
        |ctx, result| {
            let mut c = ctx.borrow_mut();
            let ui = c.ui();
            ui.set_s_busy(false);
            match result {
                Ok((key, note)) => {
                    c.tokens.remove(&key);
                    ui.set_s_msg(ss(match note {
                        None => crate::tr!("Signed out. Your files are still on this computer."),
                        Some(n) => crate::tr!(
                            "Signed out. Your files are still on this computer. (The sync engine reported: {})",
                            n
                        ),
                    }));
                }
                Err(e) => ui.set_s_msg(ss(e)),
            }
            drop(c);
            refresh(ctx);
        },
    );
}

// ---------------------------------------------------------------- remove

fn remove_confirm(ctx: &Shared) {
    let Some(acc) = current(ctx) else { return };
    let delete_config = ctx.borrow().ui().get_r_delete_config();
    let ui = ctx.borrow().ui();
    ui.set_r_visible(false);
    ui.set_s_busy(true);
    bg(
        move || -> Result<(), String> {
            core::validate_confdir(&acc.confdir)
                .map_err(|e| crate::tr!("Couldn't find this account's settings folder: {}", e))?;
            let _busy = core::BusyMarker::try_new(&acc.confdir).map_err(|e| {
                crate::tr!(
                    "Couldn't protect this account from another sync operation: {}",
                    e
                )
            })?;
            if let Some(u) = &acc.unit {
                let (ok, err) = core::systemctl(&["disable", "--now", u]);
                if !ok {
                    return Err(crate::tr!(
                        "The account was left intact because its sync service couldn't be stopped: {}",
                        err.trim()
                    ));
                }
                if acc.managed {
                    let unit_file = core::user_unit_dir().join(u);
                    match fs::remove_file(&unit_file) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => {
                            return Err(crate::tr!(
                                "The service stopped, but couldn't remove {}: {}",
                                unit_file.display(),
                                e
                            ));
                        }
                    }
                    let (ok, err) = core::systemctl(&["daemon-reload"]);
                    if !ok {
                        return Err(crate::tr!(
                            "The service stopped, but systemd couldn't reload its units: {}",
                            err.trim()
                        ));
                    }
                }
            }
            if delete_config {
                if acc.is_nextcloud() {
                    acc.forget_sign_in();
                    crate::uninstall::leave_tailscale();
                } else {
                    let _ = core::client_command()
                        .arg("--confdir")
                        .arg(&acc.confdir)
                        .arg("--logout")
                        .stdin(Stdio::null())
                        .output();
                }
                core::delete_confdir(&acc.confdir)
                    .map_err(|e| crate::tr!("Couldn't delete {}: {}", acc.confdir.display(), e))?;
            }
            // an unmanaged unit still points at this config dir, so hide it rather than have it reappear
            let key = acc.key();
            AppSettings::update(|s| {
                if delete_config {
                    s.accounts.remove(&key);
                }
                if (!delete_config || (acc.unit.is_some() && !acc.managed))
                    && !s.hidden.contains(&key)
                {
                    s.hidden.push(key);
                }
            })
            .map(|_| ())
            .map_err(|e| e.to_string())
        },
        |ctx, r| {
            {
                let mut c = ctx.borrow_mut();
                c.current = None;
                c.tree = Tree::default();
                let ui = c.ui();
                ui.set_s_busy(false);
                if let Err(e) = r {
                    ui.set_s_msg(ss(e));
                }
            }
            refresh(ctx);
            select(ctx, -1);
        },
    );
}

// ---------------------------------------------------------------- add account

fn prepare_add_page(ctx: &Shared) {
    let c = ctx.borrow();
    let ui = c.ui();
    ui.set_add_mode(0);
    ui.set_add_msg(ss(""));
    ui.set_add_busy(false);
    ui.set_add_lib_index(-1);
    ui.set_add_libraries(ModelRc::default());
    let business: Vec<SharedString> = c
        .accounts
        .iter()
        .filter(|a| can_have_libraries(a))
        .map(|a| ss(&a.name))
        .collect();
    ui.set_add_from_index(if business.is_empty() { -1 } else { 0 });
    ui.set_add_from(ModelRc::new(VecModel::from(business)));
}

/// Whether another account (other than `except`) already goes by `name`. Names are how people
/// tell accounts apart in the window and the tray, so they have to be unique.
fn name_taken(c: &Ctx, name: &str, except: Option<&str>) -> bool {
    c.accounts
        .iter()
        .any(|a| Some(a.key().as_str()) != except && a.name.eq_ignore_ascii_case(name.trim()))
}

/// `base`, or "base 2", "base 3"… if that's taken.
fn unique_name(c: &Ctx, base: &str) -> String {
    std::iter::once(base.to_string())
        .chain((2..).map(|n| format!("{base} {n}")))
        .find(|n| !name_taken(c, n, None))
        .unwrap()
}

/// SharePoint is Microsoft's.
fn can_have_libraries(a: &AccountInfo) -> bool {
    a.signed_in && !a.is_nextcloud() && a.kind != "sharepoint" && a.kind != "personal"
}

fn business_accounts(c: &Ctx) -> Vec<AccountInfo> {
    c.accounts
        .iter()
        .filter(|a| can_have_libraries(a))
        .cloned()
        .collect()
}

/// Suggests a folder in the home folder that doesn't exist yet, so nothing already there gets
/// uploaded by accident: ~/OneDrive, then "~/OneDrive - Work", then numbered copies.
fn default_folder(home: &Path, name: &str, sharepoint: bool) -> PathBuf {
    let (dir, first) = if sharepoint {
        (home.join("SharePoint"), name.to_string())
    } else if name.is_empty() || name.eq_ignore_ascii_case("onedrive") {
        (home.to_path_buf(), "OneDrive".to_string())
    } else if !home.join("OneDrive").exists() {
        return home.join("OneDrive");
    } else {
        (home.to_path_buf(), format!("OneDrive - {name}"))
    };
    std::iter::once(first.clone())
        .chain((2..).map(|n| format!("{first} ({n})")))
        .map(|f| dir.join(f))
        .find(|p| !p.exists())
        .unwrap()
}

fn add_choose(ctx: &Shared, mode: i32) {
    let ui = ctx.borrow().ui();
    ui.set_add_mode(mode);
    ui.set_add_msg(ss(""));
    ui.set_add_both(ss(""));
    match mode {
        1 => {
            let first = ctx.borrow().accounts.is_empty();
            let name = unique_name(&ctx.borrow(), if first { "OneDrive" } else { "Work" });
            let name = name.as_str();
            ui.set_add_name(ss(name));
            ui.set_add_folder(ss(
                default_folder(&core::home(), name, false).to_string_lossy()
            ));
            ui.set_add_cloud(0);
            ui.set_add_tenant(ss(""));
        }
        2 => {
            ui.set_add_name(ss(""));
            ui.set_add_folder(ss(""));
            if business_accounts(&ctx.borrow()).is_empty() {
                ui.set_add_msg(ss(crate::tr!("Add and sign in to a work or school OneDrive account first. Its sign-in is reused to reach SharePoint.")));
            }
        }
        3 => cloud::choose(ctx),
        _ => {}
    }
}

fn add_browse(ctx: &Shared) {
    // open the chooser at the suggested folder, or the nearest parent that exists yet
    let typed = core::expand_tilde(ctx.borrow().ui().get_add_folder().trim());
    pick_folder(
        crate::tr!("Choose a folder to sync into"),
        &typed,
        |ctx, picked| {
            let ui = ctx.borrow().ui();
            match picked {
            Ok(Some(p)) => ui.set_add_folder(ss(p)),
            Ok(None) => {}
            Err(()) => ui.set_add_msg(ss(
                "No folder chooser is available on this desktop. Type the folder's full path instead.",
            )),
        }
        },
    );
}

/// Asks for a folder with the desktop's chooser (or kdialog/zenity), opened at `near` or the
/// nearest parent that exists. `done` gets Ok(None) if the user cancelled, Err if there's no
/// chooser at all.
fn pick_folder(
    title: String,
    near: &Path,
    done: impl FnOnce(&Shared, Result<Option<String>, ()>) + Send + 'static,
) {
    pick_path(title, near, true, done)
}

/// As `pick_folder`, for one file (the OneDrive client, chosen by hand).
fn pick_file(
    title: String,
    near: &Path,
    done: impl FnOnce(&Shared, Result<Option<String>, ()>) + Send + 'static,
) {
    pick_path(title, near, false, done)
}

fn pick_path(
    title: String,
    near: &Path,
    directory: bool,
    done: impl FnOnce(&Shared, Result<Option<String>, ()>) + Send + 'static,
) {
    let start = near
        .ancestors()
        .find(|p| p.is_absolute() && p.is_dir())
        .map(Path::to_path_buf)
        .unwrap_or_else(core::home)
        .to_string_lossy()
        .to_string();
    bg(
        move || {
            let portal = if directory {
                crate::dbus::choose_folder(&title, Path::new(&start))
            } else {
                crate::dbus::choose_file(&title, Path::new(&start))
            };
            if let Some(picked) = portal {
                return Ok(picked.map(|p| p.to_string_lossy().to_string()));
            }
            let tries: [(&str, Vec<String>); 2] = if directory {
                [
                    (
                        "kdialog",
                        vec!["--getexistingdirectory".into(), start.clone()],
                    ),
                    (
                        "zenity",
                        vec![
                            "--file-selection".into(),
                            "--directory".into(),
                            format!("--filename={start}/"),
                        ],
                    ),
                ]
            } else {
                [
                    ("kdialog", vec!["--getopenfilename".into(), start.clone()]),
                    (
                        "zenity",
                        vec!["--file-selection".into(), format!("--filename={start}/")],
                    ),
                ]
            };
            for (prog, args) in tries {
                if core::which(prog).is_none() {
                    continue;
                }
                if let Ok(o) = Command::new(prog).args(&args).output() {
                    let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    return Ok((o.status.success() && !p.is_empty()).then_some(p));
                }
            }
            Err(())
        },
        done,
    );
}

// ---------------------------------------------------------------- conflicting copies

fn load_folder_notes(ctx: &Shared, acc: &AccountInfo) {
    let (key, root, confdir) = (acc.key(), acc.sync_dir.clone(), acc.confdir.clone());
    let nextcloud = acc.is_nextcloud();
    ctx.borrow().ui().set_s_folder_notes(ss(""));
    bg(
        move || {
            let cfg = ClientConfig::load(&confdir);
            let skip_dirs = cfg.get_joined("skip_dir").unwrap_or_default();
            let mut notes =
                crate::folderchecks::notes(&root, &skip_dirs, cfg.get_bool("skip_dotfiles"));
            notes.extend(
                nextcloud
                    .then(|| crate::folderchecks::links_note(&root, &confdir))
                    .flatten(),
            );
            notes
        },
        move |ctx, notes| {
            if ctx.borrow().current.as_deref() == Some(key.as_str()) {
                ctx.borrow().ui().set_s_folder_notes(ss(notes.join("\n\n")));
            }
        },
    );
}

fn load_conflicts(ctx: &Shared, acc: &AccountInfo) {
    let (key, root) = (acc.key(), acc.sync_dir.clone());
    ctx.borrow().ui().set_c_rows(ModelRc::default());
    bg(
        move || crate::conflict::find(&root, 20_000),
        move |ctx, found| {
            if ctx.borrow().current.as_deref() != Some(key.as_str()) {
                return;
            }
            let (found, note) = match found {
                Ok(found) => found,
                Err(e) => {
                    ctx.borrow().ui().set_s_msg(ss(e));
                    return;
                }
            };
            if let Some(note) = note {
                ctx.borrow().ui().set_s_msg(ss(note));
            }
            let Some(acc) = current(ctx) else { return };
            let rows: Vec<ConflictRow> = found
                .iter()
                .map(|c| {
                    let name = if c.sure { &c.original } else { &c.copy };
                    let name = name
                        .file_name()
                        .map_or_else(String::new, |n| n.to_string_lossy().to_string());
                    let folder = c
                        .original
                        .parent()
                        .and_then(|p| p.strip_prefix(&acc.sync_dir).ok())
                        .map(|p| p.display().to_string())
                        .filter(|p| !p.is_empty())
                        .unwrap_or_else(|| "Top of OneDrive".into());
                    let when = c
                        .modified
                        .map(|t| {
                            chrono::DateTime::<Local>::from(t)
                                .format("%-d %b, %H:%M")
                                .to_string()
                        })
                        .unwrap_or_default();
                    ConflictRow {
                        name: ss(name),
                        detail: ss(crate::conflict::why_not(c).unwrap_or_else(|| {
                            crate::tr!("{}  ·  this computer's copy from {}", folder, when)
                        })),
                        sure: c.sure,
                        other: c.sure && c.has_other(),
                    }
                })
                .collect();
            ctx.borrow_mut().conflicts = found;
            ctx.borrow()
                .ui()
                .set_c_rows(ModelRc::new(VecModel::from(rows)));
        },
    );
}

fn conflict_open(ctx: &Shared, i: usize) {
    if let Some(c) = ctx.borrow().conflicts.get(i) {
        if c.original.exists() {
            core::open_path(&c.original);
        }
        core::open_path(&c.copy);
    }
}

/// Whether a Nextcloud syncs this file, by itself or beside a OneDrive. Then the other version may have come from there, and
/// OneDrive's history needn't have it.
fn with_nextcloud(accounts: &[AccountInfo], file: &Path) -> bool {
    // (one may get to the same folder by way of a link)
    let real = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let file = file.parent().map(real).unwrap_or_default();
    let mut all = accounts.iter().filter(|a| a.is_nextcloud());
    all.any(|a| file.starts_with(real(&a.sync_dir)))
}

fn conflict_settle(ctx: &Shared, i: usize, choice: i32) {
    let Some(c) = ctx.borrow().conflicts.get(i).cloned() else {
        return;
    };
    let choice = match choice {
        0 => crate::conflict::Choice::KeepMine,
        1 => crate::conflict::Choice::KeepOnline,
        _ => crate::conflict::Choice::KeepBoth,
    };
    // no need to pause syncing: settle() rechecks both files and never replaces anything, and
    // restarting the client would make it rescan the whole OneDrive for every click
    let nextcloud = current(ctx).is_some_and(|a| a.is_nextcloud());
    let trash = {
        let s = ctx.borrow();
        with_nextcloud(&s.accounts, &c.original)
    };
    let settle = move || crate::conflict::settle(&c, choice, trash);
    bg(
        move || match nextcloud {
            true => settle()
                .map(|m| core::about_nextcloud(&m))
                .map_err(|m| core::about_nextcloud(&m)),
            false => settle(),
        },
        |ctx, r| {
            ctx.borrow().ui().set_s_msg(ss(match r {
                Ok(m) => m,
                Err(e) => e,
            }));
            if let Some(acc) = current(ctx) {
                load_conflicts(ctx, &acc);
            }
        },
    );
}

// ---------------------------------------------------------------- backing up desktop folders

fn load_backups(ctx: &Shared, acc: &AccountInfo) {
    use crate::backup;
    let mut c = ctx.borrow_mut();
    let home = core::home();
    let mut items = Vec::new();
    let mut rows: Vec<BackupRow> = backup::FOLDERS
        .iter()
        .map(|k| {
            items.push(BackupItem::Known(k.key));
            let (state, detail) = match backup::backed_up_by(&c.settings, &c.accounts, k.key) {
                Some((a, b)) if a.key() == acc.key() => {
                    (1, crate::tr!("In OneDrive: {}", b.target.display()))
                }
                Some((a, _)) => (2, crate::tr!("Backed up to \"{}\"", a.name)),
                None => match backup::xdg_dir(k.key) {
                    None => (3, crate::tr!("Not set up on this computer")),
                    Some(p) if p == home || home.starts_with(&p) => (
                        3,
                        crate::tr!("Set to your whole home folder, so it can't be backed up"),
                    ),
                    Some(p) => (0, p.display().to_string()),
                },
            };
            BackupRow {
                label: ss(crate::tr!(k.label)),
                detail: ss(detail),
                state,
            }
        })
        .collect();
    // folders the user chose, backed up to this account
    for b in c.settings.prefs(&acc.confdir).backups {
        if !backup::is_custom(&b.key) {
            continue;
        }
        let label = b
            .original
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| b.original.display().to_string());
        rows.push(BackupRow {
            label: ss(label),
            detail: ss(crate::tr!("In OneDrive: {}", b.target.display())),
            state: 1,
        });
        items.push(BackupItem::Custom(b.key.clone()));
    }
    let ui = c.ui();
    if ui.get_b_more() {
        let skip: Vec<PathBuf> = backup::FOLDERS
            .iter()
            .filter_map(|k| backup::xdg_dir(k.key))
            .collect();
        let sync_dirs: Vec<PathBuf> = c.accounts.iter().map(|a| a.sync_dir.clone()).collect();
        let backed_up: Vec<PathBuf> = c
            .accounts
            .iter()
            .flat_map(|a| c.settings.prefs(&a.confdir).backups)
            .map(|b| b.original)
            .collect();
        for p in backup::candidates(&home, &skip, &sync_dirs, &backed_up) {
            rows.push(BackupRow {
                label: ss(p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()),
                detail: ss(p.display().to_string()),
                state: 0,
            });
            items.push(BackupItem::Candidate(p));
        }
    }
    ui.set_b_rows(ModelRc::new(VecModel::from(rows)));
    c.backup_items = items;
}

fn backup_more_toggled(ctx: &Shared) {
    if let Some(acc) = current(ctx) {
        load_backups(ctx, &acc);
    }
}

/// "Choose a folder…": back up any folder the user picks.
fn backup_choose(ctx: &Shared) {
    if current(ctx).is_none() {
        return;
    }
    pick_folder(
        crate::tr!("Choose a folder to back up to OneDrive"),
        &core::home(),
        |ctx, r| match r {
            Ok(Some(p)) => backup_plan(ctx, PlanFor::Custom(PathBuf::from(p))),
            Ok(None) => {}
            Err(()) => ctx.borrow().ui().set_s_msg(ss(crate::tr!(
                "No folder chooser is available on this desktop."
            ))),
        },
    );
}

enum PlanFor {
    Known(&'static str),
    Custom(PathBuf),
}

fn backup_start(ctx: &Shared, i: usize) {
    let item = ctx.borrow().backup_items.get(i).cloned();
    match item {
        Some(BackupItem::Known(key)) => backup_plan(ctx, PlanFor::Known(key)),
        Some(BackupItem::Candidate(p)) => backup_plan(ctx, PlanFor::Custom(p)),
        _ => {}
    }
}

/// Works out what backing a folder up would do, then asks.
fn backup_plan(ctx: &Shared, what: PlanFor) {
    let Some(acc) = current(ctx) else { return };
    let all = ctx.borrow().accounts.clone();
    let settings = ctx.borrow().settings.clone();
    let ui = ctx.borrow().ui();
    let looking_at = match &what {
        PlanFor::Known(key) => crate::backup::FOLDERS
            .iter()
            .find(|k| k.key == *key)
            .map(|k| crate::tr!(k.label))
            .unwrap_or_default(),
        PlanFor::Custom(p) => p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
    };
    ui.set_b_busy(true);
    ui.set_s_msg(ss(crate::tr!("Looking at your {} folder…", looking_at)));
    bg(
        move || {
            // (hidden accounts too: one may still sync a folder this overlaps)
            let mut all = all;
            for a in core::discover_including_hidden(&settings) {
                if !all.iter().any(|b| b.confdir == a.confdir) {
                    all.push(a);
                }
            }
            match what {
                PlanFor::Known(key) => crate::backup::plan(&acc, &all, &settings, key),
                PlanFor::Custom(p) => crate::backup::plan_custom(&acc, &all, &settings, &p),
            }
            .map(|p| (acc, p))
        },
        |ctx, r| {
            let ui = ctx.borrow().ui();
            ui.set_b_busy(false);
            ui.set_s_msg(ss(""));
            let (acc, p) = match r {
                Ok(v) => v,
                Err(e) => return ui.set_s_msg(ss(e)),
            };
            let size = graph::human_size(p.bytes);
            let label = p.shown_label();
            let files = crate::tr!("1 file" | "{n} files" % p.files);
            let mut text = crate::tr!(
                "Your {} folder ({}) moves into OneDrive, at {}, and everything in it uploads: {}, {}. Your apps keep finding it in the same place.",
                label,
                p.source.display(),
                p.target.display(),
                files,
                size,
            );
            if p.same_drive {
                text.push(' ');
                text.push_str(&crate::tr!(
                    "OneDrive is on the same drive, so the move is instant."
                ));
            }
            if p.key == "DESKTOP" {
                text.push(' ');
                text.push_str(&crate::tr!(
                    "The desktop shows the new place after you next log in."
                ));
            }
            text.push(' ');
            text.push_str(&crate::tr!(
                "To undo it later, press Stop: your files stay in OneDrive and the folder here starts empty again, as on Windows."
            ));
            let mut warn = String::new();
            if !p.same_drive {
                warn.push_str(&crate::tr!(
                    "OneDrive is on another drive, so the files are copied. Nothing is deleted: your original folder is kept, renamed \"{}\". Once you've checked everything is in OneDrive, delete it yourself to free the space. ",
                    format!("{} (copied to OneDrive)", p.label)
                ));
            }
            if p.target_has_files {
                warn.push_str(&crate::tr!(
                    "OneDrive already has this folder: your files join what's there, and any whose name is taken get \"{}\" added.",
                    "(from this computer's name)"
                ));
            }
            ui.set_bk_title(ss(crate::tr!("Back up your {} folder", label)));
            ui.set_bk_text(ss(text));
            ui.set_bk_warn(ss(warn.trim()));
            ui.set_bk_action(ss(if p.same_drive {
                "Back up"
            } else {
                "Copy and back up"
            }));
            ctx.borrow_mut().backup_ask = Some(BackupAsk::Start(acc, p));
            ui.set_bk_visible(true);
        },
    );
}

fn backup_stop(ctx: &Shared, i: usize) {
    let Some(acc) = current(ctx) else { return };
    let key = match ctx.borrow().backup_items.get(i) {
        Some(BackupItem::Known(key)) => key.to_string(),
        Some(BackupItem::Custom(key)) => key.clone(),
        _ => return,
    };
    let Some(b) = ctx
        .borrow()
        .settings
        .prefs(&acc.confdir)
        .backups
        .into_iter()
        .find(|b| b.key == key)
    else {
        return;
    };
    let target = b.target.display().to_string();
    let ui = ctx.borrow().ui();
    let label = match crate::backup::FOLDERS.iter().find(|k| k.key == key) {
        Some(k) => crate::tr!(k.label),
        None => b
            .original
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
    };
    ui.set_bk_title(ss(crate::tr!("Stop backing up {}?", label)));
    ui.set_bk_text(ss(crate::tr!(
        "Your files stay in OneDrive, at {}, and keep syncing there. Your {} folder on this computer starts empty again, and new files you put in it won't be backed up.",
        target,
        label
    )));
    ui.set_bk_warn(ss(crate::tr!(
        "Nothing is moved back or deleted. To have the files here again, move them from {} yourself.",
        target
    )));
    ui.set_bk_action(ss(crate::tr!("Stop backing up")));
    ctx.borrow_mut().backup_ask = Some(BackupAsk::Stop(acc, key));
    ui.set_bk_visible(true);
}

fn backup_confirm(ctx: &Shared) {
    let Some(ask) = ctx.borrow_mut().backup_ask.take() else {
        return;
    };
    let ui = ctx.borrow().ui();
    ui.set_b_busy(true);
    bg(
        move || {
            match ask {
            BackupAsk::Start(acc, p) => crate::backup::start(&acc, &p).map(|d| {
                let mut msg = crate::tr!("{} is now backed up to OneDrive.", p.shown_label());
                if d.renamed > 0 {
                    msg.push(' ');
                    msg.push_str(&crate::tr!(
                        "1 name was already taken in OneDrive, so it was saved with \"(from …)\" added."
                            | "{n} names were already taken in OneDrive, so they were saved with \"(from …)\" added."
                            % d.renamed
                    ));
                }
                if let Some(k) = d.kept_original {
                    msg.push(' ');
                    msg.push_str(&crate::tr!(
                        "Your original folder is kept at {}: delete it yourself once you've checked your files in OneDrive.",
                        k.display()
                    ));
                }
                if let Some(e) = d.desktop_setting {
                    msg.push(' ');
                    msg.push_str(&crate::tr!(
                        "The desktop's folder setting couldn't be updated ({}); the link at the old place still works.",
                        e
                    ));
                }
                msg
            }),
            BackupAsk::Stop(acc, key) => crate::backup::stop(&acc, &key).map(|b| {
                crate::tr!(
                    "Stopped. Your files are still in OneDrive at {}.",
                    b.target.display()
                )
            }),
        }
        },
        |ctx, r| {
            let ui = ctx.borrow().ui();
            ui.set_b_busy(false);
            ui.set_bk_visible(false);
            ui.set_s_msg(ss(match r {
                Ok(m) => m,
                Err(e) => e,
            }));
            ctx.borrow_mut().settings = AppSettings::load();
            if let Some(acc) = current(ctx) {
                load_backups(ctx, &acc);
            }
        },
    );
}

/// Where a moved OneDrive folder ends up: the picked folder itself when it's empty, otherwise
/// a folder with the same name as now inside it.
fn move_destination(picked: &Path, current: &Path) -> Result<PathBuf, String> {
    let mut entries = fs::read_dir(picked).map_err(|e| {
        crate::tr!(
            "Couldn't inspect the selected folder {}: {}",
            picked.display(),
            e
        )
    })?;
    let has_entry = entries
        .next()
        .transpose()
        .map_err(|e| {
            crate::tr!(
                "Couldn't inspect the selected folder {}: {}",
                picked.display(),
                e
            )
        })?
        .is_some();
    Ok(if has_entry {
        picked.join(current.file_name().unwrap_or_default())
    } else {
        picked.to_path_buf()
    })
}

/// The folder picker intentionally lets the user choose an existing empty directory as the new
/// sync root. Remove only that empty directory; if it changed since review, stop safely.
fn remove_empty_destination(dest: &Path) -> Result<(), String> {
    match fs::symlink_metadata(dest) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => fs::remove_dir(dest)
            .map_err(|e| {
                crate::tr!(
                    "Couldn't clear the empty destination {}: {}",
                    dest.display(),
                    e
                )
            }),
        Ok(_) => Err(crate::tr!(
            "The destination {} changed after review.",
            dest.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(crate::tr!("Couldn't inspect {}: {}", dest.display(), e)),
    }
}

/// Copies a sync tree to a staging sibling and publishes it without overwriting a path created
/// after the destination check.
fn copy_tree_noreplace(source: &Path, dest: &Path) -> Result<(), String> {
    static NEXT_STAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let parent = dest.parent().unwrap_or(Path::new("/"));
    for _ in 0..1000 {
        let n = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
        let stage = parent.join(format!(".lodg-move-stage-{}-{n}", std::process::id()));
        use std::os::unix::fs::DirBuilderExt;
        match fs::DirBuilder::new().mode(0o700).create(&stage) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(crate::tr!("Couldn't prepare a safe copy: {}", e)),
        }
        let payload = stage.join("payload");
        let copied = Command::new("cp")
            .args(["-a", "--reflink=auto", "-T", "--"])
            .arg(source)
            .arg(&payload)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !copied {
            let _ = fs::remove_dir_all(&stage);
            return Err(crate::tr!(
                "Copying to {} failed (is there enough space?). The original remains in {}.",
                dest.display(),
                source.display()
            ));
        }
        if let Err(e) = remove_empty_destination(dest) {
            let _ = fs::remove_dir_all(&stage);
            return Err(e);
        }
        match core::rename_noreplace(&payload, dest) {
            Ok(()) => {
                fs::remove_dir(&stage).map_err(|e| {
                    format!(
                        "The copy is in {}, but couldn't clean up {}: {e}",
                        dest.display(),
                        stage.display()
                    )
                })?;
                return Ok(());
            }
            Err(e) => {
                let _ = fs::remove_dir_all(&stage);
                return Err(format!(
                    "Couldn't publish the copied folder at {}: {e}",
                    dest.display()
                ));
            }
        }
    }
    Err("Couldn't allocate a staging folder after 1,000 attempts.".into())
}

fn move_folder_start(ctx: &Shared) {
    let Some(acc) = current(ctx) else { return };
    if ctx.borrow().preview.is_some() {
        return;
    }
    let near = acc.sync_dir.parent().unwrap_or(&acc.sync_dir).to_path_buf();
    pick_folder(
        crate::tr!("Choose where to move the OneDrive folder"),
        &near,
        move |ctx, picked| {
            match picked {
            Ok(Some(p)) => move_folder_to(ctx, &acc, &core::expand_tilde(&p)),
            Ok(None) => {}
            Err(()) => ctx.borrow().ui().set_s_msg(ss(crate::tr!(
                "No folder chooser is available on this desktop, so the folder can't be moved from here."
            ))),
        }
        },
    );
}

/// What else goes along when the OneDrive folder is somewhere else now: backed-up folders, and where
/// screenshots are saved. Says what still points to the old place, if anything does.
fn follow_folder(acc: &AccountInfo, old: &Path, new: &Path) -> Option<String> {
    let mut left = crate::backup::follow(&acc.confdir, old, new);
    if let Err(e) = follow_screenshots(&acc.key(), old, new) {
        eprintln!("drivedeck: screenshots: {e}");
        left.push(crate::tr!("Screenshots"));
    }
    (!left.is_empty()).then(|| {
        crate::tr!(
            "These still point to the old place: {}. Turn each of them off and on again.",
            left.join(", ")
        )
    })
}

fn both(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (a, b) => a.or(b),
    }
}

fn follow_screenshots(account: &str, old: &Path, new: &Path) -> Result<(), String> {
    let Some(saved) = AppSettings::load().screenshot_save else {
        return Ok(());
    };
    let plain = |p: &Path| match saved.tool {
        core::ScreenshotTool::Spectacle => file_url(p),
        core::ScreenshotTool::Flameshot => p.to_string_lossy().to_string(),
    };
    let rest = saved.applied_value.strip_prefix(&plain(old));
    let Some(rest) = rest.filter(|r| saved.account == account && r.starts_with('/')) else {
        return Ok(());
    };
    let value = format!("{}{rest}", plain(new));
    let text = fs::read_to_string(&saved.config_file).map_err(|e| e.to_string())?;
    let (group, key) = screenshot_tool_keys(&saved.tool);
    // (chosen in the tool itself since: that stays)
    if ini_value(&text, group, key).as_deref() == Some(&saved.applied_value) {
        let updated = set_ini_value(&text, group, key, Some(&value));
        write_ini_if_unchanged(&saved.config_file, &text, &updated)?;
        AppSettings::update(|s| {
            if let Some(s) = &mut s.screenshot_save {
                s.applied_value = value;
            }
        })
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// "Use the new location": the drive with the OneDrive folder is at another place now. Nothing is
/// moved or copied; the account is told where its folder is, and the preview shows what syncing
/// there would do.
fn use_new_location(ctx: &Shared) {
    let Some(acc) = current(ctx) else { return };
    let ui = ctx.borrow().ui();
    if ctx.borrow().preview.is_some() || ui.get_s_busy() {
        return;
    }
    let shown = {
        let c = ctx.borrow();
        let at = c.accounts.iter().position(|a| a.key() == acc.key());
        at.and_then(|i| c.moved.get(i).cloned().flatten())
    };
    let Some(shown) = shown else { return };
    ui.set_s_busy(true);
    ui.set_s_msg(ss(crate::tr!("Checking the folder at its new location…")));
    let mut there = acc.clone();
    there.sync_dir = shown.clone();
    bg(
        move || -> Result<(Option<String>, core::BusyMarker), String> {
            // (looked at again: the drive may have gone, or come back to its old place)
            if core::moved_folder(&acc).as_deref() != Some(&shown) {
                return Err(crate::tr!(
                    "The drive isn't there any more. Nothing was changed."
                ));
            }
            if let Some(why) = core::unsuitable_sync_folder(&shown) {
                return Err(why);
            }
            // (removed ones too: their files are still there)
            let others: Vec<(String, PathBuf)> =
                core::discover_including_hidden(&AppSettings::load())
                    .into_iter()
                    .filter(|a| a.key() != acc.key() && a.in_the_way(&shown, acc.is_nextcloud()))
                    .map(|a| (a.name, a.sync_dir))
                    .collect();
            if let Some((name, dir)) = others.first() {
                return Err(crate::tr!(
                    "That folder overlaps with \"{}\" ({}). Pick a separate folder.",
                    name,
                    dir.display()
                ));
            }
            let busy = core::BusyMarker::try_new(&acc.confdir).map_err(|e| {
                crate::tr!(
                    "Couldn't protect this account from another sync operation: {}",
                    e
                )
            })?;
            let mut cfg = ClientConfig::load(&acc.confdir);
            cfg.set("sync_dir", Some(&shown.to_string_lossy()));
            let no_trash = crate::trash::follow(&mut cfg, &shown);
            if core::needs_disable_permission_set(&shown)
                && core::client_knows("disable_permission_set", core::client_numbers())
            {
                cfg.set("disable_permission_set", Some("true"));
            }
            cfg.save()
                .map_err(|e| crate::tr!("Couldn't save the new folder in the settings: {}", e))?;
            core::repair_managed_units();
            let left = follow_folder(&acc, &acc.sync_dir, &shown);
            Ok((both(left, no_trash), busy))
        },
        move |ctx, r| {
            let ui = ctx.borrow().ui();
            ui.set_s_busy(false);
            refresh(ctx);
            match r {
                Err(e) => ui.set_s_msg(ss(e)),
                Ok((left, busy)) => {
                    ui.set_s_drive_moved(ss(""));
                    ui.set_s_folder(ss(there.sync_dir.to_string_lossy()));
                    ui.set_mv_from(ss(core::a_name(&there.sync_dir.to_string_lossy())));
                    let mut said = crate::tr!(
                        "Your OneDrive folder's new location is saved. The sync engine needs a full resync to carry on there — check the preview."
                    );
                    if let Some(left) = &left {
                        said = format!("{said} {left}");
                    }
                    ui.set_s_msg(ss(said));
                    start_preview(
                        ctx,
                        &there,
                        &crate::tr!("Carry on at the new location"),
                        PreviewChange {
                            // (else the tray starts it, as its drive is back)
                            busy: Some(busy),
                            sync_list: None,
                            config: Vec::new(),
                            mode: PreviewMode::Resync,
                            dry_run: true,
                            checks: None,
                            // (the preview covers the message above)
note: both(Some(crate::tr!("Your files are already in the new folder, so little or nothing should need to transfer.")), left).unwrap_or_default(),
                        },
                    );
                }
            }
        },
    );
}

/// What happened to the files when moving the OneDrive folder.
enum Moved {
    Renamed,
    /// Copied to another drive; the old folder is still there
    Copied,
}

fn move_folder_to(ctx: &Shared, acc: &AccountInfo, picked: &Path) {
    let ui = ctx.borrow().ui();
    let old = acc.sync_dir.clone();
    let dest = match move_destination(picked, &old).and_then(|path| {
        core::resolve_path(&path)
            .ok_or_else(|| crate::tr!("Couldn't safely resolve the selected destination folder."))
    }) {
        Ok(path) => path,
        Err(e) => {
            ui.set_s_msg(ss(e));
            return;
        }
    };
    let old_meta = match fs::symlink_metadata(&old) {
        Ok(meta) => meta,
        Err(e) => {
            ui.set_s_msg(ss(crate::tr!("Couldn't inspect {}: {}", old.display(), e)));
            return;
        }
    };
    if old_meta.file_type().is_symlink() {
        ui.set_s_msg(ss(crate::tr!(
            "{} is a symbolic link. Move the actual sync folder or choose a new folder in Options first.",
            old.display()
        )));
        return;
    }
    if !old_meta.is_dir() {
        ui.set_s_msg(ss(crate::tr!(
            "{} isn't there (is its drive connected?), so there's nothing to move.",
            old.display()
        )));
        return;
    }
    let destination_fs_path = if fs::symlink_metadata(&dest).is_ok() {
        dest.clone()
    } else {
        dest.parent().unwrap_or(Path::new("/")).to_path_buf()
    };
    let destination_dev = match fs::metadata(&destination_fs_path) {
        Ok(meta) => meta.dev(),
        Err(e) => {
            ui.set_s_msg(ss(crate::tr!(
                "Couldn't inspect {}: {}",
                destination_fs_path.display(),
                e
            )));
            return;
        }
    };
    if let Some(why) = core::unsuitable_sync_folder(&dest) {
        ui.set_s_msg(ss(why));
        return;
    }
    if core::paths_overlap(&dest, &old) {
        ui.set_s_msg(ss(
            "Pick a folder outside the current OneDrive folder (and not one that holds it).",
        ));
        return;
    }
    if let Some(other) = ctx
        .borrow()
        .accounts
        .iter()
        .find(|a| a.key() != acc.key() && core::paths_overlap(&a.sync_dir, &old))
    {
        ui.set_s_msg(ss(crate::tr!(
            "\"{}\" syncs this folder, too, and wouldn't find it any more. Remove one of the two accounts first (your files stay).",
            other.name
        )));
        return;
    }
    if let Some(other) = ctx
        .borrow()
        .accounts
        .iter()
        .find(|a| a.key() != acc.key() && core::paths_overlap(&a.sync_dir, &dest))
    {
        ui.set_s_msg(ss(crate::tr!(
            "That folder overlaps with \"{}\" ({}). Pick a separate folder.",
            other.name,
            other.sync_dir.display()
        )));
        return;
    }
    match fs::read_dir(&dest) {
        Ok(mut entries) => match entries.next() {
            Some(Ok(_)) => {
                ui.set_s_msg(ss(crate::tr!(
                    "{} already exists and isn't empty. Pick an empty folder.",
                    dest.display()
                )));
                return;
            }
            Some(Err(e)) => {
                ui.set_s_msg(ss(crate::tr!("Couldn't inspect {}: {}", dest.display(), e)));
                return;
            }
            None => {}
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            ui.set_s_msg(ss(crate::tr!("Couldn't inspect {}: {}", dest.display(), e)));
            return;
        }
    }
    ui.set_s_msg(ss(crate::tr!(
        "Moving the folder to {}… The sync engine is paused meanwhile.",
        dest.display()
    )));
    let (unit, confdir) = (acc.unit.clone(), acc.confdir.clone());
    let (source_dev, source_ino) = (old_meta.dev(), old_meta.ino());
    let (mut moved_acc, account) = (acc.clone(), acc.clone());
    moved_acc.sync_dir = dest.clone();
    let old_shown = old.display().to_string();
    bg(
        move || -> Result<(Moved, Option<String>), String> {
            let _busy = core::BusyMarker::try_new(&confdir).map_err(|e| {
                crate::tr!(
                    "Couldn't protect this account from another sync operation: {}",
                    e
                )
            })?;
            let was_active = unit.as_deref().is_some_and(|u| core::unit_state(u).active);
            // stopped even when idle, so nothing starts it mid-move; if stopping fails it is
            // still in the state it was, so there is nothing to put back
            if let Some(u) = unit.as_deref() {
                let (ok, err) = core::systemctl(&["stop", u]);
                if !ok {
                    return Err(crate::tr!("Couldn't stop the sync engine: {}", err.trim()));
                }
            }
            let operation = (|| {
                let current_source = fs::symlink_metadata(&old)
                    .map_err(|e| crate::tr!("Couldn't recheck {}: {}", old.display(), e))?;
                if current_source.file_type().is_symlink()
                    || !current_source.is_dir()
                    || current_source.dev() != source_dev
                    || current_source.ino() != source_ino
                {
                    return Err(crate::tr!(
                        "The current sync folder changed while the destination was being reviewed. Refresh and try again."
                    ));
                }
                let current_destination = fs::metadata(&destination_fs_path).map_err(|e| {
                    crate::tr!("Couldn't recheck {}: {}", destination_fs_path.display(), e)
                })?;
                if current_destination.dev() != destination_dev {
                    return Err(crate::tr!(
                        "The destination drive changed while the folder move was being reviewed. Connect the intended drive and try again."
                    ));
                }
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| crate::tr!("Couldn't create {}: {}", parent.display(), e))?;
                }
                let move_result = core::rename_noreplace(&old, &dest);
                let move_result = match move_result {
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        remove_empty_destination(&dest)?;
                        core::rename_noreplace(&old, &dest)
                    }
                    other => other,
                };
                let how = match move_result {
                    Ok(()) => Moved::Renamed,
                    // another drive: copy everything, keeping dates and permissions
                    Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                        copy_tree_noreplace(&old, &dest)?;
                        Moved::Copied
                    }
                    Err(e) => return Err(crate::tr!("Couldn't move the folder: {}", e)),
                };
                let mut cfg = ClientConfig::load(&confdir);
                cfg.set("sync_dir", Some(&dest.to_string_lossy()));
                let no_trash = crate::trash::follow(&mut cfg, &dest);
                if core::needs_disable_permission_set(&dest)
                    && core::client_knows("disable_permission_set", core::client_numbers())
                {
                    cfg.set("disable_permission_set", Some("true"));
                }
                if let Err(e) = cfg.save() {
                    let rollback = match how {
                        Moved::Renamed => fs::rename(&dest, &old),
                        // Keep the copied data: the destination may have existed before the
                        // operation, and deleting it would make rollback less safe than recovery.
                        Moved::Copied => Ok(()),
                    };
                    return Err(match rollback {
                        Ok(()) => {
                            crate::tr!("Couldn't save the new folder in the settings: {}", e)
                        }
                        Err(rollback) => crate::tr!(
                            "Couldn't save the new folder in the settings: {}; rollback also failed: {}",
                            e,
                            rollback
                        ),
                    });
                }
                Ok((how, no_trash))
            })();
            // the folder may now be on another drive (or no longer on one): the units wait for the
            // right one before anything starts again (it is stopped now, so nothing restarts here)
            let operation = operation.map(|(how, no_trash)| {
                core::repair_managed_units();
                (how, both(follow_folder(&account, &old, &dest), no_trash))
            });
            let restarted = if was_active {
                let u = unit.as_deref().unwrap();
                let (ok, err) = core::systemctl(&["start", u]);
                Some(if ok {
                    Ok(())
                } else {
                    Err(err.trim().to_string())
                })
            } else {
                None
            };
            match (operation, restarted) {
                (Ok(done), Some(Ok(()))) | (Ok(done), None) => Ok(done),
                (Err(e), Some(Ok(()))) | (Err(e), None) => Err(e),
                (Ok((_, left)), Some(Err(restart))) => {
                    let said = crate::tr!(
                        "The folder operation finished, but the sync engine couldn't be restarted: {}",
                        restart
                    );
                    Err(match left {
                        Some(left) => format!("{said} {left}"),
                        None => said,
                    })
                }
                (Err(operation), Some(Err(restart))) => Err(crate::tr!(
                    "{}; the sync engine couldn't be restarted: {}",
                    operation,
                    restart
                )),
            }
        },
        move |ctx, r| {
            let ui = ctx.borrow().ui();
            refresh(ctx);
            match r {
                Err(e) => ui.set_s_msg(ss(e)),
                Ok((how, left)) => {
                    ui.set_s_folder(ss(moved_acc.sync_dir.to_string_lossy()));
                    ui.set_mv_from(ss(core::a_name(&moved_acc.sync_dir.to_string_lossy())));
                    let said = match how {
                        Moved::Renamed => crate::tr!(
                            "Folder moved. The sync engine needs a full resync to carry on there — check the preview."
                        ),
                        Moved::Copied => crate::tr!(
                            "Folder copied. Your old folder ({}) was left untouched and is no longer synced: once you've checked your files in the new place, delete it yourself to free the space. Next, check the preview to carry on syncing.",
                            old_shown
                        ),
                    };
                    ui.set_s_msg(ss(match &left {
                        Some(left) => format!("{said} {left}"),
                        None => said,
                    }));
                    start_preview(
                        ctx,
                        &moved_acc,
                        &crate::tr!("Finish moving the folder"),
                        PreviewChange {
                            busy: None,
                            sync_list: None,
                            config: Vec::new(),
                            mode: PreviewMode::Resync,
                            dry_run: true,
                            checks: None,
                            // (the preview covers the message above)
note: both(Some(crate::tr!("Your files are already in the new folder, so little or nothing should need to transfer.")), left).unwrap_or_default(),
                        },
                    );
                }
            }
        },
    );
}

/// Finds libraries from what was typed: a pasted SharePoint address opens that site; anything
/// else searches the sites the chosen account belongs to (empty lists them all).
fn add_search(ctx: &Shared) {
    let c = ctx.borrow();
    let ui = c.ui();
    if ui.get_add_busy() {
        return;
    }
    let accs = business_accounts(&c);
    let Some(from) = accs.get(ui.get_add_from_index().max(0) as usize).cloned() else {
        ui.set_add_msg(ss(crate::tr!(
            "Add and sign in to a work or school account first."
        )));
        return;
    };
    let query = ui.get_add_query().trim().to_string();
    let cached = c.token(&from.key());
    ui.set_add_busy(true);
    ui.set_add_msg(ss(if query.starts_with("http") {
        "Opening that site…"
    } else {
        "Looking through your sites…"
    }));
    drop(c);
    let key = from.key();
    bg(
        move || {
            let t = online(&from, cached)?;
            let found = if query.starts_with("http") {
                graph::libraries_at_url(t.microsoft()?, &query)?
            } else {
                (graph::find_libraries(t.microsoft()?, &query)?, None)
            };
            Ok::<_, String>((t, found))
        },
        move |ctx, r| {
            let mut c = ctx.borrow_mut();
            let ui = c.ui();
            ui.set_add_busy(false);
            match r {
                Ok((t, (libs, pick))) => {
                    c.tokens.insert(key, t);
                    ui.set_add_msg(ss(if libs.is_empty() {
                        "No libraries found. Paste the site's address from your browser, or type part of its name."
                    } else {
                        ""
                    }));
                    let labels: Vec<SharedString> = libs
                        .iter()
                        .map(|l| ss(format!("{}  —  {}", l.site, l.name)))
                        .collect();
                    ui.set_add_libraries(ModelRc::new(VecModel::from(labels)));
                    ui.set_add_lib_index(-1);
                    c.libraries = libs;
                    // a single library, or an address pointing into one, picks itself
                    let auto = pick.or((c.libraries.len() == 1).then_some(0));
                    drop(c);
                    if let Some(i) = auto {
                        add_lib_picked(ctx, i);
                    }
                }
                Err(e) => ui.set_add_msg(ss(e)),
            }
        },
    );
}

fn add_lib_picked(ctx: &Shared, i: usize) {
    let c = ctx.borrow();
    let ui = c.ui();
    ui.set_add_lib_index(i as i32);
    if let Some(l) = c.libraries.get(i) {
        let name = unique_name(
            &c,
            &if l.name == "Documents" || l.name == "Shared Documents" {
                l.site.clone()
            } else {
                format!("{} - {}", l.site, l.name)
            },
        );
        ui.set_add_name(ss(&name));
        ui.set_add_folder(ss(
            default_folder(&core::home(), &name, true).to_string_lossy()
        ));
    }
}

fn new_confdir(name: &str, accounts: &[AccountInfo]) -> PathBuf {
    let default = core::config_home().join("onedrive");
    if !default.exists() && accounts.iter().all(|a| a.confdir != default) {
        return default;
    }
    let base = core::slug(name);
    (1..)
        .map(|n| {
            core::config_home().join(if n == 1 {
                format!("onedrive-{base}")
            } else {
                format!("onedrive-{base}-{n}")
            })
        })
        .find(|p| !p.exists())
        .unwrap()
}

fn add_create(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    if ui.get_add_busy() {
        return;
    }
    ui.set_client_done(ss(""));
    if ui.get_add_mode() == 3 {
        cloud::add(ctx);
        return;
    }
    ui.set_add_busy(true);
    ui.set_add_msg(ss(crate::tr!("Checking the OneDrive client…")));
    bg(core::check_client, |ctx, check| {
        if let Some(why) = client_blocker_for(check.clone()) {
            let ui = ctx.borrow().ui();
            ui.set_add_busy(false);
            ui.set_add_msg(ss(why));
            // (it wasn't needed till now)
            match check {
                core::ClientCheck::NotNeeded => show_client_check(ctx, &core::ClientCheck::Missing),
                _ => check_client(),
            }
            return;
        }
        add_create_ready(ctx);
        ctx.borrow().ui().set_add_busy(false);
    });
}

/// The name and the folder on the "Add an account" page, or why they won't do.
fn add_checked(ctx: &Shared) -> Result<(String, PathBuf), String> {
    let c = ctx.borrow();
    let ui = c.ui();
    let name = ui.get_add_name().trim().to_string();
    let folder = ui.get_add_folder().trim().to_string();
    if name.is_empty() || folder.is_empty() {
        return Err(crate::tr!(
            "Give the account a name and pick a local folder."
        ));
    }
    if name_taken(&c, &name, None) {
        return Err(crate::tr!(
            "You already have an account called \"{}\". Pick a different name.",
            name
        ));
    }
    let folder = core::expand_tilde(&folder);
    if let Some(why) = core::unsuitable_sync_folder(&folder) {
        return Err(why);
    }
    let nextcloud = ui.get_add_mode() == 3;
    let (same, other): (Vec<_>, Vec<_>) = c
        .accounts
        .iter()
        .filter(|a| core::paths_overlap(&a.sync_dir, &folder))
        .partition(|a| a.is_nextcloud() == nextcloud);
    if let Some(other) = same.first() {
        return Err(crate::tr!(
            "That folder overlaps with \"{}\" ({}). Pick a separate folder.",
            other.name,
            other.sync_dir.display()
        ));
    }
    // (another service's: asked once, for this very folder)
    let typed = ui.get_add_folder();
    let sure = ui.get_add_both() == typed;
    if sure {
        return Ok((name, folder));
    }
    let app = drivedeck_core::nextcloud::app_folders()
        .iter()
        .any(|d| core::paths_overlap(d, &folder));
    let known = other.first().map(|a| a.name.clone());
    let why = if app && nextcloud {
        crate::tr!(
            "Nextcloud's own app syncs this folder. Remove the folder there first (your files stay), so that only one of the two brings your Nextcloud here."
        )
    } else if let Some(who) = known.or(app.then(|| "Nextcloud".to_string())) {
        crate::tr!(
            "\"{}\" already syncs this folder. Both can: then every change goes to both services, deletes too. Let the first one finish syncing before you add the second.",
            who
        )
    } else {
        return Ok((name, folder));
    };
    ui.set_add_both(typed);
    Err(why)
}

/// The settings of a new account are there: it's named, listed, and opened.
fn add_show(
    ctx: &Shared,
    confdir: &Path,
    name: &str,
    kind: Option<&str>,
) -> Result<AccountInfo, String> {
    let key = confdir.to_string_lossy().to_string();
    AppSettings::update(|s| {
        let p = s.prefs_mut(confdir);
        p.name = Some(name.to_string());
        if let Some(k) = kind {
            p.kind = Some(k.into());
        }
        s.hidden.retain(|h| h != &key);
    })
    .map_err(|e| e.to_string())?;
    let s = AppSettings::load();
    let acc = core::discover(&s)
        .into_iter()
        .find(|a| a.confdir == confdir)
        .ok_or_else(|| {
            crate::tr!("Created the account but couldn't find it again — try reopening the app.")
        })?;
    let index = {
        let mut c = ctx.borrow_mut();
        c.accounts.push(acc.clone());
        // a placeholder until the next refresh reads its real status
        c.statuses.push(Status {
            phase: if acc.signed_in {
                Phase::Unknown
            } else {
                Phase::SignedOut
            },
            last_complete: None,
            stalled_since: None,
            last_error: None,
            blocked: Vec::new(),
            big_delete: None,
            unit: Default::default(),
        });
        c.settings = s;
        c.accounts.len() - 1
    };
    // through select(), so nothing from the previously shown account lingers on the page
    select(ctx, index as i32);
    Ok(acc)
}

fn add_create_ready(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    let mode = ui.get_add_mode();
    let (name, folder) = match add_checked(ctx) {
        Ok(v) => v,
        Err(why) => {
            ui.set_add_msg(ss(why));
            return;
        }
    };
    // a national cloud has to be set before the first sign-in, and needs the tenant
    let cloud = if mode == 1 {
        advanced::CLOUDS
            .get(ui.get_add_cloud().max(0) as usize)
            .map_or("", |(v, _)| *v)
    } else {
        ""
    };
    let tenant = ui.get_add_tenant().trim().to_string();
    if !cloud.is_empty() {
        if tenant.is_empty() {
            ui.set_add_msg(ss(crate::tr!(
                "A national cloud account needs your organisation's tenant (ask its IT team)."
            )));
            return;
        }
        if let Err(e) = advanced::check_tenant(&tenant) {
            ui.set_add_msg(ss(crate::tr!("The tenant {}.", e)));
            return;
        }
    }
    let c = ctx.borrow();
    let library = if mode == 2 {
        let Some(l) = c
            .libraries
            .get(ui.get_add_lib_index().max(-1) as usize)
            .cloned()
        else {
            ui.set_add_msg(ss(crate::tr!("Search for and pick a library first.")));
            return;
        };
        let Some(from) = business_accounts(&c)
            .get(ui.get_add_from_index().max(0) as usize)
            .cloned()
        else {
            return;
        };
        Some((l, from))
    } else {
        None
    };
    let confdir = new_confdir(&name, &c.accounts);
    drop(c);

    let setup = (|| -> Result<(), String> {
        fs::create_dir_all(&folder)
            .map_err(|e| crate::tr!("Couldn't create {}: {}", folder.display(), e))?;
        core::create_private_dir(&confdir).map_err(|e| e.to_string())?;
        let mut cfg = ClientConfig::load(&confdir);
        cfg.set("sync_dir", Some(&folder.to_string_lossy()));
        let client = core::client_numbers();
        if core::needs_disable_permission_set(&folder)
            && core::client_knows("disable_permission_set", client)
        {
            cfg.set("disable_permission_set", Some("true"));
        }
        // "Keep my file dates" on from the start: editors such as LibreOffice otherwise warn that
        // someone else changed a document after each upload (only accounts this app sets up)
        if core::client_knows("force_session_upload", client) {
            cfg.set("force_session_upload", Some("true"));
        }
        // what's deleted online can be got back here, also files that never were online (only
        // accounts this app sets up)
        crate::trash::turn_on(&mut cfg, &folder, client);
        if !cloud.is_empty() {
            cfg.set("azure_ad_endpoint", Some(cloud));
            cfg.set("azure_tenant_id", Some(&tenant));
        }
        if let Some((lib, from)) = &library {
            cfg.set("drive_id", Some(&lib.drive_id));
            let fcfg = ClientConfig::load(&from.confdir);
            for k in ["application_id", "azure_ad_endpoint", "azure_tenant_id"] {
                if let Some(v) = fcfg.get(k) {
                    cfg.set(k, Some(&v));
                }
            }
            fs::copy(
                from.confdir.join("refresh_token"),
                confdir.join("refresh_token"),
            )
            .map_err(|e| crate::tr!("Couldn't copy the sign-in: {}", e))?;
        }
        cfg.save().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = setup {
        ui.set_add_msg(ss(e));
        return;
    }
    let first = ctx.borrow().accounts.is_empty();
    let kind = library.is_some().then_some("sharepoint");
    let acc = match add_show(ctx, &confdir, &name, kind) {
        Ok(a) => a,
        Err(why) => {
            ui.set_add_msg(ss(why));
            return;
        }
    };
    // the first account: Photos was asked about on this page
    if mode == 1 && first && ui.get_photos_offer() {
        if ui.get_photos_wanted() {
            install_photos(ctx);
        } else {
            crate::photos::shown();
        }
    }
    if library.is_some() {
        after_sign_in(acc, true, false);
    } else {
        sign_in(ctx, &acc, Some(true));
    }
    refresh(ctx);
}

// ---------------------------------------------------------------- app page

pub fn autostart_file() -> PathBuf {
    core::config_home()
        .join("autostart")
        .join(format!("{}.desktop", core::APP_ID))
}

pub fn set_autostart(on: bool) -> Result<(), String> {
    let f = autostart_file();
    if on {
        fs::create_dir_all(f.parent().unwrap())
            .map_err(|e| crate::tr!("Couldn't create the autostart folder: {}", e))?;
        let body = format!(
            "[Desktop Entry]\nType=Application\nName={}\nComment={}\nExec={} --tray\nIcon={}\nX-GNOME-Autostart-enabled=true\nNoDisplay=true\n",
            core::APP_NAME,
            crate::tr!("OneDrive sync status"),
            core::desktop_exec(),
            core::APP_ID
        );
        core::atomic_write(&f, body.as_bytes())
            .map_err(|e| crate::tr!("Couldn't save the autostart setting: {}", e))?;
    } else {
        match fs::remove_file(&f) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(crate::tr!("Couldn't remove {}: {}", f.display(), e)),
        }
    }
    Ok(())
}

fn start_tray() {
    let me = core::self_command();
    if let Ok(mut c) = Command::new(me)
        .arg("--tray")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = c.wait();
        });
    }
}

fn prepare_app_page(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    let settings = AppSettings::load();
    prepare_screenshot_settings(ctx, &settings);
    ui.set_app_autostart(autostart_file().exists());
    ui.set_app_stop_on_quit(settings.stop_sync_on_quit);
    show_icon_colour(&ui, settings.menu_colour.as_deref());
    ui.set_app_pause_metered(settings.pause_on_metered.unwrap_or(true));
    ui.set_app_pause_saver(settings.pause_on_power_saver.unwrap_or(true));
    ui.set_app_badges(settings.show_badges.unwrap_or(true));
    ui.set_app_krunner_supported(core::which("krunner").is_some());
    ui.set_app_krunner(settings.krunner_search == Some(true));
    ui.set_app_gnome_search_supported(crate::gnomesearch::provider_file_exists());
    ui.set_app_gnome_search(settings.gnome_search == Some(true));
    ui.set_app_dolphin_offer(crate::badges::dolphin_offer());
    let check = settings.check_updates.unwrap_or(true);
    ui.set_app_check_updates(check);
    if check {
        bg(crate::update::newer_version, |ctx, v| {
            ctx.borrow().ui().set_app_update(ss(v.unwrap_or_default()));
        });
    }
    ui.set_app_version(ss(env!("CARGO_PKG_VERSION")));
    ui.set_app_is_appimage(std::env::var("APPIMAGE").is_ok());
    ui.set_app_msg(ss(""));
    ui.set_app_client_chosen(settings.client_path.is_some());
    ui.set_app_client_msg(ss(""));
    show_app_client(ctx);
    show_photos(ctx);
}

/// DriveDeck Photos: here, or there to install (nothing about it shows otherwise).
fn show_photos(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    let here = core::photos_app().is_some();
    ui.set_photos_here(here);
    ui.set_photos_removable(crate::photos::removable());
    let shown = ui.get_current() == -2 || ctx.borrow().accounts.is_empty();
    if here {
        ui.set_photos_offer(false);
    } else if shown {
        // (App settings and the first account's page: only those show it)
        bg(crate::photos::on_offer, |ctx, offer| {
            let ui = ctx.borrow().ui();
            if !ui.get_photos_here() {
                ui.set_photos_offer(offer);
            }
        });
    }
}

/// What Photos does, in pictures: by itself once, when nothing else is asked or being set up.
fn show_news_once(ctx: &Shared) {
    {
        let c = ctx.borrow();
        if c.settings.photos_shown || !c.accounts.iter().any(|a| a.signed_in) {
            return;
        }
    }
    let asked = Instant::now();
    bg(crate::photos::to_show, move |ctx, show| {
        let ui = ctx.borrow().ui();
        // (busy now, or at work already after a slow answer: the next time the window opens)
        let quiet = ui.get_client_problem().is_empty()
            && !ui.get_something_open()
            && asked.elapsed() < Duration::from_secs(6);
        if show && quiet && ui.get_current() >= 0 {
            crate::photos::shown();
            ui.set_news_by_itself(true);
            ui.set_news_visible(true);
        }
    });
}

fn install_photos(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    if ui.get_photos_busy() {
        return;
    }
    let Some(held) = crate::photos::Installing::start() else {
        return;
    };
    ui.set_photos_busy(true);
    ui.set_photos_msg(ss(""));
    crate::photos::shown();
    bg(
        move || crate::photos::install(held),
        |ctx, _| {
            ctx.borrow().ui().set_photos_busy(false);
            show_photos(ctx);
        },
    );
}

fn remove_photos(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    ui.set_photos_msg(ss(match crate::photos::remove() {
        Ok(()) => crate::tr!("Removed. Your photos stay where they are."),
        Err(e) => crate::tr!("Couldn't remove it: {}", e),
    }));
    show_photos(ctx);
}

/// The About card's "Sync engine" line (which client, which version, chosen or found).
fn show_app_client(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    ui.set_app_client(ss(crate::tr!("Checking the sync engine…")));
    bg(
        || (core::check_client(), core::chosen_client_path()),
        |ctx, (check, chosen)| {
            let using = match &check {
                core::ClientCheck::Ok { path, .. } | core::ClientCheck::TooOld { path, .. } => {
                    Some(path.clone())
                }
                core::ClientCheck::Missing | core::ClientCheck::NotNeeded => None,
            };
            // chosen by hand, or chosen but gone (deleted, moved): then the one found is used
            let how = match &chosen {
                Some(c) if using.as_ref() == Some(c) => crate::tr!(" Chosen by you."),
                Some(c) if using.is_none() => {
                    crate::tr!(" The one you chose ({}) isn't there any more.", c.display())
                }
                Some(c) => crate::tr!(
                    " The one you chose ({}) isn't there any more, so this one is used.",
                    c.display()
                ),
                None => String::new(),
            };
            let client = match check {
                core::ClientCheck::Ok { path, version } => crate::tr!(
                    "Sync engine: OneDrive Client for Linux {} ({})",
                    version,
                    path.display()
                ),
                core::ClientCheck::TooOld { path, version } => crate::tr!(
                    "Sync engine: OneDrive Client for Linux {} ({}) — too old, please update it.",
                    version,
                    path.display()
                ),
                core::ClientCheck::Missing => {
                    crate::tr!("Sync engine: the OneDrive Client for Linux isn't installed.")
                }
                core::ClientCheck::NotNeeded => {
                    crate::tr!("Sync engine: DriveDeck itself, for Nextcloud.")
                }
            };
            ctx.borrow().ui().set_app_client(ss(client + &how));
            ctx.borrow().ui().set_app_client_chosen(chosen.is_some());
        },
    );
}

/// "Check for problems": runs the checks off the window's thread and shows them, after `first`
/// (the outcome of a fix, or "").
fn run_doctor(ctx: &Shared, first: String) {
    ctx.borrow().ui().set_app_doctor_busy(true);
    bg(
        || {
            let (checks, dates) = crate::doctor::checks_and_dates();
            (
                checks
                    .iter()
                    .map(crate::doctor::line)
                    .collect::<Vec<_>>()
                    .join("\n"),
                dates,
            )
        },
        move |ctx, (text, dates)| {
            let ui = ctx.borrow().ui();
            ui.set_app_doctor_busy(false);
            ui.set_app_doctor_dates(dates);
            ui.set_app_doctor(ss(if first.is_empty() {
                text
            } else {
                format!("{first}\n\n{text}")
            }));
        },
    );
}

/// After the client was chosen by hand or set back to automatic: point the sync services at it
/// (only ones this app made, and only those whose program changed are restarted), then show it.
fn client_changed(ctx: &Shared, msg: String) {
    ctx.borrow().ui().set_app_client_msg(ss(msg));
    put_client_to_work(false);
    check_client();
    show_app_client(ctx);
}

/// "Choose the client…": pick a program, check it really is the client (2.5.0 or newer), then
/// keep it in this app's settings. Nothing is saved when it isn't the client.
fn choose_client(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    if ui.get_app_client_busy() {
        return;
    }
    ui.set_app_client_busy(true);
    ui.set_app_client_msg(ss(""));
    let near = core::client_binary()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
    pick_file(
        crate::tr!("Choose the OneDrive client (the program called onedrive)"),
        &near,
        |ctx, picked| match picked {
            Ok(Some(p)) => {
                let path = PathBuf::from(p);
                bg(
                    move || {
                        let r = core::validate_client(&path);
                        match r {
                            Ok(v) => core::set_chosen_client(Some(&path))
                                .map(|()| (v, path))
                                .map_err(|e| crate::tr!("Couldn't save the setting: {}", e)),
                            Err(e) => Err(e),
                        }
                    },
                    |ctx, r| {
                        ctx.borrow().ui().set_app_client_busy(false);
                        match r {
                            Ok((version, path)) => client_changed(
                                ctx,
                                crate::tr!(
                                    "Using the OneDrive client {} from {}. Sync services set up by this app now use it.",
                                    version,
                                    path.display()
                                ),
                            ),
                            Err(e) => ctx.borrow().ui().set_app_client_msg(ss(e)),
                        }
                    },
                );
            }
            Ok(None) => ctx.borrow().ui().set_app_client_busy(false),
            Err(()) => {
                let ui = ctx.borrow().ui();
                ui.set_app_client_busy(false);
                ui.set_app_client_msg(ss(crate::tr!(
                    "No file chooser is available on this desktop."
                )));
            }
        },
    );
}

/// "Find it automatically": forget the client chosen by hand.
fn auto_client(ctx: &Shared) {
    match core::set_chosen_client(None) {
        Ok(()) => client_changed(
            ctx,
            crate::tr!("The OneDrive client is found automatically again."),
        ),
        Err(e) => ctx
            .borrow()
            .ui()
            .set_app_client_msg(ss(crate::tr!("Couldn't save the setting: {}", e))),
    }
}

/// For AppImages: add a menu entry, icon and Dolphin actions for the current user.
fn add_to_menu(ctx: &Shared) {
    let r = crate::share::install_menu_entry();
    let ui = ctx.borrow().ui();
    ui.set_app_msg(ss(match r {
        Ok(()) => crate::tr!(
            "Added. Look for \"DriveDeck for OneDrive\" in your applications menu. Right-clicking a file in Dolphin now also shows a OneDrive menu with \"Copy view-only link\", \"Copy editing link\" and \"View on the OneDrive website\"."
        ),
        Err(e) => crate::tr!("Couldn't add it: {}", e),
    }));
}

// ---------------------------------------------------------------- sync client check

/// Looks for the OneDrive Client for Linux and shows the banner while it's missing or too old.
fn check_client() {
    bg(core::check_client, |ctx, check| {
        let ui = ctx.borrow().ui();
        let was_missing = !ui.get_client_problem().is_empty() && !ui.get_client_update();
        show_client_check(ctx, &check);
        if was_missing && let core::ClientCheck::Ok { version, .. } = &check {
            // installed by hand while the window was open
            show_client_done(
                ctx,
                crate::tr!(
                    "Found the OneDrive client ({}). You're ready to sync.",
                    version
                ),
            );
            put_client_to_work(false);
        }
    });
}

/// Once the client is in place: points the sync units at it, restarts running ones when it was
/// replaced (they'd keep using the old program), and starts the ones that were waiting for it.
/// systemctl takes a while per unit, so not on the window's thread.
fn put_client_to_work(replaced: bool) {
    bg(
        move || {
            let restarted = core::repair_managed_units();
            let settings = AppSettings::load();
            if replaced {
                core::restart_active_units(&settings, &restarted);
            }
            core::start_idle_units(&settings);
        },
        |ctx, ()| refresh(ctx),
    );
}

// ---------------------------------------------------------------- sync started outside this app

/// What the outside-start banner says, or "" for nothing to show.
fn outside_start_text(found: &[core::OutsideStart], kept: &[String]) -> String {
    if found.iter().all(|o| kept.contains(&o.unit)) {
        return String::new();
    }
    use core::OutsideKind;
    // the ones the user chose to leave alone aren't brought up again
    let names = |kind: OutsideKind| {
        found
            .iter()
            .filter(|o| o.kind == kind && !kept.contains(&o.unit))
            .map(|o| o.unit.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (everyone, boot, brew) = (
        names(OutsideKind::Everyone),
        names(OutsideKind::Boot),
        names(OutsideKind::Homebrew),
    );
    let mut parts = Vec::new();
    if !everyone.is_empty() {
        parts.push(crate::tr!(
            "A setting for the whole computer starts {} at login for everyone who uses it.",
            everyone
        ));
    }
    if !boot.is_empty() {
        parts.push(crate::tr!(
            "A system service, {}, starts syncing for you when the computer starts.",
            boot
        ));
    }
    if !everyone.is_empty() || !boot.is_empty() {
        parts.push(crate::tr!(
            "Whoever looks after this computer may have set this up on purpose, or an older onedrive package left it behind. While it's there, OneDrive keeps syncing even when the account is turned off here."
        ));
    }
    if !brew.is_empty() {
        parts.push(crate::tr!(
            "Homebrew's own service for the client, {}, is switched on (brew services). It syncs your main account by itself. If this app syncs that account too, the same files are synced twice at once: let one of them do it.",
            brew
        ));
    }
    parts.join(" ")
}

/// The small print under the outside-start banner's buttons, for what it lists.
fn outside_start_hint(found: &[core::OutsideStart]) -> String {
    let password = found.iter().any(|o| o.kind.needs_password());
    let brew = found.iter().any(|o| !o.kind.needs_password());
    match (password, brew) {
        (true, true) => crate::tr!(
            "Turning it off asks for your password and changes nothing else. It can be switched back on with systemctl, and Homebrew's with brew services start."
        ),
        (false, true) => crate::tr!(
            "Turning it off changes nothing else. It can be switched back on with brew services start."
        ),
        _ => crate::tr!(
            "Turning it off asks for your password and changes nothing else. It can be switched back on with systemctl."
        ),
    }
}

fn show_outside_starts() {
    bg(core::outside_starts, |ctx, found| {
        let kept = AppSettings::load().outside_start_kept;
        let ui = ctx.borrow().ui();
        let shown: Vec<core::OutsideStart> = found
            .into_iter()
            .filter(|o| !kept.contains(&o.unit))
            .collect();
        ui.set_outside_start(ss(outside_start_text(&shown, &kept)));
        ui.set_outside_start_hint(ss(outside_start_hint(&shown)));
    });
}

/// Accounts whose client ran out of folder watches since it last started (name, unit).
fn out_of_watches() -> Vec<(String, String)> {
    let settings = AppSettings::load();
    core::discover_with_states(&settings)
        .0
        .into_iter()
        .filter_map(|i| Some((i.name, i.unit?)))
        .filter(|(_, unit)| core::watch_limit_hit(unit))
        .collect()
}

fn watch_limit_text(names: &[String], now: Option<u64>) -> String {
    if names.is_empty() {
        return String::new();
    }
    let limit = match now {
        Some(n) => format!(" (now {n})"),
        None => String::new(),
    };
    format!(
        "Linux limits how many folders your programs can watch for changes{limit}, and syncing \
         for {} ran out while setting up. Changes in some folders won't sync until its next full \
         check. Raising the limit fixes it; syncing then restarts.",
        names.join(", ")
    )
}

fn show_watch_limit() {
    bg(out_of_watches, |ctx, hit| {
        let ui = ctx.borrow().ui();
        let names: Vec<String> = hit.into_iter().map(|(name, _)| name).collect();
        ui.set_watch_limit(ss(watch_limit_text(&names, core::watch_limit())));
        let to = core::suggested_watch_limit(core::watch_limit().unwrap_or(8192));
        ui.set_watch_limit_hint(ss(format!(
            "Asks for your password and sets it to {to} for this computer \
             (in /etc/sysctl.d/90-drivedeck-inotify.conf; delete that file to undo)."
        )));
    });
}

/// Raises the limit after the user asked to, then restarts the accounts that ran out.
fn raise_watch_limit(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    ui.set_watch_limit_busy(true);
    bg(
        || {
            let to = core::suggested_watch_limit(core::watch_limit().unwrap_or(8192));
            core::raise_watch_limit(to)?;
            for (_, unit) in out_of_watches() {
                core::unit_action("restart", &unit);
            }
            Ok(())
        },
        |ctx, r: Result<(), String>| {
            let ui = ctx.borrow().ui();
            ui.set_watch_limit_busy(false);
            match r {
                // the restarted clients set up their watches again; their new start hides this
                Ok(()) => {
                    ui.set_watch_limit(ss(""));
                    refresh(ctx);
                }
                Err(e) => ui.set_watch_limit_hint(ss(e)),
            }
        },
    );
}

/// Switches off the outside starts after the user asked to: one password prompt for both kinds.
fn turn_off_outside_starts(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    ui.set_outside_start_busy(true);
    bg(
        || {
            use core::OutsideKind;
            // only what the banner showed: not the ones the user chose to leave as they are
            let kept = AppSettings::load().outside_start_kept;
            let mut found = core::outside_starts();
            found.retain(|o| !kept.contains(&o.unit));
            let of = |kind: OutsideKind| -> Vec<&str> {
                found
                    .iter()
                    .filter(|o| o.kind == kind)
                    .map(|o| o.unit.as_str())
                    .collect()
            };
            let (everyone, boot, brew) = (
                of(OutsideKind::Everyone),
                of(OutsideKind::Boot),
                of(OutsideKind::Homebrew),
            );
            // the ones needing the password first: when that window is closed, nothing has changed (review: Homebrew's
            // used to be switched off already)
            if !everyone.is_empty() || !boot.is_empty() {
                // the first argument says how many of the rest are for-everyone units
                let script = r#"n=$1; shift; i=0
for u; do
    if [ "$i" -lt "$n" ]; then systemctl --global disable -- "$u"
    else systemctl disable --now -- "$u"; fi || exit
    i=$((i + 1))
done"#;
                let out = Command::new(clientinstall::elevate())
                    .args(["/bin/sh", "-c", script, "sh", &everyone.len().to_string()])
                    .args(&everyone)
                    .args(&boot)
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| crate::tr!("Couldn't ask for the password: {}", e))?;
                match out.status.code() {
                    Some(0) => {}
                    Some(126) => {
                        return Err(crate::tr!(
                            "Nothing was changed (the password window was closed)."
                        ));
                    }
                    Some(127) => {
                        return Err(crate::tr!(
                            "Nothing was changed: your computer didn't allow it."
                        ));
                    }
                    _ => {
                        return Err(crate::tr!(
                            "That didn't work: {}",
                            String::from_utf8_lossy(&out.stderr).trim()
                        ));
                    }
                }
            }
            // Homebrew's is the user's own unit: no password. `brew services start` undoes it.
            let elevated_done = !everyone.is_empty() || !boot.is_empty();
            for unit in &brew {
                let (ok, out) = core::systemctl(&["disable", "--now", "--", unit]);
                if !ok {
                    return Err(if elevated_done {
                        crate::tr!(
                            "The others were turned off, but {} wasn't: {}",
                            unit,
                            out.trim()
                        )
                    } else {
                        crate::tr!("That didn't work: {}", out.trim())
                    });
                }
            }
            Ok(())
        },
        |ctx, r: Result<(), String>| {
            let ui = ctx.borrow().ui();
            ui.set_outside_start_busy(false);
            match r {
                Ok(()) => {
                    show_outside_starts();
                    refresh(ctx);
                }
                Err(e) => ui.set_outside_start_hint(ss(e)),
            }
        },
    );
}

fn show_client_check(ctx: &Shared, check: &core::ClientCheck) {
    let ui = ctx.borrow().ui();
    let problem = match check {
        core::ClientCheck::Ok { .. } | core::ClientCheck::NotNeeded => String::new(),
        core::ClientCheck::Missing => {
            crate::tr!("The OneDrive Client for Linux isn't installed")
        }
        core::ClientCheck::TooOld { version, .. } => {
            crate::tr!("Your OneDrive Client for Linux ({}) is too old", version)
        }
    };
    let plan = clientinstall::plan();
    ui.set_client_update(false);
    ui.set_client_problem(ss(problem));
    ui.set_client_hint(ss(clientinstall::hint(plan.as_ref())));
    ui.set_client_can_install(plan.is_some());
    if check.is_ok() && !ctx.borrow().update_dismissed {
        check_client_update();
    }
}

/// On Arch, offers to update a client the AUR has a newer version of (pacman doesn't).
/// What's newer than the installed client, and where it can come from
enum ClientNews {
    /// The AUR has it: we can build and install it
    Aur(String, String),
    /// The client's authors released it: (installed, latest, how to get it, can we install it)
    Upstream(String, String, &'static str, bool),
}

fn client_news() -> Option<ClientNews> {
    if !AppSettings::load().check_updates.unwrap_or(true) {
        return None;
    }
    if let Some((installed, newest)) = clientinstall::aur_update() {
        return Some(ClientNews::Aur(installed, newest));
    }
    let (installed, latest) = crate::update::client_news()?;
    let (how, can) = match clientinstall::plan() {
        Some(clientinstall::Plan::Aur) => (
            "Its AUR package hasn't caught up yet; this offers it as soon as it has.",
            false,
        ),
        Some(clientinstall::Plan::AptSource { .. }) => (
            "Updating gets it from the client's own package repository, which may take a few \
             days to have it.",
            true,
        ),
        Some(_) => (
            "Your distribution's own package will have it once the distribution ships it; it \
             arrives with your normal system updates.",
            false,
        ),
        None => ("Update it the way you installed it.", false),
    };
    Some(ClientNews::Upstream(installed, latest, how, can))
}

fn check_client_update() {
    bg(
        || {
            // the authors' own warning (a rebuilt database that takes hours, say) is read here,
            // off the window's thread, so it can be shown with the offer
            client_news().map(|n| (n, crate::update::latest_client_notes()))
        },
        |ctx, news| {
            let ui = ctx.borrow().ui();
            let Some((news, notes)) = news else {
                return;
            };
            if !ui.get_client_problem().is_empty() || ui.get_client_installing() {
                return;
            }
            let (installed, newest, hint, can) = match news {
                ClientNews::Aur(i, n) => (
                    i,
                    n,
                    "It came from the AUR, which your normal software updates don't cover.",
                    true,
                ),
                ClientNews::Upstream(i, n, how, can) => (i, n, how, can),
            };
            ui.set_client_update(true);
            ui.set_client_problem(ss(format!(
                "A newer OneDrive Client for Linux is available ({newest}; you have {installed})"
            )));
            ui.set_client_hint(ss(match notes {
                Some(note) => format!(
                    "{hint}\n\n{}",
                    crate::tr!("From the client's authors: {}", note)
                ),
                None => hint.to_string(),
            }));
            ui.set_client_can_install(can);
        },
    );
}

/// The reason not to start something that needs the client, if there is one.
fn client_blocker() -> Option<String> {
    client_blocker_for(core::check_client())
}

fn client_blocker_for(check: core::ClientCheck) -> Option<String> {
    match check {
        core::ClientCheck::Ok { .. } => None,
        core::ClientCheck::Missing | core::ClientCheck::NotNeeded => Some(
            "Install the OneDrive Client for Linux first — see the note at the top of the window."
                .into(),
        ),
        core::ClientCheck::TooOld { version, .. } => Some(format!(
            "Your OneDrive Client for Linux ({version}) is too old — update it first, see the note at the top of the window."
        )),
    }
}

/// "Install it for me": says what will happen, and offers doing it by hand, before the password.
fn install_client(ctx: &Shared) {
    let Some(plan) = clientinstall::plan() else {
        return;
    };
    let ui = ctx.borrow().ui();
    let update = ui.get_client_update();
    ui.set_ci_title(ss(if update {
        "Update the OneDrive client"
    } else {
        "Install the OneDrive client"
    }));
    ui.set_ci_action(ss(if update { "Update" } else { "Install" }));
    let switch_source = ctx.borrow().switch_source;
    ui.set_ci_text(ss(plan.confirmation_switching(switch_source)));
    ui.set_ci_visible(true);
}

/// Progress lines the installer marks for people; the rest (apt, makepkg…) is only for errors.
const STEP: &str = "STEP ";

fn run_client_install(ctx: &Shared, plan: clientinstall::Plan) {
    let ui = ctx.borrow().ui();
    let switch_source = std::mem::take(&mut ctx.borrow_mut().switch_source);
    let from_source = matches!(plan, clientinstall::Plan::AptSource { .. });
    ui.set_ci_visible(false);
    ui.set_client_installing(true);
    ui.set_client_install_msg(ss(crate::tr!("Your computer will ask for your password…")));
    let out = Arc::new(Mutex::new(String::new()));
    ctx.borrow_mut().install_out = Some(out.clone());
    let was_update = ui.get_client_update();
    bg(
        move || {
            let (mut child, _, readers) =
                spawn_capture(plan.command_switching(switch_source), out.clone(), false)?;
            let status = child.wait()?;
            finish_reading(readers);
            let text = out.lock().unwrap().clone();
            Ok::<_, std::io::Error>((status.code(), text))
        },
        move |ctx, r| {
            ctx.borrow_mut().install_out = None;
            let ui = ctx.borrow().ui();
            ui.set_client_installing(false);
            let check = core::check_client();
            let last = |t: &str| {
                t.lines()
                    .rev()
                    .map(str::trim)
                    .find(|l| !l.is_empty() && !l.starts_with(STEP))
                    .unwrap_or("unknown error")
                    .to_string()
            };
            let failed = match &r {
                Ok((Some(0), _)) => None,
                // the installer itself never started: pkexec's 126 = the password window was
                // closed, 127 = not allowed (wrong password, or no password window available)
                Ok((Some(126), text)) if !text.contains(STEP) => Some(crate::tr!(
                    "Nothing was changed (the password window was closed)."
                )),
                Ok((Some(127), text)) if !text.contains(STEP) => Some(crate::tr!(
                    "Nothing was changed: your computer didn't allow it (the password wasn't accepted, or no password window could be shown)."
                )),
                // install-client's exit 3: the client's package source is still the previous
                // system version's (after a system upgrade). Offer switching it; nothing changed yet.
                // (from the other ways to install, 3 is the package manager's own)
                Ok((Some(3), _)) if from_source && !switch_source => {
                    ctx.borrow_mut().switch_source = true;
                    Some(crate::tr!(
                        "Your computer still gets the OneDrive client from the place set up for your previous system version. Click \"{}\" again to switch it to this version and update. You'll see what changes before anything happens.",
                        if was_update {
                            crate::tr!("Update it for me")
                        } else {
                            crate::tr!("Install it for me")
                        }
                    ))
                }
                Ok((_, text)) => Some(crate::tr!("That didn't work: {}", last(text))),
                Err(e) => Some(crate::tr!("Couldn't start the installer: {}", e)),
            };
            match failed {
                // the client still works: keep offering the update, with the reason
                Some(msg) if was_update && check.is_ok() => {
                    ui.set_client_update(true);
                    ui.set_client_can_install(true);
                    ui.set_client_install_msg(ss(msg));
                }
                Some(msg) => {
                    show_client_check(ctx, &check);
                    ui.set_client_install_msg(ss(msg));
                }
                None => {
                    show_client_check(ctx, &check);
                    ui.set_client_install_msg(ss(""));
                    if let core::ClientCheck::Ok { version, .. } = &check {
                        show_client_done(
                            ctx,
                            if was_update {
                                crate::tr!("The OneDrive client is updated to {}.", version)
                            } else {
                                crate::tr!(
                                    "The OneDrive client is installed. You're ready to sync."
                                )
                            },
                        );
                        put_client_to_work(true);
                    } else {
                        ui.set_client_install_msg(ss(
                            crate::tr!(
                                "It finished, but the OneDrive client still isn't working. The instructions show how to install it by hand."
                            ),
                        ));
                    }
                }
            }
        },
    );
}

/// Shows the installer's latest step while it runs (building on Arch takes minutes).
fn update_install_live(ctx: &Shared) {
    let c = ctx.borrow();
    let Some(out) = c.install_out.clone() else {
        return;
    };
    let out = out.lock().unwrap();
    // Build output can be large, so only the retained tail is scanned for new step markers.
    let tail = out
        .rsplit_once(CAPTURE_OMITTED)
        .map_or(out.as_str(), |(_, tail)| tail);
    let complete = tail.rfind('\n').map_or(0, |i| i + 1);
    if let Some(step) = tail[..complete]
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix(STEP))
    {
        c.ui().set_client_install_msg(ss(step.trim()));
    }
}

/// A short "it worked" note where the banner was. It stays until OK or adding an account: going
/// away by itself would move the page under the pointer.
fn show_client_done(ctx: &Shared, msg: String) {
    let ui = ctx.borrow().ui();
    ui.set_client_install_msg(ss(""));
    ui.set_client_done(ss(msg));
}

/// Another try: what's said of the last one goes.
pub fn clear_update_failure() {
    let _ = slint::invoke_from_event_loop(|| {
        with_ctx(|ctx| {
            let ui = ctx.borrow().ui();
            ui.set_app_update_failure(ss(""));
            ui.set_app_update_details(ss(""));
            ui.set_app_update_copy_message(ss(""));
        });
    });
}

pub fn show_update_failure(reason: String, details: Option<String>) {
    let _ = slint::invoke_from_event_loop(move || {
        with_ctx(|ctx| {
            let ui = ctx.borrow().ui();
            ui.set_app_update_failure(ss(reason));
            ui.set_app_update_details(ss(details.unwrap_or_default()));
            ui.set_app_update_details_open(false);
            ui.set_app_update_copy_message(ss(""));
        });
    });
}

// ---------------------------------------------------------------- uninstall

fn uninstall(ctx: &Shared) {
    let ui = ctx.borrow().ui();
    let keep_setup = ui.get_u_keep_setup();
    ui.set_u_busy(true);
    bg(
        move || {
            let how = crate::uninstall::installed();
            let notes = crate::uninstall::remove_user_files(keep_setup);
            let program = crate::uninstall::remove_program(&how);
            (notes, program, how)
        },
        |ctx, (notes, program, how)| {
            let ui = ctx.borrow().ui();
            ui.set_u_busy(false);
            let mut text = match (&program, how) {
                (Ok(()), crate::uninstall::Installed::BuildDirectory) => {
                    "This app's settings have been removed.".to_string()
                }
                (Ok(()), _) => "The app has been uninstalled.".to_string(),
                (Err(_), _) => "Your settings have been cleaned up.".to_string(),
            };
            for n in notes {
                text.push_str("\n\n• ");
                text.push_str(&n);
            }
            if let Err(e) = program {
                text.push_str("\n\n");
                text.push_str(&e);
            }
            ui.set_u_result(ss(text));
        },
    );
}

// ---------------------------------------------------------------- wiring

fn instance_socket() -> PathBuf {
    core::runtime_dir().join("window.sock")
}

/// If a window is already open, asks it to show `account` and returns true.
/// Asks the open window to show (on `account`), passing on our token to come to the front.
fn hand_off(account: Option<&str>) -> bool {
    match std::os::unix::net::UnixStream::connect(instance_socket()) {
        Ok(mut s) => {
            // the account alone, as before, when there's no token: a window of an older
            // version still open after an update reads it right
            let msg = match core::startup_token() {
                Some(token) => format!("{}\n{token}", account.unwrap_or("")),
                None => account.unwrap_or("").to_string(),
            };
            s.write_all(msg.as_bytes()).is_ok()
        }
        Err(_) => false,
    }
}

static WINDOW_LOCK: Mutex<Option<fs::File>> = Mutex::new(None);

/// Decides whether this launch opens the window. Returns false when an open window took the
/// request instead. Windows started at the same moment race here, so the one that holds
/// `window.lock` (for as long as it runs) is the only one that may listen; the others keep
/// trying to hand off to it while it starts up.
fn claim_window(account: Option<&str>) -> bool {
    let path = instance_socket().with_file_name("window.lock");
    let _ = fs::create_dir_all(path.parent().unwrap());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if hand_off(account) {
            return false;
        }
        let Ok(file) = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
        else {
            return true; // no runtime dir to coordinate in: just open
        };
        if file.try_lock().is_ok() {
            *WINDOW_LOCK.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
            return true;
        }
        if std::time::Instant::now() > deadline {
            // the other window never started listening; better a second window than none
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
}

/// Lets later launches (e.g. "Settings…" in the tray) reuse this window instead of opening another.
fn listen_for_hand_offs() {
    let path = instance_socket();
    let _ = fs::create_dir_all(path.parent().unwrap());
    let _ = fs::remove_file(&path); // a stale socket from a crashed instance
    let Ok(listener) = std::os::unix::net::UnixListener::bind(&path) else {
        return;
    };
    std::thread::spawn(move || {
        for mut conn in listener.incoming().flatten() {
            let mut msg = String::new();
            let _ = conn.read_to_string(&mut msg);
            // "account\ntoken" (older versions sent the account alone)
            let (key, token) = match msg.split_once('\n') {
                Some((k, t)) => (k.to_string(), t.trim().to_string()),
                None => (msg, String::new()),
            };
            if std::env::var_os("LODG_POPUP_DEBUG").is_some() {
                eprintln!("window: handed off (token: {})", !token.is_empty());
            }
            let _ = slint::invoke_from_event_loop(move || {
                with_ctx(|ctx| {
                    let busy = {
                        let c = ctx.borrow();
                        c.preview.is_some()
                            || c.preview_finishing
                            || c.preview_starting.is_some()
                            || c.signin.is_some()
                            || c.signin_starting.is_some()
                    };
                    // an update replaced us: reopen as the new version, unless that would
                    // interrupt a preview or a sign-in
                    if !busy && core::program_file_replaced() {
                        restart_into_new_version(&key);
                        return;
                    }
                    let ui = ctx.borrow().ui();
                    let _ = ui.show();
                    ui.window().set_minimized(false);
                    {
                        // in front of what the user clicked to get here
                        use slint::winit_030::WinitWindowAccessor;
                        ui.window()
                            .with_winit_window(|w| crate::activation::activate(w, &token));
                    }
                    let idx = ctx.borrow().accounts.iter().position(|a| a.key() == key);
                    if let Some(i) = idx {
                        select(ctx, i as i32);
                    }
                    refresh(ctx);
                })
            });
        }
    });
}

/// An update replaced our program while this window was open: open the new version in its
/// place (on the account that was asked for) and close this one.
fn restart_into_new_version(account: &str) {
    let _ = fs::remove_file(instance_socket()); // so the new window doesn't hand back to us
    let mut c = Command::new(core::self_command());
    if !account.is_empty() {
        c.args(["--account", account]);
    }
    if c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
    {
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    }
}

/// Started from a click elsewhere (the tray's icon or panel, a menu): the first window this
/// process opens uses the token that came with it, so it opens in front and gets focus, not
/// behind. Call before the window is made.
pub(crate) fn use_startup_token() {
    let Some(token) = core::startup_token() else {
        return;
    };
    use slint::winit_030::winit::platform::startup_notify::WindowAttributesExtStartupNotify;
    use slint::winit_030::winit::window::ActivationToken;
    // a token works once: the first window gets it, not one recreated later (on Wayland
    // hiding the window and showing it again makes a new one)
    let token = Mutex::new(Some(token));
    let _ = slint::BackendSelector::new()
        .with_winit_window_attributes_hook(move |a| match token.lock().unwrap().take() {
            Some(t) => a.with_activation_token(ActivationToken::from_raw(t)),
            None => a,
        })
        .select();
}

/// The settings window's title (as in app.slint), by which the panel finds it on KDE Plasma.
pub fn window_title() -> &'static str {
    crate::i18n::translate("DriveDeck for OneDrive")
}

pub fn run(account: Option<String>) {
    if !claim_window(account.as_deref()) {
        return;
    }
    let recovery_error = recover_interrupted_preview().err();
    if let Some(e) = &recovery_error {
        crate::share::notify_problem(
            "Preview recovery needs attention",
            &format!(
                "Sync services were not started because preview settings could not be recovered: {e}"
            ),
        );
    }
    core::repair_managed_units();
    if recovery_error.is_none() {
        core::start_idle_units(&AppSettings::load());
    }
    use_startup_token();
    let ui = match AppWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            // started from a menu, a message on the terminal alone would go unseen
            eprintln!("The window couldn't open: {e}");
            let first = e.to_string().lines().next().unwrap_or_default().to_string();
            crate::share::notify_problem(
                &crate::tr!("Couldn't open OneDrive settings"),
                &crate::tr!("The window couldn't open ({}).", first),
            );
            std::process::exit(1);
        }
    };
    ui.global::<Words>().on_of(words_of);
    crate::i18n::select_bundled();
    // Matches the .desktop file name, so desktops show our icon and group the window correctly.
    // Slint only accepts this once its backend exists (after AppWindow::new) and before the
    // window is first shown.
    if let Err(e) = slint::set_xdg_app_id(core::APP_ID) {
        eprintln!("couldn't set the application id: {e}");
    }
    // the look follows the desktop, now and whenever it changes (dark at sunset, say)
    let look = read_look(&ui, Duration::from_millis(1500));
    apply_look(&ui, AppSettings::load().glass, look);
    {
        let weak = ui.as_weak();
        crate::dbus::watch_appearance(move |appearance| {
            let weak = weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    APPEARANCE_CHANGED.store(true, Ordering::Relaxed);
                    let look = Look {
                        appearance,
                        ..*LOOK.lock().unwrap()
                    };
                    apply_look(&ui, AppSettings::load().glass, look);
                }
            });
        });
    }
    let rows = Rc::new(VecModel::<FolderRow>::default());
    ui.set_f_rows(ModelRc::from(rows.clone()));
    let ctx: Shared = Rc::new(RefCell::new(Ctx {
        win: ui.as_weak(),
        settings: AppSettings::load(),
        accounts: Vec::new(),
        statuses: Vec::new(),
        moved: Vec::new(),
        current: None,
        tree: Tree::default(),
        tokens: HashMap::new(),
        activity: Vec::new(),
        libraries: Vec::new(),
        signin: None,
        signin_starting: None,
        cloud: None,
        preview_starting: None,
        preview: None,
        install_out: None,
        switch_source: false,
        update_dismissed: false,
        // The first status snapshot is read off the UI thread before the window appears.
        refreshing: true,
        refresh_again: false,
        close_when_idle: false,
        preview_finishing: false,
        rows,
        backup_ask: None,
        backup_items: Vec::new(),
        conflicts: Vec::new(),
        quota_used: None,
    }));
    CTX.with(|c| *c.borrow_mut() = Some(ctx.clone()));
    listen_for_hand_offs();
    show_outside_starts();
    show_watch_limit();
    check_client();
    show_photos(&ctx);
    let initial_account = account.clone();
    let start_tray_after_load = recovery_error.is_none();
    bg(take_snapshot, move |ctx, snap| {
        let reread = {
            let mut c = ctx.borrow_mut();
            c.refreshing = false;
            std::mem::take(&mut c.refresh_again)
        };
        apply_snapshot(ctx, snap);
        let start = initial_account
            .and_then(|k| {
                ctx.borrow()
                    .accounts
                    .iter()
                    .position(|a| a.key() == k || a.name == k)
            })
            .map(|i| i as i32)
            .unwrap_or(if ctx.borrow().accounts.is_empty() {
                -1
            } else {
                0
            });
        select(ctx, start);
        show_news_once(ctx);
        if start_tray_after_load && !ctx.borrow().accounts.is_empty() {
            start_tray();
        }
        if reread {
            refresh(ctx);
        }
    });

    macro_rules! on {
        ($setter:ident, |$c:ident $(, $arg:ident : $t:ty)*| $body:expr) => {{
            let w = ctx.clone();
            ui.$setter(move |$($arg: $t),*| {
                let $c = &w;
                $body
            });
        }};
    }
    on!(on_select, |c, i: i32| select(c, i));
    on!(on_rename, |c| {
        let Some(acc) = current(c) else { return };
        let name = c.borrow().ui().get_s_name().trim().to_string();
        if name.is_empty() {
            return;
        }
        if name_taken(&c.borrow(), &name, Some(&acc.key())) {
            c.borrow().ui().set_s_msg(ss(format!(
                "You already have an account called \"{name}\". Pick a different name."
            )));
            return;
        }
        let confdir = acc.confdir.clone();
        let saved_name = name.clone();
        let s = match AppSettings::update(|s| {
            s.prefs_mut(&confdir).name = Some(saved_name);
        }) {
            Ok(s) => s,
            Err(e) => {
                c.borrow()
                    .ui()
                    .set_s_msg(ss(crate::tr!("Couldn't save the account name: {}", e)));
                return;
            }
        };
        c.borrow_mut().settings = s;
        if acc.managed
            && let Some(u) = &acc.unit
            && let Err(e) = core::write_managed_unit(u, &name, &acc.confdir)
        {
            c.borrow().ui().set_s_msg(ss(format!(
                "The account name was saved, but its service description couldn't be updated: {e}"
            )));
            refresh(c);
            return;
        }
        c.borrow().ui().set_s_msg(ss(crate::tr!("Renamed.")));
        refresh(c);
    });
    on!(on_open_folder, |c| {
        if let Some(a) = current(c) {
            core::open_sync_dir(&a.sync_dir);
        }
    });
    on!(on_sync_now, |c| {
        let Some(acc) = current(c) else { return };
        c.borrow().ui().set_s_busy(true);
        bg(
            move || {
                if !acc.is_nextcloud()
                    && let Some(why) = client_blocker()
                {
                    (Err(why), true)
                } else {
                    (core::sync_now(&acc).map(|_| ()), false)
                }
            },
            |c, (result, blocked)| {
                c.borrow().ui().set_s_busy(false);
                match result {
                    Ok(()) => c.borrow().ui().set_s_msg(ss(crate::tr!("Syncing now…"))),
                    Err(e) => c.borrow().ui().set_s_msg(ss(e)),
                }
                if blocked {
                    check_client();
                }
                refresh(c);
            },
        );
    });
    on!(on_set_background, |c, on: bool| {
        let Some(acc) = current(c) else { return };
        c.borrow().ui().set_s_busy(true);
        bg(
            move || -> Result<(), String> {
                let u = core::ensure_unit(&acc).map_err(|e| e.to_string())?;
                if on {
                    core::release_hold(&u);
                }
                // never a second client next to a resync or a window's task
                if on && core::account_in_use(&acc.confdir) {
                    return Err(crate::tr!(
                        "This account is busy with another task. Try again when it has finished."
                    ));
                }
                let (ok, msg) =
                    core::systemctl(&[if on { "enable" } else { "disable" }, "--now", &u]);
                if !ok {
                    return Err(msg);
                }
                if on {
                    start_tray();
                    set_autostart(true).map_err(|e| {
                        format!(
                            "Sync is enabled, but the tray couldn't be set to start at login: {e}"
                        )
                    })?;
                }
                Ok(())
            },
            |c, r| {
                let ui = c.borrow().ui();
                ui.set_s_busy(false);
                ui.set_s_msg(ss(r.err().unwrap_or_default()));
                refresh(c);
            },
        );
    });
    on!(on_sign_in, |c| {
        if let Some(acc) = current(c) {
            sign_in(c, &acc, None);
        }
    });
    on!(on_sign_out, |c| sign_out(c));
    on!(on_remove_account, |c| {
        let Some(acc) = current(c) else { return };
        let ui = c.borrow().ui();
        ui.set_r_text(ss(format!(
            "Stop syncing \"{}\" on this computer?\n\nYour files in {} stay where they are, and nothing is deleted online.",
            acc.name,
            acc.sync_dir.display()
        )));
        ui.set_r_delete_config(true);
        ui.set_r_visible(true);
    });
    on!(on_r_confirm, |c| remove_confirm(c));
    on!(on_r_cancel, |c| c.borrow().ui().set_r_visible(false));
    on!(on_si_go_on, |c| cloud::go_on(c));
    on!(on_t_sign_in, |c| cloud::tailscale_sign_in(c));
    on!(on_t_sign_out, |c| cloud::tailscale_sign_out(c));
    on!(on_si_open_url, |c| {
        if let Some(u) = sign_in_page(c) {
            crate::webwindow::open(&u);
        }
    });
    on!(on_si_copy_url, |c| {
        if let Some(u) = sign_in_page(c) {
            let ok = crate::share::copy_to_clipboard(&u);
            c.borrow().ui().set_si_text(ss(if ok {
                "Sign-in link copied. Paste it into any browser, log in, and this window will update by itself."
            } else {
                "Couldn't reach the clipboard. Use \"Open sign-in page again\" instead."
            }));
        }
    });
    on!(on_si_submit, |c| signin_submit(c));
    on!(on_si_close, |c| signin_close(c));
    on!(on_f_sync_all_toggled, |c| render_tree(c));
    on!(on_f_root_toggled, |c| render_tree(c));
    on!(on_f_expand, |c, i: i32| folder_expand(c, i as usize));
    on!(on_f_check, |c, i: i32| folder_check(c, i as usize));
    on!(on_f_reload, |c| {
        if let Some(acc) = current(c) {
            load_folders(c, &acc, true);
        }
    });
    on!(on_f_apply, |c| folders_apply(c));
    on!(on_o_save, |c| save_options(c));
    on!(on_o_dev_open, |c| open_developer_skip_dirs(c));
    on!(on_o_dev_add, |c| add_developer_skip_dirs(c));
    on!(on_o_dev_cancel, |c| c
        .borrow()
        .ui()
        .set_o_dev_visible(false));
    on!(on_move_folder, |c| move_folder_start(c));
    on!(on_b_start, |c, i: i32| backup_start(c, i.max(0) as usize));
    on!(on_b_stop, |c, i: i32| backup_stop(c, i.max(0) as usize));
    on!(on_b_more_toggled, |c| backup_more_toggled(c));
    on!(on_b_choose, |c| backup_choose(c));
    on!(on_bk_confirm, |c| backup_confirm(c));
    on!(on_c_open, |c, i: i32| conflict_open(c, i.max(0) as usize));
    on!(on_c_settle, |c, i: i32, choice: i32| conflict_settle(
        c,
        i.max(0) as usize,
        choice
    ));
    on!(on_o_show_config, |c| show_client_config(c));
    on!(on_o_open_logs, |c| open_log_folder(c));
    on!(on_o_adv_search, |c, q: SharedString| adv_search(c, &q));
    on!(on_a_refresh, |c| {
        if let Some(acc) = current(c) {
            load_activity(c, &acc);
        }
    });
    on!(on_a_show, |c, i: i32| {
        let b = c.borrow();
        if let (Some(acc), Some(p)) = (b.current_account(), b.activity.get(i.max(0) as usize)) {
            core::show_in_folder(&acc.sync_dir.join(p));
        }
    });
    on!(on_p_apply, |c| preview_apply(c));
    on!(on_big_delete_online, |c| big_delete_choose(c, true));
    on!(on_use_new_location, |c| use_new_location(c));
    on!(on_big_delete_restore, |c| big_delete_choose(c, false));
    on!(on_p_cancel, |c| preview_cancel(c));
    on!(on_add_choose, |c, m: i32| add_choose(c, m));
    on!(on_add_browse, |c| add_browse(c));
    on!(on_add_search, |c| add_search(c));
    on!(on_add_lib_picked, |c, i: i32| add_lib_picked(c, i as usize));
    on!(on_add_create, |c| add_create(c));
    on!(on_app_autostart_toggled, |c| {
        let on = c.borrow().ui().get_app_autostart();
        match set_autostart(on) {
            Ok(()) => {
                c.borrow().ui().set_app_msg(ss(""));
                if on {
                    start_tray();
                }
            }
            Err(e) => {
                c.borrow().ui().set_app_autostart(!on);
                c.borrow().ui().set_app_msg(ss(e));
            }
        }
    });
    on!(on_app_add_to_menu, |c| add_to_menu(c));
    on!(on_photos_open, |_c| crate::photos::open(None));
    on!(on_photos_open_folder, |c| {
        if let Some(a) = current(c)
            && core::sync_dir_there(&a.sync_dir)
        {
            crate::photos::open(Some(&a.sync_dir));
        }
    });
    on!(on_photos_install, |c| install_photos(c));
    on!(on_photos_remove, |c| remove_photos(c));
    on!(on_app_doctor_check, |c| run_doctor(c, String::new()));
    on!(on_app_doctor_keep_dates, |c| {
        c.borrow().ui().set_app_doctor_busy(true);
        bg(
            || {
                let infos = take_snapshot().infos;
                let (done, failed) =
                    crate::doctor::keep_file_dates(&crate::doctor::dates_off(&infos));
                // the client reads its config only when it starts
                for a in &done {
                    restart_if_running(a.clone());
                }
                let mut msg = if done.is_empty() {
                    String::new()
                } else {
                    crate::tr!(
                        "\"Keep my file dates\" is on for {}. Syncs that are running restart to pick it up.",
                        done.iter()
                            .map(|a| a.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                };
                for f in failed {
                    msg.push('\n');
                    msg.push_str(&crate::tr!("Couldn't change {}", f));
                }
                msg
            },
            run_doctor,
        );
    });
    on!(on_app_doctor_report, |c| {
        c.borrow().ui().set_app_doctor_busy(true);
        bg(crate::doctor::save_report, |ctx, r| {
            let ui = ctx.borrow().ui();
            ui.set_app_doctor_busy(false);
            match r {
                Ok(file) => {
                    ui.set_app_doctor(ss(crate::tr!(
                        "Saved as {}. It opens now: read it before sharing it.",
                        file.display()
                    )));
                    core::open_path(&file);
                }
                Err(e) => ui.set_app_doctor(ss(e)),
            }
        });
    });
    on!(on_app_bug_start, |c| {
        let ui = c.borrow().ui();
        ui.set_app_bug_visible(true);
        ui.set_app_bug_busy(true);
        ui.set_app_bug_description(ss(""));
        ui.set_app_bug_message(ss(""));
        bg(crate::doctor::bug_report_details, |ctx, details| {
            let ui = ctx.borrow().ui();
            ui.set_app_bug_busy(false);
            // cancelled while it was being collected: don't bring the text back
            if ui.get_app_bug_visible() {
                ui.set_app_bug_report(ss(details));
            }
        });
    });
    on!(on_app_feedback_open, |c| {
        let ui = c.borrow().ui();
        if ui.get_app_feedback().trim().is_empty() {
            return;
        }
        let url = crate::doctor::feedback_url(&ui.get_app_feedback());
        ui.set_app_feedback_message(ss(match &url {
            Some(_) => String::new(),
            None => crate::tr!(
                "That's too long to open this way. Shorten it a little, and add the rest on GitHub."
            ),
        }));
        if let Some(url) = url {
            crate::core::run_detached("xdg-open", &[&url]);
        }
    });
    on!(on_app_bug_open, |c| {
        let ui = c.borrow().ui();
        let description = ui.get_app_bug_description().to_string();
        let details = ui.get_app_bug_report().to_string();
        ui.set_app_bug_busy(true);
        bg(
            move || {
                let report = crate::doctor::compose_bug_report(&description, &details);
                let issue = crate::doctor::bug_issue_url(&description, &report);
                let message = if issue.needs_paste {
                    if crate::share::copy_to_clipboard(&report) {
                        crate::tr!(
                            "The full report was copied to your clipboard. Paste it below the line in the GitHub issue."
                        )
                    } else {
                        match crate::doctor::save_text(&report) {
                            Ok(file) => crate::tr!(
                                "No clipboard tool found. The report was saved as {}. Attach it to the GitHub issue.",
                                file.display()
                            ),
                            Err(e) => e,
                        }
                    }
                } else {
                    crate::tr!("Nothing is sent until you submit the issue in your browser.")
                };
                (report, issue.url, message)
            },
            |ctx, (_, url, message)| {
                let ui = ctx.borrow().ui();
                ui.set_app_bug_busy(false);
                ui.set_app_bug_message(ss(message));
                crate::core::run_detached("xdg-open", &[&url]);
            },
        );
    });
    on!(on_app_bug_copy, |c| {
        let ui = c.borrow().ui();
        let description = ui.get_app_bug_description().to_string();
        let details = ui.get_app_bug_report().to_string();
        ui.set_app_bug_busy(true);
        bg(
            move || {
                let report = crate::doctor::compose_bug_report(&description, &details);
                let message = if crate::share::copy_to_clipboard(&report) {
                    crate::tr!("Copied to clipboard.")
                } else {
                    crate::tr!("No clipboard tool found. Use Save as a file instead.")
                };
                (report, message)
            },
            |ctx, (_, message)| {
                let ui = ctx.borrow().ui();
                ui.set_app_bug_busy(false);
                ui.set_app_bug_message(ss(message));
            },
        );
    });
    on!(on_app_bug_save, |c| {
        let ui = c.borrow().ui();
        let description = ui.get_app_bug_description().to_string();
        let details = ui.get_app_bug_report().to_string();
        ui.set_app_bug_busy(true);
        bg(
            move || {
                let report = crate::doctor::compose_bug_report(&description, &details);
                crate::doctor::save_text(&report)
            },
            |ctx, result| {
                let ui = ctx.borrow().ui();
                ui.set_app_bug_busy(false);
                match result {
                    Ok(file) => {
                        ui.set_app_bug_message(ss(crate::tr!("Saved as {}.", file.display())))
                    }
                    Err(e) => ui.set_app_bug_message(ss(e)),
                }
            },
        );
    });
    on!(on_app_bug_cancel, |c| {
        let ui = c.borrow().ui();
        ui.set_app_bug_visible(false);
        ui.set_app_bug_description(ss(""));
        ui.set_app_bug_report(ss(""));
        ui.set_app_bug_message(ss(""));
    });
    on!(on_app_pause_toggled, |c| {
        let ui = c.borrow().ui();
        let pause_metered = (!ui.get_app_pause_metered()).then_some(false);
        let pause_saver = (!ui.get_app_pause_saver()).then_some(false);
        if let Err(e) = AppSettings::update(|s| {
            s.pause_on_metered = pause_metered;
            s.pause_on_power_saver = pause_saver;
        }) {
            ui.set_app_msg(ss(crate::tr!("Couldn't save the setting: {}", e)));
        }
    });
    on!(on_app_krunner_toggled, |c| {
        let ui = c.borrow().ui();
        let on = ui.get_app_krunner();
        if let Err(e) = AppSettings::update(|s| s.krunner_search = on.then_some(true)) {
            ui.set_app_msg(ss(crate::tr!("Couldn't save the setting: {}", e)));
            // show what's really saved
            ui.set_app_krunner(!on);
        }
        // the tray adds or removes KRunner's plugin description within a few seconds
    });
    on!(on_app_gnome_search_toggled, |c| {
        let ui = c.borrow().ui();
        let on = ui.get_app_gnome_search();
        if let Err(e) = AppSettings::update(|s| s.gnome_search = on.then_some(true)) {
            ui.set_app_msg(ss(crate::tr!("Couldn't save the setting: {}", e)));
            ui.set_app_gnome_search(!on);
        }
    });
    on!(on_app_badges_toggled, |c| {
        let ui = c.borrow().ui();
        let on = ui.get_app_badges();
        if let Err(e) = AppSettings::update(|s| s.show_badges = (!on).then_some(false)) {
            ui.set_app_badges_msg(ss(crate::tr!("Couldn't save the setting: {}", e)));
            return;
        }
        // the tray picks the setting up within a few seconds; the Nemo / Caja extension and the
        // badge pictures come and go with it
        let errors = if on {
            crate::badges::install_user_files();
            Vec::new()
        } else {
            crate::badges::remove_user_files()
        };
        ui.set_app_badges_msg(ss(if errors.is_empty() {
            String::new()
        } else {
            crate::tr!("Couldn't remove {}", errors.join(", "))
        }));
    });
    on!(on_app_dolphin_install, |c| {
        let ui = c.borrow().ui();
        ui.set_app_dolphin_busy(true);
        ui.set_app_badges_msg(ss(crate::tr!("Your computer will ask for your password…")));
        bg(crate::badges::install_dolphin_plugin, |ctx, r| {
            let ui = ctx.borrow().ui();
            ui.set_app_dolphin_busy(false);
            ui.set_app_dolphin_offer(crate::badges::dolphin_offer());
            ui.set_app_badges_msg(ss(match r {
                Ok(()) => crate::tr!(
                    "Added. Close every Dolphin window and open it again to see the badges."
                ),
                Err(e) => e,
            }));
        });
    });
    on!(on_app_check_updates_toggled, |c| {
        let on = c.borrow().ui().get_app_check_updates();
        let check_updates = (!on).then_some(false);
        if !on {
            c.borrow().ui().set_app_update(ss(""));
        }
        if let Err(e) = AppSettings::update(|s| s.check_updates = check_updates) {
            c.borrow()
                .ui()
                .set_app_msg(ss(crate::tr!("Couldn't save the setting: {}", e)));
        }
    });
    on!(on_app_get_update, |_c| crate::update::update_now());
    on!(on_app_update_copy_details, |c| {
        let ui = c.borrow().ui();
        let reason = ui.get_app_update_failure().to_string();
        let details = ui.get_app_update_details().to_string();
        let system = crate::clientinstall::os_release()
            .get("PRETTY_NAME")
            .cloned()
            .unwrap_or_else(|| "unknown".into());
        let report = format!(
            "DriveDeck {}\nSystem: {}\n\n{}\n\n{}",
            env!("CARGO_PKG_VERSION"),
            system,
            reason,
            details
        );
        ui.set_app_update_copy_message(ss(""));
        bg(
            move || crate::share::copy_to_clipboard(&report),
            |ctx, copied| {
                ctx.borrow().ui().set_app_update_copy_message(ss(if copied {
                    crate::tr!("Copied to clipboard.")
                } else {
                    crate::tr!("Couldn't copy details to the clipboard.")
                }));
            },
        );
    });
    on!(on_app_client_choose, |c| choose_client(c));
    on!(on_app_client_auto, |c| auto_client(c));
    on!(on_app_stop_on_quit_toggled, |c| {
        let on = c.borrow().ui().get_app_stop_on_quit();
        if let Err(e) = AppSettings::update(|s| s.stop_sync_on_quit = on) {
            c.borrow()
                .ui()
                .set_app_msg(ss(crate::tr!("Couldn't save the setting: {}", e)));
        }
    });
    on!(on_app_screenshot_toggled, |c| {
        let enabled = c.borrow().ui().get_app_screenshot_enabled();
        set_screenshot_saving(c, enabled);
    });
    on!(on_app_glass_changed, |c| {
        let ui = c.borrow().ui();
        let glass = match ui.get_app_glass() {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        };
        match AppSettings::update(|settings| settings.glass = glass) {
            Ok(settings) => c.borrow_mut().settings = settings,
            Err(e) => ui.set_app_msg(ss(crate::tr!("Couldn't save the setting: {}", e))),
        }
        c.borrow_mut().settings.glass = glass;
        // copied out first: apply_look locks LOOK itself, and a guard in the call would still hold it
        let look = *LOOK.lock().unwrap();
        apply_look(&ui, glass, look);
    });
    on!(on_app_icon_colour_changed, |c, i: i32| {
        let ui = c.borrow().ui();
        if ui.get_app_icon_colour() == i {
            return;
        }
        let colour = i as usize;
        let name = crate::share::MENU_COLOURS[colour].0.to_string();
        let chosen = (colour > 0).then_some(name);
        // (the icon first: a colour that couldn't be written isn't remembered as chosen)
        let done = crate::share::set_menu_colour(colour)
            .and_then(|()| AppSettings::update(|s| s.menu_colour = chosen));
        match done {
            Ok(settings) => {
                c.borrow_mut().settings = settings;
                ui.set_app_icon_colour(i);
            }
            Err(e) => ui.set_app_msg(ss(crate::tr!("Couldn't save the setting: {}", e))),
        }
    });
    on!(on_app_size_changed, |c, i: i32| {
        let ui = c.borrow().ui();
        // (the list as it is now: the first is the desktop's)
        let sizes = crate::scale::offered(ui.window(), c.borrow().settings.interface_size);
        let size = (i as usize)
            .checked_sub(1)
            .and_then(|i| sizes.get(i).copied());
        if let Err(e) = AppSettings::update(|s| s.interface_size = size) {
            ui.set_app_msg(ss(crate::tr!("Couldn't save the setting: {}", e)));
        }
        c.borrow_mut().settings.interface_size = size;
        // once the list that was clicked is gone
        slint::Timer::single_shot(Duration::from_millis(60), move || {
            crate::scale::set(ui.window(), size);
            show_sizes(&ui, size);
        });
    });
    on!(on_client_recheck, |_c| check_client());
    on!(on_client_install, |c| install_client(c));
    on!(on_ci_confirm, |c| {
        if let Some(plan) = clientinstall::plan() {
            run_client_install(c, plan);
        }
    });
    on!(on_ci_cancel, |c| c.borrow().ui().set_ci_visible(false));
    // the banner notices the client by itself once it's installed (see the timer below)
    on!(on_ci_myself, |c| {
        let ui = c.borrow().ui();
        ui.set_ci_visible(false);
        ui.set_client_install_msg(ss(crate::tr!(
            "Once it's installed, this note goes away by itself."
        )));
        core::run_detached("xdg-open", &[clientinstall::instructions_url()]);
    });
    on!(on_client_done_ok, |c| c
        .borrow()
        .ui()
        .set_client_done(ss("")));
    on!(on_client_not_now, |c| {
        c.borrow_mut().update_dismissed = true;
        let ui = c.borrow().ui();
        ui.set_client_update(false);
        ui.set_client_problem(ss(""));
        ui.set_client_install_msg(ss(""));
    });
    on!(on_outside_start_off, |c| turn_off_outside_starts(c));
    on!(on_watch_limit_raise, |c| raise_watch_limit(c));
    on!(on_outside_start_keep, |c| {
        let ui = c.borrow().ui();
        let starts = core::outside_starts();
        match AppSettings::update(|s| {
            for o in starts {
                if !s.outside_start_kept.contains(&o.unit) {
                    s.outside_start_kept.push(o.unit);
                }
            }
        }) {
            Ok(_) => ui.set_outside_start(ss("")),
            Err(e) => ui.set_outside_start_hint(ss(crate::tr!("Couldn't save that: {}", e))),
        }
    });
    on!(on_client_instructions, |_c| core::run_detached(
        "xdg-open",
        &[clientinstall::instructions_url()]
    ));
    on!(on_app_uninstall, |c| {
        let ui = c.borrow().ui();
        ui.set_u_remove_app_label(ss(crate::uninstall::removal_summary(
            &crate::uninstall::installed(),
        )));
        let cloud = |on: bool| c.borrow().accounts.iter().any(|a| a.is_nextcloud() == on);
        ui.set_u_services(match (cloud(false), cloud(true)) {
            (_, false) => 0,
            (true, true) => 1,
            (false, true) => 2,
        });
        ui.set_u_keep_setup(true);
        ui.set_u_result(ss(""));
        ui.set_u_visible(true);
    });
    on!(on_u_confirm, |c| uninstall(c));
    on!(on_u_cancel, |c| {
        let ui = c.borrow().ui();
        if ui.get_u_result().is_empty() {
            ui.set_u_visible(false);
        } else {
            // everything is gone; nothing left for this window to show
            let _ = slint::quit_event_loop();
        }
    });
    on!(on_open_url, |_c, u: SharedString| core::run_detached(
        "xdg-open",
        &[u.as_str()]
    ));
    on!(on_open_online_page, |c, page: i32| {
        let Some(acc) = current(c) else { return };
        if page == 3 {
            if let Err(e) = crate::backwin::open(&acc.confdir) {
                let words = crate::tr!("Couldn't open the window: {}", e);
                c.borrow().ui().set_s_msg(ss(words));
            }
            return;
        }
        let cached = c.borrow().token(&acc.key());
        let page = match page {
            1 => graph::WebPage::RecycleBin,
            2 => graph::WebPage::Restore,
            _ => graph::WebPage::Home,
        };
        bg(
            move || online(&acc, cached)?.page(page),
            |c, r| match r {
                Ok(u) => crate::webwindow::open(&u),
                Err(e) => c.borrow().ui().set_s_msg(ss(e)),
            },
        );
    });

    // closing the window mid-preview puts everything back as it was
    {
        let w = ctx.clone();
        ui.window().on_close_requested(move || {
            if let Some(cancelled) = w.borrow_mut().preview_starting.take() {
                cancelled.store(true, Ordering::Release);
            }
            if w.borrow().preview_finishing {
                w.borrow_mut().close_when_idle = true;
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            if w.borrow().preview.is_some() {
                preview_cancel(&w);
                let still = w.borrow().preview.is_some() || w.borrow().preview_finishing;
                if still {
                    w.borrow_mut().close_when_idle = true;
                    return slint::CloseRequestResponse::KeepWindowShown;
                }
            }
            let (cancelled, signin) = {
                let mut c = w.borrow_mut();
                (c.signin_starting.take(), c.signin.take())
            };
            if let Some(cancelled) = cancelled {
                cancelled.store(true, Ordering::Release);
            }
            if let Some(si) = signin {
                close_sign_in(si);
            }
            window_hiding();
            slint::CloseRequestResponse::HideWindow
        });
    }

    // asks the desktop, on every click and key press, for permission to bring the next program
    // the window starts to the front (see core::activate)
    {
        use slint::winit_030::winit::event::{ElementState, WindowEvent};
        use slint::winit_030::winit::platform::startup_notify::WindowExtStartupNotify;
        use slint::winit_030::{EventResult, WinitWindowAccessor};
        let sized = ui.as_weak();
        ui.window().on_winit_window_event(move |w, ev| {
            // the window only exists once the event loop runs, so its blur is asked for here
            if !BLUR_SENT.swap(true, Ordering::Relaxed) {
                w.with_winit_window(|ww| crate::glass::set(ww, GLASS.load(Ordering::Relaxed)));
                // (and only then are the screens known)
                let sized = sized.clone();
                slint::Timer::single_shot(Duration::ZERO, move || {
                    if let Some(ui) = sized.upgrade() {
                        crate::scale::fit(ui.window());
                        show_sizes(&ui, AppSettings::load().interface_size);
                    }
                });
            }
            // notes clicks, so a token can say which click asked (see activation.rs)
            w.with_winit_window(crate::activation::track);
            if let EventResult::PreventDefault = crate::scale::happened(w, ev) {
                return EventResult::PreventDefault;
            }
            match ev {
                WindowEvent::MouseInput {
                    state: ElementState::Pressed,
                    ..
                } => {
                    // with the click's serial where the desktop gives one, else winit's
                    match w
                        .with_winit_window(crate::activation::request_token)
                        .flatten()
                    {
                        Some(token) => core::set_activation_token(token),
                        None => {
                            w.with_winit_window(|ww| ww.request_activation_token());
                        }
                    }
                }
                // (typing: winit's, which doesn't wait for the desktop's answer)
                WindowEvent::KeyboardInput { event, .. } if event.state.is_pressed() => {
                    w.with_winit_window(|ww| ww.request_activation_token());
                }
                WindowEvent::ActivationTokenDone { token, .. } => {
                    core::set_activation_token(token.clone().into_raw());
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }

    let timer = slint::Timer::default();
    {
        let w = ctx.clone();
        let mut ticks = 0u32;
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(400),
            move || {
                poll_signin(&w);
                update_preview_live(&w);
                update_install_live(&w);
                ticks += 1;
                if ticks.is_multiple_of(8) {
                    refresh_tick(&w);
                    // installed some other way while the window is open
                    let ui = w.borrow().ui();
                    if !ui.get_client_problem().is_empty()
                        && !ui.get_client_update()
                        && !ui.get_client_installing()
                    {
                        check_client();
                    }
                }
                // a cancelled preview whose dry run has now stopped can close the window
                if w.borrow()
                    .preview
                    .as_ref()
                    .is_some_and(|p| p.cancelled.load(Ordering::SeqCst) && !p.running)
                {
                    finish_cancel(&w);
                }
            },
        );
    }
    // the client's version (which options it knows), asked off this thread; options already showing are
    // listed again if that changes what they offer
    bg(core::client_numbers, |ctx, _| {
        if let Some(acc) = current(ctx) {
            let shown = adv_specs(&acc).len();
            let now = advanced::SPECS
                .iter()
                .filter(|s| {
                    advanced::applies(s, &acc.kind)
                        && core::client_knows(s.key, core::client_numbers_cached())
                })
                .count();
            if shown != now {
                load_options(ctx, &acc);
            }
        }
    });
    #[cfg(feature = "test-driver")]
    let _driver = crate::testdrive::start(&ui);
    ui.run().expect("event loop failed");
    let _ = fs::remove_file(instance_socket());
    CTX.with(|c| *c.borrow_mut() = None);
    // a sync started, stopped or restarted just before the window closed still happens
    core::wait_for_unit_actions(std::time::Duration::from_secs(30));
    // and so does an update or an install that was going on; a new window can open meanwhile
    *WINDOW_LOCK.lock().unwrap_or_else(|e| e.into_inner()) = None;
    crate::update::wait_until_installed();
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_preview_holds_back_its_own_account_only() {
        let of = |confdir: Option<&str>, unit: Option<&str>| PendingOf {
            confdir: confdir.map(PathBuf::from),
            unit: unit.map(String::from),
        };
        let (a, b) = (Path::new("/c/onedrive-a"), Path::new("/c/onedrive-b"));
        let p = of(Some("/c/onedrive-a"), Some("a.service"));
        assert!(p.is_about(a, Some("a.service")) && p.is_about(a, None));
        assert!(!p.is_about(b, Some("b.service")) && !p.is_about(b, None));
        assert!(!of(Some("/c/onedrive-a"), None).is_about(b, None));
        assert!(
            of(None, None).is_about(b, Some("b.service")),
            "can't be read"
        );
    }
    #[test]
    fn homebrew_sync_service_is_reported_without_a_password() {
        use crate::core::{OutsideKind, OutsideStart};
        let o = |unit: &str, kind| OutsideStart {
            unit: unit.into(),
            kind,
        };
        let brew = vec![o("homebrew.onedrive-cli.service", OutsideKind::Homebrew)];
        let text = super::outside_start_text(&brew, &[]);
        assert!(text.contains("homebrew.onedrive-cli.service") && text.contains("twice"));
        // nothing about an administrator or an old package: it's the user's own Homebrew service
        assert!(!text.contains("older onedrive package"), "{text}");
        let hint = super::outside_start_hint(&brew);
        assert!(!hint.contains("password") && hint.contains("brew services start"));
        // chosen to be left alone: the banner stays away
        assert_eq!(
            super::outside_start_text(&brew, &["homebrew.onedrive-cli.service".into()]),
            ""
        );
        // a system one left alone earlier isn't brought up again when Homebrew's appears
        let mixed = vec![
            o("onedrive@ann.service", OutsideKind::Boot),
            brew[0].clone(),
        ];
        let text = super::outside_start_text(&mixed, &["onedrive@ann.service".into()]);
        assert!(
            text.contains("homebrew.") && !text.contains("onedrive@ann"),
            "{text}"
        );
        // mixed with a system one: the password is mentioned, and both are named
        let both = vec![
            o("onedrive@ann.service", OutsideKind::Boot),
            brew[0].clone(),
        ];
        let text = super::outside_start_text(&both, &[]);
        assert!(text.contains("onedrive@ann.service") && text.contains("homebrew."));
        let hint = super::outside_start_hint(&both);
        assert!(hint.contains("password") && hint.contains("brew services start"));
        assert!(super::outside_start_hint(&both[..1]).contains("password"));
        assert!(!super::outside_start_hint(&both[..1]).contains("brew"));
    }

    #[test]
    fn one_folder_more_is_only_ever_an_addition() {
        let rules = |r: &[&str]| r.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        let lines =
            |r: &[&str], p: &str| with_folder(rules(r), p).map(|t| t.map(|t| t.rule_lines()));
        // syncs already: everything does, or a folder above it
        assert_eq!(lines(&[], "/A/B"), Ok(None));
        assert_eq!(lines(&["/A"], "/A/B"), Ok(None));
        assert_eq!(
            lines(&["!*.tmp", "/A"], "/P/New"),
            Ok(Some(rules(&["!*.tmp", "/A", "/P/New"])))
        );
        // (folders in it that synced come with it)
        assert_eq!(lines(&["/A", "/P/X"], "/P"), Ok(Some(rules(&["/A", "/P"]))));
        // (all there is, but what's left out)
        assert_eq!(lines(&["!/Junk/*", "/*"], "/P/New"), Ok(None));
        assert_eq!(lines(&["/*", "/A"], "/P/New"), Ok(None));
        assert_eq!(
            lines(&["!/Junk/*", "/*"], "/Junk/Old"),
            Err(NotAdded::ByHand)
        );
        // left out by name: ticked again
        assert_eq!(lines(&["!/A/B/*", "/A"], "/A/B"), Ok(Some(rules(&["/A"]))));
        // inside one that's left out, or a rule that might be about it: not by itself
        for r in [
            &["!/A/B/*", "/A"][..],
            &["!Junk", "/X"],
            &["/A/*/C", "/X"],
            &["!/A/B/*"],
            &["!/Junk/*"],
            &["!*.tmp"],
        ] {
            assert_eq!(lines(r, "/A/B/C"), Err(NotAdded::ByHand), "{r:?}");
        }
        // (a name that counts anywhere stays one)
        assert_eq!(
            lines(&["Photos", "/A"], "/P"),
            Ok(Some(rules(&["/A", "/P", "Photos"])))
        );
    }

    #[test]
    fn a_folder_is_added_as_onedrive_writes_it() {
        let is = |path: &str, up: &str, name: &str| {
            let v = serde_json::json!({"name": name, "parentReference": {"path": up}});
            as_written(path, &v)
        };
        let up = "/drive/root:/My%20Pictures";
        assert_eq!(
            is("/my pictures/new", up, "New").as_deref(),
            Some("/My Pictures/New")
        );
        assert_eq!(
            is("/pictures", "/drives/x/root:", "Pictures").as_deref(),
            Some("/Pictures")
        );
        assert_eq!(is("/other/new", up, "New"), None);
        assert_eq!(as_written("/x", &serde_json::json!({"size": 1})), None);
    }

    #[test]
    fn a_folder_inside_a_shared_one_counts_as_shared() {
        // as Microsoft answers: the shortcut has a remoteItem, what's inside it isn't found by its path
        let look = |p: &str| match p {
            "Docs" | "Docs/Work" => Ok(serde_json::json!({"id": "1"})),
            "Team%20A" => Ok(serde_json::json!({"id": "2", "remoteItem": {"id": "9"}})),
            "Down" => Err((503, "busy".to_string())),
            _ => Err((404, "not found".to_string())),
        };
        assert_eq!(in_share("/Team A", look), Ok(true));
        assert_eq!(in_share("/Team A/Plans/2027", look), Ok(true));
        assert_eq!(in_share("/Docs/Work", look), Ok(false));
        assert_eq!(in_share("/Docs/New/Newer", look), Ok(false));
        assert_eq!(in_share("/Down/x", look), Err("busy".to_string()));
    }

    #[test]
    fn what_is_inside_a_left_out_share_is_left_out() {
        let mut t = Tree::default();
        let off = Some(localfolders::Blocked::SharedOff);
        t.rows.push(local_node("/Team", off));
        t.rows.push(local_node("/Docs", None));
        assert!(t.in_left_out_share("/Team"));
        assert!(!t.in_left_out_share("/Docs") && !t.in_left_out_share("/"));
    }

    #[test]
    fn whats_here_already_is_counted_once() {
        let all = ["/P/A", "/P/A/B", "/P/AB", "/Q", "/P"].map(String::from);
        let all = std::collections::BTreeSet::from(all);
        assert_eq!(inside(&all, "/P").collect::<Vec<_>>(), ["/P/A", "/P/AB"]);
        assert_eq!(inside(&all, "/Q").count(), 0);
    }

    #[test]
    fn a_list_that_only_leaves_things_out_syncs_nothing() {
        let all = |r: &[&str]| {
            Tree::from_rules(r.iter().map(|r| r.to_string()).collect()).sync_all_original
        };
        assert!(all(&[]) && all(&["/*"]) && all(&["!/Junk/*", "/*"]));
        assert!(!all(&["!/Junk/*"]) && !all(&["!*.tmp"]) && !all(&["/A"]) && !all(&["/A/*/C"]));
    }

    #[test]
    fn a_pinned_account_is_freed_once_recovery_succeeds() {
        let confdir = std::env::temp_dir().join(format!("drivedeck-pin-{}", std::process::id()));
        let p = PendingPreview {
            window_pid: 1,
            window_start_time: 0,
            files: vec![(confdir.join("config"), None)],
            unit: None,
            was_active: false,
            committed: false,
        };
        pin_recovery_busy(&p);
        assert!(core::account_busy(&confdir), "held while recovery fails");
        release_recovery_pins();
        assert!(
            !core::account_busy(&confdir),
            "free again after a recovery succeeds"
        );
    }

    #[test]
    fn apply_button_does_something_whenever_a_resync_is_asked_for() {
        use super::{ApplyAction::*, apply_action};
        // edits always win: they are written (and previewed) as before
        assert_eq!(apply_action(true, false), Folders);
        assert_eq!(apply_action(true, true), Folders);
        // the bug: a resync asked for with no folder edit left the button grey while the message said to press it
        assert_eq!(apply_action(false, true), ResyncOnly);
        // nothing to do: nothing happens
        assert_eq!(apply_action(false, false), Nothing);
    }

    #[test]
    fn space_note_counts_only_new_top_choices() {
        let node = |path: &str, size: Option<u64>| Node {
            path: path.into(),
            name: path.rsplit('/').next().unwrap_or_default().into(),
            depth: path.matches('/').count() - 1,
            expanded: false,
            has_children: true,
            loading: false,
            size,
            local_only: false,
            shared: false,
            blocked: None,
        };
        let gb = 1 << 30;
        let mut t = Tree {
            rows: vec![
                node("/Documents", Some(2 * gb)),
                node("/Documents/Old", Some(gb)),
                node("/Pictures", Some(5 * gb)),
                node("/Music", None),
            ],
            ..Default::default()
        };
        t.original.insert("/Pictures".into());
        let dir = std::env::temp_dir();
        // nothing new
        assert_eq!(space_note(&t, false, None, &dir).0, "");
        // a new folder; one inside it adds nothing more
        t.selected = ["/Pictures", "/Documents", "/Documents/Old"]
            .map(String::from)
            .into();
        let (text, _) = space_note(&t, false, None, &dir);
        assert!(text.starts_with("Newly ticked folders: 2.0 GB"), "{text}");
        // a size not known yet
        t.selected.insert("/Music".into());
        assert!(
            space_note(&t, false, None, &dir)
                .0
                .contains("at least 2.0 GB")
        );
        // everything, newly: the whole account; more than any drive has
        let (text, warn) = space_note(&t, true, Some(u64::MAX / 2), &dir);
        assert!(
            warn && text.starts_with("Everything in this account comes to"),
            "{text}"
        );
    }

    use super::*;

    #[test]
    fn folder_selection_uses_path_boundaries() {
        let tree = Tree {
            selected: ["/A/B".into(), "/AB/C".into()].into(),
            ..Default::default()
        };
        assert!(tree.covered("/A/B/C"));
        assert!(!tree.covered("/A/BC"));
        assert!(!tree.covered("/AB"));
        assert!(tree.partial("/A"));
        assert!(!tree.partial("/A/B"));
        assert!(tree.partial("/AB"));
    }

    /// A tree with some folders listed the way the Folders tab has them after the user opened them.
    fn tree_with(selected: &[&str], excluded: &[&str]) -> Tree {
        let kids = |names: &[&str]| -> Vec<localfolders::Entry> {
            names
                .iter()
                .map(|n| localfolders::Entry {
                    name: (*n).into(),
                    has_children: true,
                    size: None,
                    local_only: false,
                    shared: false,
                    blocked: None,
                })
                .collect()
        };
        let mut t = Tree {
            selected: selected.iter().map(|s| s.to_string()).collect(),
            excluded: excluded
                .iter()
                .map(|e| (e.to_string(), format!("!{e}/*")))
                .collect(),
            ..Default::default()
        };
        t.cache.insert("/".into(), kids(&["Docs", "Pics", "Music"]));
        t.cache
            .insert("/Docs".into(), kids(&["Work", "Home", "Old"]));
        t.cache.insert("/Docs/Work".into(), kids(&["A", "B"]));
        t
    }

    fn local_entry(name: &str, blocked: Option<localfolders::Blocked>) -> localfolders::Entry {
        localfolders::Entry {
            name: name.into(),
            has_children: false,
            size: None,
            local_only: true,
            shared: false,
            blocked,
        }
    }

    fn local_node(path: &str, blocked: Option<localfolders::Blocked>) -> Node {
        let name = path.rsplit('/').next().unwrap_or_default();
        Node::from_entry(
            &local_entry(name, blocked),
            path.into(),
            path.matches('/').count() - 1,
        )
    }

    #[test]
    fn a_folder_only_on_this_computer_ticks_into_the_rules() {
        let mut t = tree_with(&["/Docs"], &[]);
        t.rows.push(local_node("/New", None));
        t.click_row("/New", false);
        assert!(t.covered("/New"));
        assert!(
            t.rule_lines().iter().any(|l| l == "/New"),
            "{:?}",
            t.rule_lines()
        );
    }

    #[test]
    fn a_folder_the_client_would_skip_cant_be_ticked_but_can_be_unticked() {
        let mut t = tree_with(&["/Docs"], &[]);
        t.click_row("/Skipped", true);
        assert!(!t.covered("/Skipped") && !t.selected.contains("/Skipped"));
        // already in the rules (written by hand, or ticked before it was skipped): it can still be taken out
        t.selected.insert("/Skipped".into());
        t.click_row("/Skipped", true);
        assert!(!t.covered("/Skipped"));
        // inside a ticked folder: unticking leaves it out
        t.click_row("/Docs/Hidden", true);
        assert!(!t.covered("/Docs/Hidden"));
    }

    #[test]
    fn opening_a_left_out_folder_leaves_out_its_local_only_folders_too() {
        // /Docs ticked, /Docs/Work left out; Work also has a folder only on this computer. Ticking Work/A must keep that
        // one out too, or it would upload without being asked for.
        let mut t = tree_with(&["/Docs"], &["/Docs/Work"]);
        t.cache
            .get_mut("/Docs/Work")
            .unwrap()
            .push(local_entry("LocalOnly", None));
        t.click_row("/Docs/Work/A", false);
        assert!(t.covered("/Docs/Work/A"));
        assert!(!t.covered("/Docs/Work/LocalOnly"));
        assert!(!t.covered("/Docs/Work/B"));
    }

    #[test]
    fn the_line_about_local_folders() {
        let mut t = tree_with(&[], &[]);
        assert_eq!(local_note(&t, false), "");
        t.rows.push(local_node("/New", None));
        t.rows.push(local_node("/Other", None));
        t.rows
            .push(local_node("/.hidden", Some(localfolders::Blocked::Hidden)));
        let text = local_note(&t, false);
        assert!(
            text.starts_with("2 folders on this computer aren't in OneDrive yet"),
            "{text}"
        );
        t.click_row("/New", false);
        assert!(local_note(&t, false).starts_with("1 folder on this computer isn't"));
        t.click_row("/Other", false);
        assert_eq!(local_note(&t, false), "", "all ticked");
        assert!(local_note(&t, true).contains("upload at the next sync"));
        // only blocked ones: nothing to say
        let mut t = tree_with(&[], &[]);
        t.rows
            .push(local_node("/.hidden", Some(localfolders::Blocked::Hidden)));
        assert_eq!(local_note(&t, false), "");
    }

    #[test]
    fn local_folders_add_nothing_to_the_download_size() {
        let gb = 1u64 << 30;
        let mut t = tree_with(&[], &[]);
        let mut docs = local_node("/Docs", None);
        docs.local_only = false;
        docs.size = Some(2 * gb);
        t.rows.push(docs);
        t.rows.push(local_node("/New", None));
        let dir = std::env::temp_dir();
        t.selected.insert("/New".into());
        assert_eq!(space_note(&t, false, None, &dir).0, "", "uploading only");
        // also when its row is folded away: the folder lists remember it
        t.cache
            .get_mut("/Docs")
            .unwrap()
            .push(local_entry("Letters", None));
        t.selected.insert("/Docs/Letters".into());
        assert_eq!(space_note(&t, false, None, &dir).0, "");
        t.selected.insert("/Docs".into());
        let (text, _) = space_note(&t, false, None, &dir);
        assert!(text.starts_with("Newly ticked folders: 2.0 GB"), "{text}");
    }

    /// As tree_with, the choices also being what was loaded (before any click).
    fn loaded(selected: &[&str], excluded: &[&str]) -> Tree {
        let mut t = tree_with(selected, excluded);
        t.original = t.selected.clone();
        t.excluded_original = t.excluded.keys().cloned().collect();
        t
    }

    #[test]
    fn adding_folders_is_told_apart_from_other_changes() {
        // nothing clicked
        assert!(loaded(&["/Docs"], &[]).only_adds());
        // a new folder ticked
        let mut t = loaded(&["/Docs"], &[]);
        t.click("/Pics");
        assert!(t.only_adds());
        // the folder above a ticked one: the rule moves up, everything that synced still does
        let mut t = loaded(&["/Docs/Work"], &[]);
        t.click("/Docs");
        assert!(!t.selected.contains("/Docs/Work") && t.only_adds());
        // a left-out folder ticked again
        let mut t = loaded(&["/Docs"], &["/Docs/Old"]);
        t.click("/Docs/Old");
        assert!(t.only_adds());
        // ticked inside a left-out folder: its neighbours are left out now, but they were out already
        let mut t = loaded(&["/Docs"], &["/Docs/Work"]);
        t.click("/Docs/Work/A");
        assert!(t.excluded.contains_key("/Docs/Work/B"), "{:?}", t.excluded);
        assert!(t.covered("/Docs/Work/A") && t.only_adds());

        // a folder unticked
        let mut t = loaded(&["/Docs", "/Pics"], &[]);
        t.click("/Pics");
        assert!(!t.only_adds());
        // a folder inside a ticked one unticked
        let mut t = loaded(&["/Docs"], &[]);
        t.click("/Docs/Old");
        assert!(!t.only_adds());
        // one added and one taken away
        let mut t = loaded(&["/Docs"], &[]);
        t.click("/Pics");
        t.click("/Docs/Work/B");
        assert!(!t.only_adds());
        // a folder inside a ticked one unticked, then the one above it unticked as well
        let mut t = loaded(&["/Docs/Work"], &[]);
        t.click("/Docs/Work");
        assert!(!t.only_adds());
    }

    #[test]
    fn only_folder_additions_skip_the_dry_run() {
        let mut t = loaded(&["/Docs"], &[]);
        t.click("/Pics");
        assert!(adds_only(&t, false, None, false));
        // the top files switched on or off as well: shown first
        assert!(!adds_only(&t, false, Some(true), false));
        assert!(!adds_only(&t, false, Some(false), false));
        // "Sync everything" switched on (the whole account comes down) or off: shown first
        assert!(!adds_only(&t, true, None, false));
        let mut was_all = loaded(&["/Docs"], &[]);
        was_all.sync_all_original = true;
        assert!(!adds_only(&was_all, false, None, false));
        // the sync engine wants a resync of its own, or the new folders may not fit: shown first
        assert!(!adds_only(&t, false, None, true));
        // something unticked: shown first
        t.click("/Docs");
        assert!(!adds_only(&t, false, None, false));
    }

    #[test]
    fn new_folders_must_be_known_to_fit() {
        let gb = 1u64 << 30;
        let mut t = loaded(&["/Docs"], &["/Docs/Old"]);
        let set = |t: &mut Tree, path: &str, size: Option<u64>| {
            let (parent, name) = path.rsplit_once('/').unwrap();
            let parent = if parent.is_empty() { "/" } else { parent };
            let e = t
                .cache
                .get_mut(parent)
                .unwrap()
                .iter_mut()
                .find(|e| e.name == name)
                .unwrap();
            e.size = size;
        };
        // a left-out folder ticked again counts too (it isn't a new choice of its own)
        t.click("/Docs/Old");
        set(&mut t, "/Docs/Old", Some(50 * gb));
        assert!(!new_folders_fit(&t, Some(10 * gb)));
        assert!(new_folders_fit(&t, Some(60 * gb)));
        // not without room to spare
        assert!(!new_folders_fit(&t, Some(50 * gb)));
        // free space unknown, or a size not known yet: not known to fit
        assert!(!new_folders_fit(&t, None));
        set(&mut t, "/Docs/Old", None);
        assert!(!new_folders_fit(&t, Some(60 * gb)));
        // two new folders: together
        let mut t = loaded(&["/Docs"], &[]);
        t.click("/Pics");
        t.click("/Music");
        set(&mut t, "/Pics", Some(6 * gb));
        set(&mut t, "/Music", Some(6 * gb));
        assert!(!new_folders_fit(&t, Some(10 * gb)));
        assert!(new_folders_fit(&t, Some(14 * gb)));
    }

    #[test]
    fn a_left_out_folder_inside_a_newly_ticked_one_is_checked_too() {
        // /Docs/Work synced with /Docs/Work/Tmp left out; ticking /Docs takes the left-out rule away
        let mut t = loaded(&["/Docs/Work"], &["/Docs/Work/Tmp"]);
        t.click("/Docs");
        let added = t.newly_added();
        if t.covered("/Docs/Work/Tmp") {
            // syncs now: it is checked on its own (its files are new to the sync engine)
            assert!(added.contains(&"/Docs/Work/Tmp"), "{added:?}");
        }
        assert!(added.contains(&"/Docs"), "{added:?}");
        // and its local files are found
        let dir = std::env::temp_dir().join(format!("dd-tmp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Docs/Work/Tmp")).unwrap();
        fs::write(dir.join("Docs/Work/Tmp/old.txt"), "x").unwrap();
        let found = added
            .iter()
            .any(|p| local_items_in(&dir, p, &|q| t.covered_before(q)));
        assert_eq!(found, t.covered("/Docs/Work/Tmp"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_skip_checks_pass_fail_and_give_way_to_cancel() {
        let dir = std::env::temp_dir().join(format!("dd-skip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let checks = |added: &[&str]| SkipChecks {
            size: 1 << 20,
            added: added.iter().map(|s| s.to_string()).collect(),
            selected: ["/Docs".to_string()].into(),
            excluded: BTreeSet::new(),
            apart: BTreeSet::new(),
            account: AccountInfo {
                name: "t".into(),
                confdir: dir.join("conf"),
                unit: None,
                managed: true,
                sync_dir: dir.clone(),
                drive_id: None,
                kind: "personal".into(),
                signed_in: true,
            },
        };
        let go = AtomicBool::new(false);
        let long = Duration::from_secs(30);
        let never = Duration::from_secs(3600);
        // a small new folder not on this computer: no dry run
        assert_eq!(
            checks(&["/Pics"]).pass_unless(&go, never, long, || {}),
            SkipOutcome::Pass
        );
        // already there with things in it: the dry run
        fs::create_dir_all(dir.join("Pics")).unwrap();
        fs::write(dir.join("Pics/a.jpg"), "x").unwrap();
        assert_eq!(
            checks(&["/Pics"]).pass_unless(&go, never, long, || {}),
            SkipOutcome::Show
        );
        // Cancel wins
        let stop = AtomicBool::new(true);
        assert_eq!(
            checks(&["/Music"]).pass_unless(&stop, never, long, || {}),
            SkipOutcome::Cancelled
        );
        fs::remove_dir_all(&dir).unwrap();
        // a drive that doesn't answer: said, not a dry run that would hang on it too (and not waited for past the limit)
        let t0 = Instant::now();
        let stuck = skip_check_wait(
            || {
                std::thread::sleep(Duration::from_secs(5));
                true
            },
            &go,
            Duration::from_millis(100),
            Duration::from_millis(500),
            || {},
        );
        assert_eq!(stuck, SkipOutcome::NotResponding);
        assert!(t0.elapsed() < Duration::from_secs(2), "{:?}", t0.elapsed());
        // ...but Cancel still wins while it waits
        let t0 = Instant::now();
        let stop = AtomicBool::new(true);
        let stuck = skip_check_wait(
            || {
                std::thread::sleep(Duration::from_secs(5));
                true
            },
            &stop,
            Duration::from_secs(10),
            Duration::from_secs(30),
            || {},
        );
        assert_eq!(stuck, SkipOutcome::Cancelled);
        assert!(t0.elapsed() < Duration::from_secs(1));
        // a slow drive that does answer (a network drive reconnecting): said once that it's slow, then its answer counts
        let told = std::cell::Cell::new(0);
        let slow = skip_check_wait(
            || {
                std::thread::sleep(Duration::from_millis(900));
                true
            },
            &go,
            Duration::from_millis(300),
            Duration::from_secs(30),
            || told.set(told.get() + 1),
        );
        assert_eq!(slow, SkipOutcome::Pass);
        assert_eq!(told.get(), 1);
    }

    #[test]
    fn the_newly_added_folders_are_found() {
        let mut t = loaded(&["/Docs"], &["/Docs/Old"]);
        t.click("/Pics");
        t.click("/Docs/Old");
        let mut added = t.newly_added();
        added.sort();
        assert_eq!(added, ["/Docs/Old", "/Pics"]);
        // the rule moving up to the parent: the parent is new, the child synced already
        let mut t = loaded(&["/Docs/Work"], &[]);
        t.click("/Docs");
        assert_eq!(t.newly_added(), ["/Docs"]);
    }

    #[test]
    fn local_items_in_a_newly_added_folder_are_found() {
        let dir = std::env::temp_dir().join(format!("dd-local-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("Docs/Work")).unwrap();
        fs::create_dir_all(dir.join("Empty")).unwrap();
        let mut t = loaded(&["/Docs/Work"], &[]);
        t.click("/Docs");
        // only the folder that synced already: nothing new
        assert!(!has_unsynced_local_items(&t, &dir, "/Docs"));
        // not on this computer, or empty: nothing
        assert!(!has_unsynced_local_items(&t, &dir, "/Missing"));
        assert!(!has_unsynced_local_items(&t, &dir, "/Empty"));
        // the same name in other letter case (OneDrive ignores case): counts as already there
        fs::create_dir_all(dir.join("photos")).unwrap();
        assert!(has_unsynced_local_items(&t, &dir, "/Photos"));
        assert!(!has_unsynced_local_items(&t, &dir, "/Music"));
        // ... further down: "photos/Trip" for the online "Photos/Trip"
        fs::create_dir_all(dir.join("photos/Trip")).unwrap();
        assert!(has_unsynced_local_items(&t, &dir, "/Photos/Trip"));
        // ... and next to the exact name, even when that one is empty
        fs::create_dir_all(dir.join("Photos")).unwrap();
        assert!(has_unsynced_local_items(&t, &dir, "/Photos"));
        // a file or another folder next to it: something
        fs::write(dir.join("Docs/notes.txt"), "x").unwrap();
        assert!(has_unsynced_local_items(&t, &dir, "/Docs"));
        fs::remove_file(dir.join("Docs/notes.txt")).unwrap();
        fs::create_dir_all(dir.join("Docs/Old")).unwrap();
        assert!(has_unsynced_local_items(&t, &dir, "/Docs"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unticking_a_folder_inside_a_ticked_one_unticks_it() {
        // this was the bug: the box flipped back on (it was only ever added to the choices)
        let mut t = tree_with(&["/Docs"], &[]);
        assert!(t.covered("/Docs/Old"));
        t.click("/Docs/Old");
        assert!(!t.covered("/Docs/Old"), "unticked");
        assert!(t.covered("/Docs/Work") && t.covered("/Docs/Home") && t.covered("/Docs"));
        // the folder above is now part-ticked, and the rest of it (new folders too) still comes
        assert!(t.partial("/Docs"));
        assert_eq!(t.excluded.keys().collect::<Vec<_>>(), ["/Docs/Old"]);
        assert!(t.covered("/Docs/Future"));
    }

    #[test]
    fn ticking_it_again_brings_it_back() {
        let mut t = tree_with(&["/Docs"], &[]);
        t.click("/Docs/Old");
        t.click("/Docs/Old");
        assert!(t.covered("/Docs/Old"));
        assert!(t.excluded.is_empty());
        assert_eq!(t.selected.iter().collect::<Vec<_>>(), ["/Docs"]);
    }

    #[test]
    fn unticking_deeper_inside_a_ticked_folder() {
        let mut t = tree_with(&["/Docs"], &[]);
        t.click("/Docs/Work/B");
        assert!(!t.covered("/Docs/Work/B") && t.covered("/Docs/Work/A") && t.covered("/Docs/Work"));
        assert!(t.partial("/Docs") && t.partial("/Docs/Work"));
    }

    #[test]
    fn unticking_the_folder_you_ticked_unticks_everything_in_it() {
        // (a rules file can hold a folder and one inside it both)
        let mut t = tree_with(&["/Docs", "/Docs/Work", "/Pics/2020"], &[]);
        t.click("/Docs");
        assert!(!t.covered("/Docs") && !t.covered("/Docs/Work"));
        assert_eq!(t.selected.iter().collect::<Vec<_>>(), ["/Pics/2020"]);
        // ticked with something left out inside still shows ticked, so a click unticks all of it (review: it used to
        // tick all of it, so the box stayed ticked and the left-out folder quietly came back)
        let mut t = tree_with(&["/Docs"], &["/Docs/Old"]);
        t.click("/Docs");
        assert!(!t.covered("/Docs") && !t.covered("/Docs/Old") && !t.covered("/Docs/Work"));
        assert!(t.selected.is_empty() && t.excluded.is_empty());
    }

    #[test]
    fn ticking_a_part_ticked_folder_ticks_all_of_it() {
        // a folder whose sub-folder is ticked: it used to be greyed out and nothing happened
        let mut t = tree_with(&["/Docs/Work"], &[]);
        assert!(t.partial("/Docs") && !t.covered("/Docs"));
        t.click("/Docs");
        assert!(t.covered("/Docs") && t.covered("/Docs/Old") && !t.partial("/Docs"));
        assert_eq!(t.selected.iter().collect::<Vec<_>>(), ["/Docs"]);
    }

    #[test]
    fn ticking_inside_a_left_out_folder_keeps_the_rest_of_it_out() {
        // /Docs ticked, /Docs/Work left out; now tick /Docs/Work/A: only A of Work comes back
        let mut t = tree_with(&["/Docs"], &["/Docs/Work"]);
        assert!(!t.covered("/Docs/Work/A"));
        t.click("/Docs/Work/A");
        assert!(t.covered("/Docs/Work/A"));
        assert!(!t.covered("/Docs/Work/B"), "the others in Work stay out");
        assert!(t.covered("/Docs/Home"));
        assert!(!t.excluded.contains_key("/Docs/Work") && t.excluded.contains_key("/Docs/Work/B"));
    }

    #[test]
    fn opening_up_a_left_out_folder_is_pointed_out() {
        // its own files can't stay out once a folder inside it syncs: the Folders tab says so
        let mut t = tree_with(&["/Docs"], &["/Docs/Work"]);
        t.excluded_original = t.excluded.keys().cloned().collect();
        assert!(t.opened_up().is_empty());
        t.click("/Docs/Work/A");
        assert_eq!(t.opened_up(), ["/Docs/Work"]);
        // ticking the rest of it too needs no note: all of Work syncs, as asked
        t.click("/Docs/Work/B");
        assert!(t.opened_up().is_empty(), "{:?}", t.excluded);
        // nor does unticking Work again: it is left out as before
        let mut t = tree_with(&["/Docs"], &["/Docs/Work"]);
        t.excluded_original = t.excluded.keys().cloned().collect();
        t.click("/Docs/Work/A");
        t.click("/Docs/Work");
        assert!(!t.covered("/Docs/Work") && t.opened_up().is_empty());
    }

    #[test]
    fn a_left_out_folder_from_the_rules_file_shows_unticked() {
        // sync_list: !/Docs/Old/*  then  /Docs  (it used to show ticked, as if it were in)
        let t = tree_with(&["/Docs"], &["/Docs/Old"]);
        assert!(!t.covered("/Docs/Old") && !t.covered("/Docs/Old/Deep"));
        assert!(t.covered("/Docs/Work"));
    }

    #[test]
    fn what_is_written_has_exclusions_first_and_keeps_the_users_own_rules() {
        let mut t = tree_with(&["/Docs", "/Pics"], &[]);
        t.extra_rules = vec!["!*.tmp".into(), "Music/Keep".into()];
        t.click("/Docs/Old");
        assert_eq!(
            t.rule_lines(),
            ["!*.tmp", "!/Docs/Old/*", "/Docs", "/Pics", "Music/Keep"]
        );
        // a left-out folder read from the file is written back as it was
        let mut t = tree_with(&["/Docs"], &[]);
        t.excluded.insert("/Docs/Old".into(), "!/Docs/Old".into());
        assert_eq!(t.rule_lines(), ["!/Docs/Old", "/Docs"]);
    }

    #[test]
    fn exclusions_are_read_from_the_rules() {
        assert_eq!(
            core::sync_list_exclusion("!/Docs/Old/*"),
            Some("/Docs/Old".into())
        );
        assert_eq!(
            core::sync_list_exclusion("!/Docs/Old"),
            Some("/Docs/Old".into())
        );
        assert_eq!(
            core::sync_list_exclusion("-/Docs/Old/"),
            Some("/Docs/Old".into())
        );
        assert_eq!(
            core::sync_list_exclusion("!*.tmp"),
            None,
            "a pattern stays the user's own rule"
        );
        assert_eq!(core::sync_list_exclusion("/Docs"), None);
    }

    #[test]
    fn folder_loading_tracks_parallel_and_stale_requests() {
        let mut tree = Tree::default();
        let generation = tree.invalidate_requests();
        assert_eq!(tree.begin_request(), generation);
        assert_eq!(tree.begin_request(), generation);
        assert_eq!(tree.finish_request(generation), Some(1));
        assert_eq!(tree.finish_request(generation), Some(0));

        let stale = tree.begin_request();
        let current = tree.invalidate_requests();
        assert_ne!(stale, current);
        assert_eq!(tree.finish_request(stale), None);
        assert_eq!(tree.loading_requests, 0);
    }

    #[test]
    fn hidden_settings_do_not_poll_status() {
        assert!(!refresh_due(false, false));
        assert!(!refresh_due(false, true));
        assert!(!refresh_due(true, true));
        assert!(refresh_due(true, false));
    }

    #[test]
    fn sign_in_stops_when_its_settings_folder_is_removed() {
        let confdir = std::env::temp_dir().join(format!("lodg-signin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&confdir);
        fs::create_dir_all(&confdir).unwrap();
        assert!(!sign_in_folder_removed(&confdir));
        fs::remove_dir_all(&confdir).unwrap();
        assert!(sign_in_folder_removed(&confdir));
    }

    #[test]
    fn default_folders() {
        let home = std::env::temp_dir().join(format!("lodg-home-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(&home).unwrap();
        let f = |name, sp| default_folder(&home, name, sp);
        assert_eq!(f("OneDrive", false), home.join("OneDrive"));
        assert_eq!(f("Work", false), home.join("OneDrive"));
        fs::create_dir(home.join("OneDrive")).unwrap();
        assert_eq!(f("OneDrive", false), home.join("OneDrive (2)"));
        assert_eq!(f("Work", false), home.join("OneDrive - Work"));
        fs::create_dir(home.join("OneDrive - Work")).unwrap();
        assert_eq!(f("Work", false), home.join("OneDrive - Work (2)"));
        assert_eq!(f("Team", true), home.join("SharePoint/Team"));
        fs::create_dir_all(home.join("SharePoint/Team")).unwrap();
        assert_eq!(f("Team", true), home.join("SharePoint/Team (2)"));
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn summary_counts() {
        let out = "Number of items to download from Microsoft OneDrive: 3\nNew items to upload to Microsoft OneDrive: 2\nDeleting item from Microsoft OneDrive: ./a/b.txt\nDeleting local file: c.txt ... done\nDeleting the saved application sync status ...\n";
        let s = summarize(out, true, true);
        assert!(s.text.contains("download 3"));
        assert!(s.text.contains("upload 2"));
        assert!(s.text.contains("delete 1 item(s) online"));
        assert!(s.warn.contains("  a/b.txt") && s.warn.contains("  c.txt"));
        assert!(s.text.contains("delete 1 item(s) on this computer"));
        assert!(s.can_apply);
        assert!(!summarize("ERROR: boom", false, false).can_apply);
        assert!(!summarize("", true, false).text.contains("Folders you stop"));
    }

    #[test]
    fn dry_run_capture_keeps_totals_and_a_bounded_tail() {
        let mut log = PreviewLog::default();
        for n in 0..10_000 {
            log.observe(&format!(
                "Deleting item from Microsoft OneDrive: /Team/Folder/file-{n}.txt"
            ));
        }
        assert_eq!(log.online_deletions, 10_000);
        assert_eq!(log.online_samples.len(), 8);
        assert_eq!(log.tail.len(), 6);
        assert!(log.last_line.ends_with("file-9999.txt"));
        let summary = summarize_preview(&log, true, false);
        assert!(summary.text.contains("delete 10000 item(s) online"));
        assert!(summary.warn.contains("…and 9992 more"));
    }

    #[test]
    fn child_output_capture_keeps_a_bounded_start_and_tail() {
        let mut output = String::new();
        append_capture(&mut output, "STEP preparing\n");
        for n in 0..60_000 {
            append_capture(&mut output, &format!("build output line {n}\n"));
        }
        assert!(output.len() < MAX_CAPTURE_BYTES);
        assert!(output.starts_with("STEP preparing\n"));
        assert!(output.contains(CAPTURE_OMITTED));
        assert!(output.ends_with("build output line 59999\n"));
    }

    #[test]
    fn quoting() {
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn window_title_matches_the_ui() {
        // the panel finds the settings window by this title (popup::focus_settings_with_kwin)
        let slint = include_str!("../ui/app.slint");
        assert!(slint.contains("title: @tr(\"DriveDeck for OneDrive\");"));
    }

    #[test]
    fn skip_dirs_are_checked() {
        assert_eq!(clean_skip_dirs(""), Ok(None));
        assert_eq!(clean_skip_dirs("  |  "), Ok(None));
        assert_eq!(
            clean_skip_dirs(" node_modules | Projects/Old "),
            Ok(Some("node_modules|Projects/Old".into()))
        );
        assert!(clean_skip_dirs("a||b").is_err());
        assert!(clean_skip_dirs("a|").is_err());
        assert!(clean_skip_dirs("Temp|.*").is_err());
    }

    #[test]
    fn developer_skip_dirs_append_to_empty_and_existing_values_without_duplicates() {
        let selected = [".git", "node_modules", "target"];
        assert_eq!(
            append_developer_skip_dirs("", &selected),
            ".git|node_modules|target"
        );
        assert_eq!(
            append_developer_skip_dirs("Temp|node_modules", &selected),
            "Temp|node_modules|.git|target"
        );
        assert_eq!(
            append_developer_skip_dirs(".git|.git", &[".git", ".git", "build"]),
            ".git|build"
        );
    }

    #[test]
    fn ini_setting_updates_only_its_value_and_keeps_comments_and_blank_lines() {
        let original = "# keep this comment\n\n[ImageSave]\n; keep this too\nimageSaveLocation=file:///old   # inline comment\n\n[Other]\nkey=value\n";
        assert_eq!(
            ini_value(original, "ImageSave", "imageSaveLocation").as_deref(),
            Some("file:///old")
        );
        assert_eq!(
            set_ini_value(
                original,
                "ImageSave",
                "imageSaveLocation",
                Some("file:///new")
            ),
            "# keep this comment\n\n[ImageSave]\n; keep this too\nimageSaveLocation=file:///new   # inline comment\n\n[Other]\nkey=value\n"
        );
    }

    #[test]
    fn ini_setting_is_inserted_when_key_or_group_is_missing() {
        assert_eq!(
            set_ini_value(
                "[General]\nkeep=yes\n\n[Other]\nx=y\n",
                "General",
                "savePath",
                Some("/shots")
            ),
            "[General]\nkeep=yes\nsavePath=/shots\n\n[Other]\nx=y\n"
        );
        assert_eq!(
            set_ini_value(
                "# keep\n",
                "ImageSave",
                "imageSaveLocation",
                Some("file:///shots")
            ),
            "# keep\n\n[ImageSave]\nimageSaveLocation=file:///shots\n"
        );
    }

    #[test]
    fn ini_setting_can_be_removed_without_changing_other_lines() {
        let original = "[General]\n; keep\nsavePath=/shots\n\n[Other]\nkeep=yes\n";
        assert_eq!(
            set_ini_value(original, "General", "savePath", None),
            "[General]\n; keep\n\n[Other]\nkeep=yes\n"
        );
        assert_eq!(
            set_ini_value("[General]\nkeep=yes\n", "General", "missing", None),
            "[General]\nkeep=yes\n"
        );
    }

    #[test]
    fn ini_setting_round_trips_with_and_without_an_original_value() {
        let original = "[General]\nkeep=yes\nsavePath=/old\n\n[Other]\nx=y\n";
        let applied = set_ini_value(
            original,
            "General",
            "savePath",
            Some("/OneDrive/Pictures/Screenshots"),
        );
        assert_eq!(
            set_ini_value(
                &applied,
                "General",
                "savePath",
                Some(ini_value(original, "General", "savePath").unwrap().as_str())
            ),
            original
        );

        let original = "[ImageSave]\nkeep=yes\n\n[Other]\nx=y\n";
        let applied = set_ini_value(
            original,
            "ImageSave",
            "imageSaveLocation",
            Some("file:///OneDrive/Pictures/Screenshots"),
        );
        assert_eq!(
            set_ini_value(&applied, "ImageSave", "imageSaveLocation", None),
            original
        );
    }

    #[test]
    fn screenshot_restore_leaves_a_value_the_user_changed() {
        let changed = "[General]\nsavePath=/my/new/folder\n";
        assert_eq!(
            restored_ini_value(
                changed,
                "General",
                "savePath",
                "/OneDrive/Pictures/Screenshots",
                Some("/old"),
            ),
            None
        );
    }

    #[test]
    fn screenshot_paths_are_encoded_as_file_urls() {
        assert_eq!(
            file_url(Path::new("/home/test/OneDrive/Pictures/My shots")),
            "file:///home/test/OneDrive/Pictures/My%20shots"
        );
    }

    #[test]
    fn dry_run_counts_what_goes_to_the_trash() {
        // (as 2.5.12 says it: each twice, and a folder without what's in it)
        let out = "Trying to move this local directory to the configured 'Recycle Bin': Old\nMoving this local directory to the configured 'Recycle Bin': Old\nTrying to move this local file to the configured 'Recycle Bin': notes.txt\nMoving this local file to the configured 'Recycle Bin': notes.txt\n";
        let s = summarize(out, true, false);
        assert!(
            s.text.contains("delete 2 item(s) on this computer"),
            "{}",
            s.text
        );
        assert!(s.warn.contains("  notes.txt"), "{}", s.warn);
    }

    #[test]
    fn dry_run_counts_everything_in_a_folder_that_goes_to_the_trash() {
        let d = std::env::temp_dir().join(format!("dd-inside-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("Old/sub")).unwrap();
        fs::create_dir_all(d.join("Kept")).unwrap();
        for f in ["Old/a.txt", "Old/sub/b.txt", "Kept/c.txt", "Kept/d.txt"] {
            fs::write(d.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink(d.join("Kept"), d.join("Old/link")).unwrap();
        let mut cmd = Command::new("printf");
        cmd.arg("Trying to move this local directory to the configured 'Recycle Bin': Old\\nMoving this local directory to the configured 'Recycle Bin': Old\\n");
        let out = Arc::new(Mutex::new(PreviewLog::default()));
        let (mut child, readers) = spawn_preview_capture(cmd, out.clone()).unwrap();
        child.wait().unwrap();
        for r in readers {
            r.join().unwrap();
        }
        count_trashed_folders(&out, &d, &AtomicBool::new(false));
        // the folder, a.txt, sub, sub/b.txt, and the link itself
        assert_eq!(out.lock().unwrap().local_deletions, 5);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn dry_run_counts_download_only_cleanup() {
        let out = "Attempting removal of local file: ./Notes/mine.txt\nAttempting removal of local directory: ./Scratch\nDeleting local file: Old/notes.txt ... done\n";
        let s = summarize(out, true, false);
        assert!(
            s.text.contains("delete 3 item(s) on this computer"),
            "{}",
            s.text
        );
        assert!(s.warn.contains("Notes/mine.txt"));
    }
}

#[cfg(test)]
mod reader6 {
    use super::*;

    /// What's to be deleted is listed by name in the preview: the names have to be the files'.
    #[test]
    fn a_preview_names_the_files_as_they_are_called() {
        let mut log = PreviewLog::default();
        log.observe("Deleting item from Nextcloud: My OneDrive photos.zip");
        let s = summarize_preview(&log, true, false);
        let shown = words_of(s.warn.into(), true);
        println!("{shown}");
        assert!(shown.contains("My OneDrive photos.zip"));
    }

    /// Folders of a Nextcloud can have a "*" in their name.
    #[test]
    fn a_folder_with_a_star_isnt_taken_for_a_rule() {
        let mut t = Tree::from_rules(vec!["/Docs".into()]);
        t.click_row("/* Important?", false);
        assert_eq!(t.rule_lines(), ["/\\* Important\\?", "/Docs"]);
        let again = Tree::from_rules(t.rule_lines());
        assert!(again.covered("/* Important?") && !again.covered("/Very Important!"));
    }
}

#[cfg(test)]
mod reader7 {
    use super::*;

    fn kid(name: &str) -> localfolders::Entry {
        localfolders::Entry {
            name: name.into(),
            has_children: false,
            size: None,
            local_only: false,
            shared: false,
            blocked: None,
        }
    }

    fn engine(name: &str, t: &Tree) -> drivedeck_sync::scope::Scope {
        let dir = std::env::temp_dir().join(format!("reader7-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        core::write_sync_list(&dir, &t.rule_lines()).unwrap();
        println!("{:?}", t.rule_lines());
        let s = drivedeck_sync::scope::Scope::load(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        s
    }

    /// "Docs" is left out, and "Very Important" in it is ticked again: its neighbour "* Important" is written as a rule.
    #[test]
    fn a_neighbour_with_a_star_doesnt_leave_out_what_was_ticked() {
        use drivedeck_sync::scope::In;
        let mut t = Tree::from_rules(vec!["!/All/Docs/*".into(), "/All".into()]);
        t.cache.insert(
            "/All/Docs".into(),
            vec![kid("* Important"), kid("Very Important")],
        );
        t.click_row("/All/Docs/Very Important", false);
        assert!(t.covered("/All/Docs/Very Important"));
        let s = engine("star", &t);
        assert_eq!(s.folder("All/Docs/Very Important"), In::Yes);
        // (and what's in it)
        assert_eq!(s.folder("All/Docs/Very Important/2024"), In::Yes);
        assert!(s.file("All/Docs/Very Important/a.txt", 1, In::Yes));
    }

    /// Unticked, saved, and opened again: it has to be shown as unticked.
    #[test]
    fn a_left_out_folder_with_a_bracket_is_shown_as_left_out() {
        let mut t = Tree::from_rules(vec!["/Docs".into()]);
        t.click_row("/Docs/[2024] Tax", false);
        assert!(!t.covered("/Docs/[2024] Tax"));
        let again = Tree::from_rules(t.rule_lines());
        assert!(!again.covered("/Docs/[2024] Tax"));
    }

    /// A Nextcloud lets a name end in a space.
    #[test]
    fn a_folder_that_ends_in_a_space_is_the_one_that_syncs() {
        use drivedeck_sync::scope::In;
        let mut t = Tree::from_rules(vec!["/Other".into()]);
        t.click_row("/Docs ", false);
        let s = engine("space", &t);
        println!("Docs: {:?}", s.folder("Docs"));
        assert_eq!(s.folder("Docs "), In::Yes);
    }
}

#[cfg(test)]
mod reader8 {
    use super::*;

    /// "Work" is ticked, and the server shows a network drive as the folder "NAS" in it. The tree shows it ticked, as all in
    /// "Work" is. The sync program leaves it out, as nobody ticked it; and unticked and ticked again it's still the same.
    #[test]
    fn a_connected_storage_in_a_ticked_folder_that_is_shown_as_ticked_syncs() {
        let engine = |t: &Tree| {
            let dir = std::env::temp_dir().join(format!("reader8-nas-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            core::write_sync_list(&dir, &t.rule_lines()).unwrap();
            let s = drivedeck_sync::scope::Scope::load(&dir).unwrap();
            let _ = fs::remove_dir_all(&dir);
            s.storage("Work/NAS")
        };
        let mut t = Tree::from_rules(vec!["/Work".into()]);
        t.apart.insert("/Work/NAS".into());
        let before = (t.covered("/Work/NAS"), engine(&t));
        t.click_row("/Work/NAS", false);
        let out = (t.covered("/Work/NAS"), engine(&t));
        t.click_row("/Work/NAS", false);
        let after = (t.covered("/Work/NAS"), engine(&t));
        println!(
            "(shown ticked, syncs): {before:?}, unticked {out:?}, ticked again {after:?}, {:?}",
            t.rule_lines()
        );
        assert_eq!(after, before, "what's shown is what syncs");
        assert_eq!((before, out), ((false, false), (true, true)));
        // (and a folder in it)
        assert!(t.covered("/Work/Other") && !t.covered("/Work/NAS/A"));
        t.click_row("/Work/NAS/A", false);
        assert!(t.covered("/Work/NAS/A") && !t.covered("/Work/NAS/B"));
    }
}

#[cfg(test)]
mod reader9 {
    use super::*;
    use drivedeck_sync::scope::In;

    /// "Work" is ticked, and the server shows a network drive as the folder "NAS" in it, which isn't. One folder in the NAS is
    /// ticked, "Invoices". The tree shows its neighbour "Films" unticked: it must not be downloaded.
    #[test]
    fn a_neighbour_in_a_connected_storage_that_is_shown_as_unticked_doesnt_sync() {
        let mut t = Tree::from_rules(vec!["/Work".into()]);
        t.apart.insert("/Work/NAS".into());
        t.click_row("/Work/NAS/Invoices", false);
        let dir = std::env::temp_dir().join(format!("reader9-nas-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        core::write_sync_list(&dir, &t.rule_lines()).unwrap();
        let s = drivedeck_sync::scope::Scope::load(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        // (as the sync program asks: whether the storage counts at all, then folder by folder)
        let syncs = |p: &str| s.folder_in(p, Some("Work/NAS")) == In::Yes;
        println!(
            "{:?}\nshown ticked: Invoices {}, Films {}; syncs: Invoices {}, Films {}",
            t.rule_lines(),
            t.covered("/Work/NAS/Invoices"),
            t.covered("/Work/NAS/Films"),
            syncs("Work/NAS/Invoices"),
            syncs("Work/NAS/Films")
        );
        assert!(t.covered("/Work/NAS/Invoices") && syncs("Work/NAS/Invoices"));
        assert_eq!(t.covered("/Work/NAS/Films"), syncs("Work/NAS/Films"));
    }

    /// Photos asks whether a folder syncs, or shall from now on, before it puts photos there. This one is on a storage that the
    /// server is only connected to, which nobody ticked: the sync program leaves it out.
    #[test]
    fn photos_isnt_told_that_a_folder_on_a_connected_storage_syncs_already() {
        let confdir =
            drivedeck_core::nextcloud::dir().join(format!("reader9-{}", std::process::id()));
        // (the server: "NAS" is a storage of its own, "Trip" a folder in it)
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(0));
        let n = asked.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                *n.lock().unwrap() += 1;
                let mut c = c;
                let mut b = [0; 4096];
                let _ = std::io::Read::read(&mut c, &mut b);
                let on = String::from_utf8_lossy(&b)
                    .lines()
                    .next()
                    .unwrap()
                    .contains("NAS");
                let kind = if on { "external" } else { "" };
                let body = r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o" xmlns:nc="n"><d:response><d:href>/remote.php/dav/files/x/NAS/Trip/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype><oc:size>1</oc:size><oc:fileid>9</oc:fileid><nc:mount-type>KIND</nc:mount-type></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#;
                let body = body.replace("KIND", kind);
                let _ = std::io::Write::write_all(
                    &mut c,
                    format!(
                        "HTTP/1.1 207 X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        let sync_dir = std::env::temp_dir().join(format!("reader9-photos-{}", std::process::id()));
        fs::create_dir_all(&sync_dir).unwrap();
        fs::create_dir_all(&confdir).unwrap();
        fs::write(confdir.join("config"), "").unwrap();
        let sign_in = serde_json::json!({"server": at, "login": "x", "user": "x", "password": "x"});
        fs::write(confdir.join("account.json"), sign_in.to_string()).unwrap();
        let acc = AccountInfo {
            name: "Home".into(),
            sync_dir: sync_dir.clone(),
            confdir: confdir.clone(),
            unit: None,
            managed: true,
            signed_in: true,
            drive_id: None,
            kind: "nextcloud".into(),
        };
        // "Sync everything", and "Work" ticked, with the storage in it
        let all = add_folder(&acc, Phase::UpToDate, "/NAS/Trip", 0, true);
        core::write_sync_list(&confdir, &["/Work".into()]).unwrap();
        let ticked = add_folder(&acc, Phase::UpToDate, "/Work/NAS/Trip", 0, true);
        let s = drivedeck_sync::scope::Scope::load(&confdir).unwrap();
        for d in [&confdir, &sync_dir] {
            let _ = fs::remove_dir_all(d);
        }
        println!(
            "everything: {all:?}, Work: {ticked:?} (Ok(false) is \"already\"); the storage syncs: {}; the server was asked {} times",
            s.storage("Work/NAS"),
            asked.lock().unwrap()
        );
        assert!(!s.storage("Work/NAS"));
        assert_ne!(ticked, Ok(false));
        assert_ne!(all, Ok(false));
    }
}

#[cfg(test)]
mod reader10 {
    use super::*;
    use drivedeck_sync::scope::{In, Scope};

    fn engine(name: &str, t: &Tree) -> Scope {
        let dir = std::env::temp_dir().join(format!("reader10-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        core::write_sync_list(&dir, &t.rule_lines()).unwrap();
        let s = Scope::load(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
        s
    }

    /// The server shows a network drive as the folder "NAS" in "Work". "Invoices" on it is ticked and has synced for long. Now
    /// the whole of "Work" is ticked, too (its box shows that something in it is ticked; the list of what's in it may never have
    /// been opened, so nothing here knows of the drive). "Invoices" has to go on syncing.
    #[test]
    fn ticking_the_folder_around_a_storage_keeps_what_was_ticked_in_it() {
        // (not known yet: nobody here can keep it. The sync program tells of what it leaves out then)
        {
            let known = true;
            let mut t = Tree::from_rules(vec!["/Work/NAS/Invoices".into()]);
            t.apart.insert("/Work/NAS".into());
            let syncs =
                |t: &Tree| engine("around", t).folder_in("Work/NAS/Invoices", Some("Work/NAS"));
            let before = syncs(&t);
            t.click_row("/Work", false);
            let after = syncs(&t);
            println!(
                "drive known: {known}; before {before:?}, after {after:?}; rules {:?}; the window shows Invoices ticked: {}; only adds folders, so no dry run: {}",
                t.rule_lines(),
                t.covered("/Work/NAS/Invoices"),
                t.only_adds()
            );
            assert_eq!(before, In::Yes);
            assert!(
                after == In::Yes || !t.only_adds(),
                "it stops syncing, and nobody is told"
            );
        }
    }

    /// "Work" is ticked, and the drive "NAS" in it was once, too: its files stayed on this computer when it was unticked. Ticked
    /// again, those are met by what's online by now, which the window shows first for any other folder.
    #[test]
    fn a_storage_with_old_files_here_is_shown_first() {
        let root = std::env::temp_dir().join(format!("reader10-first-{}", std::process::id()));
        let confdir =
            drivedeck_core::nextcloud::dir().join(format!("reader10-{}", std::process::id()));
        fs::create_dir_all(root.join("Work/NAS/Invoices")).unwrap();
        fs::write(root.join("Work/NAS/Invoices/old.pdf"), "x").unwrap();
        let mut t = Tree::from_rules(vec!["/Work".into()]);
        t.apart.insert("/Work/NAS".into());
        t.click_row("/Work/NAS", false);
        assert!(t.only_adds());
        // (as `folders_apply` does it)
        let checks = SkipChecks {
            size: 1,
            added: t.newly_added().into_iter().map(String::from).collect(),
            selected: t.original.clone(),
            excluded: t.excluded_original.clone(),
            apart: t.apart.clone(),
            account: AccountInfo {
                name: "Home".into(),
                sync_dir: root.clone(),
                confdir,
                unit: None,
                managed: true,
                signed_in: true,
                drive_id: None,
                kind: "nextcloud".into(),
            },
        };
        let added = checks.added.clone();
        let without_a_dry_run = checks.pass();
        let here = has_unsynced_local_items(&t, &root, "/Work/NAS");
        let _ = fs::remove_dir_all(&root);
        println!(
            "added {added:?}; files here that don't sync: {here}; goes ahead unshown: {without_a_dry_run}"
        );
        assert!(here && !without_a_dry_run);
    }

    /// "Keep mine" on the OneDrive page overwrites the other version, as OneDrive's history has it. With a Nextcloud on the
    /// same folder it may be the Nextcloud's: that goes to the Trash.
    #[test]
    fn the_other_version_goes_to_the_trash_where_a_nextcloud_syncs() {
        let account = |confdir: PathBuf, dir: &str| AccountInfo {
            name: "Home".into(),
            sync_dir: dir.into(),
            confdir,
            unit: None,
            managed: true,
            signed_in: true,
            drive_id: None,
            kind: "personal".into(),
        };
        let one = account("/home/me/.config/onedrive".into(), "/home/me/Files");
        let next = account(
            drivedeck_core::nextcloud::dir().join("me"),
            "/home/me/Files/Docs",
        );
        let both = [one.clone(), next];
        assert!(with_nextcloud(
            &both,
            Path::new("/home/me/Files/Docs/a.txt")
        ));
        assert!(!with_nextcloud(&both, Path::new("/home/me/Files/b.txt")));
        assert!(!with_nextcloud(
            &[one],
            Path::new("/home/me/Files/Docs/a.txt")
        ));
    }
}

#[cfg(test)]
mod reader11 {
    use super::*;
    use drivedeck_sync::scope::{In, Scope};

    /// As in `reader10`, but on the drive "Invoices" is ticked without "Invoices/Old" (a big one). Then the folder around the
    /// drive is ticked. "Old" mustn't begin to sync for that.
    #[test]
    fn ticking_the_folder_around_a_storage_keeps_what_was_left_out_in_it() {
        let mut t = Tree::from_rules(vec![
            "!/Work/NAS/Invoices/Old/*".into(),
            "/Work/NAS/Invoices".into(),
        ]);
        t.apart.insert("/Work/NAS".into());
        let syncs = |t: &Tree| {
            let dir = std::env::temp_dir().join(format!("reader11-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            core::write_sync_list(&dir, &t.rule_lines()).unwrap();
            let s = Scope::load(&dir).unwrap();
            let _ = fs::remove_dir_all(&dir);
            ["Work/NAS/Invoices", "Work/NAS/Invoices/Old"].map(|p| s.folder_in(p, Some("Work/NAS")))
        };
        assert_eq!(syncs(&t), [In::Yes, In::No]);
        t.click_row("/Work", false);
        println!("{:?}, only adds: {}", t.rule_lines(), t.only_adds());
        assert_eq!(syncs(&t), [In::Yes, In::No]);
    }

    /// The Nextcloud syncs the same folder by way of a link (a folder on another drive, say).
    #[test]
    fn the_other_version_goes_to_the_trash_where_a_nextcloud_syncs_by_a_link() {
        let dir = std::env::temp_dir().join(format!("reader11-link-{}", std::process::id()));
        fs::create_dir_all(dir.join("drive/OneDrive")).unwrap();
        std::os::unix::fs::symlink(dir.join("drive/OneDrive"), dir.join("Files")).unwrap();
        fs::write(dir.join("drive/OneDrive/a.txt"), "a").unwrap();
        let next = AccountInfo {
            name: "Home".into(),
            sync_dir: dir.join("Files"),
            confdir: drivedeck_core::nextcloud::dir().join("me"),
            unit: None,
            managed: true,
            signed_in: true,
            drive_id: None,
            kind: "nextcloud".into(),
        };
        let is = with_nextcloud(&[next], &dir.join("drive/OneDrive/a.txt"));
        let _ = fs::remove_dir_all(&dir);
        assert!(is);
    }

    /// "2023 to 2024.xlsx" couldn't sync and was deleted since. What waits in the folder "2023" is still not synced: the sync
    /// program said so once, and won't again.
    #[test]
    fn what_is_settled_takes_nothing_else_off_the_list() {
        let mut list = Vec::new();
        for l in [
            "Left alone (locked): 2023/tax.ods",
            "Left alone (locked): 2023 to 2024.xlsx",
            "Nothing left to do for: 2023 to 2024.xlsx",
        ] {
            core::track_blocked(&mut list, &core::parse_log(l).unwrap());
        }
        let left: Vec<&str> = list.iter().map(|b| &b.path[..]).collect();
        assert_eq!(left, ["2023/tax.ods"]);
    }
}
