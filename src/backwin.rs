//! "Back in time" for a Nextcloud, in a window of its own: pick a time, see what would change, and go back.
//! (What it does is in `drivedeck_core::nextcloud::timemachine`.)

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use drivedeck_core::nextcloud::Account;
use drivedeck_core::nextcloud::timemachine::{Back, Do, Event, Noted, Step};
use drivedeck_sync::store::History;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::core;
use crate::ui::{BackRow, BackWindow, Theme, Words};

const SHOWN: usize = 1000;
const TIME: &str = "%Y-%m-%d %H:%M";
const EXACT: &str = "%Y-%m-%d %H:%M:%S";
const ZONED: &str = "%Y-%m-%d %H:%M:%S %:z";

/// What was found for one time and folder.
struct Found {
    to: i64,
    ahead: i64,
    inside: String,
    aside: String,
    events: Vec<Event>,
    only_since: Option<i64>,
}

/// One that stopped halfway: to when, in which folder, and the time that undoes all of it, from the first go on.
static HALF: Mutex<Option<(i64, String, String)>> = Mutex::new(None);

pub fn open(confdir: &Path) -> std::io::Result<()> {
    // (after an update the running program's own file is gone: the new one is where it was)
    let mut c = std::process::Command::new(core::self_command())
        .arg("--back-in-time")
        .arg(confdir)
        .spawn()?;
    std::thread::spawn(move || c.wait());
    Ok(())
}

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

fn say(ui: &BackWindow, tone: i32, text: impl AsRef<str>) {
    ui.set_msg(ss(text));
    ui.set_msg_tone(tone);
}

fn row(s: &Step) -> BackRow {
    let what = match &s.what {
        Do::BringBack => crate::tr!("Comes back"),
        Do::MoveBack(_) => crate::tr!("Moves back"),
        Do::Older(_) => crate::tr!("Older version"),
        Do::EvenOlder(_, t) => {
            let t = Local.timestamp_opt(*t, 0).earliest();
            let t = t.map_or_else(String::new, |t| t.format(TIME).to_string());
            crate::tr!("Version from {}: the one from then isn't kept", t)
        }
        Do::SetAside(_) => crate::tr!("Newer, set aside"),
        Do::Clear => crate::tr!("Newer folder"),
        Do::BinAgain | Do::LetGo => crate::tr!("Back to the recycle bin"),
        Do::Gone => crate::tr!("Gone for good"),
        Do::NoVersion => crate::tr!("No version from then"),
        Do::NotSure => crate::tr!("May be newer: see its versions"),
    };
    let path = match &s.what {
        Do::SetAside(from) => from,
        _ => &s.path,
    };
    BackRow {
        what: ss(what),
        path: ss(path),
        trouble: !s.works(),
    }
}

fn rows(all: Vec<BackRow>) -> ModelRc<BackRow> {
    ModelRc::new(VecModel::from(all))
}

/// A time to the second, as `time` takes it. In the hour that comes twice when the clocks go back it says which of the two.
fn exact(t: DateTime<Local>) -> String {
    let once = Local.from_local_datetime(&t.naive_local()).single();
    let how = if once.is_some() { EXACT } else { ZONED };
    t.format(how).to_string()
}

/// What was typed, as a time that has passed.
fn time(typed: &str) -> Result<i64, String> {
    let zoned = DateTime::parse_from_str(typed.trim(), ZONED).ok();
    let t = NaiveDateTime::parse_from_str(typed.trim(), TIME)
        .or(NaiveDateTime::parse_from_str(typed.trim(), EXACT))
        .ok()
        .and_then(|t| Local.from_local_datetime(&t).earliest())
        .or(zoned.map(|t| t.with_timezone(&Local)))
        .ok_or_else(|| crate::tr!("Type the date and time like this: {}", "2026-12-23 18:00"))?;
    match t < Local::now() {
        true => Ok(t.timestamp()),
        false => Err(crate::tr!("That time hasn't come yet.")),
    }
}

pub fn run(confdir: &Path) {
    let Some(acc) = core::nextcloud_account(confdir) else {
        return crate::share::notify(
            &crate::tr!("Back in time"),
            &crate::tr!("Sign in to this account first."),
        );
    };
    let ui = match BackWindow::new() {
        Ok(ui) => ui,
        Err(e) => return eprintln!("The window couldn't open: {e}"),
    };
    ui.global::<Words>().on_of(crate::ui::words_of);
    ui.global::<Words>().set_nextcloud(true);
    crate::i18n::select_bundled();
    let _ = slint::set_xdg_app_id(core::APP_ID);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(crate::dbus::appearance()));
    let look = rx
        .recv_timeout(Duration::from_millis(250))
        .unwrap_or_default();
    if let Some(dark) = look.dark {
        ui.set_dark(dark);
    }
    ui.global::<Theme>().set_contrast(look.high_contrast);
    ui.global::<Theme>().set_reduce_motion(look.reduce_motion);
    ui.set_account(ss(format!("{} ({})", acc.name, acc.host())));

    let ago = |ui: &BackWindow, i: i32| {
        let hours = [1, 24, 72, 168, 720][i.clamp(0, 4) as usize];
        let t = Local::now() - chrono::Duration::hours(hours);
        ui.set_when(ss(t.format(TIME).to_string()));
    };
    ago(&ui, 1);
    let weak = ui.as_weak();
    ui.on_pick(move |i| {
        if let Some(ui) = weak.upgrade() {
            ago(&ui, i);
        }
    });
    let stop = Arc::new(AtomicBool::new(false));
    let (s, weak) = (stop.clone(), ui.as_weak());
    ui.on_stop(move || {
        s.store(true, Ordering::Relaxed);
        if let Some(ui) = weak.upgrade() {
            say(&ui, 3, crate::tr!("Stopping after this file…"));
        }
    });
    let found: Arc<Mutex<Option<Found>>> = Arc::default();
    let (f, s, weak, who) = (found.clone(), stop.clone(), ui.as_weak(), acc.clone());
    ui.on_look(move || {
        if let Some(ui) = weak.upgrade() {
            search(&ui, &who, &f, &s);
        }
    });
    let weak = ui.as_weak();
    ui.on_go(move || {
        if let Some(ui) = weak.upgrade() {
            go(&ui, &acc, &found, &stop);
        }
    });
    let weak = ui.as_weak();
    ui.on_close_window(move || match weak.upgrade() {
        Some(ui) if ui.get_going() => ui.invoke_stop(),
        Some(ui) => _ = ui.hide(),
        None => {}
    });
    #[cfg(feature = "test-driver")]
    let _driver = crate::testdrive::start(&ui);
    // (closed in the middle, it would end there: the first time it only stops, and says how to go on or undo it)
    let weak = ui.as_weak();
    ui.window()
        .on_close_requested(move || match weak.upgrade() {
            Some(ui) if ui.get_going() => {
                ui.invoke_stop();
                slint::CloseRequestResponse::KeepWindowShown
            }
            _ => slint::CloseRequestResponse::HideWindow,
        });
    let _ = ui.run();
}

