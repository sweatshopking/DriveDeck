//! What the tenth round of reading found.
use super::*;
use crate::plan::Place;

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}

/// Another pass, as if enough time had gone by for everything to be tried again.
fn later(e: &mut Engine) {
    e.waits.all_now();
    e.dirty = None;
    e.pass(false, false).unwrap();
}

/// A server on which the next `n` uploads find the file locked.
fn locked(n: usize) -> (Made0, Arc<std::sync::atomic::AtomicUsize>) {
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(n));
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
    (s, n)
}

/// A letter is written on here, and its upload doesn't get through the first time (somebody has it open online, or the
/// connection breaks). Then `online` happens to the file, whose content nobody touches there.
fn edit_that_waits(then: impl FnOnce(&Made0, i64), at: &str) {
    let dir = folder("eleventh");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("letter.txt"), "old").unwrap();
    let (s, n) = locked(0);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::write(root.join("letter.txt"), "a day of work").unwrap();
    n.store(1, Ordering::Relaxed);
    later(&mut e);
    assert_eq!(online(&s, "letter.txt").as_deref(), Some(&b"old"[..]));
    let id = s.on().find("letter.txt").unwrap();
    then(&s, id);
    for _ in 0..4 {
        later(&mut e);
    }
    let (up, here) = (online(&s, at), show(local(&root)));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up.as_deref(), Some(&b"a day of work"[..]), "here: {here}");
}

/// Only its ETag is another one by then (the lock is let go of).
#[test]
fn an_edit_that_waits_and_the_file_online_gets_another_etag() {
    edit_that_waits(
        |s, id| {
            let mut on = s.on();
            let t = on.things[&id].clone();
            on.write(id, t.text.unwrap(), t.mtime, t.hashed);
        },
        "letter.txt",
    );
}

/// Only its name is another one by then.
#[test]
fn an_edit_that_waits_and_the_file_online_gets_another_name() {
    edit_that_waits(
        |s, id| s.on().mv(id, TOP_ID, "Letter to Ann.txt"),
        "Letter to Ann.txt",
    );
}

/// (as it should be, and is, when the upload wasn't tried yet)
#[test]
fn an_edit_that_wasnt_tried_yet_and_another_name_online() {
    with(&["letter.txt"], |root, s, e, _| {
        fs::write(root.join("letter.txt"), "a day of work").unwrap();
        let id = s.on().find("letter.txt").unwrap();
        s.on().mv(id, TOP_ID, "Letter to Ann.txt");
        later(e);
        later(e);
        let up = online(s, "Letter to Ann.txt");
        assert_eq!(up.as_deref(), Some(&b"a day of work"[..]));
    });
}

/// The same edit that waits, and the person asks for a resync, as nothing seems to go on.
#[test]
fn an_edit_that_waits_and_a_resync() {
    let dir = folder("eleventh");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("letter.txt"), "old").unwrap();
    let (s, n) = locked(0);
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::write(root.join("letter.txt"), "a day of work").unwrap();
    n.store(1, Ordering::Relaxed);
    later(&mut e);
    e.resync().unwrap();
    for _ in 0..4 {
        later(&mut e);
    }
    let (up, here) = (online(&s, "letter.txt"), show(local(&root)));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up.as_deref(), Some(&b"a day of work"[..]), "here: {here}");
}

/// The synced folder is a link to one on another drive ("~/Nextcloud" -> "/mnt/big/Nextcloud"), and once the program starts
/// before that drive is there. `run::go` takes the link itself for the folder then.
#[test]
fn a_link_to_a_drive_that_comes_late() {
    let dir = folder("eleventh");
    let (drive, link) = (dir.join("drive"), dir.join("files"));
    fs::create_dir_all(drive.join("Nextcloud")).unwrap();
    std::os::unix::fs::symlink(drive.join("Nextcloud"), &link).unwrap();
    fs::write(link.join("letter.txt"), "old").unwrap();
    fs::write(link.join("trash me.txt"), "x").unwrap();
    fs::write(link.join("other.txt"), "y").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let start = || {
        let mut e = engine(&dir, &s, &stop, &say);
        // (these two lines are those of `run::go`)
        let root = link.clone();
        let root = root.canonicalize().unwrap_or(root);
        e.disk = Arc::new(Disk::new(&root));
        e
    };
    assert!(settle(&mut start()));
    // written on, and deleted, with the program not running
    fs::write(link.join("letter.txt"), "a day of work").unwrap();
    fs::remove_file(link.join("trash me.txt")).unwrap();
    // the drive isn't there yet at the next start
    fs::rename(&drive, dir.join("away")).unwrap();
    assert!(start().pass(false, false).is_err());
    fs::rename(dir.join("away"), &drive).unwrap();
    let mut e = start();
    for _ in 0..4 {
        later(&mut e);
    }
    let (up, here) = (show(s.on().files()), show(local(&link)));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up, "letter.txt=a day of work  other.txt=y", "here: {here}");
}

