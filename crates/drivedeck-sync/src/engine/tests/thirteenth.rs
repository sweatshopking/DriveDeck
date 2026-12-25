//! What the thirteenth round of reading tried.
use super::*;

type Next = Arc<Mutex<Vec<(bool, &'static str, No)>>>;

fn world(files: &[&str], then: impl FnOnce(&Path, &Made0, &Next, &mut Engine, &Mutex<Vec<Event>>)) {
    let dir = folder("thirteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for f in files {
        fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        fs::write(root.join(f), f).unwrap();
    }
    let next = Next::default();
    let n2 = next.clone();
    let s = made_up(move |before, what| {
        let mut n = n2.lock().unwrap();
        let at = n.iter().position(|x| (x.0, x.1) == (before, what))?;
        Some(n.remove(at).2)
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    then(&root, &s, &next, &mut e, &said);
    fs::remove_dir_all(dir).unwrap();
}

/// Another pass, as if enough time had gone by for everything to be tried again.
fn later(e: &mut Engine) {
    e.waits.all_now();
    e.dirty = None;
    e.pass(false, false).unwrap();
}

/// A folder gets another name here while somebody deletes it online: it lives on, and is sent anew. One of the files in it
/// can't be sent the first time (or the program is stopped, or the ten minutes are over: it's the same).
#[test]
fn a_renamed_folder_that_was_deleted_online_and_a_break() {
    world(
        &["Photos/1.jpg", "Photos/2.jpg", "x", "y", "z"],
        |root, s, next, e, _| {
            let id = s.on().find("Photos").unwrap();
            s.on().delete(id);
            fs::rename(root.join("Photos"), root.join("Holiday")).unwrap();
            next.lock().unwrap().extend([(true, "put", No::Locked)]);
            e.dirty = None;
            let r = e.pass(false, false);
            next.lock().unwrap().clear();
            for _ in 0..4 {
                later(e);
            }
            assert_eq!(
                show(local(root)),
                "Holiday=(dir)  Holiday/1.jpg=Photos/1.jpg  Holiday/2.jpg=Photos/2.jpg  x=x  y=y  z=z",
                "{r:?}"
            );
            assert_eq!(show(s.on().files()), show(local(root)));
        },
    );
}

/// The other way round: another name online, and deleted here.
#[test]
fn a_folder_renamed_online_that_was_deleted_here_and_a_break() {
    world(
        &["Photos/1.jpg", "Photos/2.jpg", "x", "y", "z"],
        |root, s, next, e, _| {
            let id = s.on().find("Photos").unwrap();
            s.on().mv(id, TOP_ID, "Holiday");
            fs::remove_dir_all(root.join("Photos")).unwrap();
            next.lock()
                .unwrap()
                .extend([(true, "get", No::Stopped), (true, "get", No::Stopped)]);
            e.dirty = None;
            let r = e.pass(false, false);
            next.lock().unwrap().clear();
            for _ in 0..4 {
                later(e);
            }
            assert_eq!(
                show(s.on().files()),
                "Holiday=(dir)  Holiday/1.jpg=Photos/1.jpg  Holiday/2.jpg=Photos/2.jpg  x=x  y=y  z=z",
                "{r:?}"
            );
            assert_eq!(show(s.on().files()), show(local(root)));
        },
    );
}

/// A folder that somebody shared is deleted here. That's no wish to delete it for everybody, so it comes back. That takes more
/// than ten minutes, so the pass ends in between, for a look at what's new. Nothing goes wrong anywhere.
#[test]
fn a_shared_folder_deleted_here_that_takes_a_while_to_come_back() {
    let dir = folder("thirteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let slow = Arc::new(AtomicBool::new(false));
    let s2 = slow.clone();
    let s = made_up(move |before, what| {
        if before && what == "get" && s2.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(1500));
        }
        None
    });
    {
        let mut on = s.on();
        let team = on.add(TOP_ID, "Theirs", None, 0, false);
        on.also = Some(("Team".into(), team));
        for (n, at) in [team, team, team, TOP_ID, TOP_ID, TOP_ID]
            .into_iter()
            .enumerate()
        {
            on.add(at, &format!("{n}.txt"), Some(b"t".to_vec()), 5, true);
        }
    }
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.threads = 1;
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    let all = show(s.on().files());
    fs::remove_dir_all(root.join("Team")).unwrap();
    // (ten minutes, as it were)
    (e.set.slice, e.dirty) = (Duration::ZERO, None);
    slow.store(true, Ordering::Relaxed);
    let first = (e.pass(false, false), e.more);
    // (without lasting numbers it waits a while whether they turn up elsewhere)
    assert!(
        first == (Ok(End::Done(true)), true) || !e.disk.steady,
        "{first:?}"
    );
    e.set.slice = Duration::from_secs(600);
    for _ in 0..4 {
        later(&mut e);
    }
    let (here, up) = (show(local(&root)), show(s.on().files()));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up, all, "here {here} {:?}", said.lock().unwrap());
}

/// A long download comes from online, and an edit and a delete made here wait for it. After ten minutes the pass ends, for a
/// look at what's new. The next one goes on with what waits.
#[test]
fn what_waits_after_ten_minutes_of_transfers() {
    let dir = folder("thirteenth");
    let root = dir.join("files");
    let s = made_up(|before, what| {
        if before && what == "get" {
            std::thread::sleep(Duration::from_millis(1500));
        }
        None
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.threads = 1;
    for (dir, files) in [("a", ["a/x", "y"]), ("b", ["b/letter.txt", "z"])] {
        fs::create_dir_all(root.join(dir)).unwrap();
        files
            .iter()
            .for_each(|n| fs::write(root.join(n), n).unwrap());
        e.dirty = None;
        assert!(settle(&mut e));
    }
    said.lock().unwrap().clear();
    let a = s.on().find("a").unwrap();
    s.on().add(a, "film.mkv", Some(b"film".to_vec()), 5, true);
    fs::write(root.join("b/letter.txt"), "a day of work").unwrap();
    fs::remove_file(root.join("y")).unwrap();
    e.heard(crate::watch::News {
        dirs: ["".into(), "b".into()].into(),
        ..Default::default()
    });
    // (ten minutes, as it were)
    e.set.slice = Duration::ZERO;
    let r = e.pass(false, false);
    assert_eq!((r, e.more), (Ok(End::Done(true)), true));
    // (nothing else happens for half an hour)
    e.set.slice = Duration::from_secs(600);
    let next = e.pass(false, false);
    for _ in 0..60 {
        e.pass(false, false).unwrap();
    }
    let up = show(s.on().files());
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(
        up,
        "a=(dir)  a/film.mkv=film  a/x=a/x  b=(dir)  b/letter.txt=a day of work  z=z",
        "{next:?} {:?}",
        said.lock().unwrap()
    );
}

/// The first sync, with one folder unticked, is done in one go ("Sync now"). Then it's ticked.
#[test]
fn a_folder_ticked_after_the_first_sync() {
    let dir = folder("thirteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let s = made_up(|_, _| None);
    for n in ["Films", "Letters"] {
        let id = s.on().add(TOP_ID, n, None, 0, false);
        s.on().add(id, "a", Some(b"a".to_vec()), 5, true);
    }
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope.set_list(&["/*".into(), "!/Films/*".into()]);
    assert_eq!(e.pass(false, false), Ok(End::Done(false)));
    drop(e);
    let mut e = engine(&dir, &s, &stop, &say);
    for _ in 0..4 {
        later(&mut e);
    }
    let here = show(local(&root));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(here, "Films=(dir)  Films/a=a  Letters=(dir)  Letters/a=a");
}

/// The first sync only brings what's online. Something is deleted here then, which doesn't count. Then the settings are to
/// sync both ways: that delete isn't carried out online for that.
#[test]
fn a_delete_that_didnt_count_after_the_first_sync() {
    let dir = folder("thirteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let s = made_up(|_, _| None);
    for n in ["a", "b", "c"] {
        s.on().add(TOP_ID, n, Some(b"a".to_vec()), 5, true);
    }
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.rules.up = false;
    assert_eq!(e.pass(false, false), Ok(End::Done(false)));
    drop(e);
    fs::remove_file(root.join("a")).unwrap();
    let mut e = engine(&dir, &s, &stop, &say);
    for _ in 0..4 {
        later(&mut e);
    }
    let up = show(s.on().files());
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up, "a=a  b=a  c=a", "{said:?}");
}

type All = BTreeMap<String, Option<Vec<u8>>>;

/// People do something on both sides, and nobody does anything after that. `trouble`: the first passes go wrong somewhere.
fn once(seed: u64, trouble: Option<u64>) -> (All, All, String) {
    let dir = folder("once");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let log = Log::default();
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
    let (o2, l2) = (often.clone(), log.clone());
    let dice = Mutex::new(Dice(
        (trouble.unwrap_or(1) + 77).wrapping_mul(0x517C_C1B7_2722_0A95) | 1,
    ));
    let server = Arc::new(made_up(move |before, what| {
        let often = o2.load(Ordering::Relaxed);
        if often == 0 {
            return None;
        }
        let mut d = dice.lock().unwrap_or_else(|e| e.into_inner());
        if d.roll(often) != 0 {
            return None;
        }
        let kind = d.roll(7);
        l2.lock()
            .unwrap()
            .push(format!("  trouble {kind} with {what}, before: {before}"));
        match kind {
            0 | 1 => Some(No::Offline("gone".into())),
            2 => Some(No::Busy(None, "busy".into())),
            3 => Some(No::Refused(500, "oops".into())),
            4 if before && what != "body" => Some(No::Locked),
            5 => {
                drop(d);
                std::panic::resume_unwind(Box::new("power cut"))
            }
            6 => Some(No::Stopped),
            _ => None,
        }
    }));
    let stop = AtomicBool::new(false);
    let say = |e: Event| log.lock().unwrap().push(format!("{e:?}"));
    let start = || {
        let mut e = engine(&dir, &*server, &stop, &say);
        e.set.threads = 1;
        e
    };
    {
        let mut p = people.lock().unwrap();
        (0..14).for_each(|_| p.there(&mut server.on()));
    }
    let mut e = start();
    assert!(settle(&mut e));
    {
        let mut p = people.lock().unwrap();
        (0..1 + p.dice.roll(5)).for_each(|_| p.here());
        (0..1 + p.dice.roll(5)).for_each(|_| p.there(&mut server.on()));
        p.log("before, here", local(&root));
        p.log("before, there", server.on().files());
    }
    if let Some(t) = trouble {
        for n in 0..1 + t % 3 {
            often.store(3 + (t as usize / 3 + n as usize) % 20, Ordering::Relaxed);
            e.waits.all_now();
            e.dirty = None;
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| e.pass(true, false)));
            often.store(0, Ordering::Relaxed);
            log.lock()
                .unwrap()
                .push(format!("-- {:?}", r.as_ref().ok()));
            if r.is_err() || t % 5 == 0 {
                drop(e);
                e = start();
            }
        }
    }
    e.dirty = None;
    let quiet = settle(&mut e);
    drop(e);
    let r = (local(&root), server.on().files());
    let all = log.lock().unwrap().join("\n");
    fs::remove_dir_all(dir).unwrap();
    assert!(quiet, "seed {seed} {trouble:?} no rest\n{all}");
    (r.0, r.1, all)
}

#[test]
#[ignore = "random and slow"]
fn trouble_makes_no_difference() {
    std::panic::set_hook(Box::new(|i| {
        let s = i.to_string();
        if !s.contains("scoped thread") {
            eprintln!("{s}")
        }
    }));
    let (from, to) = how_many(300);
    let next = std::sync::atomic::AtomicU64::new(from);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= to {
                        return;
                    }
                    let _ = std::panic::catch_unwind(|| {
                        let (h, t, l) = once(seed, None);
                        for n in 0..12 {
                            let (h2, t2, l2) = once(seed, Some(seed * 100 + n));
                            if t != t2 || h != h2 {
                                let l = l.split_once("before, here").unwrap().1;
                                let l2 = l2.split_once("before, here").unwrap().1;
                                let texts = |m: &All| -> std::collections::BTreeSet<Vec<u8>> { m.values().flatten().cloned().collect() };
                                let (a, b): (Vec<_>, Vec<_>) = ([&h, &t].iter().flat_map(|m| texts(m)).collect(), [&h2, &t2].iter().flat_map(|m| texts(m)).collect());
                                let miss: Vec<_> = a.iter().filter(|x| !b.contains(x)).map(|x| String::from_utf8_lossy(x).into_owned()).collect();
                                let more: Vec<_> = b.iter().filter(|x| !a.contains(x)).map(|x| String::from_utf8_lossy(x).into_owned()).collect();
                                let copies = |m: &All| m.keys().filter(|p| is_copy(p)).count();
                                println!("=== seed {seed} {n} missing {miss:?} more {more:?} copies {} {}\nshould {}\nshould {}\nhere   {}\nthere  {}\nPLAIN {l}\nTROUBLE {l2}", copies(&h), copies(&h2), show(h.clone()), show(t.clone()), show(h2), show(t2));
                            }
                        }
                    });
                }
            });
        }
    });
}

