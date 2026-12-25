//! What the nineteenth round of reading tried.
use super::*;
use std::fs;

fn later(e: &mut Engine) -> Got<End> {
    e.waits.all_now();
    e.dirty = None;
    e.pass(false, false)
}
fn told(said: &Mutex<Vec<Event>>) -> Vec<Event> {
    let all = said.lock().unwrap();
    let all = all.iter().filter(|e| !matches!(e, Event::Trouble(..)));
    all.cloned().collect()
}
fn list(rules: &[&str]) -> Scope {
    let mut s = Scope::default();
    s.set_list(&rules.iter().map(|r| r.to_string()).collect::<Vec<_>>());
    s
}
fn c(p: &Path) -> std::ffi::CString {
    std::ffi::CString::new(p.to_str().unwrap()).unwrap()
}
/// A view of the drives that only this test's own thread has.
fn own_view() -> bool {
    let none = std::ptr::null();
    let how = libc::MS_REC | libc::MS_PRIVATE;
    // SAFETY: plain calls with valid C strings
    unsafe {
        libc::unshare(libc::CLONE_NEWNS) == 0
            && libc::mount(none, c"/".as_ptr(), none, how, none.cast()) == 0
    }
}
fn mount(at: &Path, how: &std::ffi::CStr) -> bool {
    let t = c"tmpfs".as_ptr();
    // SAFETY: as above
    unsafe { libc::mount(t, c(at).as_ptr(), t, 0, how.as_ptr().cast()) == 0 }
}
fn unmount(at: &Path) {
    // SAFETY: a valid C string
    unsafe { libc::umount2(c(at).as_ptr(), libc::MNT_DETACH) };
}

