//! What the whole sync is doing, for anything that shows it: the tray counts (src/syncrun.rs), and the panel
//! and desktop shells like Glaze ask over the session bus, or wait for "Changed" (at most once a second,
//! and only when something changed), so nothing has to start DriveDeck or read the log to keep up.

use std::collections::{HashMap, HashSet};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use chrono::Local;
use zbus::zvariant::Value;

use crate::core::Phase;
use crate::syncrun::{Note, Part, Tally, Whole};

pub const BUS_NAME: &str = "io.github.sweatshopking.DriveDeck.Status";
pub const OBJECT_PATH: &str = "/io/github/sweatshopking/DriveDeck/Status";
pub const INTERFACE: &str = "io.github.sweatshopking.DriveDeck.Status";

/// One account, as the tray sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    /// AccountInfo::key
    pub key: String,
    pub unit: Option<String>,
    pub phase: Phase,
    /// Its client is running
    pub running: bool,
    /// When the pause ends (Unix time); 0 for none, or one without an end
    pub paused_until: i64,
}

/// The one word for it all.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Idle,
    /// Looking for changes: nothing is moving
    #[default]
    Checking,
    /// Files are moving
    Syncing,
    Paused,
    /// Not paused, but not syncing either: stopped, switched off, or no account yet
    Off,
    /// Waiting for the network or for a drive
    Waiting,
    Failed,
}

impl State {
    fn word(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Checking => "checking",
            State::Syncing => "syncing",
            State::Paused => "paused",
            State::Off => "off",
            State::Waiting => "waiting",
            State::Failed => "failed",
        }
    }
}

/// Everything told about the sync.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Report {
    pub state: State,
    pub whole: Whole,
    /// The accounts `whole` numbers its parts by (AccountInfo::key)
    pub keys: Vec<String>,
    pub paused_until: i64,
}

impl Report {
    /// How far this account's own run has got, by AccountInfo::key.
    pub fn run_of(&self, key: &str) -> Option<&crate::syncrun::Progress> {
        let part = self.keys.iter().position(|k| k == key)?;
        self.whole.runs.get(part)?.as_ref()
    }
}

/// The accounts' phases and counts as one report.
pub fn report(
    accounts: &[Account],
    tallies: &HashMap<String, Tally>,
    client_problem: bool,
    now: i64,
) -> Report {
    let none = Tally::default();
    let parts: Vec<Part> = accounts
        .iter()
        .map(|a| Part {
            tally: a
                .unit
                .as_ref()
                .and_then(|u| tallies.get(u))
                .unwrap_or(&none),
            live: a.running
                && matches!(
                    a.phase,
                    Phase::Syncing | Phase::UpToDate | Phase::Error | Phase::Unknown
                ),
        })
        .collect();
    let whole = Whole::of(&parts, now);
    // one file's error in the middle of a run is not the end of it
    let phases: Vec<Phase> = accounts
        .iter()
        .zip(&parts)
        .map(|(a, p)| match a.phase {
            Phase::Error if p.live && p.tally.busy(now) => Phase::Syncing,
            p => p,
        })
        .collect();
    let state = match crate::tray::overall_of(&phases, client_problem) {
        Phase::Error => State::Failed,
        _ if whole.busy => State::Syncing,
        _ if whole.unsure => State::Checking,
        Phase::Syncing => State::Checking,
        Phase::Offline | Phase::NoDrive => State::Waiting,
        Phase::Off if phases.contains(&Phase::Paused) => State::Paused,
        Phase::Off => State::Off,
        _ => State::Idle,
    };
    Report {
        state,
        whole,
        keys: accounts.iter().map(|a| a.key.clone()).collect(),
        paused_until: accounts
            .iter()
            .filter(|a| a.phase == Phase::Paused && a.paused_until > now)
            .map(|a| a.paused_until)
            .min()
            .unwrap_or(0),
    }
}

/// What goes over the bus: plain values under names, so more can be added later.
fn shown(r: &Report) -> HashMap<&'static str, Value<'static>> {
    let w = &r.whole;
    HashMap::from([
        ("state", r.state.word().into()),
        ("done", w.done().into()),
        ("total", w.total().into()),
        ("failed", w.failed.into()),
        ("up", w.up.into()),
        ("down", w.down.into()),
        // -1: can't be told
        ("seconds_left", w.secs.unwrap_or(-1).into()),
        ("paused_until", r.paused_until.into()),
        // when the counted run last did something; 0 when none is known
        ("last", w.at.into()),
    ])
}

