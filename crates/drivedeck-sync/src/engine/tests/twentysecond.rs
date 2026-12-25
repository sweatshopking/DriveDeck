//! What the twenty-second round of reading tried.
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
/// (as in the nineteenth)
fn own_view() -> bool {
    let none = std::ptr::null();
    let how = libc::MS_REC | libc::MS_PRIVATE;
    // SAFETY: plain calls with valid C strings
    unsafe {
        libc::unshare(libc::CLONE_NEWNS) == 0
            && libc::mount(none, c"/".as_ptr(), none, how, none.cast()) == 0
    }
}
fn mount(at: &Path) -> bool {
    let t = c"tmpfs".as_ptr();
    // SAFETY: as above
    unsafe { libc::mount(t, c(at).as_ptr(), t, 0, c"size=12m".as_ptr().cast()) == 0 }
}
fn unmount(at: &Path) {
    // SAFETY: a valid C string
    unsafe { libc::umount2(c(at).as_ptr(), libc::MNT_DETACH) };
}
/// A storage that's only connected, "NAS", with these folders in it.
fn nas(s: &Made0, dirs: &[&str]) {
    let mut on = s.on();
    let at = on.add(TOP_ID, "NAS", None, 0, false);
    on.things.get_mut(&at).unwrap().mount = "external";
    for d in dirs {
        let i = on.add(at, d, None, 0, false);
        on.things.get_mut(&i).unwrap().mount = "external";
        let f = on.add(i, "a.txt", Some(b"a".to_vec()), 5, true);
        on.things.get_mut(&f).unwrap().mount = "external";
    }
}

/// A storage is connected to the server, of which only "Work" is ticked. Before this program hears of that, somebody makes the
/// same folders here and moves a file that did sync into the one that isn't ticked. That's no wish to delete it online.
fn moved_into_what_isnt_ticked(folder_too: bool) {
    let dir = folder("twentysecond");
    let root = dir.join("files");
    fs::create_dir_all(root.join("Trip")).unwrap();
    fs::write(root.join("dear.txt"), "dear").unwrap();
    fs::write(root.join("Trip/photo"), "photo").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = list(&["/*", "/NAS/Work"]);
    assert!(settle(&mut e));
    nas(&s, &["Work", "Films"]);
    for d in ["Work", "Films"] {
        fs::create_dir_all(root.join("NAS").join(d)).unwrap();
    }
    let (what, text) = match folder_too {
        true => ("Trip", "Trip/photo"),
        false => ("dear.txt", "dear.txt"),
    };
    fs::rename(root.join(what), root.join("NAS/Films").join(what)).unwrap();
    // (as the watch tells it)
    let mut seen = Vec::new();
    e.dirty = Some(HashSet::from([PathBuf::new()]));
    for n in 0..4 {
        let r = e.pass(false, false).unwrap();
        seen.push((n, r, s.on().find(text).is_some()));
        if std::env::var("DD_SAY").is_ok() {
            println!(
                "--- {n}: {:?} dirty {:?} skipped {:?} stuck {:?}",
                seen.last(),
                e.dirty,
                e.skipped,
                e.stuck
            );
            for r in e.store.all().unwrap() {
                println!("{} {} {} {:?} {}", r.key, r.parent, r.name, r.mount, r.top);
            }
            said.lock().unwrap().iter().for_each(|e| println!("{e:?}"));
            said.lock().unwrap().clear();
        }
        // (something else happens at the top)
        fs::write(root.join(format!("{n}.txt")), "x").unwrap();
        let t = std::time::SystemTime::now() - Duration::from_secs(60);
        let f = fs::File::options()
            .write(true)
            .open(root.join(format!("{n}.txt")));
        f.unwrap().set_modified(t).unwrap();
        if let Some(d) = &mut e.dirty {
            d.insert(PathBuf::new());
        }
    }
    let up = s.on().find(text).is_some();
    let trash = s.on().trash.len();
    let said = told(&said);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        up,
        "deleted online ({trash} in the bin): {seen:?} {said:#?}"
    );
}
#[test]
fn a_file_moved_into_what_isnt_ticked_as_its_storage_is_connected() {
    moved_into_what_isnt_ticked(false);
}
#[test]
fn a_folder_moved_into_what_isnt_ticked_as_its_storage_is_connected() {
    moved_into_what_isnt_ticked(true);
}

