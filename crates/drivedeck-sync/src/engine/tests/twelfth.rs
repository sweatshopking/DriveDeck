//! What the twelfth round of reading tried.
use super::*;

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}

fn later(e: &mut Engine) {
    e.waits.all_now();
    e.dirty = None;
    e.pass(false, false).unwrap();
}

/// A server on which this happens to the next `n` requests of a kind; before (true) or after.
type Next = Arc<Mutex<Vec<(bool, &'static str, No)>>>;
fn moody() -> (Made0, Next) {
    let n = Next::default();
    let n2 = n.clone();
    let s = made_up(move |before, what| {
        let mut n = n2.lock().unwrap();
        let at = n.iter().position(|x| (x.0, x.1) == (before, what))?;
        Some(n.remove(at).2)
    });
    (s, n)
}

fn world(files: &[&str], then: impl FnOnce(&Path, &Made0, &Next, &mut Engine, &Mutex<Vec<Event>>)) {
    let dir = folder("twelfth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for f in files {
        fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        fs::write(root.join(f), f).unwrap();
    }
    let (s, next) = moody();
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    then(&root, &s, &next, &mut e, &said);
    fs::remove_dir_all(dir).unwrap();
}

/// An edit doesn't get through once (locked), and the person undoes it. Much later somebody edits the file online.
#[test]
fn an_edit_that_never_went_up_and_was_undone() {
    world(&["letter.txt"], |root, s, next, e, _| {
        fs::write(root.join("letter.txt"), "a slip").unwrap();
        next.lock().unwrap().push((true, "put", No::Locked));
        later(e);
        fs::write(root.join("letter.txt"), "letter.txt").unwrap();
        for _ in 0..4 {
            later(e);
        }
        let id = s.on().find("letter.txt").unwrap();
        s.on().write(id, b"written online".to_vec(), 5, true);
        for _ in 0..4 {
            later(e);
        }
        assert_eq!(show(local(root)), "letter.txt=written online");
    });
}

/// A file has a name online that it can't have here. It's edited here once, then online again and again.
#[test]
fn a_name_that_cant_be_here_and_edits() {
    world(&["letter.txt"], |root, s, _, e, _| {
        let id = s.on().find("letter.txt").unwrap();
        s.on().mv(id, TOP_ID, &"あ".repeat(90));
        for _ in 0..3 {
            later(e);
        }
        fs::write(root.join("letter.txt"), "mine").unwrap();
        for _ in 0..3 {
            later(e);
        }
        assert_eq!(online(s, &"あ".repeat(90)).as_deref(), Some(&b"mine"[..]));
        for n in 0..4 {
            s.on()
                .write(id, format!("theirs {n}").into_bytes(), 5 + n, true);
            for _ in 0..3 {
                later(e);
            }
        }
        assert_eq!(show(local(root)), "letter.txt=theirs 3");
    });
}

/// A new file arrives online, but the answer is lost. It gets another name here before the next pass.
#[test]
fn a_new_one_whose_answer_is_lost_gets_another_name() {
    world(&["a.txt"], |root, s, next, e, _| {
        fs::write(root.join("new.txt"), "new").unwrap();
        next.lock()
            .unwrap()
            .push((false, "put", No::Offline("cut".into())));
        e.dirty = None;
        let _ = e.pass(false, false);
        assert!(online(s, "new.txt").is_some());
        fs::rename(root.join("new.txt"), root.join("good name.txt")).unwrap();
        for _ in 0..4 {
            later(e);
        }
        assert_eq!(show(local(root)), "a.txt=a.txt  good name.txt=new");
    });
}

/// The same, and it's deleted here.
#[test]
fn a_new_one_whose_answer_is_lost_is_deleted() {
    world(&["a.txt"], |root, s, next, e, _| {
        fs::write(root.join("new.txt"), "new").unwrap();
        next.lock()
            .unwrap()
            .push((false, "put", No::Offline("cut".into())));
        e.dirty = None;
        let _ = e.pass(false, false);
        assert!(online(s, "new.txt").is_some());
        fs::remove_file(root.join("new.txt")).unwrap();
        for _ in 0..4 {
            later(e);
        }
        assert_eq!(show(local(root)), "a.txt=a.txt");
    });
}

/// An edit arrives online, but the answer is lost. All is the same after the next pass. Days later somebody edits it online.
#[test]
fn an_edit_whose_answer_is_lost_and_one_online_later() {
    world(&["letter.txt"], |root, s, next, e, _| {
        fs::write(root.join("letter.txt"), "mine").unwrap();
        next.lock()
            .unwrap()
            .push((false, "put", No::Offline("cut".into())));
        e.dirty = None;
        let _ = e.pass(false, false);
        assert_eq!(online(s, "letter.txt").as_deref(), Some(&b"mine"[..]));
        for _ in 0..4 {
            later(e);
        }
        let id = s.on().find("letter.txt").unwrap();
        s.on().write(id, b"written online".to_vec(), 5, true);
        for _ in 0..4 {
            later(e);
        }
        assert_eq!(show(local(root)), "letter.txt=written online");
    });
}

/// The same, then two versions here, and the first is put back online (from the versions).
#[test]
fn an_older_version_is_put_back_online() {
    world(&["letter.txt"], |root, s, next, e, _| {
        let id = s.on().find("letter.txt").unwrap();
        s.on().mv(id, TOP_ID, &"あ".repeat(90));
        for _ in 0..3 {
            later(e);
        }
        let _ = next;
        for t in ["one", "two!!"] {
            fs::write(root.join("letter.txt"), t).unwrap();
            for _ in 0..3 {
                later(e);
            }
        }
        s.on().write(id, b"one".to_vec(), 50, true);
        for _ in 0..4 {
            later(e);
        }
        assert_eq!(show(s.on().files()), format!("{}=one", "あ".repeat(90)));
    });
}

/// One program that runs on and on, and hears of what happens here, as `run::stay` does it. `how`: what the drive and the
/// server are like.
fn long(seed: u64, trouble: usize, odd: bool) -> Result<(), String> {
    let dir = folder("long");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let log = Log::default();
    let mut dice = Dice(seed.wrapping_mul(0x517C_C1B7_2722_0A95) | 1);
    let people = Arc::new(Mutex::new(People {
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
        log: log.clone(),
        names: names(6),
    }));
    let often = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (p2, o2) = (people.clone(), often.clone());
    let shelf: Arc<Mutex<Option<Arc<Made0>>>> = Default::default();
    let s2 = shelf.clone();
    let server = Arc::new(made_up(move |before, what| {
        let often = o2.load(Ordering::Relaxed);
        if often == 0 {
            return None;
        }
        let mut p = p2.lock().unwrap_or_else(|e| e.into_inner());
        if before && what != "delete" && p.dice.roll(often) == 0 {
            if p.dice.roll(2) == 0 {
                p.here();
                p.log("somebody here", local(&p.root));
            } else if let Some(s) = s2.lock().unwrap().clone() {
                p.there(&mut s.on());
                p.log("somebody there", s.on().files());
            }
        }
        if p.dice.roll(often) != 0 {
            return None;
        }
        let kind = p.dice.roll(6);
        p.log(
            &format!("trouble {kind} with {what}, before: {before}"),
            BTreeMap::new(),
        );
        match kind {
            0 | 1 => Some(No::Offline("gone".into())),
            2 => Some(No::Busy(None, "busy".into())),
            3 => Some(No::Refused(500, "oops".into())),
            4 if before && what != "body" => Some(No::Locked),
            _ => None,
        }
    }));
    *shelf.lock().unwrap() = Some(server.clone());
    let simple = seed % 4 == 1;
    let bin = seed % 5 != 2;
    server.about.lock().unwrap().trash = bin;
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let needless = Mutex::new(Vec::new());
    let say = |e: Event| {
        log.lock().unwrap().push(format!("{e:?}"));
        if let Event::KeptBoth(at, copy) = &e
            && trouble == 0
            && !odd
            && !seed.is_multiple_of(3)
            && let (Ok(is), Ok(kept)) = (fs::read(root.join(at)), fs::read(root.join(copy)))
        {
            let p = people.lock().unwrap_or_else(|e| e.into_inner());
            let came = |t: &Vec<u8>, there: bool| {
                p.by.get(t).is_none_or(|by| *by == there)
                    || p.moved.iter().any(|m| m.0 == there && m.2.contains_key(t))
            };
            if !came(&is, true) || !came(&kept, false) {
                needless.lock().unwrap().push(copy.clone());
            }
        }
        said.lock().unwrap().push(e);
    };
    let strict = Strict(&server, AtomicBool::new(false));
    let who: &dyn Server = if odd { &strict } else { &*server };
    let start = || {
        let mut e = engine(&dir, who, &stop, &say);
        if simple {
            let mut d = Disk::new(&root);
            d.steady = false;
            e.disk = Arc::new(d);
        }
        e.set.settle = Duration::from_millis(3 * (seed % 2));
        e.set.rules.guest = seed.is_multiple_of(3);
        e.scope.guest = e.set.rules.guest;
        e.set.patience = Duration::ZERO;
        e.watch = Some(Arc::new(crate::watch::Watch::new(&root).unwrap()));
        e
    };
    let mut e = start();
    let hear = |e: &mut Engine| {
        let w = e.watch.clone().unwrap();
        let news = w.wait(Duration::ZERO);
        e.heard(news);
    };
    let tell = |why: &str| {
        let last = log.lock().unwrap();
        let few = std::env::var("DD_LOG").ok().and_then(|s| s.parse().ok());
        let few: usize = few.unwrap_or(5);
        Err(format!(
            "seed {seed} trouble {trouble}: {why}\nhere  {}\nthere {}\n{}",
            show(local(&root)),
            show(server.on().files()),
            last[last.len().saturating_sub(few)..].join("\n")
        ))
    };
    let rest = |e: &mut Engine| -> bool {
        for _ in 0..16 {
            hear(e);
            match e.pass(true, false) {
                Ok(End::Done(false)) => {
                    hear(e);
                    if e.pass(true, false) == Ok(End::Done(false)) {
                        return true;
                    }
                }
                Ok(End::Done(_)) => {
                    std::thread::sleep(e.set.settle * 2);
                    e.waits.all_now();
                    e.said.clear();
                }
                r => panic!("{r:?}"),
            }
        }
        false
    };
    let rounds = 3 + dice.roll(8);
    for _ in 0..rounds {
        if odd {
            strict.1.store(dice.roll(3) == 0, Ordering::Relaxed);
            server.on().touch(TOP_ID);
        }
        {
            let mut p = people.lock().unwrap_or_else(|e| e.into_inner());
            (0..p.dice.roll(6)).for_each(|_| p.here());
            (0..p.dice.roll(6)).for_each(|_| p.there(&mut server.on()));
            p.log("before, here", local(&root));
            p.log("before, there", server.on().files());
        }
        if trouble > 0 {
            often.store(trouble + dice.roll(30), Ordering::Relaxed);
            for _ in 0..1 + dice.roll(3) {
                hear(&mut e);
                let r = e.pass(true, false);
                log.lock().unwrap().push(format!("-- {r:?}"));
                if dice.roll(2) == 0 {
                    e.waits.all_now();
                }
            }
            often.store(0, Ordering::Relaxed);
            if dice.roll(3) > 0 {
                continue;
            }
        }
        if !rest(&mut e) {
            if odd {
                continue;
            }
            return tell("no rest");
        }
        let copies = needless.lock().unwrap().clone();
        if !copies.is_empty() {
            return tell(&format!("needless {copies:?}"));
        }
        let mut p = people.lock().unwrap_or_else(|e| e.into_inner());
        (p.cut, p.was, p.moved) = Default::default();
        if dice.roll(6) == 0 {
            drop(p);
            e = start();
        }
    }
    if odd {
        strict.1.store(false, Ordering::Relaxed);
        server.on().touch(TOP_ID);
    }
    if !rest(&mut e) && !odd {
        return tell("no rest");
    }
    // (and whoever looks at everything finds nothing more)
    e.dirty = None;
    e.store.set_about("listed", "").unwrap();
    e.pass(false, false).ok();
    if e.began && !odd {
        return tell("something was missed");
    }
    if odd {
        // (what still waits does so quietly)
        for n in 0..14 {
            hear(&mut e);
            let r = e.pass(true, false);
            if r.is_err() || e.began && n > 9 {
                return tell("it never comes to rest");
            }
        }
        if local(&root).len() > 60 {
            return tell("so many");
        }
    }
    let (mut here, mut there) = (local(&root), server.on().files());
    let gone = server.on().trash.clone();
    let seen: HashSet<Vec<u8>> = here
        .values()
        .chain(there.values())
        .flatten()
        .chain(gone.iter().filter(|_| trouble > 0))
        .cloned()
        .collect();
    for t in &people.lock().unwrap().dear {
        if !seen.contains(t) {
            return tell(&format!("lost {:?}", String::from_utf8_lossy(t)));
        }
    }
    let same = |e: &Event| matches!(e, Event::Blocked(_, Block::SameName));
    let same = said.lock().unwrap().iter().any(same);
    here.retain(|p, t| t.is_none() || !is_copy(p));
    let bin = |p: &str| p.starts_with(crate::scope::DELETED);
    there.retain(|p, _| !bin(p));
    let files = |m: BTreeMap<String, Option<Vec<u8>>>| -> BTreeMap<String, Vec<u8>> {
        m.into_iter()
            .filter_map(|(p, t)| Some((nfc(&p), t?)))
            .collect()
    };
    if !same && !odd && files(here) != files(there) {
        return tell("not the same");
    }
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    Ok(())
}

fn longs(trouble: usize, odd: bool) {
    let (from, to) = how_many(400);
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
                    let r = std::panic::catch_unwind(|| long(seed, trouble, odd));
                    let r = r.unwrap_or(Err(format!("seed {seed}: panic")));
                    if let Err(e) = r {
                        bad.lock().unwrap().push(e);
                    }
                }
            });
        }
    });
    let bad = bad.into_inner().unwrap();
    assert!(
        bad.is_empty(),
        "{} bad\n{}",
        bad.len(),
        bad[..bad.len().min(6)].join("\n\n")
    );
}
#[test]
#[ignore = "random and slow: DD_DATE=1 DD_SEED=1 DD_MANY=2000"]
fn long_quiet() {
    longs(0, false);
}
#[test]
#[ignore = "random and slow: DD_DATE=1 DD_SEED=1 DD_MANY=2000"]
fn long_with_trouble() {
    longs(4, false);
}

