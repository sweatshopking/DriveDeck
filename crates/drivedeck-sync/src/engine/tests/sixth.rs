//! What the fifth review found, and drives that ignore capital letters.
use super::*;
use std::sync::atomic::AtomicUsize;

/// The made-up server, telling of each request before it's done.
struct Spy<'a> {
    s: &'a Made0,
    before: Box<dyn Fn(&str, &str) + Sync + 'a>,
}
impl Server for Spy<'_> {
    fn about(&self) -> Got<About> {
        self.s.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        (self.before)("look", path);
        self.s.look(path)
    }
    fn list(&self, path: &str) -> Got<Listing> {
        (self.before)("list", path);
        self.s.list(path)
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        (self.before)("get", path);
        self.s.get(path, etag, from, to, far)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        (self.before)("put", up.path);
        self.s.put(up)
    }
    fn make_dir(&self, path: &str) -> Got<Made> {
        self.s.make_dir(path)
    }
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        (self.before)("rename", from);
        self.s.rename(from, to, etag)
    }
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        (self.before)("delete", path);
        self.s.delete(path, etag)
    }
}

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}
fn binned(text: &[u8]) -> bool {
    let d = drivedeck_core::core::data_home().join("Trash/files");
    local(&d).values().any(|t| t.as_deref() == Some(text))
}
fn anywhere(root: &Path, s: &Made0, text: &[u8]) -> bool {
    let is = |t: &Option<Vec<u8>>| t.as_deref() == Some(text);
    local(root).values().any(is)
        || s.on().files().values().any(is)
        || s.on().trash.iter().any(|t| t == text)
        || binned(text)
}
/// On a real drive: there, making sure of a name takes its time.
fn on_a_drive(name: &str) -> PathBuf {
    let me = std::env::current_exe().unwrap();
    let dir = me.with_file_name(format!("dd-sixth-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("files")).unwrap();
    dir
}

/// A program sees the file change on the disk and writes to it in place, right after a download got its name and before
/// `put` asks for its dates (in between the folder is synced to the drive): is that edit noticed?
#[test]
fn written_to_right_after_a_download_got_its_name() {
    use std::os::unix::fs::MetadataExt;
    let dir = on_a_drive("put");
    let root = dir.join("files");
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    let p = root.join("a.txt");
    fs::write(&p, "first     ").unwrap();
    assert!(super::settle(&mut e));
    let id = s.on().find("a.txt").unwrap();
    let mut unseen = Vec::new();
    for n in 0..60 {
        let ino = fs::metadata(&p).unwrap().ino();
        let edit = format!("edit {n:05}");
        s.on()
            .write(id, format!("news {n:05}").into_bytes(), 1000 + n, true);
        std::thread::scope(|t| {
            t.spawn(|| {
                let until = Instant::now() + Duration::from_secs(2);
                while Instant::now() < until {
                    if fs::metadata(&p).is_ok_and(|m| m.ino() != ino) {
                        let f = File::options().write(true).open(&p);
                        return f.unwrap().write_all(edit.as_bytes()).unwrap();
                    }
                }
            });
            e.dirty = None;
            e.pass(false, false).unwrap();
        });
        // (everything is looked at again, as many times as it likes)
        e.dirty = None;
        assert!(super::settle(&mut e));
        e.dirty = None;
        assert!(super::settle(&mut e));
        if online(&s, "a.txt").unwrap() != edit.as_bytes()
            && fs::read(&p).unwrap() == edit.as_bytes()
        {
            // (and then a newer one comes)
            s.on()
                .write(id, format!("more {n:05}").into_bytes(), 5000 + n, true);
            e.dirty = None;
            assert!(super::settle(&mut e));
            unseen.push((n, anywhere(&root, &s, edit.as_bytes())));
        }
    }
    let _ = fs::remove_dir_all(&dir);
    assert!(
        unseen.is_empty(),
        "edits that never went up, and whether they're anywhere after the next version came: {unseen:?}"
    );
}
use std::fs::File;

/// Moved here from a folder that's looked at late to one that was looked at already.
#[test]
fn moved_here_while_the_folders_are_looked_at() {
    let dir = folder("sixth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("b")).unwrap();
    fs::create_dir_all(root.join("z/deep")).unwrap();
    fs::write(root.join("z/deep/x.txt"), "x").unwrap();
    fs::write(root.join("b/y.txt"), "y").unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let said = Mutex::new(Vec::new());
    let on = AtomicBool::new(false);
    let r = root.clone();
    let say = |e: Event| {
        // (said right after "b" was listed)
        if matches!(e, Event::Blocked(_, Block::BadName)) && on.swap(false, Ordering::Relaxed) {
            // (before Linux 6.13 a drive's clock only moves every few milliseconds: within that, nobody can see a change)
            std::thread::sleep(Duration::from_millis(20));
            fs::rename(r.join("z/deep/x.txt"), r.join("b/x.txt")).unwrap();
        }
        said.lock().unwrap().push(e);
    };
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    let id = s.on().find("z/deep/x.txt").unwrap();
    use std::os::unix::ffi::OsStrExt;
    fs::write(
        root.join("b").join(std::ffi::OsStr::from_bytes(b"\xff")),
        "",
    )
    .unwrap();
    said.lock().unwrap().clear();
    on.store(true, Ordering::Relaxed);
    e.dirty = None;
    let end = e.pass(false, false);
    assert!(!on.load(Ordering::Relaxed), "it never happened");
    let after = show(s.on().files());
    e.dirty = None;
    assert!(super::settle(&mut e));
    let now = s.on().find("b/x.txt");
    let gone: Vec<Event> = said
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, Event::Deleted(..)))
        .cloned()
        .collect();
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        gone.is_empty() && now == Some(id),
        "{gone:?}; online after that pass ({end:?}): {after}; its number was {id} and is {now:?}"
    );
}

