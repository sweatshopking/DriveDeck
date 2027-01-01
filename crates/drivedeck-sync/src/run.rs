//! The program itself: started by systemd like the OneDrive client, with the same options, it runs until it's told to
//! stop.

use crate::dav::{Dav, Speed};
use crate::engine::{End, Engine, Event, Settings};
use crate::lines;
use crate::local::Disk;
use crate::plan::{Rules, Side};
use crate::push::Push;
use crate::scope::Scope;
use crate::server::No;
use crate::store::{History, NEWER, Store};
use crate::watch::Watch;
use drivedeck_core::core::ClientConfig;
use drivedeck_core::nextcloud::Account;
use sha1::{Digest, Sha1};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// It stopped and waits for the person: starting it again wouldn't help. (Named in the unit.)
pub const WAITS: i32 = 77;
/// It wants to be started again, by the new version of itself.
pub const AGAIN: i32 = 75;
const FAILED: i32 = 1;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn say(line: &str) {
    // (a closed pipe is no reason to stop syncing)
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

#[derive(Debug, Default)]
struct Args {
    confdir: PathBuf,
    monitor: bool,
    dry: bool,
    resync: bool,
    force: bool,
    show: bool,
}

fn args(all: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = all.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--confdir" => a.confdir = it.next().ok_or("--confdir needs a folder")?.into(),
            "--monitor" => a.monitor = true,
            "--sync" | "--synchronize" => a.monitor = false,
            "--dry-run" => a.dry = true,
            "--resync" => a.resync = true,
            "--force" => a.force = true,
            "--display-config" => a.show = true,
            "--resync-auth" | "--verbose" => {}
            x => match x.strip_prefix("--confdir=") {
                Some(d) => a.confdir = d.into(),
                None => return Err(format!("unknown option {x}")),
            },
        }
    }
    match a.confdir.as_os_str().is_empty() {
        true => Err("--confdir is missing".into()),
        false => Ok(a),
    }
}

fn number(cfg: &ClientConfig, key: &str) -> Option<u64> {
    cfg.get(key)?.trim().parse().ok()
}

/// Two names that differ only in capital letters are one on this drive.
pub(crate) fn one_case(root: &Path) -> bool {
    let (a, b) = (
        format!("{}Aa", crate::scope::PART),
        format!("{}aA", crate::scope::PART),
    );
    let _ = std::fs::remove_file(root.join(&a));
    let there = File::create(root.join(&a)).is_ok() && root.join(b).exists();
    let _ = std::fs::remove_file(root.join(a));
    there
}

pub fn settings(cfg: &ClientConfig, root: &Path, dry: bool) -> Settings {
    let (up_only, down_only) = (cfg.get_bool("upload_only"), cfg.get_bool("download_only"));
    let mut s = Settings {
        rules: Rules {
            up: !down_only,
            down: !up_only,
            delete_there: !cfg.get_bool("no_remote_delete"),
            // (that's found out by making a file, which a dry run doesn't)
            one_case: !dry && one_case(root),
            guest: false,
        },
        ..Settings::default()
    };
    if let Some(n) = number(cfg, "classify_as_big_delete") {
        s.many = n as usize;
    }
    if let Some(n) = number(cfg, "threads") {
        s.threads = n.clamp(1, 16) as usize;
    }
    if let Some(n) = number(cfg, "space_reservation") {
        s.reserve = n.saturating_mul(1 << 20);
    }
    s
}

fn account(confdir: &Path) -> Option<Account> {
    let all = drivedeck_core::nextcloud::accounts();
    all.into_iter().find(|a| a.folder() == confdir)
}

fn server(a: &Account, cfg: &ClientConfig) -> Dav {
    let mut d = Dav::of(a);
    d.speed = Speed::new(number(cfg, "rate_limit").unwrap_or(0));
    d.stop = Some(&STOP);
    d
}

/// Only one at a time for an account, however it was started. Held for as long as the file is.
fn lock(confdir: &Path) -> std::io::Result<File> {
    let f = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(confdir.join("sync.lock"))?;
    f.try_lock()?;
    Ok(f)
}

