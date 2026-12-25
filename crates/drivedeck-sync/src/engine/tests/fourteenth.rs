//! What the fourteenth round of reading tried.
use super::*;

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}

fn later(e: &mut Engine) {
    e.waits.all_now();
    e.dirty = None;
    e.pass(false, false).unwrap();
}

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
    let dir = folder("fourteenth");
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
    if !files.is_empty() {
        assert!(settle(&mut e));
    }
    said.lock().unwrap().clear();
    then(&root, &s, &next, &mut e, &said);
    fs::remove_dir_all(dir).unwrap();
}

/// The very first sync, which can take days. One upload arrives, but its answer is lost. The person goes on writing.
#[test]
fn a_first_sync_and_an_edit_after_a_lost_answer() {
    world(&[], |root, s, next, e, said| {
        fs::write(root.join("letter.txt"), "a start").unwrap();
        let cut = || No::Offline("cut".into());
        next.lock()
            .unwrap()
            .extend([(false, "put", cut()), (true, "look", cut())]);
        e.dirty = None;
        assert!(e.pass(false, false).is_err());
        assert_eq!(online(s, "letter.txt").as_deref(), Some(&b"a start"[..]));
        fs::write(root.join("letter.txt"), "a day of work").unwrap();
        for _ in 0..4 {
            later(e);
        }
        let said: Vec<_> = said
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, Event::KeptBoth(..)))
            .cloned()
            .collect();
        assert_eq!(
            (show(local(root)), show(s.on().files())),
            (
                "letter.txt=a day of work".into(),
                "letter.txt=a day of work".into()
            ),
            "{said:?}"
        );
    });
}

/// A big new file: the server puts its pieces together for longer than anybody waits for its answer, and longer than until
/// the next pass, too. Then it's there. `act`: what the person does meanwhile.
fn arrives_late(act: impl FnOnce(&Path), want: &str) {
    world(&["x"], |root, s, next, e, said| {
        fs::write(root.join("film.mkv"), "film").unwrap();
        next.lock()
            .unwrap()
            .push((true, "put", No::Refused(0, "no answer".into())));
        e.dirty = None;
        e.pass(false, false).unwrap();
        // (half a minute later: still at it)
        e.pass(false, false).unwrap();
        // (now it's done. And that one's sum comes from what was sent)
        s.on()
            .add(TOP_ID, "film.mkv", Some(b"film".to_vec()), 5, true);
        act(root);
        for _ in 0..5 {
            later(e);
        }
        let said: Vec<_> = said
            .lock()
            .unwrap()
            .iter()
            .filter(|e| !matches!(e, Event::Trouble(..)))
            .cloned()
            .collect();
        assert_eq!(show(local(root)), want, "{said:?}");
    });
}
#[test]
fn a_big_one_that_arrives_late_and_is_deleted() {
    arrives_late(|r| fs::remove_file(r.join("film.mkv")).unwrap(), "x=x");
}
#[test]
fn a_big_one_that_arrives_late_and_gets_another_name() {
    arrives_late(
        |r| fs::rename(r.join("film.mkv"), r.join("Holiday.mkv")).unwrap(),
        "Holiday.mkv=film  x=x",
    );
}
#[test]
fn a_big_one_that_arrives_late_and_is_edited() {
    arrives_late(
        |r| fs::write(r.join("film.mkv"), "a longer film").unwrap(),
        "film.mkv=a longer film  x=x",
    );
}

