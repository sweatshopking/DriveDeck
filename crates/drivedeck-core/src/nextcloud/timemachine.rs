//! Takes a Nextcloud, or a folder in it, back to how it was at some time. Nextcloud can't do that itself, but it keeps what
//! it takes: a list of what was done (the Activity app), old versions, and the recycle bin.
//!
//! Nothing is ever lost by it: a file that goes back to an older version keeps the newer one as a version, and what was
//! new since then is moved into a folder of its own. Every step first looks at how things are, so one that was
//! interrupted goes on when it's done again, and going back to just before it undoes it.

use super::desk::id_of;
use super::*;
use std::cell::RefCell;

/// Something that was done to a file or folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// Unix seconds.
    pub when: i64,
    pub what: What,
    pub id: String,
    /// Where it was then; after a move, where it went.
    pub path: String,
    /// The date that a changed file had before, if that's known.
    pub before: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    New,
    Changed,
    Deleted,
    /// Out of the recycle bin again.
    Restored,
    /// Moved or renamed, from here.
    Moved(String),
}

/// What one thing was at that time.
#[derive(Debug, Clone, PartialEq)]
struct Was {
    id: String,
    /// None: it wasn't there.
    path: Option<String>,
    changed: bool,
    /// The date it had, if that's known.
    date: Option<i64>,
    /// When this computer wrote that down, by the server's clock. (None: the server itself says so)
    seen: Option<i64>,
    /// All the dates that this computer knows of it, and since when, by the server's clock.
    dates: Vec<(i64, i64)>,
    /// It wasn't there because it was in the recycle bin.
    binned: bool,
    /// The folder, by its id, with which it was in there.
    with: Option<String>,
    /// Where it was last heard of.
    last: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Do {
    /// Out of the recycle bin (a folder with all that's in it).
    BringBack,
    /// Back to where it was, from here.
    MoveBack(String),
    /// Back to this version.
    Older(String),
    /// The one from then isn't kept any more: back to this one from before it, which has this date.
    EvenOlder(String, i64),
    /// It's newer: out of the way, from here.
    SetAside(String),
    /// A folder that's newer, once it's empty.
    Clear,
    /// It was in the recycle bin then, with all that's in it.
    BinAgain,
    /// The same, but something in it wasn't: it gets another name till that's out of it.
    LetGo,
    /// It isn't in the recycle bin any more.
    Gone,
    /// The server didn't keep a version from before then.
    NoVersion,
    /// It was changed since then, but has a date from before: nobody can say what it was.
    NotSure,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Step {
    pub id: String,
    /// Where it will be.
    pub path: String,
    pub what: Do,
}

impl Step {
    /// Whether it does something, and not only tells what can't be done.
    pub fn works(&self) -> bool {
        !matches!(self.what, Do::Gone | Do::NoVersion | Do::NotSure)
    }

    /// Whether it's worth showing.
    pub fn told(&self) -> bool {
        self.what != Do::LetGo
    }

    /// First what's in the way, then what comes back, folders before what's in them.
    fn order(&self) -> (u8, isize) {
        let deep = self.path.matches('/').count() as isize;
        match self.what {
            Do::SetAside(_) => (0, deep),
            Do::LetGo => (1, -deep),
            Do::BinAgain => (2, -deep),
            Do::BringBack => (3, deep),
            Do::MoveBack(_) => (4, deep),
            Do::Older(_) | Do::EvenOlder(..) => (5, deep),
            Do::Clear => (6, -deep),
            Do::Gone | Do::NoVersion | Do::NotSure => (7, deep),
        }
    }
}

/// What the server knows of what was done.
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    /// The oldest first.
    pub events: Vec<Event>,
    /// Its list only starts then, after the time that was asked for: servers forget, most of them after a year.
    pub only_since: Option<i64>,
}

/// What this computer knows of a file at that time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Noted {
    /// The date that it had: versions are filed under it.
    pub date: i64,
    /// Since when that's known, by this computer's clock. (It may have changed since then, while nobody here was looking.)
    pub seen: i64,
    /// All the dates that it was ever seen with, later ones too, and when each first was. A date doesn't say when a file came: a
    /// phone's clock may be fast, and somebody may put an old one in its place.
    pub dates: Vec<(i64, i64)>,
}

/// What to go back to.
pub struct Back<'a> {
    /// Unix seconds, by the server's clock.
    pub to: i64,
    /// How far that clock is ahead of this computer's (see `ahead`).
    pub ahead: i64,
    /// Only this folder; "": all of it.
    pub inside: &'a str,
    /// The folder at the top for what's newer.
    pub aside: &'a str,
    /// What this computer wrote down of a file, by its id.
    pub date: &'a dyn Fn(&str) -> Option<Noted>,
    /// Whether to go on.
    pub go: &'a (dyn Fn() -> bool + Sync),
}

