//! What the sixth review found.
use super::*;

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}
fn binned(text: &[u8]) -> bool {
    let d = drivedeck_core::core::data_home().join("Trash/files");
    local(&d).values().any(|t| t.as_deref() == Some(text))
}
fn c(p: &Path) -> std::ffi::CString {
    std::ffi::CString::new(p.to_str().unwrap()).unwrap()
}
/// A view of the drives that only this test's own thread has.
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
    unsafe { libc::mount(t, c(at).as_ptr(), t, 0, std::ptr::null()) == 0 }
}
fn bind(from: &Path, at: &Path) -> bool {
    let none = std::ptr::null();
    // SAFETY: as above
    unsafe {
        libc::mount(
            c(from).as_ptr(),
            c(at).as_ptr(),
            none,
            libc::MS_BIND,
            none.cast(),
        ) == 0
    }
}
fn unmount(at: &Path) {
    // SAFETY: as above
    unsafe { libc::umount2(c(at).as_ptr(), libc::MNT_DETACH) };
}
fn again(e: &mut Engine) -> Got<End> {
    e.dirty = None;
    e.pass(false, false)
}

/// A folder that syncs from the computer's own drive. Then a drive is mounted right there for the first time, with
/// something else on it: nobody deleted what was in the folder (it's even still there, underneath).
#[test]
fn a_drive_is_mounted_over_a_folder_for_the_first_time() {
    let dir = folder("seventh");
    let (root, usb) = (dir.join("files"), dir.join("files/photos"));
    fs::create_dir_all(&usb).unwrap();
    if !own_view() {
        return println!("may not mount anything here: not tried");
    }
    for n in 0..30 {
        fs::write(usb.join(format!("photo {n}")), format!("{n}")).unwrap();
        fs::write(root.join(format!("other {n}")), format!("{n}")).unwrap();
    }
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    assert_eq!(s.on().files().len(), 61);
    assert!(mount(&usb));
    fs::write(usb.join("one from before"), "x").unwrap();
    let mut r = Vec::new();
    for _ in 0..3 {
        r.push(again(&mut e));
    }
    let left = s
        .on()
        .files()
        .keys()
        .filter(|k| k.contains("/photo "))
        .count();
    unmount(&usb);
    let here = local(&usb).len();
    assert_eq!((left, here), (30, 30), "{r:?}");
}

/// A drive in the folder is unmounted, and the empty place where it was goes, too (udisks and autofs do that by
/// themselves, or the person clears it away). Its files are all still on it.
fn drive_gone_with_its_place(seen_between: bool) {
    let dir = folder("seventh");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir_all(&usb).unwrap();
    if !own_view() || !mount(&usb) {
        return println!("may not mount anything here: not tried");
    }
    for n in 0..30 {
        fs::write(usb.join(format!("photo {n}")), format!("{n}")).unwrap();
        fs::write(root.join(format!("other {n}")), format!("{n}")).unwrap();
    }
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    unmount(&usb);
    if seen_between {
        let _ = again(&mut e);
        assert_eq!(s.on().files().len(), 61);
    }
    fs::remove_dir(&usb).unwrap();
    let mut r = Vec::new();
    for _ in 0..3 {
        r.push(again(&mut e));
    }
    let left = s
        .on()
        .files()
        .keys()
        .filter(|k| k.contains("/photo "))
        .count();
    assert_eq!(left, 30, "{r:?}");
}
#[test]
fn a_drive_inside_goes_with_its_place() {
    drive_gone_with_its_place(false);
}
#[test]
fn a_drive_inside_goes_and_later_its_place() {
    drive_gone_with_its_place(true);
}

/// The synced folder knows capital letters, a drive mounted in it doesn't. Online there are two files that are one name
/// there.
fn two_in_one(texts: [&str; 2]) {
    // (DD_ON names the drive that ignores capital letters)
    let on = folder("seventh");
    fs::write(on.join("x"), "").unwrap();
    if !on.join("X").exists() || !own_view() {
        return println!("no such drive here: not tried");
    }
    let dir = Path::new("/tmp").join(on.file_name().unwrap());
    fs::remove_file(on.join("x")).unwrap();
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir_all(&usb).unwrap();
    fs::create_dir_all(&on).unwrap();
    assert!(bind(&on, &usb));
    fs::write(root.join("c.txt"), "c").unwrap();
    fs::write(usb.join("d.txt"), "d").unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |e: Event| println!("{e:?}");
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(!e.set.rules.one_case);
    assert!(super::settle(&mut e));
    let up = s.on().find("usb").unwrap();
    s.on().add(up, "Readme", Some(texts[0].into()), 5, true);
    s.on().add(up, "README", Some(texts[1].into()), 5, true);
    for _ in 0..4 {
        println!("{:?}", again(&mut e));
    }
    let is = (online(&s, "usb/Readme"), online(&s, "usb/README"));
    println!(
        "here: {}\nonline: {}",
        show(local(&root)),
        show(s.on().files())
    );
    unmount(&usb);
    let _ = fs::remove_dir_all(&on);
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(is, (Some(texts[0].into()), Some(texts[1].into())));
}
#[test]
fn two_names_that_are_one_on_a_drive_inside() {
    two_in_one(["one", "other"]);
}
#[test]
fn two_names_that_are_one_on_a_drive_inside_with_the_same_text() {
    two_in_one(["same", "same"]);
}