/// A folder goes to the trash, and before anybody asked the watch a new one has its name and was looked at.
#[test]
fn a_new_folder_with_the_name_of_one_that_left_is_watched() {
    world(&["Docs/letter.txt", "x"], |root, s, _, e, _| {
        e.watch = Some(Arc::new(crate::watch::Watch::new(root).unwrap()));
        later(e);
        let hear = |e: &mut Engine| {
            let news = e.watch.clone().unwrap().wait(Duration::ZERO);
            e.heard(news);
        };
        hear(e);
        // (the hourly look at everything is about to begin)
        let away = root.with_file_name("trashed");
        fs::rename(root.join("Docs"), &away).unwrap();
        fs::create_dir(root.join("Docs")).unwrap();
        fs::write(root.join("Docs/letter.txt"), "new").unwrap();
        e.dirty = None;
        for _ in 0..6 {
            e.pass(true, false).unwrap();
            hear(e);
        }
        assert_eq!(online(s, "Docs/letter.txt").as_deref(), Some(&b"new"[..]));
        fs::write(root.join("Docs/letter.txt"), "a day of work").unwrap();
        for _ in 0..6 {
            hear(e);
            e.pass(true, false).unwrap();
        }
        let up = online(s, "Docs/letter.txt").unwrap();
        assert_eq!(String::from_utf8(up).unwrap(), "a day of work");
    });
}

/// With OneDrive's client in the same folder. On another computer somebody puts last year's report aside ("report old.txt")
/// and begins a new one with its name. Nextcloud's side heard of both (or only of the first yet); OneDrive's client was
/// quicker with the new report here, and still fetches the old one.
fn put_aside_and_begun_anew(both: bool) {
    world(&["report.txt", "x"], |root, s, _, e, said| {
        e.guest(true);
        e.set.patience = Duration::ZERO;
        later(e);
        said.lock().unwrap().clear();
        let id = s.on().find("report.txt").unwrap();
        s.on().mv(id, TOP_ID, "report old.txt");
        if both {
            s.on().add(
                TOP_ID,
                "report.txt",
                Some(b"this year's".to_vec()),
                1_700_000_000,
                true,
            );
        }
        fs::write(root.join("report.txt.partial"), "this year's").unwrap();
        fs::rename(root.join("report.txt.partial"), root.join("report.txt")).unwrap();
        for _ in 0..3 {
            later(e);
        }
        if !both {
            // (the other computer gets to it)
            let new = s.on().find("report.txt");
            if new.is_none() {
                s.on().add(
                    TOP_ID,
                    "report.txt",
                    Some(b"this year's".to_vec()),
                    1_700_000_000,
                    true,
                );
            }
        }
        for _ in 0..5 {
            later(e);
        }
        let said: Vec<_> = said
            .lock()
            .unwrap()
            .iter()
            .filter(|e| !matches!(e, Event::Trouble(..)))
            .map(|e| format!("{e:?}"))
            .collect();
        let (here, up) = (local(root), s.on().files());
        let is = |t: &Option<Vec<u8>>| t.as_deref() == Some(&b"report.txt"[..]);
        assert!(
            here.values().any(is) || up.values().any(is),
            "last year's is nowhere: here {}, online {}\n{}",
            show(here),
            show(up),
            said.join("\n")
        );
    });
}
#[test]
fn a_report_put_aside_and_a_new_one_begun() {
    put_aside_and_begun_anew(true);
}
#[test]
fn a_report_put_aside_and_a_new_one_begun_a_bit_later() {
    put_aside_and_begun_anew(false);
}

/// The other way round: OneDrive's client brought the new name of the old report here. Nextcloud on the other computer saw
/// both at once: the new report as an edit of "report.txt", which is there already, and the old one (big) as a new file that's
/// still on its way up.
#[test]
fn a_report_put_aside_here_and_the_new_one_online() {
    world(&["report.txt", "x"], |root, s, _, e, said| {
        e.guest(true);
        e.set.patience = Duration::ZERO;
        later(e);
        said.lock().unwrap().clear();
        let id = s.on().find("report.txt").unwrap();
        s.on()
            .write(id, b"this year's".to_vec(), 1_700_000_000, true);
        fs::rename(root.join("report.txt"), root.join("report old.txt")).unwrap();
        for _ in 0..5 {
            later(e);
        }
        let said: Vec<_> = said
            .lock()
            .unwrap()
            .iter()
            .filter(|e| !matches!(e, Event::Trouble(..)))
            .map(|e| format!("{e:?}"))
            .collect();
        let (here, up) = (local(root), s.on().files());
        let is = |t: &Option<Vec<u8>>| t.as_deref() == Some(&b"report.txt"[..]);
        assert!(
            here.values().any(is) || up.values().any(is),
            "last year's is nowhere: here {}, online {}\n{}",
            show(here),
            show(up),
            said.join("\n")
        );
    });
}

