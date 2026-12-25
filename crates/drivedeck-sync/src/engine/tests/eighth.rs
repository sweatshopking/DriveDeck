//! What the seventh review found.
use super::*;
use crate::watch::Watch;

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}

/// As `run::stay` goes on: only what the watch tells is looked at.
fn goes_on(e: &mut Engine, w: &Watch) {
    for _ in 0..6 {
        std::thread::sleep(Duration::from_millis(5));
        e.heard(w.wait(Duration::ZERO));
        e.pass(true, false).unwrap();
    }
}

fn watched(files: &[&str], then: impl FnOnce(&Path, &Made0, &mut Engine, &Watch)) {
    with(files, |root, s, e, _| {
        let w = Arc::new(Watch::new(root).unwrap());
        e.watch = Some(w.clone());
        e.dirty = None;
        goes_on(e, &w);
        then(root, s, e, &w);
    });
}

fn out_and_back(root: &Path, e: &mut Engine, w: &Watch) {
    let away = root.with_file_name("away");
    fs::rename(root.join("X"), &away).unwrap();
    fs::rename(&away, root.join("X")).unwrap();
    goes_on(e, w);
}

/// A folder deleted into the desktop's trash and put back right away (Ctrl+Z), before the next pass: what's done in it
/// afterwards is still heard of.
#[test]
fn a_folder_put_back_is_still_watched() {
    watched(&["X/a.txt", "b.txt"], |root, s, e, w| {
        out_and_back(root, e, w);
        fs::write(root.join("X/a.txt"), "edited since").unwrap();
        goes_on(e, w);
        assert_eq!(online(s, "X/a.txt").as_deref(), Some(&b"edited since"[..]));
    });
}

/// The same, and then a file is moved into that folder: nobody deleted it.
#[test]
fn a_file_moved_into_a_folder_that_was_put_back() {
    watched(&["X/a.txt", "b.txt", "c.txt"], |root, s, e, w| {
        out_and_back(root, e, w);
        fs::rename(root.join("b.txt"), root.join("X/b.txt")).unwrap();
        goes_on(e, w);
        assert!(
            s.on().trash.is_empty(),
            "online: {:?}, and b.txt in the trash there",
            there(s)
        );
        assert_eq!(there(s), ["X/a.txt", "X/b.txt", "c.txt"]);
    });
}

/// Linux's limit of watched folders is reached: a file goes from a watched folder into one that isn't.
#[test]
fn a_file_moved_into_a_folder_that_cant_be_watched() {
    with(&["X/a.txt", "b.txt", "c.txt"], |root, s, e, _| {
        fs::rename(root.join("b.txt"), root.join("X/b.txt")).unwrap();
        // (only the top is watched)
        e.dirty = Some(HashSet::from([PathBuf::new()]));
        for _ in 0..4 {
            e.pass(false, false).unwrap();
        }
        assert!(s.on().trash.is_empty(), "online: {:?}", there(s));
    });
}

fn no_room(steady: bool, then: impl FnOnce(&Path, &Made0, &mut Engine, &AtomicBool)) {
    let dir = folder("full");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for f in ["a.txt", "b.txt", "c.txt"] {
        fs::write(root.join(f), f).unwrap();
    }
    fs::create_dir(root.join("X")).unwrap();
    let full = Arc::new(AtomicBool::new(false));
    let f2 = full.clone();
    let server = made_up(move |before, what| {
        (before && what == "put" && f2.load(Ordering::Relaxed)).then_some(No::Full)
    });
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &server, &stop, &say);
    let mut d = Disk::new(&root);
    d.steady &= steady;
    e.disk = Arc::new(d);
    assert!(settle(&mut e));
    full.store(true, Ordering::Relaxed);
    then(&root, &server, &mut e, &full);
    fs::remove_dir_all(dir).unwrap();
}

/// Another pass, as if enough time had gone by for everything to be tried again.
fn later(e: &mut Engine) {
    e.failed.values_mut().for_each(|f| f.1 = Instant::now());
    e.dirty = None;
    e.pass(false, false).unwrap();
}

/// No room left on the server. A file is edited, which can't go up, and then moved into another folder.
#[test]
fn edited_and_moved_with_no_room_on_the_server() {
    no_room(true, |root, s, e, _| {
        fs::write(root.join("a.txt"), "a.txt, longer").unwrap();
        e.dirty = None;
        e.pass(false, false).unwrap();
        assert_eq!(there(s), ["a.txt", "b.txt", "c.txt"]);
        fs::rename(root.join("a.txt"), root.join("X/a.txt")).unwrap();
        for _ in 0..4 {
            later(e);
        }
        assert!(
            s.on().trash.is_empty(),
            "online there's only {:?}",
            there(s)
        );
    });
}