/// `replaced`: whether the program's own file is a newer one by now.
pub fn main(all: &[String], replaced: &dyn Fn() -> bool) -> i32 {
    let a = match args(all) {
        Ok(a) => a,
        Err(e) => {
            say(&format!("ERROR: {e}"));
            return FAILED;
        }
    };
    let file = a.confdir.join("config");
    say(&format!("Reading configuration file: {}", file.display()));
    let cfg = ClientConfig::load(&a.confdir);
    if a.show {
        say(&format!(
            "Config path                                  = {}",
            a.confdir.display()
        ));
        say(&format!(
            "Config option 'sync_dir'                     = {}",
            cfg.sync_dir().display()
        ));
        return 0;
    }
    if cfg.get("sync_dir").is_none() {
        say("ERROR: No folder is chosen for this account yet");
        return WAITS;
    }
    for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
        // SAFETY: the handler only sets a flag
        unsafe { libc::signal(s, stop as *const () as libc::sighandler_t) };
    }
    let _lock = match lock(&a.confdir) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            say("ERROR: This account is being synced already");
            return FAILED;
        }
        Err(e) => {
            let at = a.confdir.join("sync.lock");
            say(&format!("ERROR: {} can't be opened: {e}", at.display()));
            return FAILED;
        }
    };
    match go(&a, &cfg, replaced) {
        Ok(code) => code,
        Err(e) => {
            say(&format!("ERROR: {e}"));
            FAILED
        }
    }
}

/// Why a round of syncing ended.
enum Out {
    SignIn,
    /// Another drive is there by now
    Anew,
    Code(i32),
}

fn go(a: &Args, cfg: &ClientConfig, replaced: &dyn Fn() -> bool) -> Result<i32, String> {
    let mut resync = a.resync;
    // 401 can pass (a server that's being updated, a database that's slow): it's asked again, less and less often, and with
    // the newest sign-in each time
    let mut waited = 0;
    loop {
        // (the folder may be a link itself: what's watched and compared is where it leads)
        let root = cfg.sync_dir();
        let root = root.canonicalize().unwrap_or(root);
        let Some(who) = account(&a.confdir) else {
            say(lines::SIGN_IN);
            return Ok(WAITS);
        };
        let (store, new) = match Store::open_or_new(&a.confdir.join("sync.sqlite3")) {
            Ok(s) => s,
            Err(e) if e.to_string().contains(NEWER) => {
                say(&format!("ERROR: The record of what's in sync was {NEWER}"));
                return Ok(WAITS);
            }
            Err(e) => return Err(e.to_string()),
        };
        if new {
            say(
                "The record of what's in sync was damaged. Both sides are joined anew, and nothing is deleted.",
            );
        }
        let scope = Scope::load(&a.confdir).map_err(|e| format!("sync_list: {e}"))?;
        let dav = server(&who, cfg);
        let hear = |e: Event| lines::line(&e).iter().for_each(|l| say(l));
        let mut disk = Disk::new(&root);
        let own = Sha1::digest(a.confdir.as_os_str().as_encoded_bytes());
        disk.own = format!("{:02x}{:02x}{:02x}-", own[0], own[1], own[2]);
        let mut e = Engine::new(disk, &dav, store, scope, &STOP, &hear);
        e.set = settings(cfg, &root, a.dry);
        e.history = History::open(&a.confdir.join("history.sqlite3")).ok();
        if std::mem::take(&mut resync) && !a.dry {
            e.resync().map_err(|e| format!("{e:?}"))?;
        }
        e.fresh = a.resync && a.dry;
        notice(a, &mut e, &root);
        let out = match a.monitor {
            true => {
                let who = who.clone();
                let push = Push::new(move || Dav::of(&who), &a.confdir);
                stay(a, cfg, &mut e, &root, replaced, &mut waited, &push)
            }
            false => once(a, &mut e),
        };
        match out {
            Out::Code(c) => return Ok(c),
            Out::Anew => {}
            Out::SignIn if waited == 0 => drop(rest(None, None, 5)),
            Out::SignIn => {
                say(lines::SIGN_IN);
                if !a.monitor {
                    return Ok(WAITS);
                }
                rest(None, None, (60 << (waited - 1).min(4)).min(900));
            }
        }
        if STOP.load(Ordering::Relaxed) {
            return Ok(0);
        }
        waited += 1;
    }
}

/// Waits, but not when it's told to stop.
fn rest(watch: Option<&Watch>, push: Option<&Push>, secs: u64) -> crate::watch::News {
    let until = Instant::now() + Duration::from_secs(secs);
    let begin = (Instant::now(), std::time::SystemTime::now());
    loop {
        // (the computer slept meanwhile, which the first of the two doesn't count: there may be news)
        let real = begin.1.elapsed().unwrap_or_default();
        if real > begin.0.elapsed() + Duration::from_secs(10) {
            return Default::default();
        }
        if push.is_some_and(Push::is_there_news) {
            return Default::default();
        }
        let left = until.saturating_duration_since(Instant::now());
        // (a signal between the question and the wait would be missed: short ones)
        let step = left.min(Duration::from_millis(500));
        match watch {
            Some(w) => {
                let n = w.wait(step);
                if n.all || !n.dirs.is_empty() {
                    return n;
                }
            }
            None => std::thread::sleep(step),
        }
        if left.is_zero() || STOP.load(Ordering::Relaxed) {
            return Default::default();
        }
    }
}