/// A storage that's connected to the server is ticked in DriveDeck ("/Ext"), and has a folder in it. As on a real server,
/// everything in it says that it's external. `act`: what somebody does here.
fn storage(online: bool, act: impl FnOnce(&Path, &Made0)) -> (String, String, Vec<Event>) {
    let dir = folder("nineteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let s = made_up(|_, _| None);
    {
        let mut on = s.on();
        let ext = on.add(TOP_ID, "Ext", None, 0, false);
        let sub = on.add(ext, "Sub", None, 0, false);
        on.add(ext, "top.txt", Some(b"top".to_vec()), 5, true);
        on.add(sub, "a.txt", Some(b"a".to_vec()), 5, true);
        on.add(sub, "b.txt", Some(b"b".to_vec()), 5, true);
        for t in on.things.values_mut().filter(|t| t.parent != 0) {
            t.mount = "external";
        }
    }
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = list(&["/Ext"]);
    for _ in 0..4 {
        later(&mut e).unwrap();
    }
    assert!(root.join("Ext/Sub/a.txt").exists());
    said.lock().unwrap().clear();
    act(&root, &s);
    for _ in 0..6 {
        // (somebody else is at work there, too: so it's listed each time)
        if online {
            let mut on = s.on();
            let id = on.find("Ext/Sub").unwrap();
            on.touch(id);
        }
        later(&mut e).unwrap();
    }
    if std::env::var("DD_SAY").is_ok() {
        said.lock().unwrap().iter().for_each(|e| println!("{e:?}"));
    }
    let r = (show(local(&root)), show(s.on().files()), told(&said));
    fs::remove_dir_all(dir).unwrap();
    r
}
#[test]
fn a_ticked_storage_and_a_file_in_a_folder_of_it_deleted_here() {
    let (here, there, said) = storage(false, |root, _| {
        fs::remove_file(root.join("Ext/Sub/a.txt")).unwrap()
    });
    assert_eq!(here, there, "{said:?}");
    assert!(!here.contains("a.txt"), "it's back: {here} {said:?}");
}
#[test]
fn a_ticked_storage_and_an_edit_in_a_folder_of_it() {
    let (here, there, said) = storage(false, |root, _| {
        fs::write(root.join("Ext/Sub/a.txt"), "edited").unwrap()
    });
    assert_eq!(here, there, "{said:?}");
}
#[test]
fn a_ticked_storage_and_a_rename_in_a_folder_of_it() {
    let (here, there, said) = storage(false, |root, _| {
        fs::rename(root.join("Ext/Sub/a.txt"), root.join("Ext/Sub/c.txt")).unwrap()
    });
    assert_eq!(here, there, "{said:?}");
    assert!(!here.contains("a.txt"), "it's back: {here} {said:?}");
}

#[test]
fn a_ticked_storage_and_a_file_in_a_folder_of_it_deleted_here_while_others_work_there() {
    let (here, there, said) = storage(true, |root, _| {
        fs::remove_file(root.join("Ext/Sub/a.txt")).unwrap()
    });
    assert_eq!(here, there, "{said:?}");
    assert!(!here.contains("a.txt"), "it's back: {here} {said:?}");
}
#[test]
fn a_ticked_storage_and_an_edit_in_a_folder_of_it_while_others_work_there() {
    let (here, there, said) = storage(true, |root, _| {
        fs::write(root.join("Ext/Sub/a.txt"), "edited").unwrap()
    });
    assert_eq!(here, there, "{said:?}");
}
#[test]
fn a_ticked_storage_comes_to_rest() {
    let dir = folder("nineteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let s = made_up(|_, _| None);
    {
        let mut on = s.on();
        let ext = on.add(TOP_ID, "Ext", None, 0, false);
        let sub = on.add(ext, "Sub", None, 0, false);
        on.add(sub, "a.txt", Some(b"a".to_vec()), 5, true);
        for t in on.things.values_mut().filter(|t| t.parent != 0) {
            t.mount = "external";
        }
    }
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = list(&["/Ext"]);
    for _ in 0..4 {
        later(&mut e).unwrap();
    }
    let rows = e.store.all().unwrap().len();
    let before = s.asked.load(Ordering::Relaxed);
    e.pass(false, false).unwrap();
    let asked = s.asked.load(Ordering::Relaxed) - before;
    let mut left = Vec::new();
    let load = e.load(s.about.lock().unwrap().clone(), true).unwrap();
    for f in load.facts.iter().filter_map(|f| f.row.as_ref()) {
        left.push(f.name.clone());
    }
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(rows, 3);
    assert!(
        asked <= 2 && left.len() == 3,
        "{asked} questions with nothing new, and {left:?} is all that's known"
    );
}

/// Online a file goes into a folder that's a drive of its own here, and is edited there, before this computer looks.
fn into_a_drive(steady: bool, act: impl FnOnce(&mut Shelf)) {
    let dir = folder("nineteenth");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir_all(&usb).unwrap();
    if !own_view() || !mount(&usb, c"size=12m") {
        return println!("may not mount anything here: not tried");
    }
    fs::create_dir(root.join("D")).unwrap();
    for f in ["a.txt", "x", "D/f.txt", "D/g.txt", "usb/b.txt"] {
        fs::write(root.join(f), f).unwrap();
    }
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    Arc::get_mut(&mut e.disk).unwrap().steady = steady;
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    act(&mut s.on());
    let want = show(s.on().files());
    for _ in 0..8 {
        later(&mut e).unwrap();
    }
    let mut here = local(&root);
    here.retain(|p, _| !p.contains("/.Trash-"));
    let (here, there) = (show(here), show(s.on().files()));
    unmount(&usb);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(there, want, "{:?}", told(&said));
    assert_eq!(here, want, "{:?}", told(&said));
}
/// The same, with something done here, too. Answers what has to be somewhere on both sides in the end.
fn into_a_drive_and(steady: bool, act: impl FnOnce(&mut Shelf, &Path) -> &'static str) {
    let dir = folder("nineteenth");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir_all(&usb).unwrap();
    if !own_view() || !mount(&usb, c"size=12m") {
        return println!("may not mount anything here: not tried");
    }
    fs::create_dir(root.join("D")).unwrap();
    for f in ["a.txt", "x", "D/f.txt", "D/g.txt", "usb/b.txt"] {
        fs::write(root.join(f), f).unwrap();
    }
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    Arc::get_mut(&mut e.disk).unwrap().steady = steady;
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    let want = act(&mut s.on(), &root);
    for _ in 0..8 {
        later(&mut e).unwrap();
    }
    let (mut here, there) = (local(&root), show(s.on().files()));
    here.retain(|p, _| !p.contains("/.Trash-"));
    let here = show(here);
    unmount(&usb);
    fs::remove_dir_all(dir).unwrap();
    for w in want.split('|').skip(1) {
        assert!(
            here.contains(w) && there.contains(w),
            "{w}\n{here}\n{there}\n{:?}",
            told(&said)
        );
    }
    assert_eq!(here, there, "{:?}", told(&said));
}
fn moved_and_edited(s: &mut Shelf) {
    let (id, up) = (s.find("a.txt").unwrap(), s.find("usb").unwrap());
    s.mv(id, up, "a.txt");
    s.write(id, b"edited online".to_vec(), 2_000_000_000, true);
}
#[test]
fn moved_and_edited_online_into_a_drive_inside() {
    into_a_drive(true, moved_and_edited);
}
#[test]
fn moved_and_edited_online_into_a_drive_inside_simple() {
    into_a_drive(false, moved_and_edited);
}
#[test]
fn a_folder_moved_and_edited_online_into_a_drive_inside() {
    into_a_drive(true, |s| {
        let (id, up) = (s.find("D").unwrap(), s.find("usb").unwrap());
        s.mv(id, up, "D");
        let f = s.find("usb/D/f.txt").unwrap();
        s.write(f, b"edited online".to_vec(), 2_000_000_000, true);
        let n = s.add(id, "new", None, 0, false);
        s.add(n, "n.txt", Some(b"new".to_vec()), 7, true);
    });
}

// ---------------------------------------------------------------- stories with drives, storages, shares, and other ticks

/// The made-up server with a storage ("E"), and a folder that somebody shares ("S").
struct Front {
    real: Made0,
    /// Nothing may be changed in "S"
    ro: AtomicBool,
    /// "E" isn't there for now
    away: AtomicBool,
    /// This folder can't be listed for now
    shut: Mutex<Option<&'static str>>,
}
impl Front {
    fn new(real: Made0) -> Self {
        Front {
            real,
            ro: AtomicBool::new(false),
            away: AtomicBool::new(false),
            shut: Mutex::new(None),
        }
    }
    fn dress(&self, top: &str, i: Item) -> Item {
        match top {
            "E" => Item {
                mount: "external".into(),
                ..i
            },
            "S" => Item {
                mount: "shared".into(),
                can: match self.ro.load(Ordering::Relaxed) {
                    true => Can {
                        delete: false,
                        rename: false,
                        write: false,
                        add: false,
                    },
                    false => i.can,
                },
                ..i
            },
            _ => i,
        }
    }
    fn way(&self, path: &str, write: bool) -> Got<()> {
        let top = path.split('/').next().unwrap();
        if top == "E" && self.away.load(Ordering::Relaxed) {
            return Err(No::Busy(None, "the storage isn't there".into()));
        }
        if top == "S" && write && self.ro.load(Ordering::Relaxed) {
            return Err(No::Denied("read-only".into()));
        }
        Ok(())
    }
}
impl Server for Front {
    fn about(&self) -> Got<About> {
        self.real.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        self.way(path, false)?;
        let i = self.real.look(path)?;
        Ok(self.dress(path.split('/').next().unwrap(), i))
    }
    fn list(&self, path: &str) -> Got<Listing> {
        self.way(path, false)?;
        if *self.shut.lock().unwrap() == Some(path) {
            return Err(No::Busy(None, "503".into()));
        }
        let l = self.real.list(path)?;
        let top = path.split('/').next().unwrap();
        let items = l.items.into_iter().map(|i| {
            let t = if path.is_empty() {
                i.name.clone()
            } else {
                top.into()
            };
            let mut i = self.dress(&t, i);
            if i.mount == "external" && self.away.load(Ordering::Relaxed) {
                (i.away, i.etag) = (true, String::new());
            }
            i
        });
        Ok(Listing {
            items: items.collect(),
            me: self.dress(top, l.me),
        })
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        self.way(path, false)?;
        self.real.get(path, etag, from, to, far)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.way(up.path, true)?;
        self.real.put(up)
    }
    fn make_dir(&self, path: &str) -> Got<Made> {
        self.way(path, true)?;
        self.real.make_dir(path)
    }
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        self.way(from, true)?;
        self.way(to, true)?;
        self.real.rename(from, to, etag)
    }
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        self.way(path, true)?;
        self.real.delete(path, etag)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct How {
    steady: bool,
    hears: bool,
    /// One in so many requests has no answer (0: none)
    trouble: usize,
    /// Only one side is worked on until all is the same: then it has to be just as that person left it
    turns: bool,
    /// Other folders are ticked, and unticked
    ticks: bool,
}

type Tree = BTreeMap<String, Option<Vec<u8>>>;
const TOPS: [&str; 5] = ["A", "B", "E", "S", "usb"];

/// (without the trash of the drive inside)
fn seen(root: &Path) -> Tree {
    let mut all = local(root);
    all.retain(|p, _| !p.contains("/.Trash-"));
    all
}
fn within(p: &str, top: &str) -> bool {
    p == top || p.starts_with(&format!("{top}/"))
}

/// What a person does in one of the two trees. `may`: the folders at the top in which something is done.
/// `gentle`: nothing is deleted or written over.
struct Hand<'a> {
    dice: &'a mut Dice,
    n: &'a mut usize,
    dear: &'a mut HashSet<Vec<u8>>,
    gentle: bool,
}
impl Hand<'_> {
    fn text(&mut self) -> Vec<u8> {
        *self.n += 1;
        let t = format!("t{}{}", self.n, "+".repeat(self.dice.roll(3))).into_bytes();
        self.dear.insert(t.clone());
        t
    }
    fn act(&mut self, all: &Tree, may: &[&str], dov: &mut dyn FnMut(Act)) -> String {
        // (with DD_CASE: on a drive that takes a and A for the same)
        let blind = std::env::var("DD_CASE").is_ok();
        let names = match blind {
            true => ["a", "A", "c.txt", "C.txt", "É.txt"],
            false => ["a", "b", "c.txt", "d.txt", "é.txt"],
        };
        let mine = |p: &str| may.iter().any(|t| within(p, t));
        let dirs: Vec<&String> = all
            .iter()
            .filter(|(p, t)| t.is_none() && mine(p))
            .map(|x| x.0)
            .collect();
        let files: Vec<&String> = all
            .iter()
            .filter(|(p, t)| t.is_some() && mine(p) && !is_copy(p))
            .map(|x| x.0)
            .collect();
        let below: Vec<&String> = dirs.iter().copied().filter(|p| p.contains('/')).collect();
        if dirs.is_empty() {
            return String::new();
        }
        let up = dirs[self.dice.roll(dirs.len())].clone();
        let to = format!("{up}/{}", names[self.dice.roll(names.len())]);
        let kind = self.dice.roll(10);
        let low = all.keys().filter(|p| fold(p) == fold(&to)).count();
        // (only its letters change, now and then)
        if let (true, 1, Some(is)) = (blind, low, all.keys().find(|p| fold(p) == fold(&to)))
            && *is != to
            && self.dice.roll(2) == 0
        {
            let act = Act::Move(is.clone(), to);
            let s = format!("{act:?}");
            dov(act);
            return s;
        }
        if blind && low > 0 {
            return String::new();
        }
        let gone = |me: &mut Self, p: &str| {
            for (q, t) in all.iter().filter(|x| within(x.0, p)) {
                let _ = q;
                t.as_ref().map(|t| me.dear.remove(t));
            }
        };
        let act = match kind {
            0..=2 if !all.contains_key(&to) => Act::Write(to, self.text()),
            3 if !files.is_empty() => {
                let f = files[self.dice.roll(files.len())].clone();
                gone(self, &f);
                Act::Write(f, self.text())
            }
            4 if !all.contains_key(&to) => Act::Dir(to),
            5 | 6 if !files.is_empty() && !all.contains_key(&to) => {
                Act::Move(files[self.dice.roll(files.len())].clone(), to)
            }
            7 | 8 if !below.is_empty() && !all.contains_key(&to) => {
                let d = below[self.dice.roll(below.len())].clone();
                if within(&to, &d) {
                    return String::new();
                }
                Act::Move(d, to)
            }
            9 if !self.gentle => {
                let of = if self.dice.roll(3) == 0 {
                    &below
                } else {
                    &files
                };
                if of.is_empty() {
                    return String::new();
                }
                let d = of[self.dice.roll(of.len())].clone();
                gone(self, &d);
                Act::Delete(d)
            }
            _ => return String::new(),
        };
        let s = format!("{act:?}");
        dov(act);
        s
    }
}
#[derive(Debug)]
enum Act {
    Write(String, Vec<u8>),
    Dir(String),
    Move(String, String),
    Delete(String),
}