/// The same with a file that's moved right into the storage: what isn't ticked may not go there, a known one neither.
#[test]
fn a_known_file_moved_into_a_storage_as_its_connected() {
    let dir = folder("twentysecond");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("dear.txt"), "dear").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = list(&["/*", "/NAS/Work"]);
    assert!(settle(&mut e));
    nas(&s, &["Work", "Films"]);
    fs::create_dir(root.join("NAS")).unwrap();
    fs::rename(root.join("dear.txt"), root.join("NAS/dear.txt")).unwrap();
    for _ in 0..4 {
        later(&mut e).unwrap();
    }
    let up = there(&s);
    let here = root.join("NAS/dear.txt").exists();
    let said = told(&said);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        up.iter().any(|p| p == "dear.txt"),
        "{up:?}, still here: {here}, {said:?}"
    );
}

/// Of a storage only what's in "Work/Deep" is ticked. Some of "Work" is still here, which is gone there. The same folder isn't
/// made there once the two are joined, as nothing in it syncs. So it isn't when they're joined, either.
#[test]
fn an_empty_folder_isnt_made_in_a_storage() {
    let dir = folder("twentysecond");
    let root = dir.join("files");
    fs::create_dir_all(root.join("NAS/Work")).unwrap();
    fs::write(root.join("NAS/Work/old.txt"), "old").unwrap();
    let s = made_up(|_, _| None);
    nas(&s, &["Films"]);
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = list(&["/*", "/NAS/Work/Deep"]);
    for _ in 0..4 {
        later(&mut e).unwrap();
    }
    let up = show(s.on().files());
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert!(!up.contains("Work"), "{up}");
}

/// A drive that takes NAS and nas for one name. The folder here is "nas", the storage online "NAS", and "Work" in it is ticked.
/// A file here that's new there belongs there. (One run by hand has to be enough for that.)
#[test]
fn a_storage_in_other_letters() {
    let dir = folder("twentysecond");
    let root = dir.join("files");
    fs::create_dir_all(root.join("nas/Work")).unwrap();
    fs::write(root.join("nas/Work/mine.txt"), "mine").unwrap();
    let s = made_up(|_, _| None);
    nas(&s, &["Work"]);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.rules.one_case = true;
    e.scope = list(&["/*", "/NAS/Work"]);
    e.dirty = None;
    for _ in 0..5 {
        if e.pass(false, false) == Ok(End::Done(false)) {
            break;
        }
    }
    let up = s.on().find("NAS/Work/mine.txt").is_some();
    later(&mut e).unwrap();
    let after = s.on().find("NAS/Work/mine.txt").is_some();
    let said = told(&said);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert!(up, "not sent (after another whole look: {after}): {said:?}");
}

