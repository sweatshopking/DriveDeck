//! Second reviewer's suspicions, each as a test that fails if it's right.
use super::*;

/// A server in front of the made-up one that answers a little differently.
type Tune = Box<dyn Fn(&str, &mut Listing) + Send + Sync>;
struct Odd<'a> {
    real: &'a Made0,
    list: Tune,
    /// What reading or listing this path gets instead
    refuse: Box<dyn Fn(&str, &str) -> Option<No> + Send + Sync>,
}
fn odd(real: &Made0) -> Odd<'_> {
    Odd {
        real,
        list: Box::new(|_, _| ()),
        refuse: Box::new(|_, _| None),
    }
}
impl Server for Odd<'_> {
    fn about(&self) -> Got<About> {
        self.real.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        if path.is_empty() {
            return self.real.look(path);
        }
        let l = self.list(dir)?;
        l.items
            .into_iter()
            .find(|i| i.name == name)
            .ok_or(No::NotFound)
    }
    fn list(&self, path: &str) -> Got<Listing> {
        if let Some(no) = (self.refuse)("list", path) {
            return Err(no);
        }
        let mut l = self.real.list(path)?;
        (self.list)(path, &mut l);
        Ok(l)
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        if let Some(no) = (self.refuse)("get", path) {
            return Err(no);
        }
        self.real.get(path, etag, from, to, far)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        if let Some(no) = (self.refuse)("put", up.path) {
            return Err(no);
        }
        self.real.put(up)
    }
    fn make_dir(&self, path: &str) -> Got<Made> {
        self.real.make_dir(path)
    }
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        self.real.rename(from, to, etag)
    }
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        self.real.delete(path, etag)
    }
}

fn dir_with(files: &[(&str, &str)]) -> PathBuf {
    let dir = folder("review");
    fs::create_dir(dir.join("files")).unwrap();
    for (f, t) in files {
        let p = dir.join("files").join(f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, t).unwrap();
    }
    dir
}
fn quiet(_: Event) {}