/// The same online: moved from a folder that's listed late into one that was listed already.
#[test]
fn moved_online_while_the_folders_are_listed() {
    let dir = folder("sixth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("b")).unwrap();
    fs::create_dir_all(root.join("z/deep")).unwrap();
    fs::write(root.join("z/deep/x.txt"), "x").unwrap();
    fs::write(root.join("b/y.txt"), "y").unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let on = AtomicBool::new(false);
    let spy = Spy {
        s: &s,
        before: Box::new(|what, path| {
            if (what, path) == ("list", "z/deep") && on.swap(false, Ordering::Relaxed) {
                let mut o = s.on();
                let (x, b) = (o.find("z/deep/x.txt").unwrap(), o.find("b").unwrap());
                o.mv(x, b, "x.txt");
            }
        }),
    };
    let said = Mutex::new(Vec::new());
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &spy, &stop, &say);
    assert!(super::settle(&mut e));
    {
        // (something else is new in both, so that both are listed)
        let mut o = s.on();
        for d in ["b", "z/deep"] {
            let d = o.find(d).unwrap();
            o.add(d, "new", Some(b"new".to_vec()), 5, true);
        }
    }
    said.lock().unwrap().clear();
    on.store(true, Ordering::Relaxed);
    let end = e.pass(false, false);
    assert!(!on.load(Ordering::Relaxed), "it never happened");
    let after = show(local(&root));
    let gone: Vec<Event> = said
        .lock()
        .unwrap()
        .iter()
        .filter(|e| matches!(e, Event::Deleted(..)))
        .cloned()
        .collect();
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        gone.is_empty(),
        "{gone:?}; here after that pass ({end:?}): {after}"
    );
}

/// A drive mounted in the synced folder is there, but empty all at once: another one, or a network drive whose own disk
/// is away. (Needs the right to mount something, in a view of the drives that only this test has.)
#[test]
fn a_drive_inside_that_is_empty_all_at_once() {
    let c = |p: &Path| std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    // SAFETY: plain calls with valid C strings; the mounts are only seen by this test's own thread
    let mount = |at: &Path| unsafe {
        let t = c"tmpfs".as_ptr();
        libc::mount(t, c(at).as_ptr(), t, 0, std::ptr::null()) == 0
    };
    let private = unsafe {
        let none = std::ptr::null();
        libc::unshare(libc::CLONE_NEWNS) == 0
            && libc::mount(
                none,
                c"/".as_ptr(),
                none,
                libc::MS_REC | libc::MS_PRIVATE,
                none.cast(),
            ) == 0
    };
    let dir = folder("sixth");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir_all(&usb).unwrap();
    if !private || !mount(&usb) {
        println!("may not mount anything here: not tried");
        return;
    }
    fs::write(root.join("c.txt"), "c").unwrap();
    for n in 0..40 {
        fs::write(usb.join(format!("photo {n}")), format!("{n}")).unwrap();
    }
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    assert_eq!(s.on().files().len(), 42);
    // SAFETY: as above
    unsafe { libc::umount2(c(&usb).as_ptr(), libc::MNT_DETACH) };
    // (not there at all: that's seen)
    e.dirty = None;
    let _ = e.pass(false, false);
    assert_eq!(s.on().files().len(), 42, "not mounted");
    // (another one, or an empty one)
    assert!(mount(&usb));
    e.dirty = None;
    let r = e.pass(false, false);
    let left = s.on().files().len();
    unsafe { libc::umount2(c(&usb).as_ptr(), libc::MNT_DETACH) };
    assert_eq!(left, 42, "{r:?}");
}

