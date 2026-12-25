//! What the fifteenth round of reading tried.
use super::*;

fn later(e: &mut Engine) {
    e.waits.all_now();
    e.dirty = None;
    let _ = e.pass(true, false);
}

type Next = Arc<Mutex<Vec<(bool, &'static str, No)>>>;

fn world(files: &[&str], then: impl FnOnce(&Path, &Made0, &Next, &mut Engine, &Mutex<Vec<Event>>)) {
    let dir = folder("fifteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for f in files {
        fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        fs::write(root.join(f), f).unwrap();
    }
    let n = Next::default();
    let n2 = n.clone();
    let s = made_up(move |before, what| {
        let mut n = n2.lock().unwrap();
        let at = n.iter().position(|x| (x.0, x.1) == (before, what))?;
        Some(n.remove(at).2)
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    if !files.is_empty() {
        assert!(settle(&mut e));
    }
    said.lock().unwrap().clear();
    then(&root, &s, &n, &mut e, &said);
    fs::remove_dir_all(dir).unwrap();
}

fn told(said: &Mutex<Vec<Event>>) -> String {
    let all = said.lock().unwrap();
    let all = all.iter().filter(|e| !matches!(e, Event::Trouble(..)));
    all.map(|e| format!("{e:?}")).collect::<Vec<_>>().join("\n")
}

fn both(root: &Path, s: &Made0) -> (String, String) {
    (show(local(root)), show(s.on().files()))
}

/// A new letter is just being sent as the laptop goes to sleep: it never arrives. Its writer gives it another name, and that
/// one goes online. Later that day `then` happens online.
fn never_arrived_and_renamed(then: impl FnOnce(&mut Shelf), want: &str) {
    world(&["x"], |root, s, next, e, said| {
        fs::write(root.join("letter.txt"), "a letter").unwrap();
        let no = No::Refused(0, "no answer".into());
        next.lock().unwrap().push((true, "put", no));
        e.dirty = None;
        e.pass(false, false).unwrap();
        assert_eq!(s.on().find("letter.txt"), None);
        fs::rename(root.join("letter.txt"), root.join("letter to Ann.txt")).unwrap();
        assert!(settle(e));
        assert_eq!(both(root, s).1, "letter to Ann.txt=a letter  x=x");
        then(&mut s.on());
        for _ in 0..5 {
            later(e);
        }
        assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
    });
}

/// It gets its first name back, on the phone.
#[test]
fn a_lost_upload_and_its_first_name_again_online() {
    let back = |s: &mut Shelf| {
        let id = s.find("letter to Ann.txt").unwrap();
        s.mv(id, TOP_ID, "letter.txt");
    };
    never_arrived_and_renamed(back, "letter.txt=a letter  x=x");
}

/// Somebody makes a copy of it there, which gets that name.
#[test]
fn a_lost_upload_and_a_copy_with_its_first_name_online() {
    let copy = |s: &mut Shelf| {
        let id = s.find("letter to Ann.txt").unwrap();
        let mtime = s.things[&id].mtime;
        s.add(
            TOP_ID,
            "letter.txt",
            Some(b"a letter".to_vec()),
            mtime,
            true,
        );
    };
    never_arrived_and_renamed(copy, "letter to Ann.txt=a letter  letter.txt=a letter  x=x");
}

/// The upload takes too long, so the film is taken to the other computer on a stick instead, and put into the same folder
/// there. That one sends it.
#[test]
fn a_lost_upload_that_another_computer_sends_instead() {
    world(&["x"], |root, s, next, e, said| {
        fs::write(root.join("film.mkv"), "film").unwrap();
        let no = No::Refused(0, "no answer".into());
        next.lock().unwrap().push((true, "put", no));
        e.dirty = None;
        e.pass(false, false).unwrap();
        fs::remove_file(root.join("film.mkv")).unwrap();
        for _ in 0..3 {
            later(e);
        }
        s.on().add(
            TOP_ID,
            "film.mkv",
            Some(b"film".to_vec()),
            1_700_000_000,
            true,
        );
        for _ in 0..5 {
            later(e);
        }
        let want = "film.mkv=film  x=x";
        assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
    });
}

/// The server has no room for an edit. The person takes the file to the other computer on a stick, makes room, and puts it
/// into the same folder there.
#[test]
fn a_refused_edit_that_another_computer_sends_instead() {
    world(&["report.txt", "x"], |root, s, next, e, said| {
        fs::write(root.join("report.txt"), "a day of work").unwrap();
        next.lock().unwrap().push((true, "put", No::Full));
        e.dirty = None;
        e.pass(false, false).unwrap();
        fs::remove_file(root.join("report.txt")).unwrap();
        let id = s.on().find("report.txt").unwrap();
        s.on()
            .write(id, b"a day of work".to_vec(), 1_700_000_000, true);
        for _ in 0..5 {
            later(e);
        }
        let want = "report.txt=a day of work  x=x";
        assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
    });
}

/// The same, but here the person goes back to the version from before the edit was tried... and then another computer has the edit.
#[test]
fn a_refused_edit_undone_here_and_made_online() {
    world(&["report.txt", "x"], |root, s, next, e, said| {
        let was = fs::metadata(root.join("report.txt"))
            .unwrap()
            .modified()
            .unwrap();
        fs::write(root.join("report.txt"), "a day of work").unwrap();
        next.lock().unwrap().push((true, "put", No::Full));
        e.dirty = None;
        e.pass(false, false).unwrap();
        fs::write(root.join("report.txt"), "report.txt").unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(root.join("report.txt"))
            .unwrap();
        f.set_modified(was).unwrap();
        drop(f);
        for _ in 0..3 {
            later(e);
        }
        let id = s.on().find("report.txt").unwrap();
        s.on()
            .write(id, b"a day of work".to_vec(), 1_700_000_000, true);
        for _ in 0..5 {
            later(e);
        }
        let want = "report.txt=a day of work  x=x";
        assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
    });
}

/// On a stick: the same new name on both sides (given here by hand, and online by hand).
#[test]
fn the_same_new_name_on_both_sides_of_a_stick() {
    for steady in [true, false] {
        world(&["d/a", "x"], |root, s, _, e, said| {
            Arc::get_mut(&mut e.disk).unwrap().steady &= steady;
            assert!(settle(e));
            fs::rename(root.join("d/a"), root.join("d/b")).unwrap();
            let id = s.on().find("d/a").unwrap();
            let up = s.on().find("d").unwrap();
            s.on().mv(id, up, "b");
            for _ in 0..5 {
                later(e);
            }
            let want = "d=(dir)  d/b=d/a  x=x";
            assert_eq!(
                both(root, s),
                (want.into(), want.into()),
                "{steady} {}",
                told(said)
            );
        });
    }
}

/// A report goes into the archive here, and online, too, but the answer to that is lost. A new report is begun with its name.
#[test]
fn an_archived_report_and_a_new_one_after_a_lost_answer() {
    world(&["report.txt", "archive/x"], |root, s, next, e, said| {
        fs::rename(root.join("report.txt"), root.join("archive/report.txt")).unwrap();
        let no = No::Refused(0, "no answer".into());
        next.lock().unwrap().push((false, "rename", no));
        e.dirty = None;
        e.pass(true, false).unwrap();
        assert!(s.on().find("archive/report.txt").is_some());
        fs::write(root.join("report.txt"), "this year's").unwrap();
        for _ in 0..5 {
            later(e);
        }
        let want = "archive=(dir)  archive/report.txt=report.txt  archive/x=archive/x  report.txt=this year's";
        assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
    });
}

/// On a stick: online "a" is deleted, and "b" gets its name. Here "a" steps aside for that, and before it's deleted the
/// server asks to come back later (or the ten minutes are over, or the program is stopped).
#[test]
fn one_that_steps_aside_on_a_stick_and_the_pass_ends() {
    for steady in [true, false] {
        world(&["a", "b", "x"], |root, s, next, e, said| {
            Arc::get_mut(&mut e.disk).unwrap().steady &= steady;
            assert!(settle(e));
            {
                let mut s = s.on();
                let (a, b) = (s.find("a").unwrap(), s.find("b").unwrap());
                s.delete(a);
                s.mv(b, TOP_ID, "a");
                s.add(TOP_ID, "film", Some(b"film".to_vec()), 1_700_000_000, true);
            }
            let slow = No::Busy(Some(Duration::from_secs(60)), "later".into());
            next.lock().unwrap().push((true, "get", slow));
            for _ in 0..5 {
                later(e);
            }
            let want = "a=b  film=film  x=x";
            assert_eq!(
                both(root, s),
                (want.into(), want.into()),
                "{steady} {}",
                told(said)
            );
        });
    }
}

/// On a stick: a folder gets another name, and a file the folder's old one.
#[test]
fn a_file_with_the_old_name_of_a_folder_on_a_stick() {
    for steady in [true, false] {
        world(&["notes/a", "x"], |root, s, _, e, said| {
            Arc::get_mut(&mut e.disk).unwrap().steady &= steady;
            assert!(settle(e));
            fs::rename(root.join("notes"), root.join("old notes")).unwrap();
            fs::write(root.join("notes"), "new").unwrap();
            for _ in 0..5 {
                later(e);
            }
            let want = "notes=new  old notes=(dir)  old notes/a=notes/a  x=x";
            assert_eq!(
                both(root, s),
                (want.into(), want.into()),
                "{steady} {}",
                told(said)
            );
        });
    }
}

/// Online a file is deleted, and another one begun with its name. The server has no earlier versions of the new one, so the
/// old one here goes to the trash at least.
#[test]
fn another_file_with_its_name_online() {
    let name = format!("report {}.txt", now_exact());
    world(&[&name, "x"], |root, s, _, e, said| {
        let id = s.on().find(&name).unwrap();
        s.on().delete(id);
        s.on()
            .add(TOP_ID, &name, Some(b"new".to_vec()), 4_000_000_000, true);
        for _ in 0..3 {
            later(e);
        }
        assert_eq!(
            fs::read(root.join(&name)).unwrap(),
            b"new",
            "{}",
            told(said)
        );
        let bin = PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("Trash/files");
        assert!(
            bin.join(&name).exists(),
            "it's in no trash here: {}",
            told(said)
        );
    });
}

/// What may happen in a random story.
#[derive(Clone, Copy, Debug)]
struct How {
    steady: bool,
    guest: bool,
    /// The power goes in the middle of a pass: what it wrote to the record is gone, and all else isn't
    cuts: bool,
    /// Uploads that get no answer arrive much later
    late: bool,
    /// Things go to the trash here, and are taken back out later
    trash: bool,
    /// The person changes the settings, or asks for a resync
    other: bool,
    /// It hears of what happens here, instead of looking at everything each time
    hears: bool,
    /// Only one side is worked on until all is the same: then it has to be just as that person left it. Things are deleted, too.
    turns: bool,
}

/// Nobody ever deletes anything or writes over it unseen: files are made, edited, copied, and moved, on both sides. So
/// whatever happens, each text that nobody has edited since is still there in the end, on both sides.
fn nothing_goes(seed: u64, how: How) -> Result<(), String> {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let dir = folder("nothing");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let often = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (o2, d2) = (often.clone(), Mutex::new(Dice(seed.wrapping_mul(77) | 1)));
    let s = made_up(move |before, what| {
        let n = o2.load(Ordering::Relaxed);
        if n == 0 || d2.lock().unwrap().roll(n) != 0 {
            return None;
        }
        let kinds = ["put", "rename", "make_dir", "delete", "get", "body"];
        match kinds.contains(&what) {
            true if d2.lock().unwrap().roll(3) == 0 => before.then_some(No::Full),
            true => Some(No::Refused(0, "no answer".into())),
            false => (d2.lock().unwrap().roll(4) == 0).then(|| No::Offline("cut".into())),
        }
        .filter(|_| before || !matches!(what, "look" | "list" | "make_dir"))
    });
    let stop = AtomicBool::new(false);
    let log: Mutex<Vec<String>> = Mutex::default();
    let say = |e: Event| match e {
        Event::Trouble(t) if !t.starts_with('[') => log.lock().unwrap().push(format!("    {t}")),
        Event::Trouble(t) => log
            .lock()
            .unwrap()
            .push(format!("    {}", t.replace("\n", " "))),
        e => log.lock().unwrap().push(format!("    {e:?}")),
    };
    let make = |r: Option<Rules>| {
        let mut e = engine(&dir, &s, &stop, &say);
        Arc::get_mut(&mut e.disk).unwrap().steady &= how.steady;
        e.guest(how.guest);
        if let Some(r) = r {
            e.set.rules = r;
        }
        e.set.patience = Duration::ZERO;
        e
    };
    let mut e = make(None);
    let mut dear: BTreeMap<String, String> = BTreeMap::new();
    let names = ["a", "b", "D", "E"];
    let named = |k: usize, dir: bool| names[k % 2 + if dir { 2 } else { 0 }];
    let mut n = 0;
    let note = |t: String| log.lock().unwrap().push(t);
    let mut trashed: Vec<(PathBuf, String)> = Vec::new();
    let bring = |trashed: &mut Vec<(PathBuf, String)>, k: usize| {
        let (at, to) = &trashed[k];
        let full = root.join(to);
        if full.parent().unwrap().is_dir() && noreplace(at, &full).is_ok() {
            log.lock().unwrap().push(format!("out of the trash {to}"));
            trashed.remove(k);
        }
    };
    let mut turn = dice.roll(2) == 0;
    let watch = |e: &mut Engine| {
        if how.hears {
            e.watch = Some(Arc::new(crate::watch::Watch::new(&root).unwrap()));
        }
    };
    let hear = |e: &mut Engine| match e.watch.clone() {
        Some(w) => {
            let news = w.wait(Duration::ZERO);
            e.heard(news);
        }
        None => e.dirty = None,
    };
    watch(&mut e);
    let mut off = None;
    for round in 0..(2 + dice.roll(8)) {
        for _ in 0..dice.roll(4) {
            if how.trash && dice.roll(3) == 0 {
                if !trashed.is_empty() {
                    let k = dice.roll(trashed.len());
                    bring(&mut trashed, k);
                    continue;
                }
                let all: Vec<String> = local(&root)
                    .into_keys()
                    .filter(|x| !x.contains("~dd"))
                    .collect();
                if !all.is_empty() {
                    let p = all[dice.roll(all.len())].clone();
                    n += 1;
                    note(format!("trash {p}"));
                    let at = dir.join(format!("trashed{n}"));
                    fs::rename(root.join(&p), &at).unwrap();
                    trashed.push((at, p));
                    continue;
                }
            }
            n += 1;
            let here = if how.turns { turn } else { dice.roll(2) == 0 };
            let all: Vec<(String, Option<Vec<u8>>)> = match here {
                true => local(&root)
                    .into_iter()
                    .filter(|x| !x.0.contains("~dd"))
                    .collect(),
                false => s.on().files().into_iter().collect(),
            };
            let mut dirs: Vec<String> = vec![String::new()];
            dirs.extend(all.iter().filter(|x| x.1.is_none()).map(|x| x.0.clone()));
            // (a file never gets a folder's name here)
            let (up, k) = (dirs[dice.roll(dirs.len())].clone(), dice.roll(4));
            let to = join(&up, named(k, false));
            // (another one with that name there would be taken for a newer version of it)
            let free = !all.iter().any(|x| x.0 == to) && !trashed.iter().any(|x| x.1 == to);
            let date = 1_600_000_000 + n;
            let dated = |p: &Path| {
                let f = std::fs::File::options().write(true).open(p).unwrap();
                f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(date as u64))
                    .unwrap();
            };
            let files: Vec<&(String, Option<Vec<u8>>)> =
                all.iter().filter(|x| x.1.is_some()).collect();
            match dice.roll(10) {
                // (two change names, or one takes the other's place)
                _ if how.turns && dice.roll(5) == 0 => {
                    let (p, x) = all
                        .get(dice.roll(all.len().max(1)))
                        .cloned()
                        .unwrap_or_default();
                    let (q, y) = all
                        .get(dice.roll(all.len().max(1)))
                        .cloned()
                        .unwrap_or_default();
                    let inside = |a: &str, b: &str| a == b || a.starts_with(&format!("{b}/"));
                    if inside(&p, &q) || inside(&q, &p) || x.is_none() != y.is_none() {
                        continue;
                    }
                    let swap = x.is_none() || dice.roll(2) == 0;
                    note(format!("swap {p} {q} both:{swap} here:{here}"));
                    match here {
                        true => {
                            let mid = dir.join("mid");
                            fs::rename(root.join(&q), &mid).unwrap();
                            fs::rename(root.join(&p), root.join(&q)).unwrap();
                            match swap {
                                true => fs::rename(&mid, root.join(&p)).unwrap(),
                                false => fs::remove_file(&mid).unwrap(),
                            }
                        }
                        false => {
                            let mut s = s.on();
                            let (i, j) = (s.find(&p).unwrap(), s.find(&q).unwrap());
                            let (a, b) = (s.split(&p).unwrap(), s.split(&q).unwrap());
                            s.mv(i, b.0, &b.1);
                            match swap {
                                true => s.mv(j, a.0, &a.1),
                                false => s.delete(j),
                            }
                        }
                    }
                }
                _ if how.turns && !all.is_empty() && dice.roll(6) == 0 => {
                    let p = all[dice.roll(all.len())].0.clone();
                    note(format!("delete {p} here:{here}"));
                    match here {
                        true => {
                            let p = root.join(&p);
                            _ = fs::remove_file(&p).or_else(|_| std::fs::remove_dir_all(&p));
                        }
                        false => {
                            let id = s.on().find(&p).unwrap();
                            s.on().delete(id);
                        }
                    }
                }
                0..=2 if free => {
                    let t = format!("text {n:03}");
                    note(format!("new {to} {t} here:{here}"));
                    match here {
                        true => {
                            fs::write(root.join(&to), &t).unwrap();
                            dated(&root.join(&to));
                        }
                        false => {
                            let (up, name) = s.on().split(&to).unwrap();
                            s.on()
                                .add(up, &name, Some(t.clone().into_bytes()), date, true);
                        }
                    }
                    dear.insert(t, to);
                }
                3 if !all.iter().any(|x| x.0 == join(&up, named(k, true))) => {
                    let to = join(&up, named(k, true));
                    note(format!("dir {to} here:{here}"));
                    match here {
                        true => fs::create_dir(root.join(&to)).unwrap(),
                        false => {
                            let (up, name) = s.on().split(&to).unwrap();
                            s.on().add(up, &name, None, 0, false);
                        }
                    }
                }
                4 if !files.is_empty() => {
                    let (p, was) = files[dice.roll(files.len())].clone();
                    let t = format!("text {n:03}{}", "+".repeat(dice.roll(2)));
                    note(format!("edit {p} {t} here:{here}"));
                    dear.remove(&String::from_utf8(was.unwrap()).unwrap());
                    match here {
                        true => {
                            fs::write(root.join(&p), &t).unwrap();
                            dated(&root.join(&p));
                        }
                        false => {
                            let id = s.on().find(&p).unwrap();
                            s.on().write(id, t.clone().into_bytes(), date, true);
                        }
                    }
                    dear.insert(t, p);
                }
                5 if !files.is_empty() && free => {
                    let (p, was) = files[dice.roll(files.len())].clone();
                    note(format!("copy {p} -> {to} here:{here}"));
                    match here {
                        true => {
                            let t = fs::metadata(root.join(&p)).unwrap().modified().unwrap();
                            fs::copy(root.join(&p), root.join(&to)).unwrap();
                            let f = std::fs::File::options()
                                .write(true)
                                .open(root.join(&to))
                                .unwrap();
                            f.set_modified(t).unwrap();
                        }
                        false => {
                            let mut s = s.on();
                            let id = s.find(&p).unwrap();
                            let m = s.things[&id].mtime;
                            let (up, name) = s.split(&to).unwrap();
                            s.add(up, &name, was, m, true);
                        }
                    }
                }
                _ if !all.is_empty() => {
                    let (p, what) = all[dice.roll(all.len())].clone();
                    let to = join(&up, named(k, what.is_none()));
                    if all.iter().any(|x| x.0 == to) || trashed.iter().any(|x| x.1 == to) {
                        continue;
                    }
                    if to == p || to.starts_with(&format!("{p}/")) {
                        continue;
                    }
                    note(format!("move {p} -> {to} here:{here}"));
                    match here {
                        true => fs::rename(root.join(&p), root.join(&to)).unwrap(),
                        false => {
                            let id = s.on().find(&p).unwrap();
                            let (up, name) = s.on().split(&to).unwrap();
                            s.on().mv(id, up, &name);
                        }
                    }
                }
                _ => {}
            }
        }
        for _ in 0..dice.roll(4) {
            often.store([0, 2, 4, 8][dice.roll(4)], Ordering::Relaxed);
            e.waits.all_now();
            hear(&mut e);
            if how.turns {
                // (sometimes the time is over at once)
                e.set.slice = Duration::from_secs([600, 0][(dice.roll(4) == 0) as usize]);
                e.looked = Duration::ZERO;
            }
            let cut = how.cuts && dice.roll(3) == 0;
            let odd = |e: &Engine| e.store.odd().unwrap().len();
            let was = cut.then(|| {
                e.store.set_about_for_good("x", "x").unwrap();
                let _ = fs::remove_file(dir.join("before"));
                let c = rusqlite::Connection::open(dir.join("store")).unwrap();
                c.execute("VACUUM INTO ?1", [dir.join("before").to_str().unwrap()])
                    .unwrap();
                odd(&e)
            });
            if how.other && dice.roll(3) == 0 {
                match dice.roll(3) {
                    0 => {
                        note("  resync".into());
                        e.resync().unwrap();
                    }
                    1 => {
                        note("  other rules".into());
                        e.set.rules.up ^= true;
                    }
                    _ => {
                        note("  other rules".into());
                        e.set.rules.down ^= true;
                    }
                }
                if !e.set.rules.up && !e.set.rules.down {
                    (e.set.rules.up, e.set.rules.down) = (true, true);
                }
            }
            let r = e.pass(true, false);
            often.store(0, Ordering::Relaxed);
            note(format!("  pass {round} {r:?}"));
            if let (Some(o), Err(_)) = (was, &r)
                && o == odd(&e)
            {
                note("  power cut".into());
                let r = e.set.rules;
                drop(e);
                for end in ["", "-wal", "-shm"] {
                    let _ = fs::remove_file(dir.join(format!("store{end}")));
                }
                fs::rename(dir.join("before"), dir.join("store")).unwrap();
                e = make(Some(r));
                watch(&mut e);
            } else if dice.roll(5) == 0 {
                note("  new start".into());
                let r = e.set.rules;
                drop(e);
                e = make(Some(r));
                watch(&mut e);
            }
        }
        if how.turns && dice.roll(2) == 0 {
            let want = show(match turn {
                true => local(&root),
                false => s.on().files(),
            });
            let mut calm = false;
            e.set.slice = Duration::from_secs(600);
            for _ in 0..12 {
                hear(&mut e);
                e.waits.all_now();
                calm = e.pass(true, false) == Ok(End::Done(false));
                if calm && show(local(&root)) == show(s.on().files()) {
                    break;
                }
            }
            let is = [show(local(&root)), show(s.on().files())];
            note(format!("  all the same. here:{turn}"));
            if !calm || is != [want.clone(), want.clone()] {
                off = Some(format!("{calm} here:{turn}\nwant {want}"));
                break;
            }
            turn = !turn;
        }
        if how.late && dice.roll(2) == 0 {
            // (what was sent and never got an answer turns up)
            for (path, _, sent) in e.store.sent_new().unwrap() {
                let mut s = s.on();
                let x = sent[0];
                let text = dear
                    .keys()
                    .find(|t| hash_of(&mut t.as_bytes(), &|| false).unwrap() == x.hash);
                if let (None, Ok(_), Some(t)) = (s.find(&path), s.split(&path), text) {
                    note(format!("arrives late {path} {t}"));
                    s.late(&path, t.as_bytes(), x.stat.seconds());
                }
            }
        }
    }
    if how.turns {
        dear.clear();
    }
    for k in (0..trashed.len()).rev() {
        bring(&mut trashed, k);
    }
    // (its folder is another one by now)
    for (at, _) in &trashed {
        let _ = noreplace(
            at,
            &root.join(format!("back {}", at.file_name().unwrap().display())),
        );
    }
    (e.set.rules.up, e.set.rules.down) = (true, true);
    e.dirty = None;
    let done = settle(&mut e);
    let (here, up) = (local(&root), s.on().files());
    let has = |m: &BTreeMap<String, Option<Vec<u8>>>, t: &str| {
        m.values().any(|x| x.as_deref() == Some(t.as_bytes()))
    };
    // (that's said, and waits for the person)
    let blocked = e.said.values().any(|x| x.contains(&Block::SameName));
    let waits = format!("no end: {:?}", e.waits.all());
    drop(e);
    let mut bad: Vec<String> = Vec::new();
    for t in dear.keys() {
        if !has(&here, t) && !has(&up, t) {
            bad.push(format!("{t} is nowhere"));
        } else if !has(&here, t) || !has(&up, t) {
            let copy = here
                .iter()
                .any(|(p, x)| x.as_deref() == Some(t.as_bytes()) && is_copy(p));
            if !copy && !(how.guest && blocked) {
                bad.push(format!("{t} is only on one side"));
            }
        }
    }
    bad.extend(off);
    if !done {
        bad.push(waits);
    }
    let log = log.into_inner().unwrap().join("\n");
    fs::remove_dir_all(dir).unwrap();
    match bad.is_empty() {
        true => Ok(()),
        false => Err(format!(
            "{seed} {how:?}\n{log}\n{bad:?}\nhere {}\nup {}",
            show(here),
            show(up)
        )),
    }
}

fn many_stories(how: How) {
    let from: u64 = std::env::var("DD_FROM")
        .ok()
        .and_then(|x| x.parse().ok())
        .unwrap_or(1);
    let count: u64 = std::env::var("DD_N")
        .ok()
        .and_then(|x| x.parse().ok())
        .unwrap_or(300);
    let mut bad: Vec<String> = Vec::new();
    for seed in from..from + count {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| nothing_goes(seed, how)));
        match r {
            Ok(Ok(())) => {}
            Ok(Err(e)) => bad.push(e),
            Err(_) => bad.push(format!("{seed} panicked")),
        }
    }
    bad.sort_by_key(|b| b.len());
    let first = bad
        .iter()
        .take(2)
        .cloned()
        .collect::<Vec<_>>()
        .join("\n\n=====\n");
    assert!(bad.is_empty(), "{} of {count}\n{first}", bad.len());
}
const PLAIN: How = How {
    steady: true,
    guest: false,
    cuts: false,
    late: false,
    trash: false,
    other: false,
    hears: false,
    turns: false,
};
#[test]
fn fuzz_nothing_goes() {
    many_stories(PLAIN);
}
#[test]
fn fuzz_nothing_goes_on_a_stick() {
    many_stories(How {
        steady: false,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_when_the_power_does() {
    many_stories(How {
        cuts: true,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_when_the_power_does_on_a_stick() {
    many_stories(How {
        cuts: true,
        steady: false,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_with_a_guest() {
    many_stories(How {
        guest: true,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_with_late_ones() {
    many_stories(How {
        late: true,
        ..PLAIN
    });
}

/// Something is deleted here, and online, too, but the answer to that is lost. The person takes it back out of the trash.
fn undone_after_a_lost_answer(steady: bool, files: &[&str], top: &str) {
    world(files, |root, s, next, e, said| {
        Arc::get_mut(&mut e.disk).unwrap().steady &= steady;
        assert!(settle(e));
        let want = both(root, s).0;
        let away = root.with_file_name("trashed");
        fs::rename(root.join(top), &away).unwrap();
        let no = No::Refused(0, "no answer".into());
        next.lock().unwrap().push((false, "delete", no));
        // (on a stick it's looked at once more before that)
        for _ in 0..3 {
            if s.on().find(top).is_some() {
                e.dirty = None;
                e.pass(true, false).unwrap();
            }
        }
        assert_eq!(s.on().find(top), None);
        fs::rename(&away, root.join(top)).unwrap();
        for _ in 0..5 {
            later(e);
        }
        assert_eq!(both(root, s), (want.clone(), want), "{}", told(said));
    });
}
#[test]
fn a_file_out_of_the_trash_after_a_lost_answer() {
    undone_after_a_lost_answer(true, &["a", "x"], "a");
}
#[test]
fn a_folder_out_of_the_trash_after_a_lost_answer() {
    undone_after_a_lost_answer(true, &["d/a", "d/e/b", "x"], "d");
}
#[test]
fn a_file_out_of_the_trash_after_a_lost_answer_on_a_stick() {
    undone_after_a_lost_answer(false, &["a", "x"], "a");
}

/// The new version of a report is given the name of the old one ("replace"), and then that's undone. In between, the answer
/// to a delete is lost.
#[test]
fn a_replace_undone_after_a_lost_answer() {
    world(
        &["draft.txt", "report.txt", "x"],
        |root, s, next, e, said| {
            fs::rename(root.join("draft.txt"), root.join("report.txt")).unwrap();
            let no = No::Refused(0, "no answer".into());
            next.lock().unwrap().push((false, "delete", no));
            e.dirty = None;
            e.pass(true, false).unwrap();
            for _ in 0..3 {
                if s.on().find("draft.txt").is_some() {
                    later(e);
                }
            }
            assert_eq!(
                both(root, s).1,
                "report.txt=draft.txt  x=x",
                "{}",
                told(said)
            );
            fs::rename(root.join("report.txt"), root.join("draft.txt")).unwrap();
            for _ in 0..5 {
                later(e);
            }
            let want = "draft.txt=draft.txt  x=x";
            assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
        },
    );
}

/// A file or folder gets another name here and online, but the answer to that is lost. The person takes the name back.
#[test]
fn a_name_taken_back_after_a_lost_answer() {
    for top in ["a", "d"] {
        world(&["a", "d/b", "x"], |root, s, next, e, said| {
            fs::rename(root.join(top), root.join("new")).unwrap();
            let no = No::Refused(0, "no answer".into());
            next.lock().unwrap().push((false, "rename", no));
            e.dirty = None;
            e.pass(true, false).unwrap();
            assert!(s.on().find("new").is_some());
            fs::rename(root.join("new"), root.join(top)).unwrap();
            for _ in 0..5 {
                later(e);
            }
            let want = "a=a  d=(dir)  d/b=d/b  x=x";
            assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
        });
    }
}

/// A whole folder gets the same new name on both sides of a stick: online by a person, and here by this program, but the stick
/// is pulled out before the record has that.
#[test]
fn a_folder_renamed_on_a_stick_that_is_pulled_out() {
    world(&["d/a", "d/b", "x"], |root, s, _, e, said| {
        Arc::get_mut(&mut e.disk).unwrap().steady = false;
        assert!(settle(e));
        let id = s.on().find("d").unwrap();
        s.on().mv(id, TOP_ID, "new");
        fs::rename(root.join("d"), root.join("new")).unwrap();
        for _ in 0..5 {
            later(e);
        }
        let want = "new=(dir)  new/a=d/a  new/b=d/b  x=x";
        assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
    });
}

#[test]
fn fuzz_nothing_goes_with_a_trash() {
    many_stories(How {
        trash: true,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_with_a_trash_on_a_stick() {
    many_stories(How {
        trash: true,
        steady: false,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_with_other_settings() {
    many_stories(How {
        other: true,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_with_other_settings_on_a_stick() {
    many_stories(How {
        other: true,
        steady: false,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_with_all_of_it() {
    many_stories(How {
        steady: true,
        guest: false,
        cuts: true,
        late: true,
        trash: true,
        other: true,
        hears: true,
        turns: false,
    });
}

#[test]
fn fuzz_nothing_goes_when_it_hears() {
    many_stories(How {
        hears: true,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_in_turns() {
    many_stories(How {
        turns: true,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_in_turns_on_a_stick() {
    many_stories(How {
        turns: true,
        steady: false,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_in_turns_when_it_hears() {
    many_stories(How {
        turns: true,
        hears: true,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_in_turns_when_the_power_does() {
    many_stories(How {
        turns: true,
        cuts: true,
        ..PLAIN
    });
}
#[test]
fn fuzz_nothing_goes_in_turns_with_a_guest() {
    many_stories(How {
        turns: true,
        guest: true,
        ..PLAIN
    });
}
