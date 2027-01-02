//! What the twenty-third round of reading tried.
use super::*;
use std::fs;

// ---------------------------------------------------------------- a server that keeps saying no

/// Refuses some things for as long as that's switched on, as real ones do: a name, a folder that's read-only, a locked file,
/// one that's too big, a folder that it can't list, a file that it can't send.
struct Stub {
    real: Arc<Made0>,
    hard: Mutex<HashSet<&'static str>>,
    no: No,
}
const HARD: [&str; 7] = ["name", "ro", "lock", "big", "dark", "get", "away"];

impl Stub {
    fn is(&self, what: &str) -> bool {
        self.hard.lock().unwrap().contains(what)
    }
    fn split(p: &str) -> (&str, &str) {
        p.rsplit_once('/').unwrap_or(("", p))
    }
    fn is_dir(&self, p: &str) -> bool {
        let s = self.real.on();
        s.find(p).is_some_and(|i| s.things[&i].text.is_none())
    }
    /// In a folder "R" nothing may be changed.
    fn in_ro(&self, p: &str) -> bool {
        let up = Self::split(p).0;
        self.is("ro") && !up.is_empty() && up.split('/').any(|n| n == "R")
    }
    fn dress(&self, p: &str, i: Item) -> Item {
        let own = i.dir && self.is("ro") && Self::split(p).1 == "R";
        let can = match (self.in_ro(p), own) {
            (true, _) => Can {
                delete: false,
                rename: false,
                write: false,
                add: false,
            },
            (_, true) => Can {
                write: false,
                add: false,
                ..Can::ALL
            },
            _ => i.can,
        };
        let away = i.dir && self.is("away") && p == "S";
        let mount = if within(p, "S") && self.is_dir("S") {
            "external".into()
        } else {
            i.mount
        };
        let etag = if away { String::new() } else { i.etag };
        Item {
            can,
            away,
            mount,
            etag,
            ..i
        }
    }
    fn may(&self, yes: bool) -> Got<()> {
        yes.then_some(()).ok_or(No::Denied("read-only".into()))
    }
    fn there(&self, p: &str) -> Got<()> {
        match self.is("away") && within(p, "S") && self.is_dir("S") {
            true => Err(No::Busy(None, "the storage is away".into())),
            false => Ok(()),
        }
    }
    fn name(&self, p: &str) -> Got<()> {
        match self.is("name") && Self::split(p).1.starts_with('#') {
            true => Err(self.no.clone()),
            false => Ok(()),
        }
    }
    fn lock(&self, p: &str) -> Got<()> {
        match self.is("lock") && Self::split(p).1 == "L" && !self.is_dir(p) {
            true => Err(No::Locked),
            false => Ok(()),
        }
    }
}
fn within(p: &str, top: &str) -> bool {
    p == top || p.starts_with(&format!("{top}/"))
}
impl Server for Stub {
    fn about(&self) -> Got<About> {
        self.real.about()
    }
    fn look(&self, p: &str) -> Got<Item> {
        self.there(p)?;
        Ok(self.dress(p, self.real.look(p)?))
    }
    fn list(&self, p: &str) -> Got<Listing> {
        self.there(p)?;
        if self.is("dark") && Self::split(p).1 == "X" {
            return Err(No::Refused(500, "can't be listed".into()));
        }
        let l = self.real.list(p)?;
        let items = l
            .items
            .into_iter()
            .map(|i| self.dress(&join(p, &i.name), i));
        Ok(Listing {
            items: items.collect(),
            me: self.dress(p, l.me),
        })
    }
    fn get(&self, p: &str, e: &str, f: u64, t: &mut dyn Write, x: Far) -> Got<()> {
        self.there(p)?;
        if self.is("get") && Self::split(p).1 == "G" {
            return Err(self.no.clone());
        }
        self.real.get(p, e, f, t, x)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.there(up.path)?;
        self.name(up.path)?;
        self.lock(up.path)?;
        self.may(!self.in_ro(up.path) || !self.is_dir(Self::split(up.path).0))?;
        if self.is("big") && up.size >= 6 {
            return Err(No::TooBig);
        }
        self.real.put(up)
    }
    fn make_dir(&self, p: &str) -> Got<Made> {
        self.there(p)?;
        self.name(p)?;
        self.may(!self.in_ro(p))?;
        self.real.make_dir(p)
    }
    fn rename(&self, a: &str, b: &str, e: Option<&str>) -> Got<()> {
        self.there(a)?;
        self.there(b)?;
        self.name(b)?;
        self.lock(a)?;
        self.may(!self.in_ro(a) && (Self::split(a).0 == Self::split(b).0 || !self.in_ro(b)))?;
        self.real.rename(a, b, e)
    }
    fn delete(&self, p: &str, e: Option<&str>) -> Got<()> {
        self.there(p)?;
        self.lock(p)?;
        self.may(!self.in_ro(p))?;
        self.real.delete(p, e)
    }
}

type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// What somebody does on one side: `names` for what's made and moved.
struct Doer<'a> {
    dice: &'a mut Dice,
    n: &'a mut usize,
    dear: &'a mut HashSet<Vec<u8>>,
    names: &'a [&'a str],
    root: &'a Path,
    s: &'a Made0,
    /// Nothing is deleted or written over
    gentle: bool,
    /// Files get second names (hard links), and things are taken out of the folder and put back in
    odd: bool,
}
impl Doer<'_> {
    fn text(&mut self) -> Vec<u8> {
        *self.n += 1;
        let t = format!("t{:03}{}", self.n, "+".repeat(self.dice.roll(4))).into_bytes();
        self.dear.insert(t.clone());
        t
    }
    fn act(&mut self, here: bool) -> String {
        let (root, s) = (self.root, self.s);
        let mut all = match here {
            true => local(root),
            false => s.on().files(),
        };
        all.retain(|p, _| !p.contains(".~dd") && !p.split('/').any(is_copy));
        let mut dirs = vec![String::new()];
        dirs.extend(all.iter().filter(|x| x.1.is_none()).map(|x| x.0.clone()));
        dirs.retain(|d| d.matches('/').count() < 2);
        let to = join(
            &dirs[self.dice.roll(dirs.len())],
            self.names[self.dice.roll(self.names.len())],
        );
        let free = !all.contains_key(&to) && !(here && root.join(&to).symlink_metadata().is_ok());
        let any = (!all.is_empty()).then(|| {
            let (p, t) = all.iter().nth(self.dice.roll(all.len())).unwrap();
            (p.clone(), t.clone())
        });
        let date = 1_600_000_000 + *self.n as i64;
        let place = |s: &Shelf, p: &str| s.split(p).unwrap();
        // (no two of one second: where numbers don't last, two of one size and date could change names unseen)
        let write = |p: &str, t: &[u8]| {
            fs::write(root.join(p), t).unwrap();
            let f = fs::File::options().write(true).open(root.join(p)).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(date as u64))
                .unwrap();
        };
        match (self.dice.roll(if self.odd && here { 16 } else { 12 }), any) {
            // (a second name for the same file)
            (12 | 13, Some((p, Some(_)))) if free => {
                fs::hard_link(root.join(&p), root.join(&to)).unwrap();
                format!("link {p} = {to}")
            }
            // (out of the folder, and back in later, perhaps somewhere else)
            (14 | 15, any) => {
                let out = root.with_file_name("out");
                fs::create_dir_all(&out).unwrap();
                let mut all: Vec<PathBuf> = fs::read_dir(&out)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .collect();
                all.sort();
                if !all.is_empty() && self.dice.roll(2) == 0 {
                    if !free {
                        return String::new();
                    }
                    let one = &all[self.dice.roll(all.len())];
                    fs::rename(one, root.join(&to)).unwrap();
                    return format!("back in {} -> {to}", one.file_name().unwrap().display());
                }
                let Some((p, _)) = any else {
                    return String::new();
                };
                *self.n += 1;
                let one = out.join(format!("out{:03}", self.n));
                fs::rename(root.join(&p), &one).unwrap();
                format!("out {p} -> {}", one.file_name().unwrap().display())
            }
            (0..=2, _) if free => {
                let t = self.text();
                match here {
                    true => write(&to, &t),
                    false => {
                        let mut s = s.on();
                        let (up, name) = place(&s, &to);
                        s.add(up, &name, Some(t.clone()), date, true);
                    }
                }
                format!("new {to} {}", String::from_utf8_lossy(&t))
            }
            (3 | 4, _) if free => {
                match here {
                    true => fs::create_dir(root.join(&to)).unwrap(),
                    false => {
                        let mut s = s.on();
                        let (up, name) = place(&s, &to);
                        s.add(up, &name, None, 0, false);
                    }
                }
                format!("dir {to}")
            }
            (5, Some((p, Some(was)))) => {
                let t = self.text();
                self.dear.remove(&was);
                match here {
                    true => write(&p, &t),
                    false => {
                        let id = s.on().find(&p).unwrap();
                        s.on().write(id, t.clone(), date, true);
                    }
                }
                format!("edit {p} {}", String::from_utf8_lossy(&t))
            }
            (6, Some((p, _))) if !self.gentle => {
                for (_, t) in all.iter().filter(|x| within(x.0, &p)) {
                    t.as_ref().map(|t| self.dear.remove(t));
                }
                match here {
                    true => {
                        let at = root.join(&p);
                        fs::remove_file(&at)
                            .or_else(|_| fs::remove_dir_all(&at))
                            .unwrap();
                    }
                    false => {
                        let id = s.on().find(&p).unwrap();
                        s.on().delete(id);
                    }
                }
                format!("delete {p}")
            }
            (7..=9, Some((p, _))) if free && !within(&to, &p) => {
                match here {
                    true => fs::rename(root.join(&p), root.join(&to)).unwrap(),
                    false => {
                        let mut s = s.on();
                        let id = s.find(&p).unwrap();
                        let (up, name) = place(&s, &to);
                        s.mv(id, up, &name);
                    }
                }
                format!("move {p} -> {to}")
            }
            (10, Some((p, _))) => {
                let q = all.keys().nth(self.dice.roll(all.len())).unwrap().clone();
                if within(&p, &q) || within(&q, &p) {
                    return String::new();
                }
                match here {
                    true => crate::local::exchange(&root.join(&p), &root.join(&q)).unwrap(),
                    false => {
                        let mut s = s.on();
                        let (i, j) = (s.find(&p).unwrap(), s.find(&q).unwrap());
                        let (a, b) = (place(&s, &p), place(&s, &q));
                        s.mv(i, b.0, &b.1);
                        s.mv(j, a.0, &a.1);
                    }
                }
                format!("swap {p} {q}")
            }
            _ => String::new(),
        }
    }
}

