//! What must never be lost. (Each of these failed once: found by reading the program for ways to lose a file.)
use super::*;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}
fn date(p: &Path) -> std::time::SystemTime {
    fs::metadata(p).unwrap().modified().unwrap()
}
fn set_date(p: &Path, t: std::time::SystemTime) {
    fs::File::options()
        .write(true)
        .open(p)
        .unwrap()
        .set_modified(t)
        .unwrap();
}
/// Writes into the same file, as many bytes as before, and puts the date back (as tag editors do on request).
fn in_place(p: &Path, text: &[u8]) {
    let t = date(p);
    assert_eq!(fs::metadata(p).unwrap().len(), text.len() as u64);
    let mut f = fs::File::options().write(true).open(p).unwrap();
    f.write_all(text).unwrap();
    drop(f);
    set_date(p, t);
}
fn anywhere(root: &Path, s: &Made0, text: &[u8]) -> bool {
    let is = |t: &Option<Vec<u8>>| t.as_deref() == Some(text);
    local(root).values().any(is)
        || s.on().files().values().any(is)
        || s.on().trash.iter().any(|t| t == text)
        || local(&drivedeck_core::core::data_home().join("Trash/files"))
            .values()
            .any(is)
}

/// Edited in place with its date kept, and renamed (music taggers do both at once).
#[test]
fn renamed_and_edited_with_its_date_kept() {
    with(&["song1.mp3", "b.txt"], |root, s, e, _| {
        in_place(&root.join("song1.mp3"), b"SONG1.MP3");
        fs::rename(root.join("song1.mp3"), root.join("title.mp3")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        let up = online(s, "title.mp3");
        assert_eq!(up.as_deref(), Some(&b"SONG1.MP3"[..]));
    });
}

/// One file deleted, another one made that gets its number, with the same size and date (unpacked archives).
#[test]
fn another_file_with_the_number_of_a_deleted_one() {
    let dir = PathBuf::from("/tmp").join(format!("dd-review-{}", std::process::id()));
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    let t = std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    for f in ["old.bin", "keep"] {
        fs::write(root.join(f), "content A").unwrap();
        set_date(&root.join(f), t);
    }
    let (server, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &server, &stop, &say);
    assert!(settle(&mut e));
    let ino = fs::metadata(root.join("old.bin")).unwrap().ino();
    fs::remove_file(root.join("old.bin")).unwrap();
    let mut n = 0;
    loop {
        let p = root.join("new.bin");
        fs::write(&p, "content B").unwrap();
        if fs::metadata(&p).unwrap().ino() == ino {
            break;
        }
        n += 1;
        fs::rename(&p, dir.join(format!("x{n}"))).unwrap();
        if n > 200 {
            println!("the number wasn't used again: nothing shown");
            fs::remove_dir_all(dir).unwrap();
            return;
        }
    }
    println!("used again after {n} others");
    set_date(&root.join("new.bin"), t);
    e.dirty = None;
    assert!(settle(&mut e));
    let up = online(&server, "new.bin");
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up.as_deref(), Some(&b"content B"[..]));
}

/// Edited in place with its date kept while the other device's version is on its way.
#[test]
fn edited_with_its_date_kept_during_a_download() {
    let dir = folder("one");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "first").unwrap();
    let on = std::sync::Arc::new(AtomicBool::new(false));
    let (o2, p) = (on.clone(), root.join("a.txt"));
    let server = made_up(move |before, what| {
        if before && what == "get" && o2.swap(false, Ordering::Relaxed) {
            in_place(&p, b"FIRST");
        }
        None
    });
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &server, &stop, &say);
    assert!(settle(&mut e));
    let id = server.on().find("a.txt").unwrap();
    server
        .on()
        .write(id, b"online version".to_vec(), 2_000_000_000, true);
    on.store(true, Ordering::Relaxed);
    e.dirty = None;
    assert!(settle(&mut e));
    let ok = anywhere(&root, &server, b"FIRST");
    println!("{}", show(local(&root)));
    fs::remove_dir_all(dir).unwrap();
    assert!(ok, "what was written during the download is gone");
}

#[test]
fn grown_past_skip_size_here_stays_online() {
    with(&["a/b.txt", "c.txt"], |root, s, e, _| {
        e.scope.set_size(8);
        e.dirty = None;
        assert!(settle(e));
        fs::write(root.join("c.txt"), "0123456789").unwrap();
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(there(s), ["a/b.txt", "c.txt"]);
    });
}