/// It had a sum online (each upload of ours has one). Now there's another ETag and none: somebody wrote it anew, with a
/// program that keeps dates and tells no sum. Of the same length.
#[test]
fn written_online_with_its_date_kept_and_no_sum() {
    let dir = folder("sixth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.jpg"), "photo, 3 stars").unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    let id = s.on().find("a.jpg").unwrap();
    let date = s.on().things[&id].mtime;
    s.on().write(id, b"photo, 5 stars".to_vec(), date, false);
    e.dirty = None;
    assert!(super::settle(&mut e));
    let here = String::from_utf8(fs::read(root.join("a.jpg")).unwrap()).unwrap();
    // (and an edit here goes right over it, though it was made for the old one)
    fs::write(root.join("a.jpg"), "photo, cropped").unwrap();
    e.dirty = None;
    assert!(super::settle(&mut e));
    let both = show(local(&root));
    let on = show(s.on().files());
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        here, "photo, 5 stars",
        "then, after an edit here: {both}; online: {on}"
    );
}

/// Renamed, and a new folder made with its old name, before the watch was asked again.
#[test]
fn a_new_folder_with_the_name_of_a_renamed_one_is_watched() {
    let dir = folder("sixth");
    fs::create_dir(dir.join("a")).unwrap();
    let w = crate::watch::Watch::new(&dir).unwrap();
    for d in ["", "a"] {
        w.add(Path::new(d));
    }
    // (during a pass, before it looks)
    fs::rename(dir.join("a"), dir.join("b")).unwrap();
    fs::create_dir(dir.join("a")).unwrap();
    for d in ["", "a", "b"] {
        w.add(Path::new(d));
    }
    // (after the pass)
    while w.wait(Duration::from_millis(50)) != Default::default() {}
    fs::write(dir.join("a/x"), "1").unwrap();
    let n = w.wait(Duration::from_secs(1));
    fs::remove_dir_all(&dir).unwrap();
    assert!(n.dirs.contains(Path::new("a")), "{n:?}");
}

/// Some program opens the file in the moment in which it's asked whether any has it open.
#[test]
fn opened_while_asked_whether_its_open() {
    use std::os::unix::process::ExitStatusExt;
    let name = "engine::tests::sixth::opened_while_asked_whether_its_open";
    if let Ok(p) = std::env::var("DD_SIXTH_OPEN") {
        let (p, until) = (PathBuf::from(p), Instant::now() + Duration::from_secs(5));
        std::thread::scope(|t| {
            t.spawn(|| {
                while Instant::now() < until {
                    drop(File::open(&p));
                }
            });
            while Instant::now() < until {
                crate::gate::in_use(&p);
            }
        });
        return;
    }
    let dir = on_a_drive("open");
    fs::write(dir.join("f"), "x").unwrap();
    let mut c = std::process::Command::new(std::env::current_exe().unwrap());
    let c = c
        .args(["--exact", name])
        .env("DD_SIXTH_OPEN", dir.join("f"));
    let end = c.output().unwrap().status;
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(
        end.signal(),
        None,
        "the whole program was ended by a signal ({})",
        libc::SIGIO
    );
}

/// Edited again while its upload waits for its turn: a program cuts the file and is still writing it.
#[test]
fn being_written_when_its_turn_to_go_up_comes() {
    let dir = folder("sixth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let names = ["a.txt", "b.txt"];
    for n in names {
        fs::write(root.join(n), "the whole of it, first").unwrap();
    }
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let puts = AtomicUsize::new(9);
    let spy = Spy {
        s: &s,
        before: Box::new(|what, path| {
            if what == "put" && puts.fetch_add(1, Ordering::Relaxed) == 0 {
                let other = names.iter().find(|n| **n != path).unwrap();
                fs::write(root.join(other), "the who").unwrap();
            }
        }),
    };
    let say = |_: Event| {};
    let mut e = engine(&dir, &spy, &stop, &say);
    e.set.threads = 1;
    assert!(super::settle(&mut e));
    for n in names {
        fs::write(root.join(n), "the whole of it, second").unwrap();
    }
    e.set.settle = Duration::from_secs(1);
    std::thread::sleep(Duration::from_millis(1100));
    puts.store(0, Ordering::Relaxed);
    e.dirty = None;
    e.pass(false, false).unwrap();
    let on = show(s.on().files());
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        !on.contains("the who ") && !on.ends_with("the who"),
        "online: {on}"
    );
}

type Said = Mutex<Vec<Event>>;
fn told(said: &Said, name: &str) -> bool {
    said.lock().unwrap().iter().any(|e| match e {
        Event::Blocked(p, _) => p.contains(name),
        Event::Trouble(t) => !t.starts_with('[') && t.contains(name),
        _ => false,
    })
}

