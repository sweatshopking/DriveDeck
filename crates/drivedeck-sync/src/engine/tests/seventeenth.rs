//! What the seventeenth round of reading tried.
use super::*;

fn later(e: &mut Engine) {
    e.waits.all_now();
    e.dirty = None;
    let _ = e.pass(true, false);
}

type Next = Arc<Mutex<Vec<(bool, &'static str, No)>>>;

fn world(files: &[&str], then: impl FnOnce(&Path, &Made0, &Next, &mut Engine, &Mutex<Vec<Event>>)) {
    let dir = folder("seventeenth");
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
    all.iter()
        .map(|e| format!("{e:?}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn both(root: &Path, s: &Made0) -> (String, String) {
    (show(local(root)), show(s.on().files()))
}

fn no_answer() -> No {
    No::Refused(0, "no answer".into())
}

/// The folder "Report" gets the name "Drafts" here, and the file "final" becomes "Report". Online the folder steps aside first,
/// which is done, but its answer never comes. (Everything else works.)
#[test]
fn a_file_takes_the_name_of_a_folder_and_an_answer_is_lost() {
    world(&["final", "x"], |root, s, next, e, said| {
        fs::create_dir(root.join("Report")).unwrap();
        fs::write(root.join("Report/1"), "one").unwrap();
        e.dirty = None;
        assert!(settle(e));
        said.lock().unwrap().clear();
        fs::rename(root.join("Report"), root.join("Drafts")).unwrap();
        fs::rename(root.join("final"), root.join("Report")).unwrap();
        let want = show(local(root));
        next.lock().unwrap().push((false, "rename", no_answer()));
        e.dirty = None;
        let _ = e.pass(true, false);
        let after = both(root, s);
        for _ in 0..6 {
            later(e);
        }
        assert_eq!(
            both(root, s),
            (want.clone(), want.clone()),
            "\nafter the first pass: {after:?}\n{}",
            told(said)
        );
    });
}

/// A new letter arrives online, but the laptop is closed before it hears of that. On the other computer the letter is there, and
/// somebody goes on writing it. Nobody touched it on the laptop since.
#[test]
fn a_lost_upload_that_was_edited_elsewhere_since() {
    world(&["x"], |root, s, next, e, said| {
        fs::write(root.join("letter.txt"), "Dear Ann").unwrap();
        next.lock().unwrap().push((false, "put", no_answer()));
        e.dirty = None;
        e.pass(false, false).unwrap();
        let id = s.on().find("letter.txt").unwrap();
        s.on()
            .write(id, b"Dear Ann, how are you?".to_vec(), 1_900_000_000, true);
        for _ in 0..5 {
            later(e);
        }
        let want = "letter.txt=Dear Ann, how are you?  x=x";
        assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
    });
}

/// A new folder is made here and online, but the answer to that is lost. Before the next look it gets its real name.
#[test]
fn a_new_folder_gets_its_name_after_a_lost_answer() {
    world(&["x"], |root, s, next, e, said| {
        fs::create_dir(root.join("New Folder")).unwrap();
        next.lock().unwrap().push((false, "make_dir", no_answer()));
        e.dirty = None;
        e.pass(false, false).unwrap();
        fs::rename(root.join("New Folder"), root.join("Trip")).unwrap();
        for _ in 0..5 {
            later(e);
        }
        let want = "Trip=(dir)  x=x";
        assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
    });
}

/// The server has no room for an edit of "report". A moment later the connection is gone while something else is sent, so it
/// isn't even tried again. The person goes back to the version from before, and the edit is put online from another computer.
#[test]
fn a_refused_edit_undone_here_with_a_lost_connection_in_between() {
    for bad in [false, true] {
        let dir = folder("seventeenth");
        let root = dir.join("files");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a"), "a").unwrap();
        // (0: fine, 1: no room, 2: the connection breaks with the next upload, 3: it's gone)
        let how = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h2 = how.clone();
        let s = made_up(move |before, what| match h2.load(Ordering::Relaxed) {
            1 if before && what == "put" => Some(No::Full),
            2 if before && what == "put" => {
                h2.store(3, Ordering::Relaxed);
                Some(No::Offline("gone".into()))
            }
            3 => Some(No::Offline("gone".into())),
            _ => None,
        });
        let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
        let say = |e: Event| said.lock().unwrap().push(e);
        let mut e = engine(&dir, &s, &stop, &say);
        e.set.threads = 1;
        assert!(settle(&mut e));
        // (after "a", so that this one goes first)
        fs::write(root.join("report"), "the old one").unwrap();
        e.dirty = None;
        assert!(settle(&mut e));
        let was = fs::metadata(root.join("report"))
            .unwrap()
            .modified()
            .unwrap();
        fs::write(root.join("report"), "a day of work").unwrap();
        how.store(1, Ordering::Relaxed);
        e.dirty = None;
        e.pass(false, false).unwrap();
        if bad {
            fs::write(root.join("a"), "another a").unwrap();
            how.store(2, Ordering::Relaxed);
            e.waits.all_now();
            e.dirty = None;
            assert_eq!(e.pass(false, false), Err(No::Offline("gone".into())));
            let key = e
                .store
                .all()
                .unwrap()
                .iter()
                .find(|r| r.name == "report")
                .unwrap()
                .key;
            println!("sent: {:?}", e.store.sent(key, "").unwrap());
        }
        how.store(0, Ordering::Relaxed);
        fs::write(root.join("report"), "the old one").unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(root.join("report"))
            .unwrap();
        f.set_modified(was).unwrap();
        drop(f);
        for _ in 0..3 {
            later(&mut e);
        }
        let id = s.on().find("report").unwrap();
        s.on()
            .write(id, b"a day of work".to_vec(), 1_700_000_000, true);
        for _ in 0..5 {
            later(&mut e);
        }
        let is = [show(local(&root)), show(s.on().files())];
        drop(e);
        fs::remove_dir_all(dir).unwrap();
        for is in is {
            assert!(
                is.contains("report=a day of work"),
                "{bad} {is}\n{}",
                told(&said)
            );
        }
    }
}

/// The folder "é" was made on a Mac, so its name has two letters on this stick. A folder in it gets another name online, and here
/// too, but the stick is pulled out before the record has that.
#[test]
fn a_folder_in_a_macs_folder_on_a_stick_that_is_pulled_out() {
    for up in ["e", "e\u{301}"] {
        let files = [format!("{up}/d/a"), format!("{up}/d/b"), "x".to_string()];
        let files: Vec<&str> = files.iter().map(|f| &f[..]).collect();
        world(&files, |root, s, _, e, said| {
            Arc::get_mut(&mut e.disk).unwrap().steady = false;
            assert!(settle(e));
            let up_id = s.on().find(&nfc(up)).unwrap();
            let id = s.on().find(&format!("{}/d", nfc(up))).unwrap();
            s.on().mv(id, up_id, "new");
            // (just as it's done here: noted before, and then the power goes)
            let key = |n: &str| {
                e.store
                    .all()
                    .unwrap()
                    .into_iter()
                    .find(|r| r.name == n)
                    .unwrap()
                    .key
            };
            e.store
                .doing(
                    false,
                    &format!("{up}/d"),
                    &[key("d")],
                    Some((key(&nfc(up)), "new")),
                )
                .unwrap();
            fs::rename(root.join(up).join("d"), root.join(up).join("new")).unwrap();
            // (and somebody works on what's in it before the next look)
            fs::write(root.join(up).join("new/a"), "a new text").unwrap();
            fs::remove_file(root.join(up).join("new/b")).unwrap();
            for _ in 0..5 {
                later(e);
            }
            let u = nfc(up);
            let mut is: Vec<String> = s.on().files().into_keys().collect();
            is.retain(|p| p != "x");
            let want = ["", "/new", "/new/a"].map(|p| format!("{u}{p}"));
            assert_eq!(is, want, "{}", told(said));
        });
    }
}

/// On a stick: an empty folder "b" is deleted, and the file "c" gets its name. That goes online, but the answer is lost. Then
/// somebody goes on writing it here. Nobody does anything online.
#[test]
fn a_file_with_a_folders_name_and_a_lost_answer_on_a_stick() {
    world(&["c", "x"], |root, s, next, e, said| {
        Arc::get_mut(&mut e.disk).unwrap().steady = false;
        fs::create_dir(root.join("b")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        fs::remove_dir(root.join("b")).unwrap();
        fs::rename(root.join("c"), root.join("b")).unwrap();
        next.lock().unwrap().push((false, "put", no_answer()));
        for _ in 0..3 {
            if !next.lock().unwrap().is_empty() {
                e.dirty = None;
                e.pass(true, false).unwrap();
            }
        }
        assert!(next.lock().unwrap().is_empty());
        fs::write(root.join("b"), "more of it").unwrap();
        for _ in 0..5 {
            later(e);
        }
        let want = "b=more of it  x=x";
        assert_eq!(both(root, s), (want.into(), want.into()), "{}", told(said));
    });
}

/// A new folder is made online, only its answer is cut off, and the server is there again at once. Is the person told that the
/// folder doesn't sync?
#[test]
fn nobody_is_told_of_one_lost_answer() {
    world(&["x"], |root, s, next, e, said| {
        fs::create_dir(root.join("Trip")).unwrap();
        let no = No::Offline("it was cut off".into());
        next.lock().unwrap().push((false, "make_dir", no));
        for _ in 0..4 {
            later(e);
        }
        assert_eq!(both(root, s).1, "Trip=(dir)  x=x");
        let all = told(said);
        assert!(!all.contains("Blocked"), "{all}");
    });
}

/// Here an empty folder "a" is deleted, and the file "c" gets its name. Just as that's looked at, somebody makes another file.
/// Nobody does anything online.
#[test]
fn a_file_with_a_folders_name_while_something_else_happens() {
    let dir = folder("seventeenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("c"), "c").unwrap();
    fs::create_dir(root.join("a")).unwrap();
    let on = Arc::new(AtomicBool::new(false));
    let (o2, r2) = (on.clone(), root.clone());
    let s = made_up(move |before, what| {
        if before && what == "look" && o2.swap(false, Ordering::Relaxed) {
            fs::write(r2.join("z"), "z").unwrap();
        }
        None
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::remove_dir(root.join("a")).unwrap();
    fs::rename(root.join("c"), root.join("a")).unwrap();
    on.store(true, Ordering::Relaxed);
    for _ in 0..6 {
        later(&mut e);
    }
    assert!(!on.load(Ordering::Relaxed));
    let is = both(&root, &s);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    let want = "a=c  z=z";
    assert_eq!(is, (want.into(), want.into()), "{}", told(&said));
}

/// Somebody who works on one side.
struct Person {
    root: PathBuf,
    here: bool,
    n: i64,
    dice: Dice,
    shelf: Option<Arc<Made0>>,
    log: Arc<Mutex<Vec<String>>>,
}

impl Person {
    fn act(&mut self) {
        self.n += 1;
        let (n, here, root) = (self.n, self.here, self.root.clone());
        let s = self.shelf.clone().unwrap();
        let log = self.log.clone();
        let note = |t: String| log.lock().unwrap().push(t);
        // (é as a Mac writes it, in every way here, or as the server has it)
        let names = match (std::env::var("DD_MAC").is_ok(), here && n % 3 != 0) {
            (true, true) => ["a", "e\u{301}", "c"],
            (true, false) => ["a", "é", "c"],
            _ => ["a", "b", "c"],
        };
        let dice = &mut self.dice;
        let all: Vec<(String, Option<Vec<u8>>)> = match here {
            true => local(&root)
                .into_iter()
                .filter(|x| !x.0.contains("~dd"))
                .collect(),
            false => s.on().files().into_iter().collect(),
        };
        let mut dirs = vec![String::new()];
        dirs.extend(all.iter().filter(|x| x.1.is_none()).map(|x| x.0.clone()));
        dirs.retain(|d| d.matches('/').count() < 2);
        let to = join(&dirs[dice.roll(dirs.len())], names[dice.roll(3)]);
        let free = !all.iter().any(|x| nfc(&x.0) == nfc(&to));
        let any = (!all.is_empty()).then(|| all[dice.roll(all.len())].clone());
        let text = format!("text {n:03}{}", "+".repeat(dice.roll(2)));
        let date = 1_600_000_000 + n;
        let write = |p: &str| {
            fs::write(root.join(p), &text).unwrap();
            let f = std::fs::File::options()
                .write(true)
                .open(root.join(p))
                .unwrap();
            f.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(date as u64))
                .unwrap();
        };
        let inside = |a: &str, b: &str| a == b || a.starts_with(&format!("{b}/"));
        match (dice.roll(10), any) {
            (0..=1, _) if free => {
                note(format!("new {to} {text}"));
                match here {
                    true => write(&to),
                    false => {
                        let (up, name) = s.on().split(&to).unwrap();
                        s.on().add(up, &name, Some(text.into_bytes()), date, true);
                    }
                }
            }
            (2, _) if free => {
                note(format!("dir {to}"));
                match here {
                    true => fs::create_dir(root.join(&to)).unwrap(),
                    false => {
                        let (up, name) = s.on().split(&to).unwrap();
                        s.on().add(up, &name, None, 0, false);
                    }
                }
            }
            (3, Some((p, Some(_)))) => {
                note(format!("edit {p} {text}"));
                match here {
                    true => write(&p),
                    false => {
                        let id = s.on().find(&p).unwrap();
                        s.on().write(id, text.into_bytes(), date, true);
                    }
                }
            }
            (4, Some((p, what))) => {
                note(format!("delete {p}"));
                match (here, what) {
                    (true, Some(_)) => fs::remove_file(root.join(&p)).unwrap(),
                    (true, None) => std::fs::remove_dir_all(root.join(&p)).unwrap(),
                    _ => {
                        let id = s.on().find(&p).unwrap();
                        s.on().delete(id);
                    }
                }
            }
            (5..=7, Some((p, _))) if free && !inside(&to, &p) => {
                note(format!("move {p} -> {to}"));
                match here {
                    true => fs::rename(root.join(&p), root.join(&to)).unwrap(),
                    false => {
                        let id = s.on().find(&p).unwrap();
                        let (up, name) = s.on().split(&to).unwrap();
                        s.on().mv(id, up, &name);
                    }
                }
            }
            (8..=9, Some((p, _))) => {
                let q = all[dice.roll(all.len())].0.clone();
                if inside(&p, &q) || inside(&q, &p) {
                    return;
                }
                note(format!("swap {p} {q}"));
                match here {
                    true => crate::local::exchange(&root.join(&p), &root.join(&q)).unwrap(),
                    false => {
                        let mut s = s.on();
                        let (i, j) = (s.find(&p).unwrap(), s.find(&q).unwrap());
                        let (a, b) = (s.split(&p).unwrap(), s.split(&q).unwrap());
                        s.mv(i, b.0, &b.1);
                        s.mv(j, a.0, &a.1);
                    }
                }
            }
            _ => {}
        }
    }
}

/// What gets no answer may be done much later: the server, or something in front of it, still had all of it.
struct Slow {
    on: Arc<Made0>,
    dice: Mutex<Dice>,
    /// One in so many uploads is taken only later on. (0: none)
    often: std::sync::atomic::AtomicUsize,
    waits: Mutex<Vec<(String, Option<String>, Vec<u8>, i64, i64)>>,
    log: Arc<Mutex<Vec<String>>>,
}

impl Slow {
    fn arrive(&self, all: bool) {
        loop {
            let one = {
                let mut w = self.waits.lock().unwrap();
                match w.is_empty()
                    || !all && std::env::var("DD_LATE").is_err()
                    || !all && self.dice.lock().unwrap().roll(6) != 0
                {
                    true => return,
                    false => w.remove(0),
                }
            };
            let (path, over, text, mtime, mark) = one;
            let mut s = self.on.on();
            let done = match (s.find(&path), over) {
                (Some(id), Some(o)) if s.things[&id].etag == o => {
                    s.write(id, text.clone(), mtime, true);
                    true
                }
                (None, None) => match s.split(&path) {
                    Ok((up, name)) => {
                        let id = s.add(up, &name, Some(text.clone()), mtime, true);
                        s.things.get_mut(&id).unwrap().made = mark;
                        true
                    }
                    Err(_) => false,
                },
                _ => false,
            };
            let text = String::from_utf8(text).unwrap();
            self.log
                .lock()
                .unwrap()
                .push(format!("    (late: {path} {text} {done})"));
        }
    }
}

impl Server for Slow {
    fn about(&self) -> Got<About> {
        self.arrive(false);
        self.on.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        self.arrive(false);
        self.on.look(path)
    }
    fn list(&self, path: &str) -> Got<Listing> {
        self.arrive(false);
        self.on.list(path)
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        self.on.get(path, etag, from, to, far)
    }
    fn put(&self, mut up: Upload) -> Got<Made> {
        self.arrive(false);
        let n = self.often.load(Ordering::Relaxed);
        if n == 0 || self.dice.lock().unwrap().roll(n) != 0 {
            let path = up.path.to_string();
            let r = self.on.put(up);
            // (that much later than a second one it isn't, here)
            if self.on.on().find(&path).is_some() {
                self.waits.lock().unwrap().retain(|w| w.0 != path);
            }
            return r;
        }
        let mut text = Vec::new();
        up.file.read_to_end(&mut text)?;
        if hash_of(&mut &text[..], &|| false)? != up.hash {
            return Err(crate::local::changing().into());
        }
        let over = up.over.map(String::from);
        let say = format!("    put {} takes long", up.path);
        self.log.lock().unwrap().push(say);
        let one = (up.path.into(), over, text, up.mtime, up.mark.unwrap_or(0));
        self.waits.lock().unwrap().push(one);
        Err(no_answer())
    }
    fn make_dir(&self, path: &str) -> Got<Made> {
        self.arrive(false);
        self.on.make_dir(path)
    }
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        self.arrive(false);
        self.on.rename(from, to, etag)
    }
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        self.arrive(false);
        self.on.delete(path, etag)
    }
}

/// One side only is worked on, in every way, and between any two looks: files and folders take each other's names, are moved
/// into each other, deleted, and made again. The server loses answers. In the end both are just as that side was left.
fn one_side(
    seed: u64,
    steady: bool,
    here: bool,
    cuts: bool,
    busy: usize,
    slow: usize,
) -> Result<(), String> {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let dir = folder("seventeenth-one");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let often = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (o2, d2) = (often.clone(), Mutex::new(Dice(seed.wrapping_mul(91) | 1)));
    let lost: Arc<Mutex<Vec<String>>> = Default::default();
    let l2 = lost.clone();
    let person = Arc::new(Mutex::new(Person {
        root: root.clone(),
        here,
        n: 0,
        dice: Dice(seed.wrapping_mul(0x5DEE_CE66_D001) | 1),
        shelf: None,
        log: lost.clone(),
    }));
    let p2 = person.clone();
    let s = Arc::new(made_up(move |before, what| {
        let n = o2.load(Ordering::Relaxed);
        // (somebody does something right now)
        if n > 0 && busy > 0 && !(what == "delete" && before) && d2.lock().unwrap().roll(busy) == 0
        {
            l2.lock()
                .unwrap()
                .push(format!("    (in a {what}, before:{before})"));
            p2.lock().unwrap().act();
        }
        if n == 0 || !matches!(what, "put" | "rename" | "delete" | "get") {
            return None;
        }
        let mut d = d2.lock().unwrap();
        if d.roll(n) != 0 || before && d.roll(3) != 0 {
            return None;
        }
        let no = match d.roll(4) {
            0 => No::Offline("cut".into()),
            1 => No::Refused(500, "oops".into()),
            _ => No::Refused(0, "no answer".into()),
        };
        l2.lock()
            .unwrap()
            .push(format!("    {what} before:{before} {no:?}"));
        Some(no)
    }));
    person.lock().unwrap().shelf = Some(s.clone());
    let late = Slow {
        on: s.clone(),
        dice: Mutex::new(Dice(seed.wrapping_mul(1237) | 1)),
        often: Default::default(),
        waits: Mutex::default(),
        log: lost.clone(),
    };
    let stop = AtomicBool::new(false);
    let say = |e: Event| {
        lost.lock()
            .unwrap()
            .push(format!("    {}", format!("{e:?}").replace("\\n", " ")))
    };
    let make = || {
        let mut e = engine(&dir, &late, &stop, &say);
        Arc::get_mut(&mut e.disk).unwrap().steady &= steady;
        if std::env::var("DD_GUEST").is_ok() {
            e.guest(true);
            e.set.patience = Duration::ZERO;
        }
        e
    };
    let mut e = make();
    let note = |t: String| lost.lock().unwrap().push(t);
    let mut bad = None;
    // (nothing is ever done to the side that somebody works on)
    let odd = || {
        let own = match here {
            true => [
                "KeptBoth",
                "Moved(Here",
                "Downloaded(",
                "MakingDir(Here",
                "Deleted(Here",
            ],
            false => [
                "KeptBoth",
                "Moved(There",
                "Uploaded",
                "MakingDir(There",
                "Deleted(There",
            ],
        };
        let all = lost.lock().unwrap();
        all.iter()
            .any(|l| own.iter().any(|o| l.starts_with(&format!("    {o}"))))
    };
    for round in 0..(3 + dice.roll(4)) {
        for _ in 0..(1 + dice.roll(4)) {
            person.lock().unwrap().act();
        }
        for _ in 0..dice.roll(4) {
            often.store([0, 2, 4][dice.roll(3)], Ordering::Relaxed);
            late.often.store(slow, Ordering::Relaxed);
            e.waits.all_now();
            e.dirty = None;
            if dice.roll(3) == 0 {
                late.arrive(true);
            }
            // (sometimes the time is over at once)
            e.set.slice = Duration::from_secs(if dice.roll(4) == 0 { 0 } else { 600 });
            let r = e.pass(true, false);
            e.set.slice = Duration::from_secs(600);
            note(format!("  pass {round} {r:?}"));
            often.store(0, Ordering::Relaxed);
            late.often.store(0, Ordering::Relaxed);
            if odd() {
                bad = Some("something was done to the side that somebody works on".into());
                break;
            }
            if cuts && dice.roll(3) == 0 {
                note("  new start".into());
                drop(e);
                e = make();
            }
            if dice.roll(2) == 0 {
                person.lock().unwrap().act();
            }
        }
        if bad.is_some() {
            break;
        }
        if dice.roll(2) == 0 {
            continue;
        }
        let mine = || {
            let mut all = local(&root);
            all.retain(|p, _| !p.contains("~dd"));
            all.into_iter()
                .map(|(p, t)| (nfc(&p), t))
                .collect::<BTreeMap<_, _>>()
        };
        if dice.roll(2) == 0 {
            late.arrive(true);
        }
        let want = show(if here { mine() } else { s.on().files() });
        note(format!("  want {want}"));
        e.dirty = None;
        let mut done = settle(&mut e);
        if !late.waits.lock().unwrap().is_empty() {
            late.arrive(true);
            e.dirty = None;
            done = settle(&mut e);
        }
        let is = [show(mine()), show(s.on().files())];
        let copy = odd();
        if copy || !done || is != [want.clone(), want.clone()] {
            bad = Some(format!(
                "done {done}\nwant {want}\nhere {}\nup   {}",
                is[0], is[1]
            ));
            break;
        }
        note("  all the same".into());
    }
    drop(e);
    person.lock().unwrap().shelf = None;
    fs::remove_dir_all(dir).unwrap();
    match bad {
        None => Ok(()),
        Some(b) => Err(format!(
            "seed {seed} steady:{steady} here:{here}\n{}\n{b}",
            lost.lock().unwrap().join("\n")
        )),
    }
}

fn many(steady: bool, here: bool, cuts: bool, busy: usize, slow: usize) {
    let from: u64 = std::env::var("DD_FROM").map_or(1, |s| s.parse().unwrap());
    let n: u64 = std::env::var("DD_N").map_or(300, |s| s.parse().unwrap());
    let mut bad: Vec<String> = Vec::new();
    for seed in from..from + n {
        let r = std::panic::catch_unwind(|| one_side(seed, steady, here, cuts, busy, slow));
        match r {
            Ok(Ok(())) => {}
            Ok(Err(b)) => bad.push(b),
            Err(_) => bad.push(format!("seed {seed} panicked")),
        }
    }
    // (the shortest tells most)
    bad.sort_by_key(String::len);
    assert!(bad.is_empty(), "{} of {n}\n{}", bad.len(), bad[0]);
}
#[test]
fn fuzz_one_side_here() {
    many(true, true, true, 0, 0);
}
#[test]
fn fuzz_one_side_there() {
    many(true, false, true, 0, 0);
}
#[test]
fn fuzz_one_side_here_on_a_stick() {
    many(false, true, true, 0, 0);
}
#[test]
fn fuzz_one_side_there_on_a_stick() {
    many(false, false, true, 0, 0);
}
#[test]
fn fuzz_one_side_here_all_the_time() {
    many(true, true, true, 12, 0);
}
#[test]
fn fuzz_one_side_there_all_the_time() {
    many(true, false, true, 12, 0);
}
#[test]
fn fuzz_one_side_here_all_the_time_on_a_stick() {
    many(false, true, true, 12, 0);
}
#[test]
fn fuzz_one_side_there_all_the_time_on_a_stick() {
    many(false, false, true, 12, 0);
}
#[test]
#[ignore = "a few of its stories need a server that is at one upload for longer than at a whole second one"]
fn fuzz_one_side_here_with_late_ones() {
    many(true, true, true, 0, 3);
}
#[test]
#[ignore = "a few of its stories need a server that is at one upload for longer than at a whole second one"]
fn fuzz_one_side_here_with_late_ones_on_a_stick() {
    many(false, true, true, 0, 3);
}
#[test]
#[ignore = "a few of its stories need a server that is at one upload for longer than at a whole second one"]
fn fuzz_one_side_here_all_the_time_with_late_ones() {
    many(true, true, true, 12, 3);
}