/// Looks up what would change, and shows it.
fn search(
    ui: &BackWindow,
    acc: &Account,
    found: &Arc<Mutex<Option<Found>>>,
    stop: &Arc<AtomicBool>,
) {
    let to = match time(&ui.get_when()) {
        Ok(t) => t,
        Err(e) => return say(ui, 2, e),
    };
    let when = ui.get_when().trim().replace(':', ".");
    let inside = ui.get_folder().trim().trim_matches('/').to_string();
    ui.set_busy(true);
    ui.set_works(0);
    ui.set_rows(rows(Vec::new()));
    say(ui, 3, crate::tr!("Looking at what changed since then…"));
    stop.store(false, Ordering::Relaxed);
    let (acc, found, stop, weak) = (acc.clone(), found.clone(), stop.clone(), ui.as_weak());
    std::thread::spawn(move || {
        let go = || !stop.load(Ordering::Relaxed);
        let r = acc.ahead().and_then(|ahead| {
            let to = to + ahead;
            let events = acc.events(to, &go)?;
            let Some(heard) = events else {
                return Ok(None);
            };
            let f = Found {
                to,
                ahead,
                inside,
                aside: crate::tr!("Newer than {}", when),
                events: heard.events,
                only_since: heard.only_since.map(|t| t - ahead),
            };
            let steps = with(&acc, &f, &go, |b| acc.way_back(&f.events, b))?;
            // (a folder that never was one: a slip in its name isn't "nothing changed")
            if steps.is_empty() && !f.inside.is_empty() {
                acc.one(&f.inside)?;
            }
            Ok(Some((f, steps)))
        });
        let stopped = !go();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_busy(false);
            let (f, steps) = match r {
                _ if stopped => return say(&ui, 3, crate::tr!("Stopped. Nothing was changed.")),
                Err(e) => return say(&ui, 2, e.words),
                Ok(None) => {
                    return say(&ui, 2, crate::tr!("This server doesn't keep a list of what was done to your files (its Activity app is off), so it can't be taken back in time. Old versions of single files and the recycle bin still work."));
                }
                Ok(Some(x)) => x,
            };
            let steps: Vec<Step> = steps.into_iter().filter(Step::told).collect();
            let works = steps.iter().filter(|s| s.works()).count();
            let unsure = steps.iter().filter(|s| s.what == Do::NotSure).count();
            let lost = steps.len() - works - unsure;
            ui.set_works(works as i32);
            ui.set_rows(rows(steps.iter().take(SHOWN).map(row).collect()));
            ui.set_ask_text(ss(crate::tr!(
                "{} changes in your Nextcloud, and so on all your devices and for people you share with. Newer files move into the folder \"{}\". It can take a while, and you can stop it.",
                works,
                f.aside
            )));
            let since = f.only_since;
            *found.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
            let text = match (works, lost) {
                (0, 0) if unsure > 0 => crate::tr!("{} files may be newer than that, though their date is older. Look at their versions.", unsure),
                (0, 0) => crate::tr!("Nothing changed since then."),
                (_, 0) => crate::tr!("{} changes", works),
                _ => crate::tr!("{} changes. {} files can't come back: the server didn't keep them.", works, lost),
            };
            match since.and_then(|t| Local.timestamp_opt(t, 0).earliest()) {
                Some(t) => say(&ui, 2, format!("{text} {}", crate::tr!("The server only remembers what was done since {}. Earlier changes stay as they are.", t.format(TIME)))),
                None => say(&ui, if works + lost + unsure == 0 { 0 } else { 3 }, text),
            }
        });
    });
}

/// With all that's known of the time to go back to.
fn with<T>(
    acc: &Account,
    f: &Found,
    go: &(dyn Fn() -> bool + Sync),
    then: impl FnOnce(&Back) -> T,
) -> T {
    let history = History::open(&acc.folder().join("history.sqlite3")).ok();
    then(&Back {
        to: f.to,
        ahead: f.ahead,
        inside: &f.inside,
        aside: &f.aside,
        date: &|id| {
            let (h, id) = (history.as_ref()?, id.parse().ok()?);
            // (that goes by this computer's clock)
            let (date, seen) = h.date_at(id, f.to - f.ahead)?;
            let dates = h.dates_of(id).unwrap_or_default();
            Some(Noted { date, seen, dates })
        },
        go,
    })
}

