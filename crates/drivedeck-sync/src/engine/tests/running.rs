//! Second reviewer: made-up stories that the others don't cover: one program that runs on and hears of changes only
//! from the real watch, settings that change on the way, folders that can't be looked into, read-only places.
use super::*;
use crate::watch::Watch;

#[derive(Clone, Copy)]
struct Kind {
    /// Settings for one way only come and go
    ways: bool,
    /// Folders online that can't be looked into for a while
    shut: bool,
    /// Requests that fail
    fail: bool,
    guest: bool,
}

struct Front {
    real: Made0,
    shut: Mutex<Vec<(i64, No)>>,
    /// One in so many requests fails
    fail: std::sync::atomic::AtomicUsize,
    dice: Mutex<Dice>,
}
impl Front {
    fn no(&self) -> Option<No> {
        let often = self.fail.load(Ordering::Relaxed);
        if often == 0 {
            return None;
        }
        let mut d = self.dice.lock().unwrap();
        if d.roll(often) != 0 {
            return None;
        }
        Some(match d.roll(6) {
            0 => No::Offline("x".into()),
            1 => No::Busy(None, "x".into()),
            2 => No::Refused(500, "x".into()),
            3 => No::Locked,
            4 => No::Denied("x".into()),
            _ => No::Changed,
        })
    }
    fn ask<T>(&self, f: impl FnOnce() -> Got<T>) -> Got<T> {
        match self.no() {
            Some(n) => Err(n),
            None => f(),
        }
    }
}
impl Server for Front {
    fn about(&self) -> Got<About> {
        self.real.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        self.ask(|| self.real.look(path))
    }
    fn list(&self, path: &str) -> Got<Listing> {
        if let Some(id) = self.real.on().find(path)
            && let Some((_, no)) = self.shut.lock().unwrap().iter().find(|s| s.0 == id)
        {
            return Err(no.clone());
        }
        self.ask(|| self.real.list(path))
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        self.ask(|| self.real.get(path, etag, from, to, far))
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.ask(|| self.real.put(up))
    }
    fn make_dir(&self, path: &str) -> Got<Made> {
        self.ask(|| self.real.make_dir(path))
    }
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        self.ask(|| self.real.rename(from, to, etag))
    }
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        self.ask(|| self.real.delete(path, etag))
    }
}

fn hear(e: &mut Engine, w: &Watch) {
    for _ in 0..50 {
        let n = w.wait(Duration::ZERO);
        if n == Default::default() {
            break;
        }
        if n.all {
            e.dirty = None;
        }
        if let Some(d) = e.dirty.as_mut() {
            d.extend(n.dirs);
        }
    }
}

/// As `settle`, but told only by the watch what to look at.
fn rest(e: &mut Engine, w: &Watch) -> bool {
    for _ in 0..25 {
        hear(e, w);
        let r = e.pass(true, false);
        hear(e, w);
        match r {
            Ok(End::Done(false)) => {
                let r = e.pass(true, false);
                hear(e, w);
                if r == Ok(End::Done(false)) && !e.began {
                    return true;
                }
            }
            Ok(End::Done(_)) => {}
            r => panic!("{r:?}"),
        }
        e.waits.all_now();
        e.said.clear();
    }
    false
}