/// Whether it's something that only the person can put right.
fn person(line: &str) -> bool {
    line.starts_with(lines::TAILSCALE) || line.starts_with(lines::CERTIFICATE)
}

fn trouble(e: &No) -> String {
    match e {
        No::Offline(w) if person(w) => w.clone(),
        No::Offline(w) => format!("{}could not connect ({w})", lines::NO_WAY),
        No::Busy(_, w) => format!(
            "{}the server is busy or in maintenance ({w})",
            lines::NO_WAY
        ),
        No::NotFound | No::Changed => {
            format!("{}its files can't be found", lines::NO_WAY)
        }
        No::Local(_, w) => format!("ERROR: {w}"),
        No::Refused(n, w) => format!("ERROR: The server answered with error {n}: {w}"),
        e => format!("ERROR: {e:?}"),
    }
}

/// Whether another service syncs this folder as well: then other rules hold.
fn notice(a: &Args, e: &mut Engine, root: &Path) {
    let others = drivedeck_core::shared::others(root, &a.confdir);
    if !others.is_empty() && !e.set.rules.guest {
        for o in &others {
            say(&format!(
                "Another service syncs this folder, too ({:?}: {})",
                o.by,
                o.dir.display()
            ));
        }
    }
    e.guest(!others.is_empty());
}

/// Until both sides are the same, or it can't go on.
fn once(a: &Args, e: &mut Engine) -> Out {
    say(lines::START);
    for n in 0.. {
        // (what was agreed to is what there was to delete then, not what comes after it)
        match e.pass(a.force && !e.has_deleted(), a.dry) {
            // (only just written files, or something changed meanwhile)
            Ok(End::Done(true)) if n < 5 || e.more => {
                rest(None, None, if e.more { 0 } else { 3 });
            }
            Ok(End::Done(_)) => {
                e.tell_waiting();
                say(lines::DONE);
                return Out::Code(0);
            }
            Ok(End::TooMany(t, path)) => {
                lines::too_many(t.side == Side::There, &path, t.count)
                    .iter()
                    .for_each(|l| say(l));
                return Out::Code(WAITS);
            }
            Err(No::Stopped) => return Out::Code(0),
            Err(No::SignIn) => return Out::SignIn,
            Err(No::Changed | No::NotFound) if n < 5 => {}
            // (it worked a moment ago)
            Err(No::Offline(_)) if (1..5).contains(&n) => drop(rest(None, None, 3)),
            Err(no) => {
                say(&trouble(&no));
                return Out::Code(FAILED);
            }
        }
    }
    Out::Code(FAILED)
}

