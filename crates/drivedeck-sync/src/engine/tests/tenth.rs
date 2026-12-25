//! What the ninth review found.
use super::*;

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}

/// Another pass, as if enough time had gone by for everything to be tried again.
fn later(e: &mut Engine) {
    e.failed.values_mut().for_each(|f| f.1 = Instant::now());
    e.dirty = None;
    e.pass(false, false).unwrap();
}

/// Only changes here go to the server ("upload only"), and the server has folders that this computer doesn't: that's why
/// somebody picks this setting. Nothing happens anywhere. How much is asked each half a minute?
#[test]
fn upload_only_doesnt_list_the_whole_server_each_time() {
    let dir = folder("tenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("mine.txt"), "mine").unwrap();
    let s = made_up(|_, _| None);
    for n in 0..100 {
        let d = s.on().add(TOP_ID, &format!("dir {n}"), None, 0, false);
        s.on().add(d, "f.txt", Some(b"x".to_vec()), 5, true);
    }
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.rules.down = false;
    for _ in 0..4 {
        e.pass(false, false).unwrap();
    }
    s.asked.store(0, Ordering::Relaxed);
    for _ in 0..10 {
        assert_eq!(e.pass(false, false), Ok(End::Done(false)));
    }
    let n = s.asked.load(Ordering::Relaxed);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        n < 100,
        "{n} questions in ten passes in which nothing happened"
    );
}

/// This computer's drive is full: what's online can't come for now. Each folder online that has something still to come
/// is listed again each half a minute, and so is everything if it's a first sync.
#[test]
fn a_full_drive_here_doesnt_list_the_whole_server_each_time() {
    let dir = folder("tenth");
    fs::create_dir(dir.join("files")).unwrap();
    let s = made_up(|_, _| None);
    for n in 0..100 {
        let d = s.on().add(TOP_ID, &format!("dir {n}"), None, 0, false);
        s.on().add(d, "f.txt", Some(b"x".to_vec()), 5, true);
    }
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.reserve = u64::MAX;
    for _ in 0..4 {
        e.pass(false, false).unwrap();
    }
    s.asked.store(0, Ordering::Relaxed);
    for _ in 0..10 {
        e.pass(false, false).unwrap();
    }
    let n = s.asked.load(Ordering::Relaxed);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        n < 100,
        "{n} questions in ten passes in which nothing happened"
    );
}

/// A drive that ignores capital letters (exFAT, a stick): "photos" is here, "Photos" is online (a new Nextcloud account has
/// that), with the same pictures in both. For this drive that's one folder.
#[test]
fn a_folder_whose_name_differs_in_a_capital_letter_isnt_doubled() {
    let dir = folder("tenth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("photos")).unwrap();
    let s = made_up(|_, _| None);
    let d = s.on().add(TOP_ID, "Photos", None, 0, false);
    for n in 0..5 {
        let t = format!("picture {n}");
        fs::write(root.join(format!("photos/{n}.jpg")), &t).unwrap();
        s.on()
            .add(d, &format!("{n}.jpg"), Some(t.into_bytes()), 5, true);
    }
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.rules.one_case = true;
    for _ in 0..4 {
        later(&mut e);
    }
    let (here, up) = (show(local(&root)), there(&s));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up.len(), 5, "online {up:?}\nhere {here}");
}

/// A folder gets another name here while the server is away. Before it's back, the person ticks one more folder (the
/// settings are read anew at the next start).
#[test]
fn a_folder_renamed_here_and_then_other_ticks() {
    with(
        &["Trip/1.jpg", "Trip/2.jpg", "Docs/a.txt"],
        |root, s, e, said| {
            fs::rename(root.join("Trip"), root.join("Trip 2024")).unwrap();
            e.scope.set_list(&["/*".into(), "!/Movies/*".into()]);
            for _ in 0..4 {
                later(e);
            }
            assert_eq!(
                there(s).len(),
                3,
                "online {:?} {:#?}",
                there(s),
                said.lock().unwrap()
            );
        },
    );
}

/// The same, renamed online.
#[test]
fn a_folder_renamed_online_and_then_other_ticks() {
    with(
        &["Trip/1.jpg", "Trip/2.jpg", "Docs/a.txt"],
        |root, s, e, _| {
            let id = s.on().find("Trip").unwrap();
            s.on().mv(id, TOP_ID, "Trip 2024");
            e.scope.set_list(&["/*".into(), "!/Movies/*".into()]);
            for _ in 0..4 {
                later(e);
            }
            assert_eq!(there(s).len(), 3, "online {:?}", there(s));
            assert!(!root.join("Trip").exists());
        },
    );
}