fn on_this_side(root: &Path, act: Act) {
    match act {
        Act::Write(p, t) => {
            // (two of the same size in the same millisecond are only made by a test)
            static T: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(1_700_000_000);
            let t2 = Duration::from_secs(T.fetch_add(3, Ordering::Relaxed));
            fs::write(root.join(&p), t).unwrap();
            let f = fs::File::options().write(true).open(root.join(p)).unwrap();
            f.set_modified(std::time::UNIX_EPOCH + t2).unwrap();
        }
        Act::Dir(p) => fs::create_dir(root.join(p)).unwrap(),
        Act::Delete(p) => {
            let p = root.join(p);
            match p.is_dir() {
                true => fs::remove_dir_all(p).unwrap(),
                false => fs::remove_file(p).unwrap(),
            }
        }
        Act::Move(a, b) => {
            let (a, b) = (root.join(a), root.join(b));
            if fs::rename(&a, &b).is_err() {
                // (to another drive, as a file manager does it)
                let ok = std::process::Command::new("mv")
                    .arg("-T")
                    .arg(&a)
                    .arg(&b)
                    .status();
                assert!(ok.unwrap().success());
            }
        }
    }
}
fn online(s: &mut Shelf, act: Act) {
    static T: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1_900_000_000);
    let t = T.fetch_add(1, Ordering::Relaxed);
    match act {
        Act::Write(p, text) => match s.find(&p) {
            Some(id) => s.write(id, text, t, true),
            None => {
                let (up, name) = s.split(&p).unwrap();
                s.add(up, &name, Some(text), t, true);
            }
        },
        Act::Dir(p) => {
            let (up, name) = s.split(&p).unwrap();
            s.add(up, &name, None, 0, false);
        }
        Act::Move(a, b) => {
            let id = s.find(&a).unwrap();
            let (up, name) = s.split(&b).unwrap();
            s.mv(id, up, &name);
        }
        Act::Delete(p) => {
            let id = s.find(&p).unwrap();
            s.delete(id);
        }
    }
}