/// A program writes through a mapping (mmap). Linux only gives the file a new date with the first write to a page, until
/// that page went to the drive: what's written after a look has the same date as what was looked at.
#[test]
fn written_through_a_mapping_after_the_look() {
    use std::os::fd::AsRawFd;
    let me = std::env::current_exe().unwrap();
    let dir = me.with_file_name(format!("dd-seventh-map-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    let p = root.join("data.db");
    fs::write(&p, vec![b'a'; 4096]).unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    let f = fs::File::options().read(true).write(true).open(&p).unwrap();
    // SAFETY: the mapping is as long as the file, and only used in here
    let at = unsafe {
        let how = libc::PROT_READ | libc::PROT_WRITE;
        libc::mmap(
            std::ptr::null_mut(),
            4096,
            how,
            libc::MAP_SHARED,
            f.as_raw_fd(),
            0,
        )
    }
    .cast::<u8>();
    assert_ne!(at as isize, -1);
    // (a lock or a counter that's back to what it was)
    unsafe {
        at.write_volatile(b'b');
        at.write_volatile(b'a');
    }
    assert!(again(&mut e).is_ok());
    // the real edit
    unsafe {
        at.add(1).write_volatile(b'E');
        libc::munmap(at.cast(), 4096);
    }
    drop(f);
    for _ in 0..3 {
        let _ = again(&mut e);
    }
    let edit = fs::read(&p).unwrap();
    assert_eq!(edit[1], b'E');
    let up = online(&s, "data.db").as_ref() == Some(&edit);
    let _ = fs::remove_dir_all(&dir);
    assert!(up, "it never went up");
}

/// The synced folder is on a drive of its own, and nothing can be made at that drive's top (it's root's, as with
/// /data/Nextcloud): deleted files are copied over to the trash at home. Is a delete online carried out, and quietly?
fn no_trash_on_this_drive(files: &[&str], delete: &str) {
    let dir = folder("seventh");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    if !own_view() || !mount(&root) {
        return println!("may not mount anything here: not tried");
    }
    // SAFETY: getuid can't fail
    let uid = unsafe { libc::getuid() };
    fs::write(root.join(format!(".Trash-{uid}")), "").unwrap();
    for f in files {
        fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
        fs::write(root.join(f), format!("text of {f}")).unwrap();
    }
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let bad = Mutex::new(Vec::new());
    let say = |e: Event| match e {
        Event::Trouble(_) => {}
        e => bad.lock().unwrap().push(e),
    };
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    bad.lock().unwrap().clear();
    let id = s.on().find(delete).unwrap();
    s.on().delete(id);
    for _ in 0..6 {
        println!("{:?}", again(&mut e));
    }
    let left = local(&root).into_keys().filter(|k| k.starts_with(delete));
    let left: Vec<_> = left.collect();
    let said = std::mem::take(&mut *bad.lock().unwrap());
    let kept = files.iter().filter(|f| f.starts_with(delete));
    let kept = kept.filter(|f| binned(format!("text of {f}").as_bytes()));
    println!("{} in the trash; said: {said:#?}", kept.count());
    unmount(&root);
    let blocked = said.iter().any(|e| matches!(e, Event::Blocked(..)));
    assert_eq!((left.len(), blocked), (0, false), "still here: {left:?}");
}
#[test]
fn a_file_deleted_online_with_no_trash_on_this_drive() {
    no_trash_on_this_drive(&["a.txt", "b.txt", "c.txt"], "a.txt");
}
#[test]
fn a_folder_deleted_online_with_no_trash_on_this_drive() {
    no_trash_on_this_drive(&["d/1", "d/2", "d/3", "d/4", "d/5", "c.txt", "e.txt"], "d");
}

/// As `run::once` does it: six passes, and then "Sync with Nextcloud is complete".
fn told_after_six(e: &mut Engine, said: &Mutex<Vec<Event>>, path: &str) -> bool {
    for _ in 0..6 {
        let _ = e.pass(false, false);
    }
    e.tell_waiting();
    let said = said.lock().unwrap();
    println!(
        "{:?}",
        said.iter()
            .filter(|e| !matches!(e, Event::Trouble(_)))
            .collect::<Vec<_>>()
    );
    said.iter()
        .any(|e| matches!(e, Event::Blocked(p, _) if p == path))
}

/// The server lists a file and answers "404 not found" when it's asked for (its content is missing in the server's
/// storage).
#[test]
fn a_file_thats_listed_but_not_found_is_told_of() {
    let dir = folder("seventh");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    let s = made_up(|before, w| (before && w == "get").then_some(No::NotFound));
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    s.on().add(TOP_ID, "film", Some(b"film".to_vec()), 5, true);
    assert!(told_after_six(&mut e, &said, "film"));
}

/// Renamed here to a name that something online has which the settings leave out (too big).
#[test]
fn a_new_name_that_something_left_out_has_online_is_told_of() {
    let dir = folder("seventh");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope.set_size(8);
    s.on()
        .add(TOP_ID, "b.txt", Some(b"0123456789".to_vec()), 5, true);
    assert!(super::settle(&mut e));
    said.lock().unwrap().clear();
    e.said.clear();
    fs::rename(root.join("a.txt"), root.join("b.txt")).unwrap();
    e.dirty = None;
    let told = told_after_six(&mut e, &said, "a.txt") || told_after_six(&mut e, &said, "b.txt");
    println!("online: {}", show(s.on().files()));
    assert!(told);
}

/// The very first sync, into a folder that isn't made yet, on a drive that ignores capital letters. (DD_ON names it.)
#[test]
fn the_first_sync_into_a_folder_still_to_be_made_on_a_drive_that_ignores_capital_letters() {
    let dir = folder("seventh");
    let root = dir.join("files");
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    // (as `run::go` does it, once at the start)
    let cfg = drivedeck_core::core::ClientConfig::load(&dir);
    e.set.rules.one_case = crate::run::settings(&cfg, &root, false).rules.one_case;
    s.on().add(TOP_ID, "Readme", Some(b"one".to_vec()), 5, true);
    s.on()
        .add(TOP_ID, "README", Some(b"other".to_vec()), 5, true);
    for _ in 0..4 {
        println!("{:?}", again(&mut e));
    }
    println!(
        "here: {}\nonline: {}",
        show(local(&root)),
        show(s.on().files())
    );
    let n = s.on().files().len();
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(n, 2);
}

/// "Sync now" with another service in the folder, and a file that changed on both sides: it waits for that to settle, but
/// not that long. Is that said?
#[test]
fn both_changed_with_a_guest_started_once_is_told_of() {
    let dir = folder("seventh");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("a.txt"), "a").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.guest(true);
    assert!(super::settle(&mut e));
    said.lock().unwrap().clear();
    fs::write(root.join("a.txt"), "mine").unwrap();
    let id = s.on().find("a.txt").unwrap();
    s.on().write(id, b"theirs".to_vec(), 2_000_000_000, true);
    e.dirty = None;
    let told = told_after_six(&mut e, &said, "a.txt");
    println!(
        "here: {} online: {}",
        show(local(&root)),
        show(s.on().files())
    );
    assert!(told);
}

/// The synced folder is the top of a drive (XFS, F2FS, ZFS: there the top has the same number on every drive, and nothing
/// else is asked. tmpfs is the same in that). Another drive is there after a restart, with something else on it.
#[test]
fn another_drive_of_the_same_kind_at_the_same_place() {
    let dir = folder("seventh");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    if !own_view() || !mount(&root) {
        return println!("may not mount anything here: not tried");
    }
    for n in 0..30 {
        fs::write(root.join(format!("photo {n}")), format!("{n}")).unwrap();
    }
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    let a = e.disk.number().unwrap();
    drop(e);
    unmount(&root);
    assert!(mount(&root));
    fs::write(root.join("one from before"), "x").unwrap();
    let mut e = engine(&dir, &s, &stop, &say);
    println!("{a} / {}", e.disk.number().unwrap());
    let r = again(&mut e);
    let left = s
        .on()
        .files()
        .keys()
        .filter(|k| k.starts_with("photo "))
        .count();
    unmount(&root);
    assert_eq!(left, 30, "{r:?}");
}

/// The drive is an older copy of itself (a clone made with dd, or a snapshot of the volume that was put back): the same
/// number, the same file numbers, and older files. What's remembered is on another drive, and newer.
#[test]
fn an_older_clone_of_the_drive() {
    let dir = folder("seventh");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    for n in 0..30 {
        fs::write(root.join(format!("same {n}")), format!("{n}")).unwrap();
    }
    fs::write(root.join("a.txt"), "old").unwrap();
    let (s, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(super::settle(&mut e));
    let Some(then) = e.disk.token() else {
        return println!("no marks on this drive: not tried");
    };
    fs::write(root.join("a.txt"), "new work").unwrap();
    fs::write(root.join("c.txt"), "made later").unwrap();
    e.dirty = None;
    assert!(super::settle(&mut e));
    fs::write(root.join("a.txt"), "old").unwrap();
    fs::remove_file(root.join("c.txt")).unwrap();
    e.disk.set_token(&then);
    for _ in 0..3 {
        e.dirty = None;
        let _ = e.pass(false, false);
    }
    let is = (online(&s, "a.txt"), online(&s, "c.txt"));
    let _ = fs::remove_dir_all(&dir);
    let is = is.0.zip(is.1);
    assert_eq!(is, Some((b"new work".to_vec(), b"made later".to_vec())));
}
