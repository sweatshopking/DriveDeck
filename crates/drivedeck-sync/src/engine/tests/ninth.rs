//! What the eighth review found.
use super::*;

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}

fn binned(s: &Made0) -> Vec<String> {
    let s = s.on();
    s.trash
        .iter()
        .map(|t| String::from_utf8_lossy(t).into())
        .collect()
}

/// Another pass, as if enough time had gone by for everything to be tried again.
fn later(e: &mut Engine) {
    e.failed.values_mut().for_each(|f| f.1 = Instant::now());
    e.dirty = None;
    e.pass(false, false).unwrap();
}

/// A server that has no room any more as soon as it's told so.
fn no_room(
    files: &[&str],
    steady: bool,
    then: impl FnOnce(&Path, &Made0, &mut Engine, &AtomicBool, &Mutex<Vec<Event>>),
) {
    let dir = folder("ninth");
    let root = dir.join("files");
    for f in files {
        fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        fs::write(root.join(f), f).unwrap();
    }
    let full = Arc::new(AtomicBool::new(false));
    let f2 = full.clone();
    let server = made_up(move |before, what| {
        (before && what == "put" && f2.load(Ordering::Relaxed)).then_some(No::Full)
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &server, &stop, &say);
    let mut d = Disk::new(&root);
    d.steady &= steady;
    e.disk = Arc::new(d);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    full.store(true, Ordering::Relaxed);
    then(&root, &server, &mut e, &full, &said);
    fs::remove_dir_all(dir).unwrap();
}

/// No room left on the server. "draft.txt" is moved over the old "report.txt" here: it can't go up under that name, and
/// yet the one online goes.
#[test]
fn moved_over_another_one_with_no_room_on_the_server() {
    no_room(
        &["draft.txt", "report.txt", "c.txt"],
        true,
        |root, s, e, _, _| {
            fs::rename(root.join("draft.txt"), root.join("report.txt")).unwrap();
            for _ in 0..4 {
                later(e);
            }
            assert!(
                binned(s).is_empty(),
                "online there's only {:?}, in the trash there {:?}",
                there(s),
                binned(s)
            );
        },
    );
}

/// A simple drive (exFAT, NTFS, a network drive), no room on the server: edited, which can't go up, and then renamed.
#[test]
fn edited_and_then_renamed_on_a_simple_drive_with_no_room() {
    no_room(&["a.txt", "b.txt", "c.txt"], false, |root, s, e, _, _| {
        fs::write(root.join("a.txt"), "a.txt, longer").unwrap();
        later(e);
        fs::rename(root.join("a.txt"), root.join("z.txt")).unwrap();
        for _ in 0..4 {
            later(e);
        }
        assert!(binned(s).is_empty(), "online only {:?}", there(s));
    });
}

/// Known files are put into a new folder whose name the server doesn't take. The folder is left alone, and told of. All of
/// them are still here, so nobody deleted them.
#[test]
fn moved_into_a_new_folder_with_a_name_the_server_doesnt_take() {
    with(&["a.txt", "b.txt", "c.txt"], |root, s, e, _| {
        fs::create_dir(root.join("Taxes\\2024")).unwrap();
        fs::rename(root.join("a.txt"), root.join("Taxes\\2024/a.txt")).unwrap();
        for _ in 0..4 {
            later(e);
        }
        assert!(binned(s).is_empty(), "online only {:?}", there(s));
    });
}

/// The same with a folder that the settings leave out.
#[test]
fn moved_into_a_folder_that_isnt_ticked() {
    with(
        &["Docs/a.txt", "Docs/b.txt", "Docs/c.txt"],
        |root, s, e, said| {
            e.scope.set_list(&["/Docs".into()]);
            e.dirty = None;
            assert!(settle(e));
            said.lock().unwrap().clear();
            fs::create_dir(root.join("Old")).unwrap();
            fs::rename(root.join("Docs/a.txt"), root.join("Old/a.txt")).unwrap();
            for _ in 0..4 {
                later(e);
            }
            assert!(
                binned(s).is_empty(),
                "online only {:?}, said {:?}",
                there(s),
                said.lock().unwrap()
            );
        },
    );
}

/// A simple drive, no room on the server: a file is moved out of a folder, which is deleted then. The one online has to
/// wait, but nothing is said to start and to be done each half a minute.
#[test]
fn a_folder_that_waits_doesnt_start_a_sync_each_time_on_a_simple_drive() {
    no_room(
        &["X/a.txt", "X/b.txt", "c.txt", "d.txt"],
        false,
        |root, s, e, _, said| {
            fs::rename(root.join("X/a.txt"), root.join("a.txt")).unwrap();
            fs::remove_dir_all(root.join("X")).unwrap();
            for _ in 0..3 {
                e.dirty = None;
                e.pass(false, false).unwrap();
            }
            said.lock().unwrap().clear();
            for _ in 0..5 {
                e.pass(false, false).unwrap();
            }
            let n = said
                .lock()
                .unwrap()
                .iter()
                .filter(|e| **e == Event::Starting)
                .count();
            assert_eq!(n, 0, "online {:?}, {:?}", there(s), said.lock().unwrap());
        },
    );
}

/// One folder online that can't be looked into for days (a storage that's set up wrong): the rest isn't listed anew each
/// half a minute for that.
#[test]
fn one_folder_that_cant_be_listed_doesnt_make_everything_be_listed_each_time() {
    let dir = folder("ninth");
    fs::create_dir(dir.join("files")).unwrap();
    let real = made_up(|_, _| None);
    for n in 0..30 {
        let d = real.on().add(TOP_ID, &format!("dir {n}"), None, 0, false);
        real.on().add(d, "f.txt", Some(b"x".to_vec()), 5, true);
    }
    let s = Broken(&real);
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    for _ in 0..4 {
        e.pass(false, false).unwrap();
    }
    real.asked.store(0, Ordering::Relaxed);
    for _ in 0..10 {
        e.pass(false, false).unwrap();
    }
    let n = real.asked.load(Ordering::Relaxed);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        n < 100,
        "{n} questions in ten passes in which nothing happened"
    );
}