/// The same, only moved, on a drive without lasting numbers (NTFS, exFAT, a network drive).
#[test]
fn moved_on_a_simple_drive_with_no_room_on_the_server() {
    no_room(false, |root, s, e, _| {
        fs::rename(root.join("a.txt"), root.join("X/a.txt")).unwrap();
        for _ in 0..4 {
            later(e);
        }
        assert!(
            s.on().trash.is_empty(),
            "online there's only {:?}",
            there(s)
        );
    });
}

/// Another file of the same size and date is put over one, on a drive without lasting numbers. The system told of it.
#[test]
fn put_over_with_the_same_date_on_a_simple_drive() {
    watched(&["vault", "c.txt"], |root, s, e, w| {
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        e.dirty = None;
        goes_on(e, w);
        let (p, new) = (root.join("vault"), root.with_file_name("new"));
        fs::write(&new, "VAULT").unwrap();
        let t = fs::metadata(&p).unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(&new)
            .unwrap()
            .set_modified(t)
            .unwrap();
        fs::rename(&new, &p).unwrap();
        goes_on(e, w);
        assert_eq!(online(s, "vault").as_deref(), Some(&b"VAULT"[..]));
    });
}

/// The server lists a file with an ETag that it doesn't know when it's asked for that version.
#[test]
fn a_file_that_is_never_the_listed_version_is_told_of() {
    let dir = folder("never");
    fs::create_dir(dir.join("files")).unwrap();
    let server = made_up(|before, what| (before && what == "get").then_some(No::Changed));
    server
        .on()
        .add(TOP_ID, "a.txt", Some(b"x".to_vec()), 5, true);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &server, &stop, &say);
    for _ in 0..20 {
        let _ = e.pass(false, false);
    }
    e.tell_waiting();
    let told = said
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, Event::Blocked(p, _) if p == "a.txt"));
    assert!(told);
    fs::remove_dir_all(dir).unwrap();
}

/// Moved into a shared folder that's read-only online, on a drive without lasting numbers: it can't arrive there.
fn into_a_read_only_share(steady: bool) {
    let dir = folder("only");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("b.txt"), "b").unwrap();
    let s = made_up(|_, _| None);
    let share = s.on().add(TOP_ID, "share", None, 0, false);
    s.on().things.get_mut(&share).unwrap().mount = "shared";
    let o = ReadOnly(&s);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &o, &stop, &say);
    let mut d = Disk::new(&root);
    d.steady &= steady;
    e.disk = Arc::new(d);
    assert!(settle(&mut e));
    fs::rename(root.join("a.txt"), root.join("share/a.txt")).unwrap();
    for _ in 0..4 {
        later(&mut e);
    }
    assert!(
        s.on().trash.is_empty(),
        "online there's only {:?}; {:?}",
        there(&s),
        said.lock().unwrap()
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn moved_into_a_read_only_share() {
    into_a_read_only_share(true);
}
#[test]
fn moved_into_a_read_only_share_on_a_simple_drive() {
    into_a_read_only_share(false);
}

struct ReadOnly<'a>(&'a Made0);
impl ReadOnly<'_> {
    fn of(path: &str, i: &mut Item) {
        if path.starts_with("share") {
            i.can = Can {
                delete: false,
                rename: false,
                write: false,
                add: false,
            };
        }
    }
}
impl Server for ReadOnly<'_> {
    fn about(&self) -> Got<About> {
        self.0.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        let mut i = self.0.look(path)?;
        Self::of(path, &mut i);
        Ok(i)
    }
    fn list(&self, path: &str) -> Got<Listing> {
        let mut l = self.0.list(path)?;
        Self::of(path, &mut l.me);
        l.items
            .iter_mut()
            .for_each(|i| Self::of(&join(path, &i.name.clone()), i));
        Ok(l)
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        self.0.get(path, etag, from, to, far)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.0.put(up)
    }
    fn make_dir(&self, path: &str) -> Got<Made> {
        self.0.make_dir(path)
    }
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        self.0.rename(from, to, etag)
    }
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        self.0.delete(path, etag)
    }
}