#[test]
#[ignore = "random and slow: DD_DATE=1 DD_SEED=1 DD_MANY=2000"]
fn long_odd_quiet() {
    longs(0, true);
}
#[test]
#[ignore = "random and slow: DD_DATE=1 DD_SEED=1 DD_MANY=2000"]
fn long_odd_with_trouble() {
    longs(4, true);
}

/// A server on which the folder "c" may only be read, nothing may be deleted in "b", and "a" is a storage that's away at times.
struct Strict<'a>(&'a Made0, AtomicBool);
impl Strict<'_> {
    fn top(p: &str) -> (&str, bool) {
        p.split_once('/').map_or((p, false), |x| (x.0, true))
    }
    fn is_dir(&self, top: &str) -> bool {
        let s = self.0.on();
        s.find(top).is_some_and(|i| s.things[&i].text.is_none())
    }
    fn can(&self, p: &str) -> Can {
        let (top, inside) = Self::top(p);
        if !self.is_dir(top) {
            return Can::ALL;
        }
        match (top, inside) {
            ("c", inside) => Can {
                delete: !inside,
                rename: !inside,
                write: false,
                add: false,
            },
            ("b", true) => Can {
                delete: false,
                rename: false,
                ..Can::ALL
            },
            _ => Can::ALL,
        }
    }
    fn mount(&self, p: &str) -> String {
        let (top, _) = Self::top(p);
        let is = matches!(top, "a" | "b" | "c") && self.is_dir(top);
        if is { "shared".into() } else { String::new() }
    }
    fn gone(&self, p: &str, inside: bool) -> Got<()> {
        let (top, i) = Self::top(p);
        let away = top == "a" && self.1.load(Ordering::Relaxed) && self.is_dir("a");
        match away && (i || !inside) {
            true => Err(No::Busy(None, "away".into())),
            false => Ok(()),
        }
    }
    fn dress(&self, p: &str, i: Item) -> Item {
        let away = p == "a" && i.dir && self.1.load(Ordering::Relaxed);
        Item {
            can: self.can(p),
            mount: self.mount(p),
            away,
            ..i
        }
    }
    fn up(p: &str) -> &str {
        p.rsplit_once('/').map_or("", |x| x.0)
    }
    fn may(&self, yes: bool) -> Got<()> {
        yes.then_some(()).ok_or(No::Denied("no".into()))
    }
}
impl Server for Strict<'_> {
    fn about(&self) -> Got<About> {
        self.0.about()
    }
    fn look(&self, p: &str) -> Got<Item> {
        self.gone(p, false)?;
        Ok(self.dress(p, self.0.look(p)?))
    }
    fn list(&self, p: &str) -> Got<Listing> {
        self.gone(p, false)?;
        let l = self.0.list(p)?;
        let items = l.items.into_iter();
        Ok(Listing {
            items: items.map(|i| self.dress(&join(p, &i.name), i)).collect(),
            me: self.dress(p, l.me),
        })
    }
    fn get(&self, p: &str, e: &str, f: u64, t: &mut dyn Write, x: Far) -> Got<()> {
        self.gone(p, true)?;
        self.0.get(p, e, f, t, x)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.gone(up.path, true)?;
        self.may(match up.over {
            Some(_) => self.can(up.path).write,
            None => self.can(Self::up(up.path)).add,
        })?;
        self.0.put(up)
    }
    fn make_dir(&self, p: &str) -> Got<Made> {
        self.gone(p, true)?;
        self.may(self.can(Self::up(p)).add)?;
        self.0.make_dir(p)
    }
    fn rename(&self, a: &str, b: &str, e: Option<&str>) -> Got<()> {
        self.gone(a, false)?;
        self.gone(b, true)?;
        self.may(self.can(a).rename)?;
        self.may(Self::up(a) == Self::up(b) || self.can(Self::up(b)).add)?;
        self.0.rename(a, b, e)
    }
    fn delete(&self, p: &str, e: Option<&str>) -> Got<()> {
        self.gone(p, false)?;
        self.may(self.can(p).delete)?;
        self.0.delete(p, e)
    }
}

