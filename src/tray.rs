//! System tray icon: live status per account, the panel a click opens (src/popup.rs), a short
//! menu, and the sync schedule enforcer.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use ksni::blocking::TrayMethods;
use ksni::menu::{MenuItem, StandardItem, SubMenu};

use crate::core::{
    self, AccountInfo, AccountPrefs, AppSettings, LogEvent, Phase, Status, UnitState,
};
use crate::share;

struct Acc {
    info: AccountInfo,
    prefs: AccountPrefs,
    unit: UnitState,
    resyncing: bool,
    log_phase: Phase,
    last_complete: Option<DateTime<Local>>,
    last_error: Option<String>,
    blocked: Vec<core::Blocked>,
    /// Files newly blocked since the tray started, waiting for a notification
    fresh_blocked: Vec<core::Blocked>,
    /// Files already notified about this session (until they sync), so a client restart or a
    /// new login doesn't repeat the same notification
    told_blocked: HashSet<String>,
    told_blocked_order: VecDeque<String>,
    /// When each file was last announced: an editor that autosaves every minute locks the file, uploads it, and locks it
    /// again, and each lock used to be a new notification
    told_blocked_when: HashMap<String, DateTime<Local>>,
    /// Told about the current big delete; a finished sync means it's over
    told_big_delete: bool,
    /// Large files being uploaded or downloaded right now (file manager badges)
    moving: HashSet<String>,
    /// The run under way logged an error of its own
    run_error: bool,
    /// The log's last word is that files were left out, without an error
    files_only: bool,
    /// The client has said nothing for far too long while running (see core::stall_limit)
    stalled_since: Option<DateTime<Local>>,
    /// We restarted the service once for being stuck; until a sync completes after this, a
    /// second stall is reported instead of restarting again
    stall_restart: Option<DateTime<Local>>,
    /// The client just ran out of folder watches, waiting for a notification
    fresh_watch_limit: bool,
}

impl Acc {
    fn new(info: AccountInfo, prefs: AccountPrefs) -> Self {
        Acc {
            info,
            prefs,
            unit: UnitState::default(),
            resyncing: false,
            log_phase: Phase::Unknown,
            last_complete: None,
            last_error: None,
            blocked: Vec::new(),
            fresh_blocked: Vec::new(),
            told_blocked: HashSet::new(),
            told_blocked_order: VecDeque::new(),
            told_blocked_when: HashMap::new(),
            told_big_delete: false,
            moving: HashSet::new(),
            run_error: false,
            files_only: false,
            stalled_since: None,
            stall_restart: None,
            fresh_watch_limit: false,
        }
    }
    /// The phase from systemd, the log and settings, before any stall is taken into account
    fn base_phase(&self) -> Phase {
        core::compose_phase_cached(
            &self.info,
            &self.prefs,
            &self.unit,
            self.resyncing,
            self.log_phase,
        )
    }
    fn status(&self) -> Status {
        Status {
            phase: core::with_stall(self.base_phase(), self.stalled_since),
            last_complete: self.last_complete,
            stalled_since: self.stalled_since,
            last_error: self.last_error.clone(),
            blocked: self.blocked.clone(),
            big_delete: None,
            unit: self.unit.clone(),
        }
    }
}

pub struct Tray {
    accs: Vec<Acc>,
    /// Set while the OneDrive Client for Linux is missing or too old
    client_problem: Option<String>,
    /// "Quit" also stops syncing (App settings)
    stop_on_quit: bool,
    /// A newer version that's out
    update: Option<String>,
}

fn open_settings(account: Option<&str>) {
    let me = core::self_command();
    let mut c = Command::new(me);
    c.arg("--settings");
    if let Some(a) = account {
        c.args(["--account", a]);
    }
    if let Ok(mut ch) = c.stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        thread::spawn(move || {
            let _ = ch.wait();
        });
    }
}

/// The open panel's process and when it opened, and when the last one closed.
struct PopupState {
    open: Option<(u32, Instant, Option<OwnedFd>, mpsc::Sender<()>)>,
    closed: Option<Instant>,
    /// the activation token the tray host handed over for the latest click on the icon
    token: Option<(String, Instant)>,
}

static POPUP: Mutex<PopupState> = Mutex::new(PopupState {
    open: None,
    closed: None,
    token: None,
});