/// A virtual machine runs: its image is written to every few seconds, so that it's never the same from the start of reading it
/// to the end. It's never sent. Is that said?
fn image(known: bool) {
    let dir = folder("eleventh");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let at = root.join("windows.img");
    let write = |n: u8| {
        use std::os::unix::fs::FileExt;
        let f = fs::File::options().write(true).open(&at).unwrap();
        f.write_at(&[n], 0).unwrap();
    };
    if known {
        fs::write(&at, vec![0; 8 << 20]).unwrap();
    }
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::write(&at, vec![1; 8 << 20]).unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|t| {
        t.spawn(|| {
            let mut n = 0u8;
            while !done.load(Ordering::Relaxed) {
                n = n.wrapping_add(1);
                write(n);
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        // (as `run::once` ends)
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (0..6).for_each(|_| later(&mut e))
        }));
        done.store(true, Ordering::Relaxed);
        r.unwrap();
    });
    e.tell_waiting();
    let up = online(&s, "windows.img").map(|t| t[4]);
    fs::remove_dir_all(dir).unwrap();
    let said = said.lock().unwrap();
    let told = said
        .iter()
        .any(|e| matches!(e, Event::Blocked(p, _) if p == "windows.img"));
    assert!(
        told || up == Some(1),
        "online {up:?}, and nothing is said of it"
    );
}
#[test]
fn a_known_image_thats_written_to_all_the_time_is_told_of() {
    image(true);
}
#[test]
fn a_new_image_thats_written_to_all_the_time_is_told_of() {
    image(false);
}

/// The server never takes one of the files. All others sync. What changes from then on is still noted, for going back in time.
#[test]
fn what_changes_is_noted_though_one_file_never_gets_through() {
    let dir = folder("eleventh");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("virus.exe"), "x").unwrap();
    let real = made_up(|_, _| None);
    struct No1<'a>(&'a Made0);
    impl Server for No1<'_> {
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
            match up.path {
                "virus.exe" => Err(No::Refused(415, "a virus".into())),
                _ => self.0.put(up),
            }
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
    let s = No1(&real);
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    for _ in 0..4 {
        later(&mut e);
    }
    for n in 0..5 {
        fs::write(root.join("a.txt"), format!("version {n}")).unwrap();
        later(&mut e);
        assert_eq!(online(&real, "a.txt"), Some(format!("version {n}").into()));
    }
    let n = e.history.as_ref().unwrap().since(0).unwrap().len();
    fs::remove_dir_all(dir).unwrap();
    assert!(
        n >= 5,
        "{n} of 5 edits are in the record of what changed when"
    );
}

/// A folder is unticked. A new file is made after that, and once it's online it's deleted again right away.
#[test]
fn a_new_file_deleted_after_a_folder_was_unticked_stays_deleted() {
    with(
        &["Docs/a.txt", "Movies/b.txt", "Movies/c.txt"],
        |root, s, e, _| {
            // (they came last)
            fs::write(root.join("Movies/d.txt"), "d").unwrap();
            later(e);
            later(e);
            e.scope.set_list(&["/*".into(), "!/Movies/*".into()]);
            for _ in 0..3 {
                later(e);
            }
            fs::write(root.join("Docs/export.pdf"), "x").unwrap();
            later(e);
            assert!(there(s).contains(&"Docs/export.pdf".to_string()));
            fs::remove_file(root.join("Docs/export.pdf")).unwrap();
            for _ in 0..4 {
                later(e);
            }
            assert!(
                !root.join("Docs/export.pdf").exists()
                    && !there(s).contains(&"Docs/export.pdf".into()),
                "it's back: {}",
                show(local(root))
            );
        },
    );
}