fn within(path: &str, folder: &str) -> bool {
    folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

/// What gave a path what's there now.
enum Past {
    Moved {
        from: String,
        to: String,
    },
    /// Something new. Nothing is told of what came in it.
    New(String),
    /// Out of the recycle bin, where it was at first: the folder's id.
    Binned(String, String),
    /// Out of the recycle bin, where it had come from `from` when that many of these had happened. It can have another name
    /// by then.
    Back {
        from: String,
        to: String,
        after: usize,
    },
}

/// Where something was at first.
enum Then {
    At(String),
    Nowhere,
    /// In the recycle bin, with this folder
    InBin(String),
}

/// Follows what's at a path now to where it came from.
fn first(path: &str, past: &[Past]) -> Then {
    let (mut path, mut i) = (path.to_string(), past.len());
    let swap = |path: &mut String, to: &str, from: &str| {
        let is = within(path, to);
        if is {
            *path = format!("{from}{}", &path[to.len()..]);
        }
        is
    };
    while i > 0 {
        i -= 1;
        match &past[i] {
            Past::Moved { from, to } => drop(swap(&mut path, to, from)),
            Past::New(at) if within(&path, at) => return Then::Nowhere,
            Past::Binned(at, id) if within(&path, at) => return Then::InBin(id.clone()),
            // (what happened meanwhile happened to another one)
            Past::Back { from, to, after } if swap(&mut path, to, from) => i = *after,
            _ => {}
        }
    }
    Then::At(path)
}

/// How things were before all of these, oldest first.
fn before(events: &[Event]) -> Vec<Was> {
    let mut out: Vec<Was> = Vec::new();
    let mut at: HashMap<&str, usize> = HashMap::new();
    let mut past: Vec<Past> = Vec::new();
    // (which of `out` are deleted, or in something that is: those don't move. And when that was)
    let mut gone: Vec<Option<usize>> = Vec::new();
    for e in events {
        let mut back = None;
        if let Some(i) = at.get(&e.id[..]) {
            let w = &mut out[*i];
            if e.what == What::Changed && !w.changed {
                (w.changed, w.date) = (true, e.before);
            }
            let (last, then) = (w.last.clone(), gone[*i].take());
            w.last = e.path.clone();
            // (what was deleted with it is back with it)
            if e.what == What::Restored && then.is_some() {
                for (w, g) in out.iter_mut().zip(&mut gone).filter(|(_, g)| **g == then) {
                    if within(&w.last, &last) {
                        w.last = format!("{}{}", e.path, &w.last[last.len()..]);
                        *g = None;
                    }
                }
            }
            back = Some((last, then));
        } else {
            let from = match &e.what {
                What::Moved(from) => from,
                _ => &e.path,
            };
            let then = match e.what {
                What::New | What::Restored => Then::Nowhere,
                _ => first(from, &past),
            };
            let (path, with) = match then {
                Then::At(p) => (Some(p), None),
                Then::Nowhere => (None, None),
                Then::InBin(id) => (None, Some(id)),
            };
            at.insert(&e.id, out.len());
            gone.push(None);
            out.push(Was {
                id: e.id.clone(),
                path,
                binned: e.what == What::Restored,
                with,
                changed: e.what == What::Changed,
                date: e.before,
                seen: None,
                dates: Vec::new(),
                last: e.path.clone(),
            });
        }
        let to = e.path.clone();
        match &e.what {
            What::Moved(from) => {
                // (what's in it went along, and nothing is told of that)
                for (w, _) in out.iter_mut().zip(&gone).filter(|(_, g)| g.is_none()) {
                    if within(&w.last, from) {
                        w.last = format!("{to}{}", &w.last[from.len()..]);
                    }
                }
                let from = from.clone();
                past.push(Past::Moved { from, to });
            }
            What::New => past.push(Past::New(to)),
            What::Restored => past.push(match back {
                Some((from, after)) => Past::Back {
                    from,
                    to,
                    after: after.unwrap_or(past.len()),
                },
                None => Past::Binned(to, e.id.clone()),
            }),
            What::Deleted => {
                for (w, gone) in out.iter().zip(&mut gone).filter(|(_, g)| g.is_none()) {
                    if within(&w.last, &e.path) {
                        *gone = Some(past.len());
                    }
                }
            }
            What::Changed => {}
        }
    }
    out
}

/// "2026-12-24T08:35:57+00:00"
fn seconds(t: &str) -> Option<i64> {
    let n = |a: usize, b: usize| t.get(a..b)?.parse::<i64>().ok();
    let (year, month, day) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    // (days since 1970, counted in years from March)
    let y = year - i64::from(month <= 2);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let yoe = y.rem_euclid(400);
    let days = y.div_euclid(400) * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let zone = match t.as_bytes().get(19) {
        Some(b'+') => n(20, 22)? * 3600 + n(23, 25)? * 60,
        Some(b'-') => -(n(20, 22)? * 3600 + n(23, 25)? * 60),
        _ => 0,
    };
    Some(days * 86_400 + n(11, 13)? * 3600 + n(14, 16)? * 60 + n(17, 19)? - zone)
}

/// One entry of the server's list, oldest first: things that were done alike right after one another are told in one, as of
/// the last of them.
fn told(a: &Value) -> Vec<Event> {
    let Some(when) = a["datetime"].as_str().and_then(seconds) else {
        return Vec::new();
    };
    let clean = |p: &str| p.trim_matches('/').to_string();
    // ("file2" or "oldfile2" is the second, and without a number there's one)
    let nth = |k: &str, name: &str| match k.strip_prefix(name)? {
        "" => Some(1),
        n => n.parse::<u32>().ok(),
    };
    let about = |name: &str| {
        let all = a["subject_rich"][1].as_object().into_iter().flatten();
        let mut all: Vec<(u32, String, String)> = all
            .filter_map(|(k, v)| {
                Some((nth(k, name)?, id_of(&v["id"])?, clean(v["path"].as_str()?)))
            })
            .collect();
        all.sort();
        all
    };
    let moved = about("oldfile");
    if !moved.is_empty() {
        let to = |id: &str| match a["objects"][id].as_str() {
            Some(p) => Some(clean(p)),
            None => a["subject_rich"][1]["newfile"]["path"].as_str().map(clean),
        };
        return moved
            .into_iter()
            .filter_map(|(_, id, from)| {
                Some(Event {
                    when,
                    path: to(&id)?,
                    what: What::Moved(from),
                    id,
                    before: None,
                })
            })
            .collect();
    }
    let what = match a["type"].as_str() {
        Some("file_created") => What::New,
        Some("file_changed") => What::Changed,
        Some("file_deleted") => What::Deleted,
        Some("file_restored") => What::Restored,
        _ => return Vec::new(),
    };
    about("file")
        .into_iter()
        .map(|(_, id, path)| Event {
            when,
            what: what.clone(),
            id,
            path,
            before: None,
        })
        .collect()
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn after(a: &Value, since: i64) -> bool {
    let when = a["datetime"].as_str().and_then(seconds);
    when.is_some_and(|w| w > since)
}

impl Account {
    /// What was done to files after that time, oldest first, by whatever program or person. None: the server doesn't keep
    /// that (its Activity app is off).
    pub fn events(&self, since: i64, go: &dyn Fn() -> bool) -> Got<Option<Heard>> {
        let (mut all, mut last): (Vec<Value>, i64) = (Vec::new(), 0);
        let mut whole = false;
        while go() {
            let some = match self.activity(&format!("files?limit=200&sort=desc&since={last}")) {
                Err(e) if last == 0 && [403, 404, 998].contains(&e.status) => return Ok(None),
                r => r?,
            };
            let next = some.iter().filter_map(|a| a["activity_id"].as_i64()).min();
            let old = some.iter().position(|a| !after(a, since));
            whole |= old.is_some();
            all.extend(some.into_iter().take(old.unwrap_or(usize::MAX)));
            match next {
                Some(n) if old.is_none() && (last == 0 || n < last) => last = n,
                _ => break,
            }
        }
        // (the first of what's told in one may have been before then: asked for each thing alone, it's told apart)
        let oldest = all.last().and_then(|a| seconds(a["datetime"].as_str()?));
        let mut out = Vec::new();
        if let Some(first) = all.pop() {
            for one in told(&first) {
                let what = format!(
                    "filter?limit=200&sort=desc&object_type=files&object_id={}",
                    one.id
                );
                let mine = |a: &Value| after(a, since) && a["type"] == first["type"];
                let alone = self.activity(&what)?;
                let alone = alone.iter().filter(|a| mine(a)).flat_map(told);
                if alone.into_iter().any(|e| e.what == one.what) {
                    out.push(one);
                }
            }
        }
        out.extend(all.iter().rev().flat_map(told));
        // (the server doesn't tell of a file that went back to an older version)
        out.extend(self.went_back().into_iter().filter(|e| e.when > since));
        out.sort_by_key(|e| e.when);
        Ok(Some(Heard {
            events: out,
            only_since: oldest.filter(|_| !whole),
        }))
    }

    /// The files that went back to an older version here: what they were before is known only from this.
    fn went_back(&self) -> Vec<Event> {
        let text = std::fs::read_to_string(self.folder().join(WENT_BACK)).unwrap_or_default();
        let one = |l: &str| {
            let v: Value = serde_json::from_str(l).ok()?;
            Some(Event {
                when: v["when"].as_i64()?,
                what: What::Changed,
                id: v["id"].as_str()?.into(),
                path: v["path"].as_str()?.into(),
                before: v["before"].as_i64(),
            })
        };
        text.lines().filter_map(one).collect()
    }

    /// By how many seconds the server's clock is ahead of this computer's.
    pub fn ahead(&self) -> Got<i64> {
        let ask = self.ask(Method::GET, &format!("{}/status.php", self.server))?;
        let resp = send(ask, &[])?;
        let date = resp.headers().get("date").and_then(|d| d.to_str().ok());
        let ahead = date.and_then(http_date).map_or(0, |t| t - now());
        // (the answer takes a moment, too)
        Ok(if ahead.abs() <= 2 { 0 } else { ahead })
    }

    /// Folders and files of somebody else's: shared with this person, a team's, or connected to the server. They aren't
    /// this person's to take back, unless it's asked for one of them.
    fn others(&self) -> Got<Vec<String>> {
        let top = self.list("")?.1.into_iter();
        let mut out: Vec<String> = top
            .filter(|e| e.kind != Kind::Own)
            .map(|e| e.path)
            .collect();
        // (they can be moved into one's own folders. Without the app for sharing there are none)
        let what = "apps/files_sharing/api/v1/shares?shared_with_me=true";
        match self.ocs(Method::GET, what, &[]) {
            Ok(v) => out.extend(
                v.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s["path"].as_str().or(s["file_target"].as_str()))
                    .map(|p| p.trim_matches('/').to_string()),
            ),
            Err(e) if [403, 404, 998].contains(&e.status) => {}
            Err(e) => return Err(e),
        }
        out.retain(|p| !p.is_empty());
        Ok(out)
    }

    /// Whose the folder is that something was in: the nearest that's still there.
    fn kind_around(&self, path: &str, known: &mut HashMap<String, Kind>) -> Got<Kind> {
        let (mut at, mut tried) = (path, Vec::new());
        let kind = loop {
            at = at.rsplit_once('/').map_or("", |x| x.0);
            if at.is_empty() {
                break Kind::Own;
            }
            if let Some(k) = known.get(at) {
                break *k;
            }
            tried.push(at);
            match self.one(at) {
                Ok(e) => break e.kind,
                Err(e) if e.status == 404 => {}
                Err(e) => return Err(e),
            }
        };
        known.extend(tried.into_iter().map(|p| (p.to_string(), kind)));
        Ok(kind)
    }

    /// Notes that a file goes back to an older version, before it does: the answer may get lost, and the server doesn't tell
    /// of it. (Noted for nothing it does no harm: then the file still has its date.)
    pub(super) fn goes_back(&self, e: &Entry, version: &str, ahead: i64) {
        let line = serde_json::json!({
            "when": now() + ahead, "id": e.id, "path": e.path, "before": e.modified, "to": version,
        });
        let dir = self.folder();
        let _ = crate::core::create_private_dir(&dir).and_then(|_| {
            let mut to = std::fs::OpenOptions::new();
            let mut f = to.create(true).append(true).open(dir.join(WENT_BACK))?;
            f.write_all(format!("{line}\n").as_bytes())
        });
    }

    /// By file, the version that it went back to last.
    fn went_to(&self) -> HashMap<String, i64> {
        let text = std::fs::read_to_string(self.folder().join(WENT_BACK)).unwrap_or_default();
        let one = |l: &str| {
            let v: Value = serde_json::from_str(l).ok()?;
            // (named by its date)
            Some((v["id"].as_str()?.into(), v["to"].as_str()?.parse().ok()?))
        };
        text.lines().filter_map(one).collect()
    }

    fn activity(&self, what: &str) -> Got<Vec<Value>> {
        match self.ocs(
            Method::GET,
            &format!("apps/activity/api/v2/activity/{what}"),
            &[],
        ) {
            Ok(Value::Array(all)) => Ok(all),
            Ok(_) => Ok(Vec::new()),
            // (no more, or none at all)
            Err(e) if [204, 304].contains(&e.status) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// What has to be done to be back there, as things are now.
    pub fn way_back(&self, events: &[Event], b: &Back) -> Got<Vec<Step>> {
        let since = events.iter().position(|e| e.when > b.to);
        let mut was = before(&events[since.unwrap_or(events.len())..]);
        let others = self.others()?;
        let theirs = |p: &str| {
            let mut all = others.iter();
            all.any(|o| within(p, o) && (b.inside.is_empty() || !within(b.inside, o)))
        };
        let inside = |p: &str| within(p, b.inside) && !within(p, b.aside) && !theirs(p);
        was.retain(|w| !theirs(&w.last) && !w.path.as_deref().is_some_and(theirs));
        // (a folder that went out of it comes back with all that's in it by now)
        let mut along: Vec<String> = Vec::new();
        loop {
            let back = was.iter().filter(|w| {
                let there = along.iter().any(|a| within(&w.last, a));
                w.path.as_deref().is_some_and(inside) && !inside(&w.last) && !there
            });
            let more: Vec<String> = back.map(|w| w.last.clone()).collect();
            if more.is_empty() {
                break;
            }
            along.extend(more);
        }
        let comes = |p: &str| along.iter().any(|a| within(p, a)) && !within(p, b.aside);
        let ours = |p: &str| inside(p) || comes(p);
        was.retain(|w| w.path.as_deref().is_some_and(inside) || ours(&w.last));
        let went_to = self.went_to();
        let ids: Vec<String> = was.iter().map(|w| w.id.clone()).collect();
        let found = self.find_with_kind(&ids)?;
        // (a team's folder, or a place outside, can be further down, too: only the things themselves tell)
        let mut known: HashMap<String, Kind> = HashMap::new();
        let kind = match b.inside.is_empty() {
            true => Kind::Own,
            false => match self.one(b.inside) {
                Ok(e) => e.kind,
                // (it was deleted, or has another name by now)
                Err(e) if e.status == 404 => self.kind_around(b.inside, &mut known)?,
                Err(e) => return Err(e),
            },
        };
        if kind == Kind::Own {
            let mut keep = Vec::new();
            for w in was {
                let kind = match found.get(&w.id) {
                    Some((_, kind)) => *kind,
                    None => self.kind_around(&w.last, &mut known)?,
                };
                // (nor does anything go back into one)
                let then = match &w.path {
                    Some(p) if *p != w.last => self.kind_around(p, &mut known)?,
                    _ => Kind::Own,
                };
                if (kind, then) == (Kind::Own, Kind::Own) {
                    keep.push(w);
                }
            }
            was = keep;
        }
        for w in was.iter_mut().filter(|w| w.changed && w.date.is_none()) {
            if let Some(n) = (b.date)(&w.id) {
                (w.date, w.seen) = (Some(n.date), Some(n.seen + b.ahead));
                w.dates = n.dates;
                w.dates.iter_mut().for_each(|d| d.1 += b.ahead);
            }
        }
        let now: HashMap<String, String> = found
            .into_iter()
            .map(|(id, (path, _))| (id, path))
            .collect();
        // (None: this server has no recycle bin)
        let bin = match was.iter().any(|w| w.binned || !now.contains_key(&w.id)) {
            true => none_there(self.in_bin())?,
            false => Some(Vec::new()),
        };
        // (where those are now that were somewhere then)
        let old: Vec<&String> = was
            .iter()
            .filter(|w| w.path.is_some())
            .filter_map(|w| now.get(&w.id))
            .collect();
        let (to, aside, go) = (b.to, b.aside, b.go);
        let look = |w: &Was| -> Got<Vec<Step>> {
            let mut out = Vec::new();
            let mut add = |path: &str, what: Do| {
                out.push(Step {
                    id: w.id.clone(),
                    path: path.into(),
                    what,
                })
            };
            let is = now.get(&w.id);
            let Some(then) = &w.path else {
                if let Some(is) = is.filter(|p| ours(p)) {
                    match self.one(is) {
                        // (it goes along with the folder that it was in there with)
                        Ok(_)
                            if w.with
                                .as_ref()
                                .and_then(|id| now.get(id))
                                .is_some_and(|up| within(is, up) && bin.is_some()) => {}
                        Ok(_) if w.binned && bin.is_some() => {
                            match old.iter().any(|p| *p != is && within(p, is)) {
                                true => add(is, Do::LetGo),
                                false => add(is, Do::BinAgain),
                            }
                        }
                        // (made as a copy of another one: the server tells nothing of what's in it. Then it's all new)
                        Ok(e) if e.folder => {
                            let known =
                                |e: &Entry| !ours(&e.path) || was.iter().any(|w| w.id == e.id);
                            let (_, inside) = self.list(is)?;
                            match inside.is_empty() || inside.iter().any(known) {
                                true => add(is, Do::Clear),
                                false => add(&format!("{aside}/{is}"), Do::SetAside(is.clone())),
                            }
                        }
                        Ok(_) => add(&format!("{}/{is}", aside), Do::SetAside(is.clone())),
                        Err(e) if e.status == 404 => {}
                        Err(e) => return Err(e),
                    }
                }
                return Ok(out);
            };
            let Some(is) = is else {
                // (or in a folder that was deleted: once that's back it's looked at again)
                let with = |x: &&Binned| {
                    x.folder && x.gone >= to && within(&w.last, x.from.trim_matches('/'))
                };
                let mut bin = bin.iter().flatten();
                let mine = bin.clone().find(|x| x.id == w.id);
                match mine.or(bin.find(with)) {
                    None => add(then, Do::Gone),
                    Some(x) if x.id == w.id => add(then, Do::BringBack),
                    Some(x) => {
                        let (id, path) = (x.id.clone(), x.from.trim_matches('/').to_string());
                        out.push(Step {
                            id,
                            path,
                            what: Do::BringBack,
                        });
                    }
                }
                return Ok(out);
            };
            // (one that has left it by now is no business of anybody's, wherever it is)
            if is != then && (ours(is) || inside(then)) {
                add(then, Do::MoveBack(is.clone()));
            }
            if !w.changed {
                return Ok(out);
            }
            let present = match self.one(is) {
                Ok(e) => e,
                Err(e) if e.status == 404 => return Ok(out),
                Err(e) => return Err(e),
            };
            let date = w.date;
            // (another one was put in its place, with an older date)
            if date.is_none() && present.modified <= to && !present.folder {
                if went_to.get(&w.id) != Some(&present.modified) {
                    add(then, Do::NotSure);
                    return Ok(out);
                }
                // (it went back further than this: there may be one in between)
                let all = none_there(self.versions_of(&w.id))?.unwrap_or_default();
                let newest = all.iter().find(|(t, _)| *t <= to);
                if let Some((_, v)) = newest.filter(|(t, _)| *t > present.modified) {
                    add(then, Do::Older(v.id.clone()));
                }
                return Ok(out);
            }
            let same = match date {
                Some(d) => present.modified == d,
                None => false,
            };
            if present.folder || same && w.seen.is_none() {
                return Ok(out);
            }
            // (the newest from before then, but only once)
            let went = went_to.get(&w.id) == Some(&present.modified) && present.modified <= to;
            if went && w.seen.is_some_and(|s| present.modified > s) {
                return Ok(out);
            }
            let all = none_there(self.versions_of(&w.id))?.unwrap_or_default();
            // (changed once more before then, which this computer slept through)
            // (not one that was there before the last that's known of then: that had a fast clock. Nor one that came later, with an
            // older date: the server tells of something that was done to it before this computer first saw that)
            let not = |t: i64| {
                let known = w.dates.iter().find(|d| d.0 == t);
                known.is_some_and(|(_, first)| {
                    let done = |e: &Event| {
                        e.id == w.id && e.what == What::Changed && e.when > to && e.when <= *first
                    };
                    w.seen.is_some_and(|s| *first <= s) || events.iter().any(done)
                })
            };
            let missed = all.iter().find(|(t, _)| {
                let slept = w.seen.is_some_and(|s| *t > s) && !not(*t);
                *t <= to && slept && *t != present.modified
            });
            if same && missed.is_none() {
                return Ok(out);
            }
            let known = missed.or_else(|| all.iter().find(|(t, _)| Some(*t) == date));
            let before = all.iter().find(|(t, _)| *t <= to);
            match (known, before) {
                (Some((_, v)), _) => add(then, Do::Older(v.id.clone())),
                (_, Some((t, _))) if went && *t <= present.modified => {}
                (_, None) if went => {}
                (_, Some((t, v))) if date.is_some() => add(then, Do::EvenOlder(v.id.clone(), *t)),
                (_, Some((_, v))) => add(then, Do::Older(v.id.clone())),
                _ => add(then, Do::NoVersion),
            }
            Ok(out)
        };
        // (several at a time: most of it is waiting for answers)
        let next = std::sync::atomic::AtomicUsize::new(0);
        let work = || -> Got<Vec<Step>> {
            let mut out = Vec::new();
            while let Some(w) = was.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                if !go() {
                    break;
                }
                out.extend(look(w)?);
            }
            Ok(out)
        };
        let mut out: Vec<Step> = Vec::new();
        std::thread::scope(|s| {
            let all: Vec<_> = (0..was.len().min(6)).map(|_| s.spawn(work)).collect();
            for t in all {
                out.extend(t.join().unwrap_or_else(|e| std::panic::resume_unwind(e))?);
            }
            Ok(())
        })?;
        // (one folder may be needed for several things in it)
        let mut seen = std::collections::HashSet::new();
        out.retain(|s| seen.insert((s.id.clone(), s.what.clone())));
        out.sort_by_key(Step::order);
        Ok(out)
    }

    /// Goes back. `say` hears of each step, and why one didn't work. Afterwards all is as it was, but for those.
    pub fn go_back(
        &self,
        events: &[Event],
        b: &Back,
        say: &mut dyn FnMut(&Step, Got<()>),
    ) -> Got<()> {
        let mut told: std::collections::HashSet<Step> = Default::default();
        // (what comes back can hold more to do, and one thing can be in another's way: a few rounds)
        let mut did_some = true;
        let pushed = RefCell::new(Vec::new());
        for round in 0..8 {
            // (nothing more comes of it: now it's told what didn't work)
            let more = round < 7 && (round < 2 || did_some);
            did_some = false;
            let (mut left, mut waits, mut stays): (usize, Vec<String>, Vec<String>) =
                Default::default();
            for s in patient(b.go, || self.way_back(events, b))? {
                if !(b.go)() {
                    return Ok(());
                }
                if told.contains(&s) || !s.works() && round == 0 {
                    left += usize::from(!told.contains(&s));
                    continue;
                }
                // (the folder it belongs in has yet to come back itself)
                let up = s.path.rsplit_once('/').map_or("", |x| x.0);
                let back = matches!(s.what, Do::MoveBack(_));
                // (or something in it has yet to get out)
                let wait = more && back && waits.iter().any(|w| within(up, w))
                    // (that's not forced: it isn't to go into the recycle bin with it)
                    || s.what == Do::BinAgain && stays.iter().any(|w| within(w, &s.path));
                let did = match wait {
                    true => Ok(false),
                    false => patient(b.go, || self.step(&s, round, b, &pushed)),
                };
                if s.what == Do::BringBack {
                    // (it may have got another name: the next round sees)
                    waits.push(s.path.clone());
                } else if !matches!(did, Ok(true)) {
                    match &s.what {
                        Do::MoveBack(_) => waits.push(s.path.clone()),
                        Do::SetAside(from) => stays.push(from.clone()),
                        _ => {}
                    }
                }
                match did {
                    // (in the way of each other, or changed meanwhile: once more)
                    Ok(false) if more => left += 1,
                    Err(e) if [404, 409, 412].contains(&e.status) && more => left += 1,
                    Err(e) if e.status == 0 || e.status == 401 || e.wait.is_some() => {
                        return Err(e);
                    }
                    r => {
                        let r = match r {
                            Ok(false) if s.what != Do::Clear => Err(No {
                                status: 412,
                                wait: None,
                                words: words(412),
                            }),
                            r => r,
                        };
                        left += usize::from(s.works());
                        did_some |= r == Ok(true);
                        // (a folder that's still in use isn't worth a word)
                        if s.told() && (&s.what, &r) != (&Do::Clear, &Ok(false)) {
                            say(&s, r.map(|_| ()));
                        }
                        told.insert(s);
                    }
                }
            }
            if left == 0 || !more {
                break;
            }
        }
        // (folders that had to be made on the way, and got into the way of the real ones)
        for p in pushed.into_inner() {
            if (b.go)() && self.hollow(&p).unwrap_or(false) {
                let _ = self.delete(&p, "");
            }
        }
        Ok(())
    }

    /// Whether it's done. By the time it's a step's turn something else may be at its place, so each looks first
    /// whether it's still the right one.
    fn step(&self, s: &Step, round: usize, b: &Back, pushed: &RefCell<Vec<String>>) -> Got<bool> {
        let id = Some(&s.id[..]);
        let still = || self.one(&s.path).map(|e| e.id == s.id);
        match &s.what {
            // (where a file and a folder had the same name one after the other, one goes a level deeper)
            Do::SetAside(from) => match self.put_at(from, id, &s.path, true) {
                Err(e) if e.status == 409 => {
                    let top = s.path.strip_suffix(from.as_str()).unwrap_or_default();
                    self.put_at(from, id, &format!("{top}2/{from}"), true)
                }
                r => r,
            },
            Do::MoveBack(from) => {
                if self.put_at(from, id, &s.path, false)? {
                    return Ok(true);
                }
                if round == 0 {
                    return Ok(false);
                }
                // (only one folder goes back, and that's not in it: what has the place now keeps it)
                if !within(&s.path, b.inside) {
                    return self.put_at(from, id, &s.path, true);
                }
                // (what's there wasn't there then, whatever it is: it goes on from its new name)
                let to = format!("{}{LET_GO}", s.path);
                pushed
                    .borrow_mut()
                    .extend(self.put_to(&s.path, None, &to, true)?);
                self.put_at(from, id, &s.path, false)
            }
            Do::BringBack => {
                let all = self.in_bin()?;
                match all.iter().find(|x| x.id == s.id) {
                    Some(x) => self.bring_back(x).map(|_| true),
                    None => Ok(false),
                }
            }
            Do::Older(v) | Do::EvenOlder(v, _) => {
                // (wherever it is: another one may have its place)
                let mut is = self.one(&s.path);
                if is
                    .as_ref()
                    .map_or_else(|e| e.status == 404, |e| e.id != s.id)
                    && let Some((at, _)) = self
                        .find_with_kind(std::slice::from_ref(&s.id))?
                        .remove(&s.id)
                {
                    is = self.one(&at);
                }
                let is = is?;
                Ok(is.id == s.id && self.to_version(&is, v, b.ahead).map(|_| true)?)
            }
            // (the server can't be told "only if it's still empty", but what's deleted goes into the recycle bin)
            Do::Clear => {
                let (is, inside) = self.list(&s.path)?;
                match is.folder && is.id == s.id && inside.is_empty() {
                    true => self.delete(&s.path, "").map(|_| true),
                    false => Ok(false),
                }
            }
            Do::BinAgain => Ok(still()? && self.delete(&s.path, "").map(|_| true)?),
            Do::LetGo if s.path.ends_with(LET_GO) => Ok(true),
            Do::LetGo => self.put_at(&s.path, id, &format!("{}{LET_GO}", s.path), true),
            Do::Gone | Do::NoVersion | Do::NotSure => Ok(true),
        }
    }

    /// Moves it, if it's the one with this id. `any`: under another name if that's taken; else that's false.
    fn put_at(&self, from: &str, id: Option<&str>, to: &str, any: bool) -> Got<bool> {
        self.put_to(from, id, to, any).map(|p| p.is_some())
    }

    /// The same, and says where it is then.
    fn put_to(&self, from: &str, id: Option<&str>, to: &str, any: bool) -> Got<Option<String>> {
        // (the server compares files only)
        let is = self.one(from)?;
        if id.is_some_and(|id| id != is.id) {
            return Ok(None);
        }
        if let Some((up, _)) = to.rsplit_once('/') {
            self.make_folder(up)?;
        }
        let etag = if is.folder { "" } else { &is.etag };
        for n in 1..100 {
            let to = match (n, to.rsplit_once('.')) {
                (1, _) => to.to_string(),
                (n, Some((a, b))) if !b.contains('/') => format!("{a} ({n}).{b}"),
                (n, _) => format!("{to} ({n})"),
            };
            match self.move_to(from, etag, &to) {
                Err(e) if e.status == 412 && self.one(&to).is_ok() => {
                    if !any {
                        return Ok(None);
                    }
                }
                r => return r.map(|_| Some(to)),
            }
        }
        Ok(None)
    }

    /// Whether there's no file in it, however deep.
    fn hollow(&self, path: &str) -> Got<bool> {
        let (is, inside) = self.list(path)?;
        for e in &inside {
            if !e.folder || !self.hollow(&e.path)? {
                return Ok(false);
            }
        }
        Ok(is.folder)
    }
}

/// None: the server doesn't have that at all (its app for it is off).
fn none_there<T>(r: Got<T>) -> Got<Option<T>> {
    match r {
        Err(e) if [403, 404, 405, 501].contains(&e.status) => Ok(None),
        r => r.map(Some),
    }
}

/// Tries it again a few times when the server is busy or out of reach.
fn patient<T>(go: &dyn Fn() -> bool, work: impl Fn() -> Got<T>) -> Got<T> {
    for wait in [2, 5, 15, 30] {
        match work() {
            Err(e) if [0, 423, 429, 502, 503, 504].contains(&e.status) => {
                let long = e.wait.unwrap_or(Duration::from_secs(wait));
                let end = std::time::Instant::now() + long.min(Duration::from_secs(60));
                while go() && std::time::Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(200));
                }
                if !go() {
                    return Err(e);
                }
            }
            r => return r,
        }
    }
    work()
}