/// Opens the panel, or closes it if it's open. `at`: where the tray icon was clicked.
fn toggle_popup(at: Option<(i32, i32)>) {
    let mut p = POPUP.lock().unwrap();
    if let Some((_, opened, pidfd, close)) = p.open.as_ref() {
        // the second click of a double-click: it was meant to open the panel, which it did
        if opened.elapsed() < Duration::from_millis(400) {
            return;
        }
        let signalled = if let Some(fd) = pidfd {
            // SAFETY: fd is a pidfd for this exact child process, so PID reuse cannot redirect it.
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    fd.as_raw_fd(),
                    libc::SIGTERM,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                ) == 0
            }
        } else {
            false
        };
        if !signalled {
            // The waiter owns the Child and can safely signal it before reaping it, even on
            // kernels without pidfd support.
            let _ = close.send(());
        }
        p.open = None;
        return;
    }
    // A click on the icon while the panel is open first takes focus from the panel, which
    // closes itself, and then arrives here: that click was meant to close it, not reopen it.
    if p.closed
        .is_some_and(|t| t.elapsed() < Duration::from_millis(500))
    {
        return;
    }
    let mut c = Command::new(core::self_command());
    c.arg("--popup").env(crate::popup::NOTIFY_CLOSED_ENV, "1");
    if let Some((x, y)) = at {
        c.args([x.to_string(), y.to_string()]);
    }
    // the token that came with this click (a token works once, and only soon after)
    if let Some((token, when)) = p.token.take()
        && when.elapsed() < Duration::from_secs(2)
    {
        c.env("XDG_ACTIVATION_TOKEN", token);
    }
    // stdout: the panel says when it has closed (it may still be finishing work, see below)
    let Ok(mut child) = c.stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
        return;
    };
    let pid = child.id();
    let hidden = Arc::new(AtomicBool::new(false));
    if let Some(out) = child.stdout.take() {
        let hidden = hidden.clone();
        // reads to the end, so the panel can never block on a full pipe
        thread::spawn(move || {
            for line in BufReader::new(out).lines() {
                match line {
                    Ok(l) if l.trim() == crate::popup::CLOSED_LINE => {
                        hidden.store(true, Ordering::Relaxed);
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
        });
    }
    let raw_fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    let pidfd = if raw_fd >= 0 {
        // SAFETY: pidfd_open returned a new owned file descriptor.
        Some(unsafe { OwnedFd::from_raw_fd(raw_fd as i32) })
    } else {
        None
    };
    let (close_tx, close_rx) = mpsc::channel();
    p.open = Some((pid, Instant::now(), pidfd, close_tx));
    drop(p);
    thread::spawn(move || {
        // The panel has gone from the screen: it no longer counts as open, so the next click opens
        // a new one (rather than "closing" this one, which may still be opening a web page).
        let forget = || {
            let mut p = POPUP.lock().unwrap();
            if p.open
                .as_ref()
                .is_some_and(|(open_pid, _, _, _)| *open_pid == pid)
            {
                p.open = None;
                // closed by itself (focus moved away); one closed by a click above isn't recorded,
                // so clicking again right away reopens it
                p.closed = Some(Instant::now());
            }
        };
        let mut forgotten = false;
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => break,
                Ok(None) => {}
            }
            if hidden.load(Ordering::Relaxed) {
                forget();
                forgotten = true;
                break;
            }
            match close_rx.recv_timeout(Duration::from_millis(100)) {
                Ok(()) => {
                    // This thread alone reaps the child. If it is still running, its PID cannot
                    // have been reused; use SIGTERM so the popup can unload its desktop script.
                    if matches!(child.try_wait(), Ok(None)) {
                        unsafe {
                            libc::kill(pid as libc::pid_t, libc::SIGTERM);
                        }
                    }
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
        let _ = child.wait();
        if !forgotten {
            forget();
        }
    });
}

/// The tray icon's one state for all the accounts: a problem first, then work in progress, then waiting for the
/// network, then off; otherwise up to date.
pub(crate) fn overall_of(ps: &[Phase], client_problem: bool) -> Phase {
    if client_problem
        || ps.iter().any(|p| {
            matches!(
                p,
                Phase::Error
                    | Phase::NeedsResync
                    | Phase::SignedOut
                    | Phase::BigDelete
                    | Phase::Stalled
            )
        })
    {
        Phase::Error
    } else if ps
        .iter()
        .any(|p| matches!(p, Phase::Syncing | Phase::Resyncing | Phase::Unknown))
    {
        Phase::Syncing
    } else if ps.contains(&Phase::Offline) {
        // can't reach Microsoft (issue #5): not "up to date", not an error either
        Phase::Offline
    } else if ps.contains(&Phase::NoDrive) {
        // the drive with the OneDrive folder is unplugged: waiting, not wrong
        Phase::NoDrive
    } else if ps.is_empty()
        || ps
            .iter()
            .all(|p| matches!(p, Phase::Off | Phase::Stopped | Phase::Paused))
    {
        Phase::Off
    } else {
        Phase::UpToDate
    }
}

impl Tray {
    fn overall(&self) -> Phase {
        let ps: Vec<Phase> = self.accs.iter().map(|a| a.status().phase).collect();
        overall_of(&ps, self.client_problem.is_some())
    }

    /// One line per account: its status at a glance; a click opens its settings (where any
    /// fix is).
    fn account_line(&self, idx: usize) -> MenuItem<Self> {
        let a = &self.accs[idx];
        let st = a.status();
        let k = a.info.key();
        StandardItem {
            // a single _ would turn into a keyboard shortcut and vanish
            label: crate::tr!("{} — {}", a.info.name, st.text(&a.prefs)).replace('_', "__"),
            icon_name: st.phase.icon().into(),
            activate: Box::new(move |_: &mut Self| open_settings(Some(&k))),
            ..Default::default()
        }
        .into()
    }

    fn sync_now(&mut self, idx: usize) {
        // the menu can be clicked after an account it was built with has gone
        let Some(a) = self.accs.get_mut(idx) else {
            return;
        };
        let info = a.info.clone();
        a.unit.starting = true;
        a.unit.active = true;
        a.last_error = None;
        thread::spawn(move || {
            if let Err(e) = core::sync_now(&info) {
                share::notify_problem(&info.title(), &info.words(e));
            }
        });
    }

    /// Pauses for `secs` seconds (-1 = until 06:00 tomorrow, 0 = resume).
    fn pause(&mut self, idx: usize, secs: i64) {
        let Some(a) = self.accs.get_mut(idx) else {
            return;
        };
        let info = a.info.clone();
        a.last_error = None;
        thread::spawn(move || {
            if let Err(e) = core::pause(&info, secs) {
                share::notify_problem(&info.title(), &info.words(e));
            }
        });
    }
}

impl ksni::Tray for Tray {
    // a click opens the panel; the menu is for a right-click
    const MENU_ON_ACTIVATE: bool = false;

    fn provide_xdg_activation_token(&mut self, token: String) {
        POPUP.lock().unwrap().token = Some((token, Instant::now()));
    }

    fn activate(&mut self, x: i32, y: i32) {
        // some trays don't say where (0, 0): the panel then goes by the mouse
        toggle_popup((x != 0 || y != 0).then_some((x, y)));
    }

    fn id(&self) -> String {
        core::APP_ID.into()
    }
    fn title(&self) -> String {
        "OneDrive".into()
    }
    fn icon_name(&self) -> String {
        self.overall().icon().into()
    }
    fn icon_theme_path(&self) -> String {
        core::icon_theme_path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
    fn status(&self) -> ksni::Status {
        if self.overall() == Phase::Error {
            ksni::Status::NeedsAttention
        } else {
            ksni::Status::Active
        }
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        let lines: Vec<String> = self
            .accs
            .iter()
            .map(|a| crate::tr!("{}: {}", a.info.name, a.status().text(&a.prefs)))
            .collect();
        let description = if let Some(p) = &self.client_problem {
            crate::tr!("{}. Open Settings to fix it.", p)
        } else if lines.is_empty() {
            crate::tr!("No accounts yet — open Settings to add one")
        } else {
            lines.join("\n")
        };
        ksni::ToolTip {
            title: "OneDrive".into(),
            description,
            ..Default::default()
        }
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut m: Vec<MenuItem<Self>> = Vec::new();
        if let Some(v) = &self.update {
            m.push(
                StandardItem {
                    label: crate::tr!("Update to version {} now", v),
                    icon_name: "system-software-update".into(),
                    activate: Box::new(|_: &mut Self| crate::update::update_now()),
                    ..Default::default()
                }
                .into(),
            );
            m.push(MenuItem::Separator);
        }
        if let Some(p) = &self.client_problem {
            m.push(
                StandardItem {
                    label: p.clone(),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
            m.push(
                StandardItem {
                    label: crate::tr!("How to fix this…"),
                    icon_name: "dialog-warning".into(),
                    activate: Box::new(|_: &mut Self| open_settings(None)),
                    ..Default::default()
                }
                .into(),
            );
            m.push(MenuItem::Separator);
        }
        m.extend((0..self.accs.len()).map(|i| self.account_line(i)));
        if self.accs.is_empty() {
            m.push(
                StandardItem {
                    label: crate::tr!("No accounts yet"),
                    enabled: false,
                    ..Default::default()
                }
                .into(),
            );
        }
        m.push(MenuItem::Separator);
        m.push(
            StandardItem {
                label: crate::tr!("Show activity…"),
                icon_name: "view-list-details".into(),
                activate: Box::new(|_: &mut Self| toggle_popup(None)),
                ..Default::default()
            }
            .into(),
        );
        let syncable: Vec<usize> = (0..self.accs.len())
            .filter(|&i| {
                let a = &self.accs[i];
                // (a Nextcloud doesn't need the OneDrive client)
                let ready = self.client_problem.is_none() || a.info.is_nextcloud();
                a.info.signed_in && !a.resyncing && ready
            })
            .collect();
        {
            let which = syncable.clone();
            m.push(
                StandardItem {
                    label: crate::tr!("Sync now"),
                    icon_name: "view-refresh".into(),
                    enabled: !which.is_empty(),
                    activate: Box::new(move |t: &mut Self| {
                        for &i in &which {
                            t.sync_now(i);
                        }
                    }),
                    ..Default::default()
                }
                .into(),
            );
        }
        // pausing applies to the accounts syncing in the background
        let pausable: Vec<usize> = syncable
            .iter()
            .copied()
            .filter(|&i| self.accs[i].unit.enabled)
            .collect();
        let paused: Vec<usize> = pausable
            .iter()
            .copied()
            .filter(|&i| self.accs[i].prefs.paused())
            .collect();
        if !paused.is_empty() {
            m.push(
                StandardItem {
                    label: crate::tr!("Resume syncing"),
                    icon_name: "media-playback-start".into(),
                    activate: Box::new(move |t: &mut Self| {
                        for &i in &paused {
                            t.pause(i, 0);
                        }
                    }),
                    ..Default::default()
                }
                .into(),
            );
        } else if !pausable.is_empty() {
            let submenu = [
                (crate::tr!("For 1 hour"), 3600),
                (crate::tr!("For 4 hours"), 4 * 3600),
                (crate::tr!("Until tomorrow morning"), -1),
            ]
            .into_iter()
            .map(|(label, secs)| {
                let which = pausable.clone();
                StandardItem {
                    label,
                    activate: Box::new(move |t: &mut Self| {
                        for &i in &which {
                            t.pause(i, secs);
                        }
                    }),
                    ..Default::default()
                }
                .into()
            })
            .collect();
            m.push(
                SubMenu {
                    label: crate::tr!("Pause syncing"),
                    icon_name: "media-playback-pause".into(),
                    submenu,
                    ..Default::default()
                }
                .into(),
            );
        }
        match self.accs.len() {
            0 => {}
            1 => m.push(
                StandardItem {
                    label: crate::tr!("Open folder"),
                    icon_name: "folder-open".into(),
                    activate: Box::new(|t: &mut Self| {
                        if let Some(a) = t.accs.first() {
                            core::open_sync_dir(&a.info.sync_dir);
                        }
                    }),
                    ..Default::default()
                }
                .into(),
            ),
            n => {
                let submenu = (0..n)
                    .map(|i| {
                        StandardItem {
                            label: self.accs[i].info.name.replace('_', "__"),
                            activate: Box::new(move |t: &mut Self| {
                                if let Some(a) = t.accs.get(i) {
                                    core::open_sync_dir(&a.info.sync_dir);
                                }
                            }),
                            ..Default::default()
                        }
                        .into()
                    })
                    .collect();
                m.push(
                    SubMenu {
                        label: crate::tr!("Open folder"),
                        icon_name: "folder-open".into(),
                        submenu,
                        ..Default::default()
                    }
                    .into(),
                );
            }
        }
        // (only for those who have it: it's its own, optional app)
        if core::photos_app().is_some() {
            m.push(
                StandardItem {
                    label: crate::tr!("Open Photos"),
                    icon_name: crate::photos::ICON_NAME.into(),
                    activate: Box::new(|_: &mut Self| crate::photos::open(None)),
                    ..Default::default()
                }
                .into(),
            );
        }
        m.push(MenuItem::Separator);
        m.push(
            StandardItem {
                label: crate::tr!("Settings and accounts…"),
                icon_name: "configure".into(),
                activate: Box::new(|_: &mut Self| open_settings(None)),
                ..Default::default()
            }
            .into(),
        );
        m.push(
            StandardItem {
                label: if self.stop_on_quit {
                    crate::tr!("Quit and stop syncing")
                } else {
                    crate::tr!("Quit tray icon")
                },
                icon_name: "application-exit".into(),
                activate: Box::new(|_| {
                    // read again: the setting may have changed since the menu was built
                    let settings = AppSettings::load();
                    if settings.stop_sync_on_quit {
                        core::stop_all_units(&settings);
                    }
                    std::process::exit(0)
                }),
                ..Default::default()
            }
            .into(),
        );
        m
    }
}

/// Applies one log event to the account using `unit`. Returns Some(false) once that account is gone.
/// Applies log events to the account in one tray update (each update redraws the menu).
fn apply_events(
    handle: &ksni::blocking::Handle<Tray>,
    unit: &str,
    events: Vec<(DateTime<Local>, LogEvent)>,
) -> Option<bool> {
    handle.update(|t: &mut Tray| {
        let Some(a) = t
            .accs
            .iter_mut()
            .find(|a| a.info.unit.as_deref() == Some(unit))
        else {
            return false;
        };
        for (when, ev) in events {
            apply_one(a, when, ev);
        }
        publish_badges(t);
        true
    })
}

/// Whether this journal event changes the follower's set of active transfers. Repeated progress
/// percentages for the same file don't need another tray update.
fn track_follower_event(moving: &mut HashSet<String>, ev: &LogEvent) -> bool {
    match ev {
        LogEvent::Progress { path, done, .. } => {
            if *done {
                moving.remove(path)
            } else {
                moving.insert(path.clone())
            }
        }
        LogEvent::File { path, .. } => {
            moving.remove(path);
            true
        }
        LogEvent::Complete | LogEvent::ClientStart | LogEvent::Error(_) | LogEvent::Offline(_) => {
            moving.clear();
            true
        }
        _ => true,
    }
}

fn clear_moving(handle: &ksni::blocking::Handle<Tray>, unit: &str) {
    handle.update(|t: &mut Tray| {
        if let Some(a) = t
            .accs
            .iter_mut()
            .find(|a| a.info.unit.as_deref() == Some(unit))
            && !a.moving.is_empty()
        {
            a.moving.clear();
            publish_badges(t);
        }
    });
}

struct FollowControl {
    stop: AtomicBool,
    done: AtomicBool,
    /// When the unit's log last said anything, in awake_secs(), so time spent suspended
    /// doesn't count as silence
    heard: AtomicU64,
}

impl FollowControl {
    fn new() -> Self {
        FollowControl {
            stop: AtomicBool::new(false),
            done: AtomicBool::new(false),
            heard: AtomicU64::new(awake_secs()),
        }
    }
}

#[derive(Debug, PartialEq)]
enum StallStep {
    /// Not stuck (or no longer)
    Fine,
    /// Stuck, and already reported
    Still,
    /// Newly stuck, and ours: restart it once
    Restart(String),
    /// Newly stuck, and restarting didn't help or isn't ours to do: show and tell
    Report,
}

/// What to do about an account whose log has been silent for `silent` awake seconds. `limit`
/// (which reads the client's config) is only asked once the silence is long enough to matter.
fn stall_step(a: &Acc, silent: u64, min: u64, limit: impl FnOnce() -> u64) -> StallStep {
    let running = a.unit.active && !a.unit.starting && !a.unit.retrying;
    let claims_fine = matches!(
        a.base_phase(),
        Phase::UpToDate | Phase::Syncing | Phase::Unknown
    );
    if !(running && claims_fine && silent >= min && silent >= limit()) {
        return StallStep::Fine;
    }
    if a.stalled_since.is_some() {
        return StallStep::Still;
    }
    // a restart only counts as tried until a sync completes after it
    let tried = a
        .stall_restart
        .is_some_and(|r| a.last_complete.is_none_or(|c| c < r));
    match &a.info.unit {
        Some(u) if a.info.managed && !tried => StallStep::Restart(u.clone()),
        _ => StallStep::Report,
    }
}

/// End-to-end tests can't wait half an hour (test builds only).
fn test_stall_secs() -> Option<u64> {
    #[cfg(feature = "test-driver")]
    if let Some(secs) = std::env::var("DRIVEDECK_TEST_STALL_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Some(secs);
    }
    None
}

/// Nothing counts as stuck sooner than this, whatever the account's monitor_interval
const STALL_MIN_SECS: u64 = 30 * 60;

/// Seconds the computer has been awake since the tray started (Instant doesn't count suspend).
fn awake_secs() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs()
}

struct FollowDone(Arc<FollowControl>);

impl Drop for FollowDone {
    fn drop(&mut self) {
        self.0.done.store(true, Ordering::Release);
    }
}

fn prune_followers(
    following: &mut HashMap<String, Arc<FollowControl>>,
    present_units: &HashSet<String>,
) {
    following.retain(|unit, control| {
        if !present_units.contains(unit) {
            control.stop.store(true, Ordering::Release);
        }
        !control.done.load(Ordering::Acquire)
    });
}

fn prune_phase_history(last_phase: &mut HashMap<String, Phase>, present: &HashSet<String>) {
    last_phase.retain(|key, _| present.contains(key));
}

/// Whether journal output comes within a second: above 0 it does, 0 it doesn't, below that is an error.
fn journal_waiting(out: &BufReader<std::process::ChildStdout>) -> libc::c_int {
    let mut fd = libc::pollfd {
        fd: out.get_ref().as_raw_fd(),
        events: libc::POLLIN | libc::POLLHUP,
        revents: 0,
    };
    // SAFETY: `fd` points to one initialized pollfd for the duration of the call.
    unsafe { libc::poll(&mut fd, 1, 1000) }
}

/// Waits for journal output with a short timeout so a removed account can stop a quiet follower.
fn journal_ready(out: &BufReader<std::process::ChildStdout>, control: &FollowControl) -> bool {
    while !control.stop.load(Ordering::Acquire) {
        let ready = journal_waiting(out);
        if ready > 0 {
            return true;
        }
        if ready < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
    false
}

/// Hands the file manager badges, and whatever shows the sync's progress, the accounts' current state.
fn publish_badges(t: &Tray) {
    crate::syncstatus::publish(
        t.accs
            .iter()
            .map(|a| crate::syncstatus::Account {
                key: a.info.key(),
                unit: a.info.unit.clone(),
                phase: a.status().phase,
                running: a.unit.active,
                paused_until: a.prefs.pause_until,
            })
            .collect(),
        t.client_problem.is_some(),
    );
    if !crate::badges::enabled() {
        // switched off: every file answers "no badge"
        crate::badges::publish(Vec::new());
        return;
    }
    crate::badges::publish(
        t.accs
            .iter()
            .filter(|a| a.info.signed_in)
            .map(|a| crate::badges::AccState {
                root: a.info.sync_dir.clone(),
                nextcloud: a.info.is_nextcloud(),
                phase: a.status().phase,
                moving: a.moving.clone(),
                blocked: a.blocked.iter().map(|b| b.path.clone()).collect(),
            })
            .collect(),
    );
}

/// When the tray started: log lines from before then were already there, not news.
fn tray_started() -> DateTime<Local> {
    static STARTED: std::sync::OnceLock<DateTime<Local>> = std::sync::OnceLock::new();
    *STARTED.get_or_init(Local::now)
}

/// A sync error that begins while the computer is still coming up (the network isn't there yet, the sync service
/// restarts a few times) usually goes away on its own, and announcing it made every login start with an alarm. So an
/// error is announced only once DriveDeck has been running this long...
const ERROR_QUIET_AFTER_START: Duration = Duration::from_secs(150);
/// ...and the error has lasted this long without clearing.
const ERROR_MUST_LAST: Duration = Duration::from_secs(45);

/// Whether a phase is one the tray tells the user about.
fn needs_attention(p: Phase) -> bool {
    matches!(
        p,
        Phase::Error | Phase::NeedsResync | Phase::SignedOut | Phase::BigDelete | Phase::Stalled
    )
}

/// Decides when a plain "Syncing hit an error" is announced (the other problems, which need the user to act and are not
/// started by a slow network, are announced as soon as they appear). The icon and the menu show an error at once; this
/// is only about the notification.
#[derive(Default)]
struct ErrorWatch {
    errors: HashMap<String, ErrorTrack>,
}

/// One account's current error (only errors that began while the tray was running).
struct ErrorTrack {
    /// time spent in Error so far: an error that keeps coming back between short sync attempts adds up, and two short
    /// blips stay short (review: measuring from the first one's start announced two 3 s blips 41 s apart)
    in_error: Duration,
    /// the previous poll, if it found the error
    last_error: Option<Instant>,
    /// when it last went away: it counts as over once it has stayed away for ERROR_MUST_LAST
    cleared: Option<Instant>,
    told: bool,
}

impl ErrorWatch {
    /// Drops accounts that are gone.
    fn forget_except(&mut self, present: &HashSet<String>) {
        self.errors.retain(|k, _| present.contains(k));
    }

    /// Call once per poll for each account. `before`: its phase at the previous poll (None on the first poll).
    /// True: announce the error now (once per error).
    fn step(
        &mut self,
        key: &str,
        phase: Phase,
        before: Option<Phase>,
        tray_age: Duration,
        now: Instant,
    ) -> bool {
        if phase != Phase::Error {
            if let Some(t) = self.errors.get_mut(key) {
                t.last_error = None;
                let cleared = *t.cleared.get_or_insert(now);
                if now.duration_since(cleared) >= ERROR_MUST_LAST {
                    self.errors.remove(key);
                }
            }
            return false;
        }
        let Some(t) = self.errors.get_mut(key) else {
            // an error already there when the tray started, or when we first looked, is not news (as always)
            if before.is_some_and(|b| !needs_attention(b)) {
                self.errors.insert(
                    key.to_string(),
                    ErrorTrack {
                        in_error: Duration::ZERO,
                        last_error: Some(now),
                        cleared: None,
                        told: false,
                    },
                );
            }
            return false;
        };
        t.cleared = None;
        if let Some(last) = t.last_error {
            t.in_error += now.duration_since(last);
        }
        t.last_error = Some(now);
        if !t.told && tray_age >= ERROR_QUIET_AFTER_START && t.in_error >= ERROR_MUST_LAST {
            t.told = true;
            return true;
        }
        false
    }
}

/// A file that was announced as blocked (locked by an editor) is announced again no sooner than this, even after it
/// uploaded in between.
fn lock_notice_gap() -> chrono::Duration {
    chrono::Duration::minutes(30)
}

/// When each locked file was announced only matters for half an hour (lock_notice_gap); and never more of them than
/// the cap. Run whenever one is added or a file moves.
fn prune_told_blocked_when(a: &mut Acc, when: DateTime<Local>) {
    a.told_blocked_when
        .retain(|_, told| when.signed_duration_since(*told) < lock_notice_gap());
    while a.told_blocked_when.len() > core::MAX_TRACKED_BLOCKED {
        let Some(oldest) = a
            .told_blocked_when
            .iter()
            .min_by_key(|(_, t)| **t)
            .map(|(p, _)| p.clone())
        else {
            break;
        };
        a.told_blocked_when.remove(&oldest);
    }
}

fn apply_one(a: &mut Acc, when: DateTime<Local>, ev: LogEvent) {
    core::track_blocked(&mut a.blocked, &ev);
    match &ev {
        LogEvent::Progress { path, done, .. } if !done => {
            a.moving.insert(path.clone());
        }
        LogEvent::Progress { path, .. } | LogEvent::File { path, .. } => {
            a.moving.remove(path);
        }
        // a finished run or a new one: nothing is half-moved any more
        LogEvent::Complete | LogEvent::ClientStart | LogEvent::Error(_) | LogEvent::Offline(_) => {
            a.moving.clear()
        }
        _ => {}
    }
    match &ev {
        LogEvent::Blocked { path, reason }
            if reason.needs_attention()
                && when.timestamp() >= tray_started().timestamp()
                && !a.told_blocked.contains(path)
                && a.told_blocked_when
                    .get(path)
                    .is_none_or(|told| when.signed_duration_since(*told) >= lock_notice_gap()) =>
        {
            if a.told_blocked_order.len() >= core::MAX_TRACKED_BLOCKED
                && let Some(oldest) = a.told_blocked_order.pop_front()
            {
                a.told_blocked.remove(&oldest);
                a.told_blocked_when.remove(&oldest);
            }
            a.told_blocked.insert(path.clone());
            a.told_blocked_when.insert(path.clone(), when);
            prune_told_blocked_when(a, when);
            a.told_blocked_order.push_back(path.clone());
            if a.fresh_blocked.len() >= core::MAX_TRACKED_BLOCKED {
                a.fresh_blocked.remove(0);
            }
            a.fresh_blocked.push(core::Blocked {
                path: path.clone(),
                reason: *reason,
            });
        }
        LogEvent::File { path, .. } | LogEvent::Settled(path) => {
            a.told_blocked.remove(path);
            a.told_blocked_order.retain(|notified| notified != path);
            prune_told_blocked_when(a, when);
        }
        _ => {}
    }
    match ev {
        LogEvent::Syncing => {
            a.log_phase = Phase::Syncing;
            a.run_error = false;
            a.files_only = false;
        }
        LogEvent::Complete => {
            a.told_big_delete = false;
            a.log_phase = Phase::UpToDate;
            a.files_only = false;
            a.last_complete = Some(when);
            a.last_error = None;
        }
        // (the client used to be shown as syncing until its next run)
        LogEvent::Partial => {
            a.told_big_delete = false;
            a.log_phase = Phase::Error;
            a.files_only = !a.run_error;
            if a.files_only {
                a.last_error = Some(crate::tr!("Some files didn't sync"));
            }
        }
        LogEvent::Error(e) => {
            a.log_phase = Phase::Error;
            a.run_error = true;
            a.files_only = false;
            a.last_error = Some(e);
        }
        // can't reach Microsoft: waiting, not an error (no red icon, no "Syncing hit an error"; issue #5)
        LogEvent::Offline(e) => {
            a.log_phase = Phase::Offline;
            if !e.is_empty() {
                a.last_error = Some(e);
            }
        }
        // through again: back to syncing until the run says how it went
        LogEvent::Reachable if a.log_phase == Phase::Offline => {
            a.log_phase = Phase::Syncing;
            a.last_error = None;
        }
        LogEvent::Reachable => {}
        // back online after waking: the client may not say "reached" until its next full round, minutes away. If this
        // sync can't get through either, it says so again
        LogEvent::Signal if a.log_phase == Phase::Offline => {
            a.log_phase = Phase::UpToDate;
            a.last_error = None;
        }
        LogEvent::Signal => {}
        LogEvent::NeedsResync => a.log_phase = Phase::NeedsResync,
        LogEvent::NeedsLogin => {
            a.log_phase = Phase::SignedOut;
            a.last_error = Some(crate::tr!("Microsoft needs you to sign in again"));
        }
        LogEvent::NewCertificate => {
            a.log_phase = Phase::SignedOut;
            a.last_error = Some(drivedeck_core::trust::Odd::Another.words());
        }
        LogEvent::BigDelete => a.log_phase = Phase::BigDelete,
        // a new run checks again; until it says otherwise, the old big delete no longer applies
        LogEvent::ClientStart if a.log_phase == Phase::BigDelete => a.log_phase = Phase::Unknown,
        // news only when it happens while the tray watches (the window shows older ones)
        LogEvent::WatchLimit => {
            a.fresh_watch_limit |= when.timestamp() >= tray_started().timestamp();
        }
        LogEvent::Blocked { .. } | LogEvent::ClientStart | LogEvent::Progress { .. } => {}
        LogEvent::File { .. } | LogEvent::Placed(_) | LogEvent::Settled(_) => {}
    }
}

/// Follows one unit's journal for as long as the tray runs.
fn follow(handle: ksni::blocking::Handle<Tray>, unit: String, control: Arc<FollowControl>) {
    let _done = FollowDone(control.clone());
    // the status lines first, so "last synced" is right even when the recent log is busy
    let status: Vec<_> = core::journal_status_lines(&unit)
        .iter()
        .filter_map(|line| {
            let (when, msg) = core::split_journal_line(line)?;
            Some((when, core::parse_log(msg)?))
        })
        .collect();
    if apply_events(&handle, &unit, status) != Some(true) {
        return;
    }
    // files blocked before the recent log, and not synced since
    let blocked = core::blocked_files(&unit);
    let found = handle.update(|t: &mut Tray| {
        if let Some(a) = t
            .accs
            .iter_mut()
            .find(|a| a.info.unit.as_deref() == Some(unit.as_str()))
        {
            a.blocked = blocked;
            true
        } else {
            false
        }
    });
    if found != Some(true) {
        return;
    }
    loop {
        if control.stop.load(Ordering::Acquire) {
            return;
        }
        let child = Command::new("journalctl")
            .args([
                "--user",
                "-u",
                &unit,
                "-f",
                "-o",
                "short-unix",
                "--no-pager",
                "-q",
            ])
            .args(core::follow_from(&unit))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            for _ in 0..10 {
                if control.stop.load(Ordering::Acquire) {
                    return;
                }
                thread::sleep(Duration::from_secs(1));
            }
            continue;
        };
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut raw = Vec::new();
        let mut batch = Vec::new();
        let mut moving = HashSet::new();
        let mut notes = Vec::new();
        let mut left_out = crate::syncrun::LeftOut::default();
        // the count waits until the older lines are all read: halfway through them it would be wrong
        let began = Local::now().timestamp();
        let mut caught_up = false;
        crate::syncstatus::restart(&unit);
        // Lines are read as bytes: a file name that isn't valid UTF-8 must not end the follow.
        // While more lines are already waiting (a busy sync), events are collected and applied
        // together, so a flood of file lines doesn't redraw the menu for every one of them.
        loop {
            if out.buffer().is_empty() {
                // (nothing read yet: the journal is only slow to start)
                if !caught_up && !raw.is_empty() && journal_waiting(&out) == 0 {
                    caught_up = true;
                    crate::syncstatus::note(&unit, std::mem::take(&mut notes));
                }
                if !journal_ready(&out, &control) {
                    break;
                }
            }
            raw.clear();
            match out.read_until(b'\n', &mut raw) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            control.heard.store(awake_secs(), Ordering::Relaxed);
            let line = String::from_utf8_lossy(&raw);
            if let Some((when, msg)) = core::split_journal_line(line.trim_end()) {
                caught_up |= when.timestamp() > began;
                if let Some(n) = crate::syncrun::parse(when.timestamp(), msg) {
                    left_out.note(&n);
                    notes.push((when.timestamp(), n));
                }
                if let Some(mut ev) = core::parse_log(msg)
                    && track_follower_event(&mut moving, &ev)
                {
                    if ev == LogEvent::Partial && left_out.only_told() {
                        ev = LogEvent::Complete;
                    }
                    batch.push((when, ev));
                }
            }
            if !out.buffer().is_empty() && batch.len() < 500 {
                continue;
            }
            if caught_up {
                crate::syncstatus::note(&unit, std::mem::take(&mut notes));
            }
            if batch.is_empty() {
                continue;
            }
            if apply_events(&handle, &unit, std::mem::take(&mut batch)) != Some(true) {
                let _ = child.kill();
                let _ = child.wait();
                return; // account was removed
            }
        }
        let _ = child.kill();
        let _ = child.wait();
        moving.clear();
        clear_moving(&handle, &unit);
        for _ in 0..5 {
            if control.stop.load(Ordering::Acquire) {
                return;
            }
            thread::sleep(Duration::from_secs(1));
        }
    }
}

/// Starts an account's sync holding its busy marker for the start, so a window can't take the
/// account (a backup, a preview) between our "not busy" check and the start. Taken already: skipped
/// this round.
#[derive(PartialEq, Eq, Debug)]
enum Start {
    Started,
    /// the account was taken (a window's backup or preview): try again later
    Busy,
    /// systemd didn't start it, or it was still stopping
    Failed,
}

fn start_guarded(
    confdir: &std::path::Path,
    unit: &str,
    deactivating: bool,
) -> (Start, Option<core::BusyMarker>) {
    // the account held while the start is asked for, so no window takes it in between
    let Ok(_marker) = core::BusyMarker::try_new(confdir) else {
        return (Start::Busy, None);
    };
    // still stopping (a metered network just now): left for a later round, never waited on here
    if deactivating {
        return (Start::Busy, None);
    }
    // queued, never waited on (the tray's round goes on); whether it ran is seen on later rounds
    if core::systemctl(&["start", "--no-block", unit]).0 {
        (Start::Started, Some(_marker))
    } else {
        (Start::Failed, None)
    }
}

fn start_job_pending(output: &str, unit: &str) -> bool {
    output
        .lines()
        .any(|line| line.split_whitespace().nth(1) == Some(unit))
}

/// Asked again at most once a minute while a start hasn't taken (none every round).
fn retry_due(retry: &HashMap<String, Instant>, unit: &str) -> bool {
    retry
        .get(unit)
        .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DriveStop {
    #[default]
    Unknown,
    Drive,
    User,
}

fn drive_stop_from_timestamps(stopped: Option<u64>, mount_active: Option<u64>) -> DriveStop {
    // systemd's monotonic stamps distinguish BindsTo (the service began to stop before the re-mount)
    // from a deliberate stop after the drive was already mounted; missing/equal stamps fail closed.
    match (stopped, mount_active) {
        (Some(stopped), Some(mounted)) if stopped < mounted => DriveStop::Drive,
        (Some(stopped), Some(mounted)) if stopped > mounted => DriveStop::User,
        _ => DriveStop::Unknown,
    }
}

/// The drive was away and back between two rounds: the sync was seen running, stopped with the drive, and the
/// drive has been mounted again since. `running` remembers, for a sync seen running, when its drive was mounted.
/// `there`: it's mounted now (one that just went still says when it was).
fn drive_blinked(
    running: &mut HashMap<String, u64>,
    unit: &str,
    st: &core::UnitState,
    mounted: Option<u64>,
    there: bool,
) -> bool {
    if st.active {
        match mounted {
            Some(m) => running.insert(unit.to_string(), m),
            None => running.remove(unit),
        };
        return false;
    }
    if st.deactivating {
        return false; // (not stopped yet: looked at again next round)
    }
    let Some(then) = running.get(unit) else {
        return false;
    };
    let blinked = !st.failed
        && mounted.is_some_and(|m| m > *then)
        && drive_stop_from_timestamps(st.stop_began_monotonic, mounted) == DriveStop::Drive;
    // (stopped with its drive in place: by the user, or it ended. Not ours to start)
    if !blinked && there && mounted == Some(*then) {
        running.remove(unit);
    }
    blinked
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DriveAction {
    #[default]
    None,
    SetHold,
    ClearHold,
    Start,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ScheduleAction {
    #[default]
    None,
    Start,
    ClearDeviceHold,
    Stop {
        set_device_hold: bool,
    },
    ClearFailedDeviceHold,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TrayAction {
    drive: DriveAction,
    schedule: ScheduleAction,
    clear_expired_pause: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct AccountObservation {
    enabled: bool,
    active: bool,
    failed: bool,
    signed_in: bool,
    drive_present: bool,
    drive_guarded: bool,
    drive_held: bool,
    device_held: bool,
    schedule_managed: bool,
    pause_configured: bool,
    global_hold: bool,
    sync_allowed: bool,
    busy: bool,
    preview_in_progress: bool,
    resync_active: bool,
    unit_held: bool,
    retry_start_due: bool,
    retry_drive_due: bool,
    failed_since_drive_start: bool,
    pause_expired: bool,
    drive_stop: DriveStop,
    client_repaired: bool,
    drive_blinked: bool,
}

fn decide(input: &AccountObservation) -> TrayAction {
    let blocked = input.busy || input.preview_in_progress || input.resync_active || input.unit_held;
    let drive = if !input.enabled {
        DriveAction::None
    } else if !input.drive_present {
        if input.drive_held {
            DriveAction::None
        } else {
            DriveAction::SetHold
        }
    } else if !input.drive_held
        && input.drive_blinked
        && input.signed_in
        && !input.failed_since_drive_start
    {
        // (started again as after any other absence, on the next round)
        DriveAction::SetHold
    } else if input.drive_held && !blocked && input.active {
        // (it runs again, also where it's about to be stopped for a schedule or a metered network: that stop is ours,
        // and must not look like the user's while the hold is on)
        DriveAction::ClearHold
    } else if input.drive_held && !blocked && input.sync_allowed {
        if !input.signed_in || input.failed_since_drive_start {
            DriveAction::ClearHold
        } else if !input.drive_guarded {
            // (on no removable drive any more: it's started all the same, and then the hold goes)
            match input.retry_drive_due {
                true => DriveAction::Start,
                false => DriveAction::None,
            }
        } else if input.drive_stop == DriveStop::User {
            // (it ran since the drive is back, and was stopped then: it stays so, but a schedule has it again)
            match input.schedule_managed || input.pause_configured {
                true => DriveAction::ClearHold,
                false => DriveAction::None,
            }
        } else if input.retry_drive_due && input.drive_stop != DriveStop::Unknown {
            DriveAction::Start
        } else {
            DriveAction::None
        }
    } else if input.drive_held
        && !blocked
        && !input.drive_guarded
        && (input.schedule_managed || input.pause_configured)
    {
        // (that starts it again when it's time. Else it's held till it may run: not on a metered network now)
        DriveAction::ClearHold
    } else {
        DriveAction::None
    };

    let managed_by_time = input.schedule_managed
        || input.pause_configured
        || input.global_hold
        || input.device_held
        || input.client_repaired;
    let schedule = if !input.drive_present
        || !managed_by_time
        || !input.enabled
        || blocked
        || !input.signed_in
        || (input.drive_held && input.drive_stop != DriveStop::Drive)
    {
        ScheduleAction::None
    } else if input.sync_allowed
        && !input.active
        && (!input.failed || input.client_repaired)
        && input.client_repaired
    {
        ScheduleAction::Start
    } else if input.sync_allowed && !input.active && !input.failed {
        if input.retry_start_due {
            ScheduleAction::Start
        } else {
            ScheduleAction::None
        }
    } else if input.sync_allowed && input.active && input.device_held && !input.global_hold {
        ScheduleAction::ClearDeviceHold
    } else if !input.sync_allowed && input.active {
        ScheduleAction::Stop {
            set_device_hold: input.global_hold && !input.device_held,
        }
    } else if input.device_held && !input.global_hold && !input.active && input.failed {
        ScheduleAction::ClearFailedDeviceHold
    } else {
        ScheduleAction::None
    };
    TrayAction {
        drive,
        schedule,
        clear_expired_pause: input.pause_expired
            && input.drive_present
            && managed_by_time
            && input.enabled
            && !blocked
            && input.signed_in
            && input.sync_allowed
            && !input.active
            && !input.failed
            && !(input.drive_held && input.drive_stop != DriveStop::Drive),
    }
}

/// Remembers which drive the account's folder is on, to know it again at another place.
/// Says whether that's done (or there's no drive to know).
fn note_drive(info: &core::AccountInfo, seen: &str) -> bool {
    let Some(point) = core::drive_guard_of(info) else {
        return true;
    };
    match crate::driveguard::which_drive(&point, &crate::driveguard::mounts()) {
        Some(which) if which == seen => true,
        Some(which) => {
            AppSettings::update(|s| s.prefs_mut(&info.confdir).drive_seen = which).is_ok()
        }
        None => false,
    }
}

fn set_drive_held(confdir: &std::path::Path, held: bool) {
    let _ = AppSettings::update(|s| s.prefs_mut(confdir).drive_held = held);
}

fn set_device_held(confdir: &std::path::Path, held: bool) {
    let _ = AppSettings::update(|s| s.prefs_mut(confdir).device_held = held);
}

/// Every few seconds: re-read accounts and settings, poll systemd, and apply schedules.
fn poll(handle: ksni::blocking::Handle<Tray>) {
    let mut following: HashMap<String, Arc<FollowControl>> = HashMap::new();
    let mut last_phase: HashMap<String, Phase> = HashMap::new();
    let mut error_watch = ErrorWatch::default();
    let poll_started = Instant::now();
    tray_started();
    let mut replaced_seen = false;
    let mut had_stalls = false;
    // the version last taken from the window's hint file
    let mut from_hint: Option<String> = None;
    let mut round = 0u32;
    // first look for a new version a minute in (not in the rush of logging in), then daily
    let mut next_update_check = Instant::now() + Duration::from_secs(60);
    // storage warnings: a few minutes in, then every six hours
    let mut next_quota_check = Instant::now() + Duration::from_secs(180);
    let mut last_recovery: Option<Instant> = None;
    // unit -> when we last asked for a start, and when it had last run then
    let mut told_moved: HashSet<std::path::PathBuf> = HashSet::new();
    let mut drive_retry: HashMap<String, (Instant, Option<String>)> = HashMap::new();
    let mut start_retry: HashMap<String, Instant> = HashMap::new();
    let mut pending_starts: HashMap<String, core::BusyMarker> = HashMap::new();
    let mut pending_start_check: Option<Instant> = None;
    let mut seen_running: HashMap<String, u64> = HashMap::new();
    let mut drives_noted: HashMap<String, Option<u64>> = HashMap::new();
    loop {
        if UPDATE_CHECK_FAILED.swap(false, Ordering::Relaxed) {
            // offline at login, or GitHub busy: try again within the hour
            next_update_check = Instant::now() + Duration::from_secs(3600);
        }
        if Instant::now() >= next_update_check {
            next_update_check = Instant::now() + Duration::from_secs(24 * 3600);
            if AppSettings::load().check_updates.unwrap_or(true) {
                let h = handle.clone();
                thread::spawn(move || check_for_update(&h));
            }
        }
        if Instant::now() >= next_quota_check {
            next_quota_check = Instant::now() + Duration::from_secs(6 * 3600);
            thread::spawn(check_storage);
        }
        let mut client_repaired = false;
        if round.is_multiple_of(20) {
            let problem = match core::check_client() {
                core::ClientCheck::Ok { .. } | core::ClientCheck::NotNeeded => None,
                core::ClientCheck::Missing => {
                    Some(crate::tr!("The OneDrive Client for Linux isn't installed").to_string())
                }
                core::ClientCheck::TooOld { version, .. } => Some(crate::tr!(
                    "The OneDrive Client for Linux ({}) is too old",
                    version
                )),
            };
            let fixed = handle
                .update(|t: &mut Tray| {
                    let was = t.client_problem.take();
                    t.client_problem = problem;
                    was.is_some() && t.client_problem.is_none()
                })
                .unwrap_or(false);
            if fixed {
                // the client was just installed: point the units at it and get them going
                core::repair_managed_units();
                client_repaired = true;
            }
        }
        round = round.wrapping_add(1);
        let settings = AppSettings::load();
        // a window that found a new version tells us at once, without waiting for the daily look;
        // when the window later finds nothing newer it removes the hint, and the offer goes
        let hinted =
            crate::update::hinted_version().filter(|_| settings.check_updates.unwrap_or(true));
        if hinted != from_hint {
            let _ = handle.update(|t: &mut Tray| match &hinted {
                Some(v) => t.update = Some(v.clone()),
                None if t.update == from_hint => t.update = None,
                None => {}
            });
            from_hint = hinted;
        }
        // The lookup may use desktop D-Bus; do it on this polling thread once per round so
        // ksni callbacks only ever read the cache.
        let hold = core::device_hold();
        let preview_units = crate::ui::pending_preview_units();
        let (infos, unit_states) = core::discover_with_states_and_units(&settings, &preview_units);
        if !pending_starts.is_empty()
            && pending_start_check
                // (the account counts as in use until the start is through, so it's looked at often)
                .is_none_or(|checked| checked.elapsed() >= Duration::from_secs(5))
        {
            let (ok, jobs) = core::systemctl(&["list-jobs", "--no-legend", "--no-pager"]);
            if ok {
                pending_starts.retain(|unit, _| start_job_pending(&jobs, unit));
            }
            // (none left: the next start is looked at on its own next round)
            pending_start_check = (!pending_starts.is_empty()).then(Instant::now);
        } else if pending_starts.is_empty() {
            pending_start_check = None;
        }
        // a window that crashed or was killed mid dry run left its trial settings in place: put them
        // back before anything here may start a sync with them (at most once a minute while it fails)
        if crate::ui::interrupted_preview_pending()
            && last_recovery.is_none_or(|t: Instant| t.elapsed() >= Duration::from_secs(60))
        {
            // (only a failure waits a minute; while it fails, the account stays marked busy, so
            // nothing starts; a window still running is looked at again next round)
            if let Err(e) = crate::ui::recover_interrupted_preview_with_states(Some(&unit_states)) {
                last_recovery = Some(Instant::now());
                eprintln!("drivedeck: preview recovery: {e}");
            }
        } else if !crate::ui::interrupted_preview_pending() {
            crate::ui::release_recovery_pins(); // (the window put it right: our hold goes too)
        }
        let preview = crate::ui::pending_preview_of();
        let present_units: HashSet<String> = infos.iter().filter_map(|i| i.unit.clone()).collect();
        prune_followers(&mut following, &present_units);
        let observations: Vec<(core::UnitState, bool, bool, TrayAction)> = infos
            .iter()
            .map(|i| {
                let st = i
                    .unit
                    .as_deref()
                    .and_then(|u| unit_states.get(u).cloned())
                    .unwrap_or_default();
                let resyncing = core::resync_running_cached(&i.confdir, &unit_states);
                let drive_present = core::drive_missing(i).is_none();
                let drive_mount = core::drive_mount_unit(i);
                let prefs = settings.prefs(&i.confdir);
                let unit = i.unit.as_deref().unwrap_or_default();
                let retry = drive_retry.get(unit);
                let failed_since_drive_start = st.failed
                    && retry.is_some_and(
                        |(_, ran)| matches!((ran, &st.last_run), (Some(a), Some(b)) if a != b),
                    );
                let mount = drive_mount.as_ref().and_then(|m| unit_states.get(m));
                let mounted = mount.and_then(|m| m.active_enter_monotonic);
                let there = mount.is_some_and(|m| m.active);
                // which drive that is, once for each time it's mounted
                if st.active
                    && drive_present
                    && drives_noted.get(unit) != Some(&mounted)
                    && note_drive(i, &prefs.drive_seen)
                {
                    drives_noted.insert(unit.to_string(), mounted);
                }
                let blinked = drive_blinked(&mut seen_running, unit, &st, mounted, there);
                // (read a moment before the drive was back: not to be judged by yet)
                let drive_stop = if drive_mount.is_some() && there {
                    drive_stop_from_timestamps(st.stop_began_monotonic, mounted)
                } else {
                    DriveStop::Unknown
                };
                let action = decide(&AccountObservation {
                    enabled: st.enabled,
                    active: st.active,
                    failed: st.failed,
                    signed_in: i.signed_in,
                    drive_present,
                    drive_guarded: drive_mount.is_some(),
                    drive_held: prefs.drive_held,
                    device_held: prefs.device_held,
                    schedule_managed: prefs.schedule.enabled,
                    pause_configured: prefs.pause_until > 0,
                    global_hold: hold.is_some(),
                    sync_allowed: prefs.sync_allowed(),
                    busy: core::account_busy(&i.confdir),
                    preview_in_progress: preview
                        .as_ref()
                        .is_some_and(|p| p.is_about(&i.confdir, i.unit.as_deref())),
                    resync_active: resyncing,
                    unit_held: i.unit.as_deref().is_some_and(core::unit_held),
                    retry_start_due: i
                        .unit
                        .as_deref()
                        .is_some_and(|u| retry_due(&start_retry, u)),
                    retry_drive_due: retry
                        .is_none_or(|(t, _)| t.elapsed() >= Duration::from_secs(60)),
                    failed_since_drive_start,
                    pause_expired: prefs.pause_until > 0 && !prefs.paused(),
                    drive_stop,
                    client_repaired,
                    drive_blinked: blinked,
                });
                (st, resyncing, drive_present, action)
            })
            .collect();

        let looked_moved: Vec<(std::path::PathBuf, AccountInfo, bool)> = infos
            .iter()
            .zip(&observations)
            .map(|(i, o)| {
                let moved = !o.2 && core::moved_folder(i).is_some();
                (i.confdir.clone(), i.clone(), moved)
            })
            .collect();

        let mut expired_pause = false;
        for (info, (st, _resyncing, drive_present, action)) in infos.iter().zip(&observations) {
            let Some(unit) = &info.unit else { continue };
            if !drive_present {
                drive_retry.remove(unit);
            }
            match action.drive {
                DriveAction::None => {}
                DriveAction::SetHold => set_drive_held(&info.confdir, true),
                DriveAction::ClearHold => {
                    drive_retry.remove(unit);
                    set_drive_held(&info.confdir, false);
                }
                DriveAction::Start => {
                    // A unit stopped before the drive mount was activated is BindsTo's stop; a
                    // later stop than the mount stamp is a user's.
                    let (result, marker) = start_guarded(&info.confdir, unit, st.deactivating);
                    if let Some(marker) = marker {
                        pending_starts.insert(unit.clone(), marker);
                    }
                    if result != Start::Busy {
                        drive_retry.insert(unit.clone(), (Instant::now(), st.last_run.clone()));
                    }
                }
            }
        }
        // Keep the original poll ordering: drive-recovery decisions are issued before schedules.
        for (info, (st, _resyncing, _drive_present, action)) in infos.iter().zip(&observations) {
            let Some(unit) = &info.unit else { continue };
            expired_pause |= action.clear_expired_pause;
            match action.schedule {
                ScheduleAction::None => {}
                ScheduleAction::Start => {
                    let (result, marker) = start_guarded(&info.confdir, unit, st.deactivating);
                    if let Some(marker) = marker {
                        pending_starts.insert(unit.clone(), marker);
                    }
                    if result != Start::Busy {
                        start_retry.insert(unit.clone(), Instant::now());
                    }
                }
                ScheduleAction::ClearDeviceHold => {
                    start_retry.remove(unit);
                    set_device_held(&info.confdir, false);
                }
                ScheduleAction::Stop { set_device_hold } => {
                    if set_device_hold {
                        set_device_held(&info.confdir, true);
                    }
                    core::run_detached("systemctl", &["--user", "stop", unit]);
                }
                ScheduleAction::ClearFailedDeviceHold => set_device_held(&info.confdir, false),
            }
        }

        if expired_pause {
            let _ = AppSettings::update(|s| {
                for p in s.accounts.values_mut() {
                    if p.pause_until > 0 && !p.paused() {
                        p.pause_until = 0;
                    }
                }
            });
        }

        for i in &infos {
            if let Some(u) = &i.unit
                && !following.contains_key(u)
            {
                let control = Arc::new(FollowControl::new());
                following.insert(u.clone(), control.clone());
                let (h, u) = (handle.clone(), u.clone());
                thread::spawn(move || follow(h, u, control));
            }
        }

        handle.update(|t: &mut Tray| {
            t.stop_on_quit = settings.stop_sync_on_quit;
            // switched off since one was found: stop offering it
            if !settings.check_updates.unwrap_or(true) {
                t.update = None;
            }
            let mut old: Vec<Acc> = std::mem::take(&mut t.accs);
            for (info, (st, resyncing, _, _)) in infos.into_iter().zip(observations) {
                let prefs = settings.prefs(&info.confdir);
                let mut a = match old.iter().position(|o| o.info.confdir == info.confdir) {
                    Some(p) => old.remove(p),
                    None => Acc::new(info.clone(), prefs.clone()),
                };
                if st.starting && !a.unit.starting {
                    a.log_phase = Phase::Unknown; // a fresh process: the old "complete" no longer applies
                }
                a.info = info;
                a.prefs = prefs;
                a.unit = st;
                a.resyncing = resyncing;
                t.accs.push(a);
            }
        });
        // A running client that has said nothing for far too long is stuck. One we manage is
        // restarted once quietly; if it gets stuck again before finishing a sync, or isn't ours
        // to restart, the account shows "Not responding" and the user is told.
        let now_awake = awake_secs();
        let test_stall = test_stall_secs();
        let silence: HashMap<String, u64> = following
            .iter()
            .map(|(u, c)| {
                let heard = c.heard.load(Ordering::Relaxed);
                (u.clone(), now_awake.saturating_sub(heard))
            })
            .collect();
        let restart: Vec<String> = handle
            .update(|t: &mut Tray| {
                let mut restart = Vec::new();
                for a in &mut t.accs {
                    let silent = a
                        .info
                        .unit
                        .as_ref()
                        .and_then(|u| silence.get(u).copied())
                        .unwrap_or(0);
                    let confdir = a.info.confdir.clone();
                    let limit =
                        || test_stall.unwrap_or_else(|| core::stall_limit(&confdir).as_secs());
                    match stall_step(a, silent, test_stall.unwrap_or(STALL_MIN_SECS), limit) {
                        StallStep::Fine => a.stalled_since = None,
                        StallStep::Still => {}
                        StallStep::Restart(unit) => {
                            a.stall_restart = Some(Local::now());
                            restart.push(unit);
                        }
                        StallStep::Report => {
                            let silent = chrono::Duration::seconds(silent as i64);
                            a.stalled_since = Some(Local::now() - silent);
                        }
                    }
                }
                restart
            })
            .unwrap_or_default();
        for unit in restart {
            if let Some(c) = following.get(&unit) {
                c.heard.store(awake_secs(), Ordering::Relaxed);
            }
            core::run_detached("systemctl", &["--user", "restart", &unit]);
        }
        let stalls: Vec<(std::path::PathBuf, DateTime<Local>)> = handle
            .update(|t: &mut Tray| {
                t.accs
                    .iter()
                    .filter_map(|a| Some((a.info.confdir.clone(), a.stalled_since?)))
                    .collect()
            })
            .unwrap_or_default();
        if had_stalls || !stalls.is_empty() {
            core::write_stalls(&stalls);
        }
        had_stalls = !stalls.is_empty();
        // tell the user when an account newly needs attention
        let phases: Vec<(String, AccountInfo, Phase, Option<String>, bool)> = handle
            .update(|t: &mut Tray| {
                t.accs
                    .iter()
                    .map(|a| {
                        (
                            a.info.key(),
                            a.info.clone(),
                            match a.status().phase {
                                // files left out at the end of a run, and nothing worse: shown, not announced
                                // (every run would say it again)
                                Phase::Error
                                    if a.files_only && !a.unit.failed && !a.unit.retrying =>
                                {
                                    Phase::UpToDate
                                }
                                phase => phase,
                            },
                            a.info.unit.clone(),
                            a.unit.retrying,
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let present_phase_keys = phases.iter().map(|(key, ..)| key.clone()).collect();
        prune_phase_history(&mut last_phase, &present_phase_keys);
        error_watch.forget_except(&present_phase_keys);
        for (key, info, phase, unit, retrying) in &phases {
            if *phase == Phase::BigDelete
                && *retrying
                && let Some(u) = unit
            {
                // each restart would stop again (and the client may notify each time); only
                // while it waits to restart, as a run that just started may have been fixed
                core::hold_for_big_delete(u);
            }
            let before = last_phase.insert(key.clone(), *phase);
            let bad = needs_attention;
            let error_news =
                error_watch.step(key, *phase, before, poll_started.elapsed(), Instant::now());
            // A big delete is told about once until a sync finishes (the log decides, so a
            // quick fix-and-repeat between two polls isn't missed); "Sync now" while it's still
            // there stops again without telling again.
            let big_delete_news = *phase == Phase::BigDelete
                && !handle
                    .update(|t: &mut Tray| {
                        let a = t.accs.iter_mut().find(|a| a.info.key() == *key)?;
                        Some(std::mem::replace(&mut a.told_big_delete, true))
                    })
                    .flatten()
                    .unwrap_or(true);
            // (a plain error is decided by error_watch: it waits out the start-up and has to last)
            let newly_bad = *phase != Phase::BigDelete
                && *phase != Phase::Error
                && before.is_some_and(|b| bad(*phase) && !bad(b));
            if big_delete_news || newly_bad || error_news {
                let big = match (phase, unit) {
                    (Phase::BigDelete, Some(u)) => core::big_delete(u),
                    _ => Default::default(),
                };
                let what = core::big_delete_what(&big);
                let words = drivedeck_core::trust::Odd::Another.words();
                let certificate = *phase == Phase::SignedOut
                    && handle.update(|t: &mut Tray| {
                        let mut all = t.accs.iter();
                        all.any(|a| a.info.key() == *key && a.last_error.as_ref() == Some(&words))
                    }) == Some(true);
                let big_delete_body = match big.here {
                    false => crate::tr!(
                        "{} were deleted on this computer, so syncing stopped before deleting them online. Click the OneDrive icon to choose what to do.",
                        what
                    ),
                    true => crate::tr!(
                        "{} are gone from the server, so syncing stopped before deleting them on this computer. Click the OneDrive icon to choose what to do.",
                        what
                    ),
                };
                let body = match phase {
                    Phase::BigDelete => big_delete_body,
                    Phase::SignedOut if certificate => words,
                    Phase::SignedOut if info.is_nextcloud() => crate::tr!(
                        "The Nextcloud server needs you to sign in again. Open the tray menu to fix it."
                    ),
                    Phase::SignedOut => crate::tr!(
                        "Microsoft needs you to sign in again. Open the tray menu to fix it."
                    ),
                    Phase::NeedsResync => crate::tr!(
                        "The sync engine needs a full resync. Open Settings to review and apply it."
                    ),
                    Phase::Stalled => crate::tr!(
                        "Syncing has stopped making progress, though it is still running. Click the OneDrive icon and choose Sync now to restart it."
                    ),
                    _ => crate::tr!("Syncing hit an error. Open the tray menu for details."),
                };
                share::notify_problem(&info.title(), &body);
            }
        }
        // tell the user about each file that newly couldn't sync (not ones from before the tray started)
        let fresh: Vec<(AccountInfo, Vec<core::Blocked>)> = handle
            .update(|t: &mut Tray| {
                t.accs
                    .iter_mut()
                    .filter(|a| !a.fresh_blocked.is_empty())
                    .map(|a| (a.info.clone(), std::mem::take(&mut a.fresh_blocked)))
                    .collect()
            })
            .unwrap_or_default();
        for (info, list) in fresh {
            share::notify_problem(&info.title(), &info.words(core::blocked_text(&list)));
        }
        // a drive that has a new place (said once, till it's back or put right)
        for (key, info, there) in &looked_moved {
            if !*there {
                told_moved.remove(key);
            } else if told_moved.insert(key.clone()) {
                share::notify(
                    &info.title(),
                    &info.words(crate::tr!(
                        "The drive with your OneDrive folder has a new location, so syncing is waiting. Open Settings to carry on there."
                    )),
                );
            }
        }
        let out_of_watches: Vec<String> = handle
            .update(|t: &mut Tray| {
                t.accs
                    .iter_mut()
                    .filter_map(|a| {
                        std::mem::take(&mut a.fresh_watch_limit).then(|| a.info.title())
                    })
                    .collect()
            })
            .unwrap_or_default();
        for title in out_of_watches {
            share::notify(
                &title,
                &crate::tr!(
                    "Linux's limit on folders watched for changes ran out, so some changes on this computer won't sync right away. Open Settings to raise it."
                ),
            );
        }
        // after an update, hand over to the new version (once the new file has stayed put for a
        // whole round, so we don't catch an install half-way)
        // (nor while this very process is still at it: its last word would be lost)
        if core::program_file_replaced() && !crate::update::installing() {
            if replaced_seen {
                restart_into_new_version();
            }
            replaced_seen = true;
        } else {
            replaced_seen = false;
        }
        // pauses, schedules and stopped services change badges without any log line
        handle.update(|t: &mut Tray| publish_badges(t));
        thread::sleep(Duration::from_secs(3));
    }
}

/// The tray runs with nowhere to print (started at login or by the window), so a panic in one of
/// its threads would vanish while that part silently stops. Each one is added to
/// ~/.local/share/drivedeck/logs/tray-errors.log (kept small) for bug reports.
fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        let file = core::data_home()
            .join(core::APP_ID)
            .join("logs/tray-errors.log");
        if let Some(dir) = file.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if fs::metadata(&file).is_ok_and(|m| m.len() > 256 * 1024) {
            let _ = fs::rename(&file, file.with_extension("log.old"));
        }
        let thread = thread::current().name().unwrap_or("unnamed").to_string();
        let line = format!(
            "{} {} (thread {thread}): {info}\n{}\n",
            Local::now().format("%Y-%m-%d %H:%M:%S"),
            env!("CARGO_PKG_VERSION"),
            std::backtrace::Backtrace::force_capture()
        );
        if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&file) {
            use std::io::Write;
            let _ = f.write_all(line.as_bytes());
        }
    }));
}

static UPDATE_CHECK_FAILED: AtomicBool = AtomicBool::new(false);

/// Warns once when an account's storage is nearly full (90%) and again when it's full, as the
/// Windows app does. Full storage stops uploads.
fn check_storage() {
    let settings = AppSettings::load();
    for info in core::discover(&settings) {
        if !info.signed_in {
            continue;
        }
        let Ok(q) = crate::service::Online::of(&info).and_then(|o| o.quota()) else {
            continue;
        };
        let warned = settings.prefs(&info.confdir).quota_warned;
        let Some(level) = core::quota_warning(q.used, q.total, warned) else {
            continue;
        };
        let _ = AppSettings::update(|s| s.prefs_mut(&info.confdir).quota_warned = level);
        let amount = format!(
            "{} of {}",
            crate::graph::human_size(q.used),
            crate::graph::human_size(q.total)
        );
        let body = match level {
            100 => crate::tr!(
                "{} is full ({}). New and changed files won't upload until you free up space or get more storage.",
                info.name,
                amount
            ),
            90 => crate::tr!(
                "{} is almost full ({}). Free up space or get more storage before uploads stop.",
                info.name,
                amount
            ),
            _ => continue,
        };
        if level == 100 {
            share::notify_problem(&info.title(), &body);
        } else {
            share::notify(&info.title(), &body);
        }
    }
}

/// Looks for a newer version; shows it in the menu, and tells the user once per version.
fn check_for_update(handle: &ksni::blocking::Handle<Tray>) {
    check_for_client_update();
    crate::photos::tell_once();
    let latest = match crate::update::latest_version() {
        Ok(Some(v)) => v,
        // nothing to offer: forget any version offered before, and look again tomorrow
        Ok(None) => {
            crate::update::clear_hint();
            handle.update(|t: &mut Tray| t.update = None);
            return;
        }
        Err(()) => {
            UPDATE_CHECK_FAILED.store(true, Ordering::Relaxed);
            return;
        }
    };
    if !crate::update::is_newer(&latest, env!("CARGO_PKG_VERSION")) {
        crate::update::clear_hint();
        handle.update(|t: &mut Tray| t.update = None);
        return;
    }
    let v = latest;
    handle.update(|t: &mut Tray| t.update = Some(v.clone()));
    let mut notify = false;
    let _ = AppSettings::update(|s| {
        if s.update_notified.as_deref() != Some(v.as_str()) {
            s.update_notified = Some(v.clone());
            notify = true;
        }
    });
    if notify {
        share::notify(
            &crate::tr!("OneDrive: a new version is out"),
            &crate::tr!(
                "Version {} of this app is available. Click the OneDrive tray icon (or right-click it) and choose Update.",
                v
            ),
        );
    }
}

/// Tells once per release when the OneDrive Client for Linux has a newer version out.
fn check_for_client_update() {
    let Some((installed, latest)) = crate::update::client_news() else {
        return;
    };
    let mut notify = false;
    let _ = AppSettings::update(|s| {
        if s.client_update_notified.as_deref() != Some(latest.as_str()) {
            s.client_update_notified = Some(latest.clone());
            notify = true;
        }
    });
    if !notify {
        return;
    }
    share::notify(
        &crate::tr!("OneDrive: the sync engine has an update"),
        &crate::tr!(
            "Version {} of the OneDrive Client for Linux is out (you have {}). Open Settings to update it.",
            latest,
            installed
        ),
    );
}

/// Set on the tray we start after an update, so it waits for this one to leave.
pub const RESTART_ENV: &str = "DRIVEDECK_TRAY_RESTART";

fn restart_into_new_version() {
    let started = Command::new(core::self_command())
        .arg("--tray")
        .env(RESTART_ENV, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if started.is_ok() {
        std::process::exit(0);
    }
}

pub fn run() {
    // if an interrupted preview can't be put right, keep the tray (so the user still sees what's
    // going on) but start nothing: recovery keeps that account marked busy meanwhile
    let recovered = crate::ui::recover_interrupted_preview();
    if let Err(e) = &recovered {
        share::notify_problem(
            &crate::tr!("Preview recovery needs attention"),
            &crate::tr!(
                "Sync services weren't started because preview settings couldn't be put back: {}",
                e
            ),
        );
    }
    // an AppImage update doesn't touch the Dolphin actions it once added for this user
    share::refresh_service_menu();
    share::refresh_user_icons();
    // answers KRunner's searches while the user has that switched on
    crate::runner::start();
    crate::gnomesearch::start();
    core::repair_managed_units();
    if recovered.is_ok() {
        core::start_idle_units(&AppSettings::load());
    }
    // At login we can start before the panel is ready, and on GNOME there may be no tray at
    // all. Keep running either way: the icon appears whenever a tray shows up, and schedules
    // and pauses are enforced meanwhile.
    let handle = match (Tray {
        accs: Vec::new(),
        client_problem: None,
        stop_on_quit: AppSettings::load().stop_sync_on_quit,
        update: None,
    })
    .assume_sni_available(true)
    .spawn()
    {
        Ok(h) => h,
        Err(e) => {
            eprintln!("Couldn't start the tray icon service ({e}).");
            std::process::exit(1);
        }
    };
    crate::badges::serve();
    crate::syncstatus::serve();
    crate::badges::install_user_files();
    log_panics();
    let h = handle.clone();
    thread::spawn(move || poll(h));
    loop {
        thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation() -> AccountObservation {
        AccountObservation {
            enabled: true,
            signed_in: true,
            drive_present: true,
            drive_guarded: true,
            sync_allowed: true,
            retry_start_due: true,
            retry_drive_due: true,
            drive_stop: DriveStop::Drive,
            ..AccountObservation::default()
        }
    }

    fn action(
        drive: DriveAction,
        schedule: ScheduleAction,
        clear_expired_pause: bool,
    ) -> TrayAction {
        TrayAction {
            drive,
            schedule,
            clear_expired_pause,
        }
    }

    #[test]
    fn pending_systemd_start_jobs_keep_their_account_busy() {
        let jobs = "JOB UNIT                       TYPE  STATE\n\
                    12  onedrive-work.service     start waiting\n\
                    13  network-online.target     start running\n";
        assert!(start_job_pending(jobs, "onedrive-work.service"));
        assert!(!start_job_pending(jobs, "onedrive-other.service"));
        assert!(!start_job_pending("", "onedrive-work.service"));
    }

    #[test]
    fn per_account_tray_decisions_cover_rules_and_combinations() {
        use DriveAction as D;
        use ScheduleAction as S;
        let mut cases = Vec::new();
        macro_rules! row {
            ($name:literal, $want:expr $(, $field:ident = $value:expr)* $(,)?) => {{
                #[allow(unused_mut)]
                let mut input = observation();
                $(input.$field = $value;)*
                cases.push(($name, input, $want));
            }};
        }

        row!("idle unmanaged", action(D::None, S::None, false));
        row!(
            "disabled unit",
            action(D::None, S::None, false),
            enabled = false
        );
        row!(
            "disabled and missing drive",
            action(D::None, S::None, false),
            enabled = false,
            drive_present = false
        );
        row!(
            "drive goes missing",
            action(D::SetHold, S::None, false),
            drive_present = false
        );
        row!(
            "drive remains missing",
            action(D::None, S::None, false),
            drive_present = false,
            drive_held = true
        );
        row!(
            "replugged drive starts",
            action(D::Start, S::None, false),
            drive_held = true
        );
        row!(
            "drive start is throttled",
            action(D::None, S::None, false),
            drive_held = true,
            retry_drive_due = false
        );
        row!(
            "busy prevents drive start",
            action(D::None, S::None, false),
            drive_held = true,
            busy = true
        );
        row!(
            "preview prevents drive start",
            action(D::None, S::None, false),
            drive_held = true,
            preview_in_progress = true
        );
        row!(
            "resync prevents drive start",
            action(D::None, S::None, false),
            drive_held = true,
            resync_active = true
        );
        row!(
            "big-delete hold prevents drive start",
            action(D::None, S::None, false),
            drive_held = true,
            unit_held = true
        );
        row!(
            "pause prevents drive start",
            action(D::None, S::None, false),
            drive_held = true,
            sync_allowed = false
        );
        row!(
            "active clears drive hold, also just before a schedule stops it",
            action(D::ClearHold, S::None, false),
            drive_held = true,
            active = true,
            schedule_managed = true,
            sync_allowed = false,
            drive_stop = DriveStop::User
        );
        row!(
            "active clears drive hold",
            action(D::ClearHold, S::None, false),
            drive_held = true,
            active = true
        );
        row!(
            "signed-out clears drive hold",
            action(D::ClearHold, S::None, false),
            drive_held = true,
            signed_in = false
        );
        row!(
            "failed after attempt clears drive hold",
            action(D::ClearHold, S::None, false),
            drive_held = true,
            failed = true,
            failed_since_drive_start = true
        );
        row!(
            "user stop stays held",
            action(D::None, S::None, false),
            drive_held = true,
            drive_stop = DriveStop::User
        );
        row!(
            "unknown stop stays held",
            action(D::None, S::None, false),
            drive_held = true,
            drive_stop = DriveStop::Unknown
        );
        row!(
            "a held sync that's on no removable drive any more is started",
            action(D::Start, S::None, false),
            drive_held = true,
            drive_guarded = false,
            drive_stop = DriveStop::Unknown
        );
        row!(
            "and its hold goes once it runs",
            action(D::ClearHold, S::None, false),
            drive_held = true,
            drive_guarded = false,
            active = true
        );
        row!(
            "or when a schedule has it",
            action(D::ClearHold, S::None, false),
            drive_held = true,
            drive_guarded = false,
            schedule_managed = true,
            sync_allowed = false
        );
        row!(
            "but not while it only may not run now",
            action(D::None, S::None, false),
            drive_held = true,
            drive_guarded = false,
            sync_allowed = false
        );
        row!(
            "allowed schedule starts",
            action(D::None, S::Start, false),
            schedule_managed = true
        );
        row!(
            "schedule retry is throttled",
            action(D::None, S::None, false),
            schedule_managed = true,
            retry_start_due = false
        );
        row!(
            "failed unit is not schedule-started",
            action(D::None, S::None, false),
            schedule_managed = true,
            failed = true
        );
        row!(
            "unscheduled unit stays stopped",
            action(D::None, S::None, false),
            schedule_managed = false
        );
        row!(
            "pause makes schedule managed",
            action(D::None, S::Start, false),
            pause_configured = true
        );
        row!(
            "expired pause clears and starts",
            action(D::None, S::Start, true),
            pause_configured = true,
            pause_expired = true
        );
        row!(
            "expired pause clears while retry waits",
            action(D::None, S::None, true),
            pause_configured = true,
            pause_expired = true,
            retry_start_due = false
        );
        row!(
            "paused active unit stops",
            action(
                D::None,
                S::Stop {
                    set_device_hold: false
                },
                false
            ),
            schedule_managed = true,
            active = true,
            sync_allowed = false
        );
        row!(
            "inactive paused unit stays stopped",
            action(D::None, S::None, false),
            schedule_managed = true,
            sync_allowed = false
        );
        row!(
            "network hold remembers stop",
            action(
                D::None,
                S::Stop {
                    set_device_hold: true
                },
                false
            ),
            global_hold = true,
            schedule_managed = true,
            active = true,
            sync_allowed = false
        );
        row!(
            "existing device hold is not duplicated",
            action(
                D::None,
                S::Stop {
                    set_device_hold: false
                },
                false
            ),
            global_hold = true,
            device_held = true,
            active = true,
            sync_allowed = false
        );
        row!(
            "device hold clears when allowed",
            action(D::None, S::ClearDeviceHold, false),
            device_held = true,
            active = true
        );
        row!(
            "network hold retains device hold",
            action(D::None, S::None, false),
            global_hold = true,
            device_held = true,
            active = true
        );
        row!(
            "failed device hold clears",
            action(D::None, S::ClearFailedDeviceHold, false),
            device_held = true,
            failed = true
        );
        row!(
            "network hold retains failed device hold",
            action(D::None, S::None, false),
            global_hold = true,
            device_held = true,
            failed = true
        );
        row!(
            "drive absence blocks schedule",
            action(D::SetHold, S::None, false),
            drive_present = false,
            schedule_managed = true
        );
        row!(
            "busy blocks schedule",
            action(D::None, S::None, false),
            schedule_managed = true,
            busy = true
        );
        row!(
            "preview blocks schedule",
            action(D::None, S::None, false),
            schedule_managed = true,
            preview_in_progress = true
        );
        row!(
            "resync blocks schedule",
            action(D::None, S::None, false),
            schedule_managed = true,
            resync_active = true
        );
        row!(
            "unit hold blocks schedule",
            action(D::None, S::None, false),
            schedule_managed = true,
            unit_held = true
        );
        row!(
            "unsigned account blocks schedule",
            action(D::None, S::None, false),
            schedule_managed = true,
            signed_in = false
        );
        row!(
            "a stop since the drive is back: the schedule has it again from the next round",
            action(D::ClearHold, S::None, false),
            drive_held = true,
            drive_stop = DriveStop::User,
            schedule_managed = true
        );
        row!(
            "user stop remains blocked while active",
            action(D::ClearHold, S::None, false),
            drive_held = true,
            drive_stop = DriveStop::User,
            schedule_managed = true,
            active = true
        );
        row!(
            "drive and schedule starts both remain ordered",
            action(D::Start, S::Start, false),
            drive_held = true,
            schedule_managed = true
        );
        row!(
            "client repair starts idle unit",
            action(D::None, S::Start, false),
            client_repaired = true
        );
        row!(
            "client repair starts failed idle unit",
            action(D::None, S::Start, false),
            client_repaired = true,
            failed = true
        );
        row!(
            "client repair respects pause",
            action(D::None, S::None, false),
            client_repaired = true,
            sync_allowed = false
        );
        row!(
            "client repair respects user stop",
            action(D::None, S::None, false),
            client_repaired = true,
            drive_held = true,
            drive_stop = DriveStop::User
        );

        assert!(cases.len() >= 30);
        for (name, input, expected) in cases {
            assert_eq!(decide(&input), expected, "{name}");
        }
    }

    #[test]
    fn a_drive_back_between_two_rounds_is_noticed() {
        let unit = "onedrive-work.service";
        let state = |active, stopped| core::UnitState {
            active,
            stop_began_monotonic: Some(stopped),
            ..Default::default()
        };
        let mut seen = HashMap::new();
        // running on a drive mounted at 10; then stopped at 20 and the drive mounted again at 21
        assert!(!drive_blinked(
            &mut seen,
            unit,
            &state(true, 0),
            Some(10),
            true
        ));
        let stopping = core::UnitState {
            deactivating: true,
            ..state(false, 0)
        };
        assert!(!drive_blinked(&mut seen, unit, &stopping, Some(10), true));
        assert!(drive_blinked(
            &mut seen,
            unit,
            &state(false, 20),
            Some(21),
            true
        ));
        let mut input = observation();
        input.drive_blinked = true;
        assert_eq!(decide(&input).drive, DriveAction::SetHold);
        // (signed out: it couldn't start, so there's nothing to hold, however often it's looked at)
        input.signed_in = false;
        assert_eq!(decide(&input).drive, DriveAction::None);
        input.signed_in = true;
        (input.drive_held, input.drive_stop) = (true, DriveStop::Drive);
        assert_eq!(decide(&input).drive, DriveAction::Start, "next round");
        // running again: nothing left to notice
        assert!(!drive_blinked(
            &mut seen,
            unit,
            &state(true, 20),
            Some(21),
            true
        ));
        // (just unplugged: the mount still says when it was made)
        let mut gone = HashMap::from([(unit.to_string(), 10)]);
        assert!(!drive_blinked(
            &mut gone,
            unit,
            &state(false, 20),
            Some(10),
            false
        ));
        assert!(drive_blinked(
            &mut gone,
            unit,
            &state(false, 20),
            Some(21),
            true
        ));
        // stopped by the user with the drive in place, and the drive replugged after that: stays stopped
        assert!(!drive_blinked(
            &mut seen,
            unit,
            &state(false, 30),
            Some(21),
            true
        ));
        assert!(!drive_blinked(
            &mut seen,
            unit,
            &state(false, 30),
            Some(40),
            true
        ));
        // never seen running, failed, or stopped after the drive was back
        assert!(!drive_blinked(
            &mut HashMap::new(),
            unit,
            &state(false, 20),
            Some(21),
            true
        ));
        let failed = core::UnitState {
            failed: true,
            ..state(false, 20)
        };
        for st in [failed, state(false, 25)] {
            let mut seen = HashMap::from([(unit.to_string(), 10)]);
            assert!(!drive_blinked(&mut seen, unit, &st, Some(21), true));
        }
    }

    #[test]
    fn drive_replug_compares_systemd_mount_and_service_timestamps() {
        let mut input = observation();
        input.drive_held = true;
        input.drive_stop = drive_stop_from_timestamps(Some(10), Some(20));
        assert_eq!(
            decide(&input).drive,
            DriveAction::Start,
            "a BindsTo stop before mount activation is restarted"
        );
        input.drive_stop = drive_stop_from_timestamps(Some(20), Some(10));
        assert_eq!(
            decide(&input).drive,
            DriveAction::None,
            "a user stop after mount activation remains held"
        );
        assert_eq!(
            drive_stop_from_timestamps(Some(10), Some(10)),
            DriveStop::Unknown,
            "equal or unavailable stamps cannot safely establish a drive stop"
        );
    }

    fn acc() -> Acc {
        Acc::new(
            AccountInfo {
                name: "Work".into(),
                confdir: "/c".into(),
                unit: Some("onedrive-work".into()),
                managed: true,
                sync_dir: "/s".into(),
                drive_id: None,
                kind: "business".into(),
                signed_in: true,
            },
            AccountPrefs::default(),
        )
    }

    #[test]
    fn no_network_after_waking_waits_quietly_then_carries_on() {
        // issue #5: the lines the client logs when it wakes before the network does, then gets through
        let mut a = acc();
        running(&mut a);
        let now = Local::now();
        for line in [
            "Cannot connect to the Microsoft OneDrive Service - Network Connection Issue: Could not resolve hostname on handle 7F5420052920",
            "ERROR: Microsoft OneDrive API returned an error with the following message:",
            "  Error Message:       Could not resolve hostname on handle 7F5420052920",
            "Microsoft OneDrive service is not reachable at this time. Will re-try on next sync attempt.",
        ] {
            apply_one(&mut a, now, core::parse_log(line).expect(line));
        }
        assert_eq!(a.status().phase, Phase::Offline);
        assert!(
            !needs_attention(Phase::Offline),
            "no \"Syncing hit an error\" for it"
        );
        assert_eq!(Phase::Offline.icon(), "drivedeck-off-symbolic");
        assert!(
            a.last_error
                .as_deref()
                .unwrap_or("")
                .contains("Could not resolve hostname")
        );
        // through again: syncing, the reason gone; then the run finishes as usual
        apply_one(
            &mut a,
            now,
            core::parse_log("Successfully reached the Microsoft OneDrive Service").unwrap(),
        );
        assert_eq!(a.status().phase, Phase::Syncing);
        assert_eq!(a.last_error, None);
        apply_one(&mut a, now, LogEvent::Complete);
        assert_eq!(a.status().phase, Phase::UpToDate);
        // a real error is still an error, and reaching Microsoft doesn't clear it
        apply_one(
            &mut a,
            now,
            core::parse_log("  Error Message:       Something else went wrong").unwrap(),
        );
        apply_one(&mut a, now, LogEvent::Reachable);
        assert_eq!(a.status().phase, Phase::Error);
    }

    #[test]
    fn a_signal_from_microsoft_ends_the_waiting() {
        // the Surface, 2026-12-23: awake before its Wi-Fi, back by itself 20 s later, and "Waiting for the network" stayed
        let offline = [
            "Cannot connect to the Microsoft OneDrive Service - Network Connection Issue: Could not resolve hostname on handle FFFF580BA300",
            "ERROR: Microsoft OneDrive API returned an error with the following message:",
            "  Error Message:       Could not resolve hostname on handle FFFF580BA300",
        ];
        let signal = "Received 1 signal(s) from WebSocket handler (2026-Dec-23 11:39:00)";
        let mut a = acc();
        running(&mut a);
        let now = Local::now();
        let say = |a: &mut Acc, line: &str| {
            apply_one(a, now, core::parse_log(line).expect(line));
        };
        for line in offline {
            say(&mut a, line);
        }
        assert_eq!(a.status().phase, Phase::Offline);
        say(&mut a, signal);
        assert_eq!(a.status().phase, Phase::UpToDate);
        assert_eq!(a.last_error, None);
        // not through after all: waiting again
        for line in offline {
            say(&mut a, line);
        }
        assert_eq!(a.status().phase, Phase::Offline);
        // it changes nothing else: not a real error, nor a sync that's going on
        say(&mut a, "  Error Message:       Something else went wrong");
        say(&mut a, signal);
        assert_eq!(a.status().phase, Phase::Error);
        a.log_phase = Phase::Syncing;
        say(&mut a, signal);
        assert_eq!(a.log_phase, Phase::Syncing);
    }

    #[test]
    fn the_tray_icon_waits_for_the_network_too() {
        use Phase::*;
        assert_eq!(overall_of(&[Offline], false), Offline);
        assert_eq!(overall_of(&[Offline, UpToDate], false), Offline);
        assert_eq!(overall_of(&[Offline, Syncing], false), Syncing);
        assert_eq!(overall_of(&[Offline, Error], false), Error);
        assert_eq!(overall_of(&[Offline, Paused], false), Offline);
        assert_eq!(overall_of(&[UpToDate], false), UpToDate);
        assert_eq!(overall_of(&[Offline], true), Error);
    }

    fn running(a: &mut Acc) {
        a.unit.exists = true;
        a.unit.active = true;
        a.unit.enabled = true;
        a.log_phase = Phase::UpToDate;
    }

    #[test]
    fn a_quiet_client_is_restarted_once_then_reported() {
        let mut a = acc();
        running(&mut a);
        let hour = 3600;
        // quiet, but not for long enough
        assert_eq!(
            stall_step(&a, 10 * 60, STALL_MIN_SECS, || 1800),
            StallStep::Fine
        );
        assert_eq!(
            stall_step(&a, hour, STALL_MIN_SECS, || 2 * hour),
            StallStep::Fine
        );
        // stuck: ours, so restarted first
        assert_eq!(
            stall_step(&a, hour, STALL_MIN_SECS, || 1800),
            StallStep::Restart("onedrive-work".into())
        );
        a.stall_restart = Some(Local::now());
        // stuck again with no sync completed since: report, then stay reported
        assert_eq!(
            stall_step(&a, hour, STALL_MIN_SECS, || 1800),
            StallStep::Report
        );
        a.stalled_since = Some(Local::now());
        assert_eq!(a.status().phase, Phase::Stalled);
        assert_eq!(
            stall_step(&a, hour, STALL_MIN_SECS, || 1800),
            StallStep::Still
        );
        // a sync completed after the restart: next time, restart again
        a.stalled_since = None;
        a.last_complete = Some(Local::now() + chrono::Duration::seconds(1));
        assert!(matches!(
            stall_step(&a, hour, STALL_MIN_SECS, || 1800),
            StallStep::Restart(_)
        ));
        // talking again clears it
        assert_eq!(stall_step(&a, 5, STALL_MIN_SECS, || 1800), StallStep::Fine);
    }

    #[test]
    fn only_a_running_client_that_claims_all_is_well_can_be_stuck() {
        let hour = 3600;
        let mut a = acc();
        running(&mut a);
        a.info.managed = false;
        // a service someone else set up is never restarted for them
        assert_eq!(
            stall_step(&a, hour, STALL_MIN_SECS, || 1800),
            StallStep::Report
        );
        // a known problem, a stop or a restart in progress already says more
        a.log_phase = Phase::Error;
        assert_eq!(
            stall_step(&a, hour, STALL_MIN_SECS, || 1800),
            StallStep::Fine
        );
        a.log_phase = Phase::UpToDate;
        a.unit.active = false;
        assert_eq!(
            stall_step(&a, hour, STALL_MIN_SECS, || 1800),
            StallStep::Fine
        );
        a.unit.active = true;
        a.unit.starting = true;
        assert_eq!(
            stall_step(&a, hour, STALL_MIN_SECS, || 1800),
            StallStep::Fine
        );
        // the limit is only read once the silence is long enough to matter
        a.unit.starting = false;
        assert_eq!(
            stall_step(&a, 60, STALL_MIN_SECS, || panic!(
                "read the config too early"
            )),
            StallStep::Fine
        );
    }

    fn blocked(path: &str, reason: core::BlockReason) -> LogEvent {
        LogEvent::Blocked {
            path: path.into(),
            reason,
        }
    }

    #[test]
    fn follower_tracks_transfer_changes_without_repeating_percent_updates() {
        let mut moving = HashSet::new();
        let progress = |done| LogEvent::Progress {
            up: true,
            path: "large.zip".into(),
            percent: 40,
            eta: None,
            done,
        };
        assert!(track_follower_event(&mut moving, &progress(false)));
        assert!(!track_follower_event(&mut moving, &progress(false)));
        assert!(moving.contains("large.zip"));
        assert!(track_follower_event(&mut moving, &progress(true)));
        assert!(moving.is_empty());
    }

    #[test]
    fn removed_quiet_followers_are_cancelled_then_pruned() {
        let control = Arc::new(FollowControl::new());
        let mut following = HashMap::from([("onedrive-a.service".into(), control.clone())]);
        prune_followers(&mut following, &HashSet::new());
        assert!(control.stop.load(Ordering::Acquire));
        assert!(following.contains_key("onedrive-a.service"));

        control.done.store(true, Ordering::Release);
        prune_followers(&mut following, &HashSet::new());
        assert!(following.is_empty());
    }

    #[test]
    fn removed_accounts_drop_phase_history() {
        let mut history = HashMap::from([
            ("account-a".into(), Phase::Error),
            ("account-b".into(), Phase::UpToDate),
        ]);
        prune_phase_history(&mut history, &HashSet::from(["account-b".into()]));
        assert_eq!(
            history,
            HashMap::from([("account-b".into(), Phase::UpToDate)])
        );
    }

    /// Steps an ErrorWatch the way the tray's poll does: one phase per 3 s, from `start` (the tray's age at the first poll).
    fn watch(phases: &[Phase], start: u64) -> Vec<(u64, usize)> {
        let t0 = Instant::now();
        let mut w = ErrorWatch::default();
        let mut before = None;
        let mut told = Vec::new();
        for (i, p) in phases.iter().enumerate() {
            let age = start + 3 * i as u64;
            if w.step(
                "a",
                *p,
                before,
                Duration::from_secs(age),
                t0 + Duration::from_secs(3 * i as u64),
            ) {
                told.push((age, i));
            }
            before = Some(*p);
        }
        told
    }

    fn run_of(p: Phase, n: usize) -> Vec<Phase> {
        vec![p; n]
    }

    #[test]
    fn a_login_error_that_clears_is_never_announced() {
        // up to date, then a network error for 40 s (the computer is still coming up), then fine again
        let mut ph = run_of(Phase::UpToDate, 2);
        ph.extend(run_of(Phase::Error, 13));
        ph.extend(run_of(Phase::Syncing, 5));
        assert!(watch(&ph, 6).is_empty());
    }

    #[test]
    fn an_error_that_lasts_is_announced_once_after_the_quiet_start() {
        // the error begins 9 s after the tray starts and never clears
        let mut ph = run_of(Phase::Syncing, 3);
        ph.extend(run_of(Phase::Error, 200));
        let told = watch(&ph, 0);
        assert_eq!(told.len(), 1, "once: {told:?}");
        // not before the tray has run 150 s, and it had lasted long enough by then
        assert!(told[0].0 >= 150 && told[0].0 < 156, "{told:?}");
    }

    #[test]
    fn a_later_error_waits_only_for_it_to_last() {
        // the tray has been up for an hour: an error is announced once it has lasted 45 s, not at once
        let mut ph = run_of(Phase::UpToDate, 2);
        ph.extend(run_of(Phase::Error, 30));
        let told = watch(&ph, 3600);
        assert_eq!(told.len(), 1);
        assert!(
            told[0].0 - (3600 + 6) >= 45 && told[0].0 - (3600 + 6) < 48,
            "{told:?}"
        );
    }

    #[test]
    fn each_new_error_is_announced_again() {
        // new: after it had been gone for 45 s or more
        let mut ph = run_of(Phase::UpToDate, 1);
        ph.extend(run_of(Phase::Error, 30));
        ph.extend(run_of(Phase::UpToDate, 16));
        ph.extend(run_of(Phase::Error, 30));
        assert_eq!(watch(&ph, 3600).len(), 2);
    }

    #[test]
    fn an_error_that_keeps_coming_back_is_announced_once() {
        // review: error, one poll of syncing, error again... it never lasted 45 s in one stretch, so it was never told
        let mut ph = run_of(Phase::UpToDate, 2);
        for _ in 0..10 {
            ph.extend(run_of(Phase::Error, 10));
            ph.push(Phase::Syncing);
        }
        let told = watch(&ph, 3600);
        assert_eq!(told.len(), 1, "{told:?}");
        // review: two blips of one poll each, 41 s apart, are not an error that lasted
        let mut ph = run_of(Phase::UpToDate, 2);
        ph.push(Phase::Error);
        ph.extend(run_of(Phase::UpToDate, 13));
        ph.push(Phase::Error);
        ph.extend(run_of(Phase::UpToDate, 5));
        assert!(watch(&ph, 3600).is_empty());
        // a short gap is still the same error: not told twice
        let mut ph = run_of(Phase::UpToDate, 1);
        ph.extend(run_of(Phase::Error, 30));
        ph.extend(run_of(Phase::UpToDate, 3));
        ph.extend(run_of(Phase::Error, 30));
        assert_eq!(watch(&ph, 3600).len(), 1);
    }

    #[test]
    fn an_error_already_there_at_the_start_is_not_news() {
        // as before: what was already wrong when the tray started (or when we first looked) is shown, not announced
        assert!(watch(&run_of(Phase::Error, 200), 0).is_empty());
        let mut ph = run_of(Phase::NeedsResync, 2);
        ph.extend(run_of(Phase::Error, 100));
        assert!(watch(&ph, 3600).is_empty());
    }

    #[test]
    fn other_problems_are_not_held_back_by_the_error_watch() {
        // they are announced by the tray as before (the watch never says yes for them)
        for p in [
            Phase::SignedOut,
            Phase::NeedsResync,
            Phase::BigDelete,
            Phase::Stalled,
        ] {
            let mut ph = run_of(Phase::UpToDate, 2);
            ph.extend(run_of(p, 100));
            assert!(watch(&ph, 3600).is_empty(), "{p:?}");
        }
    }

    #[test]
    fn removed_accounts_drop_error_history() {
        let t0 = Instant::now();
        let mut w = ErrorWatch::default();
        w.step("a", Phase::Error, Some(Phase::UpToDate), Duration::ZERO, t0);
        w.step("b", Phase::Error, Some(Phase::UpToDate), Duration::ZERO, t0);
        w.forget_except(&HashSet::from(["b".to_string()]));
        assert!(!w.errors.contains_key("a") && w.errors.contains_key("b"));
    }

    #[test]
    fn files_left_out_are_not_an_error_to_announce() {
        let mut a = acc();
        let now = Local::now();
        apply_one(&mut a, now, LogEvent::Partial);
        assert!(a.files_only && a.log_phase == Phase::Error);
        // the next run starts clean, whatever comes of it
        apply_one(&mut a, now, LogEvent::Syncing);
        assert!(!a.files_only);
        apply_one(&mut a, now, LogEvent::Partial);
        apply_one(&mut a, now, LogEvent::Complete);
        assert!(!a.files_only && a.last_error.is_none());
        // an error in the run is told as before, in its own words
        apply_one(&mut a, now, LogEvent::Syncing);
        apply_one(&mut a, now, LogEvent::Error("disk".into()));
        apply_one(&mut a, now, LogEvent::Partial);
        assert!(!a.files_only && a.log_phase == Phase::Error);
        assert_eq!(a.last_error.as_deref(), Some("disk"));
    }

    #[test]
    fn big_delete_phase() {
        let mut a = acc();
        let now = tray_started();
        apply_one(&mut a, now, LogEvent::Syncing);
        apply_one(&mut a, now, LogEvent::BigDelete);
        assert_eq!(a.log_phase, Phase::BigDelete);
        // a new run: no longer known until it says
        apply_one(&mut a, now, LogEvent::ClientStart);
        assert_eq!(a.log_phase, Phase::Unknown);
        // a client start doesn't touch other phases
        apply_one(&mut a, now, LogEvent::Complete);
        apply_one(&mut a, now, LogEvent::ClientStart);
        assert_eq!(a.log_phase, Phase::UpToDate);
    }

    #[test]
    fn blocked_notifications() {
        use crate::core::BlockReason::*;
        let mut a = acc();
        let old = tray_started() - chrono::Duration::hours(1);
        let now = tray_started() + chrono::Duration::seconds(5);
        // from before the tray started: listed, not announced
        apply_one(&mut a, old, blocked("old.docx", Locked));
        assert_eq!(a.blocked.len(), 1);
        assert!(a.fresh_blocked.is_empty());
        // new: announced once
        apply_one(&mut a, now, blocked("a.docx", Locked));
        assert_eq!(a.fresh_blocked.len(), 1);
        a.fresh_blocked.clear();
        // the client restarts and reports it again: still listed, not announced again
        apply_one(&mut a, now, LogEvent::ClientStart);
        assert!(a.blocked.is_empty());
        apply_one(&mut a, now, blocked("a.docx", Locked));
        assert_eq!(a.blocked.len(), 1);
        assert!(a.fresh_blocked.is_empty());
        // view-only files never notify
        apply_one(&mut a, now, blocked("v.pdf", NoDownload));
        assert!(a.fresh_blocked.is_empty());
        // an editor that autosaves locks it, uploads it and locks it again every minute: not news each time
        let upload = || LogEvent::File {
            kind: "↑",
            path: "a.docx".into(),
        };
        for minute in 1..=29 {
            let t = now + chrono::Duration::minutes(minute);
            apply_one(&mut a, t, upload());
            apply_one(&mut a, t, blocked("a.docx", Locked));
        }
        assert!(a.fresh_blocked.is_empty(), "no repeats within half an hour");
        // review: uploads used to leave every announced file in told_blocked_when for good
        {
            let mut b = acc();
            let t0 = now + chrono::Duration::minutes(29);
            for n in 0..core::MAX_TRACKED_BLOCKED + 50 {
                let f = format!("doc-{n}.odt");
                apply_one(&mut b, t0, blocked(&f, Locked));
                apply_one(
                    &mut b,
                    t0,
                    LogEvent::File {
                        kind: "↑",
                        path: f.clone(),
                    },
                );
            }
            assert!(b.told_blocked_when.len() <= core::MAX_TRACKED_BLOCKED);
            apply_one(
                &mut b,
                t0 + chrono::Duration::hours(1),
                LogEvent::File {
                    kind: "↑",
                    path: "x".into(),
                },
            );
            assert!(
                b.told_blocked_when.is_empty(),
                "older than half an hour: dropped"
            );
        }
        // after half an hour (and an upload in between) a lock is news again, once
        let later = now + chrono::Duration::minutes(31);
        apply_one(&mut a, later, upload());
        apply_one(&mut a, later, blocked("a.docx", Locked));
        assert_eq!(a.fresh_blocked.len(), 1);
        a.fresh_blocked.clear();
        apply_one(&mut a, later, blocked("a.docx", Locked));
        assert!(a.fresh_blocked.is_empty());
    }

    #[test]
    fn several_locked_files_are_one_notification() {
        use crate::core::BlockReason::Locked;
        let mut a = acc();
        let now = tray_started() + chrono::Duration::seconds(5);
        for n in 0..4 {
            apply_one(&mut a, now, blocked(&format!("f{n}.docx"), Locked));
        }
        // they wait together in one list: the poll sends one notification for the lot
        assert_eq!(a.fresh_blocked.len(), 4);
        assert!(core::blocked_text(&a.fresh_blocked).contains("f0.docx"));
    }

    #[test]
    fn blocked_session_history_is_bounded() {
        use crate::core::BlockReason::Locked;
        let mut a = acc();
        let now = tray_started() + chrono::Duration::seconds(5);
        for n in 0..=core::MAX_TRACKED_BLOCKED {
            apply_one(&mut a, now, blocked(&format!("file-{n}"), Locked));
        }
        assert_eq!(a.blocked.len(), core::MAX_TRACKED_BLOCKED);
        assert_eq!(a.fresh_blocked.len(), core::MAX_TRACKED_BLOCKED);
        assert_eq!(a.told_blocked.len(), core::MAX_TRACKED_BLOCKED);
        assert!(!a.told_blocked.contains("file-0"));
        assert!(
            a.told_blocked
                .contains(&format!("file-{}", core::MAX_TRACKED_BLOCKED))
        );
    }
}

#[cfg(test)]
mod reader8 {
    use super::*;
    use ksni::Tray as _;

    /// They moved from OneDrive to a Nextcloud and took the OneDrive client off the computer (or an update broke it), with
    /// the old account still in the list. The Nextcloud, which syncs without it, is paused "until tomorrow morning".
    #[test]
    fn a_missing_onedrive_client_doesnt_take_the_nextclouds_buttons_away() {
        let mut a = Acc::new(
            AccountInfo {
                name: "Home".into(),
                confdir: drivedeck_core::nextcloud::dir().join("a"),
                unit: Some("drivedeck-nextcloud-home.service".into()),
                managed: true,
                sync_dir: "/s".into(),
                drive_id: None,
                kind: "nextcloud".into(),
                signed_in: true,
            },
            AccountPrefs::default(),
        );
        a.unit.enabled = true;
        a.prefs.pause_until = Local::now().timestamp() + 3600;
        let mut t = Tray {
            accs: vec![a],
            client_problem: None,
            stop_on_quit: false,
            update: None,
        };
        let works = |t: &Tray| -> Vec<String> {
            let all = t.menu().into_iter().filter_map(|m| match m {
                MenuItem::Standard(s) if s.enabled => Some(s.label),
                _ => None,
            });
            all.filter(|l| l == "Sync now" || l == "Resume syncing")
                .collect()
        };
        let fine = works(&t);
        t.client_problem = Some("The OneDrive Client for Linux isn't installed".into());
        let without = works(&t);
        println!("with the client: {fine:?}, without: {without:?}");
        assert_eq!(fine, ["Sync now", "Resume syncing"]);
        assert_eq!(without, fine);
    }
}