/// What the app has on its list of things that don't sync, by what the program said (`track_blocked` in its core).
fn on_the_list(said: &[Event]) -> Vec<String> {
    let mut l: Vec<String> = Vec::new();
    for e in said {
        match e {
            Event::Blocked(p, _) => l.push(p.clone()),
            Event::Moved(_, a, b) => l.retain(|p| !within(p, a) && p != b),
            Event::MakingDir(Side::There, d) => l.retain(|p| p != d),
            Event::Settled(p) => l.retain(|x| x != p),
            Event::Uploaded { path: p, .. } | Event::Downloaded(p) | Event::Deleted(_, p) => {
                l.retain(|x| x != p)
            }
            _ => {}
        }
    }
    l
}

#[derive(Clone, Copy, Debug)]
struct Hard {
    steady: bool,
    hears: bool,
    starts: bool,
    gentle: bool,
    guest: bool,
}

/// People work on both sides, and the server keeps saying no to some things. Whatever isn't the same on both sides in the end
/// has been told, and is on the app's list. It's quiet then. Nothing is lost. And once the server takes all, all is the same.
fn keeps_saying_no(seed: u64, how: Hard) -> Result<(), String> {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let dir = folder("no");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let log = Log::default();
    let no = [
        No::Denied("no".into()),
        No::Refused(400, "no".into()),
        No::Refused(500, "no".into()),
        No::NotFound,
        No::Busy(None, "no".into()),
    ];
    let s = Stub {
        real: Arc::new(made_up(|_, _| None)),
        hard: Mutex::default(),
        no: no[dice.roll(no.len())].clone(),
    };
    let note = |t: String| log.lock().unwrap().push(t);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| {
        log.lock()
            .unwrap()
            .push(format!("    {}", format!("{e:?}").replace("\\n", " ")));
        said.lock().unwrap().push(e);
    };
    let make = || {
        let mut e = engine(&dir, &s, &stop, &say);
        Arc::get_mut(&mut e.disk).unwrap().steady &= how.steady;
        e.guest(how.guest);
        e.set.patience = Duration::ZERO;
        e.scope.set_list(&["/*".into(), "/S".into()]);
        if how.hears {
            e.watch = Some(Arc::new(crate::watch::Watch::new(&root).unwrap()));
        }
        e
    };
    let hear = |e: &mut Engine| match e.watch.clone() {
        Some(w) => {
            let news = w.wait(Duration::ZERO);
            e.heard(news);
        }
        None => e.dirty = None,
    };
    let mut e = make();
    let names = ["a", "b", "#", "L", "R", "X", "G", "S", "D"];
    let (mut n, mut dear) = (0, HashSet::new());
    let mut bad: Option<String> = None;
    let twin = |t: &Vec<u8>| String::from_utf8_lossy(t).into_owned();
    'all: for round in 0..(2 + dice.roll(4)) {
        let on: HashSet<&'static str> =
            HARD.iter().copied().filter(|_| dice.roll(3) == 0).collect();
        note(format!("== round {round}: {on:?} {:?}", s.no));
        *s.hard.lock().unwrap() = on;
        {
            // (what may be done there is news)
            let mut on = s.real.on();
            on.touch(TOP_ID);
            let r: Vec<i64> = on
                .things
                .iter()
                .filter(|t| t.1.name == "R" && t.1.text.is_none())
                .map(|t| *t.0)
                .collect();
            r.into_iter().for_each(|r| on.touch(r));
        }
        for _ in 0..dice.roll(6) {
            let here = dice.roll(2) == 0;
            let away = !here && s.is("away");
            let mut d = Doer {
                dice: &mut dice,
                n: &mut n,
                dear: &mut dear,
                names: &names,
                root: &root,
                s: &s.real,
                gentle: how.gentle,
                odd: false,
            };
            if !away {
                let t = d.act(here);
                note(format!("here:{here} {t}"));
            }
        }
        if how.starts && dice.roll(3) == 0 {
            note("  new start".into());
            drop(e);
            e = make();
            said.lock().unwrap().clear();
        }
        // (as long as it takes)
        let mut quiet = 0;
        for k in 0..30 {
            hear(&mut e);
            e.waits.all_now();
            let r = e.pass(true, false);
            note(format!("  pass {k} {r:?} began {}", e.began));
            if let Err(w) = r {
                bad = Some(format!("{w:?}"));
                break 'all;
            }
            quiet += 1;
            if e.began && k < 12 {
                quiet = 0;
            }
            if quiet > 7 {
                break;
            }
        }
        // (what's in one whose rename has no clear answer goes up once that's waited for)
        for _ in 0..3 {
            hear(&mut e);
            let r = e.pass(true, false);
            note(format!("  pass {r:?} began {}", e.began));
        }
        // is what's not the same told?
        let (mut here, mut up) = (local(&root), s.real.on().files());
        here.retain(|p, _| !p.contains(".~dd"));
        here = here.into_iter().map(|(p, t)| (nfc(&p), t)).collect();
        up.retain(|p, _| !p.starts_with(crate::scope::DELETED));
        let list = on_the_list(&said.lock().unwrap());
        let told = |p: &str| list.iter().any(|l| within(p, l));
        // (one whose new name is refused is told of by its old one)
        let (mut paths, mut old): (HashMap<i64, String>, HashMap<u64, String>) =
            (HashMap::from([(TOP, String::new())]), HashMap::new());
        for r in e.store.all().unwrap() {
            let p = join(&paths[&r.parent], &r.name);
            old.insert(e.disk.mark(&r.stat), p.clone());
            paths.insert(r.key, p);
        }
        // (or something in one of those)
        let was = |p: &str| {
            Path::new(p).ancestors().find_map(|up| {
                let was = old.get(&e.disk.mark(&e.disk.stat(up).ok()?))?;
                let rest = Path::new(p).strip_prefix(up).unwrap().to_str().unwrap();
                Some(if rest.is_empty() {
                    was.clone()
                } else {
                    join(was, rest)
                })
            })
        };
        let mut off = Vec::new();
        for (a, b, side) in [(&here, &up, "here"), (&up, &here, "there")] {
            for (p, t) in a.iter().filter(|(p, t)| b.get(*p) != Some(*t)) {
                if side == "here"
                    && (is_copy(p)
                        || t.is_none() && a.iter().any(|x| within(x.0, p) && is_copy(x.0)))
                {
                    continue;
                }
                // (what's in it may be somewhere else, and that place told)
                let same = |m: &Tree| t.is_some() && m.iter().any(|x| x.1 == t && told(x.0));
                // (a storage that's gone online holds back what's in it here, and what would go there. And without lasting numbers
                // one that moved stays where it was as long as another one of its name can't be sent)
                if list.iter().any(|l| l == "S") || !how.steady && !list.is_empty() {
                    continue;
                }
                if told(p)
                    || same(a)
                    || same(b)
                    || side == "here" && was(p).is_some_and(|p| told(&p))
                {
                    continue;
                }
                // (a folder with something in it that's told)
                if t.is_none() && !list.is_empty() {
                    continue;
                }
                off.push(format!(
                    "{side} {p} {}",
                    t.as_ref().map_or("dir".into(), twin)
                ));
            }
        }
        let dark = said
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::Trouble(t) if t.contains("Unable to look into")));
        // (that a storage is away isn't told: see below)
        if !off.is_empty() && !dark && !s.is("away") {
            bad = Some(format!("not told: {off:?}\non the list: {list:?}"));
            break;
        }
        // (nothing begins, and nothing is asked for again and again)
        s.real.asked.store(0, Ordering::Relaxed);
        for _ in 0..3 {
            hear(&mut e);
            let r = e.pass(true, false);
            // (see `change_names` below)
            let aside = log
                .lock()
                .unwrap()
                .iter()
                .rev()
                .take(4)
                .any(|l| l.contains("Aside("));
            if e.began && !aside {
                bad = Some(format!("it begins at rest {r:?}"));
                break 'all;
            }
        }
        let asked = s.real.asked.load(Ordering::Relaxed);
        if asked > 40 {
            bad = Some(format!("{asked} questions at rest"));
            break;
        }
    }
    if bad.is_none() {
        note("== the server takes all".into());
        e.said.clear();
        said.lock()
            .unwrap()
            .retain(|e| matches!(e, Event::Blocked(_, Block::SameName)));
        s.hard.lock().unwrap().clear();
        {
            let mut on = s.real.on();
            on.touch(TOP_ID);
            let r: Vec<i64> = on
                .things
                .iter()
                .filter(|t| t.1.text.is_none())
                .map(|t| *t.0)
                .collect();
            r.into_iter().for_each(|r| on.touch(r));
        }
        let mut done = false;
        for k in 0..16 {
            hear(&mut e);
            // (each hour everything is looked at, whatever was heard)
            if k == 0 {
                e.dirty = None;
            }
            e.waits.all_now();
            let r = e.pass(true, false);
            note(format!("  pass {r:?} began {}", e.began));
            done = r == Ok(End::Done(false)) && !e.began;
            if done {
                break;
            }
        }
        let (mut here, up) = (local(&root), s.real.on().files());
        here.retain(|p, _| !p.contains(".~dd"));
        let live: HashSet<&Vec<u8>> = here.values().chain(up.values()).flatten().collect();
        let trash: HashSet<Vec<u8>> = s.real.on().trash.iter().cloned().collect();
        let lost: Vec<String> = dear
            .iter()
            .filter(|t| !live.contains(t))
            .map(|t| format!("{} bin:{}", twin(t), trash.contains(t)))
            .collect();
        if !lost.is_empty() {
            bad = Some(format!("lost {lost:?}"));
        }
        let only = |d: &str| {
            let mut of = here
                .iter()
                .filter(|(p, t)| t.is_some() && within(p, d))
                .peekable();
            of.peek().is_some() && of.all(|(p, _)| is_copy(p))
        };
        let plain: Tree = here
            .iter()
            .filter(|(p, _)| !is_copy(p) && !(only(p) && !up.contains_key(*p)))
            .map(|(p, t)| (nfc(p), t.clone()))
            .collect();
        let clash = said
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::Blocked(_, Block::SameName)))
            && how.guest;
        // (a storage that's gone online isn't made anew there as a plain folder, and that's told)
        let last = said.lock().unwrap();
        let clash = clash
            || last
                .iter()
                .any(|e| matches!(e, Event::Blocked(_, Block::ReadOnly)));
        drop(last);
        if bad.is_none() && plain != up && !clash {
            bad = Some("not the same".into());
        }
        if bad.is_none() && !done && !clash {
            bad = Some(format!("no end {:?}", e.waits.all()));
        }
    }
    let r = bad.map(|b| {
        format!(
            "seed {seed} {how:?}\n{}\n{b}\nhere  {}\nthere {}",
            log.lock().unwrap().join("\n"),
            show(local(&root)),
            show(s.real.on().files())
        )
    });
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    r.map_or(Ok(()), Err)
}