#[test]
fn grown_past_skip_size_there_stays_here() {
    with(&["a/b.txt", "c.txt"], |root, s, e, _| {
        e.scope.set_size(8);
        e.dirty = None;
        assert!(settle(e));
        let id = s.on().find("c.txt").unwrap();
        s.on().write(id, b"0123456789".to_vec(), 5, true);
        e.dirty = None;
        assert!(settle(e));
        assert!(root.join("c.txt").exists());
    });
}

/// A folder is unticked without a resync, and then what it was in is deleted here.
#[test]
fn unticked_then_its_parent_deleted() {
    with(&["p/keep.txt", "p/s/x.txt", "z.txt"], |root, s, e, _| {
        e.scope.set_list(&["*".into(), "!/p/s/*".into()]);
        e.dirty = None;
        assert!(settle(e));
        fs::remove_dir_all(root.join("p")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        assert!(
            there(s).contains(&"p/s/x.txt".to_string()),
            "{:?}",
            there(s)
        );
    });
}

#[test]
fn ticked_without_a_resync_comes_here() {
    with(&["p/keep.txt", "z.txt"], |root, s, e, _| {
        e.scope.set_list(&["*".into(), "!/p/s/*".into()]);
        let p = s.on().find("p").unwrap();
        let d = s.on().add(p, "s", None, 0, false);
        s.on().add(d, "x.txt", Some(b"x".to_vec()), 5, true);
        e.dirty = None;
        assert!(settle(e));
        e.scope.set_list(&[]);
        e.dirty = None;
        assert!(settle(e));
        assert!(root.join("p/s/x.txt").exists());
    });
}

/// The settings name another folder now, with other things in it; nobody asked for a resync.
#[test]
fn another_folder_with_the_old_store() {
    let files = ["a/b.txt", "c.txt", "d.txt"];
    with(&files, |root, s, e, _| {
        let other = root.with_file_name("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join("something"), "else").unwrap();
        e.disk = Arc::new(Disk::new(&other));
        e.dirty = None;
        let r = e.pass(false, false);
        println!("{r:?}");
        assert!(
            files.iter().all(|f| there(s).contains(&f.to_string())),
            "{:?}",
            there(s)
        );
    });
}

/// A drive that's away, and some program that wrote one file into its empty place.
#[test]
fn drive_away_but_not_quite_empty() {
    let files: Vec<String> = (0..49).map(|n| format!("f{n}")).collect();
    let files: Vec<&str> = files.iter().map(|f| &f[..]).collect();
    with(&files, |root, s, e, _| {
        fs::rename(root, root.with_file_name("else")).unwrap();
        fs::create_dir(root).unwrap();
        fs::write(root.join("log"), "x").unwrap();
        e.dirty = None;
        let r = e.pass(false, false);
        println!("{r:?}, {} left online", there(s).len());
        assert!(there(s).len() >= 49);
    });
}

/// A drive of this computer mounted in a folder of the synced one goes away: an empty folder with another number.
#[test]
fn drive_inside_goes_away() {
    let files: Vec<String> = (0..300)
        .map(|n| format!("{}/f{n}", if n < 100 { "usb" } else { "rest" }))
        .collect();
    let files: Vec<&str> = files.iter().map(|f| &f[..]).collect();
    with(&files, |root, s, e, _| {
        fs::rename(root.join("usb"), root.with_file_name("else")).unwrap();
        fs::create_dir(root.join("usb")).unwrap();
        e.dirty = None;
        let r = e.pass(false, false);
        println!("{r:?}, {} left online", there(s).len());
        assert_eq!(there(s).len(), 300);
    });
}

/// A big delete that takes a while is seen in portions.
#[test]
fn a_big_delete_in_portions() {
    let files: Vec<String> = (0..200).map(|n| format!("f{n}")).collect();
    let refs: Vec<&str> = files.iter().map(|f| &f[..]).collect();
    with(&refs, |root, s, e, _| {
        e.set.many = 50;
        let mut asked = false;
        for part in files.chunks(40) {
            part.iter()
                .for_each(|f| fs::remove_file(root.join(f)).unwrap());
            e.dirty = None;
            asked |= matches!(e.pass(false, false), Ok(End::TooMany(..)));
        }
        println!("asked: {asked}, {} left online", there(s).len());
        assert!(asked && there(s).len() > 100);
    });
}

#[test]
fn renamed_to_a_name_that_isnt_utf8() {
    with(&["a/b.txt", "c.txt"], |root, s, e, _| {
        fs::rename(
            root.join("c.txt"),
            root.join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")),
        )
        .unwrap();
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(there(s), ["a/b.txt", "c.txt"]);
    });
}

#[test]
fn renamed_to_a_name_thats_taken_in_the_other_spelling() {
    with(&["é.txt", "c.txt"], |root, s, e, _| {
        fs::rename(root.join("c.txt"), root.join("e\u{301}.txt")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        let all = s.on().files();
        assert!(
            all.values().flatten().any(|t| t == b"c.txt"),
            "{}",
            show(all)
        );
    });
}

/// The server's ETag for a file is made of its size, whole-second date, and number: another content can have the same.
#[test]
fn other_content_with_the_same_etag() {
    with(&["a.txt", "c.txt"], |root, s, e, _| {
        let id = s.on().find("a.txt").unwrap();
        let etag = s.on().things[&id].etag.clone();
        let mtime = s.on().things[&id].mtime;
        s.on().write(id, b"A.TXT".to_vec(), mtime, true);
        s.on().things.get_mut(&id).unwrap().etag = etag;
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"A.TXT");
    });
}

/// With another service in the folder: a file that was brought back twice, and then an older version nobody ever synced.
#[test]
fn an_older_version_put_back_with_a_guest() {
    with(&["a.txt", "c.txt"], |root, s, e, _| {
        e.guest(true);
        e.set.patience = Duration::ZERO;
        let at = |n: u64| std::time::UNIX_EPOCH + Duration::from_secs(1_000_000_000 + n);
        let put = |e: &mut Engine, text: &str, n: u64| {
            fs::write(root.join("a.txt"), text).unwrap();
            set_date(&root.join("a.txt"), at(n));
            e.dirty = None;
            assert!(settle(e));
        };
        put(e, "version B", 200);
        put(e, "version C", 300);
        put(e, "version B", 200);
        put(e, "version C", 300);
        put(e, "version B", 200);
        put(e, "from a backup, never synced", 50);
        println!("{} / {}", show(local(root)), show(s.on().files()));
        assert!(anywhere(root, s, b"from a backup, never synced"));
    });
}

#[test]
fn a_dry_run_makes_no_folder() {
    let dir = folder("dry");
    let (server, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &server, &stop, &say);
    let _ = e.pass(false, true);
    let made = dir.join("files").exists();
    fs::remove_dir_all(dir).unwrap();
    assert!(!made);
}

/// The server is put back to an old state, and the desktop's trash can't be used. (Alone, as it breaks the trash of all.)
#[test]
#[ignore = "breaks the trash for all tests: run it alone"]
fn no_trash_for_the_newer_version() {
    with(&["a.txt", "c.txt"], |root, s, e, _| {
        fs::write(root.join("a.txt"), "newest").unwrap();
        e.dirty = None;
        assert!(settle(e));
        let block = root.with_file_name("block");
        fs::write(&block, "").unwrap();
        // SAFETY: this test runs alone
        unsafe { std::env::set_var("XDG_DATA_HOME", block.join("x")) };
        let id = s.on().find("a.txt").unwrap();
        s.on().write(id, b"old state".to_vec(), 5, true);
        e.dirty = None;
        let r = e.pass(false, false);
        println!("{r:?} {}", show(local(root)));
        assert!(anywhere(root, s, b"newest"));
    });
}

/// What was moved out of the way gets its name back, or its new one, whatever else is blocked.
#[test]
fn nothing_stays_moved_aside() {
    with(&["ro/x.txt", "a.txt", "b.txt"], |root, s, e, _| {
        e.guest(true);
        // online: a.txt -> n.txt, b.txt -> a.txt; here another n.txt is new
        let a = s.on().find("a.txt").unwrap();
        let b = s.on().find("b.txt").unwrap();
        s.on().mv(a, TOP_ID, "n.txt");
        s.on().mv(b, TOP_ID, "a.txt");
        fs::create_dir(root.join("n.txt")).unwrap();
        fs::write(root.join("n.txt/in"), "x").unwrap();
        for _ in 0..4 {
            e.dirty = None;
            let _ = e.pass(true, false);
        }
        println!("{}\n{}", show(local(root)), show(s.on().files()));
        assert!(!local(root).keys().any(|k| k.contains("moving")));
    });
}

/// A server says of everything in a shared folder that it's "shared", not only of the folder itself.
#[test]
fn deleted_inside_a_share() {
    with(&["c.txt"], |root, s, e, _| {
        let d = s.on().add(TOP_ID, "team", None, 0, false);
        let f = s.on().add(d, "f.txt", Some(b"f".to_vec()), 5, true);
        let g = s.on().add(d, "g.txt", Some(b"g".to_vec()), 5, true);
        for i in [d, f, g] {
            s.on().things.get_mut(&i).unwrap().mount = "shared";
        }
        e.dirty = None;
        assert!(settle(e));
        fs::remove_file(root.join("team/f.txt")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(there(s), ["c.txt", "team/g.txt"]);
        assert!(!root.join("team/f.txt").exists());
    });
}

/// As above, but both contents count, whichever of the two is listed first.
#[test]
fn two_spellings_keep_both_online() {
    for flip in [false, true] {
        let (one, two) = if flip {
            ("e\u{301}.txt", "é.txt")
        } else {
            ("é.txt", "e\u{301}.txt")
        };
        with(&[one, "c.txt"], |root, s, e, _| {
            fs::rename(root.join("c.txt"), root.join(two)).unwrap();
            e.dirty = None;
            assert!(settle(e));
            let all = s.on().files();
            println!(
                "{flip}: online {}  here {}",
                show(all.clone()),
                show(local(root))
            );
            for t in [one, "c.txt"] {
                assert!(all.values().flatten().any(|x| x == t.as_bytes()), "{t}");
            }
        });
    }
}

/// Here a.txt went into a folder that's read-only online, and b.txt took its name. No step may leave a.txt online under a
/// passing name without another one that takes it from there.
#[test]
fn plan_leaves_nothing_aside() {
    let at = |parent, name: &str| plan::Place {
        parent,
        name: name.into(),
    };
    let mut f = Forest::new();
    let node = |base: plan::Place, here: Seen, dir| Node {
        dir,
        base: Some(base),
        here,
        there: Seen::Same,
        ..Forest::new().nodes[0].clone()
    };
    f.nodes.push(Node {
        can: Can {
            add: false,
            ..Can::ALL
        },
        ..node(at(ROOT, "ro"), Seen::Same, true)
    });
    f.nodes.push(node(
        at(ROOT, "a.txt"),
        Seen::At {
            place: at(1, "a.txt"),
            changed: false,
        },
        false,
    ));
    f.nodes.push(node(
        at(ROOT, "b.txt"),
        Seen::At {
            place: at(ROOT, "a.txt"),
            changed: false,
        },
        false,
    ));
    let p = plan::plan(&f, Rules::default());
    println!("{:?}", p.steps);
    for (n, s) in p.steps.iter().enumerate() {
        if let Step::Aside(side, id) = s {
            let back = |s: &Step| matches!(s, Step::Move(x, i, _) | Step::Delete(x, i) if x == side && i == id);
            assert!(p.steps[n..].iter().any(back), "{id} stays aside");
        }
    }
}

/// Joined by size and date alone, as the server has no sum for it: what's replaced later may be the only copy.
#[test]
fn taken_for_the_same_by_size_and_date() {
    with(&["c.txt"], |root, s, e, _| {
        fs::write(root.join("a.txt"), "written here").unwrap();
        set_date(
            &root.join("a.txt"),
            std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000),
        );
        let id = s.on().add(
            TOP_ID,
            "a.txt",
            Some(b"another text".to_vec()),
            1_500_000_000,
            false,
        );
        e.dirty = None;
        assert!(settle(e));
        s.on()
            .write(id, b"a third one".to_vec(), 1_600_000_000, true);
        e.dirty = None;
        assert!(settle(e));
        assert!(anywhere(root, s, b"written here"));
    });
}

/// The app's own programs write a new file and put it over the old one, and keep its date (exiftool -P, rsync -t).
#[test]
fn put_over_during_a_download_with_the_same_size_and_date() {
    let dir = folder("one");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "first").unwrap();
    let on = std::sync::Arc::new(AtomicBool::new(false));
    let (o2, p, n) = (on.clone(), root.join("a.txt"), dir.join("new"));
    let server = made_up(move |before, what| {
        if before && what == "get" && o2.swap(false, Ordering::Relaxed) {
            fs::write(&n, "FIRST").unwrap();
            set_date(&n, date(&p));
            fs::rename(&n, &p).unwrap();
        }
        None
    });
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &server, &stop, &say);
    assert!(settle(&mut e));
    let id = server.on().find("a.txt").unwrap();
    server
        .on()
        .write(id, b"online version".to_vec(), 2_000_000_000, true);
    on.store(true, Ordering::Relaxed);
    e.dirty = None;
    assert!(settle(&mut e));
    let ok = anywhere(&root, &server, b"FIRST");
    fs::remove_dir_all(dir).unwrap();
    assert!(ok);
}