/// A simple drive (exFAT, NTFS). A program writes files for a moment that don't sync, or that are gone again before
/// anybody looks. What's kept of that, and written anew with each change, doesn't grow for ever.
#[test]
fn files_for_a_moment_arent_remembered_for_ever() {
    with(&["a.txt"], |root, _, e, _| {
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        let w = Arc::new(crate::watch::Watch::new(root).unwrap());
        e.watch = Some(w.clone());
        later(e);
        for n in 0..300 {
            let f = root.join(format!("~WRL{n:04}.tmp"));
            fs::write(&f, "x").unwrap();
            fs::remove_file(&f).unwrap();
            e.heard(w.wait(Duration::ZERO));
            if n % 10 == 0 {
                e.pass(false, false).unwrap();
            }
        }
        later(e);
        e.pass(false, false).unwrap();
        let n = e.touched.len();
        let long = e.store.about("touched").unwrap().len();
        assert!(
            n < 50,
            "{n} names remembered, {long} bytes with each change"
        );
    });
}

/// What this thread wrote to any file so far.
fn written() -> u64 {
    let io = fs::read_to_string("/proc/thread-self/io").unwrap();
    let l = io.lines().find(|l| l.starts_with("wchar")).unwrap();
    l.split(' ').nth(1).unwrap().parse().unwrap()
}

/// A simple drive, and many files are copied into it: how much is written to the record at the next look?
#[test]
fn many_files_heard_of_on_a_simple_drive() {
    let one = |n: usize| {
        let mut out = 0;
        with(&["a.txt"], |root, _, e, _| {
            let mut d = Disk::new(root);
            d.steady = false;
            e.disk = Arc::new(d);
            let mut news = crate::watch::News::default();
            for k in 0..n {
                let name = format!("a picture with an ordinary name {k}.jpg");
                fs::write(root.join(&name), "x").unwrap();
                news.files.insert(name.into());
            }
            e.dirty = None;
            assert!(settle(e));
            e.heard(news);
            e.dirty = None;
            let before = written();
            e.pass(false, false).unwrap();
            out = written() - before;
            assert!(e.touched.is_empty());
        });
        out
    };
    let (a, b) = (one(300), one(1200));
    println!("{a} bytes for 300, {b} for 1200");
    assert!(b < a * 6, "{a} bytes for 300 files, {b} for 1200");
}

/// A drive that ignores capital letters and has no lasting numbers: all pictures in a folder get other names at once.
#[test]
fn many_new_names_on_a_drive_that_ignores_capital_letters() {
    let one = |n: usize| {
        let mut out = Duration::ZERO;
        with(&["a.txt"], |root, _, e, _| {
            let mut d = Disk::new(root);
            d.steady = false;
            e.disk = Arc::new(d);
            e.set.rules.one_case = true;
            for k in 0..n {
                fs::write(root.join(format!("IMG_{k}.JPG")), "x").unwrap();
            }
            e.dirty = None;
            assert!(settle(e));
            for k in 0..n {
                let to = root.join(format!("Holiday {k}.jpg"));
                fs::rename(root.join(format!("IMG_{k}.JPG")), to).unwrap();
            }
            e.dirty = None;
            let begin = Instant::now();
            e.pass(false, true).unwrap();
            out = begin.elapsed();
        });
        out
    };
    let (a, b) = (one(500), one(2000));
    println!("{a:?} for 500, {b:?} for 2000");
    let few = Duration::from_millis(400);
    assert!(b < a * 8 || b < few, "{a:?} for 500 files, {b:?} for 2000");
}