fn number(name: &str, or: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(or)
}
/// (DD_FROM and DD_N: which stories, and how many)
fn many(one: impl Fn(u64) -> Result<(), String> + Sync) {
    let (from, n) = (number("DD_FROM", 1), number("DD_N", 150));
    let next = std::sync::atomic::AtomicU64::new(from);
    let bad = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= from + n {
                        return;
                    }
                    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| one(seed)));
                    if let Err(b) = r.unwrap_or(Err(format!("seed {seed} panicked"))) {
                        bad.lock().unwrap().push(b);
                    }
                }
            });
        }
    });
    let mut bad = bad.into_inner().unwrap();
    bad.sort_by_key(String::len);
    let show = number("DD_SHOW", 1) as usize;
    assert!(
        bad.is_empty(),
        "{} of {n}\n{}",
        bad.len(),
        bad[..bad.len().min(show)].join("\n\n#####\n")
    );
}
const HARD0: Hard = Hard {
    steady: true,
    hears: false,
    starts: false,
    gentle: true,
    guest: false,
};
#[test]
fn no_gentle() {
    many(|s| keeps_saying_no(s, HARD0));
}
#[test]
fn no_rough() {
    many(|s| {
        keeps_saying_no(
            s,
            Hard {
                gentle: false,
                starts: true,
                ..HARD0
            },
        )
    });
}
#[test]
fn no_simple() {
    many(|s| {
        keeps_saying_no(
            s,
            Hard {
                steady: false,
                gentle: false,
                starts: true,
                ..HARD0
            },
        )
    });
}
#[test]
fn no_hears() {
    many(|s| {
        keeps_saying_no(
            s,
            Hard {
                hears: true,
                gentle: false,
                starts: true,
                ..HARD0
            },
        )
    });
}
#[test]
fn no_guest() {
    many(|s| {
        keeps_saying_no(
            s,
            Hard {
                guest: true,
                hears: true,
                gentle: false,
                ..HARD0
            },
        )
    });
}

/// The server can't rename one thing (an error of its own, each time). Here it changes names with another one. That's told, and
/// then it's quiet: nothing is begun every half a minute.
#[allow(dead_code)] // (a rare case that's left on purpose: see review 16)
fn change_names(no: No) -> (Vec<Event>, usize, usize, String) {
    let dir = folder("names");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    // (a file and a folder: two files that change names are taken for two edits)
    fs::write(root.join("L"), "one").unwrap();
    fs::create_dir(root.join("a")).unwrap();
    fs::write(root.join("a/x"), "two!").unwrap();
    struct Stuck(Made0, No, std::sync::atomic::AtomicUsize);
    impl Server for Stuck {
        fn about(&self) -> Got<About> {
            self.0.about()
        }
        fn look(&self, p: &str) -> Got<Item> {
            self.0.look(p)
        }
        fn list(&self, p: &str) -> Got<Listing> {
            self.0.list(p)
        }
        fn get(&self, p: &str, e: &str, f: u64, t: &mut dyn Write, x: Far) -> Got<()> {
            self.0.get(p, e, f, t, x)
        }
        fn put(&self, up: Upload) -> Got<Made> {
            self.0.put(up)
        }
        fn make_dir(&self, p: &str) -> Got<Made> {
            self.0.make_dir(p)
        }
        fn rename(&self, a: &str, b: &str, e: Option<&str>) -> Got<()> {
            self.2.fetch_add(1, Ordering::Relaxed);
            match a {
                "L" => Err(self.1.clone()),
                _ => self.0.rename(a, b, e),
            }
        }
        fn delete(&self, p: &str, e: Option<&str>) -> Got<()> {
            self.0.delete(p, e)
        }
    }
    let s = Stuck(made_up(|_, _| None), no, Default::default());
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    crate::local::exchange(&root.join("a"), &root.join("L")).unwrap();
    for _ in 0..10 {
        e.waits.all_now();
        e.dirty = None;
        e.pass(false, false).unwrap();
    }
    let told = said
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, Event::Blocked(..)))
        .cloned()
        .collect();
    // (from here on as it goes on by itself, half a minute each)
    s.2.store(0, Ordering::Relaxed);
    let mut began = 0;
    for _ in 0..20 {
        e.pass(false, false).unwrap();
        began += e.began as usize;
    }
    let tries = s.2.load(Ordering::Relaxed);
    let up = show(s.0.on().files());
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    (told, began, tries, up)
}

// ---------------------------------------------------------------- two computers, and a server that's late with everything

