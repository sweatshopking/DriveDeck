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
#[allow(dead_code)]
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