/// With OneDrive's client in the same folder: a letter is written on here, and on another computer it gets another name.
/// OneDrive's client is just bringing that one, still as it was, under its new name.
#[test]
fn an_edit_and_the_old_one_under_a_new_name_from_the_other_service() {
    world(&["letter.txt", "x.txt"], |root, s, _, e, said| {
        e.guest(true);
        e.set.patience = Duration::ZERO;
        later(e);
        fs::write(root.join("letter.txt"), "a day of work").unwrap();
        let f = fs::File::options()
            .write(true)
            .open(root.join("letter.txt"))
            .unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(5000))
            .unwrap();
        drop(f);
        let id = s.on().find("letter.txt").unwrap();
        s.on().mv(id, TOP_ID, "Letter to Ann.txt");
        fs::write(root.join("Letter to Ann.txt"), "letter.txt").unwrap();
        // (it was only just written)
        e.set.settle = Duration::from_secs(1000);
        later(e);
        e.set.settle = Duration::ZERO;
        for _ in 0..5 {
            later(e);
        }
        let all = local(root);
        let up = s.on().files();
        let work = |m: &BTreeMap<String, Option<Vec<u8>>>| {
            m.values()
                .any(|t| t.as_deref() == Some(&b"a day of work"[..]))
        };
        let said = said.lock().unwrap();
        let said: Vec<_> = said
            .iter()
            .filter(|e| !matches!(e, Event::Trouble(_)))
            .collect();
        assert!(
            work(&all) || work(&up),
            "here {}, online {}, {said:?}",
            show(all),
            show(up)
        );
    });
}