/// What gets no answer is done some requests later: uploads, new folders, renames, and deletes, each as far as it still can be.
struct Tardy {
    on: Arc<Made0>,
    dice: Mutex<Dice>,
    /// One in so many is late (0: none)
    late: std::sync::atomic::AtomicUsize,
    /// One in so many requests ends the program (0: none)
    ends: std::sync::atomic::AtomicUsize,
    /// How soon: one in so many requests brings one of them
    soon: usize,
    waits: Mutex<Vec<Slow>>,
    log: Log,
}
#[derive(Clone, Debug)]
enum Slow {
    Put(String, Option<String>, Vec<u8>, i64, i64),
    Dir(String),
    Move(String, String, Option<String>),
    Delete(String, Option<String>, i64),
}
impl Tardy {
    fn new(on: Arc<Made0>, seed: u64, log: Log) -> Self {
        let mut dice = Dice(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1);
        Tardy {
            on,
            soon: [2, 6, 20][dice.roll(3)],
            dice: Mutex::new(dice),
            late: Default::default(),
            ends: Default::default(),
            waits: Mutex::default(),
            log,
        }
    }
    fn roll(&self, n: usize) -> bool {
        n > 0 && self.dice.lock().unwrap_or_else(|e| e.into_inner()).roll(n) == 0
    }
    /// Before each request.
    /// (a new file that arrives between the question for it and the list of its folder is taken for somebody else's: then there
    /// are two, or it's back. With DD_LATE that's tried, too)
    fn tick(&self, first: bool) {
        let first = first || std::env::var("DD_LATE").is_ok();
        let new = |w: &Slow| matches!(w, Slow::Put(_, None, ..) | Slow::Dir(_));
        while self
            .waits
            .lock()
            .unwrap()
            .first()
            .is_some_and(|w| first || !new(w))
            && self.roll(self.soon)
        {
            self.one();
        }
        if self.roll(self.ends.load(Ordering::Relaxed)) {
            self.log
                .lock()
                .unwrap()
                .push("    the program ends right here".into());
            std::panic::resume_unwind(Box::new("power cut"));
        }
    }
    fn one(&self) {
        // (two transfers at a time may both have seen the last one)
        let one = {
            let mut waits = self.waits.lock().unwrap();
            if waits.is_empty() {
                return;
            }
            waits.remove(0)
        };
        let mut s = self.on.on();
        let text = match &one {
            Slow::Put(p, _, t, ..) => format!("put {p} {}", String::from_utf8_lossy(t)),
            o => format!("{o:?}"),
        };
        let done = match one {
            Slow::Put(p, over, text, mtime, mark) => match (s.find(&p), over) {
                (Some(id), Some(o)) if s.things[&id].etag == o => {
                    s.write(id, text, mtime, true);
                    true
                }
                (None, None) => s.split(&p).is_ok_and(|(up, name)| {
                    let id = s.add(up, &name, Some(text), mtime, true);
                    s.things.get_mut(&id).unwrap().made = mark;
                    true
                }),
                _ => false,
            },
            Slow::Dir(p) => {
                s.find(&p).is_none()
                    && s.split(&p)
                        .is_ok_and(|(up, name)| s.add(up, &name, None, 0, false) > 0)
            }
            Slow::Move(a, b, etag) => match (s.find(&a), s.find(&b), s.split(&b)) {
                (Some(id), None, Ok((up, name)))
                    if etag.as_ref().is_none_or(|e| s.things[&id].etag == *e)
                        && !s.below(id).contains(&up) =>
                {
                    s.mv(id, up, &name);
                    true
                }
                _ => false,
            },
            Slow::Delete(p, etag, was) => match s.find(&p) {
                Some(id) if id == was && etag.as_ref().is_none_or(|e| s.things[&id].etag == *e) => {
                    s.delete(id);
                    true
                }
                _ => false,
            },
        };
        self.log
            .lock()
            .unwrap()
            .push(format!("    (late: {text} {done})"));
    }
    fn all(&self) {
        while !self.waits.lock().unwrap().is_empty() {
            self.one();
        }
    }
    fn later(&self, what: impl FnOnce() -> Slow) -> Option<No> {
        if !self.roll(self.late.load(Ordering::Relaxed)) {
            return None;
        }
        let one = what();
        self.log.lock().unwrap().push(format!(
            "    no answer: {}",
            match &one {
                Slow::Put(p, ..) => format!("put {p}"),
                o => format!("{o:?}"),
            }
        ));
        // (that late that a second one is done before it, it isn't)
        let path = |o: &Slow| match o {
            Slow::Put(p, ..) | Slow::Dir(p) | Slow::Move(p, ..) | Slow::Delete(p, ..) => p.clone(),
        };
        let mut w = self.waits.lock().unwrap();
        w.retain(|o| path(o) != path(&one));
        w.push(one);
        drop(w);
        Some(match self.roll(2) {
            true => No::Refused(504, "gateway".into()),
            false => No::Refused(0, "no answer".into()),
        })
    }
}
impl Server for Tardy {
    fn about(&self) -> Got<About> {
        self.tick(true);
        self.on.about()
    }
    fn look(&self, p: &str) -> Got<Item> {
        self.tick(false);
        self.on.look(p)
    }
    fn list(&self, p: &str) -> Got<Listing> {
        self.tick(false);
        self.on.list(p)
    }
    fn get(&self, p: &str, e: &str, f: u64, t: &mut dyn Write, x: Far) -> Got<()> {
        self.tick(false);
        self.on.get(p, e, f, t, x)
    }
    fn put(&self, mut up: Upload) -> Got<Made> {
        self.tick(false);
        let mut text = Vec::new();
        up.file.read_to_end(&mut text)?;
        std::io::Seek::rewind(&mut up.file)?;
        if hash_of(&mut &text[..], &|| false)? != up.hash {
            return Err(crate::local::changing().into());
        }
        let one = || {
            Slow::Put(
                up.path.into(),
                up.over.map(String::from),
                text,
                up.mtime,
                up.mark.unwrap_or(0),
            )
        };
        if let Some(no) = self.later(one) {
            return Err(no);
        }
        let path = up.path.to_string();
        let r = self.on.put(up);
        if r.is_ok() {
            self.waits
                .lock()
                .unwrap()
                .retain(|w| !matches!(w, Slow::Put(p, ..) if *p == path));
        }
        r
    }
    fn make_dir(&self, p: &str) -> Got<Made> {
        self.tick(false);
        self.later(|| Slow::Dir(p.into()))
            .map_or_else(|| self.on.make_dir(p), Err)
    }
    fn rename(&self, a: &str, b: &str, e: Option<&str>) -> Got<()> {
        self.tick(false);
        self.later(|| Slow::Move(a.into(), b.into(), e.map(String::from)))
            .map_or_else(|| self.on.rename(a, b, e), Err)
    }
    fn delete(&self, p: &str, e: Option<&str>) -> Got<()> {
        self.tick(false);
        let id = self.on.on().find(p).unwrap_or(0);
        self.later(|| Slow::Delete(p.into(), e.map(String::from), id))
            .map_or_else(|| self.on.delete(p, e), Err)
    }
}

#[derive(Clone, Copy, Debug)]
struct Pair {
    /// (by computer)
    steady: [bool; 2],
    hears: bool,
    late: bool,
    ends: bool,
    /// People work on both at once; else at one until all is the same on both
    both: bool,
    gentle: bool,
    guest: bool,
    odd: bool,
    /// The time for transfers is over at once, now and then
    short: bool,
    /// When it ends in the middle the power is gone, too: what the record had since it was last made sure of is lost
    cuts: bool,
}