/// The server has a wrong size for one file (changed in its data folder without a scan: common at home).
#[test]
fn one_file_with_a_wrong_size_doesnt_stop_the_rest() {
    let dir = dir_with(&[("gone.txt", "x"), ("stay.txt", "y")]);
    let (real, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let mut s = odd(&real);
    s.list = Box::new(|_, l| {
        l.items
            .iter_mut()
            .filter(|i| i.name == "a-bad.txt")
            .for_each(|i| i.size += 3)
    });
    let mut e = engine(&dir, &s, &stop, &quiet);
    e.set.threads = 1;
    assert!(settle(&mut e));
    {
        let mut on = real.on();
        on.add(TOP_ID, "a-bad.txt", Some(b"bad".to_vec()), 5, false);
        for n in 0..5 {
            on.add(
                TOP_ID,
                &format!("b{n}.txt"),
                Some(vec![b'x'; n + 1]),
                5,
                false,
            );
        }
    }
    fs::remove_file(dir.join("files/gone.txt")).unwrap();
    let mut all = Vec::new();
    for _ in 0..5 {
        e.dirty = None;
        e.waits.all_now();
        all.push(e.pass(true, false));
    }
    let here = local(&dir.join("files"));
    assert!(
        here.len() >= 6 && real.on().find("gone.txt").is_none(),
        "after 5 passes: {all:?}\nhere {}\nthere {}",
        show(here),
        show(real.on().files())
    );
}

/// The connection always breaks at one file (missing in the server's storage).
#[test]
fn one_file_that_always_breaks_off_doesnt_stop_the_rest() {
    let dir = dir_with(&[("gone.txt", "x"), ("stay.txt", "y")]);
    let (real, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let mut s = odd(&real);
    s.refuse = Box::new(|what, p| {
        (what == "get" && p == "a-bad.txt")
            .then(|| No::Offline("the connection was cut off".into()))
    });
    let mut e = engine(&dir, &s, &stop, &quiet);
    e.set.threads = 1;
    assert!(settle(&mut e));
    real.on()
        .add(TOP_ID, "a-bad.txt", Some(b"bad".to_vec()), 5, false);
    real.on()
        .add(TOP_ID, "b.txt", Some(b"b".to_vec()), 5, false);
    fs::remove_file(dir.join("files/gone.txt")).unwrap();
    let mut all = Vec::new();
    for _ in 0..10 {
        e.dirty = None;
        e.waits.all_now();
        all.push(e.pass(true, false));
    }
    assert!(
        dir.join("files/b.txt").exists() && real.on().find("gone.txt").is_none(),
        "after 10 passes: {:?}",
        all.last()
    );
}

/// Nextcloud shows one file twice, with one number, when its folder is shared with somebody and the file itself, too.
fn shared_twice(what: &'static str) {
    let dir = dir_with(&[("Team/Docs/report.txt", "report"), ("Team/other.txt", "o")]);
    let root = dir.join("files");
    let (real, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let on = std::sync::Arc::new(AtomicBool::new(false));
    let on2 = on.clone();
    let mut s = odd(&real);
    let sh: *const Made0 = &real;
    let sh = sh as usize;
    s.list = Box::new(move |p, l| {
        // SAFETY: `real` outlives the server in front of it
        let real = unsafe { &*(sh as *const Made0) };
        if !on2.load(Ordering::Relaxed) {
            return;
        }
        if p.is_empty() {
            let shelf = real.on();
            let mut i = shelf.item(shelf.find(what).unwrap());
            i.mount = "shared".into();
            i.name = what.rsplit('/').next().unwrap().into();
            l.items.push(i);
        }
    });
    let mut e = engine(&dir, &s, &stop, &quiet);
    assert!(settle(&mut e));
    // a colleague shares it directly as well: only the top folder changes
    on.store(true, Ordering::Relaxed);
    let id = TOP_ID;
    let etag = format!("e{}", real.on().stamp());
    real.on().things.get_mut(&id).unwrap().etag = etag;
    for _ in 0..4 {
        e.dirty = None;
        let _ = e.pass(true, false);
    }
    assert!(
        root.join(what).exists(),
        "it's still online at {what}, but here: {}",
        show(local(&root))
    );
}
#[test]
fn a_file_that_is_shared_twice_stays_where_it_was() {
    shared_twice("Team/Docs/report.txt");
}

/// Deletes made while "keep online what's deleted here" was on aren't news when it's switched off.
#[test]
fn old_deletes_stay_unsaid_when_the_setting_is_switched_off() {
    for one in ["no_remote_delete", "download_only"] {
        with(&["a.txt", "b.txt", "c.txt"], |root, s, e, _| {
            match one {
                "no_remote_delete" => e.set.rules.delete_there = false,
                _ => e.set.rules.up = false,
            }
            fs::remove_file(root.join("a.txt")).unwrap();
            e.dirty = None;
            assert!(settle(e));
            assert_eq!(there(s).len(), 3);
            // (weeks later)
            (e.set.rules.delete_there, e.set.rules.up) = (true, true);
            e.dirty = None;
            assert!(settle(e));
            assert_eq!(there(s), ["a.txt", "b.txt", "c.txt"], "{one} switched off");
        });
    }
}
#[test]
fn old_online_deletes_stay_unsaid_when_upload_only_is_switched_off() {
    with(&["a.txt", "b.txt", "c.txt"], |root, s, e, _| {
        e.set.rules.down = false;
        let id = s.on().find("a.txt").unwrap();
        s.on().delete(id);
        e.dirty = None;
        assert!(settle(e));
        assert!(root.join("a.txt").exists());
        e.set.rules.down = true;
        e.dirty = None;
        assert!(settle(e));
        assert!(root.join("a.txt").exists(), "deleted here now");
    });
}

/// The plan for two folders put into each other here, one of which can't be looked into there while the other is gone.
#[test]
fn a_ring_with_an_unknown_one_ends() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut f = Forest::new();
        let node = |base: (Id, &str), here: Seen, there: Seen| Node {
            dir: true,
            base: Some(plan::Place {
                parent: base.0,
                name: base.1.into(),
            }),
            here,
            there,
            ..Forest::new().nodes[0].clone()
        };
        let at = |parent: Id, name: &str| Seen::At {
            place: plan::Place {
                parent,
                name: name.into(),
            },
            changed: false,
        };
        // A was at the top with B in it; here B is at the top now with A in it
        f.nodes.push(node((ROOT, "A"), at(2, "A"), Seen::Gone));
        f.nodes.push(node((1, "B"), at(ROOT, "B"), Seen::Unknown));
        plan::plan(&f, Rules::default());
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(Duration::from_secs(3)).is_ok(),
        "the plan never ends"
    );
}

/// The same through the whole engine.
#[test]
fn a_ring_with_a_folder_that_may_not_be_looked_into() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let dir = dir_with(&[("A/B/x.txt", "x"), ("A/a.txt", "a"), ("C/c.txt", "c")]);
        let root = dir.join("files");
        let (real, stop) = (made_up(|_, _| None), AtomicBool::new(false));
        let shut = std::sync::Arc::new(AtomicBool::new(false));
        let shut2 = shut.clone();
        let mut s = odd(&real);
        s.refuse = Box::new(move |what, p| {
            (what == "list" && p == "C/B" && shut2.load(Ordering::Relaxed))
                .then(|| No::Denied("no".into()))
        });
        let mut e = engine(&dir, &s, &stop, &quiet);
        assert!(settle(&mut e));
        // online: B goes into C and changes, A is deleted; here: B out of A, and A into it
        {
            let mut on = real.on();
            let (a, b, c) = (
                on.find("A").unwrap(),
                on.find("A/B").unwrap(),
                on.find("C").unwrap(),
            );
            on.mv(b, c, "B");
            on.add(b, "new.txt", Some(b"n".to_vec()), 5, true);
            on.delete(a);
        }
        shut.store(true, Ordering::Relaxed);
        fs::rename(root.join("A/B"), root.join("B")).unwrap();
        fs::rename(root.join("A"), root.join("B/A")).unwrap();
        e.dirty = None;
        let _ = e.pass(true, false);
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(Duration::from_secs(20)).is_ok(),
        "the pass never ends"
    );
}

