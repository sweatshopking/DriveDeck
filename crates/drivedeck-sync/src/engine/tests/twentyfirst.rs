//! What the twenty-first round of reading tried.
use super::*;
use std::fs;
use std::sync::atomic::AtomicUsize;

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
    let how = c"size=12m";
    // SAFETY: as above
    unsafe { libc::mount(t, c(at).as_ptr(), t, 0, how.as_ptr().cast()) == 0 }
}
fn unmount(at: &Path) {
    // SAFETY: a valid C string
    unsafe { libc::umount2(c(at).as_ptr(), libc::MNT_DETACH) };
}

/// A folder that somebody shares, "Team", with 60 folders in it, gets another name here. Then one file in it changes online.
/// As on a real server, all in it says that it's shared. `rename`: whether it gets that other name first.
fn share_gets_a_name(rename: bool) -> usize {
    let dir = folder("twentyfirst");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let lists = std::sync::Arc::new(AtomicUsize::new(0));
    let l2 = lists.clone();
    let s = made_up(move |before, what| {
        if before && what == "list" {
            l2.fetch_add(1, Ordering::Relaxed);
        }
        None
    });
    {
        let mut on = s.on();
        let team = on.add(TOP_ID, "Team", None, 0, false);
        for n in 0..60 {
            let d = on.add(team, &format!("d{n}"), None, 0, false);
            on.add(d, "a.txt", Some(format!("{n}").into_bytes()), 5, true);
        }
        for t in on.things.values_mut().filter(|t| t.parent != 0) {
            t.mount = "shared";
        }
    }
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    let mut name = "Team";
    if rename {
        fs::rename(root.join("Team"), root.join("Team 2")).unwrap();
        name = "Team 2";
        for _ in 0..3 {
            later(&mut e).unwrap();
        }
        assert!(s.on().find("Team 2/d3/a.txt").is_some());
    }
    let rows = e.store.all().unwrap();
    let odd = rows.iter().filter(|r| r.mount != "shared").count();
    println!("{odd} of {} aren't remembered as shared", rows.len());
    lists.store(0, Ordering::Relaxed);
    {
        let mut on = s.on();
        let f = on.find(&format!("{name}/d3/a.txt")).unwrap();
        on.write(f, b"edited".to_vec(), 9, true);
    }
    for _ in 0..3 {
        e.pass(false, false).unwrap();
    }
    assert_eq!(
        fs::read(root.join(name).join("d3/a.txt")).unwrap(),
        b"edited"
    );
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    lists.load(Ordering::Relaxed)
}
#[test]
fn a_share_with_another_name_isnt_listed_all_over() {
    let (without, with) = (share_gets_a_name(false), share_gets_a_name(true));
    assert!(
        with <= without + 2,
        "{without} lists without, {with} with it"
    );
}

/// A storage of one's own that's only connected ("Ext") gets another name here. Later on its network drive leaves a file out
/// of one answer, as they do. What's in a storage outside is only gone when it's missing twice.
fn storage_leaves_one_out_once(rename: bool) -> bool {
    let dir = folder("twentyfirst");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let s = made_up(|_, _| None);
    {
        let mut on = s.on();
        let ext = on.add(TOP_ID, "Ext", None, 0, false);
        let sub = on.add(ext, "Sub", None, 0, false);
        on.add(sub, "a.txt", Some(b"a".to_vec()), 5, true);
        on.add(sub, "b.txt", Some(b"b".to_vec()), 5, true);
        for t in on.things.values_mut().filter(|t| t.parent != 0) {
            t.mount = "external";
        }
    }
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = list(&["/Ext", "/Mine"]);
    for _ in 0..4 {
        later(&mut e).unwrap();
    }
    let mut name = "Ext";
    if rename {
        fs::rename(root.join("Ext"), root.join("Mine")).unwrap();
        name = "Mine";
        for _ in 0..4 {
            later(&mut e).unwrap();
        }
        assert!(s.on().find("Mine/Sub/a.txt").is_some());
    }
    said.lock().unwrap().clear();
    let (sub, a, was) = {
        let mut on = s.on();
        let (sub, a) = (
            on.find(&format!("{name}/Sub")).unwrap(),
            on.find(&format!("{name}/Sub/a.txt")).unwrap(),
        );
        let was = on.things.remove(&a).unwrap();
        on.touch(sub);
        (sub, a, was)
    };
    e.pass(false, false).unwrap();
    let gone = !root.join(name).join("Sub/a.txt").exists();
    {
        let mut on = s.on();
        on.things.insert(a, was);
        on.touch(sub);
    }
    println!("{rename}: {:?}", told(&said));
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    gone
}
#[test]
fn a_storage_leaves_a_file_out_once() {
    assert!(!storage_leaves_one_out_once(false));
}
#[test]
fn a_storage_with_another_name_leaves_a_file_out_once() {
    assert!(!storage_leaves_one_out_once(true), "deleted here at once");
}