/// A big folder is moved here into another one that's on another storage online (somebody's share, a group's folder): the
/// server copies all of it then, for longer than anybody waits for its answer.
fn moved_for_long(guest: bool) {
    world(
        &["Pics/1.jpg", "Pics/2.jpg", "Pics/3.jpg", "Team/x"],
        |root, s, next, e, said| {
            e.guest(guest);
            e.set.patience = Duration::ZERO;
            later(e);
            said.lock().unwrap().clear();
            fs::rename(root.join("Pics"), root.join("Team/Pics")).unwrap();
            next.lock()
                .unwrap()
                .push((true, "rename", No::Offline("no answer".into())));
            e.dirty = None;
            // (it's at it, and the first one is there)
            let _ = e.pass(false, false);
            let new = {
                let mut s = s.on();
                let up = s.find("Team").unwrap();
                let new = s.add(up, "Pics", None, 0, false);
                s.add(new, "1.jpg", Some(b"Pics/1.jpg".to_vec()), 5, true);
                new
            };
            // (half a minute later, and a minute)
            later(e);
            later(e);
            // (then it's done, if nobody came between)
            {
                let mut s = s.on();
                for n in ["2.jpg", "3.jpg"] {
                    if s.things.contains_key(&new) && s.kid(new, n).is_none() {
                        s.add(new, n, Some(format!("Pics/{n}").into_bytes()), 5, true);
                    }
                }
                if let Some(old) = s.find("Pics") {
                    s.delete(old);
                }
            }
            for _ in 0..8 {
                later(e);
            }
            let want = "Team=(dir)  Team/Pics=(dir)  Team/Pics/1.jpg=Pics/1.jpg  Team/Pics/2.jpg=Pics/2.jpg  Team/Pics/3.jpg=Pics/3.jpg  Team/x=Team/x";
            let said: Vec<_> = said
                .lock()
                .unwrap()
                .iter()
                .filter(|e| !matches!(e, Event::Trouble(..)))
                .map(|e| format!("{e:?}"))
                .collect();
            assert_eq!(
                (show(local(root)), show(s.on().files())),
                (want.into(), want.into()),
                "{}",
                said.join("\n")
            );
        },
    );
}
#[test]
#[ignore = "known: the connection breaks while the server copies a folder to another storage. Two folders, nothing lost"]
fn a_big_folder_moved_to_another_storage() {
    moved_for_long(false);
}
#[test]
fn a_big_folder_moved_to_another_storage_with_a_guest() {
    moved_for_long(true);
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

struct Pc {
    root: PathBuf,
    stores: [PathBuf; 2],
}

#[derive(Clone, Copy, Debug)]
struct How {
    /// Drives without lasting numbers, by computer
    simple: [bool; 2],
    /// They hear of changes, as `run::stay` does
    watch: bool,
    /// One in so many requests has no answer
    trouble: usize,
    /// The second service leaves out the folder "c"
    out: bool,
    /// Works on both computers at once
    both: bool,
    /// Programs start anew
    starts: bool,
    /// The first service has folders that may only be read, or be away
    strict: bool,
    /// The second service goes only up (1), only down (2), or deletes nothing online (3)
    way: u8,
}

/// As `two::side_by_side`, with other drives, lost answers, and what's heard.
fn mixed(seed: u64, how: How) -> Result<bool, String> {
    let top = folder("mix");
    let pcs = ["pc1", "pc2"].map(|name| {
        let dir = top.join(name);
        let root = dir.join("files");
        fs::create_dir_all(&root).unwrap();
        // (`engine` puts the record of an odd drive somewhere else, by this name)
        let own = top.file_name().unwrap().to_string_lossy().into_owned();
        let stores = ["one", "two"].map(|s| dir.join(format!("{own}-{name}-{s}")));
        stores.iter().for_each(|s| fs::create_dir(s).unwrap());
        Pc { root, stores }
    });
    let log = Mutex::new(Vec::new());
    let often = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let servers = [1u64, 2].map(|n| {
        let d = Mutex::new(Dice(
            seed.wrapping_mul(0x2545_F491_4F6C_DD1D).wrapping_add(n) | 1,
        ));
        let often = often.clone();
        made_up(move |_, what| {
            let o = often.load(Ordering::Relaxed);
            if o == 0 {
                return None;
            }
            let mut d = d.lock().unwrap();
            if d.roll(o) != 0 {
                return None;
            }
            let _ = what;
            Some(match d.roll(4) {
                0 | 1 => No::Offline("gone".into()),
                2 => No::Refused(500, "oops".into()),
                _ => No::Busy(None, "busy".into()),
            })
        })
    });
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let stop = AtomicBool::new(false);
    let say: Vec<Box<dyn Fn(Event) + Sync>> = (0..4)
        .map(|i| {
            let log = &log;
            let at = format!("pc{} service{}", i / 2 + 1, i % 2 + 1);
            Box::new(move |e: Event| log.lock().unwrap().push(format!("{at} {e:?}"))) as _
        })
        .collect();
    let strict = Strict(&servers[0], AtomicBool::new(false));
    let start = |i: usize| {
        let (p, s) = (&pcs[i / 2], i % 2);
        let who: &dyn Server = if how.strict && s == 0 {
            &strict
        } else {
            &servers[s]
        };
        let mut e = engine(&p.stores[s], who, &stop, &say[i]);
        let mut d = Disk::new(&p.root);
        d.own = format!("s{s}-");
        d.steady &= !how.simple[i / 2];
        e.disk = Arc::new(d);
        e.set.rules.one_case = std::env::var("DD_CASE").is_ok() && crate::run::one_case(&p.root);
        e.set.rules.guest = true;
        e.scope.guest = true;
        e.set.patience = Duration::from_secs(3600);
        if how.out && s == 1 {
            e.scope.set_list(&["/*".into(), "!/c/*".into()]);
        }
        if s == 1 {
            e.set.rules.up = how.way != 2;
            e.set.rules.down = how.way != 1;
            e.set.rules.delete_there = how.way != 3;
        }
        if how.watch {
            e.watch = Some(Arc::new(crate::watch::Watch::new(&p.root).unwrap()));
        }
        e
    };
    let mut engines: Vec<Engine> = (0..4).map(start).collect();
    let mut people: Vec<People> = pcs
        .iter()
        .map(|p| People {
            dice: Dice(dice.roll(1 << 30) as u64 | 1),
            root: p.root.clone(),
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
        })
        .collect();
    let tell = |why: &str| {
        let log = log.lock().unwrap();
        let few = std::env::var("DD_LOG").map_or(12, |n| n.parse().unwrap());
        Err(format!(
            "seed {seed}: {why}\npc1 {}\npc2 {}\none {}\ntwo {}\n{}",
            show(local(&pcs[0].root)),
            show(local(&pcs[1].root)),
            show(servers[0].on().files()),
            show(servers[1].on().files()),
            log[log.len().saturating_sub(few)..].join("\n")
        ))
    };
    let hear = |e: &mut Engine| match e.watch.clone() {
        Some(w) => e.heard(w.wait(Duration::ZERO)),
        None => e.dirty = None,
    };
    let (mut n, mut dear) = (0, HashSet::new());
    for _ in 0..2 + dice.roll(4) {
        let at = dice.roll(2);
        let s = dice.roll(2);
        if !how.both {
            for x in [(1 - at) * 2 + s, at * 2 + s] {
                hear(&mut engines[x]);
                for _ in 0..12 {
                    match engines[x].pass(true, false) {
                        Ok(End::Done(false)) => break,
                        Ok(_) => engines[x].waits.all_now(),
                        r => return tell(&format!("{r:?}")),
                    }
                    hear(&mut engines[x]);
                }
            }
        }
        for _ in 0..1 + dice.roll(4) {
            let at = if how.both { dice.roll(2) } else { at };
            people[at].n = n;
            people[at].dear = std::mem::take(&mut dear);
            people[at].here();
            n = people[at].n + 1;
            dear = std::mem::take(&mut people[at].dear);
            log.lock().unwrap().push(format!(
                "-- someone at pc{}: {}",
                at + 1,
                show(local(&pcs[at].root))
            ));
        }
        often.store(how.trouble, Ordering::Relaxed);
        if how.strict {
            strict.1.store(dice.roll(3) == 0, Ordering::Relaxed);
            servers[0].on().touch(TOP_ID);
        }
        for _ in 0..dice.roll(8) {
            let x = dice.roll(4);
            hear(&mut engines[x]);
            let r = engines[x].pass(true, false);
            log.lock()
                .unwrap()
                .push(format!("pc{} service{} -- {r:?}", x / 2 + 1, x % 2 + 1));
            if r.is_err() && how.trouble == 0 {
                return tell(&format!("{r:?}"));
            }
            if dice.roll(2) == 0 {
                engines[x].waits.all_now();
            }
            if how.starts && dice.roll(5) == 0 {
                engines[x] = start(x);
            }
        }
        often.store(0, Ordering::Relaxed);
    }
    if how.strict {
        strict.1.store(false, Ordering::Relaxed);
        servers[0].on().touch(TOP_ID);
    }
    let rest = |engines: &mut Vec<Engine>| {
        (0..30).any(|_| {
            let mut all = true;
            for e in engines.iter_mut() {
                e.waits.all_now();
                e.said.clear();
                hear(e);
                all &= e.pass(true, false) == Ok(End::Done(false)) && !e.began;
            }
            all
        })
    };
    let patient = !rest(&mut engines);
    if patient {
        engines
            .iter_mut()
            .for_each(|e| e.set.patience = Duration::ZERO);
        if !rest(&mut engines) {
            // (something has the name of what the other service leaves out: that's told, and tried again)
            let told = |l: &String| l.contains("SameName") || l.contains("LeftOut");
            if how.out && log.lock().unwrap().iter().any(told) {
                fs::remove_dir_all(top).unwrap();
                return Ok(false);
            }
            return tell("no rest");
        }
    }
    if how.watch {
        // (whoever looks at everything finds nothing more)
        for e in &mut engines {
            e.dirty = None;
            e.store.set_about("listed", "").unwrap();
            e.pass(true, false).ok();
            if e.began {
                return tell("something was missed");
            }
        }
    }
    if log
        .lock()
        .unwrap()
        .iter()
        .any(|l| l.contains("SameName") || how.out && l.contains("LeftOut"))
    {
        fs::remove_dir_all(top).unwrap();
        return Ok(false);
    }
    let sides = [
        local(&pcs[0].root),
        local(&pcs[1].root),
        servers[0].on().files(),
        servers[1].on().files(),
    ];
    let copies = sides
        .iter()
        .flat_map(|s| s.keys())
        .filter(|p| is_copy(p))
        .count();
    if !patient && copies > 0 && !how.both && !how.strict && how.trouble == 0 {
        return tell("a needless copy");
    }
    for t in &dear {
        let there = |s: &BTreeMap<_, Option<Vec<u8>>>| s.values().flatten().any(|x| x == t);
        if !sides.iter().any(there) {
            // (deleted on the other one at the same time, or something there)
            let binned = servers.iter().any(|s| s.on().trash.contains(t));
            if !(how.both || how.trouble > 0) || !binned {
                return tell(&format!(
                    "lost {:?} (in the trash: {binned})",
                    String::from_utf8_lossy(t)
                ));
            }
        }
    }
    if how.strict {
        fs::remove_dir_all(top).unwrap();
        return Ok(copies > 0);
    }
    if how.way > 0 {
        let of = |i: usize| -> BTreeMap<String, Vec<u8>> {
            let all = sides[i].iter().filter(|(p, _)| !is_copy(p));
            all.filter_map(|(p, t)| Some((nfc(p), t.clone()?)))
                .collect()
        };
        let (a, b, one, two) = (of(0), of(1), of(2), of(3));
        if a != b || a != one {
            return tell("not the same");
        }
        let told = log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("BothChanged"));
        // (two computers that only send can leave a folder there under two names: nothing comes from there that would tell them)
        if how.way == 1 && !told && one.iter().any(|(p, t)| two.get(p) != Some(t)) {
            return tell("up: not the same");
        }
        if how.way == 3 && a.iter().any(|(p, t)| two.get(p) != Some(t)) {
            return tell("no deletes: not the same");
        }
        fs::remove_dir_all(top).unwrap();
        return Ok(copies > 0);
    }
    let sides = sides.map(|s| {
        s.into_iter()
            .filter(|(p, _)| !is_copy(p) && !(how.out && (p == "c" || p.starts_with("c/"))))
            .map(|(p, t)| (nfc(&p), t))
            .collect::<BTreeMap<_, _>>()
    });
    if !sides.iter().all(|s| *s == sides[0]) {
        return tell("not the same");
    }
    fs::remove_dir_all(top).unwrap();
    Ok(copies > 0)
}