fn long_story(seed: u64, k: Kind) {
    let dir = folder("long");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let mut p = People {
        dice: Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        root: root.clone(),
        dear: HashSet::new(),
        moved: Vec::new(),
        old: HashSet::new(),
        cut: Vec::new(),
        was: HashMap::new(),
        n: 0,
        online: false,
        between: false,
        by: HashMap::new(),
        log: Log::default(),
        names: names(6),
    };
    let s = Front {
        real: made_up(|_, _| None),
        shut: Default::default(),
        fail: Default::default(),
        dice: Mutex::new(Dice(seed.wrapping_mul(77) | 1)),
    };
    let stop = AtomicBool::new(false);
    let log = Mutex::new(Vec::new());
    let say = |e: Event| log.lock().unwrap().push(format!("{e:?}"));
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.rules.guest = k.guest;
    e.scope.guest = k.guest;
    e.set.patience = Duration::ZERO;
    let w = std::sync::Arc::new(Watch::new(&root).unwrap());
    e.watch = Some(w.clone());
    let tell = |why: &str| {
        let l = log.lock().unwrap();
        let few = std::env::var("DD_LOG")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(8);
        format!(
            "seed {seed}: {why}\nhere  {}\nthere {}\n{}",
            show(local(&root)),
            show(s.real.on().files()),
            l[l.len().saturating_sub(few)..].join("\n")
        )
    };
    let note = |what: &str, p: &People| {
        log.lock().unwrap().push(format!(
            "## {what}\n   here  {}\n   there {}",
            show(local(&p.root)),
            show(s.real.on().files())
        ))
    };
    for _ in 0..3 + p.dice.roll(6) {
        if k.ways {
            let r = p.dice.roll(5);
            (e.set.rules.up, e.set.rules.down, e.set.rules.delete_there) = [
                (true, true, true),
                (true, false, true),
                (true, false, false),
                (false, true, true),
                (true, true, false),
            ][r];
            log.lock().unwrap().push(format!("## way {r}"));
        }
        if k.shut {
            let ids: Vec<i64> = {
                let on = s.real.on();
                on.things
                    .iter()
                    .filter(|t| t.1.text.is_none() && *t.0 != TOP_ID)
                    .map(|t| *t.0)
                    .collect()
            };
            let mut shut = s.shut.lock().unwrap();
            shut.clear();
            if !ids.is_empty() && p.dice.roll(3) > 0 {
                let no =
                    [No::Denied("x".into()), No::Refused(500, "x".into())][p.dice.roll(2)].clone();
                shut.push((ids[p.dice.roll(ids.len())], no));
            }
            log.lock().unwrap().push(format!("## shut {shut:?}"));
        }
        if k.fail {
            s.fail.store([0, 6, 15][p.dice.roll(3)], Ordering::Relaxed);
        }
        for _ in 0..1 + p.dice.roll(3) {
            (0..p.dice.roll(4)).for_each(|_| p.here());
            (0..p.dice.roll(4)).for_each(|_| p.there(&mut s.real.on()));
            note("before", &p);
            hear(&mut e, &w);
            let r = e.pass(true, false);
            log.lock().unwrap().push(format!(
                "-- {r:?} dirty {:?} unfinished {:?}",
                e.dirty, e.unfinished
            ));
            if p.dice.roll(2) == 0 {
                e.waits.all_now();
            }
            hear(&mut e, &w);
        }
    }
    s.shut.lock().unwrap().clear();
    s.fail.store(0, Ordering::Relaxed);
    if !k.ways {
        assert!(rest(&mut e, &w), "{}", tell("no rest"));
    } else {
        for _ in 0..6 {
            hear(&mut e, &w);
            let _ = e.pass(true, false);
        }
    }
    let same = |root: &Path| {
        let of = |m: BTreeMap<String, Option<Vec<u8>>>| -> BTreeMap<String, Option<Vec<u8>>> {
            m.into_iter()
                .filter(|(p, _)| !is_copy(p))
                .map(|(p, t)| (nfc(&p), t))
                .collect()
        };
        of(local(root)) == of(s.real.on().files())
    };
    if !k.ways && std::env::var("DD_LATE").is_ok() && !same(&root) {
        // (only late: found by the full look once an hour)
        e.dirty = None;
        rest(&mut e, &w);
        if same(&root) {
            LATE.fetch_add(1, Ordering::Relaxed);
        }
    }
    let (here, there) = (local(&root), s.real.on().files());
    let mut seen: HashSet<Vec<u8>> = here
        .values()
        .chain(there.values())
        .flatten()
        .cloned()
        .collect();
    if k.fail || k.shut || k.ways {
        seen.extend(s.real.on().trash.iter().cloned());
    }
    for t in &p.dear {
        if !seen.contains(t) {
            // (every other test's trash is in there, too, and texts repeat: only good for telling the two cases apart)
            panic!(
                "{}",
                tell(&format!("lost {:?}", String::from_utf8_lossy(t)))
            );
        }
    }
    let odd = log.lock().unwrap().iter().any(|l| l.contains("SameName"));
    if !k.ways && !odd {
        let clean = |m: &BTreeMap<String, Option<Vec<u8>>>| -> BTreeMap<String, Option<Vec<u8>>> {
            m.iter()
                .filter(|(p, _)| !is_copy(p))
                .map(|(p, t)| (nfc(p), t.clone()))
                .collect()
        };
        let (mut a, b) = (clean(&here), clean(&there));
        // (a folder that's only there for a copy in it)
        a.retain(|p, t| {
            t.is_some()
                || b.contains_key(p)
                || !here
                    .keys()
                    .any(|h| is_copy(h) && h.starts_with(&format!("{p}/")))
        });
        assert!(a == b, "{}", tell("not the same"));
    }
    drop(e);
    fs::remove_dir_all(dir).unwrap();
}

static LATE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn many(n: u64, k: Kind) {
    let (from, to) = how_many(n);
    let next = std::sync::atomic::AtomicU64::new(from);
    let bad = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= to {
                        return;
                    }
                    let r = std::panic::catch_unwind(|| long_story(seed, k));
                    if let Err(e) = r {
                        let t = e.downcast_ref::<String>().cloned().unwrap_or_default();
                        bad.lock().unwrap().push(t);
                    }
                }
            });
        }
    });
    println!("late: {}", LATE.load(Ordering::Relaxed));
    let bad = bad.into_inner().unwrap();
    let heads: Vec<&str> = bad
        .iter()
        .filter_map(|b| b.lines().next())
        .take(12)
        .collect();
    assert!(
        bad.is_empty(),
        "{} of {n} failed\n{}\n\n{}",
        bad.len(),
        heads.join("\n"),
        bad[0]
    );
}
const PLAIN: Kind = Kind {
    ways: false,
    shut: false,
    fail: false,
    guest: false,
};
#[test]
fn fuzz_only_the_watch_tells() {
    many(400, PLAIN);
}
#[test]
fn fuzz_only_the_watch_tells_with_a_guest() {
    many(
        400,
        Kind {
            guest: true,
            ..PLAIN
        },
    );
}
#[test]
fn fuzz_ways_change() {
    many(
        400,
        Kind {
            ways: true,
            ..PLAIN
        },
    );
}
#[test]
fn fuzz_some_are_shut() {
    many(
        400,
        Kind {
            shut: true,
            ..PLAIN
        },
    );
}
#[test]
fn fuzz_requests_fail() {
    many(
        400,
        Kind {
            fail: true,
            ..PLAIN
        },
    );
}