/// The answer to an upload never comes, and the file goes back to what it was before that.
#[test]
fn back_to_the_old_text_after_a_lost_answer() {
    let dir = folder("one");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "first").unwrap();
    let on = std::sync::Arc::new(AtomicBool::new(false));
    let o2 = on.clone();
    let server = made_up(move |before, what| {
        (!before && what == "put" && o2.swap(false, Ordering::Relaxed))
            .then(|| No::Offline("cut".into()))
    });
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &server, &stop, &say);
    assert!(settle(&mut e));
    fs::write(root.join("a.txt"), "other").unwrap();
    on.store(true, Ordering::Relaxed);
    e.dirty = None;
    let _ = e.pass(true, false);
    fs::write(root.join("a.txt"), "first").unwrap();
    e.dirty = None;
    assert!(settle(&mut e));
    println!(
        "here {}  online {}",
        show(local(&root)),
        show(server.on().files())
    );
    let kept = local(&root)
        .values()
        .any(|t| t.as_deref() == Some(b"first"));
    fs::remove_dir_all(dir).unwrap();
    assert!(kept);
}

/// The settings leave out what has its name online: that's said, and not tried again and again.
#[test]
fn a_name_that_something_left_out_has_online() {
    with(&["c.txt"], |root, s, e, said| {
        e.scope.set_size(8);
        s.on()
            .add(TOP_ID, "a.txt", Some(b"0123456789".to_vec()), 5, true);
        fs::write(root.join("a.txt"), "small").unwrap();
        e.dirty = None;
        for _ in 0..3 {
            let _ = e.pass(true, false);
            // (as if a minute had gone by)
            e.failed.values_mut().for_each(|f| f.1 = Instant::now());
        }
        let _ = e.pass(true, false);
        let is = Event::Blocked("a.txt".into(), Block::SameName);
        assert!(said.lock().unwrap().contains(&is));
        assert!(!e.may_try(true, "a.txt"));
        assert_eq!(online(s, "a.txt").unwrap(), b"0123456789");
    });
}