fn many(how: How) {
    let (from, to) = how_many(300);
    let next = std::sync::atomic::AtomicU64::new(from);
    let (bad, copies) = (Mutex::new(Vec::new()), std::sync::atomic::AtomicU64::new(0));
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= to {
                        return;
                    }
                    let r = std::panic::catch_unwind(|| mixed(seed, how));
                    match r.unwrap_or(Err(format!("seed {seed}: panic"))) {
                        Ok(c) => drop(copies.fetch_add(c as u64, Ordering::Relaxed)),
                        Err(e) => bad.lock().unwrap().push(e),
                    }
                }
            });
        }
    });
    let bad = bad.into_inner().unwrap();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for b in &bad {
        let k: String = b
            .lines()
            .next()
            .unwrap()
            .split(": ")
            .nth(1)
            .unwrap_or("")
            .chars()
            .take(12)
            .collect();
        *kinds.entry(k).or_default() += 1;
    }
    println!("{} of {} with copies", copies.into_inner(), to - from);
    assert!(
        bad.is_empty(),
        "{} bad {kinds:?}\n{}",
        bad.len(),
        bad[..bad.len().min(4)].join("\n\n")
    );
}
const PLAIN: How = How {
    simple: [false; 2],
    watch: false,
    trouble: 0,
    out: false,
    both: false,
    starts: false,
    strict: false,
    way: 0,
};
macro_rules! mixes {
    ($($name:ident: $how:expr;)*) => { $(#[test] #[ignore = "random and slow"] fn $name() { many($how) })* };
}
mixes! {
    mix_plain: PLAIN;
    mix_watch: How { watch: true, ..PLAIN };
    mix_simple: How { simple: [true; 2], ..PLAIN };
    mix_one_simple: How { simple: [true, false], watch: true, ..PLAIN };
    mix_simple_watch: How { simple: [true; 2], watch: true, starts: true, ..PLAIN };
    mix_trouble: How { trouble: 12, ..PLAIN };
    mix_trouble_watch: How { trouble: 12, watch: true, starts: true, ..PLAIN };
    mix_out: How { out: true, ..PLAIN };
    mix_strict: How { strict: true, ..PLAIN };
    mix_strict_watch: How { strict: true, watch: true, starts: true, trouble: 20, ..PLAIN };
    mix_up: How { way: 1, ..PLAIN };
    mix_down: How { way: 2, ..PLAIN };
    mix_keep: How { way: 3, ..PLAIN };
    mix_both: How { both: true, ..PLAIN };
    mix_all: How { both: true, trouble: 12, watch: true, starts: true, simple: [true, false], out: false, strict: false, way: 0 };
}

/// The synced folder is on a network drive (NFS 4). Linux gives no lease there to whoever has no "delegation" from the server,
/// with the same answer (EAGAIN) as for a file that some program has open. (Without such a drive: `nfs4.c` as a shared
/// library in LD_PRELOAD.) Nobody has anything open.
#[test]
#[ignore = "needs NFS 4, or LD_PRELOAD=nfs4.so"]
fn nobody_has_it_open_on_a_network_drive() {
    world(&["a.txt", "b.txt", "x"], |root, s, _, e, said| {
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        later(e);
        for n in 0..3 {
            let id = s.on().find("a.txt").unwrap();
            s.on().write(
                id,
                format!("version {n}").into_bytes(),
                1_600_000_000 + n,
                true,
            );
            later(e);
            later(e);
        }
        let id = s.on().find("b.txt").unwrap();
        s.on().delete(id);
        for _ in 0..6 {
            later(e);
        }
        let said: Vec<_> = said
            .lock()
            .unwrap()
            .iter()
            .filter(|e| matches!(e, Event::Blocked(..)))
            .cloned()
            .collect();
        assert_eq!(show(local(root)), "a.txt=version 2  x=x", "{said:?}");
    });
}

/// On a USB stick a file has no number that stays. "a" is deleted online, while here "b" with the same text and date is
/// put where "a" was: that's not the file that was deleted.
#[test]
fn another_file_with_the_same_text_where_a_deleted_one_was() {
    for wait in [0, 60] {
        world(&[], |root, s, _, e, _| {
            let mut d = Disk::new(root);
            d.steady = false;
            e.disk = Arc::new(d);
            let when = std::time::SystemTime::now() - Duration::from_secs(100);
            for f in ["a", "b"] {
                fs::write(root.join(f), "mine").unwrap();
                let f = fs::File::options().write(true).open(root.join(f));
                f.unwrap().set_modified(when).unwrap();
            }
            assert!(settle(e));
            e.set.rules.guest = wait != 0;
            e.set.patience = Duration::from_secs(wait);
            s.delete("a", None).unwrap();
            fs::rename(root.join("b"), root.join("a")).unwrap();
            for _ in 0..4 {
                later(e);
            }
            e.set.patience = Duration::ZERO;
            e.waits.all_now();
            assert!(settle(e));
            assert_eq!(fs::read(root.join("a")).unwrap(), b"mine");
            assert_eq!(online(s, "a").unwrap(), b"mine");
            assert_eq!(online(s, "b"), None);
        });
    }
}

/// A file is deleted here, and a folder that's left out gets its name.
#[test]
fn a_folder_that_is_left_out_with_the_name_of_a_deleted_file() {
    world(&["c", "d"], |root, s, _, e, said| {
        e.scope.set_list(&["/*".into(), "!/c/*".into()]);
        e.dirty = None;
        assert!(settle(e));
        fs::remove_file(root.join("c")).unwrap();
        fs::create_dir(root.join("c")).unwrap();
        fs::write(root.join("c/x"), "x").unwrap();
        for _ in 0..3 {
            later(e);
        }
        assert_eq!(online(s, "c"), None, "{said:?}");
        assert!(root.join("c/x").exists());
    });
}