/// Two files with long names (80 Japanese letters are 240 bytes, and 255 is the most here) change names online.
#[test]
fn two_long_names_that_are_swapped_online() {
    let [a, b] = ["あ", "い"].map(|x| format!("{}.txt", x.repeat(80)));
    with(&[&a, &b], |root, s, e, said| {
        let x = s.on().find(&a).unwrap();
        let y = s.on().find(&b).unwrap();
        s.on().mv(x, TOP_ID, "between");
        s.on().mv(y, TOP_ID, &a);
        s.on().mv(x, TOP_ID, &b);
        for _ in 0..5 {
            later(e);
        }
        let text = |n: &String| fs::read_to_string(root.join(n)).unwrap();
        let said = said.lock().unwrap();
        let said: Vec<_> = said
            .iter()
            .filter(|e| matches!(e, Event::Blocked(..)))
            .collect();
        assert_eq!((text(&a), text(&b)), (b.clone(), a.clone()), "{said:?}");
    });
}

/// A file whose name is a long sentence with a dot near its start, changed on both sides. There's no room for the copy's name.
#[test]
fn both_changed_with_a_long_name_and_a_dot_at_its_start() {
    let name = format!("1. {}", "word ".repeat(49).trim_end());
    with(&[&name, "other.txt"], |root, s, e, said| {
        assert!(name.len() <= 255);
        fs::write(root.join(&name), "a day of work, only here").unwrap();
        let id = s.on().find(&name).unwrap();
        s.on().write(id, b"theirs".to_vec(), 5, true);
        for _ in 0..4 {
            e.waits.all_now();
            e.dirty = None;
            let _ = e.pass(false, false);
        }
        // and does the rest still sync?
        fs::write(root.join("other.txt"), "changed").unwrap();
        for _ in 0..3 {
            e.dirty = None;
            let _ = e.pass(false, false);
        }
        let mine: Vec<String> = local(root)
            .into_iter()
            .filter(|f| f.1.as_deref() == Some(&b"a day of work, only here"[..]))
            .map(|f| f.0)
            .collect();
        let other = online(s, "other.txt").unwrap();
        let said = said.lock().unwrap();
        let said: Vec<_> = said
            .iter()
            .filter(|e| matches!(e, Event::Trouble(t) if t.contains("Unable")))
            .collect();
        assert!(
            mine.iter().any(|n| !n.starts_with('.')) && other == b"changed",
            "the edit is in {mine:?}, other.txt online is {:?}, said {said:?}",
            String::from_utf8_lossy(&other)
        );
    });
}