/// The same ETag with other content (a restored server), and the first try to fetch it fails.
#[test]
fn same_etag_other_content_and_a_failed_download() {
    let dir = dir_with(&[("d/a.txt", "one")]);
    let root = dir.join("files");
    let (real, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let shut = std::sync::Arc::new(AtomicBool::new(true));
    let shut2 = shut.clone();
    let mut s = odd(&real);
    s.refuse = Box::new(move |what, _| {
        (what == "get" && shut2.load(Ordering::Relaxed)).then_some(No::Locked)
    });
    let mut e = engine(&dir, &s, &stop, &quiet);
    assert!(settle(&mut e));
    {
        let mut on = real.on();
        let id = on.find("d/a.txt").unwrap();
        let etag = on.things[&id].etag.clone();
        on.write(id, b"two".to_vec(), 9, true);
        on.things.get_mut(&id).unwrap().etag = etag;
    }
    let _ = e.pass(true, false);
    shut.store(false, Ordering::Relaxed);
    assert!(settle(&mut e));
    assert_eq!(fs::read(root.join("d/a.txt")).unwrap(), b"two");
}

/// A drive without lasting file numbers (NTFS, exFAT, network) is unmounted while the program runs, and something small
/// is where it was.
#[test]
fn an_unsteady_drive_goes_away_under_the_running_program() {
    let names: Vec<String> = (0..20).map(|n| format!("f{n}.txt")).collect();
    let names: Vec<&str> = names.iter().map(|s| &s[..]).collect();
    with(&names, |root, s, e, _| {
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        e.dirty = None;
        assert!(settle(e));
        fs::rename(root, root.with_file_name("unmounted")).unwrap();
        fs::create_dir(root).unwrap();
        fs::write(root.join(".directory"), "[Desktop Entry]").unwrap();
        e.dirty = None;
        let r = e.pass(false, false);
        assert!(there(s).len() >= 20, "{r:?}, left online: {:?}", there(s));
    });
}

/// Renamed to something that can't sync, on a drive without lasting numbers.
#[test]
fn renamed_to_a_bad_name_on_an_unsteady_drive() {
    with(&["a.txt", "b.txt"], |root, s, e, _| {
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        e.dirty = None;
        assert!(settle(e));
        fs::rename(root.join("a.txt"), root.join("a\\1.txt")).unwrap();
        e.dirty = None;
        settle(e);
        assert_eq!(there(s), ["a.txt", "b.txt"]);
    });
}

/// With another service in the folder: somebody puts an older version of a file back, more than twice in an hour.
#[test]
fn put_back_by_hand_with_a_guest_isnt_undone_for_good() {
    with(&["a.txt"], |root, _, e, _| {
        e.guest(true);
        let p = root.join("a.txt");
        let t = |n: u64| std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + n);
        let put = |text: &str, n: u64| {
            fs::write(&p, text).unwrap();
            fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t(n))
                .unwrap();
        };
        // he tries two versions in turn (git checkout, a restored backup: each has its own date)
        for _ in 0..3 {
            put("the old one", 1);
            e.dirty = None;
            assert!(settle(e));
            put("the new one", 2);
            e.dirty = None;
            assert!(settle(e));
        }
        put("the old one", 1);
        e.dirty = None;
        assert!(settle(e));
        // (if it's taken for the other service's echo, it's at least in the trash)
        let trash = local(&drivedeck_core::core::data_home().join("Trash/files"));
        let is = |t: &Option<Vec<u8>>| t.as_deref() == Some(&b"the old one"[..]);
        assert!(fs::read(&p).unwrap() == b"the old one" || trash.values().any(is));
    });
}