fn tale(seed: u64, how: How) -> Result<(), String> {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let dir = folder("tale");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir_all(&usb).unwrap();
    assert!(
        own_view() && mount(&usb, c"size=4m"),
        "may not mount anything here"
    );
    let often = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (o2, d2) = (often.clone(), Mutex::new(Dice(seed.wrapping_mul(77) | 1)));
    let log = Log::default();
    let l2 = log.clone();
    let real = made_up(move |before, what| {
        let o = o2.load(Ordering::Relaxed);
        if o == 0 || d2.lock().unwrap().roll(o) != 0 {
            return None;
        }
        l2.lock()
            .unwrap()
            .push(format!("  no answer to {what} (before: {before})"));
        Some(match d2.lock().unwrap().roll(3) {
            0 => No::Busy(None, "busy".into()),
            1 => No::Refused(500, "oops".into()),
            _ => No::Offline("gone".into()),
        })
    });
    for t in TOPS {
        real.on().add(TOP_ID, t, None, 0, false);
        if t != "usb" {
            fs::create_dir(root.join(t)).unwrap();
        }
    }
    let s = Front::new(real);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| {
        log.lock().unwrap().push(format!("{e:?}"));
        said.lock().unwrap().push(e);
    };
    let mut ticked: Vec<&str> = TOPS.to_vec();
    let watch = how
        .hears
        .then(|| Arc::new(crate::watch::Watch::new(&root).unwrap()));
    let start = |ticked: &[&str]| {
        let mut e = engine(&dir, &s, &stop, &say);
        Arc::get_mut(&mut e.disk).unwrap().steady = how.steady;
        let rules: Vec<String> = ticked.iter().map(|t| format!("/{t}")).collect();
        e.scope.set_list(&rules);
        e.watch = watch.clone();
        e
    };
    let mut e = start(&ticked);
    let rest = |e: &mut Engine| -> Result<(), String> {
        for n in 0..24 {
            if n > 8 {
                often.store(0, Ordering::Relaxed);
            }
            // (a drive by FUSE remembers names for a second)
            if n > 12 && std::env::var("DD_ON").is_ok() {
                std::thread::sleep(Duration::from_millis(200));
            }
            if let Some(w) = &watch {
                for _ in 0..3 {
                    e.heard(w.wait(Duration::ZERO));
                }
            } else {
                e.dirty = None;
            }
            e.waits.all_now();
            let r = e.pass(true, false);
            log.lock().unwrap().push(format!("-- {r:?}"));
            match r {
                Ok(End::Done(false)) if often.load(Ordering::Relaxed) == 0 => {
                    if let Some(w) = &watch {
                        for _ in 0..3 {
                            e.heard(w.wait(Duration::ZERO));
                        }
                    }
                    if e.pass(true, false) == Ok(End::Done(false)) && !e.began {
                        if !how.steady && !how.hears {
                            e.dirty = None;
                            if e.pass(true, false) != Ok(End::Done(false)) || e.began {
                                continue;
                            }
                        }
                        return Ok(());
                    }
                }
                Ok(End::Done(false)) if n > 2 => often.store(0, Ordering::Relaxed),
                Ok(End::TooMany(..)) => return Err("too many".into()),
                Err(No::Local(k, w)) => return Err(format!("{k:?} {w}")),
                _ => {}
            }
        }
        Err("no rest".into())
    };
    let (mut n, mut dear) = (0, HashSet::new());
    e.dirty = None;
    let mut all = Some(e);
    let mut run = || -> Result<(), String> {
        let (e, dice, n) = (&mut all, &mut dice, &mut n);
        let (dear, ticked) = (&mut dear, &mut ticked);
        let files = |l: Tree| -> Tree { l.into_iter().map(|(p, t)| (nfc(&p), t)).collect() };
        rest(e.as_mut().unwrap())?;
        for round in 0..3 + dice.roll(3) {
            if how.ticks && dice.roll(2) == 0 {
                drop(e.take());
                let mut now: Vec<&str> =
                    TOPS.iter().copied().filter(|_| dice.roll(3) > 0).collect();
                if now.is_empty() {
                    now.push("A");
                }
                *ticked = now;
                log.lock().unwrap().push(format!("== ticked: {ticked:?}"));
                *e = Some(start(ticked));
                if s.ro.swap(false, Ordering::Relaxed) {
                    s.real.on().touch(TOP_ID);
                }
                if how.turns || dice.roll(2) == 0 {
                    let was = [files(seen(&root)), s.real.on().files()];
                    rest(e.as_mut().unwrap())?;
                    if how.turns {
                        // (it only comes and goes: nothing's deleted, and what isn't ticked stays as it was)
                        let is = [files(seen(&root)), s.real.on().files()];
                        for (was, is) in was.iter().zip(&is) {
                            if let Some(x) = was.iter().find(|(p, t)| is.get(*p) != Some(t)) {
                                return Err(format!("other ticks, and {x:?} is another one"));
                            }
                        }
                    }
                }
            } else if dice.roll(3) == 0 {
                drop(e.take());
                log.lock().unwrap().push("== starts anew".into());
                *e = Some(start(ticked));
            }
            let e = e.as_mut().unwrap();
            let ro = dice.roll(3) == 0;
            s.ro.store(ro, Ordering::Relaxed);
            {
                // (what may be done there changed: the share gets another ETag for that)
                let mut on = s.real.on();
                on.touch(TOP_ID);
            }
            let side = dice.roll(2) == 0;
            let away = dice.roll(4) == 0;
            s.away.store(away, Ordering::Relaxed);
            log.lock()
                .unwrap()
                .push(format!("== round {round}, read-only: {ro}, away: {away}"));
            for here in [true, false] {
                if how.turns && here != side {
                    continue;
                }
                // (in a round of its own nothing is done where it couldn't get through)
                let may: Vec<&str> = ticked
                    .iter()
                    .copied()
                    .filter(|t| !(*t == "S" && ro && here && how.turns))
                    .filter(|t| !(*t == "E" && away))
                    .collect();
                for _ in 0..1 + dice.roll(6) {
                    let all = match here {
                        true => seen(&root),
                        false => s.real.on().files(),
                    };
                    let mut h = Hand {
                        dice,
                        n,
                        dear,
                        gentle: !how.turns,
                    };
                    let act = h.act(&all, &may, &mut |a| match here {
                        true => on_this_side(&root, a),
                        false => online(&mut s.real.on(), a),
                    });
                    log.lock()
                        .unwrap()
                        .push(format!("{} {act}", if here { "here:" } else { "online:" }));
                }
            }
            let want = match side {
                true => files(seen(&root)),
                false => s.real.on().files(),
            };
            often.store(how.trouble, Ordering::Relaxed);
            let r = rest(e);
            often.store(0, Ordering::Relaxed);
            if away {
                s.away.store(false, Ordering::Relaxed);
                s.real.on().touch(TOP_ID);
                log.lock().unwrap().push("== the storage is back".into());
            }
            if away || !how.turns {
                let _ = r;
                rest(e).or_else(|w| match how.turns {
                    true => Err(w),
                    false => Ok(()),
                })?;
            } else {
                r?;
            }
            if how.turns {
                let (here, there) = (files(seen(&root)), s.real.on().files());
                let on = |t: &Tree| -> Tree {
                    let on = t
                        .iter()
                        .filter(|(p, _)| ticked.iter().any(|t| within(p, t)));
                    on.map(|(p, t)| (p.clone(), t.clone())).collect()
                };
                for (name, is) in [("here", &here), ("there", &there)] {
                    if on(is) != on(&want) {
                        return Err(format!(
                            "{name} it isn't as it was left:\nwant  {}",
                            show(on(&want))
                        ));
                    }
                }
            }
        }
        // in the end all is ticked, and may be written to
        drop(e.take());
        s.ro.store(false, Ordering::Relaxed);
        s.real.on().touch(TOP_ID);
        *ticked = TOPS.to_vec();
        log.lock().unwrap().push("== the end, with all".into());
        *e = Some(start(ticked));
        let last = said.lock().unwrap().len();
        rest(e.as_mut().unwrap())?;
        let e = e.as_mut().unwrap();
        for _ in 0..2 {
            e.waits.all_now();
            e.dirty = None;
            e.pass(true, false).unwrap();
        }
        let before = said.lock().unwrap().len();
        s.real.asked.store(0, Ordering::Relaxed);
        for _ in 0..3 {
            e.pass(true, false).unwrap();
        }
        let asked = s.real.asked.load(Ordering::Relaxed);
        if asked > 9 {
            return Err(format!("{asked} questions at rest"));
        }
        if said.lock().unwrap()[before..].contains(&Event::Starting) {
            return Err("it begins at rest".into());
        }
        let (mut here, there) = (files(seen(&root)), s.real.on().files());
        let live: HashSet<Vec<u8>> = here
            .values()
            .chain(there.values())
            .flatten()
            .cloned()
            .collect();
        if let Some(t) = dear.iter().find(|t| !live.contains(*t)) {
            return Err(format!("lost {}", String::from_utf8_lossy(t)));
        }
        let same = |e: &Event| matches!(e, Event::Blocked(_, Block::SameName));
        if said.lock().unwrap()[last..].iter().any(same) {
            return Ok(());
        }
        // (a folder that stays only for the copies in it)
        fn below<'a>(
            all: &'a Tree,
            d: &'a str,
        ) -> impl Iterator<Item = (&'a String, &'a Option<Vec<u8>>)> {
            all.iter().filter(move |(p, t)| t.is_some() && within(p, d))
        }
        let only =
            |d: &str| below(&here, d).count() > 0 && below(&here, d).all(|(p, _)| is_copy(p));
        let only: Vec<String> = here.keys().filter(|d| only(d)).cloned().collect();
        here.retain(|p, _| !is_copy(p) && (there.contains_key(p) || !only.contains(p)));
        match here == there {
            true => Ok(()),
            false => Err("not the same".into()),
        }
    };
    let r = run();
    drop(all);
    let r = r.map_err(|why| {
        let l = log.lock().unwrap();
        let few = std::env::var("DD_LOG")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(5);
        format!(
            "seed {seed} {how:?}: {why}\nhere  {}\nthere {}\n{}",
            show(seen(&root)),
            show(s.real.on().files()),
            l[l.len().saturating_sub(few)..].join("\n")
        )
    });
    unmount(&usb);
    let _ = fs::remove_dir_all(dir);
    r
}
fn tales(how: How) {
    let (a, b) = how_many(150);
    let mut bad = Vec::new();
    for seed in a..b {
        if let Err(w) = tale(seed, how) {
            println!("{w}\n");
            bad.push(seed);
        }
    }
    assert!(bad.is_empty(), "{} of {}: {bad:?}", bad.len(), b - a);
}
macro_rules! tales {
    ($($name:ident: $steady:expr, $hears:expr, $trouble:expr, $turns:expr, $ticks:expr;)*) => { $(
        #[test]
        fn $name() {
            tales(How { steady: $steady, hears: $hears, trouble: $trouble, turns: $turns, ticks: $ticks });
        }
    )* };
}
tales! {
    tales_steady_turns: true, false, 0, true, false;
    tales_steady_turns_ticks: true, false, 0, true, true;
    tales_steady_turns_trouble: true, false, 12, true, true;
    tales_steady_turns_hears: true, true, 12, true, false;
    tales_simple_turns: false, false, 0, true, false;
    tales_simple_turns_ticks: false, false, 0, true, true;
    tales_simple_turns_trouble: false, false, 12, true, true;
    tales_simple_turns_hears: false, true, 12, true, false;
    tales_steady_both: true, false, 0, false, true;
    tales_steady_both_trouble: true, true, 12, false, true;
    tales_simple_both: false, false, 0, false, true;
    tales_simple_both_trouble: false, true, 12, false, true;
}