/// Two drives, and one number on both. Of the two files that have it, one is moved into a folder of its drive that doesn't
/// sync, the other one is deleted, before this program looks. `far`: which drive the one that's moved is on.
fn one_number_twice(far: bool) {
    use std::os::unix::fs::MetadataExt;
    let dir = folder("twentyfirst");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir(&root).unwrap();
    if !own_view() || !mount(&root) {
        return println!("may not mount anything here: not tried");
    }
    fs::create_dir_all(&usb).unwrap();
    assert!(mount(&usb));
    for d in ["near", "private", "usb/far", "usb/private"] {
        fs::create_dir(root.join(d)).unwrap();
    }
    for n in 0..20 {
        fs::write(root.join(format!("near/{n}.txt")), format!("{n}")).unwrap();
        fs::write(usb.join(format!("far/{n}.jpg")), format!("a picture {n}")).unwrap();
    }
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(e.disk.steady);
    e.scope = list(&["/near", "/usb/far"]);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    let ino = |p: &Path| fs::metadata(p).unwrap().ino();
    let pair = (0..400).find_map(|x| {
        let (a, b) = (
            format!("near/{}.txt", x % 20),
            format!("usb/far/{}.jpg", x / 20),
        );
        (ino(&root.join(&a)) == ino(&root.join(&b))).then_some((a, b))
    });
    let (near, away) = pair.expect("no number twice: not tried");
    let (moved, to, deleted) = match far {
        true => (&away, "usb/private/kept", &near),
        false => (&near, "private/kept", &away),
    };
    fs::rename(root.join(moved), root.join(to)).unwrap();
    fs::remove_file(root.join(deleted)).unwrap();
    for _ in 0..6 {
        later(&mut e).unwrap();
    }
    let there = there(&s);
    let said = told(&said);
    drop(e);
    unmount(&usb);
    unmount(&root);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        there.contains(moved),
        "{moved} was only moved to where nothing syncs, and is deleted online: {said:?}"
    );
}
#[test]
fn one_number_twice_and_the_near_one_moved_to_where_nothing_syncs() {
    one_number_twice(false);
}
#[test]
fn one_number_twice_and_the_far_one_moved_to_where_nothing_syncs() {
    one_number_twice(true);
}

/// A file is deleted here. Before this program looks, an old one on another drive is moved to where it syncs, and that one has
/// the same number. They have nothing to do with each other: the deleted one has to be in the server's recycle bin.
#[test]
fn one_deleted_and_an_old_one_on_another_drive_with_its_number_comes_in() {
    use std::os::unix::fs::MetadataExt;
    let dir = folder("twentyfirst");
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
        fs::write(root.join(format!("near/{n}.txt")), format!("{n}")).unwrap();
        fs::write(
            usb.join(format!("private/{n}.jpg")),
            format!("a picture {n}"),
        )
        .unwrap();
    }
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = list(&["/near", "/usb/far"]);
    fs::write(usb.join("far/x"), "x").unwrap();
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    let ino = |p: &Path| fs::metadata(p).unwrap().ino();
    let pair = (0..400).find_map(|x| {
        let (a, b) = (
            format!("near/{}.txt", x % 20),
            format!("usb/private/{}.jpg", x / 20),
        );
        (ino(&root.join(&a)) == ino(&root.join(&b))).then_some((x % 20, a, b))
    });
    let (n, near, away) = pair.expect("no number twice: not tried");
    fs::remove_file(root.join(&near)).unwrap();
    fs::rename(root.join(&away), root.join("usb/far/old.jpg")).unwrap();
    for _ in 0..6 {
        later(&mut e).unwrap();
    }
    let trash = s.on().trash.clone();
    let said = told(&said);
    drop(e);
    unmount(&usb);
    unmount(&root);
    fs::remove_dir_all(dir).unwrap();
    assert!(
        trash.contains(&n.to_string().into_bytes()),
        "{near}: {said:?}"
    );
}

/// The server can't rename something for now (somebody has it open there), and then it can. That's told each time, as the app
/// takes it off its list when it was moved after all.
#[test]
fn held_back_again_is_told_again() {
    let dir = folder("twentyfirst");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let shut = std::sync::Arc::new(AtomicBool::new(false));
    let s2 = shut.clone();
    let s = made_up(move |before, what| {
        let is = before && what == "rename" && s2.load(Ordering::Relaxed);
        is.then_some(No::Locked)
    });
    fs::write(root.join("Plan.odt"), "x").unwrap();
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    let mut held = |from: &str, to: &str| {
        said.lock().unwrap().clear();
        fs::rename(root.join(from), root.join(to)).unwrap();
        shut.store(true, Ordering::Relaxed);
        for _ in 0..3 {
            later(&mut e).unwrap();
        }
        let n = told(&said);
        let n = n.iter().filter(|e| matches!(e, Event::Blocked(..))).count();
        shut.store(false, Ordering::Relaxed);
        for _ in 0..3 {
            later(&mut e).unwrap();
        }
        assert!(s.on().find(to).is_some());
        n
    };
    let first = held("Plan.odt", "Plan 2.odt");
    held("Plan 2.odt", "Plan.odt");
    let again = held("Plan.odt", "Plan 3.odt");
    assert!(first > 0);
    assert!(again > 0, "told {first} times, then {again}");
    drop(e);
    fs::remove_dir_all(dir).unwrap();
}