/// The stick with the synced folder (exFAT: no lasting numbers, and nothing can be attached to a folder) is swapped for
/// its older copy while the program doesn't run. Nobody edited or deleted anything.
#[test]
fn an_older_copy_of_a_simple_drive() {
    let dir = folder("stick");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for n in 0..20 {
        fs::write(root.join(format!("{n}.txt")), "old").unwrap();
    }
    let server = made_up(|_, _| None);
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let start = || {
        let mut e = engine(&dir, &server, &stop, &say);
        let mut d = Disk::new(&root);
        (d.steady, d.plain) = (false, true);
        e.disk = Arc::new(d);
        e
    };
    {
        let mut e = start();
        assert!(settle(&mut e));
    }
    let clone = dir.join("clone");
    fs::create_dir(&clone).unwrap();
    for f in fs::read_dir(&root).unwrap() {
        let a = f.unwrap().path();
        let b = clone.join(a.file_name().unwrap());
        fs::copy(&a, &b).unwrap();
        let t = fs::metadata(&a).unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(&b)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }
    fs::write(root.join("0.txt"), "newer work").unwrap();
    fs::write(root.join("new.txt"), "new work").unwrap();
    {
        let mut e = start();
        assert!(settle(&mut e));
    }
    assert_eq!(
        online(&server, "0.txt").as_deref(),
        Some(&b"newer work"[..])
    );
    fs::rename(&root, dir.join("in the drawer")).unwrap();
    fs::rename(&clone, &root).unwrap();
    let mut e = start();
    for _ in 0..4 {
        later(&mut e);
    }
    let is = [online(&server, "new.txt"), online(&server, "0.txt")];
    let is = is.map(|t| t.map(|t| String::from_utf8(t).unwrap()));
    let is = is.each_ref().map(Option::as_deref);
    assert_eq!(
        is,
        [Some("new work"), Some("newer work")],
        "deleted, and written over with the old one"
    );
    fs::remove_dir_all(dir).unwrap();
}

/// Only moves, new files, and edits, as the watch tells of them: nothing goes to the trash on the server.
#[test]
fn moves_alone_never_delete() {
    let (from, to) = how_many(150);
    for seed in from..to {
        let files = [
            "A/B/1.txt",
            "A/2.txt",
            "C/3.txt",
            "C/D/4.txt",
            "5.txt",
            "E/6.txt",
        ];
        watched(&files, |root, s, e, w| {
            let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut did = Vec::new();
            for round in 0..5 {
                for k in 0..1 + dice.roll(5) {
                    let all: Vec<String> = local(root).into_keys().collect();
                    let mut dirs: Vec<String> = local(root)
                        .into_iter()
                        .filter(|x| x.1.is_none())
                        .map(|x| x.0)
                        .collect();
                    dirs.push(String::new());
                    let dir = dirs[dice.roll(dirs.len())].clone();
                    let name = ["A", "B", "C", "D", "E"][dice.roll(5)];
                    let to = root.join(&dir).join(name);
                    match dice.roll(8) {
                        0 => {
                            let t = root.join(&dir).join(format!("n{round}{k}.txt"));
                            fs::write(&t, format!("new {round} {k}")).unwrap();
                            did.push(format!("new {t:?}"));
                        }
                        1 => {
                            if let Some(f) = all.iter().find(|f| f.ends_with(".txt")) {
                                fs::write(root.join(f), format!("edit {round} {k}")).unwrap();
                                did.push(format!("edit {f}"));
                            }
                        }
                        2 => drop(fs::create_dir(&to)),
                        _ => {
                            let f = &all[dice.roll(all.len())];
                            let to = match f.ends_with(".txt") {
                                true => root.join(&dir).join(f.rsplit('/').next().unwrap()),
                                false => to,
                            };
                            if noreplace(&root.join(f), &to).is_ok() {
                                did.push(format!("{f} -> {to:?}"));
                            }
                        }
                    }
                }
                did.push("--".into());
                if dice.roll(3) > 0 {
                    std::thread::sleep(Duration::from_millis(2));
                    e.heard(w.wait(Duration::ZERO));
                    e.pass(true, false).unwrap();
                }
            }
            for _ in 0..3 {
                goes_on(e, w);
                e.failed.clear();
            }
            let texts = |m: BTreeMap<String, Option<Vec<u8>>>| -> BTreeMap<String, Vec<u8>> {
                m.into_iter().filter_map(|(p, t)| Some((p, t?))).collect()
            };
            assert_eq!(
                texts(local(root)),
                texts(s.on().files()),
                "seed {seed} {did:#?}"
            );
            let lost: Vec<String> = s
                .on()
                .trash
                .iter()
                .map(|t| String::from_utf8_lossy(t).into())
                .collect();
            // (an edited one that was moved, too, is another one)
            let edited = |t: &String| did.iter().any(|d| d.starts_with("edit")) && !t.is_empty();
            assert!(lost.iter().all(edited), "seed {seed}: {lost:?} {did:#?}");
        });
    }
}

/// A program had a replaced file open and wrote to it while this one was being started again. Then its folder is deleted
/// online: what was written is told of, and has a name that somebody would know.
#[test]
fn written_to_a_replaced_file_whose_folder_goes() {
    with(&["X/a.txt", "b.txt", "c.txt"], |root, s, e, said| {
        fs::write(root.join("X/.~dd-5-ab-1-1.open"), "written since").unwrap();
        let x = s.on().find("X").unwrap();
        s.on().delete(x);
        for _ in 0..3 {
            later(e);
        }
        let told = said
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::KeptBoth(..)));
        assert!(told, "here: {}", show(local(root)));
    });
}