/// Online a folder goes into a ticked storage, and just as this program heard of it, the computer is shut down.
#[test]
fn moved_into_a_storage_online_and_stopped_right_then() {
    let dir = folder("nineteenth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("B/a")).unwrap();
    fs::write(root.join("B/a/f.txt"), "f").unwrap();
    let real = made_up(|_, _| None);
    real.on().add(TOP_ID, "E", None, 0, false);
    let s = Front::new(real);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let off = AtomicBool::new(false);
    let say = |e: Event| {
        if e == Event::Starting && off.load(Ordering::Relaxed) {
            stop.store(true, Ordering::Relaxed);
        }
        said.lock().unwrap().push(e)
    };
    let ticked = || list(&["/B", "/E"]);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = ticked();
    assert!(settle(&mut e));
    {
        let mut on = s.real.on();
        let (id, up) = (on.find("B/a").unwrap(), on.find("E").unwrap());
        on.mv(id, up, "a");
    }
    said.lock().unwrap().clear();
    off.store(true, Ordering::Relaxed);
    assert_eq!(later(&mut e), Err(No::Stopped));
    drop(e);
    (
        off.store(false, Ordering::Relaxed),
        stop.store(false, Ordering::Relaxed),
    );
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = ticked();
    for _ in 0..6 {
        later(&mut e).unwrap();
    }
    let (here, there) = (show(local(&root)), show(s.real.on().files()));
    fs::remove_dir_all(dir).unwrap();
    let want = "B=(dir)  E=(dir)  E/a=(dir)  E/a/f.txt=f";
    assert_eq!((&here[..], &there[..]), (want, want), "{:?}", told(&said));
}

/// Somebody renames a file (or a folder) and begins a new one of the other kind with its old name. While that's looked at, the server can't say
/// for a moment what's in the folder that both are in.
fn renamed_and_begun_anew(steady: bool, dir_too: bool) {
    let dir = folder("nineteenth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("A/old")).unwrap();
    for f in ["A/a.txt", "A/old/f.txt", "x"] {
        fs::write(root.join(f), f).unwrap();
    }
    let s = Front::new(made_up(|_, _| None));
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    Arc::get_mut(&mut e.disk).unwrap().steady = steady;
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    let what = if dir_too { "A/old" } else { "A/a.txt" };
    fs::rename(root.join(what), root.join("A/other")).unwrap();
    match dir_too {
        true => fs::write(root.join(what), "a new one").unwrap(),
        false => {
            fs::create_dir(root.join(what)).unwrap();
            fs::write(root.join(what).join("new.txt"), "new").unwrap();
        }
    }
    let want = show(local(&root));
    {
        // (somebody else did something in there, so it's asked for)
        let mut on = s.real.on();
        let up = on.find("A").unwrap();
        on.touch(up);
    }
    for n in 0..6 {
        *s.shut.lock().unwrap() = (n == 0).then_some("A");
        let _ = later(&mut e);
    }
    let (here, there) = (show(local(&root)), show(s.real.on().files()));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!((&here, &there), (&want, &want), "{:?}", told(&said));
}
#[test]
fn a_file_renamed_and_begun_anew_while_its_folder_cant_be_listed() {
    renamed_and_begun_anew(true, false);
}
#[test]
fn a_file_renamed_and_begun_anew_while_its_folder_cant_be_listed_simple() {
    renamed_and_begun_anew(false, false);
}
#[test]
fn a_folder_renamed_and_begun_anew_while_its_folder_cant_be_listed() {
    renamed_and_begun_anew(true, true);
}
#[test]
fn a_folder_renamed_and_begun_anew_while_its_folder_cant_be_listed_simple() {
    renamed_and_begun_anew(false, true);
}

/// A stick with FAT or exFAT, where folders have no lasting numbers and their dates are only good to two seconds: so the
/// folders that a first sync made have the same one. One of them isn't ticked any more, and stays here as it is. Something is
/// done in another one. (On this drive a folder is as big as the number of things in it: that has to be the same, too.)
fn a_folder_that_isnt_ticked_any_more(far: bool, act: impl FnOnce(&Path)) {
    let dir = folder("nineteenth");
    let root = dir.join("files");
    for (n, f) in [
        "B/b.txt",
        "B/c.txt",
        "B/sub/d.txt",
        "C/x",
        "A/a.txt",
        "A/b",
        "A/c",
        "D/y",
    ]
    .iter()
    .enumerate()
    {
        fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        fs::write(root.join(f), f.repeat(n + 1)).unwrap();
    }
    for (n, d) in ["A", "B", "B/sub", "C", "D"].iter().enumerate() {
        let t = 1_700_000_000 + if far { n as u64 * 10 } else { 0 };
        let f = fs::File::open(root.join(d)).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(t))
            .unwrap();
    }
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    Arc::get_mut(&mut e.disk).unwrap().steady = false;
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    e.scope = list(&["/B", "/C"]);
    assert!(settle(&mut e));
    act(&root);
    let want = show(local(&root));
    for _ in 0..3 {
        // (as the program does it: what it heard of)
        e.waits.all_now();
        e.dirty = Some(["", "B", "C"].map(PathBuf::from).into());
        e.pass(false, false).unwrap();
    }
    let (here, there) = (show(local(&root)), show(s.on().files()));
    if std::env::var("DD_SAY").is_ok() {
        said.lock().unwrap().iter().for_each(|e| println!("{e:?}"));
    }
    let said = told(&said);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!((&here, &there), (&want, &want), "{said:?}");
    let wrong = said.iter().any(|e| matches!(e, Event::Blocked(..)));
    assert!(!wrong, "{said:?}");
}
#[test]
fn a_folder_that_isnt_ticked_with_the_date_of_another_and_a_delete() {
    a_folder_that_isnt_ticked_any_more(false, |r| fs::remove_file(r.join("B/b.txt")).unwrap());
}
#[test]
fn a_folder_that_isnt_ticked_with_another_date_and_a_delete() {
    a_folder_that_isnt_ticked_any_more(true, |r| fs::remove_file(r.join("B/b.txt")).unwrap());
}
#[test]
fn a_folder_that_isnt_ticked_with_the_date_of_another_and_a_move() {
    a_folder_that_isnt_ticked_any_more(false, |r| {
        fs::rename(r.join("B/b.txt"), r.join("C/b.txt")).unwrap()
    });
}
#[test]
fn a_folder_that_isnt_ticked_with_the_date_of_another_that_is_deleted() {
    a_folder_that_isnt_ticked_any_more(false, |r| fs::remove_dir_all(r.join("B")).unwrap());
}
#[test]
fn a_folder_that_isnt_ticked_with_the_date_of_another_that_is_renamed() {
    a_folder_that_isnt_ticked_any_more(false, |r| {
        fs::rename(r.join("B/sub"), r.join("B/new")).unwrap()
    });
}

/// Another service (OneDrive) is at work in the same folder, and brings what somebody did online step by step: "a" got the
/// name "b" there and "c" the name "a", and only the new "b" is here yet. For a moment nothing can take the place of "a", and
/// that's nothing to tell anybody of.
fn a_guest_a_step_behind(kind: usize) {
    let dir = folder("nineteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for f in ["a", "c", "x"] {
        fs::write(root.join(f), f).unwrap();
    }
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.guest(true);
    e.set.patience = Duration::from_millis(300);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    {
        let mut on = s.on();
        let (a, c) = (on.find("a").unwrap(), on.find("c").unwrap());
        on.mv(a, TOP_ID, "b");
        match kind {
            0 => on.mv(c, TOP_ID, "a"),
            1 => drop(on.add(TOP_ID, "a", None, 0, false)),
            _ => {
                on.add(TOP_ID, "a", Some(b"new".to_vec()), 1_900_000_000, true);
                on.write(a, b"a, edited".to_vec(), 1_900_000_001, true);
            }
        }
    }
    let want = show(s.on().files());
    match kind {
        // (not whole yet, or an older one)
        2 => fs::write(root.join("b"), "a, ed").unwrap(),
        _ => drop(fs::copy(root.join("a"), root.join("b")).unwrap()),
    }
    for n in 0..8 {
        if (kind, n) == (2, 3) {
            fs::write(root.join("b"), "a, edited").unwrap();
        }
        later(&mut e).unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
    let (here, there) = (show(local(&root)), show(s.on().files()));
    let said = told(&said);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!((&here, &there), (&want, &want), "{said:?}");
    let wrong = said.iter().any(|e| matches!(e, Event::Blocked(..)));
    assert!(!wrong, "{said:?}");
}
#[test]
fn a_guest_a_step_behind_with_a_file_that_takes_the_place() {
    a_guest_a_step_behind(0);
}
#[test]
fn a_guest_a_step_behind_with_a_folder_that_takes_the_place() {
    a_guest_a_step_behind(1);
}

#[test]
fn a_guest_a_step_behind_with_a_new_file_that_takes_the_place() {
    a_guest_a_step_behind(2);
}

/// More that goes into a drive inside, online.
#[test]
fn a_folder_moved_online_into_a_drive_inside_with_news_here() {
    into_a_drive_and(true, |s, root| {
        let (id, up) = (s.find("D").unwrap(), s.find("usb").unwrap());
        s.mv(id, up, "D");
        fs::write(root.join("D/mine.txt"), "mine").unwrap();
        fs::write(root.join("D/g.txt"), "edited here").unwrap();
        "D=(dir)|usb/D/mine.txt=mine|usb/D/g.txt=edited here|usb/D/f.txt=D/f.txt"
    });
}
#[test]
fn two_change_places_online_across_a_drive_inside() {
    into_a_drive(true, |s| {
        let (a, b, up) = (
            s.find("a.txt").unwrap(),
            s.find("usb/b.txt").unwrap(),
            s.find("usb").unwrap(),
        );
        s.mv(a, up, "tmp");
        s.mv(b, TOP_ID, "a.txt");
        s.mv(a, up, "b.txt");
    });
}
#[test]
fn a_folder_moved_online_out_of_a_drive_inside_and_a_new_one_in_its_place() {
    into_a_drive(true, |s| {
        let (d, up) = (s.find("D").unwrap(), s.find("usb").unwrap());
        s.mv(d, up, "D");
        let n = s.add(TOP_ID, "D", None, 0, false);
        s.add(n, "f.txt", Some(b"another".to_vec()), 7, true);
        let x = s.find("x").unwrap();
        s.mv(x, d, "g2.txt");
    });
}

/// Another drive is mounted in the folder, and isn't ticked. Each drive counts its files by itself, so something on it has the
/// same number as a file that's deleted here. (`fill`: how many files are on it, each older than those that sync.)
#[test]
fn deleted_here_and_a_drive_that_isnt_ticked_has_that_number_too() {
    use std::os::unix::fs::MetadataExt;
    let dir = folder("nineteenth");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir(&root).unwrap();
    if !own_view() || !mount(&root, c"size=12m") {
        return println!("may not mount anything here: not tried");
    }
    fs::create_dir_all(&usb).unwrap();
    assert!(mount(&usb, c"size=12m"));
    for n in 0..30 {
        fs::write(
            usb.join(format!("photo {n}.jpg")),
            format!("a picture of {n}"),
        )
        .unwrap();
    }
    std::thread::sleep(Duration::from_millis(20));
    fs::create_dir(root.join("A")).unwrap();
    for n in 0..9 {
        fs::write(root.join(format!("A/{n}.txt")), format!("{n}")).unwrap();
    }
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(e.disk.steady);
    e.scope = list(&["/A"]);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    let is = fs::metadata(root.join("A/3.txt")).unwrap().ino();
    let too = fs::read_dir(&usb).unwrap().flatten();
    let too = too.filter(|f| f.metadata().unwrap().ino() == is).count();
    fs::remove_file(root.join("A/3.txt")).unwrap();
    for _ in 0..6 {
        later(&mut e).unwrap();
    }
    let there = there(&s);
    let said = told(&said);
    drop(e);
    unmount(&usb);
    unmount(&root);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(too, 1, "the numbers weren't the same: not tried");
    assert!(
        !there.contains(&"A/3.txt".to_string()),
        "still online: {said:?}"
    );
}

/// (With DD_ON and DD_CASE only.) A ticked folder's name gets other letters here, on a drive that takes both for the same.
#[test]
fn a_ticked_folder_gets_other_letters() {
    if std::env::var("DD_CASE").is_err() {
        return;
    }
    with(&["Docs/a.txt", "x/y"], |root, s, e, said| {
        e.scope = list(&["/Docs", "/x"]);
        assert!(settle(e));
        fs::rename(root.join("Docs"), root.join("docs")).unwrap();
        for _ in 0..6 {
            later(e).unwrap();
        }
        let up = show(s.on().files());
        assert_eq!(
            up,
            "Docs=(dir)  Docs/a.txt=Docs/a.txt  x=(dir)  x/y=x/y",
            "{:?}",
            told(said)
        );
    });
}

/// The same drive without lasting numbers, and a file of the same date and size is in its trash: this program put it there
/// itself, when somebody moved it from that drive to another folder online.
#[test]
fn deleted_here_and_the_trash_of_a_drive_that_isnt_ticked_has_it_too() {
    let dir = folder("nineteenth");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir_all(&usb).unwrap();
    if !own_view() || !mount(&usb, c"size=12m") {
        return println!("may not mount anything here: not tried");
    }
    fs::create_dir(root.join("A")).unwrap();
    fs::write(usb.join("a.txt"), "a").unwrap();
    fs::write(usb.join("b.txt"), "bb").unwrap();
    let date = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let f = fs::File::options()
        .write(true)
        .open(usb.join("a.txt"))
        .unwrap();
    f.set_modified(date).unwrap();
    drop(f);
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    Arc::get_mut(&mut e.disk).unwrap().steady = false;
    e.scope = list(&["/A", "/usb"]);
    assert!(settle(&mut e));
    {
        let mut on = s.on();
        let (f, up) = (on.find("usb/a.txt").unwrap(), on.find("A").unwrap());
        on.mv(f, up, "a.txt");
    }
    for _ in 0..4 {
        later(&mut e).unwrap();
    }
    assert!(root.join("A/a.txt").exists() && !usb.join("a.txt").exists());
    e.scope = list(&["/A"]);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    fs::remove_file(root.join("A/a.txt")).unwrap();
    for _ in 0..6 {
        later(&mut e).unwrap();
    }
    let (there, said) = (there(&s), told(&said));
    drop(e);
    unmount(&usb);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        !there.contains(&"A/a.txt".to_string()),
        "still online: {said:?}"
    );
}