struct Broken<'a>(&'a Made0);
impl Server for Broken<'_> {
    fn about(&self) -> Got<About> {
        self.0.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        self.0.look(path)
    }
    fn list(&self, path: &str) -> Got<Listing> {
        match path {
            "dir 7" => Err(No::Refused(500, "oops".into())),
            _ => self.0.list(path),
        }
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

/// Started once: an upload fails, and gets through a pass later. Then nothing is told of it at the end.
#[test]
fn what_got_through_in_the_end_isnt_told_of() {
    no_room(&["a.txt"], true, |root, s, e, full, said| {
        fs::write(root.join("b.txt"), "b").unwrap();
        later(e);
        full.store(false, Ordering::Relaxed);
        later(e);
        later(e);
        assert!(online(s, "b.txt").is_some());
        said.lock().unwrap().clear();
        e.tell_waiting();
        let said = said.lock().unwrap();
        assert!(said.is_empty(), "it's online, and yet: {said:?}");
    });
}

/// A new file waits for its turn to go up, and somebody writes to it meanwhile, twice. Nothing online has its name.
#[test]
fn a_new_file_thats_edited_before_its_turn_isnt_taken_online() {
    let dir = folder("ninth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let edit = root.join("letter.txt");
    let n = std::sync::atomic::AtomicUsize::new(0);
    let on = Arc::new(AtomicBool::new(false));
    let (on2, edit2) = (on.clone(), edit.clone());
    let s = made_up(move |before, what| {
        // (while another one goes up)
        if before && what == "put" && on2.load(Ordering::Relaxed) {
            let k = n.fetch_add(1, Ordering::Relaxed);
            fs::write(&edit2, "x".repeat(k + 10)).unwrap();
        }
        None
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.threads = 1;
    assert!(settle(&mut e));
    fs::write(&edit, "x").unwrap();
    on.store(true, Ordering::Relaxed);
    for k in 0..3 {
        for m in 0..3 {
            fs::write(root.join(format!("big {k} {m}")), "big").unwrap();
        }
        later(&mut e);
    }
    let said = said.lock().unwrap();
    let wrong = said
        .iter()
        .any(|e| *e == Event::Blocked("letter.txt".into(), Block::SameName));
    let up = online(&s, "letter.txt").is_some();
    fs::remove_dir_all(&dir).unwrap();
    assert!(!wrong, "told that its name is taken online (up: {up})");
}

/// A stick (exFAT) is pulled out just as the mark is written: it's empty then. One file is deleted later.
#[test]
fn a_mark_that_was_only_half_written() {
    let dir = folder("ninth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for n in 0..20 {
        fs::write(root.join(format!("{n}.txt")), "old").unwrap();
    }
    let (server, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &server, &stop, &say);
    let mut d = Disk::new(&root);
    (d.steady, d.plain) = (false, true);
    e.disk = Arc::new(d);
    assert!(settle(&mut e));
    let mark = root.join(e.disk.mark_file());
    assert!(mark.exists());
    fs::write(&mark, "").unwrap();
    fs::write(root.join("1.txt"), "newer work").unwrap();
    fs::remove_file(root.join("0.txt")).unwrap();
    let mut r = Vec::new();
    for _ in 0..3 {
        e.dirty = None;
        r.push(e.pass(false, false));
    }
    let on = online(&server, "1.txt");
    let here = show(local(&root));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(
        on.as_deref(),
        Some(&b"newer work"[..]),
        "{r:?}\nhere {here}"
    );
}

fn c(p: &Path) -> std::ffi::CString {
    std::ffi::CString::new(p.to_str().unwrap()).unwrap()
}
/// This thread takes another computer's number for this one's.
fn computer(n: &str, dir: &Path) -> bool {
    let at = dir.join(format!("id {n}"));
    fs::write(&at, n).unwrap();
    let none = std::ptr::null();
    // SAFETY: plain calls with valid C strings
    unsafe {
        libc::mount(
            c(&at).as_ptr(),
            c"/etc/machine-id".as_ptr(),
            none,
            libc::MS_BIND,
            none.cast(),
        ) == 0
    }
}

/// A drive that goes back and forth between two computers, both with this program and the same account (and the same name
/// for the person, so that the settings are at the same place). Each keeps its own record. Nothing is older than it was.
fn two_computers(plain: bool) {
    let dir = folder("ninth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let none = std::ptr::null();
    let how = libc::MS_REC | libc::MS_PRIVATE;
    // SAFETY: plain calls with valid C strings
    let own = unsafe {
        libc::unshare(libc::CLONE_NEWNS) == 0
            && libc::mount(none, c"/".as_ptr(), none, how, none.cast()) == 0
    };
    if !own || !Path::new("/etc/machine-id").exists() || !computer("one", &dir) {
        return println!("may not mount anything here: not tried");
    }
    for n in 0..5 {
        fs::write(root.join(format!("{n}.txt")), "first").unwrap();
    }
    let (server, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let said = Mutex::new(Vec::new());
    let say = |e: Event| said.lock().unwrap().push(e);
    let start = |n: &str| {
        assert!(computer(n, &dir));
        let mut e = engine(&dir, &server, &stop, &say);
        e.store = Store::open(&dir.join(format!("store {n}"))).unwrap();
        let mut d = Disk::new(&root);
        (d.steady, d.plain) = (false, plain);
        e.disk = Arc::new(d);
        e
    };
    for (k, n) in ["one", "two", "one", "two"].into_iter().enumerate() {
        fs::write(root.join(format!("new {k}")), "new").unwrap();
        assert!(settle(&mut start(n)));
    }
    said.lock().unwrap().clear();
    // (on the way, with no network)
    fs::write(root.join("0.txt"), "newer work").unwrap();
    fs::remove_file(root.join("1.txt")).unwrap();
    let mut e = start("one");
    for _ in 0..3 {
        later(&mut e);
    }
    let said: Vec<Event> = said.lock().unwrap().drain(..).collect();
    let said: Vec<_> = said
        .into_iter()
        .filter(|e| matches!(e, Event::Trouble(t) if !t.starts_with('[')))
        .collect();
    assert_eq!(
        (
            online(&server, "0.txt").as_deref(),
            online(&server, "1.txt")
        ),
        (Some(&b"newer work"[..]), None),
        "here {}\n{said:?}",
        show(local(&root))
    );
}
#[test]
fn a_drive_that_goes_between_two_computers() {
    two_computers(false);
}
#[test]
fn a_simple_drive_that_goes_between_two_computers() {
    two_computers(true);
}

/// A new file has the number of one that was just deleted (ext4 gives it out again at once), and can't go up. The deleted
/// one still goes.
#[test]
fn a_deleted_one_whose_number_was_given_out_again() {
    no_room(&["a.txt", "b.txt", "c.txt"], true, |root, s, e, _, said| {
        let ino = |n: &str| e_ino(&root.join(n));
        let was = ino("a.txt");
        fs::remove_file(root.join("a.txt")).unwrap();
        for n in 0..50 {
            fs::write(root.join(format!("new {n}")), "new").unwrap();
            if ino(&format!("new {n}")) == was {
                break;
            }
        }
        if !local(root).keys().any(|n| ino(n) == was) {
            return println!("numbers aren't given out again here: not tried");
        }
        for _ in 0..4 {
            later(e);
        }
        assert_eq!(online(s, "a.txt"), None, "{:?}", said.lock().unwrap());
    });
}
fn e_ino(p: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).unwrap().ino()
}

/// A storage that changes what it's given (SharePoint puts something into each Office file; a server that encrypts and
/// counts wrongly): the size in the list is never the one that was sent. The same file isn't sent again and again.
#[test]
fn a_file_whose_size_online_is_another_one_isnt_sent_for_ever() {
    let dir = folder("ninth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let real = made_up(|_, _| None);
    let s = Grows(&real, Default::default());
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    fs::write(root.join("report.docx"), "report").unwrap();
    for _ in 0..20 {
        // (as in `run::stay`, half a minute apart)
        e.pass(false, false).unwrap();
    }
    let n = s.1.load(Ordering::Relaxed);
    fs::remove_dir_all(dir).unwrap();
    let said = said.lock().unwrap();
    let told = said.iter().any(|e| matches!(e, Event::Blocked(..)));
    assert!(n < 6, "sent {n} times in 20 passes, told of it: {told}");
}

struct Grows<'a>(&'a Made0, std::sync::atomic::AtomicUsize);
impl Server for Grows<'_> {
    fn about(&self) -> Got<About> {
        self.0.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        self.0.look(path)
    }
    fn list(&self, path: &str) -> Got<Listing> {
        let mut l = self.0.list(path)?;
        for i in l.items.iter_mut().filter(|i| i.name.ends_with(".docx")) {
            i.size += 4000;
        }
        Ok(l)
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        self.0.get(path, etag, from, to, far)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.1.fetch_add(1, Ordering::Relaxed);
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

/// Left out in the app: a folder that's only here, whose name came from a Mac (é as two letters, as the disk has it). It
/// isn't sent.
#[test]
fn a_folder_left_out_by_its_name_from_a_mac_isnt_sent() {
    for rules in [["/*", "!/Prive\u{301}/*"], ["!/Prive\u{301}", "/*"]] {
        with(&["a.txt"], |root, s, e, _| {
            e.scope.set_list(&rules.map(String::from));
            fs::create_dir(root.join("Prive\u{301}")).unwrap();
            fs::write(root.join("Prive\u{301}/diary.txt"), "secret").unwrap();
            for _ in 0..3 {
                later(e);
            }
            assert_eq!(there(s), ["a.txt"], "{rules:?}");
        });
    }
}

/// The server says "not found" to one thing each time, though it lists it. How often is it asked in twenty passes, half a
/// minute apart, and is anybody told?
fn always(what: &'static str, no: No, act: impl FnOnce(&Path)) {
    let dir = folder("ninth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for f in ["a.txt", "b.txt"] {
        fs::write(root.join(f), f).unwrap();
    }
    let (on, n) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    );
    let (on2, n2) = (on.clone(), n.clone());
    let s = made_up(move |before, w| {
        if !before || w != what || !on2.load(Ordering::Relaxed) {
            return None;
        }
        n2.fetch_add(1, Ordering::Relaxed);
        Some(no.clone())
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    on.store(true, Ordering::Relaxed);
    act(&root);
    e.dirty = None;
    for _ in 0..20 {
        e.pass(false, false).unwrap();
    }
    e.tell_waiting();
    fs::remove_dir_all(dir).unwrap();
    let said = said.lock().unwrap();
    let told = said.iter().any(|e| matches!(e, Event::Blocked(..)));
    let n = n.load(Ordering::Relaxed);
    assert!(
        told && n < 10,
        "asked {n} times in 20 passes, told of it: {told}"
    );
}
#[test]
fn an_upload_that_is_never_found_is_told_of() {
    always("put", No::NotFound, |root| {
        fs::write(root.join("new.txt"), "new").unwrap()
    });
}
#[test]
fn a_delete_that_is_never_found_is_told_of() {
    always("delete", No::NotFound, |root| {
        fs::remove_file(root.join("a.txt")).unwrap()
    });
}
#[test]
fn a_new_name_that_is_never_found_is_told_of() {
    always("rename", No::NotFound, |root| {
        fs::rename(root.join("a.txt"), root.join("c.txt")).unwrap()
    });
}
#[test]
fn a_folder_that_is_never_found_is_told_of() {
    always("make_dir", No::NotFound, |root| {
        fs::create_dir(root.join("X")).unwrap()
    });
}

/// The synced folder is another place of the same drive, mounted there once more (a "bind" line in fstab). What's deleted
/// online goes to the trash here, too.
#[test]
fn a_folder_thats_mounted_from_the_same_drive() {
    let dir = folder("ninth");
    let (root, real) = (dir.join("files"), dir.join("real"));
    fs::create_dir(&root).unwrap();
    fs::create_dir(&real).unwrap();
    let none = std::ptr::null();
    let how = libc::MS_REC | libc::MS_PRIVATE;
    // SAFETY: plain calls with valid C strings
    let own = unsafe {
        libc::unshare(libc::CLONE_NEWNS) == 0
            && libc::mount(none, c"/".as_ptr(), none, how, none.cast()) == 0
            && libc::mount(
                c(&real).as_ptr(),
                c(&root).as_ptr(),
                none,
                libc::MS_BIND,
                none.cast(),
            ) == 0
    };
    if !own {
        return println!("may not mount anything here: not tried");
    }
    for f in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        fs::write(root.join(f), f).unwrap();
    }
    let (s, stop, said) = (
        made_up(|_, _| None),
        AtomicBool::new(false),
        Mutex::new(Vec::new()),
    );
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    let a = s.on().find("a.txt").unwrap();
    s.on().delete(a);
    for _ in 0..4 {
        later(&mut e);
    }
    let left = root.join("a.txt").exists();
    let mut told = said.lock().unwrap().clone();
    told.retain(|e| matches!(e, Event::Blocked(..)));
    assert!(!left, "still here, told of it: {told:?}");
}

/// Only moves, between two passes: a file goes out of "C/D" into another folder, "C" gets another name, and a new "C" is
/// made. Nobody deleted that file. (Found by `moves_alone_never_delete` with DD_SEED=9200920 DD_MANY=1.)
#[test]
fn a_file_moved_out_of_a_folder_whose_name_another_one_has_now() {
    with(
        &["Y/2.txt", "C/3.txt", "C/D/4.txt", "5.txt"],
        |root, s, e, _| {
            let w = Arc::new(crate::watch::Watch::new(root).unwrap());
            e.watch = Some(w.clone());
            e.dirty = None;
            let go = |e: &mut Engine| {
                for _ in 0..4 {
                    std::thread::sleep(Duration::from_millis(3));
                    e.heard(w.wait(Duration::ZERO));
                    e.pass(false, false).unwrap();
                }
            };
            go(e);
            let id = s.on().find("C/D/4.txt");
            fs::rename(root.join("C/D/4.txt"), root.join("Y/4.txt")).unwrap();
            fs::rename(root.join("C"), root.join("old")).unwrap();
            fs::create_dir(root.join("C")).unwrap();
            go(e);
            assert!(
                binned(s).is_empty() && s.on().find("Y/4.txt") == id,
                "in the trash online: {:?}; there: {:?}",
                binned(s),
                there(s)
            );
        },
    );
}