/// A folder that was a drive of its own is a folder like any other now: the drive isn't connected.
#[test]
fn a_drive_inside_that_isnt_connected() {
    with(&["usb/a.txt", "c.txt"], |root, s, e, said| {
        for mut r in e.store.all().unwrap() {
            r.drive = r.dir;
            e.store.put(&r).unwrap();
        }
        fs::remove_file(root.join("usb/a.txt")).unwrap();
        fs::write(root.join("usb/log"), "x").unwrap();
        let usb = s.on().find("usb").unwrap();
        s.on().add(usb, "new", Some(b"new".to_vec()), 5, true);
        for _ in 0..2 {
            e.dirty = None;
            assert!(settle(e));
        }
        assert_eq!(there(s), ["c.txt", "usb/a.txt", "usb/new"]);
        // (nor does anything go where the drive belongs)
        assert!(!root.join("usb/new").exists());
        let is = Event::Blocked("usb".into(), Block::Away);
        assert!(said.lock().unwrap().contains(&is));
    });
}

/// "Save" in many programs: the old one is renamed, and a new one written. In between there's none.
#[test]
fn a_name_thats_missing_for_a_moment() {
    let dir = folder("one");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for f in ["a.txt", "b.txt"] {
        fs::write(root.join(f), f).unwrap();
    }
    let on = std::sync::Arc::new(AtomicBool::new(false));
    let (o2, p) = (on.clone(), root.join("a.txt"));
    // (b.txt goes up in the same pass, before anything is deleted)
    let server = made_up(move |before, what| {
        if before && what == "put" && o2.swap(false, Ordering::Relaxed) {
            fs::write(&p, "a.txt, saved").unwrap();
        }
        None
    });
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &server, &stop, &say);
    assert!(settle(&mut e));
    let id = server.on().find("a.txt");
    fs::remove_file(root.join("a.txt")).unwrap();
    fs::write(root.join("b.txt"), "news").unwrap();
    on.store(true, Ordering::Relaxed);
    e.dirty = None;
    assert!(settle(&mut e));
    let now = server.on().find("a.txt");
    let is = (now, online(&server, "a.txt"));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(is, (id, Some(b"a.txt, saved".to_vec())));
}