/// Two computers with one account.
fn two_computers(seed: u64, how: Pair) -> Result<(), String> {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let top = folder("pair");
    let dirs = ["pc1", "pc2"].map(|n| top.join(n));
    let roots = [dirs[0].join("files"), dirs[1].join("files")];
    roots.iter().for_each(|r| fs::create_dir_all(r).unwrap());
    let log = Log::default();
    let real = Arc::new(made_up(|_, _| None));
    let s = Tardy::new(real.clone(), seed, log.clone());
    let note = |t: String| log.lock().unwrap().push(t);
    let stop = AtomicBool::new(false);
    let says: Vec<Box<dyn Fn(Event) + Sync>> = (0..2)
        .map(|i| {
            let log = log.clone();
            Box::new(move |e: Event| {
                log.lock().unwrap().push(format!(
                    "    pc{} {}",
                    i + 1,
                    format!("{e:?}").replace("\\n", " ")
                ))
            }) as _
        })
        .collect();
    let make = |i: usize| {
        let mut e = engine(&dirs[i], &s, &stop, &says[i]);
        Arc::get_mut(&mut e.disk).unwrap().steady &= how.steady[i];
        e.set.patience = Duration::ZERO;
        e.guest(how.guest);
        if how.hears {
            e.watch = Some(Arc::new(crate::watch::Watch::new(&roots[i]).unwrap()));
        }
        e
    };
    let hear = |e: &mut Engine| match e.watch.clone() {
        Some(w) => {
            let news = w.wait(Duration::ZERO);
            e.heard(news);
        }
        None => e.dirty = None,
    };
    let es: [std::cell::RefCell<Option<Engine>>; 2] =
        [0, 1].map(|i| std::cell::RefCell::new(Some(make(i))));
    // (a Mac's way to write é, and the other one)
    let names = match how.odd && seed.is_multiple_of(3) {
        true => ["a", "é", "e\u{301}", "D"],
        false => ["a", "b", "c", "D"],
    };
    let (mut n, mut dear) = (0, HashSet::new());
    let mut bad: Option<String> = None;
    // (one pass, that may end in the middle)
    let pass = |i: usize| -> Got<End> {
        let mut own = es[i].borrow_mut();
        let e = own.as_mut().unwrap();
        let late = s.late.load(Ordering::Relaxed) + s.ends.load(Ordering::Relaxed);
        e.set.slice = Duration::from_secs(if how.short && (late > 0 || s.roll(3)) {
            0
        } else {
            600
        });
        e.looked = Duration::ZERO;
        hear(e);
        e.waits.all_now();
        // (these are made sure of at once: see `Store::doing` and `Store::set_about_for_good`)
        let sure = |at: &Path| -> String {
            let c = rusqlite::Connection::open(at).unwrap();
            let one = |q: &str| {
                c.query_row(q, [], |r| r.get::<_, Option<String>>(0))
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            };
            let n = one("SELECT CAST(seq AS TEXT) FROM sqlite_sequence WHERE name = 'doing'");
            let odd = one(
                "SELECT group_concat(name || value) FROM about WHERE name >= 'odd:' AND name < 'odd;'",
            );
            format!(
                "{n} {odd} {}",
                one("SELECT value FROM about WHERE name = 'token next'")
            )
        };
        let (store, before) = (dirs[i].join("store"), dirs[i].join("before"));
        let cut = how.cuts && s.ends.load(Ordering::Relaxed) > 0;
        if cut {
            let _ = fs::remove_file(&before);
            e.store.set_about_for_good("x", "x").unwrap();
            let c = rusqlite::Connection::open(&store).unwrap();
            c.execute("VACUUM INTO ?1", [before.to_str().unwrap()])
                .unwrap();
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let r = e.pass(true, false);
            (r, e.began)
        }));
        match r {
            Ok((r, began)) => {
                note(format!("  pc{} {r:?} began {began}", i + 1));
                match r {
                    Ok(End::Done(false)) if began => Ok(End::Done(true)),
                    r => r,
                }
            }
            Err(_) => {
                *own = None;
                if cut && sure(&store) == sure(&before) {
                    note(format!("    pc{}: the power is gone, too", i + 1));
                    for end in ["", "-wal", "-shm"] {
                        let _ = fs::remove_file(dirs[i].join(format!("store{end}")));
                    }
                    fs::rename(&before, &store).unwrap();
                }
                *own = Some(make(i));
                Ok(End::Done(true))
            }
        }
    };
    // (each hour everything is looked at, whatever was heard: see `deleted_before_it_arrives`)
    let hour = || {
        for e in &es {
            e.borrow_mut().as_mut().unwrap().dirty = None;
        }
    };
    let rest = || {
        s.late.store(0, Ordering::Relaxed);
        s.ends.store(0, Ordering::Relaxed);
        for k in 0..24 {
            if k < 6 && std::env::var("DD_HEARD").is_err() {
                hour();
            }
            let none = s.waits.lock().unwrap().is_empty();
            let a = pass(0);
            let b = pass(1);
            if none && a == Ok(End::Done(false)) && b == Ok(End::Done(false)) {
                return true;
            }
            s.all();
        }
        false
    };
    let clean = |m: Tree| -> Tree {
        m.into_iter()
            .filter(|(p, _)| !p.contains(".~dd"))
            .map(|(p, t)| (nfc(&p), t))
            .collect()
    };
    let mut at = 0;
    for round in 0..(3 + dice.roll(5)) {
        if !how.both {
            at = dice.roll(2);
        }
        for _ in 0..dice.roll(5) {
            let i = if how.both { dice.roll(2) } else { at };
            let mut d = Doer {
                dice: &mut dice,
                n: &mut n,
                dear: &mut dear,
                names: &names,
                root: &roots[i],
                s: &real,
                gentle: how.gentle,
                odd: how.odd,
            };
            let t = d.act(true);
            note(format!("pc{} {t}", i + 1));
        }
        for _ in 0..dice.roll(6) {
            s.late.store(
                [0, 2, 5][dice.roll(3)] * how.late as usize,
                Ordering::Relaxed,
            );
            s.ends.store(
                [0, 6, 20][dice.roll(3)] * how.ends as usize,
                Ordering::Relaxed,
            );
            let i = dice.roll(2);
            let r = pass(i);
            if let Err(w) = r {
                bad = Some(format!("{w:?}"));
            }
            if dice.roll(3) == 0 {
                let i = if how.both { dice.roll(2) } else { at };
                let mut d = Doer {
                    dice: &mut dice,
                    n: &mut n,
                    dear: &mut dear,
                    names: &names,
                    root: &roots[i],
                    s: &real,
                    gentle: how.gentle,
                    odd: how.odd,
                };
                let t = d.act(true);
                note(format!("pc{} {t}", i + 1));
            }
        }
        if how.both && dice.roll(3) > 0 {
            continue;
        }
        note(format!("== round {round}: until it's quiet"));
        let want = clean(local(&roots[at]));
        let done = rest();
        let is = [
            clean(local(&roots[0])),
            clean(local(&roots[1])),
            real.on().files(),
        ];
        let plain = |m: &Tree| -> Tree {
            let only = |d: &str| {
                let mut of = m
                    .iter()
                    .filter(|(p, t)| t.is_some() && within(p, d))
                    .peekable();
                of.peek().is_some() && of.all(|(p, _)| is_copy(p))
            };
            m.iter()
                .filter(|(p, _)| !is_copy(p) && !(only(p) && !is[2].contains_key(*p)))
                .map(|(p, t)| (p.clone(), t.clone()))
                .collect()
        };
        let spelled = names[1] == "é" && log.lock().unwrap().iter().any(|l| l.contains("SameName"));
        let clash = spelled
            || how.guest
                && es.iter().any(|e| {
                    e.borrow()
                        .as_ref()
                        .unwrap()
                        .said
                        .iter()
                        .any(|s| s.1.contains(&Block::SameName))
                });
        if !done && !clash {
            bad = Some("no end".into());
        } else if (plain(&is[0]) != is[2] || plain(&is[1]) != is[2]) && !clash {
            bad = Some("not the same".into());
        } else if !how.both && !clash && is.iter().any(|x| *x != want) {
            bad = Some(format!(
                "not as it was left at pc{}: {}",
                at + 1,
                show(want)
            ));
        }
        let outside = [
            &dirs[0].join("out"),
            &dirs[1].join("out"),
            &roots[0],
            &roots[1],
        ]
        .map(|d| local(d));
        let live: HashSet<&Vec<u8>> = is
            .iter()
            .chain(&outside)
            .flat_map(|m| m.values())
            .flatten()
            .collect();
        let binned: HashSet<Vec<u8>> = real.on().trash.iter().cloned().collect();
        let lost: Vec<&Vec<u8>> = dear.iter().filter(|t| !live.contains(t)).collect();
        let bin: HashSet<Vec<u8>> = match lost.is_empty() {
            true => HashSet::new(),
            false => {
                let at = PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("Trash/files");
                local(&at).into_values().flatten().collect()
            }
        };
        let lost: Vec<String> = lost
            .into_iter()
            .map(|t| {
                format!(
                    "{} (in the bin online: {}, here: {})",
                    String::from_utf8_lossy(t),
                    binned.contains(t),
                    bin.contains(t)
                )
            })
            .collect();
        // (with deletes on both sides what one deleted and the other moved in the same moment may be in the bin)
        if !lost.is_empty()
            && (how.gentle
                || lost
                    .iter()
                    .any(|l| l.contains("online: false, here: false"))
                || std::env::var("DD_BIN").is_ok())
        {
            bad = Some(format!("lost {lost:?}"));
        }
        dear.retain(|t| live.contains(t));
        if bad.is_some() {
            break;
        }
    }
    let r = bad.map(|b| {
        format!(
            "seed {seed} {how:?}\n{}\n{b}\npc1    {}\npc2    {}\nonline {}",
            log.lock().unwrap().join("\n"),
            show(local(&roots[0])),
            show(local(&roots[1])),
            show(real.on().files())
        )
    });
    drop(es);
    fs::remove_dir_all(top).unwrap();
    r.map_or(Ok(()), Err)
}
const PAIR: Pair = Pair {
    steady: [true; 2],
    hears: false,
    late: false,
    ends: false,
    both: true,
    gentle: true,
    guest: false,
    odd: false,
    short: false,
    cuts: false,
};
fn pairs(how: Pair) {
    std::panic::set_hook(Box::new(|i| {
        let what = i
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .unwrap_or_default();
        if what != "power cut" && what != "a scoped thread panicked" {
            eprintln!("{i}");
        }
    }));
    many(|s| two_computers(s, how));
}
macro_rules! pairs {
    ($($name:ident: $how:expr;)*) => { $(#[test] fn $name() { pairs($how) })* };
}
pairs! {
    pair_plain: PAIR;
    pair_rough: Pair { gentle: false, ..PAIR };
    pair_turns: Pair { both: false, gentle: false, ..PAIR };
    pair_late: Pair { late: true, ..PAIR };
    pair_ends: Pair { ends: true, ..PAIR };
    pair_late_turns: Pair { late: true, both: false, gentle: false, ..PAIR };
    pair_all: Pair { late: true, ends: true, hears: true, ..PAIR };
    pair_all_rough: Pair { late: true, ends: true, hears: true, gentle: false, ..PAIR };
    pair_simple: Pair { steady: [false, true], ..PAIR };
    pair_simple_all: Pair { steady: [false; 2], late: true, ends: true, hears: true, ..PAIR };
    pair_cuts: Pair { ends: true, cuts: true, ..PAIR };
    pair_cuts_turns: Pair { ends: true, cuts: true, both: false, gentle: false, ..PAIR };
    pair_cuts_all: Pair { ends: true, cuts: true, late: true, odd: true, short: true, gentle: false, ..PAIR };
    pair_cuts_simple: Pair { ends: true, cuts: true, late: true, steady: [false; 2], ..PAIR };
    pair_odd: Pair { odd: true, ..PAIR };
    pair_odd_turns: Pair { odd: true, both: false, gentle: false, ..PAIR };
    pair_odd_all: Pair { odd: true, late: true, ends: true, hears: true, short: true, gentle: false, ..PAIR };
    pair_odd_simple: Pair { odd: true, steady: [false; 2], hears: true, short: true, ..PAIR };
    pair_odd_simple_all: Pair { odd: true, steady: [false; 2], late: true, ends: true, hears: true, short: true, gentle: false, ..PAIR };
    pair_guest: Pair { guest: true, late: true, ends: true, hears: true, ..PAIR };
}

/// A folder is deleted here. The server takes longer for that than anybody waits (504), and isn't done yet when it's asked
/// whether it is. The person takes the folder back out of the trash. Then the server is done.
#[allow(dead_code)] // (the same)
fn taken_back_before_its_done(rename: bool) {
    let dir = folder("late");
    let root = dir.join("files");
    fs::create_dir_all(root.join("D")).unwrap();
    fs::write(root.join("D/photo"), "photo").unwrap();
    fs::write(root.join("x"), "x").unwrap();
    let real = Arc::new(made_up(|_, _| None));
    let s = Tardy::new(real.clone(), 1, Log::default());
    let stop = AtomicBool::new(false);
    let said = Mutex::new(Vec::new());
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    let pass = |e: &mut Engine| {
        e.waits.all_now();
        e.dirty = None;
        e.pass(false, false).unwrap();
    };
    let away = if rename {
        root.join("E")
    } else {
        dir.join("trashed")
    };
    fs::rename(root.join("D"), &away).unwrap();
    s.late.store(1, Ordering::Relaxed);
    pass(&mut e);
    s.late.store(0, Ordering::Relaxed);
    let w: Vec<Slow> = std::mem::take(&mut *s.waits.lock().unwrap());
    assert_eq!(w.len(), 1, "{w:?}");
    fs::rename(&away, root.join("D")).unwrap();
    pass(&mut e);
    s.waits.lock().unwrap().extend(w);
    s.all();
    for _ in 0..5 {
        pass(&mut e);
    }
    let here = show(local(&root));
    let all: Vec<Event> = said
        .lock()
        .unwrap()
        .iter()
        .filter(|e| !matches!(e, Event::Trouble(_)))
        .cloned()
        .collect();
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(here, "D=(dir)  D/photo=photo  x=x", "{all:?}");
}

// ---------------------------------------------------------------- what's asked first, and what a dry run says

#[derive(Clone, Copy, Debug)]
struct Ask {
    steady: bool,
    /// Never more than this many deletes in one pass without a yes (0: always a yes)
    many: usize,
    /// Before each sync a dry run says what it would do
    dry: bool,
    /// Other folders are ticked, or it's a resync
    rules: bool,
}
fn dump(at: &Path) -> Vec<String> {
    let c = rusqlite::Connection::open(at).unwrap();
    let mut out = Vec::new();
    for t in ["items", "about", "doubt", "was", "sent", "doing"] {
        let mut q = c.prepare(&format!("SELECT * FROM {t}")).unwrap();
        let n = q.column_count();
        let rows = q.query_map([], |r| {
            Ok((0..n)
                .map(|i| format!("{:?}", r.get::<_, rusqlite::types::Value>(i).unwrap()))
                .collect::<Vec<_>>()
                .join(","))
        });
        out.extend(rows.unwrap().map(|r| format!("{t}: {}", r.unwrap())));
    }
    out
}
fn says_what_it_does(seed: u64, how: Ask) -> Result<(), String> {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let dir = folder("ask");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let log = Log::default();
    let real = made_up(|_, _| None);
    let note = |t: String| log.lock().unwrap().push(t);
    let stop = AtomicBool::new(false);
    let said = Mutex::new(Vec::new());
    let say = |e: Event| {
        log.lock()
            .unwrap()
            .push(format!("    {}", format!("{e:?}").replace("\\n", " ")));
        said.lock().unwrap().push(e);
    };
    let ticks = std::cell::Cell::new(0);
    let make = || {
        let mut e = engine(&dir, &real, &stop, &say);
        Arc::get_mut(&mut e.disk).unwrap().steady &= how.steady;
        e.set.patience = Duration::ZERO;
        if how.many > 0 {
            e.set.many = how.many;
        }
        match ticks.get() {
            1 => e.scope.set_list(&["/*".into(), "!/a/*".into()]),
            2 => e.scope.set_list(&["/D".into(), "/b".into()]),
            _ => {}
        }
        e
    };
    let names = ["a", "b", "c", "D"];
    let (mut n, mut dear) = (0, HashSet::new());
    let mut bad: Option<String> = None;
    let texts = |m: &Tree| -> HashSet<Vec<u8>> { m.values().flatten().cloned().collect() };
    let sides = || {
        let mut here = local(&root);
        here.retain(|p, _| !p.contains(".~dd"));
        [here, real.on().files()]
    };
    'all: for round in 0..(3 + dice.roll(5)) {
        for _ in 0..(1 + dice.roll(8)) {
            let here = dice.roll(2) == 0;
            let mut d = Doer {
                dice: &mut dice,
                n: &mut n,
                dear: &mut dear,
                names: &names,
                root: &root,
                s: &real,
                gentle: false,
                odd: false,
            };
            let t = d.act(here);
            note(format!("here:{here} {t}"));
        }
        let mut resync = false;
        if how.rules && dice.roll(3) == 0 {
            match dice.roll(3) {
                0 => resync = true,
                _ => ticks.set(dice.roll(3)),
            }
            note(format!(
                "== round {round}: resync {resync}, ticks {}",
                ticks.get()
            ));
        }
        let was = sides();
        let mut would = Vec::new();
        if how.dry {
            // (the first of all makes the record)
            drop(Store::open(&dir.join("store")).unwrap());
            let before = dump(&dir.join("store"));
            said.lock().unwrap().clear();
            let mut e = make();
            e.fresh = resync;
            let r = e.pass(false, true);
            drop(e);
            if r != Ok(End::Done(false)) {
                bad = Some(format!("dry: {r:?}"));
                break;
            }
            let after = dump(&dir.join("store"));
            if before != after {
                let new: Vec<&String> = after.iter().filter(|x| !before.contains(x)).collect();
                bad = Some(format!("a dry run wrote to the record: {new:?}"));
                break;
            }
            if sides() != was {
                bad = Some("a dry run did something".into());
                break;
            }
            for e in said.lock().unwrap().iter() {
                if let Event::Would(s, p) = e {
                    would.push((s.clone(), p.clone()));
                }
            }
        }
        said.lock().unwrap().clear();
        let mut e = make();
        if resync {
            e.resync().unwrap();
        }
        let mut done = false;
        let mut asked = false;
        for _ in 0..12 {
            e.waits.all_now();
            e.dirty = None;
            let before = sides();
            let r = e.pass(how.many == 0, false);
            note(format!("  {r:?} began {}", e.began));
            let after = sides();
            match r {
                Ok(End::TooMany(..)) => {
                    if before != after {
                        bad = Some("it asks, and has done something".into());
                        break 'all;
                    }
                    asked = true;
                    break;
                }
                Ok(End::Done(false)) if !e.began => done = true,
                Ok(_) => {}
                Err(w) => {
                    bad = Some(format!("{w:?}"));
                    break 'all;
                }
            }
            if how.many > 0 {
                let deleted = said
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|e| matches!(e, Event::Deleted(..)))
                    .count();
                for side in [0, 1] {
                    let left: HashSet<Vec<u8>> = after.iter().flat_map(&texts).collect();
                    let gone = texts(&before[side])
                        .into_iter()
                        .filter(|t| !left.contains(t))
                        .count();
                    // (one that's written over isn't deleted)
                    if gone >= how.many && deleted > 0 {
                        let over = said
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|e| {
                                matches!(
                                    e,
                                    Event::Uploaded { new: false, .. } | Event::Downloaded(_)
                                )
                            })
                            .count();
                        if gone >= how.many + over {
                            bad = Some(format!("{gone} are gone unasked"));
                            break 'all;
                        }
                    }
                }
            }
            if done {
                break;
            }
        }
        if asked {
            // (some say yes now, some only later)
            if dice.roll(2) == 0 {
                note("  yes".into());
                let r = e.pass(true, false);
                note(format!("  {r:?}"));
            }
            continue;
        }
        if !done && e.waits.all().is_empty() {
            bad = Some("no end".into());
            break;
        }
        if how.dry && done {
            let is = sides();
            let mut off = Vec::new();
            for (s, side) in [(0, Side::Here), (1, Side::There)] {
                let (a, b) = (texts(&was[s]), texts(&is[s]));
                let at = |k: usize, p: &String| was[k].get(p).cloned().flatten();
                // (what it said that would come to this side. One that has another name there by now is told by the one here)
                let comes = would.iter().filter(|(st, _)| match st {
                    Step::Upload(_) => s == 1,
                    Step::Download(_) | Step::KeepBoth(_) | Step::Compare(_) => s == 0,
                    _ => false,
                });
                let (comes, came) = (comes.count(), b.difference(&a).count());
                // (the other way round: two that change names are sent, and are there already)
                if came > comes {
                    off.push(format!("{came} came to {side:?}, and {comes} were said to"));
                }
                let goes: Vec<Vec<u8>> = would
                    .iter()
                    .filter(|(st, _)| matches!(st, Step::Delete(x, _) if *x == side))
                    .filter_map(|(_, p)| at(s, p))
                    .collect();
                for (_, p) in would.iter().filter(|(st, p)| {
                    matches!(st, Step::Delete(x, _) if *x == side)
                        && at(s, p).is_some()
                        && is[s].get(p) == was[s].get(p)
                }) {
                    off.push(format!("{p} should have been deleted: {side:?}"));
                }
                // (written over by what comes)
                let over = would.iter().filter(|(st, _)| match s {
                    1 => matches!(st, Step::Upload(_)),
                    _ => matches!(st, Step::Download(_) | Step::KeepBoth(_) | Step::Compare(_)),
                });
                let over = over.count();
                let unsaid: Vec<_> = a.difference(&b).filter(|t| !goes.contains(t)).collect();
                if unsaid.len() > over {
                    off.push(format!("{} went from {side:?} unsaid", unsaid.len()));
                }
            }
            if !off.is_empty() {
                bad = Some(format!("{off:?}\nit said {would:?}"));
                break;
            }
        }
    }
    let r = bad.map(|b| {
        format!(
            "seed {seed} {how:?}\n{}\n{b}\nhere  {}\nthere {}",
            log.lock().unwrap().join("\n"),
            show(local(&root)),
            show(real.on().files())
        )
    });
    fs::remove_dir_all(dir).unwrap();
    r.map_or(Ok(()), Err)
}
const ASK: Ask = Ask {
    steady: true,
    many: 0,
    dry: true,
    rules: false,
};
#[test]
fn dry_run_says_what_happens() {
    many(|s| says_what_it_does(s, ASK));
}
#[test]
fn dry_run_says_what_happens_simple() {
    many(|s| {
        says_what_it_does(
            s,
            Ask {
                steady: false,
                ..ASK
            },
        )
    });
}
#[test]
fn many_deletes_are_asked_about() {
    many(|s| {
        says_what_it_does(
            s,
            Ask {
                many: 3,
                dry: false,
                rules: true,
                ..ASK
            },
        )
    });
}
#[test]
fn many_deletes_are_asked_about_simple() {
    many(|s| {
        says_what_it_does(
            s,
            Ask {
                many: 3,
                dry: false,
                rules: true,
                steady: false,
            },
        )
    });
}

