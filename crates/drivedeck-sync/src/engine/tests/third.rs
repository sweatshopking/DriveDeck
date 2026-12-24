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
            e.failed.clear(); // (the wait is over)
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
        let bin = local(&drivedeck_core::core::data_home().join("Trash/files"));
        let is = |t: &Option<Vec<u8>>| t.as_deref() == Some(&b"typed for an hour"[..]);
        assert!(
            local(root).values().any(is) || bin.values().any(is),
            "nowhere any more"
        );
    });
}