fn go(ui: &BackWindow, acc: &Account, found: &Arc<Mutex<Option<Found>>>, stop: &Arc<AtomicBool>) {
    let Some(f) = found.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let all = ui.get_works();
    ui.set_busy(true);
    ui.set_works(0);
    ui.set_going(true);
    say(ui, 3, crate::tr!("Going back…"));
    stop.store(false, Ordering::Relaxed);
    let half = HALF.lock().unwrap_or_else(|e| e.into_inner()).take();
    let half = half.filter(|h| (h.0, &h.1) == (f.to - f.ahead, &f.inside));
    let again = half.is_some();
    let begin = half.map_or_else(|| exact(Local::now()), |h| h.2);
    let (acc, stop, weak) = (acc.clone(), stop.clone(), ui.as_weak());
    std::thread::spawn(move || {
        let go = || !stop.load(Ordering::Relaxed);
        let (mut done, mut bad) = (0, Vec::new());
        // (the server counts in whole seconds, and its clock may be a little behind: "back to {begin}" is to undo all of it)
        for _ in 0..30 {
            if go() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        // (the window may have been open for hours, and others go on working)
        let heard = acc.events(f.to, &go);
        let r = heard.and_then(|h| {
            with(&acc, &f, &go, |b| {
                let events = h.as_ref().map_or(&f.events[..], |h| &h.events[..]);
                acc.go_back(events, b, &mut |s, r| {
                    match r {
                        Ok(()) if s.works() => done += 1,
                        Ok(()) => bad.push(row(s)),
                        Err(e) => bad.push(BackRow {
                            what: ss(e.words),
                            trouble: true,
                            ..row(s)
                        }),
                    }
                    let path = s.path.clone();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        say(&ui, 3, format!("{done} / {}  {path}", all.max(done)));
                    });
                })
            })
        });
        let stopped = !go();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_busy(false);
            ui.set_going(false);
            let left = bad.len();
            // (one that did nothing has nothing to undo)
            if (done > 0 || again) && (r.is_err() || stopped || left > 0) {
                let half = (f.to - f.ahead, f.inside, begin.clone());
                *HALF.lock().unwrap_or_else(|e| e.into_inner()) = Some(half);
            }
            ui.set_rows(rows(bad));
            let undo = crate::tr!("To undo it, go back to {}.", begin);
            match r {
                Err(e) => say(
                    &ui,
                    2,
                    crate::tr!(
                        "It stopped halfway: {} Do it again to go on. {}",
                        e.words,
                        undo
                    ),
                ),
                Ok(()) if stopped => say(
                    &ui,
                    3,
                    crate::tr!("Stopped halfway. Do it again to go on. {}", undo),
                ),
                Ok(()) if left > 0 => say(
                    &ui,
                    2,
                    crate::tr!("Done, but for the files listed here. {}", undo),
                ),
                Ok(()) => say(
                    &ui,
                    0,
                    crate::tr!("Done. Your devices follow in a moment. {}", undo),
                ),
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_with_its_zone_is_understood() {
        assert_eq!(time("2026-01-01 10:00:00 +10:00"), Ok(1_767_225_600));
        let t = Local.timestamp_opt(1_767_225_600, 0).unwrap();
        assert_eq!(time(&exact(t)), Ok(1_767_225_600));
        assert!(time("yesterday").is_err());
    }
}

#[cfg(test)]
mod reader7 {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// An update came while DriveDeck's window was open: "Back in time…" has to start the new version. (This test runs a
    /// copy of itself, whose file is then replaced as a package does it.)
    #[test]
    fn the_button_works_after_an_update() {
        let dir = std::env::var_os("READER7").map(std::path::PathBuf::from);
        if let Some(dir) = dir {
            let new = dir.join("new");
            std::fs::write(
                &new,
                format!("#!/bin/sh\necho \"$@\" > {}/ran\n", dir.display()),
            )
            .unwrap();
            std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::rename(&new, dir.join("drivedeck")).unwrap();
            println!(
                "now at {:?}, self_command {:?}",
                std::env::current_exe(),
                core::self_command()
            );
            open(Path::new("/none")).unwrap();
            std::thread::sleep(Duration::from_secs(1));
            return;
        }
        let dir = std::env::temp_dir().join(format!("reader7-back-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(std::env::current_exe().unwrap(), dir.join("drivedeck")).unwrap();
        let out = std::process::Command::new(dir.join("drivedeck"))
            .args(["reader7::the_button_works_after_an_update", "--nocapture"])
            .env("READER7", &dir)
            .env_remove("APPIMAGE")
            .output()
            .unwrap();
        println!("{}", String::from_utf8_lossy(&out.stdout));
        let ran = std::fs::read_to_string(dir.join("ran"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(ran.unwrap_or_default().trim(), "--back-in-time /none");
    }
}

#[cfg(test)]
mod reader8 {
    use super::*;
    use drivedeck_core::nextcloud::{self, timemachine::What};
    use drivedeck_sync::plan::Side;
    use drivedeck_sync::store::{Change, Kind};
    use std::io::{BufRead, BufReader, Read, Write};

    /// 1 December 2026
    const DAY0: i64 = 20_788;
    fn day(n: i64) -> i64 {
        (DAY0 + n - 1) * 86_400
    }

    fn told(href: &str, date: i64, id: &str, folder: bool) -> String {
        let kind = if folder { "<d:collection/>" } else { "" };
        let date = format!("Thu, {:02} Dec 2026 00:00:00 GMT", date / 86_400 - DAY0 + 1);
        format!(
            r#"<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getlastmodified>{date}</d:getlastmodified><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
        )
    }

    /// A server with one file, "a.txt" (7), its date now, and its versions.
    fn server(user: &'static str, now: i64, kept: Vec<i64>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let kept = kept.clone();
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let (mut first, mut long) = (String::new(), 0);
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        loop {
                            let mut l = String::new();
                            r.read_line(&mut l).unwrap();
                            if l.trim().is_empty() {
                                break;
                            }
                            if let Some(n) = l.to_lowercase().strip_prefix("content-length:") {
                                long = n.trim().parse().unwrap();
                            }
                        }
                        r.read_exact(&mut vec![0; long]).unwrap();
                        let q = first.split(' ').take(2).collect::<Vec<_>>().join(" ");
                        let files = format!("/remote.php/dav/files/{user}/");
                        let versions = format!("/remote.php/dav/versions/{user}/versions/7");
                        let file = told(&format!("{files}a.txt"), now, "7", false);
                        let all = if q.starts_with("SEARCH")
                            || q == format!("PROPFIND {files}a.txt")
                        {
                            file
                        } else if q == format!("PROPFIND {files}") {
                            told(&files, now, "1", true) + &file
                        } else if q == format!("PROPFIND {versions}") {
                            let one = |d: &i64| told(&format!("{versions}/{d}"), *d, "9", false);
                            let v: String = kept.iter().map(one).collect();
                            told(&versions, now, "8", true) + &one(&now) + &v
                        } else {
                            String::new()
                        };
                        let (n, body) = match all.is_empty() {
                            true if q.contains("shared_with_me") => {
                                (200, r#"{"ocs":{"data":[]}}"#.into())
                            }
                            true => (404, String::new()),
                            false => (
                                207,
                                format!(
                                    r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o">{all}</d:multistatus>"#
                                ),
                            ),
                        };
                        let _ = write!(
                            c,
                            "HTTP/1.1 {n} X\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                    }
                });
            }
        });
        at
    }

    /// This computer synced "a.txt" on the 3rd and was off from the 4th to the 20th (or syncing was paused). Meanwhile the
    /// file was changed on a phone on the 9th, and again on the 15th. Back to the 12th, it was the one of the 9th.
    #[test]
    fn a_change_that_this_computer_slept_through_isnt_skipped() {
        let user = "reader8";
        let at = server(user, day(15), vec![day(9), day(3), day(1)]);
        let dir = nextcloud::dir().join(format!("reader8-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sign_in =
            serde_json::json!({"server": at, "login": user, "user": user, "password": "x"});
        std::fs::write(dir.join("account.json"), sign_in.to_string()).unwrap();
        let all = nextcloud::accounts();
        let _ = std::fs::remove_dir_all(&dir);
        let acc = all.into_iter().find(|a| a.server == at).unwrap();
        std::fs::create_dir_all(acc.folder()).unwrap();
        // (what the sync program wrote down, each time when it brought the file here)
        let history = History::open(&acc.folder().join("history.sqlite3")).unwrap();
        for (when, mtime) in [(day(3) + 60, day(3)), (day(20) + 60, day(15))] {
            let c = Change {
                when,
                kind: Kind::Edit,
                side: Side::Here,
                dir: false,
                id: 7,
                path: "a.txt".into(),
                from: None,
                size: 1,
                mtime,
                etag: String::new(),
                hash: None,
            };
            history.add(&c).unwrap();
        }
        let f = Found {
            to: day(12),
            ahead: 0,
            inside: String::new(),
            aside: "Newer".into(),
            // (what the server tells of since the 12th)
            events: vec![Event {
                when: day(15),
                what: What::Changed,
                id: "7".into(),
                path: "a.txt".into(),
                before: None,
            }],
            only_since: None,
        };
        let steps = with(&acc, &f, &|| true, |b| acc.way_back(&f.events, b)).unwrap();
        let _ = std::fs::remove_dir_all(acc.folder());
        println!(
            "{steps:?}\nthe one of the 9th: {}, of the 3rd: {}",
            day(9),
            day(3)
        );
        assert_eq!(steps[0].what, Do::Older(day(9).to_string()));
    }
}

#[cfg(test)]
mod reader9 {
    use super::*;
    use drivedeck_core::nextcloud::{self, timemachine::What};
    use drivedeck_sync::plan::Side;
    use drivedeck_sync::store::{Change, Kind};
    use std::io::{BufRead, BufReader, Read, Write};

    /// 1 December 2026
    const DAY0: i64 = 20_788;
    fn day(n: i64) -> i64 {
        (DAY0 + n - 1) * 86_400
    }

    fn told(href: &str, date: i64, id: &str, folder: bool) -> String {
        let kind = if folder { "<d:collection/>" } else { "" };
        let date = DateTime::from_timestamp(date, 0)
            .unwrap()
            .format("%a, %d %b %Y %H:%M:%S GMT");
        format!(
            r#"<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getlastmodified>{date}</d:getlastmodified><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
        )
    }

    /// A server with one file, "a.txt" (7), its date now, and its versions.
    fn server(user: String, now: i64, kept: Vec<i64>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (kept, user) = (kept.clone(), user.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let (mut first, mut long) = (String::new(), 0);
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        loop {
                            let mut l = String::new();
                            r.read_line(&mut l).unwrap();
                            if l.trim().is_empty() {
                                break;
                            }
                            if let Some(n) = l.to_lowercase().strip_prefix("content-length:") {
                                long = n.trim().parse().unwrap();
                            }
                        }
                        r.read_exact(&mut vec![0; long]).unwrap();
                        let q = first.split(' ').take(2).collect::<Vec<_>>().join(" ");
                        let files = format!("/remote.php/dav/files/{user}/");
                        let versions = format!("/remote.php/dav/versions/{user}/versions/7");
                        let file = told(&format!("{files}a.txt"), now, "7", false);
                        let all = if q.starts_with("SEARCH")
                            || q == format!("PROPFIND {files}a.txt")
                        {
                            file
                        } else if q == format!("PROPFIND {files}") {
                            told(&files, now, "1", true) + &file
                        } else if q == format!("PROPFIND {versions}") {
                            let one = |d: &i64| told(&format!("{versions}/{d}"), *d, "9", false);
                            let v: String = kept.iter().map(one).collect();
                            told(&versions, now, "8", true) + &one(&now) + &v
                        } else {
                            String::new()
                        };
                        let (n, body) = match all.is_empty() {
                            true if q.contains("shared_with_me") => {
                                (200, r#"{"ocs":{"data":[]}}"#.into())
                            }
                            true => (404, String::new()),
                            false => (
                                207,
                                format!(
                                    r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o">{all}</d:multistatus>"#
                                ),
                            ),
                        };
                        let _ = write!(
                            c,
                            "HTTP/1.1 {n} X\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                    }
                });
            }
        });
        at
    }

    /// `noted`: when this computer saw the file with which date. `changed`: when the server was told of a change.
    fn way(
        me: &str,
        now: i64,
        kept: &[i64],
        noted: &[(i64, i64)],
        changed: &[i64],
        (to, ahead): (i64, i64),
    ) -> Vec<Step> {
        let user = format!("reader9-{me}-{}", std::process::id());
        let at = server(user.clone(), now, kept.to_vec());
        let dir = nextcloud::dir().join(&user);
        std::fs::create_dir_all(&dir).unwrap();
        let sign_in =
            serde_json::json!({"server": at, "login": user, "user": user, "password": "x"});
        std::fs::write(dir.join("account.json"), sign_in.to_string()).unwrap();
        let all = nextcloud::accounts();
        let _ = std::fs::remove_dir_all(&dir);
        let acc = all.into_iter().find(|a| a.server == at).unwrap();
        std::fs::create_dir_all(acc.folder()).unwrap();
        let history = History::open(&acc.folder().join("history.sqlite3")).unwrap();
        for (when, mtime) in noted {
            let c = Change {
                when: *when,
                kind: Kind::Edit,
                side: Side::There,
                dir: false,
                id: 7,
                path: "a.txt".into(),
                from: None,
                size: 1,
                mtime: *mtime,
                etag: String::new(),
                hash: None,
            };
            history.add(&c).unwrap();
        }
        let f = Found {
            // (as `search` does it)
            to: to + ahead,
            ahead,
            inside: String::new(),
            aside: "Newer".into(),
            events: changed
                .iter()
                .map(|when| Event {
                    when: *when,
                    what: What::Changed,
                    id: "7".into(),
                    path: "a.txt".into(),
                    before: None,
                })
                .collect(),
            only_since: None,
        };
        let steps = with(&acc, &f, &|| true, |b| acc.way_back(&f.events, b)).unwrap();
        let _ = std::fs::remove_dir_all(acc.folder());
        steps
    }

    /// This computer was on all the time. The file is of the 3rd. On the 15th somebody put another one in its place that has
    /// a date of its own, the 9th: uploaded on the server's page, copied from a stick, or edited on a laptop that was offline
    /// since then. Back to the 12th, it's the one of the 3rd: this computer has it written down that the other only came on
    /// the 15th.
    #[test]
    fn a_file_that_came_later_with_an_older_date_isnt_what_was_there() {
        let steps = way(
            "older",
            day(9),
            &[day(3), day(1)],
            &[(day(3) + 60, day(3)), (day(15) + 60, day(9))],
            &[day(15)],
            (day(12), 0),
        );
        println!("{steps:?}\nnow: {}, then: {}", day(9), day(3));
        assert_eq!(steps[0].what, Do::Older(day(3).to_string()));
    }

    /// The same, and it was changed once more since.
    #[test]
    fn nor_is_it_when_it_was_changed_once_more() {
        let steps = way(
            "older2",
            day(20),
            &[day(9), day(3), day(1)],
            &[
                (day(3) + 60, day(3)),
                (day(15) + 60, day(9)),
                (day(20) + 60, day(20)),
            ],
            &[day(15), day(20)],
            (day(12), 0),
        );
        println!("{steps:?}\nthen: {}", day(3));
        assert_eq!(steps[0].what, Do::Older(day(3).to_string()));
    }

    /// The server's clock is ten minutes behind. Saved at 11:30, 11:55, and 12:20; back to 12:00.
    #[test]
    fn a_server_whose_clock_is_behind() {
        let at = |h: i64, m: i64| day(5) + h * 3600 + m * 60;
        let steps = way(
            "clock",
            at(12, 20),
            &[at(11, 55), at(11, 30)],
            &[
                (at(11, 30) + 5, at(11, 30)),
                (at(11, 55) + 5, at(11, 55)),
                (at(12, 20) + 5, at(12, 20)),
            ],
            &[at(12, 10)],
            (at(12, 0), -600),
        );
        println!("{steps:?}\n11:55 is {}, 11:30 {}", at(11, 55), at(11, 30));
        assert_eq!(steps[0].what, Do::Older(at(11, 55).to_string()));
    }

    /// The other way round: ten minutes ahead. Saved at 11:30 and 12:05; back to 12:00.
    #[test]
    fn a_server_whose_clock_is_ahead() {
        let at = |h: i64, m: i64| day(5) + h * 3600 + m * 60;
        let steps = way(
            "clock2",
            at(12, 5),
            &[at(11, 30)],
            &[(at(11, 30) + 5, at(11, 30)), (at(12, 5) + 5, at(12, 5))],
            &[at(12, 15)],
            (at(12, 0), 600),
        );
        println!("{steps:?}\n11:30 is {}", at(11, 30));
        assert_eq!(
            steps.first().map(|s| s.what.clone()),
            Some(Do::Older(at(11, 30).to_string()))
        );
    }

    /// Every change came here at once. A phone whose clock is ten minutes fast saved it at 10:00 (dated 10:10), somebody else
    /// at 10:05. Back to 11:00, it's the one of 10:05.
    #[test]
    fn one_from_a_phone_whose_clock_is_fast_isnt_newer() {
        let at = |h: i64, m: i64| day(5) + h * 3600 + m * 60;
        let steps = way(
            "phone",
            at(12, 0),
            &[at(10, 10), at(10, 5)],
            &[
                (at(10, 0) + 30, at(10, 10)),
                (at(10, 5) + 30, at(10, 5)),
                (at(12, 0) + 30, at(12, 0)),
            ],
            &[at(12, 0)],
            (at(11, 0), 0),
        );
        println!("{steps:?}\n10:05 is {}", at(10, 5));
        assert_eq!(steps[0].what, Do::Older(at(10, 5).to_string()));
    }
}

#[cfg(test)]
mod reader10 {
    use super::*;
    use drivedeck_core::nextcloud;
    use std::io::{BufRead, BufReader, Read, Write};

    /// Two files that got other names an hour ago. Each move takes the server a while. (names: now, then, id)
    /// `late`: once the first list of what was done is given, somebody renames a third one.
    #[allow(clippy::type_complexity)]
    fn server(user: String, late: bool) -> (String, Arc<Mutex<Vec<(String, &'static str)>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let files = Arc::new(Mutex::new(vec![
            ("new a.txt".to_string(), "7"),
            ("new b.txt".to_string(), "8"),
        ]));
        // (what the server tells: when, id, from, to)
        let ago = chrono::Utc::now() - chrono::Duration::minutes(30);
        let given = files.clone();
        if late {
            files.lock().unwrap().push(("c.txt".to_string(), "9"));
        }
        let told = Arc::new(Mutex::new(vec![
            (ago, "7", "a.txt".to_string(), "new a.txt".to_string()),
            (ago, "8", "b.txt".to_string(), "new b.txt".to_string()),
        ]));
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (files, told, user) = (files.clone(), told.clone(), user.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let (mut first, mut long, mut dest) = (String::new(), 0, String::new());
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        loop {
                            let mut l = String::new();
                            r.read_line(&mut l).unwrap();
                            if l.trim().is_empty() {
                                break;
                            }
                            let low = l.to_lowercase();
                            if let Some(n) = low.strip_prefix("content-length:") {
                                long = n.trim().parse().unwrap();
                            }
                            if low.starts_with("destination:") {
                                dest = l.trim().rsplit('/').next().unwrap().replace("%20", " ");
                            }
                        }
                        r.read_exact(&mut vec![0; long]).unwrap();
                        let q: Vec<&str> = first.split(' ').collect();
                        let root = format!("/remote.php/dav/files/{user}/");
                        let one = |(name, id): &(String, &str)| {
                            let kind = if name.is_empty() {
                                "<d:collection/>"
                            } else {
                                ""
                            };
                            format!(
                                r#"<d:response><d:href>{root}{}</d:href><d:propstat><d:prop><d:getlastmodified>Thu, 10 Dec 2026 00:00:00 GMT</d:getlastmodified><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
                                name.replace(' ', "%20")
                            )
                        };
                        let all = files.lock().unwrap().clone();
                        let path = q[1].strip_prefix(&root).map(|p| p.replace("%20", " "));
                        let list = |s: String| {
                            (
                                207,
                                format!(
                                    r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o">{s}</d:multistatus>"#
                                ),
                            )
                        };
                        let (n, body) = match (q[0], path) {
                            ("SEARCH", _) => list(all.iter().map(one).collect()),
                            ("PROPFIND", Some(p)) if p.is_empty() => {
                                let top = one(&(String::new(), "1"));
                                list(top + &all.iter().map(one).collect::<String>())
                            }
                            ("PROPFIND", Some(p)) => match all.iter().find(|f| f.0 == p) {
                                Some(f) => list(one(f)),
                                None => (404, String::new()),
                            },
                            ("MOVE", Some(p)) => {
                                std::thread::sleep(Duration::from_millis(1500));
                                let mut all = files.lock().unwrap();
                                let f = all.iter_mut().find(|f| f.0 == p).unwrap();
                                f.0 = dest.clone();
                                let now = chrono::Utc::now();
                                told.lock().unwrap().push((now, f.1, p, dest));
                                (201, String::new())
                            }
                            _ if q[1].contains("/activity/files")
                                && q[1].ends_with("since=0&format=json") =>
                            {
                                let mut told = told.lock().unwrap();
                                let before = told.clone();
                                let mut files = files.lock().unwrap();
                                if let Some(f) =
                                    files.iter_mut().find(|f| f.0 == "c.txt" && told.len() == 2)
                                {
                                    f.0 = "new c.txt".into();
                                    let now = chrono::Utc::now();
                                    told.push((now, "9", "c.txt".into(), "new c.txt".into()));
                                }
                                let all = before.iter().enumerate().rev().map(|(n, (when, id, from, to))| {
                                    serde_json::json!({"activity_id": n + 1, "datetime": when.to_rfc3339(), "type": "file_changed",
                                        "objects": {*id: format!("/{to}")},
                                        "subject_rich": ["", {
                                            "newfile": {"type": "file", "id": id, "path": to},
                                            "oldfile": {"type": "file", "id": id, "path": from}}]})
                                });
                                let all: Vec<_> = all.collect();
                                (200, serde_json::json!({"ocs": {"data": all}}).to_string())
                            }
                            _ if q[1].contains("/activity/filter") => {
                                let told = told.lock().unwrap();
                                let (when, id, from, to) = &told[0];
                                let one = serde_json::json!({"activity_id": 1, "datetime": when.to_rfc3339(), "type": "file_changed",
                                    "objects": {*id: format!("/{to}")},
                                    "subject_rich": ["", {
                                        "newfile": {"type": "file", "id": id, "path": to},
                                        "oldfile": {"type": "file", "id": id, "path": from}}]});
                                (200, serde_json::json!({"ocs": {"data": [one]}}).to_string())
                            }
                            _ if q[1].contains("status.php") || q[1].contains("/ocs/") => {
                                (200, r#"{"ocs":{"data":[]}}"#.into())
                            }
                            _ => (404, String::new()),
                        };
                        let _ = write!(
                            c,
                            "HTTP/1.1 {n} X\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        );
                    }
                });
            }
        });
        (at, given)
    }

    /// Going back is stopped after the first of two files: "Stopped halfway. Do it again to go on. To undo it, go back to
    /// 10:00:05." That's done, and then the window says "Done. To undo it, go back to 10:00:20": that time only undoes the
    /// second half, and the one that undoes all of it isn't shown any more. (Needs Xvfb.)
    #[test]
    fn the_time_to_undo_it_is_still_the_right_one_after_going_on() {
        if let Some(dir) = std::env::var_os("READER10") {
            crate::testdrive::take_env();
            run(Path::new(&dir));
            return;
        }
        let out = window(
            "half",
            false,
            "call pick 0\ncall look\nuntil busy false 10\ndump rows\ncall go\nwait 3.6\ncall stop\nuntil msg halfway 10\ndump msg\n\
             wait 3\ncall look\nuntil busy false 10\ndump rows\ncall go\nuntil msg Done 20\ndump msg\nquit\n",
        )
        .0;
        let times: Vec<&str> = out
            .lines()
            .filter_map(|l| Some(l.split_once("go back to ")?.1.trim_end_matches('.')))
            .collect();
        assert_eq!(times.len(), 2, "the setup");
        assert_eq!(times[0], times[1], "what undoes all of it");
    }

    /// The window shows what would change, and somebody renames one more file before "Go back" is pressed: that's undone, too.
    #[test]
    fn what_was_done_after_the_list_was_shown_is_undone_too() {
        let (out, files) = window(
            "late",
            true,
            "call pick 0\ncall look\nuntil busy false 10\nwait 1\ncall go\nuntil msg Done 25\ndump msg\nquit\n",
        );
        let mut names: Vec<String> = files.into_iter().map(|f| f.0).collect();
        names.sort();
        assert_eq!(names, ["a.txt", "b.txt", "c.txt"], "{out}");
    }

    /// Runs a copy of this program that opens the window and does what the script says.
    fn window(name: &str, late: bool, script_: &str) -> (String, Vec<(String, &'static str)>) {
        let user = format!("reader10-{name}-{}", std::process::id());
        let (at, files) = server(user.clone(), late);
        let dir = nextcloud::dir().join(&user);
        std::fs::create_dir_all(&dir).unwrap();
        let sign_in =
            serde_json::json!({"server": at, "login": user, "user": user, "password": "x"});
        std::fs::write(dir.join("account.json"), sign_in.to_string()).unwrap();
        let acc = nextcloud::accounts().into_iter().find(|a| a.server == at);
        let acc = acc.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        acc.keep().unwrap();
        let script = std::env::temp_dir().join(format!("{user}.script"));
        std::fs::write(&script, script_).unwrap();
        let screen = format!(":{}", 90 + late as u32 + std::process::id() % 400);
        let mut x = std::process::Command::new("Xvfb")
            .args([&screen, "-screen", "0", "900x800x24"])
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "the_time_to_undo_it_is_still_the_right_one",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("READER10", acc.folder())
            .env("LODG_TEST_SCRIPT", &script)
            .env("DISPLAY", &screen)
            .env_remove("WAYLAND_DISPLAY")
            .env("SLINT_BACKEND", "winit-software")
            .output();
        let _ = x.kill();
        let _ = x.wait();
        let _ = std::fs::remove_dir_all(acc.folder());
        let _ = std::fs::remove_file(script);
        let out = String::from_utf8_lossy(&out.unwrap().stdout).into_owned();
        println!("{out}");
        let files = files.lock().unwrap().clone();
        (out, files)
    }
}