// ---------------------------------------------------------------- two computers and two services

#[derive(Clone, Copy, Debug)]
struct Four {
    steady: [bool; 2],
    hears: bool,
    late: bool,
    ends: bool,
    gentle: bool,
    odd: bool,
    /// The person waits until both services are done with everything before they do something else
    calm: bool,
}

/// One folder on two computers, which two services sync, each with its own server. Answers whether a copy was left.
fn two_services(seed: u64, how: Four) -> Result<(), String> {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let top = folder("four");
    let dirs = ["pc1", "pc2"].map(|n| top.join(n));
    let roots = [dirs[0].join("files"), dirs[1].join("files")];
    for d in &dirs {
        for s in ["files", "one", "two"] {
            fs::create_dir_all(d.join(s)).unwrap();
        }
    }
    let log = Log::default();
    let reals = [0, 1].map(|_| Arc::new(made_up(|_, _| None)));
    let servers =
        [0, 1].map(|k: usize| Tardy::new(reals[k].clone(), seed * 2 + k as u64, log.clone()));
    let note = |t: String| log.lock().unwrap().push(t);
    let stop = AtomicBool::new(false);
    let says: Vec<Box<dyn Fn(Event) + Sync>> = (0..4)
        .map(|i| {
            let log = log.clone();
            Box::new(move |e: Event| {
                log.lock().unwrap().push(format!(
                    "    pc{} s{} {}",
                    i / 2 + 1,
                    i % 2 + 1,
                    format!("{e:?}").replace("\\n", " ")
                ))
            }) as _
        })
        .collect();
    let patience = std::cell::Cell::new(Duration::from_secs(3600));
    let make = |i: usize| {
        let (pc, k) = (i / 2, i % 2);
        let mut e = engine(
            &dirs[pc].join(["one", "two"][k]),
            &servers[k],
            &stop,
            &says[i],
        );
        let mut d = Disk::new(&roots[pc]);
        d.own = format!("s{k}-");
        d.steady &= how.steady[pc];
        e.disk = Arc::new(d);
        e.set.patience = patience.get();
        e.guest(true);
        if how.hears {
            e.watch = Some(Arc::new(crate::watch::Watch::new(&roots[pc]).unwrap()));
        }
        e
    };
    let es: [std::cell::RefCell<Option<Engine>>; 4] =
        [0, 1, 2, 3].map(|i| std::cell::RefCell::new(Some(make(i))));
    let pass = |i: usize| -> Got<End> {
        let mut own = es[i].borrow_mut();
        let e = own.as_mut().unwrap();
        e.set.patience = patience.get();
        match e.watch.clone() {
            Some(w) => {
                let news = w.wait(Duration::ZERO);
                e.heard(news);
            }
            None => e.dirty = None,
        }
        e.waits.all_now();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let r = e.pass(true, false);
            (r, e.began)
        }));
        match r {
            Ok((r, began)) => {
                note(format!(
                    "  pc{} s{} {r:?} began {began}",
                    i / 2 + 1,
                    i % 2 + 1
                ));
                match r {
                    Ok(End::Done(false)) if began => Ok(End::Done(true)),
                    r => r,
                }
            }
            Err(_) => {
                *own = None;
                *own = Some(make(i));
                Ok(End::Done(true))
            }
        }
    };
    let rest = |most: usize| {
        for s in &servers {
            s.late.store(0, Ordering::Relaxed);
            s.ends.store(0, Ordering::Relaxed);
        }
        for n in 0..most {
            if n % 5 == 4 {
                es.iter()
                    .for_each(|e| e.borrow_mut().as_mut().unwrap().dirty = None);
            }
            let none = servers.iter().all(|s| s.waits.lock().unwrap().is_empty());
            let all: Vec<Got<End>> = (0..4).map(pass).collect();
            // (one that only waits for the other one to bring something isn't done)
            if none && all.iter().all(|r| *r == Ok(End::Done(false))) {
                return true;
            }
            servers.iter().for_each(Tardy::all);
        }
        false
    };
    let names = ["a", "b", "c", "D"];
    let (mut n, mut dear) = (0, HashSet::new());
    let mut bad: Option<String> = None;
    for _ in 0..(2 + dice.roll(4)) {
        let at = dice.roll(2);
        for _ in 0..(1 + dice.roll(4)) {
            let i = if how.calm { at } else { dice.roll(2) };
            let mut d = Doer {
                dice: &mut dice,
                n: &mut n,
                dear: &mut dear,
                names: &names,
                root: &roots[i],
                s: &reals[0],
                gentle: how.gentle,
                odd: how.odd,
            };
            let t = d.act(true);
            note(format!("pc{} {t}", i + 1));
        }
        for _ in 0..dice.roll(9) {
            for s in &servers {
                s.late.store(
                    [0, 2, 5][dice.roll(3)] * how.late as usize,
                    Ordering::Relaxed,
                );
                s.ends.store(
                    [0, 6, 20][dice.roll(3)] * how.ends as usize,
                    Ordering::Relaxed,
                );
            }
            let i = dice.roll(4);
            if let Err(w) = pass(i) {
                bad = Some(format!("{w:?}"));
            }
        }
        if how.calm {
            rest(20);
        }
    }
    note("== until it's quiet".into());
    if !rest(16) {
        patience.set(Duration::ZERO);
        note("== and their patience is over".into());
        if !rest(40) {
            bad = Some("no end".into());
        }
    }
    let raw = [
        local(&roots[0]),
        local(&roots[1]),
        reals[0].on().files(),
        reals[1].on().files(),
    ];
    let outside = [local(&dirs[0].join("out")), local(&dirs[1].join("out"))];
    let live: HashSet<&Vec<u8>> = raw
        .iter()
        .chain(&outside)
        .flat_map(|m| m.values())
        .flatten()
        .collect();
    let bin: HashSet<Vec<u8>> = match dear.iter().all(|t| live.contains(t)) {
        true => HashSet::new(),
        false => local(&PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("Trash/files"))
            .into_values()
            .flatten()
            .collect(),
    };
    let bins: HashSet<Vec<u8>> = reals.iter().flat_map(|r| r.on().trash.clone()).collect();
    let lost: Vec<String> = dear
        .iter()
        .filter(|t| !live.contains(t))
        .map(|t| {
            format!(
                "{} (in a bin online: {}, here: {})",
                String::from_utf8_lossy(t),
                bins.contains(t),
                bin.contains(t)
            )
        })
        .collect();
    if !lost.is_empty() && (how.gentle || lost.iter().any(|l| l.contains("false"))) {
        bad = Some(format!("lost {lost:?}"));
    }
    let told = log.lock().unwrap().iter().any(|l| l.contains("SameName"));
    let plain = |m: &Tree| -> Tree {
        let m: Tree = m
            .iter()
            .filter(|(p, _)| !p.contains(".~dd"))
            .map(|(p, t)| (nfc(p), t.clone()))
            .collect();
        let only = |d: &str| {
            let mut of = m
                .iter()
                .filter(|(p, t)| t.is_some() && within(p, d))
                .peekable();
            of.peek().is_some() && of.all(|(p, _)| is_copy(p))
        };
        m.iter()
            .filter(|(p, _)| !is_copy(p) && !(only(p) && !raw[2].contains_key(*p)))
            .map(|(p, t)| (p.clone(), t.clone()))
            .collect()
    };
    let all = raw.each_ref().map(plain);
    if bad.is_none() && !told && all.iter().any(|x| *x != all[0]) {
        bad = Some("not the same".into());
    }
    if told && bad.as_deref() == Some("no end") {
        bad = None;
    }
    let copies = raw
        .iter()
        .flat_map(|m| m.keys())
        .filter(|p| p.split('/').any(is_copy))
        .count();
    if bad.is_none() && copies > 6 {
        bad = Some(format!("{copies} copies"));
    }
    let r = bad.map(|b| {
        format!(
            "seed {seed} {how:?}\n{}\n{b}\npc1 {}\npc2 {}\none {}\ntwo {}",
            log.lock().unwrap().join("\n"),
            show(raw[0].clone()),
            show(raw[1].clone()),
            show(raw[2].clone()),
            show(raw[3].clone())
        )
    });
    drop(es);
    fs::remove_dir_all(top).unwrap();
    r.map_or(Ok(()), Err)
}
const FOUR: Four = Four {
    steady: [true; 2],
    hears: false,
    late: false,
    ends: false,
    gentle: true,
    odd: false,
    calm: false,
};
fn fours(how: Four) {
    std::panic::set_hook(Box::new(|i| {
        let what = i
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .unwrap_or_default();
        if what != "power cut" && what != "a scoped thread panicked" {
            eprintln!("{i}");
        }
    }));
    many(|s| two_services(s, how));
}
macro_rules! fours {
    ($($name:ident: $how:expr;)*) => { $(#[test] fn $name() { fours($how) })* };
}
fours! {
    four_plain: FOUR;
    four_calm: Four { calm: true, gentle: false, ..FOUR };
    four_late: Four { late: true, ..FOUR };
    four_ends: Four { ends: true, ..FOUR };
    four_all: Four { late: true, ends: true, hears: true, odd: true, ..FOUR };
    four_all_rough: Four { late: true, ends: true, hears: true, odd: true, gentle: false, ..FOUR };
    four_simple: Four { steady: [false; 2], late: true, ends: true, hears: true, ..FOUR };
}

/// Something new can't go up, which is told. Then it's deleted here, or gets a name that can. The app still has it on its list
/// ("Doesn't sync"), and nothing takes it off: no line is about that name any more.
#[test]
fn what_was_held_back_and_is_gone_is_taken_off_the_list() {
    let mut left = Vec::new();
    for act in ["deleted", "renamed", "deleted online"] {
        let dir = folder("gone");
        let root = dir.join("files");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("L"), "one").unwrap();
        let s = Stub {
            real: Arc::new(made_up(|_, _| None)),
            hard: Mutex::default(),
            no: No::Denied("no".into()),
        };
        let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
        let say = |e: Event| said.lock().unwrap().push(e);
        let mut e = engine(&dir, &s, &stop, &say);
        assert!(settle(&mut e));
        said.lock().unwrap().clear();
        s.hard.lock().unwrap().extend(["name", "lock"]);
        let mut pass = |n: usize| {
            for _ in 0..n {
                e.waits.all_now();
                e.dirty = None;
                e.pass(false, false).unwrap();
            }
        };
        let what = if act == "deleted online" { "L" } else { "#1" };
        fs::write(root.join(what), "text").unwrap();
        pass(4);
        assert_eq!(on_the_list(&said.lock().unwrap()), [what]);
        match act {
            "deleted" => fs::remove_file(root.join("#1")).unwrap(),
            "renamed" => fs::rename(root.join("#1"), root.join("fine")).unwrap(),
            _ => {
                let id = s.real.on().find("L").unwrap();
                s.real.on().delete(id);
                fs::remove_file(root.join("L")).unwrap();
            }
        }
        pass(4);
        assert_eq!(show(local(&root)), show(s.real.on().files()));
        let list = on_the_list(&said.lock().unwrap());
        if !list.is_empty() {
            left.push(format!("{act}: {list:?}"));
        }
        drop(e);
        fs::remove_dir_all(dir).unwrap();
    }
    assert!(
        left.is_empty(),
        "both sides are the same, and on the list: {left:?}"
    );
}

/// The same with a name that's written in another way on the drive (as a Mac does it): it's still there, so it's still told of.
#[test]
fn what_is_still_there_stays_on_the_list_however_its_written() {
    let dir = folder("spelled");
    let root = dir.join("files");
    fs::create_dir_all(root.join("Cafe\u{301}")).unwrap();
    let s = Stub {
        real: Arc::new(made_up(|_, _| None)),
        hard: Mutex::new(["name", "lock"].into()),
        no: No::Denied("no".into()),
    };
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    fs::write(root.join("Cafe\u{301}/#1"), "text").unwrap();
    for _ in 0..4 {
        e.waits.all_now();
        e.dirty = None;
        e.pass(false, false).unwrap();
    }
    let list = on_the_list(&said.lock().unwrap());
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(list, ["Caf\u{e9}/#1"]);
}

/// A new file is sent and there's no answer. It's deleted here, and only then the server is done with it. Another computer
/// may get it meanwhile. That it's deleted has to be seen when it arrives, not at the next look at everything, in an hour.
#[test]
fn deleted_before_it_arrives() {
    let dir = folder("late");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let log = Log::default();
    let real = Arc::new(made_up(|_, _| None));
    let s = Tardy::new(real.clone(), 1, log.clone());
    let stop = AtomicBool::new(false);
    let say = |e: Event| println!("{e:?}");
    let mut e = engine(&dir, &s, &stop, &say);
    fs::write(root.join("x"), "x").unwrap();
    assert!(settle(&mut e));
    e.watch = Some(Arc::new(crate::watch::Watch::new(&root).unwrap()));
    e.dirty = None;
    e.pass(false, false).unwrap();
    let pass = |e: &mut Engine| {
        let news = e.watch.clone().unwrap().wait(Duration::ZERO);
        println!("news {news:?}");
        e.heard(news);
        e.waits.all_now();
        let r = e.pass(false, false).unwrap();
        println!("{r:?} began {} dirty {:?}", e.began, e.dirty);
    };
    fs::write(root.join("c"), "text").unwrap();
    s.late.store(1, Ordering::Relaxed);
    s.on.on().next += 1;
    pass(&mut e);
    s.late.store(0, Ordering::Relaxed);
    assert_eq!(s.waits.lock().unwrap().len(), 1);
    let w = s.waits.lock().unwrap().remove(0);
    fs::remove_file(root.join("c")).unwrap();
    pass(&mut e);
    pass(&mut e);
    s.waits.lock().unwrap().push(w);
    s.all();
    for _ in 0..6 {
        pass(&mut e);
    }
    let up = show(real.on().files());
    let here = show(local(&root));
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!((&here[..], &up[..]), ("x=x", "x=x"));
}

/// A storage that's connected to the server isn't there for now (a NAS that's off). What somebody writes in it here waits.
/// Nothing else would tell the person that it isn't online.
#[test]
fn an_edit_in_a_storage_thats_away_is_told_of() {
    let dir = folder("away");
    let root = dir.join("files");
    fs::create_dir_all(root.join("S")).unwrap();
    fs::write(root.join("S/a.txt"), "a").unwrap();
    let s = Stub {
        real: Arc::new(made_up(|_, _| None)),
        hard: Mutex::default(),
        no: No::NotFound,
    };
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope.set_list(&["/*".into(), "/S".into()]);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    s.hard.lock().unwrap().insert("away");
    s.real.on().touch(TOP_ID);
    fs::write(root.join("S/a.txt"), "edited").unwrap();
    fs::write(root.join("S/new.txt"), "new").unwrap();
    for _ in 0..12 {
        e.waits.all_now();
        e.dirty = None;
        let r = e.pass(false, false);
        println!("{r:?} began {}", e.began);
    }
    e.tell_waiting();
    let said: Vec<Event> = said.lock().unwrap().clone();
    let up = show(s.real.on().files());
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up, "S=(dir)  S/a.txt=a");
    let told = said
        .iter()
        .any(|e| !matches!(e, Event::Trouble(t) if t.starts_with('[')) && *e != Event::Starting);
    assert!(told, "not a word of it: {said:?}");
}