/// A drive without lasting numbers (NFS, exFAT), and another one in it. A file is moved from the one into a folder of the
/// other that doesn't sync, or gets a name there that doesn't. That's no wish to delete it online.
fn to_the_other_drive(to: &str) {
    let dir = folder("twentysecond");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir(&root).unwrap();
    if !own_view() || !mount(&root) {
        return println!("may not mount anything here: not tried");
    }
    fs::create_dir_all(&usb).unwrap();
    assert!(mount(&usb));
    for d in ["near", "usb/far", "usb/private"] {
        fs::create_dir(root.join(d)).unwrap();
    }
    fs::write(root.join("near/a.txt"), "dear").unwrap();
    fs::write(root.join("near/b.txt"), "beside").unwrap();
    fs::write(usb.join("far/x.txt"), "there").unwrap();
    let old = std::time::SystemTime::now() - Duration::from_secs(5000);
    let f = fs::File::options()
        .write(true)
        .open(root.join("near/a.txt"));
    f.unwrap().set_modified(old).unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    Arc::get_mut(&mut e.disk).unwrap().steady = false;
    e.scope = list(&["/near", "/usb/far"]);
    e.scope.set_size(1000);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    // (as `mv` does it from one drive to another: a copy with its date, then the first one goes)
    fs::copy(root.join("near/a.txt"), root.join(to)).unwrap();
    let f = fs::File::options().write(true).open(root.join(to));
    f.unwrap().set_modified(old).unwrap();
    fs::remove_file(root.join("near/a.txt")).unwrap();
    for _ in 0..6 {
        later(&mut e).unwrap();
    }
    let up = there(&s);
    let said = told(&said);
    drop(e);
    unmount(&usb);
    unmount(&root);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        up.iter().any(|p| p == "near/a.txt"),
        "deleted online: {said:?}"
    );
}
#[test]
fn to_the_other_drive_where_nothing_syncs_without_lasting_numbers() {
    to_the_other_drive("usb/private/a.txt");
}
#[test]
fn to_the_other_drive_with_a_name_that_cant_sync_without_lasting_numbers() {
    to_the_other_drive("usb/far/a\\b.txt");
}

/// A file is too big for the server, which is told. It's deleted, and a small one gets its name: the app takes that name off
/// its list, as something was moved there. Then that one is too big, too. That has to be told.
#[test]
fn told_of_a_name_that_something_else_was_moved_to() {
    let dir = folder("twentysecond");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let shut = std::sync::Arc::new(AtomicBool::new(false));
    let s2 = shut.clone();
    let s = made_up(move |before, what| {
        let is = before && what == "put" && s2.load(Ordering::Relaxed);
        is.then_some(No::TooBig)
    });
    fs::write(root.join("small"), "s").unwrap();
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    shut.store(true, Ordering::Relaxed);
    fs::write(root.join("film"), "a big one").unwrap();
    later(&mut e).unwrap();
    fs::remove_file(root.join("film")).unwrap();
    later(&mut e).unwrap();
    fs::rename(root.join("small"), root.join("film")).unwrap();
    later(&mut e).unwrap();
    assert!(s.on().find("film").is_some());
    fs::write(root.join("film"), "another big one").unwrap();
    later(&mut e).unwrap();
    // (as the app keeps its list)
    let mut listed: Vec<String> = Vec::new();
    for e in told(&said) {
        match e {
            Event::Blocked(p, _) => listed.push(p),
            Event::Moved(_, a, b) => {
                listed.retain(|p| !p.starts_with(&format!("{a}/")) && *p != a && *p != b)
            }
            _ => {}
        }
    }
    let said = told(&said);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(listed, ["film"], "{said:?}");
}

/// Renamed online, and here something that doesn't sync has the new name, twice. The app forgets it when it was moved after all.
#[test]
fn held_back_here_again_is_told_again() {
    let dir = folder("twentysecond");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("Plan"), "x").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    let mut name = |from: &str, to: &str, held: bool| {
        said.lock().unwrap().clear();
        if held {
            std::os::unix::fs::symlink("/nowhere", root.join(to)).unwrap();
        }
        {
            let mut on = s.on();
            let id = on.find(from).unwrap();
            on.mv(id, TOP_ID, to);
        }
        for _ in 0..3 {
            later(&mut e).unwrap();
        }
        let n = told(&said);
        let n = n.iter().filter(|e| matches!(e, Event::Blocked(..))).count();
        if held {
            fs::remove_file(root.join(to)).unwrap();
        }
        for _ in 0..3 {
            later(&mut e).unwrap();
        }
        assert!(root.join(to).exists());
        n
    };
    let first = name("Plan", "Plan 2", true);
    name("Plan 2", "Plan", false);
    let again = name("Plan", "Plan 2", true);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert!(first > 0);
    println!("told {first} {again}");
    assert!(again > 0, "told {first} times, then {again}");
}

