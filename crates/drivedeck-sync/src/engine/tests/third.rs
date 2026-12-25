//! What the third review found.
use super::*;

fn with(f: impl FnOnce(&Path, &Made0, &mut Engine)) {
    let dir = folder("third");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    f(&root, &s, &mut e);
}
fn online(s: &Made0, p: &str) -> Option<Vec<u8>> {
    let on = s.on();
    on.find(p).and_then(|i| on.things[&i].text.clone())
}
fn quiet_edit(p: &Path, text: &str) {
    let t = fs::metadata(p).unwrap().modified().unwrap();
    let mut f = fs::File::options().write(true).open(p).unwrap();
    f.write_all(text.as_bytes()).unwrap();
    f.set_modified(t).unwrap();
}
fn heard(e: &mut Engine, f: &str) {
    e.heard(crate::watch::News {
        dirs: HashSet::from([PathBuf::new()]),
        files: HashSet::from([f.into()]),
        all: false,
    });
}
fn unsteady(e: &mut Engine, root: &Path) {
    let mut d = Disk::new(root);
    d.steady = false;
    e.disk = Arc::new(d);
    e.dirty = None;
}

/// A file from online whose name this drive can't take (too long in bytes, or ":" on NTFS and exFAT).
#[test]
fn a_name_that_cant_be_here_doesnt_fill_the_drive() {
    with(|root, s, e| {
        let name = format!("{}.txt", "写".repeat(100));
        s.on()
            .add(TOP_ID, &name, Some(b"big film".to_vec()), 5, true);
        for _ in 0..5 {
            e.dirty = None;
            e.waits.all_now(); // (the wait is over)
            let _ = e.pass(false, false);
        }
        let l = local(root);
        assert!(l.len() <= 1, "after five tries: {}", show(l));
    });
}

/// The system told of an edit that can't be seen otherwise, and the connection broke in that very pass.
#[test]
fn a_heard_edit_survives_a_pass_that_failed() {
    static OFF: AtomicBool = AtomicBool::new(false);
    let dir = folder("third");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let s = made_up(|before, what| {
        (before && what == "list" && OFF.load(Ordering::Relaxed)).then(|| No::Offline("cut".into()))
    });
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    unsteady(&mut e, &root);
    fs::write(root.join("vault"), "secret 1").unwrap();
    assert!(super::settle(&mut e));
    quiet_edit(&root.join("vault"), "secret 2");
    heard(&mut e, "vault");
    s.on().add(TOP_ID, "x", Some(b"x".to_vec()), 5, true);
    OFF.store(true, Ordering::Relaxed);
    assert!(e.pass(false, false).is_err());
    OFF.store(false, Ordering::Relaxed);
    assert!(super::settle(&mut e));
    e.dirty = None;
    assert!(super::settle(&mut e));
    let up = String::from_utf8(online(&s, "vault").unwrap()).unwrap();
    assert_eq!(up, "secret 2", "the edit never goes up");
}

/// A program has a file open (a database, a container) while a newer version comes, and writes to it afterwards.
#[test]
fn what_an_open_file_gets_after_it_was_replaced_is_somewhere() {
    with(|root, s, e| {
        fs::write(root.join("notes.db"), "one").unwrap();
        assert!(super::settle(e));
        let mut open = fs::File::options()
            .write(true)
            .open(root.join("notes.db"))
            .unwrap();
        let id = s.on().find("notes.db").unwrap();
        s.on()
            .write(id, b"another pc".to_vec(), 2_000_000_000, true);
        assert!(super::settle(e));
        open.write_all(b"typed for an hour").unwrap();
        drop(open);
        e.dirty = None;
        assert!(super::settle(e));
        let is = |t: &Option<Vec<u8>>| t.as_deref() == Some(&b"typed for an hour"[..]);
        let l = local(root);
        let copy = l.iter().find(|(_, t)| is(t)).expect("nowhere any more");
        assert!(
            copy.0.contains("notes-") && copy.0.ends_with(".db"),
            "{}",
            copy.0
        );
        // (and nothing hidden is left)
        let hidden = |f: std::io::Result<fs::DirEntry>| {
            f.unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".~dd-")
        };
        assert!(!fs::read_dir(root).unwrap().any(hidden));
    });
}

/// Deleted here, and something that never syncs got the number of the deleted file (ext4 gives them out again at once).
#[test]
fn a_delete_isnt_held_back_by_a_reused_number() {
    // (other tests that run beside it may get the number first, and some drives never give one out again)
    if !(0..30).any(|_| deleted_and_given_out()) {
        println!("nothing was tried: no number was given out again");
    }
}

/// Whether the number was given out again.
fn deleted_and_given_out() -> bool {
    use std::os::unix::fs::MetadataExt;
    // (on a real drive: beside this program)
    let me = std::env::current_exe().unwrap();
    let dir = me.with_file_name(format!("dd-number-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("b.txt"), "b").unwrap();
    assert!(super::settle(&mut e));
    let ino = fs::metadata(root.join("a.txt")).unwrap().ino();
    fs::remove_file(root.join("a.txt")).unwrap();
    // (what's never synced: a name that isn't text)
    use std::os::unix::ffi::OsStrExt;
    let odd = |n: u8| root.join(std::ffi::OsStr::from_bytes(&[b'x', 0xff, b'a' + n]));
    let n = (0..20).find(|n| {
        fs::write(odd(*n), "something else").unwrap();
        fs::metadata(odd(*n)).unwrap().ino() == ino
    });
    for _ in 0..3 {
        e.dirty = None;
        let _ = e.pass(true, false);
    }
    let left = online(&s, "a.txt");
    let _ = fs::remove_dir_all(&dir);
    assert!(n.is_none() || left.is_none(), "still online ({n:?})");
    n.is_some()
}

/// Only read by whoever has it open: there's nothing to keep.
#[test]
fn a_replaced_file_that_was_only_read_leaves_nothing() {
    with(|root, s, e| {
        fs::write(root.join("film"), "one").unwrap();
        assert!(super::settle(e));
        let open = fs::File::open(root.join("film")).unwrap();
        let id = s.on().find("film").unwrap();
        s.on().write(id, b"two".to_vec(), 2_000_000_000, true);
        assert!(super::settle(e));
        assert_eq!(fs::read_dir(root).unwrap().count(), 2);
        // (the program ends, and this one was started anew meanwhile)
        drop(open);
        e.disk = Arc::new(Disk::new(root));
        e.dirty = None;
        assert!(super::settle(e));
        e.dirty = None;
        assert!(super::settle(e));
        assert_eq!(fs::read_dir(root).unwrap().count(), 1);
        assert_eq!(fs::read(root.join("film")).unwrap(), b"two");
    });
}