/// The list of one folder doesn't come once.
struct NoList<'a>(
    &'a Made0,
    Mutex<Option<&'static str>>,
    Mutex<Option<&'static str>>,
);
impl Server for NoList<'_> {
    fn about(&self) -> Got<About> {
        self.0.about()
    }
    fn look(&self, p: &str) -> Got<Item> {
        self.0.look(p)
    }
    fn list(&self, p: &str) -> Got<Listing> {
        let mut no = self.1.lock().unwrap();
        if no.is_some_and(|x| x == p) {
            *no = None;
            return Err(No::Refused(500, "oops".into()));
        }
        self.0.list(p)
    }
    fn get(&self, p: &str, e: &str, f: u64, t: &mut dyn Write, x: Far) -> Got<()> {
        let mut no = self.2.lock().unwrap();
        if no.is_some_and(|x| x == p) {
            *no = None;
            return Err(No::Refused(500, "oops".into()));
        }
        drop(no);
        self.0.get(p, e, f, t, x)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.0.put(up)
    }
    fn make_dir(&self, p: &str) -> Got<Made> {
        self.0.make_dir(p)
    }
    fn rename(&self, a: &str, b: &str, e: Option<&str>) -> Got<()> {
        self.0.rename(a, b, e)
    }
    fn delete(&self, p: &str, e: Option<&str>) -> Got<()> {
        self.0.delete(p, e)
    }
}