/// The power went in the middle of a download, and what somebody wrote is still there under a hidden name. The file that it
/// belongs to is remembered without a name, as another one has taken it (see `Store::put`).
#[test]
fn an_edit_that_a_power_cut_left_of_one_that_lost_its_name() {
    let dir = folder("twentysecond");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    // (as in `run`)
    Arc::get_mut(&mut e.disk).unwrap().own = "1a2b3c-".into();
    assert!(settle(&mut e));
    let r = e.store.all().unwrap()[0].clone();
    // (moved to b.txt on both sides, and a new a.txt was settled first)
    fs::rename(root.join("a.txt"), root.join("b.txt")).unwrap();
    fs::write(root.join("a.txt"), "new").unwrap();
    let new = {
        let mut on = s.on();
        on.mv(r.id, TOP_ID, "b.txt");
        on.add(TOP_ID, "a.txt", Some(b"new".to_vec()), 5, true)
    };
    let i = s.on().item(new);
    let (hash, stat) = e.disk.hash(Path::new("a.txt"), &|| false).unwrap();
    let taken = Row {
        key: 0,
        id: new,
        stat,
        hash: Some(hash),
        sum: Some(hash),
        size: 3,
        etag: i.etag,
        mtime: 5,
        ..r.clone()
    };
    assert_eq!(e.store.put(&taken).unwrap().1, Some(r.key));
    let half = format!(".~dd-1a2b3c-{}-abc.swap", r.id);
    fs::write(root.join(half), "my edit").unwrap();
    said.lock().unwrap().clear();
    for _ in 0..4 {
        later(&mut e).unwrap();
    }
    let all = fs::read_dir(&root).unwrap().map(|f| f.unwrap());
    let edit = all.filter(|f| fs::read(f.path()).unwrap() == b"my edit");
    let edit: Vec<String> = edit
        .map(|f| f.file_name().to_string_lossy().into_owned())
        .collect();
    let said = told(&said);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        edit.len() == 1 && !edit[0].starts_with('.'),
        "it's in {edit:?}, and that was told: {said:?}"
    );
}

/// Two drives, and one number on both. One file is deleted, and an old one with its number, on the other drive, comes in and
/// can't be sent. The deleted one goes online all the same.
#[test]
fn a_delete_doesnt_wait_for_one_on_another_drive() {
    use std::os::unix::fs::MetadataExt;
    let dir = folder("twentysecond");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir(&root).unwrap();
    if !own_view() || !mount(&root) {
        return println!("may not mount anything here: not tried");
    }
    fs::create_dir_all(&usb).unwrap();
    assert!(mount(&usb));
    for d in ["near", "usb/far", "usb/private"] {
        fs::create_dir(root.join(d)).unwrap();
    }
    for n in 0..20 {
        fs::write(usb.join(format!("private/{n}.jpg")), format!("pic {n}")).unwrap();
        fs::write(root.join(format!("near/{n}.txt")), format!("{n}")).unwrap();
    }
    let shut = std::sync::Arc::new(AtomicBool::new(false));
    let s2 = shut.clone();
    let s = made_up(move |before, what| {
        let is = before && what == "put" && s2.load(Ordering::Relaxed);
        is.then_some(No::TooBig)
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = list(&["/near", "/usb/far"]);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    let ino = |p: &Path| fs::metadata(p).unwrap().ino();
    let pair = (0..400).find_map(|x| {
        let (a, b) = (
            format!("near/{}.txt", x % 20),
            format!("usb/private/{}.jpg", x / 20),
        );
        (ino(&root.join(&a)) == ino(&root.join(&b))).then_some((a, b))
    });
    let (near, away) = pair.expect("no number twice: not tried");
    shut.store(true, Ordering::Relaxed);
    fs::remove_file(root.join(&near)).unwrap();
    fs::rename(root.join(&away), root.join("usb/far/old.jpg")).unwrap();
    for _ in 0..6 {
        later(&mut e).unwrap();
    }
    let up = there(&s);
    let said = told(&said);
    drop(e);
    unmount(&usb);
    unmount(&root);
    fs::remove_dir_all(dir).unwrap();
    assert!(!up.contains(&near), "{near} is still online: {said:?}");
}