fn stay(
    a: &Args,
    cfg: &ClientConfig,
    e: &mut Engine,
    root: &Path,
    replaced: &dyn Fn() -> bool,
    waited: &mut u32,
    push: &Push,
) -> Out {
    // (the app knows from these lines that all is well: they come at least this often)
    let often = Duration::from_secs(
        number(cfg, "monitor_interval")
            .unwrap_or(300)
            .clamp(30, 86_400),
    );
    let ask = often.min(Duration::from_secs(30));
    let watch = Watch::new(root);
    if let Err(no) = &watch {
        say(&format!(
            "Unable to watch for changes, so they're looked for every few minutes: {no}"
        ));
    }
    let watch = watch.ok().map(std::sync::Arc::new);
    e.watch = watch.clone();
    let blind = std::cell::Cell::new(watch.is_none());
    let mut told: Option<Instant> = None;
    // (the last trouble that was said)
    let mut last = String::new();
    let mut looked = Instant::now();
    let mut trimmed: Option<Instant> = None;
    let (mut away, mut odd) = (0u32, 0);
    // (and that it's the server's, not something here that a person may put right)
    let mut there = false;
    // (many deletes with another service in the same folder: since when)
    let mut many: Option<Instant> = None;
    let mut noticed = Instant::now();
    loop {
        if noticed.elapsed() >= Duration::from_secs(60) {
            notice(a, e, root);
            noticed = Instant::now();
        }
        // everything is looked at once an hour, whatever was heard
        let full = if blind.get() {
            often
        } else {
            Duration::from_secs(3600)
        };
        if e.dirty.is_none() || looked.elapsed() >= full {
            e.dirty = None;
            looked = Instant::now();
        }
        if told.is_none_or(|t| t.elapsed() >= often) && away == 0 {
            say(lines::START);
        }
        // (or the folder is a link, and by now it leads somewhere else)
        let leads = cfg.sync_dir().canonicalize();
        if e.disk.other_kind() || leads.is_ok_and(|r| r != root) {
            return Out::Anew;
        }
        // (what was said before is seen by this look, and what's said from here on may be about something it has passed)
        push.take();
        let begin = Instant::now();
        let r = e.pass(a.force, false);
        // (one look after another, as long as somebody uploads a thousand files there, is no help to anybody)
        let soonest = Instant::now() + (begin.elapsed() * 2).clamp(Duration::from_secs(2), ask);
        if let Some(w) = &watch
            && w.full()
            && !blind.replace(true)
        {
            say("The user limit on the total number of inotify watches has been reached");
        }
        let mut wait = if e.more { 0 } else { ask.as_secs() };
        if r.is_ok() {
            push.begin();
            if away > 0 {
                say(lines::BACK);
            }
            (away, odd, *waited) = (0, 0, 0);
        }
        match r {
            // (the other service may be bringing the same deletes from another computer: then they were counted there, and
            // both sides end up without them)
            Ok(End::TooMany(..))
                if e.set.rules.guest
                    && many.get_or_insert_with(Instant::now).elapsed()
                        < Duration::from_secs(300) =>
            {
                wait = 60;
            }
            Ok(End::Done(_)) => {
                many = None;
                if !e.more && (e.began || told.is_none_or(|t| t.elapsed() >= often)) {
                    say(lines::DONE);
                    told = Some(Instant::now());
                }
            }
            Ok(End::TooMany(t, path)) => {
                lines::too_many(t.side == Side::There, &path, t.count)
                    .iter()
                    .for_each(|l| say(l));
                return Out::Code(WAITS);
            }
            Err(No::Stopped) => return Out::Code(0),
            Err(No::SignIn) => return Out::SignIn,
            // (something moved while it was looked at)
            Err(No::Changed | No::NotFound) if odd < 3 => {
                odd += 1;
                wait = 5;
            }
            // (it can't be written any more: the next start sees whether it's damaged)
            Err(No::Local(_, w)) if w.starts_with("the record") => {
                say(&format!("ERROR: {w}"));
                return Out::Code(FAILED);
            }
            Err(no) => {
                // (said once, and then only if it's something else)
                let text = trouble(&no);
                let person = person(&text) && last != text;
                if away == 0 || !no.passing() || person {
                    say(&text);
                    last = text;
                }
                away += 1;
                there = !matches!(no, No::Local(..));
                told = None;
                wait = match no {
                    No::Busy(Some(d), _) => d.as_secs().clamp(5, 900),
                    // (one small question a minute: it goes on soon after the connection is back)
                    No::Offline(_) => (5 << away.min(6)).min(60),
                    _ => (5 << away.min(6)).min(300),
                };
            }
        }
        if trimmed.is_none_or(|t| t.elapsed() > Duration::from_secs(86_400)) {
            if let Some(h) = &e.history {
                let _ = h.trim(crate::engine::now() - 365 * 86_400);
            }
            trimmed = Some(Instant::now());
        }
        // changes that came in while syncing, or that come now
        let mut until = Instant::now() + Duration::from_secs(wait);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let mut news = rest(
                watch.as_deref(),
                Some(push),
                left.as_secs_f64().ceil() as u64,
            );
            let any = |n: &crate::watch::News| n.all || !n.dirs.is_empty();
            let heard = any(&news);
            // until it's quiet for a moment
            let begin = Instant::now();
            while any(&news) && begin.elapsed() < Duration::from_secs(10) {
                e.heard(news);
                news = watch
                    .as_deref()
                    .map(|w| w.wait(Duration::from_secs(1)))
                    .unwrap_or_default();
            }
            e.heard(news);
            // (a server that's away, or that asked for time, gets it: what's heard of meanwhile is remembered)
            let away = away > 0 && there;
            let said = push.take();
            if said && !away {
                until = until.min(soonest);
            }
            let on = (if heard { away } else { said }) && Instant::now() < until;
            if !on || STOP.load(Ordering::Relaxed) {
                break;
            }
        }
        if STOP.load(Ordering::Relaxed) {
            return Out::Code(0);
        }
        if replaced() {
            say("A new version of DriveDeck is here: starting again with it");
            return Out::Code(AGAIN);
        }
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod twentieth;
