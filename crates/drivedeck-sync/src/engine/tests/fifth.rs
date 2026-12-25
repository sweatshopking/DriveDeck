//! What the fourth full review found.
use super::*;

type Said = Mutex<Vec<Event>>;
fn with(
    mood: impl Fn(bool, &str) -> Option<No> + Send + Sync + 'static,
    f: impl FnOnce(&Path, &Made0, &mut Engine, &Said),
) {
    let dir = folder("fifth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let (s, stop, said) = (made_up(mood), AtomicBool::new(false), Said::default());
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    f(&root, &s, &mut e, &said);
}
fn tree(s: &Made0) -> String {
    show(s.on().files())
}

/// Moved out of a folder here, while somebody deleted that folder online. (A single file survives this.)
#[test]
fn a_folder_moved_out_here_survives_the_delete_of_where_it_was() {
    with(
        |_, _| None,
        |root, s, e, said| {
            fs::create_dir_all(root.join("old/photos")).unwrap();
            fs::create_dir(root.join("keep")).unwrap();
            fs::write(root.join("old/photos/a.jpg"), "a").unwrap();
            fs::write(root.join("old/b.jpg"), "b").unwrap();
            assert!(super::settle(e));
            fs::rename(root.join("old/photos"), root.join("keep/photos")).unwrap();
            fs::rename(root.join("old/b.jpg"), root.join("keep/b.jpg")).unwrap();
            let old = s.on().find("old").unwrap();
            s.on().delete(old);
            said.lock().unwrap().clear();
            e.dirty = None;
            assert!(super::settle(e));
            let l = local(root);
            assert!(l.contains_key("keep/b.jpg"), "the single file: {}", show(l));
            assert!(
                l.contains_key("keep/photos/a.jpg"),
                "here: {}\nonline: {}\n{:?}",
                show(l),
                tree(s),
                said.lock().unwrap()
            );
        },
    );
}

/// The other way round: moved out online, and the folder deleted here.
#[test]
fn a_folder_moved_out_online_survives_the_delete_of_where_it_was() {
    with(
        |_, _| None,
        |root, s, e, _| {
            fs::create_dir_all(root.join("old/photos")).unwrap();
            fs::create_dir(root.join("keep")).unwrap();
            fs::write(root.join("old/photos/a.jpg"), "a").unwrap();
            fs::write(root.join("old/b.jpg"), "b").unwrap();
            assert!(super::settle(e));
            {
                let mut on = s.on();
                let keep = on.find("keep").unwrap();
                for n in ["photos", "b.jpg"] {
                    let id = on.find(&format!("old/{n}")).unwrap();
                    on.mv(id, keep, n);
                }
            }
            fs::remove_dir_all(root.join("old")).unwrap();
            e.dirty = None;
            assert!(super::settle(e));
            let on = tree(s);
            assert!(on.contains("keep/b.jpg"), "the single file: {on}");
            assert!(on.contains("keep/photos/a.jpg"), "{on}");
        },
    );
}

/// A long download over a line that breaks, while the server answers otherwise: does it ever go on where it was?
#[test]
fn a_download_that_was_cut_off_goes_on() {
    static CUT: AtomicBool = AtomicBool::new(true);
    with(
        |_, w| (w == "body" && CUT.load(Ordering::Relaxed)).then(|| No::Offline("cut off".into())),
        |root, s, e, _| {
            s.on().add(TOP_ID, "film", Some(vec![b'x'; 1000]), 5, true);
            e.dirty = None;
            let _ = e.pass(false, false);
            let had = |root: &Path| {
                let l = local(root);
                l.iter()
                    .filter(|(n, _)| n.ends_with(".part"))
                    .map(|(_, t)| t.as_ref().unwrap().len())
                    .sum::<usize>()
            };
            assert_eq!(had(root), 500, "after the first try");
            // (30 seconds later, before it may be tried again)
            let _ = e.pass(false, false);
            assert_eq!(had(root), 500, "after a pass in between");
        },
    );
}

/// Replaced online by another file that was renamed to its name, and the connection breaks right then.
#[test]
fn what_stepped_aside_doesnt_come_back_under_an_odd_name() {
    static OFF: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
    with(
        |b, w| {
            // (0: all is well, 1: it goes away at the next download, 2: away)
            if b && w == "get" && OFF.load(Ordering::Relaxed) == 1 {
                OFF.store(2, Ordering::Relaxed);
            }
            (OFF.load(Ordering::Relaxed) == 2).then(|| No::Offline("cut".into()))
        },
        |root, s, e, _| {
            fs::write(root.join("a.txt"), "old").unwrap();
            fs::write(root.join("b.txt"), "new").unwrap();
            assert!(super::settle(e));
            {
                let mut on = s.on();
                let (a, b) = (on.find("a.txt").unwrap(), on.find("b.txt").unwrap());
                on.delete(a);
                on.mv(b, TOP_ID, "a.txt");
                on.add(TOP_ID, "c.txt", Some(b"c".to_vec()), 5, true);
            }
            OFF.store(1, Ordering::Relaxed);
            assert!(e.pass(false, false).is_err());
            OFF.store(0, Ordering::Relaxed);
            e.waits.all_now();
            e.dirty = None;
            assert!(super::settle(e));
            assert_eq!(tree(s), "a.txt=new  c.txt=c");
        },
    );
}

/// A file being written all the time, on a drive without lasting numbers, and a delete elsewhere.
#[test]
fn a_file_thats_always_written_to_doesnt_hold_back_every_delete() {
    with(
        |_, _| None,
        |root, s, e, said| {
            let mut d = Disk::new(root);
            d.steady = false;
            e.disk = Arc::new(d);
            fs::write(root.join("gone.txt"), "x").unwrap();
            fs::create_dir(root.join("logs")).unwrap();
            assert!(super::settle(e));
            said.lock().unwrap().clear();
            fs::remove_file(root.join("gone.txt")).unwrap();
            e.set.settle = Duration::from_secs(3);
            for n in 0..20 {
                fs::write(root.join("logs/log"), format!("line {n}")).unwrap();
                e.dirty = None;
                e.pass(false, false).unwrap();
            }
            let said = said.lock().unwrap();
            assert!(
                !tree(s).contains("gone.txt"),
                "still online: {}, and said: {said:?}",
                tree(s)
            );
        },
    );
}

/// A new folder that gets the number of a deleted one is a new folder, not that one (which may be shared).
#[test]
fn a_new_folder_isnt_the_deleted_one() {
    use std::os::unix::fs::MetadataExt;
    let me = std::env::current_exe().unwrap();
    let dir = me.with_file_name(format!("dd-fifth-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    let (mut same, mut taken) = (false, false);
    for n in 0..20 {
        let old = root.join(format!("shared {n}"));
        fs::create_dir(&old).unwrap();
        fs::write(old.join("x"), "for all").unwrap();
        e.dirty = None;
        assert!(super::settle(&mut e));
        let id = s.on().find(&format!("shared {n}")).unwrap();
        let ino = fs::metadata(&old).unwrap().ino();
        fs::remove_dir_all(&old).unwrap();
        let new = root.join(format!("private {n}"));
        fs::create_dir(&new).unwrap();
        fs::write(new.join("diary"), "for me").unwrap();
        same |= fs::metadata(&new).unwrap().ino() == ino;
        e.dirty = None;
        assert!(super::settle(&mut e));
        taken |= s.on().find(&format!("private {n}")) == Some(id);
    }
    let _ = fs::remove_dir_all(&dir);
    println!("number given out again: {same}");
    assert!(!taken, "the private folder is the shared one on the server");
}

/// The power went in the middle of putting a newer one over a file that had just been edited.
#[test]
fn an_edit_thats_found_again_is_told_of() {
    with(
        |_, _| None,
        |root, s, e, said| {
            fs::write(root.join("a.txt"), "one").unwrap();
            assert!(super::settle(e));
            let id = s.on().find("a.txt").unwrap();
            fs::write(root.join(format!(".~dd-{id}-abc.swap")), "my edit").unwrap();
            said.lock().unwrap().clear();
            e.dirty = None;
            assert!(super::settle(e));
            let l = local(root);
            let said = said.lock().unwrap();
            assert!(l.values().any(|t| t.as_deref() == Some(b"my edit")));
            let told = said.iter().any(|e| matches!(e, Event::KeptBoth(..)));
            assert!(told, "{} and said: {said:?}", show(l));
        },
    );
}

/// The same, started once (as "sync now" does): six passes, a few seconds apart, and then it says that it's done.
#[test]
fn a_file_that_didnt_come_is_told_of() {
    with(
        |_, w| (w == "body").then(|| No::Offline("cut off".into())),
        |root, s, e, said| {
            s.on().add(TOP_ID, "film", Some(vec![b'x'; 1000]), 5, true);
            let mut last = None;
            for _ in 0..6 {
                last = Some(e.pass(false, false));
            }
            e.tell_waiting();
            let said = said.lock().unwrap();
            let told = |e: &Event| {
                matches!(e, Event::Blocked(..))
                    || matches!(e, Event::Trouble(t) if !t.starts_with('['))
            };
            assert!(
                local(root).contains_key("film") || said.iter().any(told),
                "{last:?}, and said: {said:?}"
            );
        },
    );
}

/// As `a_new_folder_isnt_the_deleted_one`, with a folder that somebody else shared: deleted here, it means "not on this
/// computer", and nobody's files in it go.
#[test]
fn a_new_folder_in_place_of_a_shared_one_deletes_nothing_for_others() {
    use std::os::unix::fs::MetadataExt;
    // (a number isn't given out again each time)
    for again in std::iter::once(false).chain([true; 40]) {
        let me = std::env::current_exe().unwrap();
        let dir = me.with_file_name(format!("dd-fifth-shared-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("files");
        fs::create_dir_all(&root).unwrap();
        let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
        let say = |_: Event| {};
        let mut e = engine(&dir, &s, &stop, &say);
        let team = s.on().add(TOP_ID, "team", None, 0, true);
        s.on()
            .add(team, "plan", Some(b"everybody's".to_vec()), 5, true);
        s.on().things.get_mut(&team).unwrap().mount = "shared";
        assert!(super::settle(&mut e));
        let ino = fs::metadata(root.join("team")).unwrap().ino();
        fs::remove_dir_all(root.join("team")).unwrap();
        // (without a new folder first, to see that it's kept then)
        let mut same = false;
        if again {
            fs::create_dir(root.join("mine")).unwrap();
            fs::write(root.join("mine/diary"), "for me").unwrap();
            same = fs::metadata(root.join("mine")).unwrap().ino() == ino;
        }
        e.dirty = None;
        // (as it runs, not agreeing to any number of deletes)
        for _ in 0..3 {
            e.dirty = None;
            let r = e.pass(false, false);
            assert!(matches!(r, Ok(End::Done(_))), "{r:?}");
        }
        let on = tree(&s);
        let _ = fs::remove_dir_all(&dir);
        println!("new folder: {again}, same number: {same}, online: {on}");
        assert!(on.contains("plan"), "{on}");
    }
}