/// Two Nextcloud accounts of DriveDeck's in one folder (`shared::others` allows it): one finds what the other has just
/// taken out of the way.
#[test]
fn another_accounts_half_finished_things_are_left_alone() {
    with(&["a.txt"], |root, _, e, _| {
        let mut d = Disk::new(root);
        d.own = "1a2b3c-".into();
        e.disk = Arc::new(d);
        // (what the other one's `put` and `down` have there for a moment)
        fs::write(root.join(".~dd-777-abcdef.swap"), "its download").unwrap();
        fs::write(root.join(".~dd-778-abcdef.part"), "half of").unwrap();
        e.dirty = None;
        assert!(settle(e));
        let left: Vec<String> = local(root).into_keys().collect();
        assert_eq!(
            left,
            [".~dd-777-abcdef.swap", ".~dd-778-abcdef.part", "a.txt"]
        );
    });
}

fn heard(e: &mut Engine, w: &crate::watch::Watch) {
    std::thread::sleep(Duration::from_millis(5));
    let n = w.wait(Duration::ZERO);
    match n.all {
        true => e.dirty = None,
        false => {
            if let Some(d) = e.dirty.as_mut() {
                d.extend(n.dirs)
            }
        }
    }
}
/// As `run::stay` goes on: only what the watch tells is looked at.
fn goes_on(e: &mut Engine, w: &crate::watch::Watch) {
    for _ in 0..6 {
        heard(e, w);
        e.pass(true, false).unwrap();
    }
}
fn watched(files: &[&str], then: impl FnOnce(&Path, &Made0, &mut Engine, &crate::watch::Watch)) {
    with(files, |root, s, e, _| {
        let w = std::sync::Arc::new(crate::watch::Watch::new(root).unwrap());
        e.watch = Some(w.clone());
        e.dirty = None;
        goes_on(e, &w);
        then(root, s, e, &w);
    });
}

/// "mv site site.old; mv site.new site", as people and programs do.
#[test]
fn a_folder_swapped_for_another_one_is_looked_into() {
    watched(&["site/a.txt", "site/sub/b.txt"], |root, s, e, w| {
        let new = root.with_file_name("site.new");
        fs::create_dir_all(new.join("sub")).unwrap();
        fs::write(new.join("a.txt"), "another text").unwrap();
        fs::write(new.join("sub/c.txt"), "c").unwrap();
        fs::rename(root.join("site"), root.join("site.old")).unwrap();
        fs::rename(&new, root.join("site")).unwrap();
        goes_on(e, w);
        // (and what's edited in it later on)
        fs::write(root.join("site/later.txt"), "later").unwrap();
        goes_on(e, w);
        let on = there(s);
        assert!(
            online(s, "site/a.txt").as_deref() == Some(b"another text")
                && on.contains(&"site/later.txt".to_string()),
            "online: {on:?}, site/a.txt is {:?}",
            online(s, "site/a.txt").map(|t| String::from_utf8(t).unwrap())
        );
    });
}
fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}

