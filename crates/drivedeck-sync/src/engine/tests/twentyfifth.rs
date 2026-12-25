//! What a look at the newest fixes tried to break.
use super::*;
use crate::scope::PART;
use std::fs::File;

type Said = Mutex<Vec<Event>>;

/// What the made-up server does besides: a storage "S" that's connected to it, and away for now; names written with two letters;
/// a file that's locked.
struct Odd {
    real: Made0,
    away: AtomicBool,
    locked: AtomicBool,
}
impl Odd {
    fn new() -> Self {
        Odd {
            real: made_up(|_, _| None),
            away: AtomicBool::new(false),
            locked: AtomicBool::new(false),
        }
    }
    fn dress(&self, p: &str, i: Item) -> Item {
        let s = p == "S" || p.starts_with("S/");
        let away = p == "S" && self.away.load(Ordering::Relaxed);
        Item {
            away,
            mount: if s { "external".into() } else { i.mount },
            etag: if away { String::new() } else { i.etag },
            ..i
        }
    }
    fn there(&self, p: &str) -> Got<()> {
        match self.away.load(Ordering::Relaxed) && (p == "S" || p.starts_with("S/")) {
            true => Err(No::Busy(None, "the storage is away".into())),
            false => Ok(()),
        }
    }
}
impl Server for Odd {
    fn about(&self) -> Got<About> {
        self.real.about()
    }
    fn look(&self, p: &str) -> Got<Item> {
        self.there(p)?;
        Ok(self.dress(p, self.real.look(p)?))
    }
    fn list(&self, p: &str) -> Got<Listing> {
        self.there(p)?;
        let l = self.real.list(p)?;
        let items = l.items.into_iter();
        let items = items.map(|i| self.dress(&join(p, &i.name), i)).collect();
        let me = self.dress(p, l.me);
        Ok(Listing { me, items })
    }
    fn get(&self, p: &str, e: &str, f: u64, t: &mut dyn Write, x: Far) -> Got<()> {
        self.there(p)?;
        self.real.get(p, e, f, t, x)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.there(up.path)?;
        if self.locked.load(Ordering::Relaxed) {
            return Err(No::Locked);
        }
        self.real.put(up)
    }
    fn make_dir(&self, p: &str) -> Got<Made> {
        self.there(p)?;
        self.real.make_dir(p)
    }
    fn rename(&self, a: &str, b: &str, e: Option<&str>) -> Got<()> {
        self.there(a)?;
        self.real.rename(a, b, e)
    }
    fn delete(&self, p: &str, e: Option<&str>) -> Got<()> {
        self.there(p)?;
        self.real.delete(p, e)
    }
}

/// (without what only tests are told)
fn lines(said: &Said) -> Vec<String> {
    let all = said.lock().unwrap();
    let all = all.iter().flat_map(crate::lines::line);
    all.filter(|l| !l.starts_with('[')).collect()
}

/// What the app has on its list then (see `track_blocked` in its core)
fn listed(said: &Said) -> Vec<String> {
    let mut l: Vec<String> = Vec::new();
    for e in said.lock().unwrap().iter() {
        match e {
            Event::Blocked(p, _) => l.push(p.clone()),
            Event::Moved(_, a, b) => l.retain(|p| p != a && p != b),
            Event::MakingDir(Side::There, p)
            | Event::Settled(p)
            | Event::Uploaded { path: p, .. }
            | Event::Downloaded(p)
            | Event::Deleted(_, p) => l.retain(|x| x != p),
            _ => {}
        }
    }
    l
}

fn rules(e: &mut Engine, r: &[&str]) {
    e.scope
        .set_list(&r.iter().map(|r| r.to_string()).collect::<Vec<_>>());
}