/// The last version is put aside here and a new one written ("report.txt" is "report old.txt" now, and there's a new
/// "report.txt"). Just then the server doesn't say what's in that folder, once.
#[test]
fn an_old_name_used_again_while_a_folder_cant_be_listed_once() {
    let dir = folder("thirteenth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("Work")).unwrap();
    fs::write(root.join("Work/report.txt"), "one").unwrap();
    // (0: all is well, 1: the list of the top still comes, 2: this one doesn't)
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n2 = n.clone();
    let s = made_up(move |before, what| {
        if !before || what != "list" {
            return None;
        }
        match n2.load(Ordering::Relaxed) {
            1 => n2.store(2, Ordering::Relaxed),
            2 => {
                n2.store(0, Ordering::Relaxed);
                return Some(No::Refused(500, "oops".into()));
            }
            _ => {}
        }
        None
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    fs::rename(
        root.join("Work/report.txt"),
        root.join("Work/report old.txt"),
    )
    .unwrap();
    fs::write(root.join("Work/report.txt"), "two").unwrap();
    // (something else is new there)
    let id = s.on().find("Work").unwrap();
    s.on().add(id, "x", Some(b"x".to_vec()), 5, true);
    n.store(1, Ordering::Relaxed);
    for _ in 0..5 {
        later(&mut e);
    }
    let here = show(local(&root));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(
        here,
        "Work=(dir)  Work/report old.txt=one  Work/report.txt=two  Work/x=x",
        "{:?}",
        said.lock().unwrap()
    );
}

/// A file gets another name here, and somebody deletes it online. It lives on, and is sent under its new name. That arrives,
/// and only the answer is lost.
#[test]
fn a_renamed_one_that_was_deleted_online_and_a_lost_answer() {
    world(&["a.txt", "x"], |root, s, next, e, said| {
        let id = s.on().find("a.txt").unwrap();
        s.on().delete(id);
        fs::rename(root.join("a.txt"), root.join("b.txt")).unwrap();
        next.lock()
            .unwrap()
            .push((false, "put", No::Refused(500, "oops".into())));
        for _ in 0..5 {
            later(e);
        }
        assert_eq!(
            show(local(root)),
            "b.txt=a.txt  x=x",
            "{:?}",
            said.lock().unwrap()
        );
    });
}