/// In the account's folder.
pub(super) const WENT_BACK: &str = "went-back.jsonl";

/// At the end of a name for a moment, for what's in the place of another one.
const LET_GO: &str = " (going back)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_date() {
        assert_eq!(seconds("2026-12-24T08:35:57+00:00"), Some(1_798_101_357));
        assert_eq!(seconds("2026-12-24T18:35:57+10:00"), Some(1_798_101_357));
        assert_eq!(seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(seconds("2024-02-29T00:00:00+00:00"), Some(1_709_164_800));
        assert_eq!(seconds("today"), None);
    }

    fn event(id: &str, what: What, path: &str) -> Event {
        Event {
            when: 0,
            what,
            id: id.into(),
            path: path.into(),
            before: None,
        }
    }

    #[test]
    fn knows_where_things_were_last() {
        let moved = |from: &str| What::Moved(from.into());
        let was = before(&[
            event("1", What::Changed, "a/x.txt"),
            event("2", What::Deleted, "a/x2.txt"),
            event("9", moved("a"), "b"),
            event("9", What::Deleted, "b"),
            event("8", moved("c"), "b"),
            event("8", moved("b"), "d"),
        ]);
        let last = |id: &str| &was.iter().find(|w| w.id == id).unwrap().last[..];
        // (in the folder that went away as "b", not in the other one that had its name afterwards)
        assert_eq!((last("1"), last("9")), ("b/x.txt", "b"));
        assert_eq!((last("2"), last("8")), ("a/x2.txt", "d"));
    }

    #[test]
    fn knows_where_things_were() {
        let moved = |from: &str| What::Moved(from.into());
        let was = before(&[
            event("1", moved("a.txt"), "b.txt"),
            event("9", moved("d"), "e"),
            event("2", What::Changed, "e/x.txt"),
            event("1", What::Deleted, "b.txt"),
            event("3", What::New, "e/new.txt"),
            event("9", moved("e"), "f/e"),
            event("4", What::Deleted, "f/e/deep/y.txt"),
            event("2", moved("f/e/x.txt"), "x.txt"),
        ]);
        let of = |id: &str| was.iter().find(|w| w.id == id).unwrap();
        assert_eq!(of("1").path.as_deref(), Some("a.txt"));
        assert_eq!(of("9").path.as_deref(), Some("d"));
        assert_eq!(of("2").path.as_deref(), Some("d/x.txt"));
        assert!(of("2").changed && !of("1").changed);
        assert_eq!(of("2").last, "x.txt");
        assert_eq!(of("3").path, None);
        assert_eq!(of("4").path.as_deref(), Some("d/deep/y.txt"));
        // what came out of the recycle bin in a folder wasn't there either, wherever that folder went
        let was = before(&[
            event("1", What::Restored, "a"),
            event("1", moved("a"), "b"),
            event("2", moved("b/x"), "x"),
            event("3", moved("bb"), "c"),
        ]);
        let paths: Vec<_> = was.iter().map(|w| w.path.as_deref()).collect();
        assert_eq!(paths, [None, None, Some("bb")]);
        assert!(was[0].binned && !was[1].binned);
    }
}

#[cfg(test)]
mod reader {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    fn ev(when: i64, id: &str, what: What, path: &str) -> Event {
        Event {
            when,
            what,
            id: id.into(),
            path: path.into(),
            before: None,
        }
    }

    /// A new folder that was deleted again, and an old one that got its name: what's in the old one isn't new.
    #[test]
    fn a_deleted_new_folders_name_says_nothing_of_the_next_one() {
        let was = before(&[
            ev(1, "1", What::New, "Trips"),
            ev(2, "1", What::Deleted, "Trips"),
            ev(3, "2", What::Moved("Trips 2026".into()), "Trips"),
            ev(4, "3", What::Changed, "Trips/plan.txt"),
        ]);
        let plan = was.iter().find(|w| w.id == "3").unwrap();
        assert_eq!(plan.path.as_deref(), Some("Trips 2026/plan.txt"));
    }