struct Shared {
    accounts: Vec<Account>,
    client_problem: bool,
    /// per service unit
    tallies: Option<HashMap<String, Tally>>,
    dirty: bool,
    /// The last report changes with the time alone
    busy: bool,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    accounts: Vec::new(),
    client_problem: false,
    tallies: None,
    dirty: false,
    busy: false,
});
static WAKE: Condvar = Condvar::new();

fn with<T>(f: impl FnOnce(&mut Shared) -> T) -> T {
    let mut s = SHARED.lock().unwrap_or_else(|e| e.into_inner());
    let out = f(&mut s);
    s.dirty = true;
    WAKE.notify_all();
    out
}

fn latest(s: &Shared) -> Report {
    let empty = HashMap::new();
    report(
        &s.accounts,
        s.tallies.as_ref().unwrap_or(&empty),
        s.client_problem,
        Local::now().timestamp(),
    )
}

/// The tray's accounts as they are now (called on every change, and every few seconds).
pub fn publish(accounts: Vec<Account>, client_problem: bool) {
    {
        // nothing new, which is nearly always: nobody has to wake up for it
        let s = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        if !s.busy && s.accounts == accounts && s.client_problem == client_problem {
            return;
        }
    }
    with(|s| {
        let units: HashSet<&String> = accounts.iter().filter_map(|a| a.unit.as_ref()).collect();
        if let Some(t) = &mut s.tallies {
            t.retain(|u, _| units.contains(u));
        }
        s.accounts = accounts;
        s.client_problem = client_problem;
    });
}

/// A unit's log is about to be read from an earlier place again: its count starts over.
pub fn restart(unit: &str) {
    with(|s| {
        s.tallies
            .get_or_insert_default()
            .insert(unit.into(), Tally::default())
    });
}

/// What the unit's log said, in order.
pub fn note(unit: &str, notes: Vec<(i64, Note)>) {
    if notes.is_empty() {
        return;
    }
    with(|s| {
        // (gone once its account is)
        if let Some(t) = s.tallies.get_or_insert_default().get_mut(unit) {
            for (at, n) in notes {
                t.note(at, n);
            }
        }
    });
}

struct Bus;

#[zbus::interface(name = "io.github.sweatshopking.DriveDeck.Status")]
impl Bus {
    /// state, done, total, failed, up, down, seconds_left, paused_until, last
    fn get(&self) -> HashMap<&'static str, Value<'static>> {
        shown(&latest(&SHARED.lock().unwrap_or_else(|e| e.into_inner())))
    }
    /// The whole report, for DriveDeck's own panel.
    fn details(&self) -> String {
        let r = latest(&SHARED.lock().unwrap_or_else(|e| e.into_inner()));
        serde_json::to_string(&r).unwrap_or_default()
    }
}

/// Puts the status on the session bus, over the connection the badges use.
pub fn serve() {
    let Some(c) = crate::badges::connection() else {
        return;
    };
    let served = c
        .object_server()
        .at(OBJECT_PATH, Bus)
        .and_then(|_| c.request_name(BUS_NAME));
    if let Err(e) = served {
        eprintln!("sync status unavailable: {e}");
        return;
    }
    std::thread::spawn(move || {
        let mut told = None;
        loop {
            let now = {
                let mut s = SHARED.lock().unwrap_or_else(|e| e.into_inner());
                while !s.dirty {
                    s = WAKE.wait(s).unwrap_or_else(|e| e.into_inner());
                }
                s.dirty = false;
                let at = Local::now().timestamp();
                let now = latest(&s);
                s.busy = now.whole.busy || s.tallies.iter().flatten().any(|(_, t)| t.expires(at));
                now
            };
            let values = shown(&now);
            if told.as_ref() != Some(&values) {
                let _ = c.emit_signal(None::<&str>, OBJECT_PATH, INTERFACE, "Changed", &(&values,));
                told = Some(values);
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}

/// The tray's report, for the panel and --status; None when no tray answers within a second (a stuck one must not
/// hold them up).
pub fn ask() -> Option<Report> {
    let (tell, told) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let text: Option<String> =
            crate::dbus::ask_session(BUS_NAME, OBJECT_PATH, INTERFACE, "Details");
        let _ = tell.send(text);
    });
    let text = told.recv_timeout(Duration::from_secs(1)).ok()??;
    serde_json::from_str(&text).ok()
}