/// A folder that was replaced once is found again when it's renamed later (and not deleted and sent anew).
#[test]
fn a_replaced_folder_can_still_be_renamed() {
    with(&["d/a.txt", "b.txt"], |root, s, e, _| {
        fs::rename(root.join("d"), root.with_file_name("old")).unwrap();
        fs::create_dir(root.join("d")).unwrap();
        fs::write(root.join("d/a.txt"), "d/a.txt").unwrap();
        e.dirty = None;
        assert!(settle(e));
        let id = s.on().find("d");
        fs::rename(root.join("d"), root.join("e")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(s.on().find("e"), id);
    });
}

/// As above, and then the second share ends: the first one is still there, and nothing was deleted by anybody.
#[test]
fn when_the_second_share_ends_the_file_is_still_here() {
    let dir = dir_with(&[("Team/Docs/report.txt", "report"), ("Team/other.txt", "o")]);
    let root = dir.join("files");
    let real: &'static Made0 = Box::leak(Box::new(made_up(|_, _| None)));
    let stop = AtomicBool::new(false);
    let on = std::sync::Arc::new(AtomicBool::new(false));
    let on2 = on.clone();
    let mut s = odd(real);
    s.list = Box::new(move |p, l| {
        if p.is_empty() && on2.load(Ordering::Relaxed) {
            let shelf = real.on();
            let mut i = shelf.item(shelf.find("Team/Docs/report.txt").unwrap());
            (i.mount, i.name) = ("shared".into(), "report.txt".into());
            l.items.push(i);
        }
    });
    let mut e = engine(&dir, &s, &stop, &quiet);
    assert!(settle(&mut e));
    for share in [true, false] {
        on.store(share, Ordering::Relaxed);
        let etag = format!("e{}", real.on().stamp());
        real.on().things.get_mut(&TOP_ID).unwrap().etag = etag;
        for _ in 0..3 {
            e.dirty = None;
            let r = e.pass(false, false);
            assert!(r.is_ok(), "{r:?}");
        }
    }
    assert!(
        root.join("Team/Docs/report.txt").exists(),
        "online {} but here only {}",
        show(real.on().files()),
        show(local(&root))
    );
}

/// A team folder is gone from the list as a whole (its app is switched off by an update of the server), without anybody
/// having deleted a file.
#[test]
fn a_mounted_folder_that_vanishes_as_a_whole_is_asked_about() {
    let files: Vec<String> = (0..40)
        .map(|n| format!("Team/f{n}.txt"))
        .chain((0..60).map(|n| format!("own{n}.txt")))
        .collect();
    let files: Vec<&str> = files.iter().map(|s| &s[..]).collect();
    with(&files, |root, s, e, _| {
        let id = s.on().find("Team").unwrap();
        let ids = s.on().below(id);
        for i in ids {
            s.on().things.get_mut(&i).unwrap().mount = "group";
        }
        s.on().touch(id);
        e.dirty = None;
        assert!(settle(e));
        s.on().delete(id);
        let r = e.pass(false, false);
        assert!(
            root.join("Team/f1.txt").exists(),
            "{r:?}: 40 files went to the trash here"
        );
    });
}

/// Moved online into a folder that can't be looked into just now: it's not known to be gone.
#[test]
fn moved_online_into_a_folder_that_may_not_be_read() {
    let dir = dir_with(&[("a/x.txt", "x"), ("b/y.txt", "y")]);
    let root = dir.join("files");
    let (real, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let shut = std::sync::Arc::new(AtomicBool::new(false));
    let shut2 = shut.clone();
    let mut s = odd(&real);
    s.refuse = Box::new(move |what, p| {
        (what == "list" && p == "b" && shut2.load(Ordering::Relaxed))
            .then(|| No::Denied("no".into()))
    });
    let mut e = engine(&dir, &s, &stop, &quiet);
    assert!(settle(&mut e));
    {
        let mut on = real.on();
        let (x, b) = (on.find("a/x.txt").unwrap(), on.find("b").unwrap());
        on.mv(x, b, "x.txt");
    }
    shut.store(true, Ordering::Relaxed);
    let _ = e.pass(false, false);
    assert!(
        root.join("a/x.txt").exists(),
        "gone here, though nobody can say that it's gone there"
    );
}

/// A setting changes while an edit made here waits to be sent: the edit is what the file should be.
#[test]
fn an_edit_that_waits_survives_a_changed_setting() {
    with(&["a.txt"], |root, s, e, _| {
        fs::write(root.join("a.txt"), "my newest text").unwrap();
        e.scope.set_size(1 << 30);
        assert!(settle(e));
        assert_eq!(
            (
                fs::read(root.join("a.txt")).unwrap(),
                online(s, "a.txt").unwrap()
            ),
            (b"my newest text".to_vec(), b"my newest text".to_vec()),
            "here: {}",
            show(local(root))
        );
    });
}

/// Edited with its date and size kept, on a drive without lasting numbers: it isn't seen, and a newer version from
/// online then takes its place. It has to be somewhere afterwards.
#[test]
fn an_unseen_edit_on_an_unsteady_drive_isnt_unlinked() {
    with(&["song1.mp3"], |root, s, e, _| {
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        e.dirty = None;
        assert!(settle(e));
        let p = root.join("song1.mp3");
        let t = fs::metadata(&p).unwrap().modified().unwrap();
        fs::write(&p, "sOnG1.Mp3").unwrap();
        fs::File::options()
            .write(true)
            .open(&p)
            .unwrap()
            .set_modified(t)
            .unwrap();
        e.dirty = None;
        assert!(settle(e));
        let id = s.on().find("song1.mp3").unwrap();
        s.on()
            .write(id, b"from another device".to_vec(), 2_000_000_000, true);
        e.dirty = None;
        assert!(settle(e));
        let all = local(root);
        let bin = local(&drivedeck_core::core::data_home().join("Trash/files"));
        let is = |t: &Option<Vec<u8>>| t.as_deref() == Some(&b"sOnG1.Mp3"[..]);
        assert!(
            all.values().any(is) || bin.values().any(is) || s.on().files().values().any(is),
            "the edit is nowhere any more; here: {}",
            show(all)
        );
    });
}