    /// A little server: `answer` gets "METHOD path" and says (status, body), or None: it hangs up.
    fn server(
        answer: impl Fn(&str) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let (h, answer) = (heard.clone(), Arc::new(answer));
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (h, answer) = (h.clone(), answer.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let mut first = String::new();
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut long = 0;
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
                        let mut b = vec![0; long];
                        r.read_exact(&mut b).unwrap();
                        let what: Vec<&str> = first.split(' ').take(2).collect();
                        let what = what.join(" ");
                        h.lock().unwrap().push(what.clone());
                        let Some((n, body)) = answer(&what) else {
                            return;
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
        (at, heard)
    }

    fn account(server: String, user: &str) -> Account {
        Account {
            server,
            login: user.into(),
            user: user.into(),
            name: String::new(),
            certificate: None,
            tailscale: false,
            password: String::new(),
        }
    }

    /// The answer to a restore gets lost: it's done again, and what the file was before must still be known.
    #[test]
    fn a_lost_answer_does_not_lose_the_way_back() {
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d = done.clone();
        let (at, heard) = server(move |q| {
            let restored = d.load(std::sync::atomic::Ordering::SeqCst);
            if q.starts_with("PROPFIND") {
                let date = if restored {
                    "Thu, 02 Jan 2020 03:04:05 GMT"
                } else {
                    "Thu, 02 Jan 2025 03:04:05 GMT"
                };
                return Some((
                    207,
                    format!(
                        r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o"><d:response><d:href>/remote.php/dav/files/lost/a.txt</d:href><d:propstat><d:prop><d:getlastmodified>{date}</d:getlastmodified><oc:fileid>7</oc:fileid></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#
                    ),
                ));
            }
            d.store(true, std::sync::atomic::Ordering::SeqCst);
            restored.then(|| (201, String::new()))
        });
        let a = account(at, &format!("lost{}", std::process::id()));
        let s = Step {
            id: "7".into(),
            path: "a.txt".into(),
            what: Do::Older("1577934245".into()),
        };
        let r = patient(&|| true, || {
            let b = Back {
                to: 0,
                ahead: 0,
                inside: "",
                aside: "x",
                date: &|_| None,
                go: &|| true,
            };
            a.step(&s, 0, &b, &RefCell::default())
        });
        println!("{r:?} {:?}", heard.lock().unwrap());
        let known = a.went_back();
        let _ = std::fs::remove_dir_all(a.folder());
        assert_eq!(r, Ok(true));
        assert_eq!(known[0].before, http_date("Thu, 02 Jan 2025 03:04:05 GMT"));
    }

    // ---- the third reader's ----

    /// Deleted by mistake, brought back, and worked on: what's in that folder was there all along.
    #[test]
    fn what_is_changed_in_a_folder_that_came_back_isnt_new() {
        let was = before(&[
            ev(1, "1", What::Deleted, "Docs"),
            ev(2, "1", What::Restored, "Docs"),
            ev(3, "2", What::Changed, "Docs/a.txt"),
        ]);
        println!("{was:?}");
        let a = was.iter().find(|w| w.id == "2").unwrap();
        assert_eq!(a.path.as_deref(), Some("Docs/a.txt"));
    }

    fn told_of(href: &str, date: &str, id: &str, folder: bool) -> String {
        let kind = if folder { "<d:collection/>" } else { "" };
        format!(
            r#"<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getlastmodified>{date}</d:getlastmodified><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
        )
    }

    fn many(all: &[String]) -> Option<(u16, String)> {
        Some((
            207,
            format!(
                r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o">{}</d:multistatus>"#,
                all.concat()
            ),
        ))
    }

    /// Too far back at first (to the version of the 1st), and then to the 7th, when it was the one of the 5th.
    #[test]
    fn too_far_and_then_less_far_finds_the_one_in_between() {
        let (d1, d5, d10) = (
            "Tue, 01 Dec 2026 00:00:00 GMT",
            "Sat, 05 Dec 2026 00:00:00 GMT",
            "Thu, 10 Dec 2026 00:00:00 GMT",
        );
        let at = |d: &str| http_date(d).unwrap();
        let me = format!("far{}", std::process::id());
        let u = me.clone();
        let (at_server, _) = server(move |q| {
            let files = format!("/remote.php/dav/files/{u}/");
            let versions = format!("/remote.php/dav/versions/{u}/versions/7");
            if q.starts_with("SEARCH") {
                return many(&[told_of(&format!("{files}a.txt"), d1, "7", false)]);
            }
            if q == format!("PROPFIND {files}") {
                return many(&[
                    told_of(&files, d1, "1", true),
                    told_of(&format!("{files}a.txt"), d1, "7", false),
                ]);
            }
            if q == format!("PROPFIND {files}a.txt") {
                return many(&[told_of(&format!("{files}a.txt"), d1, "7", false)]);
            }
            if q == format!("PROPFIND {versions}") {
                let one = |d: &str| told_of(&format!("{versions}/{}", at(d)), d, "9", false);
                return many(&[
                    told_of(&versions, d1, "8", true),
                    one(d10),
                    one(d5),
                    one(d1),
                ]);
            }
            if q.contains("shared_with_me") {
                return Some((200, r#"{"ocs":{"data":[]}}"#.into()));
            }
            Some((404, String::new()))
        });
        let a = account(at_server, &me);
        // (what the first time left behind)
        let present = Entry {
            id: "7".into(),
            path: "a.txt".into(),
            modified: at(d10),
            ..Entry::default()
        };
        a.goes_back(&present, &at(d1).to_string(), 0);
        let to = at("Mon, 07 Dec 2026 00:00:00 GMT");
        let mut events = vec![ev(at(d10), "7", What::Changed, "a.txt")];
        events.extend(a.went_back());
        let steps = a.way_back(
            &events,
            &Back {
                to,
                ahead: 0,
                inside: "",
                aside: "Newer",
                date: &|_| None,
                go: &|| true,
            },
        );
        let _ = std::fs::remove_dir_all(a.folder());
        println!("{steps:?}");
        assert_eq!(steps.unwrap()[0].what, Do::Older(at(d5).to_string()));
    }
}

#[cfg(test)]
mod reader3 {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    fn ev(when: i64, id: &str, what: What, path: &str) -> Event {
        Event {
            when,
            what,
            id: id.into(),
            path: path.into(),
            before: None,
        }
    }

    fn path_then(events: &[Event], id: &str) -> Option<String> {
        let was = before(events);
        was.into_iter().find(|w| w.id == id).unwrap().path
    }

    /// Someone makes a folder "Archive", moves an old folder into it, and works on a file in there.
    #[test]
    fn what_is_changed_in_an_old_folder_in_a_new_one_isnt_new() {
        let all = [
            ev(1, "10", What::New, "Archive"),
            ev(2, "1", What::Moved("Docs".into()), "Archive/Docs"),
            ev(3, "2", What::Changed, "Archive/Docs/a.txt"),
        ];
        assert_eq!(path_then(&all, "2").as_deref(), Some("Docs/a.txt"));
    }

    /// The same, and the file is deleted there: it has to come back.
    #[test]
    fn what_is_deleted_in_an_old_folder_in_a_new_one_was_there() {
        let all = [
            ev(1, "10", What::New, "Archive"),
            ev(2, "1", What::Moved("Docs".into()), "Archive/Docs"),
            ev(3, "2", What::Deleted, "Archive/Docs/a.txt"),
        ];
        assert_eq!(path_then(&all, "2").as_deref(), Some("Docs/a.txt"));
    }

    /// Nextcloud gives what comes back another name when its own is taken by then.
    #[test]
    fn what_is_changed_in_a_folder_that_came_back_under_another_name() {
        let all = [
            ev(1, "1", What::Deleted, "Docs"),
            ev(2, "5", What::New, "Docs"),
            ev(3, "1", What::Restored, "Docs (restored)"),
            ev(4, "2", What::Changed, "Docs (restored)/a.txt"),
        ];
        assert_eq!(path_then(&all, "2").as_deref(), Some("Docs/a.txt"));
    }

    /// What the server finds by its ids: (path, id, folder).
    fn home(me: &str, all: &'static [(&'static str, &'static str, bool)]) -> Account {
        let u = me.to_string();
        let d = "Thu, 10 Dec 2026 00:00:00 GMT";
        let (at, _) = server(move |q| {
            let files = format!("/remote.php/dav/files/{u}/");
            let one = |p: &str, id: &str, f: bool| told_of(&format!("{files}{p}"), d, id, f);
            if q.starts_with("SEARCH") {
                let v: Vec<_> = all.iter().map(|(p, i, f)| one(p, i, *f)).collect();
                return many(&v);
            }
            if q == format!("PROPFIND {files}") {
                return many(&[one("", "99", true)]);
            }
            if let Some((p, i, f)) = all.iter().find(|x| q == format!("PROPFIND {files}{}", x.0)) {
                return many(&[one(p, i, *f)]);
            }
            if q.contains("/trashbin/") {
                return many(&[]);
            }
            if q.contains("shared_with_me") {
                return Some((200, r#"{"ocs":{"data":[]}}"#.into()));
            }
            Some((404, String::new()))
        });
        account(at, me)
    }

    fn steps(a: &Account, events: &[Event]) -> Vec<Step> {
        let b = Back {
            to: 0,
            ahead: 0,
            inside: "",
            aside: "Newer",
            date: &|_| None,
            go: &|| true,
        };
        let r = a.way_back(events, &b).unwrap();
        println!("{r:?}");
        r
    }

    /// Going back sets the old file aside as if it were new.
    #[test]
    fn an_old_file_in_a_moved_folder_isnt_set_aside() {
        let a = home(
            &format!("moved{}", std::process::id()),
            &[
                ("Archive", "10", true),
                ("Archive/Docs", "1", true),
                ("Archive/Docs/a.txt", "2", false),
            ],
        );
        let r = steps(
            &a,
            &[
                ev(1, "10", What::New, "Archive"),
                ev(2, "1", What::Moved("Docs".into()), "Archive/Docs"),
                ev(3, "2", What::Changed, "Archive/Docs/a.txt"),
            ],
        );
        assert!(!r.iter().any(|s| matches!(s.what, Do::SetAside(_))));
    }

    /// Undoing it: "Docs" was in the recycle bin with "a.txt" in it, came back, and "a.txt" went to an older version.
    #[test]
    fn undone_what_was_in_the_bin_goes_back_there_whole() {
        let a = home(
            &format!("undo{}", std::process::id()),
            &[("Docs", "1", true), ("Docs/a.txt", "2", false)],
        );
        let r = steps(
            &a,
            &[
                ev(1, "1", What::Restored, "Docs"),
                ev(2, "2", What::Changed, "Docs/a.txt"),
            ],
        );
        assert!(!r.iter().any(|s| matches!(s.what, Do::SetAside(_))));
    }

    fn server(
        answer: impl Fn(&str) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let (h, answer) = (heard.clone(), Arc::new(answer));
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (h, answer) = (h.clone(), answer.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let mut first = String::new();
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut long = 0;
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
                        let mut b = vec![0; long];
                        r.read_exact(&mut b).unwrap();
                        let what: Vec<&str> = first.split(' ').take(2).collect();
                        let what = what.join(" ");
                        h.lock().unwrap().push(what.clone());
                        let Some((n, body)) = answer(&what) else {
                            return;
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
        (at, heard)
    }

    fn account(server: String, user: &str) -> Account {
        Account {
            server,
            login: user.into(),
            user: user.into(),
            name: String::new(),
            certificate: None,
            tailscale: false,
            password: String::new(),
        }
    }

    fn told_of(href: &str, date: &str, id: &str, folder: bool) -> String {
        let kind = if folder { "<d:collection/>" } else { "" };
        format!(
            r#"<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getlastmodified>{date}</d:getlastmodified><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
        )
    }

    fn many(all: &[String]) -> Option<(u16, String)> {
        Some((
            207,
            format!(
                r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o">{}</d:multistatus>"#,
                all.concat()
            ),
        ))
    }
}

#[cfg(test)]
mod reader4 {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    fn ev(when: i64, id: &str, what: What, path: &str) -> Event {
        Event {
            when,
            what,
            id: id.into(),
            path: path.into(),
            before: None,
        }
    }

    fn server(
        answer: impl Fn(&str) -> Option<(u16, String)> + Send + Sync + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let (h, answer) = (heard.clone(), Arc::new(answer));
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (h, answer) = (h.clone(), answer.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let mut first = String::new();
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut long = 0;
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
                        let mut b = vec![0; long];
                        r.read_exact(&mut b).unwrap();
                        let what: Vec<&str> = first.split(' ').take(2).collect();
                        let what = what.join(" ");
                        h.lock().unwrap().push(what.clone());
                        let Some((n, body)) = answer(&what) else {
                            return;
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
        (at, heard)
    }

    fn account(server: String, user: &str) -> Account {
        Account {
            server,
            login: user.into(),
            user: user.into(),
            name: String::new(),
            certificate: None,
            tailscale: false,
            password: String::new(),
        }
    }

    fn told_of(href: &str, date: i64, id: &str, folder: bool) -> String {
        let kind = if folder { "<d:collection/>" } else { "" };
        let day = date / 86_400;
        // (all dates here are in December 2026, at midnight)
        let date = format!("Thu, {:02} Dec 2026 00:00:00 GMT", day - DAY0 + 1);
        format!(
            r#"<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:getlastmodified>{date}</d:getlastmodified><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
        )
    }

    /// 1 December 2026
    const DAY0: i64 = 20_788;
    fn day(n: i64) -> i64 {
        (DAY0 + n - 1) * 86_400
    }

    fn many(all: &[String]) -> Option<(u16, String)> {
        Some((
            207,
            format!(
                r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o">{}</d:multistatus>"#,
                all.concat()
            ),
        ))
    }

    /// One file, "a.txt", its date and its versions as they are now. `lists`: whether the present one is listed with them.
    fn one_file(
        me: &str,
        now: i64,
        kept: &[i64],
        lists: bool,
    ) -> (Account, Arc<Mutex<Vec<String>>>) {
        let u = me.to_string();
        let is = Mutex::new((now, kept.to_vec()));
        let (at, heard) = server(move |q| {
            let mut is = is.lock().unwrap();
            let files = format!("/remote.php/dav/files/{u}/");
            let versions = format!("/remote.php/dav/versions/{u}/versions/7");
            let file = told_of(&format!("{files}a.txt"), is.0, "7", false);
            if q.starts_with("SEARCH") || q == format!("PROPFIND {files}a.txt") {
                return many(&[file]);
            }
            if q == format!("PROPFIND {files}") {
                return many(&[told_of(&files, is.0, "1", true), file]);
            }
            if q == format!("PROPFIND {versions}") {
                let mut all = is.1.clone();
                if lists {
                    all.push(is.0);
                }
                let one = |d: &i64| told_of(&format!("{versions}/{d}"), *d, "9", false);
                let mut v = vec![told_of(&versions, is.0, "8", true)];
                v.extend(all.iter().map(one));
                return many(&v);
            }
            if let Some(v) = q.strip_prefix(&format!("MOVE {versions}/")) {
                let v: i64 = v.parse().unwrap();
                let was = is.0;
                is.1.retain(|x| *x != v);
                is.1.push(was);
                is.0 = v;
                return Some((201, String::new()));
            }
            if q.contains("shared_with_me") {
                return Some((200, r#"{"ocs":{"data":[]}}"#.into()));
            }
            Some((404, String::new()))
        });
        (account(at, me), heard)
    }

    fn moves(heard: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        let h = heard.lock().unwrap();
        let m = h.iter().filter(|q| q.starts_with("MOVE"));
        m.map(|q| q.rsplit('/').next().unwrap().to_string())
            .collect()
    }

    /// The file of the 20th goes back to the 10th, when it was the one of the 9th. The server kept only every few of its
    /// versions (it thins them out), and that one isn't among them.
    fn thinned(lists: bool) {
        let me = format!("thin{lists}{}", std::process::id());
        let (a, heard) = one_file(&me, day(20), &[day(7), day(5), day(3), day(1)], lists);
        let to = day(10);
        let b = Back {
            to,
            ahead: 0,
            inside: "",
            aside: "Newer",
            date: &|_| {
                Some(Noted {
                    date: day(9),
                    seen: day(9),
                    dates: vec![(day(9), day(9))],
                })
            },
            go: &|| true,
        };
        let events = [ev(day(20), "7", What::Changed, "a.txt")];
        println!("shown: {:?}", a.way_back(&events, &b));
        let mut said = Vec::new();
        a.go_back(&events, &b, &mut |s, r| said.push((s.what.clone(), r)))
            .unwrap();
        println!("said: {said:?}\nasked for: {:?}", moves(&heard));
        let again = a.way_back(&events, &b);
        println!("looked at again: {again:?}");
        let _ = std::fs::remove_dir_all(a.folder());
        assert_eq!(
            moves(&heard),
            [day(7).to_string()],
            "one version back, once"
        );
        assert_eq!(again.unwrap(), [], "nothing is left to do");
    }

    /// (The twenty-first round.) The laptop was off from the 4th to the 13th. On the 10th a phone changed the file. When the
    /// laptop came back, it heard of that and wrote it down, and on the 20th the file was changed once more. Back to the 12th
    /// it's the one of the 10th, not that of the 3rd.
    #[test]
    fn changed_while_this_computer_was_off_and_heard_of_later() {
        let me = format!("off{}", std::process::id());
        let (a, _) = one_file(&me, day(20), &[day(10), day(3)], true);
        let b = Back {
            to: day(12),
            ahead: 0,
            inside: "",
            aside: "Newer",
            date: &|_| {
                Some(Noted {
                    date: day(3),
                    seen: day(3) + 60,
                    dates: vec![
                        (day(3), day(3) + 60),
                        (day(10), day(13)),
                        (day(20), day(20) + 60),
                    ],
                })
            },
            go: &|| true,
        };
        let steps = a.way_back(&[ev(day(20), "7", What::Changed, "a.txt")], &b);
        let _ = std::fs::remove_dir_all(a.folder());
        let steps = steps.unwrap();
        assert_eq!(steps[0].what, Do::Older(day(10).to_string()), "{steps:?}");
    }

    /// (The twenty-second round.) The same, only that on the 12th, after the time to go back to, the file got another name.
    /// That says nothing about when what's in it came.
    #[test]
    fn changed_while_this_computer_was_off_and_renamed_before_it_heard_of_that() {
        let me = format!("name{}", std::process::id());
        let (a, _) = one_file(&me, day(20), &[day(10), day(3)], true);
        let b = Back {
            to: day(11),
            ahead: 0,
            inside: "",
            aside: "Newer",
            date: &|_| {
                Some(Noted {
                    date: day(3),
                    seen: day(3) + 60,
                    dates: vec![
                        (day(3), day(3) + 60),
                        (day(10), day(13)),
                        (day(20), day(20) + 60),
                    ],
                })
            },
            go: &|| true,
        };
        let events = [
            ev(day(12), "7", What::Moved("b.txt".into()), "a.txt"),
            ev(day(20), "7", What::Changed, "a.txt"),
        ];
        let steps = a.way_back(&events, &b);
        let _ = std::fs::remove_dir_all(a.folder());
        let steps = steps.unwrap();
        let older = steps.iter().find(|s| matches!(s.what, Do::Older(_)));
        assert_eq!(
            older.map(|s| &s.what),
            Some(&Do::Older(day(10).to_string())),
            "{steps:?}"
        );
    }

    #[test]
    fn a_version_that_was_thinned_out_listed() {
        thinned(true);
    }

    #[test]
    fn a_version_that_was_thinned_out_not_listed() {
        thinned(false);
    }

    /// Someone made a copy of a big folder in the browser: the server tells of the folder, and of nothing in it.
    #[test]
    fn a_copied_folder_is_told_of() {
        let me = format!("copied{}", std::process::id());
        let u = me.clone();
        let (at, _) = server(move |q| {
            let files = format!("/remote.php/dav/files/{u}/");
            let copy = told_of(&format!("{files}Photos copy"), day(20), "5", true);
            if q.starts_with("SEARCH") {
                return many(&[copy]);
            }
            if q == format!("PROPFIND {files}") {
                return many(&[told_of(&files, day(20), "1", true), copy]);
            }
            if q == format!("PROPFIND {files}Photos%20copy") {
                return many(&[
                    copy,
                    told_of(&format!("{files}Photos%20copy/1.jpg"), day(2), "6", false),
                ]);
            }
            if q.contains("shared_with_me") {
                return Some((200, r#"{"ocs":{"data":[]}}"#.into()));
            }
            Some((404, String::new()))
        });
        let a = account(at, &me);
        let b = Back {
            to: day(10),
            ahead: 0,
            inside: "",
            aside: "Newer",
            date: &|_| None,
            go: &|| true,
        };
        let events = [ev(day(20), "5", What::New, "Photos copy")];
        let shown = a.way_back(&events, &b).unwrap();
        println!("shown: {shown:?}");
        let mut said = Vec::new();
        a.go_back(&events, &b, &mut |s, r| said.push((s.clone(), r)))
            .unwrap();
        println!("said: {said:?}");
        let _ = std::fs::remove_dir_all(a.folder());
        assert!(!said.is_empty(), "it's still there, and nobody is told");
    }

    /// Worked on, deleted, brought back, the folder renamed, and deleted again: it's all in the recycle bin.
    #[test]
    fn what_went_with_a_folder_that_had_come_back_isnt_gone_for_good() {
        let me = format!("twice{}", std::process::id());
        let u = me.clone();
        let (at, _) = server(move |q| {
            let files = format!("/remote.php/dav/files/{u}/");
            if q.starts_with("SEARCH") {
                return many(&[]);
            }
            if q == format!("PROPFIND {files}") {
                return many(&[told_of(&files, day(20), "99", true)]);
            }
            if q.contains("/trashbin/") {
                return Some((
                    207,
                    format!(
                        r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o" xmlns:nc="n"><d:response><d:href>/remote.php/dav/trashbin/{u}/trash/E.d1</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype><oc:fileid>1</oc:fileid><nc:trashbin-original-location>E</nc:trashbin-original-location><nc:trashbin-deletion-time>{}</nc:trashbin-deletion-time></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#,
                        day(16)
                    ),
                ));
            }
            if q.contains("shared_with_me") {
                return Some((200, r#"{"ocs":{"data":[]}}"#.into()));
            }
            Some((404, String::new()))
        });
        let a = account(at, &me);
        let b = Back {
            to: day(10),
            ahead: 0,
            inside: "",
            aside: "Newer",
            date: &|_| None,
            go: &|| true,
        };
        let events = [
            ev(day(12), "2", What::Changed, "D/f.txt"),
            ev(day(13), "1", What::Deleted, "D"),
            ev(day(14), "1", What::Restored, "D"),
            ev(day(15), "1", What::Moved("D".into()), "E"),
            ev(day(16), "1", What::Deleted, "E"),
        ];
        let r = a.way_back(&events, &b).unwrap();
        println!("{r:?}");
        assert!(!r.iter().any(|s| s.what == Do::Gone));
    }
}

#[cfg(test)]
mod reader5 {
    use super::*;
    use std::collections::BTreeMap as Map;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Debug)]
    struct Node {
        up: u64, // 0: the top; u64::MAX: in the bin
        name: String,
        dir: bool,
        m: i64,
        versions: Vec<i64>,
    }
    #[derive(Default)]
    struct World {
        now: i64,
        next: u64,
        n: Map<u64, Node>,
        bin: Vec<(u64, String, i64)>,
        events: Vec<Event>,
        log: Vec<String>,
        kinds: Map<u64, &'static str>,
        went: Vec<Event>,
    }
    const BIN: u64 = u64::MAX;
    impl World {
        fn new() -> Self {
            World {
                now: 1_700_000_000,
                next: 10,
                ..Default::default()
            }
        }
        fn path(&self, id: u64) -> Option<String> {
            let n = self.n.get(&id)?;
            match n.up {
                0 => Some(n.name.clone()),
                BIN => None,
                up => Some(format!("{}/{}", self.path(up)?, n.name)),
            }
        }
        fn child(&self, up: u64, name: &str) -> Option<u64> {
            self.n
                .iter()
                .find(|(_, n)| n.up == up && n.name == name)
                .map(|x| *x.0)
        }
        fn at(&self, p: &str) -> Option<u64> {
            p.split('/')
                .filter(|x| !x.is_empty())
                .try_fold(0, |up, x| self.child(up, x))
        }
        fn tell(&mut self, id: u64, what: What, path: String) {
            let when = self.now;
            self.log.push(format!("{when} {id} {what:?} {path}"));
            self.events.push(Event {
                when,
                what,
                id: id.to_string(),
                path,
                before: None,
            });
        }
        fn tick(&mut self) {
            self.now += 3;
        }
        fn make(&mut self, up: u64, name: &str, dir: bool) -> Option<u64> {
            if self.child(up, name).is_some() {
                return None;
            }
            self.tick();
            self.next += 1;
            let id = self.next;
            self.n.insert(
                id,
                Node {
                    up,
                    name: name.into(),
                    dir,
                    m: self.now,
                    versions: vec![],
                },
            );
            let p = self.path(id).unwrap();
            self.tell(id, What::New, p);
            Some(id)
        }
        fn write(&mut self, id: u64) {
            self.tick();
            let now = self.now;
            let n = self.n.get_mut(&id).unwrap();
            n.versions.push(n.m);
            n.m = now;
            let p = self.path(id).unwrap();
            self.tell(id, What::Changed, p);
        }
        fn inside(&self, id: u64, of: u64) -> bool {
            let mut i = id;
            loop {
                if i == of {
                    return true;
                }
                match self.n.get(&i) {
                    Some(n) if n.up != 0 && n.up != BIN => i = n.up,
                    _ => return false,
                }
            }
        }
        fn mv(&mut self, id: u64, up: u64, name: &str) -> u16 {
            if self.child(up, name).is_some() {
                return 412;
            }
            if up != 0 && self.inside(up, id) {
                return 409;
            }
            self.tick();
            let from = self.path(id).unwrap();
            let n = self.n.get_mut(&id).unwrap();
            (n.up, n.name) = (up, name.into());
            let to = self.path(id).unwrap();
            self.tell(id, What::Moved(from), to);
            201
        }
        /// The browser's "Copy": the server tells of the top one only.
        fn copy(&mut self, id: u64, up: u64, name: &str) -> Option<u64> {
            if self.child(up, name).is_some() || up != 0 && self.inside(up, id) {
                return None;
            }
            let dir = self.n[&id].dir;
            let top = self.make(up, name, dir)?;
            let mut todo = vec![(id, top)];
            while let Some((from, to)) = todo.pop() {
                let kids: Vec<(u64, Node)> = self
                    .n
                    .iter()
                    .filter(|(_, n)| n.up == from)
                    .map(|(i, n)| (*i, n.clone()))
                    .collect();
                for (k, n) in kids {
                    self.next += 1;
                    self.n.insert(
                        self.next,
                        Node {
                            up: to,
                            versions: vec![],
                            ..n
                        },
                    );
                    todo.push((k, self.next));
                }
            }
            Some(top)
        }
        fn del(&mut self, id: u64) {
            self.tick();
            let p = self.path(id).unwrap();
            self.bin.push((id, p.clone(), self.now));
            self.n.get_mut(&id).unwrap().up = BIN;
            self.tell(id, What::Deleted, p);
        }
        fn restore(&mut self, i: usize) {
            self.tick();
            let (id, from, _) = self.bin.remove(i);
            let (up, name) = from.rsplit_once('/').unwrap_or(("", &from));
            let up = self
                .at(up)
                .filter(|u| *u == 0 || self.n[u].dir)
                .unwrap_or(0);
            let mut to = name.to_string();
            let mut k = 1;
            while self.child(up, &to).is_some() {
                k += 1;
                to = match k {
                    2 => format!("{name} (restored)"),
                    k => format!("{name} (restored {k})"),
                };
            }
            let n = self.n.get_mut(&id).unwrap();
            (n.up, n.name) = (up, to);
            let p = self.path(id).unwrap();
            self.tell(id, What::Restored, p);
        }
        fn all(&self) -> Map<String, (u64, i64)> {
            self.n
                .iter()
                .filter_map(|(id, n)| Some((self.path(*id)?, (*id, if n.dir { 0 } else { n.m }))))
                .collect()
        }
    }

    fn date(t: i64) -> String {
        let r = super::super::desk::rfc3339(t);
        let m: usize = r[5..7].parse().unwrap();
        let m = &"JanFebMarAprMayJunJulAugSepOctNovDec"[(m - 1) * 3..m * 3];
        format!("Mon, {} {m} {} {} GMT", &r[8..10], &r[..4], &r[11..19])
    }

    fn told_of(w: &World, u: &str, id: u64) -> String {
        let (path, dir, m) = match id {
            0 => (String::new(), true, w.now),
            _ => (w.path(id).unwrap(), w.n[&id].dir, w.n[&id].m),
        };
        let kind = if dir { "<d:collection/>" } else { "" };
        let mount = w.kinds.get(&id).unwrap_or(&"");
        format!(
            r#"<d:response><d:href>/remote.php/dav/files/{u}/{}</d:href><d:propstat><d:prop><d:getlastmodified>{}</d:getlastmodified><d:getetag>"{id}-{m}"</d:getetag><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid><nc:mount-type>{mount}</nc:mount-type></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
            in_address(&path),
            date(m)
        )
    }
    fn many(all: String) -> (u16, String) {
        (
            207,
            format!(
                r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o" xmlns:nc="n">{all}</d:multistatus>"#
            ),
        )
    }

    fn answer(
        w: &mut World,
        u: &str,
        how: &str,
        url: &str,
        head: &Map<String, String>,
        body: &str,
    ) -> (u16, String) {
        let none = (404, String::new());
        let files = format!("/remote.php/dav/files/{u}");
        let versions = format!("/remote.php/dav/versions/{u}/versions/");
        let bin = format!("/remote.php/dav/trashbin/{u}/trash");
        if url.contains("shared_with_me") {
            return (200, r#"{"ocs":{"data":[]}}"#.into());
        }
        if how == "SEARCH" {
            let ids: Vec<u64> = body
                .split("<d:literal>")
                .skip(1)
                .map(|x| x.split('<').next().unwrap().parse().unwrap())
                .collect();
            let all = ids
                .into_iter()
                .filter(|i| w.path(*i).is_some())
                .map(|i| told_of(w, u, i))
                .collect();
            return many(all);
        }
        if let Some(p) = url.strip_prefix(&files) {
            let p = decoded(p.trim_matches('/'));
            let up_name = |w: &World, p: &str| {
                let (up, name) = p.rsplit_once('/').unwrap_or(("", p));
                let up = w.at(up).filter(|u| *u == 0 || w.n[u].dir)?;
                Some((up, name.to_string()))
            };
            if how == "MKCOL" {
                let Some((up, name)) = up_name(w, &p) else {
                    return (409, String::new());
                };
                return match w.make(up, &name, true) {
                    Some(_) => (201, String::new()),
                    None => (405, String::new()),
                };
            }
            let Some(id) = w.at(&p) else { return none };
            if let Some(e) = head.get("if-match")
                && id != 0
                && *e != format!("\"{id}-{}\"", w.n[&id].m)
            {
                return (412, String::new());
            }
            match how {
                "PROPFIND" => {
                    let mut s = told_of(w, u, id);
                    if head.get("depth").is_some_and(|d| d == "1") && (id == 0 || w.n[&id].dir) {
                        let kids: Vec<u64> =
                            w.n.iter()
                                .filter(|(_, n)| n.up == id)
                                .map(|x| *x.0)
                                .collect();
                        s.extend(kids.into_iter().map(|k| told_of(w, u, k)));
                    }
                    many(s)
                }
                "DELETE" => {
                    w.del(id);
                    (204, String::new())
                }
                "MOVE" => {
                    let to = head["destination"].split(&files).nth(1).unwrap();
                    let to = decoded(to.trim_matches('/'));
                    let Some((up, name)) = up_name(w, &to) else {
                        return (409, String::new());
                    };
                    (w.mv(id, up, &name), String::new())
                }
                x => panic!("{x}"),
            }
        } else if let Some(p) = url.strip_prefix(&versions) {
            let (id, v) = p.split_once('/').map_or((p, None), |(a, b)| (a, Some(b)));
            let id: u64 = id.parse().unwrap();
            if w.path(id).is_none() {
                return none;
            }
            if how == "PROPFIND" {
                let one = |x: String, t: i64| {
                    format!(
                        r#"<d:response><d:href>{versions}{id}{x}</d:href><d:propstat><d:prop><d:getlastmodified>{}</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
                        date(t)
                    )
                };
                let mut s = one(String::new(), 0);
                for t in &w.n[&id].versions {
                    s += &one(format!("/{t}"), *t);
                }
                return many(s);
            }
            let v: i64 = v.unwrap().parse().unwrap();
            w.tick();
            let now = w.now;
            w.log.push(format!("{now} {id} version {v}"));
            let n = w.n.get_mut(&id).unwrap();
            if !n.versions.contains(&v) {
                return none;
            }
            n.versions.retain(|x| *x != v);
            n.versions.push(n.m);
            let before = Some(n.m);
            n.m = v;
            let path = w.path(id).unwrap();
            w.went.push(Event {
                when: now,
                what: What::Changed,
                id: id.to_string(),
                path,
                before,
            });
            (201, String::new())
        } else if let Some(p) = url.strip_prefix(&bin) {
            if how == "PROPFIND" {
                let mut s = format!(
                    r#"<d:response><d:href>{bin}</d:href><d:propstat><d:prop/><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
                );
                for (id, from, t) in &w.bin {
                    let kind = if w.n[id].dir { "<d:collection/>" } else { "" };
                    s += &format!(
                        r#"<d:response><d:href>{bin}/{id}.d{t}</d:href><d:propstat><d:prop><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid><nc:trashbin-original-location>{from}</nc:trashbin-original-location><nc:trashbin-deletion-time>{t}</nc:trashbin-deletion-time></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
                    );
                }
                return many(s);
            }
            let id: u64 = p
                .trim_matches('/')
                .split('.')
                .next()
                .unwrap()
                .parse()
                .unwrap();
            let Some(i) = w.bin.iter().position(|b| b.0 == id) else {
                return none;
            };
            w.restore(i);
            (201, String::new())
        } else {
            none
        }
    }

    fn serve(w: Arc<Mutex<World>>, u: String) -> Account {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let me = u.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (w, u) = (w.clone(), u.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let mut first = String::new();
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut head = Map::new();
                        loop {
                            let mut l = String::new();
                            r.read_line(&mut l).unwrap();
                            let Some((k, v)) = l.trim().split_once(':') else {
                                break;
                            };
                            head.insert(k.to_lowercase(), v.trim().to_string());
                        }
                        let long = head.get("content-length").map_or(0, |n| n.parse().unwrap());
                        let mut b = vec![0; long];
                        r.read_exact(&mut b).unwrap();
                        let q: Vec<&str> = first.split(' ').collect();
                        let (n, body) = {
                            let mut w = w.lock().unwrap_or_else(|e| e.into_inner());
                            answer(&mut w, &u, q[0], q[1], &head, &String::from_utf8_lossy(&b))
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
        Account {
            server: at,
            login: me.clone(),
            user: me.clone(),
            name: String::new(),
            certificate: None,
            tailscale: false,
            password: String::new(),
        }
    }

    struct Rng(u64);
    impl Rng {
        fn n(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % n.max(1)
        }
    }

    fn some_ops(w: &mut World, r: &mut Rng, many: usize) {
        for _ in 0..many {
            let live: Vec<u64> =
                w.n.keys()
                    .copied()
                    .filter(|i| w.path(*i).is_some())
                    .collect();
            let mut dirs: Vec<u64> = live.iter().copied().filter(|i| w.n[i].dir).collect();
            dirs.push(0);
            let up = dirs[r.n(dirs.len())];
            let name = ["a", "b", "c", "d"][r.n(4)];
            match r.n(if std::env::var("COPY").is_ok() {
                12
            } else {
                10
            }) {
                10 | 11 if !live.is_empty() => drop(w.copy(live[r.n(live.len())], up, name)),
                0 | 1 => drop(w.make(up, name, true)),
                2 | 3 => drop(w.make(up, name, false)),
                4 | 5 if !live.is_empty() => {
                    let id = live[r.n(live.len())];
                    if !w.n[&id].dir {
                        w.write(id)
                    }
                }
                6 | 7 if !live.is_empty() => drop(w.mv(live[r.n(live.len())], up, name)),
                8 if !live.is_empty() => w.del(live[r.n(live.len())]),
                9 if !w.bin.is_empty() => {
                    let i = r.n(w.bin.len());
                    w.restore(i)
                }
                _ => {}
            }
        }
    }

    fn back(
        a: &Account,
        w: &Arc<Mutex<World>>,
        to: i64,
        aside: &str,
    ) -> (Got<()>, Vec<(Step, Got<()>)>) {
        let mut events = w.lock().unwrap().events.clone();
        events.extend(w.lock().unwrap().went.clone());
        events.sort_by_key(|e| e.when);
        events.retain(|e| e.when > to);
        let mut said = Vec::new();
        let r = a.go_back(
            &events,
            &Back {
                to,
                ahead: 0,
                inside: "",
                aside,
                date: &|_| None,
                go: &|| true,
            },
            &mut |s, r| said.push((s.clone(), r)),
        );
        (r, said)
    }

    fn differs(
        then: &Map<String, (u64, i64)>,
        now: &Map<String, (u64, i64)>,
        aside: &[&str],
    ) -> Vec<String> {
        let mut out = Vec::new();
        for (p, x) in then {
            if now.get(p) != Some(x) {
                out.push(format!(
                    "then {p} {x:?}, now {:?} (it's at {:?})",
                    now.get(p),
                    now.iter().find(|n| n.1.0 == x.0)
                ));
            }
        }
        for (p, x) in now {
            if !then.contains_key(p) && !aside.iter().any(|a| within(p, a)) {
                out.push(format!("too much: {p} {x:?}"));
            }
        }
        out
    }

    /// A folder is copied in the browser, and one file in the copy is worked on: then nobody is told of the rest.
    #[test]
    fn a_copied_folder_that_was_worked_in() {
        let mut w = World::new();
        let top = w.make(0, "Template", true).unwrap();
        for n in ["1", "2", "3"] {
            w.make(top, n, false);
        }
        w.tick();
        let (then, to) = (w.all(), w.now);
        let copy = w.copy(top, 0, "Project").unwrap();
        let one = w.child(copy, "1").unwrap();
        w.write(one);
        w.tick();
        let w = Arc::new(Mutex::new(w));
        let a = serve(w.clone(), format!("r5copy{}", std::process::id()));
        let (r, said) = back(&a, &w, to, "Newer");
        let _ = std::fs::remove_dir_all(a.folder());
        println!("{r:?} said {said:?}\n{:#?}", w.lock().unwrap().all());
        let d = differs(&then, &w.lock().unwrap().all(), &["Newer"]);
        assert!(d.is_empty(), "{d:#?}");
    }

    /// A team's folder that whoever looks after the server put into one of this person's own (or of the same name).
    #[test]
    fn a_teams_folder_further_down() {
        let mut w = World::new();
        let work = w.make(0, "Work", true).unwrap();
        let team = w.make(work, "Team", true).unwrap();
        w.kinds.insert(team, "group");
        let plan = w.make(team, "plan.txt", false).unwrap();
        w.kinds.insert(plan, "group");
        w.tick();
        let to = w.now;
        w.write(plan);
        let new = w.make(team, "a colleague's.txt", false).unwrap();
        w.kinds.insert(new, "group");
        w.tick();
        let was = w.all();
        let w = Arc::new(Mutex::new(w));
        let a = serve(w.clone(), format!("r5team{}", std::process::id()));
        let (r, said) = back(&a, &w, to, "Newer");
        let _ = std::fs::remove_dir_all(a.folder());
        println!("{r:?} said {said:?}");
        assert_eq!(was, w.lock().unwrap().all(), "it's the team's");
    }

    #[test]
    fn any_history() {
        let from: u64 = std::env::var("SEED").ok().map_or(1, |s| s.parse().unwrap());
        let many: u64 = std::env::var("MANY")
            .ok()
            .map_or(40, |s| s.parse().unwrap());
        let next = std::sync::atomic::AtomicU64::new(from);
        let bad = Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..12 {
                s.spawn(|| loop {
            let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if seed >= from + many { return }
            let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            for _ in 0..5 { r.n(2); }
            let mut w = World::new();
            some_ops(&mut w, &mut r, 8);
            w.tick();
            let (then, to) = (w.all(), w.now);
            let mark = w.log.len();
            some_ops(&mut w, &mut r, std::env::var("OPS").map_or(5, |s| s.parse().unwrap()));
            let w = Arc::new(Mutex::new(w));
            let a = serve(w.clone(), format!("r5x{seed}y{}", std::process::id()));
            // (this one's own clock counts the time of a version that was gone back to)
            let ahead = |w: &Arc<Mutex<World>>| w.lock().unwrap().now - now();
            let _ = ahead;
            let begin = { let mut w = w.lock().unwrap(); w.tick(); (w.all(), w.now) };
            let mark2 = w.lock().unwrap().log.len();
            let (res, said) = back(&a, &w, to, "Newer 1");
            let mut d = differs(&then, &w.lock().unwrap().all(), &["Newer 1"]);
            if d.is_empty() && std::env::var("UNDO").is_ok() {
                let k = w.lock().unwrap().log.len();
                w.lock().unwrap().log.push("-- undo".into());
                let _ = k;
                let (res, said) = back(&a, &w, begin.1, "Newer 2");
                d = differs(&begin.0, &w.lock().unwrap().all(), &["Newer 1", "Newer 2"]);
                if !d.is_empty() { d.push(format!("undo {res:?} {said:?}")); }
            }
            let g = w.lock().unwrap();
            if res.is_err() || !d.is_empty() {
                bad.lock().unwrap().push((seed, format!("seed {seed}\n before: {:#?}\n since: {:#?}\n going: {:#?}\n {res:?} said {said:?}\n {d:#?}", &g.log[..mark], &g.log[mark..mark2], &g.log[mark2..])));
            }
            drop(g);
            let _ = begin;
            let _ = std::fs::remove_dir_all(a.folder());
        });
            }
        });
        let mut bad = bad.into_inner().unwrap();
        bad.sort_by_key(|b| b.1.len());
        println!(
            "{} of {many} bad: {:?}",
            bad.len(),
            bad.iter().map(|b| b.0).collect::<Vec<_>>()
        );
        for b in bad.iter().take(3) {
            println!("{}", b.1);
        }
        assert!(bad.is_empty());
    }
}

#[cfg(test)]
#[allow(dead_code)]
mod reader6 {
    use super::*;
    use std::collections::BTreeMap as Map;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Debug)]
    struct Node {
        up: u64, // 0: the top; u64::MAX: in the bin
        name: String,
        dir: bool,
        m: i64,
        versions: Vec<i64>,
    }
    #[derive(Default)]
    struct World {
        now: i64,
        next: u64,
        n: Map<u64, Node>,
        bin: Vec<(u64, String, i64)>,
        events: Vec<Event>,
        log: Vec<String>,
        kinds: Map<u64, &'static str>,
        went: Vec<Event>,
    }
    const BIN: u64 = u64::MAX;
    impl World {
        fn new() -> Self {
            World {
                now: 1_700_000_000,
                next: 10,
                ..Default::default()
            }
        }
        fn path(&self, id: u64) -> Option<String> {
            let n = self.n.get(&id)?;
            match n.up {
                0 => Some(n.name.clone()),
                BIN => None,
                up => Some(format!("{}/{}", self.path(up)?, n.name)),
            }
        }
        fn child(&self, up: u64, name: &str) -> Option<u64> {
            self.n
                .iter()
                .find(|(_, n)| n.up == up && n.name == name)
                .map(|x| *x.0)
        }
        fn at(&self, p: &str) -> Option<u64> {
            p.split('/')
                .filter(|x| !x.is_empty())
                .try_fold(0, |up, x| self.child(up, x))
        }
        fn tell(&mut self, id: u64, what: What, path: String) {
            let when = self.now;
            self.log.push(format!("{when} {id} {what:?} {path}"));
            self.events.push(Event {
                when,
                what,
                id: id.to_string(),
                path,
                before: None,
            });
        }
        fn tick(&mut self) {
            self.now += 3;
        }
        fn make(&mut self, up: u64, name: &str, dir: bool) -> Option<u64> {
            if self.child(up, name).is_some() {
                return None;
            }
            self.tick();
            self.next += 1;
            let id = self.next;
            self.n.insert(
                id,
                Node {
                    up,
                    name: name.into(),
                    dir,
                    m: self.now,
                    versions: vec![],
                },
            );
            let p = self.path(id).unwrap();
            self.tell(id, What::New, p);
            Some(id)
        }
        fn write(&mut self, id: u64) {
            self.tick();
            let now = self.now;
            let n = self.n.get_mut(&id).unwrap();
            n.versions.push(n.m);
            n.m = now;
            let p = self.path(id).unwrap();
            self.tell(id, What::Changed, p);
        }
        fn inside(&self, id: u64, of: u64) -> bool {
            let mut i = id;
            loop {
                if i == of {
                    return true;
                }
                match self.n.get(&i) {
                    Some(n) if n.up != 0 && n.up != BIN => i = n.up,
                    _ => return false,
                }
            }
        }
        fn mv(&mut self, id: u64, up: u64, name: &str) -> u16 {
            if self.child(up, name).is_some() {
                return 412;
            }
            if up != 0 && self.inside(up, id) {
                return 409;
            }
            self.tick();
            let from = self.path(id).unwrap();
            let n = self.n.get_mut(&id).unwrap();
            (n.up, n.name) = (up, name.into());
            let to = self.path(id).unwrap();
            self.tell(id, What::Moved(from), to);
            201
        }
        /// The browser's "Copy": the server tells of the top one only.
        fn copy(&mut self, id: u64, up: u64, name: &str) -> Option<u64> {
            if self.child(up, name).is_some() || up != 0 && self.inside(up, id) {
                return None;
            }
            let dir = self.n[&id].dir;
            let top = self.make(up, name, dir)?;
            let mut todo = vec![(id, top)];
            while let Some((from, to)) = todo.pop() {
                let kids: Vec<(u64, Node)> = self
                    .n
                    .iter()
                    .filter(|(_, n)| n.up == from)
                    .map(|(i, n)| (*i, n.clone()))
                    .collect();
                for (k, n) in kids {
                    self.next += 1;
                    self.n.insert(
                        self.next,
                        Node {
                            up: to,
                            versions: vec![],
                            ..n
                        },
                    );
                    todo.push((k, self.next));
                }
            }
            Some(top)
        }
        fn del(&mut self, id: u64) {
            self.tick();
            let p = self.path(id).unwrap();
            self.bin.push((id, p.clone(), self.now));
            self.n.get_mut(&id).unwrap().up = BIN;
            self.tell(id, What::Deleted, p);
        }
        fn restore(&mut self, i: usize) {
            self.tick();
            let (id, from, _) = self.bin.remove(i);
            let (up, name) = from.rsplit_once('/').unwrap_or(("", &from));
            let up = self
                .at(up)
                .filter(|u| *u == 0 || self.n[u].dir)
                .unwrap_or(0);
            let mut to = name.to_string();
            let mut k = 1;
            while self.child(up, &to).is_some() {
                k += 1;
                to = match k {
                    2 => format!("{name} (restored)"),
                    k => format!("{name} (restored {k})"),
                };
            }
            let n = self.n.get_mut(&id).unwrap();
            (n.up, n.name) = (up, to);
            let p = self.path(id).unwrap();
            self.tell(id, What::Restored, p);
        }
        fn all(&self) -> Map<String, (u64, i64)> {
            self.n
                .iter()
                .filter_map(|(id, n)| Some((self.path(*id)?, (*id, if n.dir { 0 } else { n.m }))))
                .collect()
        }
    }

    fn date(t: i64) -> String {
        let r = super::super::desk::rfc3339(t);
        let m: usize = r[5..7].parse().unwrap();
        let m = &"JanFebMarAprMayJunJulAugSepOctNovDec"[(m - 1) * 3..m * 3];
        format!("Mon, {} {m} {} {} GMT", &r[8..10], &r[..4], &r[11..19])
    }

    fn told_of(w: &World, u: &str, id: u64) -> String {
        let (path, dir, m) = match id {
            0 => (String::new(), true, w.now),
            _ => (w.path(id).unwrap(), w.n[&id].dir, w.n[&id].m),
        };
        let kind = if dir { "<d:collection/>" } else { "" };
        let mount = w.kinds.get(&id).unwrap_or(&"");
        format!(
            r#"<d:response><d:href>/remote.php/dav/files/{u}/{}</d:href><d:propstat><d:prop><d:getlastmodified>{}</d:getlastmodified><d:getetag>"{id}-{m}"</d:getetag><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid><nc:mount-type>{mount}</nc:mount-type></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
            in_address(&path),
            date(m)
        )
    }
    fn many(all: String) -> (u16, String) {
        (
            207,
            format!(
                r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o" xmlns:nc="n">{all}</d:multistatus>"#
            ),
        )
    }

    fn answer(
        w: &mut World,
        u: &str,
        how: &str,
        url: &str,
        head: &Map<String, String>,
        body: &str,
    ) -> (u16, String) {
        let none = (404, String::new());
        let files = format!("/remote.php/dav/files/{u}");
        let versions = format!("/remote.php/dav/versions/{u}/versions/");
        let bin = format!("/remote.php/dav/trashbin/{u}/trash");
        if url.contains("shared_with_me") {
            return (200, r#"{"ocs":{"data":[]}}"#.into());
        }
        if how == "SEARCH" {
            let ids: Vec<u64> = body
                .split("<d:literal>")
                .skip(1)
                .map(|x| x.split('<').next().unwrap().parse().unwrap())
                .collect();
            let all = ids
                .into_iter()
                .filter(|i| w.path(*i).is_some())
                .map(|i| told_of(w, u, i))
                .collect();
            return many(all);
        }
        if let Some(p) = url.strip_prefix(&files) {
            let p = decoded(p.trim_matches('/'));
            let up_name = |w: &World, p: &str| {
                let (up, name) = p.rsplit_once('/').unwrap_or(("", p));
                let up = w.at(up).filter(|u| *u == 0 || w.n[u].dir)?;
                Some((up, name.to_string()))
            };
            if how == "MKCOL" {
                let Some((up, name)) = up_name(w, &p) else {
                    return (409, String::new());
                };
                return match w.make(up, &name, true) {
                    Some(_) => (201, String::new()),
                    None => (405, String::new()),
                };
            }
            let Some(id) = w.at(&p) else { return none };
            if let Some(e) = head.get("if-match")
                && id != 0
                && *e != format!("\"{id}-{}\"", w.n[&id].m)
            {
                return (412, String::new());
            }
            match how {
                "PROPFIND" => {
                    let mut s = told_of(w, u, id);
                    if head.get("depth").is_some_and(|d| d == "1") && (id == 0 || w.n[&id].dir) {
                        let kids: Vec<u64> =
                            w.n.iter()
                                .filter(|(_, n)| n.up == id)
                                .map(|x| *x.0)
                                .collect();
                        s.extend(kids.into_iter().map(|k| told_of(w, u, k)));
                    }
                    many(s)
                }
                "DELETE" => {
                    w.del(id);
                    (204, String::new())
                }
                "MOVE" => {
                    let to = head["destination"].split(&files).nth(1).unwrap();
                    let to = decoded(to.trim_matches('/'));
                    let Some((up, name)) = up_name(w, &to) else {
                        return (409, String::new());
                    };
                    (w.mv(id, up, &name), String::new())
                }
                x => panic!("{x}"),
            }
        } else if let Some(p) = url.strip_prefix(&versions) {
            let (id, v) = p.split_once('/').map_or((p, None), |(a, b)| (a, Some(b)));
            let id: u64 = id.parse().unwrap();
            if w.path(id).is_none() {
                return none;
            }
            if how == "PROPFIND" {
                let one = |x: String, t: i64| {
                    format!(
                        r#"<d:response><d:href>{versions}{id}{x}</d:href><d:propstat><d:prop><d:getlastmodified>{}</d:getlastmodified></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#,
                        date(t)
                    )
                };
                let mut s = one(String::new(), 0);
                for t in &w.n[&id].versions {
                    s += &one(format!("/{t}"), *t);
                }
                return many(s);
            }
            let v: i64 = v.unwrap().parse().unwrap();
            w.tick();
            let now = w.now;
            w.log.push(format!("{now} {id} version {v}"));
            let n = w.n.get_mut(&id).unwrap();
            if !n.versions.contains(&v) {
                return none;
            }
            n.versions.retain(|x| *x != v);
            n.versions.push(n.m);
            let before = Some(n.m);
            n.m = v;
            let path = w.path(id).unwrap();
            w.went.push(Event {
                when: now,
                what: What::Changed,
                id: id.to_string(),
                path,
                before,
            });
            (201, String::new())
        } else if let Some(p) = url.strip_prefix(&bin) {
            if how == "PROPFIND" {
                let mut s = format!(
                    r#"<d:response><d:href>{bin}</d:href><d:propstat><d:prop/><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
                );
                for (id, from, t) in &w.bin {
                    let kind = if w.n[id].dir { "<d:collection/>" } else { "" };
                    s += &format!(
                        r#"<d:response><d:href>{bin}/{id}.d{t}</d:href><d:propstat><d:prop><d:resourcetype>{kind}</d:resourcetype><oc:fileid>{id}</oc:fileid><nc:trashbin-original-location>{from}</nc:trashbin-original-location><nc:trashbin-deletion-time>{t}</nc:trashbin-deletion-time></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"#
                    );
                }
                return many(s);
            }
            let id: u64 = p
                .trim_matches('/')
                .split('.')
                .next()
                .unwrap()
                .parse()
                .unwrap();
            let Some(i) = w.bin.iter().position(|b| b.0 == id) else {
                return none;
            };
            w.restore(i);
            (201, String::new())
        } else {
            none
        }
    }

    fn serve(w: Arc<Mutex<World>>, u: String) -> Account {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let me = u.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let (w, u) = (w.clone(), u.clone());
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut c = c;
                    loop {
                        let mut first = String::new();
                        if r.read_line(&mut first).unwrap_or(0) == 0 {
                            return;
                        }
                        let mut head = Map::new();
                        loop {
                            let mut l = String::new();
                            r.read_line(&mut l).unwrap();
                            let Some((k, v)) = l.trim().split_once(':') else {
                                break;
                            };
                            head.insert(k.to_lowercase(), v.trim().to_string());
                        }
                        let long = head.get("content-length").map_or(0, |n| n.parse().unwrap());
                        let mut b = vec![0; long];
                        r.read_exact(&mut b).unwrap();
                        let q: Vec<&str> = first.split(' ').collect();
                        let (n, body) = {
                            let mut w = w.lock().unwrap_or_else(|e| e.into_inner());
                            answer(&mut w, &u, q[0], q[1], &head, &String::from_utf8_lossy(&b))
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
        Account {
            server: at,
            login: me.clone(),
            user: me.clone(),
            name: String::new(),
            certificate: None,
            tailscale: false,
            password: String::new(),
        }
    }

    struct Rng(u64);
    impl Rng {
        fn n(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % n.max(1)
        }
    }

    fn some_ops(w: &mut World, r: &mut Rng, many: usize) {
        for _ in 0..many {
            let live: Vec<u64> =
                w.n.keys()
                    .copied()
                    .filter(|i| w.path(*i).is_some())
                    .collect();
            let mut dirs: Vec<u64> = live.iter().copied().filter(|i| w.n[i].dir).collect();
            dirs.push(0);
            let up = dirs[r.n(dirs.len())];
            let name = ["a", "b", "c", "d"][r.n(4)];
            match r.n(if std::env::var("COPY").is_ok() {
                12
            } else {
                10
            }) {
                10 | 11 if !live.is_empty() => drop(w.copy(live[r.n(live.len())], up, name)),
                0 | 1 => drop(w.make(up, name, true)),
                2 | 3 => drop(w.make(up, name, false)),
                4 | 5 if !live.is_empty() => {
                    let id = live[r.n(live.len())];
                    if !w.n[&id].dir {
                        w.write(id)
                    }
                }
                6 | 7 if !live.is_empty() => drop(w.mv(live[r.n(live.len())], up, name)),
                8 if !live.is_empty() => w.del(live[r.n(live.len())]),
                9 if !w.bin.is_empty() => {
                    let i = r.n(w.bin.len());
                    w.restore(i)
                }
                _ => {}
            }
        }
    }

    fn back(
        a: &Account,
        w: &Arc<Mutex<World>>,
        to: i64,
        aside: &str,
        inside: &str,
    ) -> (Got<()>, Vec<(Step, Got<()>)>) {
        let mut events = w.lock().unwrap().events.clone();
        events.extend(w.lock().unwrap().went.clone());
        events.sort_by_key(|e| e.when);
        events.retain(|e| e.when > to);
        let mut said = Vec::new();
        let r = a.go_back(
            &events,
            &Back {
                to,
                ahead: 0,
                inside,
                aside,
                date: &|_| None,
                go: &|| true,
            },
            &mut |s, r| said.push((s.clone(), r)),
        );
        (r, said)
    }

    fn differs(
        then: &Map<String, (u64, i64)>,
        now: &Map<String, (u64, i64)>,
        aside: &[&str],
    ) -> Vec<String> {
        let mut out = Vec::new();
        for (p, x) in then {
            if now.get(p) != Some(x) {
                out.push(format!(
                    "then {p} {x:?}, now {:?} (it's at {:?})",
                    now.get(p),
                    now.iter().find(|n| n.1.0 == x.0)
                ));
            }
        }
        for (p, x) in now {
            if !then.contains_key(p) && !aside.iter().any(|a| within(p, a)) {
                out.push(format!("too much: {p} {x:?}"));
            }
        }
        out
    }

    /// A folder is copied in the browser, and one file in the copy is worked on: then nobody is told of the rest.

    /// A team's folder that whoever looks after the server put into one of this person's own (or of the same name).

    /// "Budget.xlsx" went into "Archive", and a new one was begun. Only "Archive" is taken back: the new one isn't in it.
    #[test]
    fn only_this_folder_leaves_a_file_outside_it_alone() {
        let mut w = World::new();
        let archive = w.make(0, "Archive", true).unwrap();
        let old = w.make(0, "Budget.xlsx", false).unwrap();
        w.tick();
        let to = w.now;
        w.mv(old, archive, "Budget.xlsx");
        let new = w.make(0, "Budget.xlsx", false).unwrap();
        w.write(new);
        w.tick();
        let w = Arc::new(Mutex::new(w));
        let a = serve(w.clone(), format!("r6out{}", std::process::id()));
        let events = w.lock().unwrap().events.clone();
        let shown = a.way_back(
            &events,
            &Back {
                to,
                ahead: 0,
                inside: "Archive",
                aside: "Newer",
                date: &|_| None,
                go: &|| true,
            },
        );
        println!("what the window shows first: {shown:?}");
        let (r, said) = back(&a, &w, to, "Newer", "Archive");
        let _ = std::fs::remove_dir_all(a.folder());
        println!("{r:?} said {said:?}");
        let w = w.lock().unwrap();
        println!("the new one is now {:?}", w.path(new));
        assert_eq!(w.path(new).as_deref(), Some("Budget.xlsx"));
    }

    /// The other way round: a folder went out of it, and got something new there.
    #[test]
    fn only_this_folder_is_as_it_was_then() {
        let mut w = World::new();
        let work = w.make(0, "Work", true).unwrap();
        let plans = w.make(work, "Plans", true).unwrap();
        w.make(plans, "old.txt", false).unwrap();
        w.tick();
        let to = w.now;
        w.mv(plans, 0, "Plans");
        w.make(plans, "new.txt", false).unwrap();
        w.tick();
        let w = Arc::new(Mutex::new(w));
        let a = serve(w.clone(), format!("r6in{}", std::process::id()));
        let (r, said) = back(&a, &w, to, "Newer", "Work");
        let _ = std::fs::remove_dir_all(a.folder());
        println!("{r:?} said {said:?}");
        let all = w.lock().unwrap().all();
        println!("{:?}", all.keys());
        assert!(!all.contains_key("Work/Plans/new.txt"));
    }

    /// Only one folder, which was there under that name all along: in it all is as it was, and what never was in it stays.
    #[test]
    fn any_history_in_one_folder() {
        let from: u64 = std::env::var("SEED").ok().map_or(1, |s| s.parse().unwrap());
        let many: u64 = std::env::var("MANY")
            .ok()
            .map_or(40, |s| s.parse().unwrap());
        let next = std::sync::atomic::AtomicU64::new(from);
        let bad = Mutex::new(Vec::new());
        let done = std::sync::atomic::AtomicU64::new(0);
        std::thread::scope(|s| {
            for _ in 0..12 {
                s.spawn(|| loop {
                    let seed = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if seed >= from + many { return }
                    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
                    for _ in 0..5 { r.n(2); }
                    let mut w = World::new();
                    some_ops(&mut w, &mut r, 9);
                    w.tick();
                    let (then, to) = (w.all(), w.now);
                    let mark = w.log.len();
                    some_ops(&mut w, &mut r, std::env::var("OPS").map_or(5, |s| s.parse().unwrap()));
                    w.tick();
                    let begin = w.all();
                    let mark2 = w.log.len();
                    let same: Vec<String> = then.iter()
                        .filter(|(p, x)| w.n[&x.0].dir && begin.get(*p).is_some_and(|y| y.0 == x.0))
                        // (nor may a folder above it be another one)
                        .filter(|(p, _)| p.match_indices('/').all(|(i, _)| then.get(&p[..i]).map(|x| x.0) == begin.get(&p[..i]).map(|x| x.0)))
                        .map(|(p, _)| p.clone()).collect();
                    if same.is_empty() { continue }
                    let inside = same[r.n(same.len())].clone();
                    done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let w = Arc::new(Mutex::new(w));
                    let a = serve(w.clone(), format!("r6x{seed}y{}", std::process::id()));
                    let (res, said) = back(&a, &w, to, "Newer 1", &inside);
                    let now = w.lock().unwrap().all();
                    let mut d = Vec::new();
                    for (p, x) in then.iter().filter(|(p, _)| within(p, &inside)) {
                        if now.get(p) != Some(x) { d.push(format!("then {p} {x:?}, now {:?}, it's at {:?}", now.get(p), now.iter().find(|n| n.1.0 == x.0))); }
                    }
                    for (p, x) in now.iter().filter(|(p, _)| within(p, &inside)) {
                        if !then.contains_key(p) { d.push(format!("too much {p} {x:?}")); }
                    }
                    let was_in = |id: u64| then.iter().any(|(p, x)| x.0 == id && within(p, &inside)) || begin.iter().any(|(p, x)| x.0 == id && within(p, &inside));
                    for (p, x) in begin.iter().filter(|(_, x)| !was_in(x.0)) {
                        if now.get(p) != Some(x) { d.push(format!("outside: {p} {x:?}, now at {:?}", now.iter().find(|n| n.1.0 == x.0))); }
                    }
                    let g = w.lock().unwrap();
                    if res.is_err() || !d.is_empty() {
                        bad.lock().unwrap().push((seed, format!("seed {seed} inside {inside}\n before: {:#?}\n since: {:#?}\n going: {:#?}\n {res:?} said {said:?}\n {d:#?}", &g.log[..mark], &g.log[mark..mark2], &g.log[mark2..])));
                    }
                    drop(g);
                    let _ = std::fs::remove_dir_all(a.folder());
                });
            }
        });
        let mut bad = bad.into_inner().unwrap();
        bad.sort_by_key(|b| b.1.len());
        println!(
            "{} of {:?} bad: {:?}",
            bad.len(),
            done,
            bad.iter().map(|b| b.0).collect::<Vec<_>>()
        );
        for b in bad.iter().take(6) {
            println!("{}", b.1);
        }
        assert!(bad.is_empty());
    }

    mod reader7 {
        use super::*;

        fn only(name: &str, w: World, to: i64, inside: &str) -> (Got<()>, World) {
            let w = Arc::new(Mutex::new(w));
            let a = serve(w.clone(), format!("r7{name}{}", std::process::id()));
            let (r, said) = back(&a, &w, to, "Newer", inside);
            let _ = std::fs::remove_dir_all(a.folder());
            println!("{r:?} said {said:?}");
            let mut w = w.lock().unwrap();
            println!("{:?}", w.all());
            (r, std::mem::take(&mut *w))
        }

        /// "Trips" was deleted, and it's the one that's wanted back: "Only this folder: Trips".
        #[test]
        fn a_folder_that_was_deleted_comes_back() {
            let mut w = World::new();
            let trips = w.make(0, "Trips", true).unwrap();
            w.make(trips, "a.txt", false).unwrap();
            w.tick();
            let (to, then) = (w.now, w.all());
            w.del(trips);
            w.tick();
            let (r, w) = only("del", w, to, "Trips");
            assert!(r.is_ok());
            assert_eq!(w.all(), then);
        }

        /// The same for one that was renamed, which is asked for by its old name.
        #[test]
        fn a_folder_that_was_renamed_comes_back() {
            let mut w = World::new();
            let trips = w.make(0, "Trips", true).unwrap();
            w.make(trips, "a.txt", false).unwrap();
            w.tick();
            let (to, then) = (w.now, w.all());
            w.mv(trips, 0, "Trips old");
            w.tick();
            let (r, w) = only("ren", w, to, "Trips");
            assert!(r.is_ok());
            assert_eq!(w.all(), then);
        }

        /// The same folder by its new name: it's back under the old one, with what was in it then.
        #[test]
        fn a_folder_that_was_renamed_goes_back_by_its_new_name() {
            let mut w = World::new();
            let trips = w.make(0, "Trips", true).unwrap();
            let a = w.make(trips, "a.txt", false).unwrap();
            let b = w.make(trips, "b.txt", false).unwrap();
            w.tick();
            let (to, then) = (w.now, w.all());
            w.mv(trips, 0, "Trips old");
            w.write(a);
            w.del(b);
            w.make(trips, "new.txt", false).unwrap();
            w.tick();
            let (r, w) = only("ren2", w, to, "Trips old");
            assert!(r.is_ok());
            let mut now = w.all();
            now.retain(|p, _| !within(p, "Newer"));
            assert_eq!(now, then);
        }

        /// A file went into "Archive", was changed there, and another one has its old place by now.
        #[test]
        fn one_that_goes_out_again_gets_its_content_back_too() {
            let mut w = World::new();
            let archive = w.make(0, "Archive", true).unwrap();
            let old = w.make(0, "Budget.xlsx", false).unwrap();
            let had = w.n[&old].m;
            w.tick();
            let to = w.now;
            w.mv(old, archive, "Budget.xlsx");
            w.write(old);
            w.make(0, "Budget.xlsx", false).unwrap();
            w.tick();
            let (_, w) = only("cont", w, to, "Archive");
            println!("{:?} {:?}", w.path(old), w.n[&old]);
            assert_eq!(w.n[&old].m, had);
        }
    }
}

#[cfg(test)]
mod reader8 {
    use super::*;

    /// Went back in time ("To undo it, go back to 10:00:05"), then "Sign out" and "Sign in" for the same account, which
    /// stays in DriveDeck with its settings and its history. The server doesn't tell of files that went back to an older
    /// version: without our own note the undo leaves them old, and says "Nothing changed since then."
    #[test]
    fn signing_out_and_in_again_keeps_the_way_to_undo_it() {
        let a = Account {
            // (nobody's there)
            server: "http://127.0.0.1:9".into(),
            login: "x".into(),
            user: format!("reader8-{}", std::process::id()),
            name: String::new(),
            certificate: None,
            tailscale: false,
            password: String::new(),
        };
        a.keep().unwrap();
        a.used_by("drivedeck", true);
        // (what DriveDeck keeps there when it's signed out: its settings, and the history)
        std::fs::write(a.folder().join("config"), "").unwrap();
        std::fs::write(a.folder().join("history.sqlite3"), "").unwrap();
        let e = Entry {
            id: "7".into(),
            path: "a.txt".into(),
            modified: 1_700_000_000,
            ..Entry::default()
        };
        a.goes_back(&e, "1600000000", 0);
        assert_eq!(a.went_back().len(), 1);
        a.sign_out("drivedeck");
        let config = a.folder().join("config").exists();
        a.keep().unwrap();
        let known = a.went_back();
        let _ = std::fs::remove_dir_all(a.folder());
        assert!(config, "the account is still there");
        assert_eq!(known.len(), 1, "what the undo needs is gone");
    }
}
