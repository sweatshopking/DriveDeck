//! What the eighteenth round of reading tried.
use super::*;
use std::fs::{self, File};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicUsize;

fn later(e: &mut Engine) -> Got<End> {
    e.waits.all_now();
    e.dirty = None;
    e.pass(false, false)
}

fn quiet(said: &Mutex<Vec<Event>>) -> Vec<Event> {
    let all = said.lock().unwrap();
    let all = all.iter().filter(|e| !matches!(e, Event::Trouble(..)));
    all.cloned().collect()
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
/// A small drive of its own.
fn mount(at: &Path, how: &std::ffi::CStr) -> bool {
    let t = c"tmpfs".as_ptr();
    // SAFETY: as above
    unsafe { libc::mount(t, c(at).as_ptr(), t, 0, how.as_ptr().cast()) == 0 }
}
fn bind(from: &Path, at: &Path) -> bool {
    let none = std::ptr::null();
    let (from, at) = (c(from), c(at));
    // SAFETY: as above
    unsafe { libc::mount(from.as_ptr(), at.as_ptr(), none, libc::MS_BIND, none.cast()) == 0 }
}

type Get = Box<dyn Fn(&Made0, &str, &str, u64, &mut dyn Write, Far) -> Got<()> + Send + Sync>;
/// The made-up server, with its own way to send a file.
struct Sends<'a>(&'a Made0, Get);
impl Server for Sends<'_> {
    fn about(&self) -> Got<About> {
        self.0.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        self.0.look(path)
    }
    fn list(&self, path: &str) -> Got<Listing> {
        self.0.list(path)
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        (self.1)(self.0, path, etag, from, to, far)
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

/// A synced file is deleted here, and right away some program makes a hidden file of its own that never syncs, as LibreOffice
/// and Vim do all the time. ext4 gives it the number that just got free. Nobody left anything out that did sync.
#[test]
fn a_programs_own_file_with_the_number_of_a_deleted_one_isnt_told_of() {
    let dir = PathBuf::from(format!("/tmp/dd-sync-eighteenth-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    for f in ["old.txt", "x", "y"] {
        fs::write(root.join(f), f).unwrap();
    }
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    let rules = dir.join("rules");
    fs::create_dir(&rules).unwrap();
    e.scope = Scope::load(&rules).unwrap();
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    use std::os::unix::fs::MetadataExt;
    let was = fs::metadata(root.join("old.txt")).unwrap().ino();
    let mut got = false;
    fs::remove_file(root.join("old.txt")).unwrap();
    for n in 0..200 {
        let at = root.join(format!(".~lock.{n}.odt#"));
        fs::write(&at, "me").unwrap();
        if fs::metadata(&at).unwrap().ino() == was {
            got = true;
            break;
        }
    }
    for _ in 0..3 {
        later(&mut e).unwrap();
    }
    let (said, up) = (quiet(&said), show(s.on().files()));
    fs::remove_dir_all(&dir).unwrap();
    if !got {
        return println!("this drive didn't give the number out again: not tried");
    }
    assert_eq!(up, "x=x  y=y");
    let told: Vec<_> = said
        .iter()
        .filter(|e| matches!(e, Event::Blocked(..)))
        .collect();
    assert!(told.is_empty(), "{told:?}");
}

/// The person made a file read-only here. A newer version came from the server, and while it was made sure of (which takes
/// seconds for a big one) the power went, or the drive said that it's full. Then what's there is a whole download that has
/// the rights of the old file already (`put` gives it those first of all).
#[test]
fn a_download_for_a_read_only_file_and_a_power_cut() {
    // (root may write to anything: as somebody else, on this thread and those that it starts)
    // SAFETY: a plain number
    unsafe { libc::setfsuid(65534) };
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "one").unwrap();
    fs::write(root.join("x"), "x").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::set_permissions(root.join("a.txt"), fs::Permissions::from_mode(0o444)).unwrap();
    later(&mut e).unwrap();
    let id = s.on().find("a.txt").unwrap();
    s.on()
        .write(id, b"two, and longer".to_vec(), 2_000_000_000, true);
    // (as `put` does it, up to where it waits for the drive)
    let item = s.on().item(id);
    let part = root.join(e.disk.part(Path::new("a.txt"), &{
        let tag = &sha1::Sha1::digest(item.etag.as_bytes())[..6];
        let tag: String = tag.iter().map(|b| format!("{b:02x}")).collect();
        format!("{id}-{tag}")
    }));
    use sha1::Digest;
    fs::write(&part, "two, and longer").unwrap();
    fs::set_permissions(&part, fs::Permissions::from_mode(0o444)).unwrap();
    for _ in 0..8 {
        later(&mut e).unwrap();
    }
    let is = fs::read_to_string(root.join("a.txt")).unwrap();
    let said = quiet(&said);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(is, "two, and longer", "{said:?}");
}

/// Sends in small pieces, as a network does.
fn bit_by_bit(
    s: &Made0,
    path: &str,
    etag: &str,
    from: u64,
    to: &mut dyn Write,
    far: Far,
) -> Got<()> {
    let mut text = Vec::new();
    s.get(path, etag, from, &mut text, far)?;
    let mut n = from;
    for piece in text.chunks(64 << 10) {
        to.write_all(piece)?;
        n += piece.len() as u64;
        if !far(n) {
            return Err(No::Stopped);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

/// Two big files come at once, and there's room for one of them. `left`: what the settings want to be left free.
fn little_room(threads: usize) -> (usize, u64) {
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    if !own_view() || !mount(&root, c"size=12m") {
        println!("may not mount anything here: not tried");
        return (1, 2 << 20);
    }
    let real = made_up(|_, _| None);
    for n in ["a.mkv", "b.mkv"] {
        real.on()
            .add(TOP_ID, n, Some(n.as_bytes().repeat(1_600_000)), 5, true);
    }
    let s = Sends(&real, Box::new(bit_by_bit));
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.set.threads = threads;
    e.set.reserve = 2 << 20;
    for _ in 0..6 {
        later(&mut e).unwrap();
    }
    let files = local(&root).keys().filter(|k| k.ends_with(".mkv")).count();
    let free = e.disk.free(Path::new("x")).unwrap();
    drop(e);
    // SAFETY: a valid C string
    unsafe { libc::umount2(c(&root).as_ptr(), libc::MNT_DETACH) };
    fs::remove_dir_all(dir).unwrap();
    (files, free)
}
#[test]
fn two_big_ones_and_room_for_one_by_one() {
    let (files, free) = little_room(1);
    assert!(
        files == 1 && free >= 2 << 20,
        "{files} here, {free} bytes free"
    );
}
#[test]
fn two_big_ones_and_room_for_one_at_once() {
    let (files, free) = little_room(2);
    assert!(
        files == 1 && free >= 2 << 20,
        "{files} here, {free} bytes free"
    );
}

/// A server that never comes to an end with a file that it said has ten letters.
#[test]
fn a_file_that_never_ends_doesnt_fill_the_drive() {
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let real = made_up(|_, _| None);
    real.on()
        .add(TOP_ID, "a", Some(b"0123456789".to_vec()), 5, true);
    let most = Arc::new(AtomicUsize::new(0));
    let m2 = most.clone();
    let s = Sends(
        &real,
        Box::new(move |_, _, _, from, to, far| {
            let mut n = from;
            while n < 64 << 20 {
                to.write_all(&[0; 64 << 10])?;
                n += 64 << 10;
                m2.fetch_max(n as usize, Ordering::Relaxed);
                if !far(n) {
                    return Err(No::Stopped);
                }
            }
            Err(No::Offline("the test had enough".into()))
        }),
    );
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    let _ = later(&mut e);
    let is = most.load(Ordering::Relaxed);
    fs::remove_dir_all(dir).unwrap();
    assert!(is < 1 << 20, "{is} bytes were written for a file of ten");
}

/// Online a file goes into a folder that's a drive of its own here.
#[test]
fn moved_online_into_a_drive_inside() {
    let dir = folder("eighteenth");
    let (root, usb) = (dir.join("files"), dir.join("files/usb"));
    fs::create_dir_all(&usb).unwrap();
    if !own_view() || !mount(&usb, c"size=12m") {
        return println!("may not mount anything here: not tried");
    }
    fs::write(root.join("a.txt"), "a").unwrap();
    fs::write(root.join("x"), "x").unwrap();
    fs::write(usb.join("b.txt"), "b").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    said.lock().unwrap().clear();
    let id = s.on().find("a.txt").unwrap();
    let up = s.on().find("usb").unwrap();
    s.on().mv(id, up, "a.txt");
    for _ in 0..6 {
        later(&mut e).unwrap();
    }
    let (here, there) = (show(local(&root)), show(s.on().files()));
    // SAFETY: a valid C string
    unsafe { libc::umount2(c(&usb).as_ptr(), libc::MNT_DETACH) };
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(here, there, "{:?}", quiet(&said));
}

/// A newer version is there, but the file here can't be replaced for now: on a network drive, somebody has it open on
/// another computer. (Here: something is mounted over it.) How often is all of it fetched?
#[test]
fn one_that_cant_be_replaced_isnt_fetched_each_time() {
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.odt"), "one").unwrap();
    fs::write(root.join("x"), "x").unwrap();
    let gets = Arc::new(AtomicUsize::new(0));
    let g2 = gets.clone();
    let s = made_up(move |before, what| {
        if before && what == "get" {
            g2.fetch_add(1, Ordering::Relaxed);
        }
        None
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    if !own_view() || !bind(&root.join("a.odt"), &root.join("a.odt")) {
        return println!("may not mount anything here: not tried");
    }
    let id = s.on().find("a.odt").unwrap();
    s.on().write(id, b"two".to_vec(), 2_000_000_000, true);
    for _ in 0..8 {
        later(&mut e).unwrap();
    }
    let n = gets.load(Ordering::Relaxed);
    // SAFETY: a valid C string
    unsafe { libc::umount2(c(&root.join("a.odt")).as_ptr(), libc::MNT_DETACH) };
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(n, 1, "times fetched. {:?}", quiet(&said));
}

/// The same on both sides, perhaps: the server has no sum for it, so it's fetched to see. While the one here is read, some
/// program writes to it. How often is all of it fetched?
#[test]
fn one_thats_fetched_to_compare_isnt_fetched_again() {
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let text = vec![b'a'; 8 << 20];
    fs::write(root.join("a.img"), &text).unwrap();
    let gets = Arc::new(AtomicUsize::new(0));
    let g2 = gets.clone();
    let real = made_up(|_, _| None);
    real.on().add(TOP_ID, "a.img", Some(text), 5, false);
    let busy = Arc::new(AtomicBool::new(false));
    let (b2, at) = (busy.clone(), root.join("a.img"));
    let s = Sends(
        &real,
        Box::new(move |s, path, etag, from, to, far| {
            if g2.fetch_add(1, Ordering::Relaxed) == 0 {
                b2.store(true, Ordering::Relaxed);
                let (b2, at) = (b2.clone(), at.clone());
                std::thread::spawn(move || {
                    use std::os::unix::fs::FileExt;
                    let f = File::options().write(true).open(at).unwrap();
                    while b2.load(Ordering::Relaxed) {
                        f.write_all_at(b"a", 0).unwrap();
                    }
                });
                std::thread::sleep(Duration::from_millis(20));
            }
            s.get(path, etag, from, to, far)
        }),
    );
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    later(&mut e).unwrap();
    let one = gets.load(Ordering::Relaxed);
    busy.store(false, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(50));
    for _ in 0..4 {
        later(&mut e).unwrap();
    }
    let n = gets.load(Ordering::Relaxed);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!((one, n), (1, 1), "times fetched. {:?}", quiet(&said));
}

/// Something big in a folder is half here when the connection breaks. A moment later the server is there again, but still
/// stumbles once over the list of that folder. From where does it go on?
#[test]
fn a_big_one_half_here_and_a_list_that_fails_once() {
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let state = Arc::new(AtomicUsize::new(0));
    let s2 = state.clone();
    let real = made_up(move |before, what| {
        let is = |n: usize| {
            s2.compare_exchange(n, n + 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        };
        match (before, what) {
            (true, "body") if is(0) => Some(No::Refused(0, "cut off".into())),
            _ => None,
        }
    });
    let films = real.on().add(TOP_ID, "Films", None, 0, false);
    real.on()
        .add(films, "a.mkv", Some(b"0123456789".to_vec()), 5, true);
    let from = Arc::new(Mutex::new(Vec::new()));
    let f2 = from.clone();
    struct Stumbles<'a>(Sends<'a>, &'a AtomicUsize);
    impl Server for Stumbles<'_> {
        fn about(&self) -> Got<About> {
            self.0.about()
        }
        fn look(&self, path: &str) -> Got<Item> {
            self.0.look(path)
        }
        fn list(&self, path: &str) -> Got<Listing> {
            let once = match path {
                "Films" => self
                    .1
                    .compare_exchange(1, 2, Ordering::Relaxed, Ordering::Relaxed),
                _ => Err(0),
            };
            match once.is_ok() {
                true => Err(No::Busy(None, "just starting".into())),
                false => self.0.list(path),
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
    let s = Stumbles(
        Sends(
            &real,
            Box::new(move |s, path, etag, from, to, far| {
                f2.lock().unwrap().push(from);
                s.get(path, etag, from, to, far)
            }),
        ),
        &state,
    );
    let stop = AtomicBool::new(false);
    let say = |_: Event| {};
    let mut e = engine(&dir, &s, &stop, &say);
    // (as it runs: a look only where something is known to wait)
    for _ in 0..6 {
        e.waits.all_now();
        e.pass(false, false).unwrap();
    }
    let here = show(local(&root));
    fs::remove_dir_all(dir).unwrap();
    assert!(here.contains("a.mkv=0123456789"), "{here}");
    assert_eq!(*from.lock().unwrap(), [0, 5]);
}

/// Half of a big one is here from yesterday. How long will the other half take?
#[test]
fn how_long_the_rest_of_a_big_one_takes() {
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let cut = AtomicBool::new(true);
    let real = made_up(move |before, what| {
        let cut = before && what == "body" && cut.swap(false, Ordering::Relaxed);
        cut.then(|| No::Refused(0, "cut".into()))
    });
    real.on()
        .add(TOP_ID, "a.mkv", Some(vec![1; 20 << 20]), 5, true);
    let began = Arc::new(Mutex::new(Instant::now()));
    let b2 = began.clone();
    let s = Sends(
        &real,
        Box::new(move |s, path, etag, from, to, far| {
            *b2.lock().unwrap() = Instant::now();
            let mut text = Vec::new();
            let r = s.get(path, etag, from, &mut text, far);
            let mut n = from;
            for piece in text.chunks(512 << 10) {
                to.write_all(piece)?;
                n += piece.len() as u64;
                far(n);
                if r.is_ok() {
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            r
        }),
    );
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| {
        if let Event::Progress { percent, left, .. } = e {
            let at = began.lock().unwrap().elapsed().as_secs_f64();
            said.lock().unwrap().push((at, percent, left.unwrap()));
        }
    };
    let mut e = engine(&dir, &s, &stop, &say);
    later(&mut e).unwrap();
    said.lock().unwrap().clear();
    later(&mut e).unwrap();
    let all = began.lock().unwrap().elapsed().as_secs_f64();
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    for (at, percent, left) in said.lock().unwrap().iter() {
        let real = all - at;
        println!("{percent}%: said {left} s, took {real:.1} s");
    }
    let (at, percent, left) = said.lock().unwrap()[1];
    assert!(
        left as f64 * 2.0 >= all - at - 1.0,
        "at {percent}%: said {left} s, took {:.1}",
        all - at
    );
}

// ---------------------------------------------------------------- a story that goes on between any two system calls

/// Every call that changes something on a drive goes through here in the tests: somebody may do something right before it,
/// it may fail, or the program may end right there. (Nothing happens as long as nobody asked for it.)
mod calls {
    use libc::{c_char, c_int, c_uint, c_void, mode_t, off_t, size_t, ssize_t, timespec};
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    pub static ON: AtomicBool = AtomicBool::new(false);
    /// Asked before each: Some(n): it fails with that
    pub type Hook = Box<dyn FnMut(&str, &str) -> Option<c_int> + Send>;
    pub static HOOK: Mutex<Option<Hook>> = Mutex::new(None);
    thread_local! { static INSIDE: Cell<bool> = const { Cell::new(false) }; }

    fn fails(what: &str, at: *const c_char) -> bool {
        if !ON.load(Ordering::Relaxed) || INSIDE.with(|i| i.replace(true)) {
            return false;
        }
        let at = match at.is_null() {
            true => "".into(),
            // SAFETY: the caller's own path
            false => unsafe { std::ffi::CStr::from_ptr(at) }.to_string_lossy(),
        };
        let no = HOOK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
            .and_then(|h| h(what, &at));
        INSIDE.with(|i| i.set(false));
        if let Some(n) = no {
            // SAFETY: this thread's own
            unsafe { *libc::__errno_location() = n };
        }
        no.is_some()
    }
    const NONE: *const c_char = std::ptr::null();
    macro_rules! call {
        ($name:ident, $at:expr, $nr:expr, $ret:ty, $($a:ident: $t:ty),*) => {
            #[unsafe(no_mangle)]
            unsafe extern "C" fn $name($($a: $t),*) -> $ret {
                if fails(stringify!($name), $at) { return -1; }
                unsafe { libc::syscall($nr, $($a),*) as $ret }
            }
        };
    }
    call!(renameat2, a, libc::SYS_renameat2, c_int, d: c_int, a: *const c_char, e: c_int, b: *const c_char, f: c_uint);
    call!(rename, a, libc::SYS_rename, c_int, a: *const c_char, b: *const c_char);
    call!(unlink, a, libc::SYS_unlink, c_int, a: *const c_char);
    call!(linkat, a, libc::SYS_linkat, c_int, d: c_int, a: *const c_char, e: c_int, b: *const c_char, f: c_int);
    call!(mkdir, a, libc::SYS_mkdir, c_int, a: *const c_char, m: mode_t);
    call!(rmdir, a, libc::SYS_rmdir, c_int, a: *const c_char);
    call!(fsync, NONE, libc::SYS_fsync, c_int, d: c_int);
    call!(fdatasync, NONE, libc::SYS_fdatasync, c_int, d: c_int);
    call!(write, NONE, libc::SYS_write, ssize_t, d: c_int, b: *const c_void, n: size_t);
    call!(pwrite64, NONE, libc::SYS_pwrite64, ssize_t, d: c_int, b: *const c_void, n: size_t, o: off_t);
    call!(ftruncate64, NONE, libc::SYS_ftruncate, c_int, d: c_int, n: off_t);
    call!(fchmod, NONE, libc::SYS_fchmod, c_int, d: c_int, m: mode_t);
    call!(setxattr, a, libc::SYS_setxattr, c_int, a: *const c_char, b: *const c_char, v: *const c_void, n: size_t, f: c_int);
    call!(sync_file_range, NONE, libc::SYS_sync_file_range, c_int, d: c_int, o: off_t, n: off_t, f: c_uint);
    #[unsafe(no_mangle)]
    unsafe extern "C" fn futimens(d: c_int, t: *const timespec) -> c_int {
        if fails("futimens", NONE) {
            return -1;
        }
        unsafe { libc::syscall(libc::SYS_utimensat, d, NONE, t, 0) as c_int }
    }
    #[unsafe(no_mangle)]
    unsafe extern "C" fn open64(a: *const c_char, f: c_int, m: c_uint) -> c_int {
        let what = match f & (libc::O_WRONLY | libc::O_RDWR | libc::O_CREAT) {
            0 => "look",
            _ => "open",
        };
        if fails(what, a) {
            return -1;
        }
        unsafe { libc::syscall(libc::SYS_openat, libc::AT_FDCWD, a, f, m) as c_int }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Odd {
    /// People do something between any two calls
    People,
    /// The program ends at some call
    Ends,
    /// One call fails
    Fails,
    /// All of it
    All,
}

struct Folks {
    dice: Dice,
    root: PathBuf,
    s: Arc<Made0>,
    /// Texts that somebody wrote, and that nobody has deleted or written over: they have to be somewhere
    dear: HashSet<Vec<u8>>,
    n: usize,
    held: Vec<File>,
    log: Arc<Mutex<Vec<String>>>,
}
impl Folks {
    fn text(&mut self) -> Vec<u8> {
        self.n += 1;
        // (no two are as long as each other: within a few milliseconds nothing else would tell)
        let t = format!("t{}{}", self.n, ".".repeat(self.n)).into_bytes();
        self.dear.insert(t.clone());
        t
    }
    fn note(&self, t: String) {
        self.log.lock().unwrap().push(t);
    }
    fn place(&mut self, dirs: &[String], dir: bool) -> String {
        let up = dirs[self.dice.roll(dirs.len())].clone();
        join(
            &up,
            [["a", "b", "c"], ["D", "E", "F"]][dir as usize][self.dice.roll(3)],
        )
    }
    fn here(&mut self) {
        let all: Vec<_> = local(&self.root)
            .into_iter()
            .filter(|(p, _)| !p.contains(".~dd-") && !p.split('/').any(is_copy))
            .collect();
        let mut dirs = vec![String::new()];
        dirs.extend(all.iter().filter(|x| x.1.is_none()).map(|x| x.0.clone()));
        let files: Vec<_> = all.iter().filter(|x| x.1.is_some()).cloned().collect();
        let one = (!files.is_empty()).then(|| files[self.dice.roll(files.len())].clone());
        let root = self.root.clone();
        let read = |p: &Path| fs::read(p).ok();
        match (self.dice.roll(10), one) {
            (0, _) => {
                let to = self.place(&dirs, true);
                if fs::create_dir(root.join(&to)).is_ok() {
                    self.note(format!("here dir {to}"));
                }
            }
            // written in place
            (1 | 2, Some((p, _))) => {
                let was = read(&root.join(&p));
                let t = self.text();
                self.note(format!("here edit {p} {}", t.len()));
                was.map(|w| self.dear.remove(&w));
                fs::write(root.join(&p), t).unwrap();
            }
            // a new file beside it, that takes its place
            (3 | 4, _) => {
                let to = self.place(&dirs, false);
                if root.join(&to).is_dir() {
                    return;
                }
                let was = read(&root.join(&to));
                let t = self.text();
                self.note(format!(
                    "here save {to} {} (was {:?})",
                    t.len(),
                    was.as_ref().map(Vec::len)
                ));
                was.map(|w| self.dear.remove(&w));
                let mid = root.with_file_name("mid");
                fs::write(&mid, t).unwrap();
                fs::rename(&mid, root.join(&to)).unwrap();
            }
            (5, Some((p, _))) => {
                let was = read(&root.join(&p));
                self.note(format!("here delete {p} {:?}", was.as_ref().map(Vec::len)));
                was.map(|w| self.dear.remove(&w));
                fs::remove_file(root.join(&p)).unwrap();
            }
            (6, _) if !all.is_empty() => {
                let (p, t) = all[self.dice.roll(all.len())].clone();
                let to = self.place(&dirs, t.is_none());
                if to != p
                    && !to.starts_with(&format!("{p}/"))
                    && noreplace(&root.join(&p), &root.join(&to)).is_ok()
                {
                    self.note(format!("here move {p} {to}"));
                }
            }
            (7, Some((p, _))) => {
                if let Ok(f) = File::options().read(true).write(true).open(root.join(&p)) {
                    self.note(format!("here open {p}"));
                    self.held.push(f);
                }
            }
            (8 | 9, _) if !self.held.is_empty() => {
                let k = self.dice.roll(self.held.len());
                let mut f = self.held.swap_remove(k);
                let mut was = Vec::new();
                use std::io::Seek;
                f.seek(std::io::SeekFrom::Start(0)).unwrap();
                f.read_to_end(&mut was).unwrap();
                if self.dice.roll(2) == 0 || f.metadata().unwrap().nlink() == 0 {
                    return self.note(format!("here close {}", was.len()));
                }
                let t = self.text();
                self.note(format!(
                    "here write to an open one {} {}",
                    was.len(),
                    t.len()
                ));
                self.dear.remove(&was);
                f.set_len(0).unwrap();
                f.seek(std::io::SeekFrom::Start(0)).unwrap();
                f.write_all(&t).unwrap();
            }
            _ => {}
        }
    }
    fn there(&mut self) {
        let s = self.s.clone();
        let mut s = s.on();
        let all: Vec<_> = s.files().into_iter().collect();
        let mut dirs = vec![String::new()];
        dirs.extend(all.iter().filter(|x| x.1.is_none()).map(|x| x.0.clone()));
        let files: Vec<_> = all.iter().filter(|x| x.1.is_some()).cloned().collect();
        let one = (!files.is_empty()).then(|| files[self.dice.roll(files.len())].clone());
        let date = 1_700_000_000 + self.n as i64;
        match (self.dice.roll(7), one) {
            (0, _) => {
                let to = self.place(&dirs, true);
                if s.find(&to).is_none() {
                    let (up, name) = s.split(&to).unwrap();
                    s.add(up, &name, None, 0, false);
                    self.note(format!("there dir {to}"));
                }
            }
            (1 | 2, Some((p, t))) => {
                self.dear.remove(&t.unwrap());
                let t = self.text();
                self.note(format!("there edit {p} {}", t.len()));
                let id = s.find(&p).unwrap();
                s.write(id, t, date, true);
            }
            (3 | 4, _) => {
                let to = self.place(&dirs, false);
                if s.find(&to).is_none() {
                    let t = self.text();
                    self.note(format!("there new {to} {}", t.len()));
                    let (up, name) = s.split(&to).unwrap();
                    s.add(up, &name, Some(t), date, true);
                }
            }
            (5, Some((p, t))) => {
                let t = t.unwrap();
                self.note(format!("there delete {p} {}", t.len()));
                self.dear.remove(&t);
                let id = s.find(&p).unwrap();
                s.delete(id);
            }
            (6, _) if !all.is_empty() => {
                let (p, t) = all[self.dice.roll(all.len())].clone();
                let to = self.place(&dirs, t.is_none());
                if to != p && !to.starts_with(&format!("{p}/")) && s.find(&to).is_none() {
                    self.note(format!("there move {p} {to}"));
                    let id = s.find(&p).unwrap();
                    let (up, name) = s.split(&to).unwrap();
                    s.mv(id, up, &name);
                }
            }
            _ => {}
        }
    }
    fn any(&mut self) {
        match self.dice.roll(3) {
            0 => self.there(),
            _ => self.here(),
        }
    }
}
use std::os::unix::fs::MetadataExt;

fn between_calls(seed: u64, odd: Odd, steady: bool, guest: bool) -> Result<(), String> {
    let dir = folder("between");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let dead = Arc::new(AtomicBool::new(false));
    let d2 = dead.clone();
    let s = Arc::new(made_up(move |_, _| {
        d2.load(Ordering::Relaxed)
            .then(|| No::Offline("gone".into()))
    }));
    let log: Arc<Mutex<Vec<String>>> = Default::default();
    let folks = Arc::new(Mutex::new(Folks {
        dice: Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        root: root.clone(),
        s: s.clone(),
        dear: HashSet::new(),
        n: 0,
        held: Vec::new(),
        log: log.clone(),
    }));
    let hears = std::env::var("DD_HEARS").is_ok();
    let mut dice = Dice(seed.wrapping_mul(0x517C_C1B7_2722_0A95) | 1);
    let stop = AtomicBool::new(false);
    let l2 = log.clone();
    let say = move |e: Event| {
        l2.lock()
            .unwrap()
            .push(format!("    {}", format!("{e:?}").replace("\\n", " ")))
    };
    let make = || {
        let mut e = engine(&dir, &*s, &stop, &say);
        Arc::get_mut(&mut e.disk).unwrap().steady &= steady;
        e.set.threads = 1;
        e.guest(guest);
        e.set.patience = Duration::ZERO;
        if hears {
            e.watch = Some(Arc::new(crate::watch::Watch::new(&root).unwrap()));
        }
        e
    };
    // (DD_HEARS: it only looks where the watch says that something happened)
    let hear = |e: &mut Engine| match e.watch.clone() {
        Some(w) => {
            let news = w.wait(Duration::ZERO);
            e.heard(news);
        }
        None => e.dirty = None,
    };
    let mut e = make();
    // (what other stories left there says nothing about this one)
    let bin = PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("Trash");
    let _ = fs::remove_dir_all(&bin);
    for _ in 0..8 {
        folks.lock().unwrap().any();
    }
    if !settle(&mut e) && !guest {
        return Err(format!("{seed}: no end at the start"));
    }
    for _ in 0..(2 + dice.roll(4)) {
        for _ in 0..dice.roll(4) {
            folks.lock().unwrap().any();
        }
        let how = match odd {
            Odd::All => [Odd::People, Odd::Ends, Odd::Fails][dice.roll(3)],
            o => o,
        };
        let most = [10, 40, 150][dice.roll(3)];
        let mut left = 1 + dice.roll(most);
        let plain = std::env::var("DD_PLAIN").is_ok();
        let often = [4, 12, 30][dice.roll(3)];
        let errno = [
            libc::EIO,
            libc::ENOSPC,
            libc::EACCES,
            libc::EBUSY,
            libc::EPERM,
        ][dice.roll(5)];
        let (f2, d2, base) = (folks.clone(), dead.clone(), dir.display().to_string());
        *calls::HOOK.lock().unwrap() = Some(Box::new(move |what, at| {
            let mine = at.is_empty() || at.contains(&base) || at.contains("Trash");
            if !mine {
                return None;
            }
            if d2.load(Ordering::Relaxed) {
                return (what != "look").then_some(libc::EIO);
            }
            // (DD_PLAIN: a drive that can neither swap two files nor say that a name is taken, like many FUSE ones)
            let plain = what == "renameat2" && plain;
            let no = match how {
                Odd::People => {
                    let mut f = f2.lock().unwrap();
                    if f.dice.roll(often) == 0 {
                        f.note(format!("  before {what} {}", at.replace(&base, "")));
                        f.any();
                    }
                    None
                }
                _ if left != 1 => {
                    left = left.saturating_sub(1);
                    None
                }
                _ => {
                    left = 0;
                    let f = f2.lock().unwrap();
                    f.note(format!(
                        "  {how:?} at {what} {} ({errno})",
                        at.replace(&base, "")
                    ));
                    if how == Odd::Ends {
                        d2.store(true, Ordering::Relaxed);
                        return (what != "look").then_some(libc::EIO);
                    }
                    Some(errno)
                }
            };
            no.or(plain.then_some(libc::EINVAL))
        }));
        calls::ON.store(true, Ordering::Relaxed);
        let mut r = Ok(End::Done(true));
        for _ in 0..(1 + dice.roll(2)) {
            e.waits.all_now();
            hear(&mut e);
            r = e.pass(true, false);
            log.lock().unwrap().push(format!("  pass {r:?}"));
            if r.is_err() {
                break;
            }
        }
        let new = r.is_err();
        if new {
            // (still as if it had ended there: what a database does when it's closed doesn't get through, either)
            drop(e);
            calls::ON.store(false, Ordering::Relaxed);
            dead.store(false, Ordering::Relaxed);
            log.lock().unwrap().push("  new start".into());
            e = make();
        }
        calls::ON.store(false, Ordering::Relaxed);
        dead.store(false, Ordering::Relaxed);
    }
    folks.lock().unwrap().held.clear();
    let mut done = false;
    for _ in 0..16 {
        hear(&mut e);
        e.waits.all_now();
        if e.pass(true, false) == Ok(End::Done(false)) {
            // (what a program wrote to a replaced file is found in one look, and gets its name in the next)
            done = (0..2).all(|_| {
                hear(&mut e);
                e.pass(true, false) == Ok(End::Done(false))
            });
        }
        if done && e.dirty.as_ref().is_some_and(HashSet::is_empty) {
            break;
        }
    }
    let waits = format!("{:?}", e.waits.all());
    drop(e);
    let (here, up) = (local(&root), s.on().files());
    let trash = local(&PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("Trash/files"));
    let mut bad = Vec::new();
    let is = |m: &BTreeMap<String, Option<Vec<u8>>>, t: &[u8]| {
        m.values().any(|x| x.as_deref() == Some(t))
    };
    for t in &folks.lock().unwrap().dear {
        if is(&here, t) || is(&up, t) {
            continue;
        }
        bad.push(match is(&trash, t) || s.on().trash.contains(t) {
            true => format!("{} is only in the trash (here: {})", t.len(), is(&trash, t)),
            false => format!("{} is NOWHERE", t.len()),
        });
    }
    // (nor is a folder made there that only has a copy in it)
    let bare = |d: &str| {
        let inside = format!("{d}/");
        let mut all = here
            .iter()
            .filter(|(p, t)| p.starts_with(&inside) && t.is_some());
        let some = all.clone().next().is_some();
        some && all.all(|(p, _)| is_copy(p)) && !up.contains_key(d)
    };
    let plain: BTreeMap<_, _> = here
        .iter()
        .filter(|(p, t)| !p.split('/').any(is_copy) && !(t.is_none() && bare(p)))
        .map(|(p, t)| (p.clone(), t.clone()))
        .collect();
    if plain != up && !guest {
        bad.push("not the same".into());
    }
    if !done && !guest {
        bad.push(format!("no end {waits}"));
    }
    let log = log.lock().unwrap().join("\n");
    fs::remove_dir_all(dir).unwrap();
    let show = |m: BTreeMap<String, Option<Vec<u8>>>| {
        let all = m
            .into_iter()
            .map(|(p, t)| format!("{p}={}", t.map_or("dir".into(), |t| t.len().to_string())));
        all.collect::<Vec<_>>().join("  ")
    };
    match bad.is_empty() {
        true => Ok(()),
        false => Err(format!(
            "{seed} {odd:?} {steady}\n{log}\n{bad:?}\nhere {}\nup   {}",
            show(here),
            show(up)
        )),
    }
}

static ONE: Mutex<()> = Mutex::new(());
/// (The hook is for the whole program: only one at a time, and to be run without the other tests.)
fn many_between(odd: Odd, steady: bool, guest: bool) {
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let from: u64 = std::env::var("DD_FROM").map_or(1, |x| x.parse().unwrap());
    let count: u64 = std::env::var("DD_N").map_or(300, |x| x.parse().unwrap());
    let mut bad: Vec<String> = Vec::new();
    for seed in from..from + count {
        let r = std::panic::catch_unwind(|| between_calls(seed, odd, steady, guest));
        calls::ON.store(false, Ordering::Relaxed);
        match r {
            Ok(Ok(())) => {}
            Ok(Err(e)) => bad.push(e),
            Err(e) => bad.push(format!("{seed} panicked: {:?}", e.downcast_ref::<String>())),
        }
    }
    bad.sort_by_key(String::len);
    let kinds: Vec<String> = bad
        .iter()
        .map(|b| {
            b.lines()
                .rev()
                .nth(2)
                .unwrap_or(b)
                .chars()
                .take(100)
                .collect()
        })
        .collect();
    let some: Vec<String> = bad.iter().take(2).cloned().collect();
    assert!(
        bad.is_empty(),
        "{} of {count}\n{}\n{}",
        bad.len(),
        kinds.join("\n"),
        some.join("\n\n=====\n")
    );
}
#[test]
#[ignore = "alone only"]
fn between_calls_people() {
    many_between(Odd::People, true, false);
}
#[test]
#[ignore = "alone only"]
fn between_calls_people_on_a_stick() {
    many_between(Odd::People, false, false);
}
#[test]
#[ignore = "alone only"]
fn between_calls_it_ends() {
    many_between(Odd::Ends, true, false);
}
#[test]
#[ignore = "alone only"]
fn between_calls_it_ends_on_a_stick() {
    many_between(Odd::Ends, false, false);
}
#[test]
#[ignore = "alone only"]
fn between_calls_one_fails() {
    many_between(Odd::Fails, true, false);
}
#[test]
#[ignore = "alone only"]
fn between_calls_one_fails_on_a_stick() {
    many_between(Odd::Fails, false, false);
}
#[test]
#[ignore = "alone only"]
fn between_calls_all() {
    many_between(Odd::All, true, false);
}
#[test]
#[ignore = "alone only"]
fn between_calls_all_on_a_stick() {
    many_between(Odd::All, false, false);
}
/// (With another service in the folder two of one name may wait for the person: here it only counts that nothing is lost.)
#[test]
#[ignore = "alone only"]
fn between_calls_all_with_a_guest() {
    many_between(Odd::All, true, true);
}

/// A program has a file open while a newer version from the server takes its place. Right after it was looked at whether what
/// had to make room is what was known, and right before it's asked whether anybody has it open, the program saves what it has
/// and closes it.
#[test]
fn saved_and_closed_right_after_a_newer_one_came() {
    let _one = ONE.lock();
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "one").unwrap();
    fs::write(root.join("x"), "x").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    let id = s.on().find("a.txt").unwrap();
    s.on()
        .write(id, b"from the server".to_vec(), 2_000_000_000, true);
    let mut f = Some(
        File::options()
            .write(true)
            .open(root.join("a.txt"))
            .unwrap(),
    );
    let base = root.display().to_string();
    *calls::HOOK.lock().unwrap() = Some(Box::new(move |what, at| {
        if what == "look"
            && at.starts_with(&base)
            && at.ends_with(".swap")
            && let Some(mut f) = f.take()
        {
            f.write_all(b"an hour of work").unwrap();
        }
        None
    }));
    calls::ON.store(true, Ordering::Relaxed);
    let r = later(&mut e);
    calls::ON.store(false, Ordering::Relaxed);
    *calls::HOOK.lock().unwrap() = None;
    r.unwrap();
    for _ in 0..3 {
        later(&mut e).unwrap();
    }
    let here = show(local(&root));
    let trash = show(local(
        &PathBuf::from(std::env::var("XDG_DATA_HOME").unwrap()).join("Trash/files"),
    ));
    fs::remove_dir_all(dir).unwrap();
    assert!(
        here.contains("an hour of work"),
        "here {here}, in the trash: {}, {:?}",
        trash.contains("an hour of work"),
        quiet(&said)
    );
}

/// A drive that can't be told "only if nothing has that name", but knows second names (NTFS by ntfs-3g, NFS): there a file
/// gets its new name as a second one, and then the first one is taken away. Right between those two a program saves the
/// file, as most do: written beside it, and put in its place.
fn saved_between_two_names(online: impl FnOnce(&Made0)) {
    let _one = ONE.lock();
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "one").unwrap();
    fs::write(root.join("x"), "x").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    Arc::get_mut(&mut e.disk).unwrap().steady = false;
    assert!(settle(&mut e));
    online(&s);
    let (base, at_last) = (root.display().to_string(), root.join("a.txt"));
    let mut done = false;
    *calls::HOOK.lock().unwrap() = Some(Box::new(move |what, at| {
        if !at.starts_with(&base) {
            return None;
        }
        if matches!(what, "unlink" | "rename") && at.ends_with("/a.txt") && !done {
            done = true;
            let mid = at_last.with_file_name(".mid.tmp");
            fs::write(&mid, "an hour of work").unwrap();
            fs::rename(&mid, &at_last).unwrap();
        }
        (what == "renameat2").then_some(libc::EINVAL)
    }));
    calls::ON.store(true, Ordering::Relaxed);
    let r = later(&mut e);
    calls::ON.store(false, Ordering::Relaxed);
    *calls::HOOK.lock().unwrap() = None;
    r.unwrap();
    for _ in 0..3 {
        later(&mut e).unwrap();
    }
    let here = show(local(&root));
    let up = show(s.on().files());
    fs::remove_dir_all(dir).unwrap();
    assert!(
        here.contains("an hour of work"),
        "here {here}, online {up}, {:?}",
        quiet(&said)
    );
}
#[test]
fn saved_between_two_names_as_a_newer_one_comes() {
    saved_between_two_names(|s| {
        let id = s.on().find("a.txt").unwrap();
        s.on()
            .write(id, b"from the server".to_vec(), 2_000_000_000, true);
    });
}
#[test]
fn saved_between_two_names_as_its_deleted_online() {
    saved_between_two_names(|s| {
        let id = s.on().find("a.txt").unwrap();
        s.on().delete(id);
    });
}

/// An edit goes up, but the answer is lost. In the next pass that's found out, and just then the record can't be written to
/// (the drive that it's on is full for a moment).
#[test]
fn a_lost_answer_and_a_record_thats_full_for_a_moment() {
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "one").unwrap();
    fs::write(root.join("x"), "x").unwrap();
    let cut = Arc::new(AtomicBool::new(false));
    let c2 = cut.clone();
    let s = made_up(move |before, what| {
        let cut = !before && what == "put" && c2.swap(false, Ordering::Relaxed);
        cut.then(|| No::Offline("cut".into()))
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::write(root.join("a.txt"), "one, two").unwrap();
    cut.store(true, Ordering::Relaxed);
    let _ = later(&mut e);
    assert_eq!(show(s.on().files()), "a.txt=one, two  x=x");
    let db = rusqlite::Connection::open(dir.join("store")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER full BEFORE INSERT ON items BEGIN SELECT RAISE(FAIL, 'full'); END",
    )
    .unwrap();
    let _ = later(&mut e);
    db.execute_batch("DROP TRIGGER full").unwrap();
    said.lock().unwrap().clear();
    let mut r = Vec::new();
    for _ in 0..8 {
        r.push(later(&mut e));
    }
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(r.last(), Some(&Ok(End::Done(false))), "{:?}", quiet(&said));
}

/// A folder is put aside, and a new one with its name is begun: "Project" is "Project-old" by now. Whatever is in the new
/// one is heard of, on every drive. (The watch tells of the folder around both, and of nothing else.)
fn put_aside_and_begun_anew(steady: bool) {
    let dir = folder("eighteenth");
    let root = dir.join("files");
    fs::create_dir_all(root.join("Project")).unwrap();
    fs::write(root.join("Project/old.txt"), "old").unwrap();
    fs::write(root.join("x"), "x").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    Arc::get_mut(&mut e.disk).unwrap().steady = steady;
    let w = Arc::new(crate::watch::Watch::new(&root).unwrap());
    e.watch = Some(w.clone());
    assert!(settle(&mut e));
    let turn = |e: &mut Engine| {
        e.heard(w.wait(Duration::from_millis(20)));
        e.waits.all_now();
        e.pass(false, false).unwrap();
    };
    // (on a simple drive what was changed within the last three seconds is looked at again in any case)
    std::thread::sleep(Duration::from_millis(3500));
    (0..3).for_each(|_| turn(&mut e));
    fs::rename(root.join("Project"), root.join("Project-old")).unwrap();
    fs::create_dir(root.join("Project")).unwrap();
    fs::write(root.join("Project/new.txt"), "new").unwrap();
    (0..6).for_each(|_| turn(&mut e));
    // (and later, too)
    fs::write(root.join("Project/later.txt"), "later").unwrap();
    (0..6).for_each(|_| turn(&mut e));
    let (here, up) = (show(local(&root)), show(s.on().files()));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(here, up, "{:?}", quiet(&said));
}
#[test]
fn a_folder_put_aside_and_begun_anew() {
    put_aside_and_begun_anew(true);
}
#[test]
fn a_folder_put_aside_and_begun_anew_on_a_simple_drive() {
    put_aside_and_begun_anew(false);
}