/// A file that can't sync for its name is in a folder that gets another name, and then its old one. The app forgets what it
/// had to say of anything in the folder each time (`placed` in the app's core), as it's to be told again.
#[test]
fn what_cant_sync_in_a_folder_that_goes_and_comes_back_is_told_again() {
    let dir = folder("twentyfirst");
    let root = dir.join("files");
    fs::create_dir_all(root.join("Trip")).unwrap();
    fs::write(root.join("Trip/a.txt"), "a").unwrap();
    fs::write(root.join("Trip/a\\b.txt"), "x").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    for _ in 0..3 {
        later(&mut e).unwrap();
    }
    for (from, to) in [("Trip", "Trip 2"), ("Trip 2", "Trip")] {
        fs::rename(root.join(from), root.join(to)).unwrap();
        for _ in 0..3 {
            later(&mut e).unwrap();
        }
    }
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
    assert_eq!(listed, ["Trip/a\\b.txt"], "{said:?}");
}

/// As in the nineteenth ("a guest a step behind"), only that what's here in the new folder's place waits for longer, as somebody
/// has the file that it became open on the server. `inside`: the new folder has a file in it. How often does it say that it
/// begins with something, once all that can be done is done?
fn waits_for_a_place(inside: bool) -> usize {
    let dir = folder("twentyfirst");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    for f in ["a", "x"] {
        fs::write(root.join(f), f).unwrap();
    }
    let shut = std::sync::Arc::new(AtomicBool::new(false));
    let s2 = shut.clone();
    let s = made_up(move |before, what| {
        let is = before && what == "get" && s2.load(Ordering::Relaxed);
        is.then_some(No::Locked)
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.guest(true);
    e.set.patience = Duration::ZERO;
    assert!(settle(&mut e));
    {
        let mut on = s.on();
        let a = on.find("a").unwrap();
        on.mv(a, TOP_ID, "b");
        let n = on.add(TOP_ID, "a", None, 0, false);
        if inside {
            on.add(n, "f.txt", Some(b"new".to_vec()), 1_900_000_000, true);
        }
        on.write(a, b"a, edited".to_vec(), 1_900_000_001, true);
    }
    shut.store(true, Ordering::Relaxed);
    fs::write(root.join("b"), "a, ed").unwrap();
    for _ in 0..4 {
        e.dirty = None;
        e.pass(false, false).unwrap();
    }
    said.lock().unwrap().clear();
    for _ in 0..8 {
        e.pass(false, false).unwrap();
    }
    if std::env::var("DD_SAY").is_ok() {
        said.lock().unwrap().iter().for_each(|e| println!("{e:?}"));
    }
    let said = told(&said);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    said.iter().filter(|e| matches!(e, Event::Starting)).count()
}
#[test]
fn a_folder_waits_for_a_place_quietly() {
    assert_eq!(waits_for_a_place(false), 0);
}
#[test]
fn a_folder_with_a_file_in_it_waits_for_a_place_quietly() {
    assert_eq!(waits_for_a_place(true), 0);
}

/// Everything syncs, and of a storage that's only connected ("NAS") just the folder "Work" is ticked. Some of it is still here
/// from the time when all of it was ticked. Then both sides are joined anew, as whenever the ticks are others (`again`), or
/// for the first time. What isn't ticked may not go there.
fn joined_with_leftovers(again: bool, rules: &[&str], top: &str) -> (String, Vec<Event>) {
    let dir = folder("twentyfirst");
    let root = dir.join("files");
    let nas = root.join(top);
    fs::create_dir_all(nas.join("Films")).unwrap();
    let s = made_up(|_, _| None);
    {
        let mut on = s.on();
        let mut at = TOP_ID;
        for n in top.split('/') {
            at = on.add(at, n, None, 0, false);
        }
        on.things.get_mut(&at).unwrap().mount = "external";
        for d in ["Work", "Films"] {
            let i = on.add(at, d, None, 0, false);
            on.things.get_mut(&i).unwrap().mount = "external";
            let f = on.add(i, "a.txt", Some(b"a".to_vec()), 5, true);
            on.things.get_mut(&f).unwrap().mount = "external";
        }
    }
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope = list(rules);
    if again {
        assert!(settle(&mut e));
    }
    // (deleted online since, or never there)
    fs::write(nas.join("old.txt"), "old").unwrap();
    fs::write(nas.join("Films/old.mkv"), "old film").unwrap();
    if again {
        for _ in 0..3 {
            later(&mut e).unwrap();
        }
        assert!(!s.on().files().keys().any(|p| p.contains("old")));
        e.resync().unwrap();
    }
    said.lock().unwrap().clear();
    for _ in 0..5 {
        later(&mut e).unwrap();
    }
    if std::env::var("DD_SAY").is_ok() {
        said.lock().unwrap().iter().for_each(|e| println!("{e:?}"));
        for r in e.store.all().unwrap() {
            println!("{} {} {} {:?} {}", r.key, r.parent, r.name, r.mount, r.top);
        }
    }
    let up = show(s.on().files());
    let said = told(&said);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    (up, said)
}
#[test]
fn leftovers_in_a_storage_when_joined_anew() {
    let (up, said) = joined_with_leftovers(true, &["/*", "/NAS/Work"], "NAS");
    assert!(!up.contains("old"), "{up} {said:?}");
}
#[test]
fn leftovers_in_a_storage_in_a_ticked_folder_when_joined_anew() {
    let (up, said) = joined_with_leftovers(true, &["/Mine", "/Mine/NAS/Work"], "Mine/NAS");
    assert!(!up.contains("old"), "{up} {said:?}");
}
#[test]
fn leftovers_in_a_storage_when_joined_for_the_first_time() {
    let (up, said) = joined_with_leftovers(false, &["/*", "/NAS/Work"], "NAS");
    assert!(!up.contains("old"), "{up} {said:?}");
}

/// How long renames take in a big folder. (Only to be read: DD_BIG says how many files are in it.)
#[test]
fn how_long_many_new_names_take_in_a_big_folder() {
    let Some(all) = std::env::var("DD_BIG")
        .ok()
        .and_then(|n| n.parse::<usize>().ok())
    else {
        return;
    };
    let dir = folder("twentyfirst");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let s = made_up(|_, _| None);
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    fs::create_dir(root.join("few")).unwrap();
    (0..500).for_each(|n| fs::write(root.join(format!("few/{n}")), "x").unwrap());
    assert!(settle(&mut e));
    // (the rest is only remembered, in a folder that nobody looks into)
    fs::create_dir(root.join("many")).unwrap();
    e.dirty = None;
    assert!(settle(&mut e));
    let rows = e.store.all().unwrap();
    let many = rows.iter().find(|r| r.name == "many").unwrap().key;
    let one = rows.iter().find(|r| r.name == "7").unwrap().clone();
    let store = &e.store;
    store
        .together(|| {
            (0..all).try_for_each(|n| {
                let r = Row {
                    key: 0,
                    parent: many,
                    name: format!("m{n}"),
                    ..one.clone()
                };
                store.put(&r).map(drop)
            })
        })
        .unwrap();
    (0..500).for_each(|n| {
        fs::rename(
            root.join(format!("few/{n}")),
            root.join(format!("few/n{n}")),
        )
        .unwrap()
    });
    e.dirty = Some(HashSet::from([PathBuf::from("few")]));
    let begin = Instant::now();
    let r = e.pass(true, false);
    println!("{all} files, 500 new names: {:?} {r:?}", begin.elapsed());
    assert!(s.on().find("few/n7").is_some());
    drop(e);
    fs::remove_dir_all(dir).unwrap();
}

/// A file is deleted here, and right then somebody moves the folder that it's in online, and the server's answer never comes.
/// What nobody deleted online after all has to be seen there: it's here, too, in the end.
#[test]
fn deleted_here_while_its_folder_is_moved_online_and_no_answer() {
    let dir = folder("twentyfirst");
    let root = dir.join("files");
    fs::create_dir_all(root.join("A")).unwrap();
    for f in ["A/a.txt", "A/b.txt"] {
        fs::write(root.join(f), f).unwrap();
    }
    let cut = std::sync::Arc::new(AtomicBool::new(false));
    let c2 = cut.clone();
    let s = made_up(move |before, what| {
        let is = before && what == "delete" && c2.swap(false, Ordering::Relaxed);
        is.then(|| No::Offline("cut".into()))
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::remove_file(root.join("A/a.txt")).unwrap();
    cut.store(true, Ordering::Relaxed);
    let _ = later(&mut e);
    {
        let mut on = s.on();
        let a = on.find("A").unwrap();
        on.mv(a, TOP_ID, "B");
    }
    for _ in 0..6 {
        let _ = later(&mut e);
    }
    let (here, there) = (show(local(&root)), show(s.on().files()));
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(here, there, "{:?}", told(&said));
}