fn setting(f: impl FnOnce(&Path, &Odd, &dyn Fn() -> Engine<'static>, &Said)) {
    let dir = folder("r25");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    // (they live as long as the test program: so an engine can be started anew at any time)
    let s: &'static Odd = Box::leak(Box::new(Odd::new()));
    let said: &'static Said = Box::leak(Box::default());
    let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let say: &'static (dyn Fn(Event) + Sync) =
        Box::leak(Box::new(|e: Event| said.lock().unwrap().push(e)));
    let d = dir.clone();
    let start = move || engine(&d, s, stop, say);
    f(&root, s, &start, said);
    let _ = fs::remove_dir_all(dir);
}

fn passes(e: &mut Engine, n: usize) {
    for _ in 0..n {
        e.waits.all_now();
        e.dirty = None;
        e.pass(false, false).unwrap();
    }
}

// ---------------------------------------------------------------- "leaves the list of files that aren't synced"

/// Something online has a name written in two letters (a Mac's disk, connected to the server). It never comes here: that has to
/// stay on the list, as it isn't gone.
#[test]
fn what_is_only_online_and_cant_come_stays_on_the_list() {
    setting(|_, s, start, said| {
        s.real
            .on()
            .add(TOP_ID, "cafe\u{301}.txt", Some(b"c".to_vec()), 5, true);
        let mut e = start();
        for n in 0..3 {
            // (anything at all happens online)
            s.real
                .on()
                .add(TOP_ID, &format!("n{n}"), Some(b"n".to_vec()), 5, true);
            passes(&mut e, 1);
        }
        assert_eq!(listed(said), ["cafe\u{301}.txt"], "{:#?}", lines(said));
    });
}

/// Thousands of files wait to come here (the drive is full, say). How long does a pass take that has nothing to do?
#[test]
fn thousands_that_wait_dont_take_for_ever() {
    setting(|root, s, start, said| {
        let d = s.real.on().add(TOP_ID, "d", None, 0, false);
        fs::create_dir(root.join("d")).unwrap();
        let many = 3000;
        for n in 0..many {
            fs::write(root.join(format!("d/h{n}")), "h").unwrap();
        }
        let mut e = start();
        passes(&mut e, 2);
        for n in 0..many {
            let id = s.real.on().stamp();
            let etag = format!("e{id}");
            let t = Thing {
                parent: d,
                name: format!("w{n}"),
                text: Some(b"w".to_vec()),
                etag,
                mtime: 5,
                hashed: true,
                mount: "",
                made: 0,
                came: 0,
            };
            s.real.on().things.insert(id, t);
        }
        s.real.on().touch(d);
        e.set.reserve = u64::MAX / 2;
        passes(&mut e, 2);
        let before = Instant::now();
        let p = e.load(About::default(), false).unwrap();
        drop(p);
        let load = before.elapsed();
        let before = Instant::now();
        passes(&mut e, 1);
        let with = before.elapsed();
        let n = std::mem::take(&mut e.said).len();
        let before = Instant::now();
        assert!(e.pass(false, false).is_ok());
        let without = before.elapsed();
        let told = lines(said).len();
        println!("{n} told of, {told} lines, load {load:?}, a pass {with:?}, without {without:?}");
        assert!(with < Duration::from_secs(3), "{with:?}");
    });
}

// ---------------------------------------------------------------- "can't be read"

/// A folder that may not be read stays on the list, also when only something beside it changes. And it isn't told of again and
/// again.
#[test]
fn a_folder_that_may_not_be_read_stays_on_the_list() {
    setting(|root, _, start, said| {
        use std::os::unix::fs::PermissionsExt;
        let may = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        may(root, 0o777);
        fs::create_dir(root.join("db")).unwrap();
        fs::write(root.join("db/data"), "x").unwrap();
        may(&root.join("db"), 0o700);
        let mut e = start();
        // SAFETY: only for this thread, which nobody uses after this test. (Without it root may read anything)
        unsafe { libc::setfsuid(65534) };
        passes(&mut e, 3);
        let first = listed(said);
        // (somebody saves a file beside it: only that folder is looked at)
        fs::write(root.join("a.txt"), "a").unwrap();
        e.dirty = Some(HashSet::from([PathBuf::new()]));
        println!("dirty {:?} unfinished {:?}", e.dirty, e.unfinished);
        let _ = e.pass(false, false);
        println!("dirty {:?} {:#?}", e.dirty, lines(said));
        let then = listed(said);
        // SAFETY: as above
        unsafe { libc::setfsuid(0) };
        assert_eq!(first, ["db"], "{:#?}", lines(said));
        assert_eq!(then, ["db"], "{:#?}", lines(said));
    });
}

/// The same with one that did sync, until its rights were changed.
#[test]
fn a_folder_that_may_not_be_read_any_more_stays_on_the_list() {
    setting(|root, s, start, said| {
        use std::os::unix::fs::PermissionsExt;
        let may = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        may(root, 0o777);
        fs::create_dir(root.join("db")).unwrap();
        fs::write(root.join("db/data"), "x").unwrap();
        let mut e = start();
        passes(&mut e, 3);
        assert_eq!(show(s.real.on().files()), "db=(dir)  db/data=x");
        may(&root.join("db"), 0o700);
        // SAFETY: only for this thread, which nobody uses after this test. (Without it root may read anything)
        unsafe { libc::setfsuid(65534) };
        passes(&mut e, 3);
        let first = listed(said);
        // (somebody saves a file beside it: only that folder is looked at)
        fs::write(root.join("a.txt"), "a").unwrap();
        e.dirty = Some(HashSet::from([PathBuf::new()]));
        println!("dirty {:?} unfinished {:?}", e.dirty, e.unfinished);
        let _ = e.pass(false, false);
        println!("dirty {:?} {:#?}", e.dirty, lines(said));
        let then = listed(said);
        // SAFETY: as above
        unsafe { libc::setfsuid(0) };
        assert_eq!(first, ["db"], "{:#?}", lines(said));
        assert_eq!(then, ["db"], "{:#?}", lines(said));
    });
}

/// The same, looked at in full each time (once an hour, or as often as it can't watch): each time two lines.
#[test]
fn a_folder_that_may_not_be_read_is_told_of_once() {
    setting(|root, _, start, said| {
        use std::os::unix::fs::PermissionsExt;
        let may = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        may(root, 0o777);
        fs::create_dir(root.join("db")).unwrap();
        may(&root.join("db"), 0o700);
        let mut e = start();
        // SAFETY: as above
        unsafe { libc::setfsuid(65534) };
        passes(&mut e, 10);
        // SAFETY: as above
        unsafe { libc::setfsuid(0) };
        let n = lines(said).iter().filter(|l| l.ends_with("db")).count();
        assert!(n <= 3, "{n} lines: {:#?}", lines(said));
    });
}

fn sh(c: &str) {
    let r = std::process::Command::new("sh").args(["-c", c]).status();
    assert!(r.unwrap().success(), "{c}");
}

/// A drive that's mounted in the folder crashes and is mounted again. When does what was written on it meanwhile sync?
#[test]
#[ignore = "needs root and ntfs-3g"]
fn a_mount_that_crashed_and_is_back() {
    setting(|root, s, start, said| {
        let (at, img) = (root.join("Vault"), root.with_file_name("img"));
        fs::create_dir(&at).unwrap();
        fs::write(root.join("a.txt"), "a").unwrap();
        let (v, img) = (at.display(), img.display());
        let mount = format!("ntfs-3g {img} {v}");
        sh(&format!(
            "truncate -s 16M {img} && mkfs.ntfs -F -q {img} >/dev/null 2>&1 && {mount}"
        ));
        fs::write(at.join("in.txt"), "in").unwrap();
        fs::create_dir(at.join("sub")).unwrap();
        fs::write(at.join("sub/deep.txt"), "deep").unwrap();
        let mut e = start();
        e.watch = Some(Arc::new(crate::watch::Watch::new(root).unwrap()));
        passes(&mut e, 3);
        let up = s.real.on().files();
        assert!(up.contains_key("Vault/sub/deep.txt"), "{}", show(up));
        sh(&format!("pkill -9 -f 'ntfs-[3]g {img}'"));
        std::thread::sleep(Duration::from_millis(300));
        let hear = |e: &mut Engine| {
            let news = e.watch.clone().unwrap().wait(Duration::from_millis(50));
            println!("news {news:?}");
            e.heard(news);
            e.waits.all_now();
            println!("{:?} dirty {:?}", e.pass(false, false), e.dirty);
        };
        e.dirty = None;
        for _ in 0..4 {
            hear(&mut e);
        }
        println!("crashed: {:?}", listed(said));
        let crashed = listed(said);
        sh(&format!("umount -l {v} && {mount}"));
        fs::write(at.join("sub/deep.txt"), "edited").unwrap();
        fs::write(at.join("new.txt"), "new").unwrap();
        fs::remove_file(at.join("in.txt")).unwrap();
        for _ in 0..6 {
            hear(&mut e);
        }
        let soon = show(s.real.on().files());
        let list = listed(said);
        passes(&mut e, 4);
        let up = show(s.real.on().files());
        let list2 = listed(said);
        sh(&format!("umount -l {v}"));
        println!("soon {soon}\nlist {list:?}\nlater {up}\nlist {list2:?}");
        assert_eq!(crashed, ["Vault"]);
        assert!(up.contains("deep.txt=edited") && up.contains("new.txt=new"));
        assert!(!up.contains("in.txt"));
        assert!(list2.is_empty());
        println!("{:#?}", lines(said));
        assert!(soon.contains("deep.txt=edited"), "only an hour later");
    });
}

/// It crashed while this program was off, or it's a new one: nothing of it is known. What's deleted beside it is deleted online.
#[test]
#[ignore = "needs root and ntfs-3g"]
fn a_new_mount_that_crashed_holds_nothing_back() {
    setting(|root, s, start, said| {
        let (at, img) = (root.join("Vault"), root.with_file_name("img"));
        fs::write(root.join("a.txt"), "a").unwrap();
        fs::write(root.join("b.txt"), "b").unwrap();
        let mut e = start();
        passes(&mut e, 2);
        fs::create_dir(&at).unwrap();
        // (and somebody has a folder with that name online)
        let v = s.real.on().add(TOP_ID, "Vault", None, 0, false);
        s.real.on().add(v, "o.txt", Some(b"o".to_vec()), 5, true);
        let (v, img) = (at.display(), img.display());
        sh(&format!(
            "truncate -s 16M {img} && mkfs.ntfs -F -q {img} >/dev/null 2>&1 && ntfs-3g {img} {v}"
        ));
        sh(&format!("pkill -9 -f 'ntfs-[3]g {img}'"));
        std::thread::sleep(Duration::from_millis(300));
        fs::remove_file(root.join("a.txt")).unwrap();
        let mut r = Vec::new();
        for _ in 0..8 {
            e.dirty = None;
            e.waits.all_now();
            r.push(e.pass(false, false));
        }
        let up = show(s.real.on().files());
        sh(&format!("umount -l {v}"));
        println!("{r:?}\n{:#?}\n{:?}", lines(said), listed(said));
        assert_eq!(up, "Vault=(dir)  Vault/o.txt=o  b.txt=b");
        passes(&mut e, 4);
        let here = show(local(root));
        assert_eq!(here, "Vault=(dir)  Vault/o.txt=o  b.txt=b");
        assert_eq!(listed(said), [""; 0]);
    });
}

// ---------------------------------------------------------------- "a storage that the server can't reach"

fn in_a_storage(f: impl FnOnce(&Path, &Odd, &mut Engine, &Said)) {
    setting(|root, s, start, said| {
        fs::create_dir(root.join("S")).unwrap();
        fs::write(root.join("S/a.txt"), "a").unwrap();
        fs::write(root.join("S/b.txt"), "b").unwrap();
        let mut e = start();
        rules(&mut e, &["/*", "/S"]);
        // (the server has the storage first)
        s.real.on().add(TOP_ID, "S", None, 0, false);
        passes(&mut e, 4);
        assert!(s.real.on().files().contains_key("S/a.txt"));
        said.lock().unwrap().clear();
        s.away.store(true, Ordering::Relaxed);
        s.real.on().touch(TOP_ID);
        f(root, s, &mut e, said);
    });
}

/// The person takes back the edit, and the storage is there again: both sides are the same. The list has to say so.
#[test]
fn an_edit_in_a_storage_thats_away_and_is_taken_back() {
    in_a_storage(|root, s, e, said| {
        fs::write(root.join("S/a.txt"), "edited").unwrap();
        passes(e, 3);
        assert_eq!(listed(said), ["S/a.txt"]);
        fs::write(root.join("S/a.txt"), "a").unwrap();
        passes(e, 2);
        s.away.store(false, Ordering::Relaxed);
        s.real.on().touch(TOP_ID);
        passes(e, 4);
        assert_eq!(show(local(root)), show(s.real.on().files()));
        assert_eq!(listed(said), [""; 0], "{:#?}", lines(said));
    });
}

/// The same edit is made on both sides (another computer, or another service in the folder).
#[test]
fn an_edit_in_a_storage_thats_away_that_was_made_there_too() {
    in_a_storage(|root, s, e, said| {
        fs::write(root.join("S/a.txt"), "edited").unwrap();
        fs::write(root.join("S/n.txt"), "new").unwrap();
        passes(e, 3);
        let id = s.real.on().find("S/a.txt").unwrap();
        s.real.on().write(id, b"edited".to_vec(), 9, true);
        let id = s.real.on().find("S").unwrap();
        s.real.on().add(id, "n.txt", Some(b"new".to_vec()), 9, true);
        s.away.store(false, Ordering::Relaxed);
        passes(e, 4);
        assert_eq!(show(local(root)), show(s.real.on().files()));
        assert_eq!(listed(said), [""; 0], "{:#?}", lines(said));
    });
}

/// A date was changed, and nothing in it. A name was changed, and back.
#[test]
fn a_name_in_a_storage_thats_away_changed_and_back() {
    in_a_storage(|root, s, e, said| {
        fs::rename(root.join("S/a.txt"), root.join("S/c.txt")).unwrap();
        passes(e, 3);
        println!("{:?}", listed(said));
        fs::rename(root.join("S/c.txt"), root.join("S/a.txt")).unwrap();
        passes(e, 2);
        s.away.store(false, Ordering::Relaxed);
        s.real.on().touch(TOP_ID);
        passes(e, 4);
        assert_eq!(show(local(root)), show(s.real.on().files()));
        assert_eq!(listed(said), [""; 0], "{:#?}", lines(said));
    });
}

/// As above, but with a file that's locked online: was that so before the newest fixes, too?
#[test]
fn an_edit_of_a_locked_file_that_is_taken_back() {
    setting(|root, s, start, said| {
        fs::write(root.join("a.txt"), "a").unwrap();
        let mut e = start();
        passes(&mut e, 2);
        s.locked.store(true, Ordering::Relaxed);
        fs::write(root.join("a.txt"), "edited").unwrap();
        passes(&mut e, 2);
        assert_eq!(listed(said), ["a.txt"]);
        fs::write(root.join("a.txt"), "a").unwrap();
        s.locked.store(false, Ordering::Relaxed);
        passes(&mut e, 3);
        assert_eq!(show(local(root)), show(s.real.on().files()));
        assert_eq!(listed(said), [""; 0], "{:#?}", lines(said));
    });
}

/// It's away for long: what's edited only later is told of as well, and all of it goes up when it's back. Then it's away once
/// more, and told of once more.
#[test]
fn edits_one_after_another_in_a_storage_thats_away() {
    in_a_storage(|root, s, e, said| {
        passes(e, 2);
        fs::write(root.join("S/a.txt"), "edited").unwrap();
        e.dirty = Some(HashSet::from([PathBuf::from("S")]));
        e.pass(false, false).unwrap();
        fs::write(root.join("S/n.txt"), "new").unwrap();
        e.dirty = Some(HashSet::from([PathBuf::from("S")]));
        e.pass(false, false).unwrap();
        e.waits.all_now();
        e.pass(false, false).unwrap();
        let mut l = listed(said);
        l.sort();
        l.dedup();
        assert_eq!(l, ["S/a.txt", "S/n.txt"], "{:#?}", lines(said));
        s.away.store(false, Ordering::Relaxed);
        s.real.on().touch(TOP_ID);
        for _ in 0..4 {
            e.waits.all_now();
            e.pass(false, false).unwrap();
        }
        assert_eq!(show(local(root)), show(s.real.on().files()));
        assert_eq!(listed(said), [""; 0], "{:#?}", lines(said));
        s.away.store(true, Ordering::Relaxed);
        s.real.on().touch(TOP_ID);
        fs::write(root.join("S/a.txt"), "once more").unwrap();
        passes(e, 3);
        assert_eq!(listed(said), ["S/a.txt"], "{:#?}", lines(said));
    });
}

// ---------------------------------------------------------------- "a folder that's unticked for a while and ticked again"

/// A connected storage is unticked, and the program starts anew now and then. Somebody edits a file of it online only.
#[test]
fn a_storage_unticked_for_a_while_and_only_edited_online() {
    setting(|root, s, start, said| {
        let id = s.real.on().add(TOP_ID, "S", None, 0, false);
        let id = s.real.on().add(id, "a.txt", Some(b"a".to_vec()), 5, true);
        let run = |r: &[&str]| {
            let mut e = start();
            rules(&mut e, r);
            passes(&mut e, 3);
        };
        run(&["/*", "/S"]);
        assert_eq!(show(local(root)), "S=(dir)  S/a.txt=a");
        run(&["/*"]);
        run(&["/*"]);
        run(&["/*"]);
        s.real
            .on()
            .write(id, b"newer".to_vec(), 1_700_000_000, true);
        run(&["/*"]);
        run(&["/*", "/S"]);
        assert_eq!(
            show(local(root)),
            "S=(dir)  S/a.txt=newer",
            "{:#?}",
            lines(said)
        );
    });
}

/// Ticked again while the server has the file locked: the work that was done here goes up once it isn't any more.
#[test]
fn ticked_again_while_its_locked_online() {
    setting(|root, s, start, said| {
        fs::create_dir(root.join("W")).unwrap();
        fs::write(root.join("W/a.txt"), "a").unwrap();
        let mut e = start();
        assert!(settle(&mut e));
        drop(e);
        let mut e = start();
        rules(&mut e, &["/*", "!/W/*"]);
        assert!(settle(&mut e));
        drop(e);
        fs::write(root.join("W/a.txt"), "weeks of work").unwrap();
        s.locked.store(true, Ordering::Relaxed);
        let mut e = start();
        for n in 0..6 {
            // (it's tried again only after a while)
            if n % 2 == 0 {
                e.waits.all_now();
            }
            e.dirty = None;
            println!("{:?} {:?}", e.pass(false, false), e.old);
        }
        drop(e);
        let mut e = start();
        passes(&mut e, 2);
        s.locked.store(false, Ordering::Relaxed);
        passes(&mut e, 4);
        assert_eq!(
            show(local(root)),
            "W=(dir)  W/a.txt=weeks of work",
            "{:#?}",
            lines(said)
        );
        assert_eq!(show(s.real.on().files()), show(local(root)));
    });
}

/// A folder is unticked and ticked again, over and over. In between people edit, take back, or delete files of it on one side or
/// on both, and the program starts anew. Who was the only one to change a file wins without a copy; of two edits both are kept.
#[test]
fn unticked_and_ticked_again_and_again() {
    let many: u64 = std::env::var("DD_MANY").map_or(120, |s| s.parse().unwrap());
    let from: u64 = std::env::var("DD_SEED").map_or(1, |s| s.parse().unwrap());
    for seed in from..from + many {
        setting(|root, s, start, said| {
            let mut d = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let (steady, guest) = (d.roll(3) > 0, d.roll(4) == 0);
            let names = ["W/a", "W/b", "W/in/c", "W/in/\u{e9}"];
            fs::create_dir_all(root.join("W/in")).unwrap();
            for n in names {
                fs::write(root.join(n), format!("first {n}")).unwrap();
            }
            let begin = |out: bool| {
                let mut e = start();
                Arc::get_mut(&mut e.disk).unwrap().steady = steady;
                e.set.patience = Duration::ZERO;
                e.guest(guest);
                if out {
                    rules(&mut e, &["/*", "!/W/*"]);
                }
                e
            };
            passes(&mut begin(false), 3);
            let mut n = 0;
            for _ in 0..4 {
                let base: BTreeMap<String, Option<Vec<u8>>> = local(root);
                assert_eq!(show(base.clone()), show(s.real.on().files()), "{seed}");
                passes(&mut begin(true), 1 + d.roll(3));
                let mut log = Vec::new();
                for _ in 0..1 + d.roll(6) {
                    let f = names[d.roll(names.len())];
                    n += 1;
                    let text = match d.roll(4) {
                        // (taken back, or the same on both sides)
                        0 => base.get(f).cloned().flatten().unwrap_or(b"x".to_vec()),
                        1 => b"alike".to_vec(),
                        _ => format!("text {n} {}", "+".repeat(d.roll(3))).into_bytes(),
                    };
                    let gone = d.roll(6) == 0;
                    let here = d.roll(2) == 0;
                    log.push(format!(
                        "{here} {f} {gone} {}",
                        String::from_utf8_lossy(&text)
                    ));
                    let id = s.real.on().find(f);
                    match (here, gone) {
                        (true, true) => drop(fs::remove_file(root.join(f))),
                        (true, false) => {
                            fs::write(root.join(f), &text).unwrap();
                            // (else two of one size may have one date on a simple drive)
                            let t = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + n);
                            let f = File::options().write(true).open(root.join(f)).unwrap();
                            f.set_modified(t).unwrap();
                        }
                        (false, true) => {
                            if let Some(id) = id {
                                s.real.on().delete(id);
                            }
                        }
                        (false, false) => {
                            // (DD_SUMS: some without a sum. See `what_was_only_known_by_size_and_date`)
                            let sum = std::env::var("DD_SUMS").is_err() || d.roll(2) == 0;
                            let at = 1_600_000_000 + n as i64;
                            let mut on = s.real.on();
                            let (up, name) = on.split(f).unwrap();
                            match id {
                                Some(id) => on.write(id, text, at, sum),
                                None => drop(on.add(up, &name, Some(text), at, sum)),
                            }
                        }
                    }
                    if d.roll(3) == 0 {
                        passes(&mut begin(true), 1 + d.roll(2));
                    }
                }
                let (here, there) = (local(root), s.real.on().files());
                let hashed = |f: &str| {
                    let on = s.real.on();
                    on.find(f).is_some_and(|i| on.things[&i].hashed)
                };
                let mut want = BTreeMap::new();
                for f in names {
                    let of = |m: &BTreeMap<String, Option<Vec<u8>>>| m.get(f).cloned().flatten();
                    let (h, t, b) = (of(&here), of(&there), of(&base));
                    let sure = hashed(f);
                    let is = match (h, t) {
                        (None, None) => continue,
                        (Some(x), None) | (None, Some(x)) => (Some(x), None),
                        (Some(h), Some(t)) if h == t => (Some(h), None),
                        (Some(h), Some(t)) if Some(&h) == b.as_ref() => (Some(t), None),
                        (Some(h), Some(t)) if Some(&t) == b.as_ref() && sure => (Some(h), None),
                        // (without a sum it may be another one with the same text: then both may be kept)
                        (Some(h), Some(t)) if Some(&t) == b.as_ref() => (None, Some(vec![h])),
                        (Some(h), Some(t)) => (None, Some(vec![h, t])),
                    };
                    want.insert(f, is);
                }
                let mut e = begin(false);
                passes(&mut e, 5);
                drop(e);
                let (is, up) = (local(root), s.real.on().files());
                let why = || {
                    format!(
                        "seed {seed} steady {steady} guest {guest}\nbase {}\n{log:#?}\nhere {}\nthere {}\nis {}\nup {}\n{:#?}",
                        show(base.clone()),
                        show(here.clone()),
                        show(there.clone()),
                        show(is.clone()),
                        show(up.clone()),
                        lines(said)
                    )
                };
                let all: HashSet<&Vec<u8>> = is.values().flatten().collect();
                for (f, (one, two)) in &want {
                    if let Some(one) = one {
                        assert_eq!(is.get(*f), Some(&Some(one.clone())), "{f}: {}", why());
                    }
                    for t in two.iter().flatten() {
                        assert!(all.contains(t), "{f}: {t:?} is gone\n{}", why());
                    }
                }
                let twos = want.values().filter(|w| w.1.is_some()).count();
                let copies: Vec<_> = is.keys().filter(|p| is_copy(p)).cloned().collect();
                assert!(copies.len() <= twos, "{copies:?} {}", why());
                for c in copies {
                    fs::remove_file(root.join(c)).unwrap();
                }
            }
        });
    }
}

// ---------------------------------------------------------------- "edits that were waiting under a hidden name"