/// Started once: six passes, a few seconds apart, and then it says that it's done. Meanwhile some program still writes.
#[test]
fn a_file_still_being_written_isnt_done() {
    let dir = folder("sixth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let (s, stop, said) = (
        made_up(|_, _| None),
        AtomicBool::new(false),
        Said::default(),
    );
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.settle = Duration::from_secs(3);
    let mut end = None;
    for n in 0..6 {
        fs::write(root.join("film.mkv"), "x".repeat(n + 1)).unwrap();
        end = Some(e.pass(false, false));
    }
    e.tell_waiting();
    let on = online(&s, "film.mkv").is_some();
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        on || told(&said, "film.mkv"),
        "{end:?}, and nothing said of it"
    );
}

/// Somebody else's by now (saved as root, say), of the same length: it can't be read, and a newer one is online.
#[test]
fn a_file_that_cant_be_read_any_more_is_told_of() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder("sixth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    own_trash();
    for d in [&dir, &root] {
        std::os::unix::fs::chown(d, Some(65534), None).unwrap();
    }
    // SAFETY: a plain call; it's about this thread and those that it starts
    unsafe { libc::setfsuid(65534) };
    let (s, stop, said) = (
        made_up(|_, _| None),
        AtomicBool::new(false),
        Said::default(),
    );
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    fs::write(root.join("a.txt"), "first").unwrap();
    assert!(super::settle(&mut e));
    fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o0)).unwrap();
    assert!(
        fs::read(root.join("a.txt")).is_err(),
        "it can be read after all"
    );
    let id = s.on().find("a.txt").unwrap();
    s.on().write(id, b"newer".to_vec(), 2_000_000_000, true);
    said.lock().unwrap().clear();
    let mut end = None;
    for _ in 0..5 {
        e.dirty = None;
        e.waits.all_now();
        end = Some(e.pass(false, false));
    }
    let said_so = told(&said, "a.txt");
    unsafe { libc::setfsuid(0) };
    fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o600)).unwrap();
    let here = fs::read(root.join("a.txt")).unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert!(
        here == b"newer" || said_so,
        "{end:?}, and nothing said of it"
    );
}

/// Renamed online to a name that can't be had here (a link has it). It's edited here from then on, and nowhere else.
#[test]
fn edits_of_a_file_whose_new_name_is_taken_here() {
    let dir = folder("sixth");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink("nowhere", root.join("notes")).unwrap();
    fs::write(root.join("e.txt"), "one").unwrap();
    let (s, stop, said) = (
        made_up(|_, _| None),
        AtomicBool::new(false),
        Said::default(),
    );
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    let id = s.on().find("e.txt").unwrap();
    s.on().mv(id, TOP_ID, "notes");
    let mut story = Vec::new();
    for text in ["edit 1", "edit two", "edit three"] {
        for _ in 0..3 {
            e.dirty = None;
            e.waits.all_now();
            e.pass(false, false).unwrap();
        }
        fs::write(root.join("e.txt"), text).unwrap();
        for _ in 0..3 {
            e.dirty = None;
            e.waits.all_now();
            e.pass(false, false).unwrap();
        }
        story.push(format!(
            "{text}: here {} online {}",
            show(local(&root)),
            show(s.on().files())
        ));
    }
    let is = online(&s, "notes").unwrap();
    fs::remove_dir_all(&dir).unwrap();
    let mut said = said.into_inner().unwrap();
    said.retain(|e| matches!(e, Event::Blocked(..) | Event::KeptBoth(..)));
    assert_eq!(is, b"edit three", "{}\nsaid: {said:?}", story.join("\n"));
}

/// Only the capital letters of a name change. (DD_ON has it tried on a drive that takes both for the same.)
#[test]
fn only_capital_letters_change() {
    let dir = folder("sixth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::write(root.join("docs/x.txt"), "x").unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("b.txt"), "b").unwrap();
    let one = root.join("DOCS").exists();
    let (s, stop, said) = (
        made_up(|_, _| None),
        AtomicBool::new(false),
        Said::default(),
    );
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.rules.one_case = one;
    assert!(super::settle(&mut e));
    fs::rename(root.join("docs"), root.join("Docs")).unwrap();
    fs::rename(root.join("b.txt"), root.join("B.txt")).unwrap();
    let id = s.on().find("a.txt").unwrap();
    s.on().mv(id, TOP_ID, "A.txt");
    e.dirty = None;
    assert!(super::settle(&mut e));
    let all = "A.txt=a  B.txt=b  Docs=(dir)  Docs/x.txt=x";
    assert_eq!(show(local(&root)), all, "here ({one}): {said:?}");
    assert_eq!(show(s.on().files()), all, "online ({one}): {said:?}");
    // (and what's written there goes on)
    fs::write(root.join("A.txt"), "more").unwrap();
    e.dirty = None;
    assert!(super::settle(&mut e));
    assert_eq!(online(&s, "A.txt").unwrap(), b"more");
    let _ = fs::remove_dir_all(&dir);
}