/// The same with a folder that the server can't list, for days (an error of its own). That the folder can't be looked into is
/// one line in the log. That what's written in it isn't online is on no list.
#[test]
fn an_edit_in_a_folder_that_cant_be_listed_is_told_of() {
    let dir = folder("dark");
    let root = dir.join("files");
    fs::create_dir_all(root.join("X")).unwrap();
    fs::write(root.join("X/a.txt"), "a").unwrap();
    let s = Stub {
        real: Arc::new(made_up(|_, _| None)),
        hard: Mutex::default(),
        no: No::NotFound,
    };
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    s.hard.lock().unwrap().insert("dark");
    let x = s.real.on().find("X").unwrap();
    s.real.on().touch(x);
    fs::write(root.join("X/a.txt"), "edited").unwrap();
    fs::write(root.join("X/new.txt"), "new").unwrap();
    for n in 0..12 {
        if n == 4 {
            e.store
                .set_about("dark", &(now() - 3 * 86_400).to_string())
                .unwrap();
        }
        e.waits.all_now();
        e.dirty = None;
        e.pass(false, false).unwrap();
    }
    // (that's how it runs all the time: only a sync by hand tells of the folder itself in the end, see `tell_waiting`)
    let list = on_the_list(&said.lock().unwrap());
    let up = show(s.real.on().files());
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    println!("online {up}, on the list {list:?}");
    assert!(
        up.contains("edited") || list.iter().any(|p| within("X/a.txt", p)),
        "the edit: online {up}, on the list {list:?}"
    );
    assert!(
        up.contains("new") || list.iter().any(|p| within("X/new.txt", p)),
        "the new one: online {up}, on the list {list:?}"
    );
}