#[cfg(test)]
mod reader11 {
    use super::*;
    use drivedeck_core::nextcloud;
    use std::io::{BufRead, BufReader, Read, Write};

    /// "a.txt" got another name half an hour ago. As long as `no`, the server won't move it (a rule of its own, say).
    fn server(user: String, no: Arc<AtomicBool>) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let name = Arc::new(Mutex::new("new a.txt".to_string()));
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (name, user, no) = (name.clone(), user.clone(), no.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let (mut first, mut long) = (String::new(), 0);
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        loop {
                            let mut l = String::new();
                            r.read_line(&mut l).unwrap();
                            if l.trim().is_empty() {
                                break;
                            }
                            if let Some(n) = l.to_lowercase().strip_prefix("content-length:") {
                                long = n.trim().parse().unwrap();
                            }
                        }
                        r.read_exact(&mut vec![0; long]).unwrap();
                        let q: Vec<&str> = first.split(' ').collect();
                        let root = format!("/remote.php/dav/files/{user}/");
                        let one = |name: &str, id: &str| {
                            let kind = if name.is_empty() {
                                "<d:collection/>"
                            } else {
                                ""
                            };
                            format!(
                                r#"<d:response><d:href>{root}{}</d:href><d:propstat><d:prop><d:getlastmodified>Thu, 10 Dec 2026 00:00:00 GMT</d:getlastmodified><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
                                name.replace(' ', "%20")
                            )
                        };
                        let is = name.lock().unwrap().clone();
                        let path = q[1].strip_prefix(&root).map(|p| p.replace("%20", " "));
                        let list = |s: String| {
                            let s = format!(
                                r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o">{s}</d:multistatus>"#
                            );
                            (207, s)
                        };
                        let ago = chrono::Utc::now() - chrono::Duration::minutes(30);
                        let told = serde_json::json!({"ocs": {"data": [{"activity_id": 1, "datetime": ago.to_rfc3339(),
                            "type": "file_changed", "objects": {"7": "/new a.txt"}, "subject_rich": ["", {
                                "newfile": {"type": "file", "id": "7", "path": "new a.txt"},
                                "oldfile": {"type": "file", "id": "7", "path": "a.txt"}}]}]}});
                        let (n, body) = match (q[0], path) {
                            ("SEARCH", _) => list(one(&is, "7")),
                            ("PROPFIND", Some(p)) if p.is_empty() => {
                                list(one("", "1") + &one(&is, "7"))
                            }
                            ("PROPFIND", Some(p)) if p == is => list(one(&is, "7")),
                            ("MOVE", _) if no.load(Ordering::Relaxed) => (403, String::new()),
                            ("MOVE", _) => {
                                *name.lock().unwrap() = "a.txt".into();
                                (201, String::new())
                            }
                            _ if q[1].contains("/activity/f") => (200, told.to_string()),
                            _ if q[1].contains("status.php") || q[1].contains("/ocs/") => {
                                (200, r#"{"ocs":{"data":[]}}"#.into())
                            }
                            _ => (404, String::new()),
                        };
                        let long = body.len();
                        let _ = write!(c, "HTTP/1.1 {n} X\r\nContent-Length: {long}\r\n\r\n{body}");
                    }
                });
            }
        });
        at
    }

    /// Going back does nothing at all the first time, as the server refuses it. Later on (people worked on meanwhile) it's done
    /// again, and works. The time to undo it is right before that: the first one also takes away all that was done in between.
    /// (Needs Xvfb.)
    #[test]
    fn the_time_to_undo_it_isnt_that_of_a_try_that_did_nothing() {
        if let Some(dir) = std::env::var_os("READER11") {
            crate::testdrive::take_env();
            run(Path::new(&dir));
            return;
        }
        let user = format!("reader11-{}", std::process::id());
        let no = Arc::new(AtomicBool::new(true));
        let at = server(user.clone(), no.clone());
        let dir = nextcloud::dir().join(&user);
        std::fs::create_dir_all(&dir).unwrap();
        let sign_in =
            serde_json::json!({"server": at, "login": user, "user": user, "password": "x"});
        std::fs::write(dir.join("account.json"), sign_in.to_string()).unwrap();
        let acc = nextcloud::accounts().into_iter().find(|a| a.server == at);
        let acc = acc.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        acc.keep().unwrap();
        let script = std::env::temp_dir().join(format!("{user}.script"));
        std::fs::write(
            &script,
            "call pick 0\ncall look\nuntil busy false 10\ncall go\nuntil msg undo 30\ndump msg\nwait 12\n\
             call look\nuntil busy false 10\ncall go\nuntil msg Done. 20\ndump msg\nquit\n",
        )
        .unwrap();
        let screen = format!(":{}", 500 + std::process::id() % 400);
        let mut x = std::process::Command::new("Xvfb")
            .args([&screen, "-screen", "0", "900x800x24"])
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "the_time_to_undo_it_isnt",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("READER11", acc.folder())
            .env("LODG_TEST_SCRIPT", &script)
            .env("DISPLAY", &screen)
            .env_remove("WAYLAND_DISPLAY")
            .env("SLINT_BACKEND", "winit-software")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        // (the server gives in some seconds after the first try has told of its end)
        let mut out = String::new();
        for l in BufReader::new(child.stdout.take().unwrap()).lines() {
            let l = l.unwrap_or_default();
            if l.contains("go back to ") {
                no.store(false, Ordering::Relaxed);
            }
            out += &format!("{l}\n");
        }
        let _ = child.wait();
        let _ = x.kill();
        let _ = x.wait();
        let _ = std::fs::remove_dir_all(acc.folder());
        let _ = std::fs::remove_file(script);
        println!("{out}");
        let times: Vec<&str> = out
            .lines()
            .filter_map(|l| Some(l.split_once("go back to ")?.1.trim_end_matches('.')))
            .collect();
        assert_eq!(times.len(), 2, "the setup");
        assert_ne!(times[0], times[1], "nothing was done at the first");
    }
}
