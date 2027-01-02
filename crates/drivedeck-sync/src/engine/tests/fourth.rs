//! What the fourth review found.
use super::*;
use std::sync::atomic::AtomicUsize;

fn with(f: impl FnOnce(&Path, &Made0, &mut Engine)) {
    let dir = folder("fourth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    f(&root, &s, &mut e);
}

/// docs/film is replaced while a program has it open, then the folder is deleted online.
fn folder_deleted_online(open_too: bool) {
    with(|root, s, e| {
        fs::create_dir(root.join("docs")).unwrap();
        fs::write(root.join("docs/film"), "one").unwrap();
        assert!(super::settle(e));
        let open = fs::File::open(root.join("docs/film")).unwrap();
        let open = open_too.then_some(open);
        let id = s.on().find("docs/film").unwrap();
        s.on().write(id, b"two".to_vec(), 2_000_000_000, true);
        assert!(super::settle(e));
        let docs = s.on().find("docs").unwrap();
        s.on().delete(docs);
        assert!(super::settle(e));
        // (the program ends)
        drop(open);
        for _ in 0..3 {
            e.dirty = None;
            assert!(super::settle(e));
        }
        let (on, here) = (s.on().find("docs").is_some(), root.join("docs").exists());
        assert!(!on && !here, "back again: online {on}, here {here}");
    });
}
#[test]
fn a_folder_deleted_online_stays_deleted_plain() {
    folder_deleted_online(false);
}
#[test]
fn a_folder_deleted_online_stays_deleted_with_an_open_file() {
    folder_deleted_online(true);
}

/// A program that puts the date back when it closes its file (VeraCrypt does).
#[test]
fn a_quiet_edit_of_a_replaced_open_file_is_kept_beside_it() {
    with(|root, s, e| {
        fs::write(root.join("vault"), "secret 1").unwrap();
        assert!(super::settle(e));
        let p = root.join("vault");
        let t = fs::metadata(&p).unwrap().modified().unwrap();
        let mut open = fs::File::options().write(true).open(&p).unwrap();
        let id = s.on().find("vault").unwrap();
        s.on().write(id, b"other pc".to_vec(), 2_000_000_000, true);
        assert!(super::settle(e));
        // (before Linux 6.13 a drive's clock only moves every few milliseconds: within that, nobody can see a change)
        std::thread::sleep(Duration::from_millis(20));
        open.write_all(b"secret 2").unwrap();
        open.set_modified(t).unwrap();
        drop(open);
        e.dirty = None;
        assert!(super::settle(e));
        let l = local(root);
        assert!(
            l.values().any(|t| t.as_deref() == Some(&b"secret 2"[..])),
            "{}",
            show(l)
        );
    });
}

/// The folder gets another name online while the program still writes; then only what was heard of is looked at.
#[test]
fn an_edit_in_a_folder_renamed_online_shows_up() {
    with(|root, s, e| {
        fs::create_dir(root.join("docs")).unwrap();
        fs::write(root.join("docs/n.db"), "one").unwrap();
        assert!(super::settle(e));
        let mut open = fs::File::options()
            .write(true)
            .open(root.join("docs/n.db"))
            .unwrap();
        let id = s.on().find("docs/n.db").unwrap();
        s.on().write(id, b"two".to_vec(), 2_000_000_000, true);
        assert!(super::settle(e));
        fs::rename(root.join("docs"), root.join("papers")).unwrap();
        e.heard(crate::watch::News {
            dirs: HashSet::from([PathBuf::new()]),
            ..Default::default()
        });
        assert!(super::settle(e));
        open.write_all(b"typed").unwrap();
        drop(open);
        assert!(super::settle(e));
        let l = local(root);
        let ok = l
            .iter()
            .any(|(n, t)| !n.contains(".~dd-") && t.as_deref() == Some(&b"typed"[..]));
        assert!(ok, "{}", show(l));
    });
}

/// Several files with ":" in one folder, downloaded side by side.
#[test]
fn names_tried_side_by_side() {
    let dir = folder("fourth");
    fs::create_dir(dir.join("files")).unwrap();
    let d = Disk::new(&dir.join("files"));
    let bad = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for t in 0..4 {
            let (d, bad) = (&d, &bad);
            s.spawn(move || {
                for n in 0..500 {
                    if d.can_be(Path::new(&format!("a: {t} {n}"))).is_err() {
                        bad.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
    });
    assert_eq!(bad.into_inner(), 0, "of 2000 were told they can't be");
}