/// Somebody shares "Team", and "Team/Plans" by itself, too. A new file in it gets here in one of the two places. Then one list
/// doesn't come.
#[test]
fn a_folder_thats_there_twice_and_a_list_that_doesnt_come() {
    let dir = folder("twelfth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let real = made_up(|_, _| None);
    let (team, plans) = {
        let mut s = real.on();
        let team = s.add(TOP_ID, "Team", None, 0, false);
        let plans = s.add(team, "Plans", None, 0, false);
        s.also = Some(("Plans".into(), plans));
        (team, plans)
    };
    let s = NoList(&real, Mutex::default(), Mutex::default());
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    for _ in 0..3 {
        later(&mut e);
    }
    real.on().add(plans, "a.txt", Some(b"a".to_vec()), 5, true);
    real.on().touch(TOP_ID);
    *s.2.lock().unwrap() = Some("Plans/a.txt");
    later(&mut e);
    *s.1.lock().unwrap() = Some("Team");
    // (something else was done in it)
    real.on().add(team, "b.txt", Some(b"b".to_vec()), 5, true);
    for _ in 0..6 {
        later(&mut e);
    }
    let (here, up) = (show(local(&root)), show(real.on().files()));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(here, up);
}

/// Only half of a file is online (it was cut off, with the ETag that this program knows). Sending it again has to wait for
/// two minutes, as the file is locked.
#[test]
fn half_a_file_online_thats_locked_for_a_moment() {
    world(&["film.mkv", "x"], |root, s, next, e, said| {
        let id = s.on().find("film.mkv").unwrap();
        {
            let mut on = s.on();
            let t = on.things.get_mut(&id).unwrap();
            (t.text, t.hashed) = (Some(b"fil".to_vec()), false);
            on.touch(TOP_ID);
        }
        next.lock().unwrap().push((true, "put", No::Locked));
        // (half a minute between them)
        for _ in 0..4 {
            e.pass(false, false).unwrap();
            s.on().touch(TOP_ID);
        }
        for _ in 0..6 {
            later(e);
        }
        let up = online(s, "film.mkv").unwrap();
        let said = said.lock().unwrap();
        let said: Vec<_> = said
            .iter()
            .filter(|e| matches!(e, Event::Blocked(..)))
            .collect();
        assert_eq!(
            String::from_utf8(up).unwrap(),
            "film.mkv",
            "{said:?} {}",
            show(local(root))
        );
    });
}

/// On a stick: an edit's answer got lost once. Later another new file never gets through, and the edited one is deleted here.
#[test]
fn a_lost_answer_and_a_delete_on_a_stick() {
    world(&["letter.txt", "x"], |root, s, next, e, said| {
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        later(e);
        fs::write(root.join("letter.txt"), "mine").unwrap();
        let cut = || No::Offline("cut".into());
        next.lock().unwrap().push((false, "put", cut()));
        e.dirty = None;
        let _ = e.pass(false, false);
        for _ in 0..4 {
            later(e);
        }
        assert_eq!(online(s, "letter.txt").as_deref(), Some(&b"mine"[..]));
        // (months later)
        fs::write(root.join("virus.exe"), "v").unwrap();
        fs::remove_file(root.join("letter.txt")).unwrap();
        let no = (0..50).map(|_| (true, "put", No::Refused(415, "a virus".into())));
        next.lock().unwrap().extend(no);
        for _ in 0..8 {
            later(e);
        }
        let said = said.lock().unwrap();
        let said: Vec<_> = said
            .iter()
            .filter(|e| matches!(e, Event::Blocked(..)))
            .collect();
        assert_eq!(there(s), ["x"], "{said:?}");
    });
}

/// One folder online can never be looked into (its storage is broken). A file somewhere else is deleted online.
#[test]
fn one_folder_that_can_never_be_looked_into_and_a_delete_elsewhere() {
    let dir = folder("twelfth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let real = made_up(|_, _| None);
    {
        let mut s = real.on();
        let a = s.add(TOP_ID, "Broken", None, 0, false);
        s.add(a, "a.txt", Some(b"a".to_vec()), 5, true);
        s.add(TOP_ID, "letter.txt", Some(b"a".to_vec()), 5, true);
        for n in 0..5 {
            s.add(TOP_ID, &format!("{n}.txt"), Some(b"n".to_vec()), 5, true);
        }
    }
    let s = NoList(&real, Mutex::default(), Mutex::default());
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    for _ in 0..3 {
        later(&mut e);
    }
    said.lock().unwrap().clear();
    let id = real.on().find("Broken").unwrap();
    real.on().touch(id);
    let id = real.on().find("0.txt").unwrap();
    real.on().delete(id);
    let id = real.on().find("letter.txt").unwrap();
    real.on().delete(id);
    fs::write(root.join("letter.txt"), "a day of work").unwrap();
    let some = |e: &mut Engine| {
        for _ in 0..6 {
            *s.1.lock().unwrap() = Some("Broken");
            later(e);
        }
    };
    some(&mut e);
    // (for now they may be in there)
    assert!(root.join("0.txt").exists() && online(&real, "letter.txt").is_none());
    let ago = |e: &Engine, s: i64| e.store.set_about("dark", &(now() - s).to_string()).unwrap();
    ago(&e, 7200);
    some(&mut e);
    let told = |e: &Event| matches!(e, Event::Blocked(p, _) if p == "letter.txt");
    assert!(said.lock().unwrap().iter().any(told));
    // (but not for ever)
    ago(&e, 90_000);
    some(&mut e);
    let (here, up) = (local(&root), real.on().files());
    assert!(!root.join("0.txt").exists(), "{here:?}");
    assert_eq!(
        up.get("letter.txt").cloned().flatten(),
        Some(b"a day of work".to_vec())
    );
    // (and once it can be looked into again, it starts anew)
    later(&mut e);
    assert_eq!(e.store.about("dark").unwrap(), "");
    fs::remove_dir_all(dir).unwrap();
}

/// A file is deleted here, and a folder gets its name. So online it steps aside, to "a (moving 3f).txt", and goes to the trash
/// under that name. Then it's brought back from there, and can't get another name for some minutes (it's locked), or never
/// (only what's online comes here).
fn back_from_the_trash_with_a_passing_name(locked: bool) {
    world(&["a.txt", "x"], |root, s, next, e, said| {
        fs::remove_file(root.join("a.txt")).unwrap();
        fs::create_dir(root.join("a.txt")).unwrap();
        fs::write(root.join("a.txt/b"), "b").unwrap();
        for _ in 0..3 {
            later(e);
        }
        let odd = said.lock().unwrap().iter().find_map(|e| match e {
            Event::Moved(Side::There, _, to) => Some(to.clone()),
            _ => None,
        });
        let odd = odd.unwrap();
        assert!(odd.contains("moving") && online(s, &odd).is_none());
        s.on().add(TOP_ID, &odd, Some(b"a.txt".to_vec()), 5, true);
        if locked {
            let no = (0..3).map(|_| (true, "rename", No::Locked));
            next.lock().unwrap().extend(no);
        } else {
            e.set.rules.up = false;
        }
        // (half a minute between them)
        for _ in 0..10 {
            e.pass(false, false).unwrap();
        }
        for _ in 0..6 {
            later(e);
        }
        let n = |all: BTreeMap<String, Option<Vec<u8>>>| {
            let is = |t: &&Option<Vec<u8>>| t.as_deref() == Some(&b"a.txt"[..]);
            all.values().filter(is).count()
        };
        let (here, up) = (local(root), s.on().files());
        let all = format!("here {}\nonline {}", show(here.clone()), show(up.clone()));
        assert_eq!((n(here), n(up)), (1, 1), "{all}");
    });
}
#[test]
fn a_passing_name_that_stays_for_some_minutes() {
    back_from_the_trash_with_a_passing_name(true);
}
#[test]
fn a_passing_name_when_nothing_goes_up() {
    back_from_the_trash_with_a_passing_name(false);
}

/// A folder gets another name, a file in it is written on, and it gets its name back, all within some seconds: before a pass,
/// but the watch is asked in between (as `run::stay` does it until it's quiet).
#[test]
fn a_folder_with_another_name_for_some_seconds() {
    world(&["Docs/letter.txt", "x"], |root, s, _, e, _| {
        e.watch = Some(Arc::new(crate::watch::Watch::new(root).unwrap()));
        later(e);
        let hear = |e: &mut Engine| {
            let news = e.watch.clone().unwrap().wait(Duration::ZERO);
            e.heard(news);
        };
        hear(e);
        for _ in 0..3 {
            e.pass(false, false).unwrap();
        }
        assert!(e.dirty.as_ref().is_some_and(|d| d.is_empty()));
        fs::rename(root.join("Docs"), root.join("Docs2")).unwrap();
        hear(e);
        fs::write(root.join("Docs2/letter.txt"), "a day of work").unwrap();
        hear(e);
        fs::rename(root.join("Docs2"), root.join("Docs")).unwrap();
        hear(e);
        for _ in 0..10 {
            e.pass(false, false).unwrap();
            hear(e);
        }
        let up = online(s, "Docs/letter.txt").unwrap();
        assert_eq!(String::from_utf8(up).unwrap(), "a day of work");
    });
}