/// An upload that arrived only in part (see `an_upload_that_arrived_in_part`), and the first try to send it again fails,
/// as somebody has it open online.
#[test]
fn an_upload_that_arrived_in_part_and_the_next_one_fails() {
    let dir = folder("tenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n2 = n.clone();
    let s = made_up(move |before, what| {
        let left = |x: usize| x.checked_sub(1);
        let hit = before
            && what == "put"
            && n2
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, left)
                .is_ok();
        hit.then_some(No::Locked)
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    fs::write(root.join("a.txt"), "all of it").unwrap();
    assert!(settle(&mut e));
    let id = s.on().find("a.txt").unwrap();
    {
        let mut on = s.on();
        let t = on.things.get_mut(&id).unwrap();
        (t.text, t.hashed) = (Some(b"all".to_vec()), false);
        on.touch(TOP_ID);
    }
    n.store(1, Ordering::Relaxed);
    for _ in 0..4 {
        later(&mut e);
        // (something else happens in that folder online)
        s.on().touch(TOP_ID);
    }
    let (up, here) = (online(&s, "a.txt"), show(local(&root)));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up.as_deref(), Some(&b"all of it"[..]), "here: {here}");
}

/// Some drives say yes to a swap of two files, and only rename one over the other (exFAT through FUSE, `exfat-fuse` 1.4).
/// A file changed on both sides: what was written here is nowhere then. (DD_ON names such a drive:
/// `mkfs.exfat` on an image, `losetup`, and `mount.exfat-fuse`.)
#[test]
fn both_changed_on_a_drive_that_only_says_that_it_swapped() {
    let on = folder("tenth");
    let (a, b) = (on.join("a"), on.join("b"));
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    let odd = crate::local::exchange(&a, &b).is_ok() && !a.exists();
    fs::remove_dir_all(&on).unwrap();
    if !odd {
        return println!("this drive swaps, or says that it can't: not tried");
    }
    let dir = folder("tenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("letter.txt"), "first").unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |e: Event| println!("{e:?}");
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::write(root.join("letter.txt"), "a day of work, only here").unwrap();
    let id = s.on().find("letter.txt").unwrap();
    s.on()
        .write(id, b"theirs, from another computer".to_vec(), 5, true);
    for _ in 0..4 {
        later(&mut e);
    }
    let here = local(&root);
    let mine = |t: &Option<Vec<u8>>| t.as_deref() == Some(&b"a day of work, only here"[..]);
    let _ = fs::remove_dir_all(&dir);
    assert!(
        here.values().any(mine) || s.on().files().values().any(mine),
        "here: {}",
        show(here)
    );
}

/// On the way, with no network: a letter is written on, then the person changes a setting (the program starts anew with
/// that), and the computer is switched off. At home all is well again. Nobody else touched the letter.
#[test]
fn an_edit_that_waits_survives_a_changed_setting_and_a_new_start() {
    let dir = folder("tenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("letter.txt"), "old").unwrap();
    let away = Arc::new(AtomicBool::new(false));
    let a2 = away.clone();
    let s = made_up(move |before, _| {
        (before && a2.load(Ordering::Relaxed)).then(|| No::Offline("no network".into()))
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    assert!(settle(&mut engine(&dir, &s, &stop, &say)));
    away.store(true, Ordering::Relaxed);
    fs::write(root.join("letter.txt"), "a day of work").unwrap();
    let start = || {
        let mut e = engine(&dir, &s, &stop, &say);
        e.scope.set_size(1 << 30);
        e
    };
    assert!(matches!(start().pass(false, false), Err(No::Offline(_))));
    away.store(false, Ordering::Relaxed);
    let mut e = start();
    for _ in 0..4 {
        later(&mut e);
    }
    let (up, here) = (online(&s, "letter.txt"), show(local(&root)));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up.as_deref(), Some(&b"a day of work"[..]), "here: {here}");
}

/// 1,200 files are deleted here, and the person said that it's fine. One of them is open online just then and has to wait.
/// Is the person asked about a large delete again, for that one?
#[test]
fn whats_left_of_a_delete_that_was_agreed_to_isnt_asked_about_again() {
    let dir = folder("tenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for n in 0..1300 {
        fs::write(root.join(format!("{n}")), "x").unwrap();
    }
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n2 = n.clone();
    let s = made_up(move |before, what| {
        let first = before && what == "delete" && n2.fetch_add(1, Ordering::Relaxed) == 0;
        first.then_some(No::Locked)
    });
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    assert!(settle(&mut engine(&dir, &s, &stop, &say)));
    for n in 0..1200 {
        fs::remove_file(root.join(format!("{n}"))).unwrap();
    }
    // (as `run::once` does it with --force)
    let mut e = engine(&dir, &s, &stop, &say);
    assert_eq!(e.pass(!e.has_deleted(), false), Ok(End::Done(true)));
    let r = e.pass(!e.has_deleted(), false);
    fs::remove_dir_all(dir).unwrap();
    assert!(!matches!(r, Ok(End::TooMany(..))), "{r:?}");
}

/// Linux's own drivers for FAT and exFAT leave dots off the end of a name. A folder is renamed online to "Acme Inc.": it's
/// "Acme Inc" here then, which looks like another one. (Without such a drive: `gcc -shared -fPIC -o dots.so tenth_dots.c`,
/// and the built test program is started with LD_PRELOAD=dots.so.)
#[test]
fn a_folder_renamed_online_to_a_name_with_a_dot_at_its_end() {
    with(&["Acme/a.txt", "Acme/b.txt", "c.txt"], |root, s, e, _| {
        fs::write(root.join("x."), "").unwrap();
        let cuts = local(root).contains_key("x");
        fs::remove_file(root.join("x.")).unwrap();
        if !cuts {
            return println!("this drive keeps dots: not tried");
        }
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        e.set.rules.one_case = true;
        later(e);
        let id = s.on().find("Acme").unwrap();
        s.on().mv(id, TOP_ID, "Acme Inc.");
        for _ in 0..5 {
            later(e);
        }
        let up = there(s);
        assert_eq!(up.len(), 3, "online {up:?}, still at it: {}", e.began);
    });
}

/// The same drive, and the server has both "Photos" and "photos": only the one that's just the same is this one.
#[test]
fn of_two_names_online_the_one_thats_just_the_same_counts() {
    let dir = folder("tenth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("photos")).unwrap();
    fs::write(root.join("photos/1.jpg"), "one").unwrap();
    let s = made_up(|_, _| None);
    for (name, text) in [("Photos", "other"), ("photos", "one")] {
        let d = s.on().add(TOP_ID, name, None, 0, false);
        s.on().add(d, "1.jpg", Some(text.into()), 5, true);
    }
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.rules.one_case = true;
    for _ in 0..4 {
        later(&mut e);
    }
    let (here, up) = (local(&root), there(&s));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up, ["Photos/1.jpg", "photos/1.jpg"]);
    assert_eq!(here["photos/1.jpg"].as_deref(), Some(&b"one"[..]));
    let same = Event::Blocked("Photos".into(), Block::SameName);
    let said = said.lock().unwrap();
    assert!(said.contains(&same), "{said:?}");
}

/// One direction only, and names that differ in capital letters: a file, and a folder with one in it.
#[test]
fn names_in_other_letters_with_one_direction_only() {
    for (up, down) in [(true, false), (false, true), (true, true)] {
        let dir = folder("tenth");
        let root = dir.join("files");
        fs::create_dir_all(root.join("photos")).unwrap();
        fs::write(root.join("photos/1.jpg"), "one").unwrap();
        fs::write(root.join("a.txt"), "a").unwrap();
        let s = made_up(|_, _| None);
        let d = s.on().add(TOP_ID, "Photos", None, 0, false);
        s.on().add(d, "1.JPG", Some(b"one".to_vec()), 5, true);
        s.on().add(TOP_ID, "A.txt", Some(b"a".to_vec()), 5, true);
        let stop = AtomicBool::new(false);
        let say = |_: Event| {};
        let mut e = engine(&dir, &s, &stop, &say);
        (e.set.rules.one_case, e.set.rules.up, e.set.rules.down) = (true, up, down);
        for _ in 0..4 {
            later(&mut e);
        }
        assert!(!e.began, "it doesn't end");
        let files = |m: BTreeMap<String, Option<Vec<u8>>>| -> Vec<String> {
            m.into_iter()
                .filter(|f| f.1.is_some())
                .map(|f| f.0)
                .collect()
        };
        let (here, up) = (files(local(&root)), there(&s));
        fs::remove_dir_all(dir).unwrap();
        let own = ["a.txt", "photos/1.jpg"];
        let want = if down { ["A.txt", "Photos/1.JPG"] } else { own };
        assert_eq!(
            (&here[..], &up[..]),
            (&want.map(String::from)[..], &want.map(String::from)[..])
        );
    }
}

/// "Upload only", with much online that isn't here, and one file here is written to now and then.
#[test]
fn upload_only_asks_only_for_what_changed() {
    let dir = folder("tenth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("mine")).unwrap();
    fs::write(root.join("mine/a.txt"), "mine").unwrap();
    let s = made_up(|_, _| None);
    for n in 0..100 {
        let d = s.on().add(TOP_ID, &format!("dir {n}"), None, 0, false);
        s.on().add(d, "f.txt", Some(b"x".to_vec()), 5, true);
    }
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.rules.down = false;
    assert!(settle(&mut e));
    s.asked.store(0, Ordering::Relaxed);
    for n in 0..5 {
        fs::write(root.join("mine/a.txt"), format!("mine {n}")).unwrap();
        e.dirty = Some(HashSet::from(["mine".into()]));
        for _ in 0..3 {
            e.pass(false, false).unwrap();
        }
        let is = online(&s, "mine/a.txt");
        assert_eq!(is.as_deref(), Some(format!("mine {n}").as_bytes()));
    }
    let n = s.asked.load(Ordering::Relaxed);
    // (one that comes there with a name that's here, too, is noticed)
    let d = s.on().find("dir 7").unwrap();
    s.on().add(d, "g.txt", Some(b"theirs".to_vec()), 5, true);
    fs::create_dir(root.join("dir 7")).unwrap();
    fs::write(root.join("dir 7/g.txt"), "ours").unwrap();
    e.dirty = None;
    for _ in 0..3 {
        e.pass(false, false).unwrap();
    }
    let is = online(&s, "dir 7/g.txt");
    fs::remove_dir_all(dir).unwrap();
    assert!(n < 100, "{n} questions for five changes");
    assert_eq!(is.as_deref(), Some(&b"theirs"[..]));
}