/// A folder that somebody shared, read-only at first. (Nextcloud makes the ETag of the folder around a share from the share's
/// own and its rights. That of the share itself stays, as nothing in it changed.)
struct Rights<'a>(&'a Made0, AtomicBool, bool);
impl Rights<'_> {
    fn can(&self, path: &str, i: Item) -> Item {
        let mut can = Can::ALL;
        if path.starts_with("Team") && !self.1.load(Ordering::Relaxed) {
            let own = path == "Team";
            can = Can {
                delete: own,
                rename: own,
                write: false,
                add: false,
            };
        }
        if path.starts_with("Team/") && self.2 {
            can.delete = false;
        }
        let mount = if path.starts_with("Team") {
            "shared"
        } else {
            ""
        };
        Item {
            can,
            mount: mount.into(),
            ..i
        }
    }
}
impl Server for Rights<'_> {
    fn about(&self) -> Got<About> {
        self.0.about()
    }
    fn look(&self, p: &str) -> Got<Item> {
        Ok(self.can(p, self.0.look(p)?))
    }
    fn list(&self, p: &str) -> Got<Listing> {
        let l = self.0.list(p)?;
        let items = l.items.into_iter();
        let items = items.map(|i| self.can(&join(p, &i.name), i)).collect();
        Ok(Listing {
            me: self.can(p, l.me),
            items,
        })
    }
    fn get(&self, p: &str, e: &str, f: u64, t: &mut dyn Write, x: Far) -> Got<()> {
        self.0.get(p, e, f, t, x)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        if up.path.starts_with("Team") && !self.1.load(Ordering::Relaxed) {
            return Err(No::Denied("read-only".into()));
        }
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

/// Something is done in the read-only share, which can't go up. Then its owner lets this person write there.
fn rights_are_given(what: &str) {
    let dir = folder("eleventh");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let real = made_up(|_, _| None);
    let team = real.on().add(TOP_ID, "Team", None, 0, false);
    real.on()
        .add(team, "plan.txt", Some(b"old".to_vec()), 5, true);
    let sub = real.on().add(team, "2026", None, 0, false);
    real.on().add(sub, "x.txt", Some(b"x".to_vec()), 5, true);
    let s = Rights(&real, AtomicBool::new(false), false);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::write(root.join(what), "mine").unwrap();
    later(&mut e);
    later(&mut e);
    assert_ne!(online(&real, what).as_deref(), Some(&b"mine"[..]));
    s.1.store(true, Ordering::Relaxed);
    let etag = format!("e{}", real.on().stamp());
    real.on().things.get_mut(&TOP_ID).unwrap().etag = etag;
    for _ in 0..5 {
        later(&mut e);
    }
    let up = online(&real, what);
    fs::remove_dir_all(dir).unwrap();
    let said = said.lock().unwrap();
    let said: Vec<_> = said
        .iter()
        .filter(|e| matches!(e, Event::Blocked(..)))
        .collect();
    assert_eq!(up.as_deref(), Some(&b"mine"[..]), "{said:?}");
}
#[test]
fn an_edit_in_a_share_that_may_be_written_to_by_now() {
    rights_are_given("Team/plan.txt");
}
#[test]
fn a_new_file_in_a_share_that_may_be_written_to_by_now() {
    rights_are_given("Team/new.txt");
}
#[test]
fn a_new_file_deeper_in_a_share_that_may_be_written_to_by_now() {
    rights_are_given("Team/2026/new.txt");
}

/// The person said yes to one large delete (--force). What comes later isn't covered by that, even in the same run.
#[test]
fn a_yes_to_one_delete_isnt_one_for_files_that_came_later() {
    let all: Vec<String> = (0..60).map(|n| format!("old {n}")).collect();
    with(&["first.txt"], |root, s, e, _| {
        for n in &all {
            fs::write(root.join(n), "old").unwrap();
        }
        later(e);
        for n in &all {
            fs::remove_file(root.join(n)).unwrap();
        }
        e.agreed.clear();
        e.deleted = Default::default();
        e.dirty = None;
        assert!(matches!(e.pass(!e.has_deleted(), false), Ok(End::Done(_))));
        assert_eq!(there(s).len(), 1);
        for n in 0..60 {
            fs::write(root.join(format!("new {n}")), "new").unwrap();
        }
        later(e);
        assert_eq!(there(s).len(), 61);
        // (they weren't deleted by the person: some program, or a drive)
        for n in 0..60 {
            fs::remove_file(root.join(format!("new {n}"))).unwrap();
        }
        e.dirty = None;
        // (as `run::once` goes on)
        let r = e.pass(!e.has_deleted(), false);
        let up = there(s).len();
        assert!(matches!(r, Ok(End::TooMany(..))), "{r:?}, online {up}");
    });
}

/// A folder online can't be made here (its name is too long for this drive, or has a ":" on a stick), with a file in it. That's
/// said once. Is a sync said to start and to be done each half a minute from then on?
#[test]
fn a_folder_that_cant_be_here_doesnt_start_a_sync_each_time() {
    with(&["a.txt"], |root, s, e, said| {
        let d = s.on().add(TOP_ID, &"あ".repeat(90), None, 0, false);
        s.on().add(d, "b.txt", Some(b"b".to_vec()), 5, true);
        for _ in 0..3 {
            e.pass(false, false).unwrap();
        }
        said.lock().unwrap().clear();
        for _ in 0..10 {
            e.pass(false, false).unwrap();
        }
        let said = said.lock().unwrap();
        let n = said.iter().filter(|e| **e == Event::Starting).count();
        let here = show(local(root));
        assert!(n < 3, "a sync started {n} times in ten passes, here {here}");
    });
}

/// The same the other way round: the server doesn't take a new folder.
#[test]
fn a_folder_that_the_server_refuses_doesnt_start_a_sync_each_time() {
    let dir = folder("eleventh");
    let root = dir.join("files");
    fs::create_dir_all(root.join("new")).unwrap();
    fs::write(root.join("new/a.txt"), "a").unwrap();
    let s = made_up(|before, what| {
        (before && what == "make_dir").then(|| No::Refused(400, "no".into()))
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    for _ in 0..3 {
        e.pass(false, false).unwrap();
    }
    said.lock().unwrap().clear();
    for _ in 0..10 {
        e.pass(false, false).unwrap();
    }
    let said = said.lock().unwrap();
    let n = said.iter().filter(|e| **e == Event::Starting).count();
    fs::remove_dir_all(dir).unwrap();
    assert!(n < 3, "a sync started {n} times in ten passes");
}

/// A drive that ignores capital letters goes letter by letter: a Greek word in capitals, and the same in small letters with the
/// other s at its end, are one name for it. (Without such a drive: `gcc -shared -fPIC -o case.so eleventh_case.c`, and the
/// built test program is started with LD_PRELOAD=case.so.)
fn capitals(from: &str, to: &str, how: &str) {
    with(&[from, "c.txt"], |root, s, e, said| {
        if !root.join(to).exists() {
            return println!("this drive tells {from} from {to}: not tried");
        }
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        e.set.rules.one_case = true;
        later(e);
        let id = s.on().find(from).unwrap();
        match how {
            "renamed online" => s.on().mv(id, TOP_ID, to),
            "renamed here" => {
                fs::rename(root.join(from), root.join("x")).unwrap();
                fs::rename(root.join("x"), root.join(to)).unwrap();
            }
            _ => {
                let text = Some(b"another one".to_vec());
                s.on().add(TOP_ID, to, text, 5, true);
            }
        }
        said.lock().unwrap().clear();
        for _ in 0..5 {
            later(e);
        }
        let (here, up) = (show(local(root)), show(s.on().files()));
        println!(
            "{how}: here {here}\n  online {up}\n  still at it: {}",
            e.began
        );
        let said = said.lock().unwrap();
        if how == "both online" {
            let same = |e: &Event| matches!(e, Event::Blocked(_, Block::SameName));
            let fine = there(s).len() == 3 && said.iter().any(same);
            assert!(fine, "here {here}, online {up}");
        } else {
            assert_eq!(there(s), ["c.txt", to], "here {here}");
            let fine = local(root).contains_key(to) && !e.began;
            assert!(fine, "here {here}");
        }
    });
}
const GREEK: [&str; 2] = ["ΦΟΡΟΣ.pdf", "φορος.pdf"];
#[test]
fn greek_renamed_online() {
    capitals(GREEK[0], GREEK[1], "renamed online");
}
#[test]
fn greek_renamed_here() {
    capitals(GREEK[0], GREEK[1], "renamed here");
}
#[test]
fn greek_both_online() {
    capitals(GREEK[0], GREEK[1], "both online");
}
/// (the same with letters that everybody has)
#[test]
fn latin_as_greek() {
    for how in ["renamed online", "renamed here", "both online"] {
        capitals("FOROS.pdf", "foros.pdf", how);
    }
}

/// A share in which this person may edit, but not delete. An edit waits (the file is locked), and then the file is deleted here.
/// It can't be deleted online, so it comes back.
#[test]
fn an_edit_that_waits_and_is_deleted_where_nothing_may_be_deleted() {
    let dir = folder("eleventh");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let (real, n) = locked(0);
    let team = real.on().add(TOP_ID, "Team", None, 0, false);
    for name in ["plan.txt", "other.txt"] {
        let text = Some(b"old".to_vec());
        real.on().add(team, name, text, 5, true);
    }
    let s = Rights(&real, AtomicBool::new(true), true);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::write(root.join("Team/plan.txt"), "a day of work").unwrap();
    n.store(1, Ordering::Relaxed);
    later(&mut e);
    fs::remove_file(root.join("Team/plan.txt")).unwrap();
    for _ in 0..6 {
        later(&mut e);
    }
    let here = show(local(&root));
    fs::remove_dir_all(dir).unwrap();
    let said = said.lock().unwrap();
    let said: Vec<_> = said
        .iter()
        .filter(|e| matches!(e, Event::Blocked(..)))
        .collect();
    assert_eq!(
        here, "Team=(dir)  Team/other.txt=old  Team/plan.txt=old",
        "{said:?}"
    );
}

/// Six edits wait for their turn, and the connection breaks at the first of them. Before it's back, somebody gives one of the
/// others, which wasn't even tried, another name online.
#[test]
fn an_edit_that_only_stood_in_line_and_another_name_online() {
    let dir = folder("eleventh");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let off = Arc::new(AtomicBool::new(false));
    let off2 = off.clone();
    let s = made_up(move |before, what| {
        let hit = before && off2.load(Ordering::Relaxed) && matches!(what, "put" | "look");
        hit.then(|| No::Offline("no network".into()))
    });
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    for n in 0..6 {
        fs::write(root.join(format!("{n}.txt")), "old").unwrap();
    }
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    e.set.threads = 1;
    for n in 0..6 {
        fs::write(root.join(format!("{n}.txt")), "a day of work").unwrap();
    }
    e.dirty = None;
    // (it breaks after both sides were looked at)
    s.on().touch(TOP_ID);
    e.store.set_about("top", "").unwrap();
    off.store(true, Ordering::Relaxed);
    assert!(e.pass(false, false).is_err());
    off.store(false, Ordering::Relaxed);
    let id = s.on().find("5.txt").unwrap();
    s.on().mv(id, TOP_ID, "five.txt");
    let mut e = engine(&dir, &s, &stop, &say);
    for _ in 0..4 {
        later(&mut e);
    }
    let (up, here) = (online(&s, "five.txt"), show(local(&root)));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up.as_deref(), Some(&b"a day of work"[..]), "here: {here}");
}

/// The server is set up anew: numbers come again for other files, so what changed when before that says nothing any more.
#[test]
fn a_server_set_up_anew_and_what_changed_when() {
    with(&["a.txt", "b.txt"], |root, s, e, _| {
        fs::write(root.join("a.txt"), "again").unwrap();
        later(e);
        assert!(!e.history.as_ref().unwrap().since(0).unwrap().is_empty());
        s.on().anew();
        s.about.lock().unwrap().instance = "oc2".into();
        e.about = None;
        later(e);
        later(e);
        assert!(e.history.as_ref().unwrap().since(0).unwrap().is_empty());
        assert_eq!(show(s.on().files()), "a.txt=again  b.txt=b.txt");
        assert_eq!(show(local(root)), "a.txt=again  b.txt=b.txt");
    });
}

/// Two folders that go into each other, as far as anybody can see: the one inside couldn't be looked at.
#[test]
fn folders_that_seem_to_be_inside_each_other() {
    let mut f = crate::plan::Forest::new();
    let place = |parent, name: &str| Place {
        parent,
        name: name.into(),
    };
    let new = |f: &mut crate::plan::Forest| {
        f.nodes.push(crate::plan::Forest::new().nodes[0].clone());
        f.nodes.len() - 1
    };
    let ids: Vec<Id> = (0..3).map(|_| new(&mut f)).collect();
    f.nodes[ids[0]].base = Some(place(ROOT, "a"));
    f.nodes[ids[1]].base = Some(place(ids[0], "b"));
    f.nodes[ids[2]].base = Some(place(ids[1], "c"));
    let into = Seen::At {
        place: place(ids[1], "a"),
        changed: false,
    };
    (f.nodes[ids[0]].there, f.nodes[ids[1]].there) = (into, Seen::Unknown);
    assert_eq!(f.path(Side::There, ids[2]), None);
    assert!(f.untie(Side::There) && !f.untie(Side::There));
    assert_eq!(f.path(Side::There, ids[2]).as_deref(), Some("a/b/c"));
    assert!(!f.untie(Side::Here));
}
