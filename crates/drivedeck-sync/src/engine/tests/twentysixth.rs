//! What a look at how something leaves the list of what isn't synced tried to break.
use super::*;
use std::io::ErrorKind;

type Said = Mutex<Vec<Event>>;
type Odds = Mutex<Box<dyn Fn(&str, &str) -> Option<No> + Send>>;

/// The made-up server, with something that goes wrong by what's asked, and for which path.
struct Odd {
    real: Made0,
    no: Odds,
}
impl Odd {
    fn no(&self, f: impl Fn(&str, &str) -> Option<No> + Send + 'static) {
        *self.no.lock().unwrap() = Box::new(f);
    }
    fn may(&self, what: &str, p: &str) -> Got<()> {
        (self.no.lock().unwrap())(what, p).map_or(Ok(()), Err)
    }
}
impl Server for Odd {
    fn about(&self) -> Got<About> {
        self.real.about()
    }
    fn look(&self, p: &str) -> Got<Item> {
        self.may("look", p)?;
        self.real.look(p)
    }
    fn list(&self, p: &str) -> Got<Listing> {
        self.may("list", p)?;
        let mut l = self.real.list(p)?;
        // (nothing may be added in "R")
        for i in l.items.iter_mut().filter(|i| i.name == "R") {
            i.can.add = false;
        }
        l.me.can.add &= p != "R";
        Ok(l)
    }
    fn get(&self, p: &str, e: &str, f: u64, t: &mut dyn Write, x: Far) -> Got<()> {
        self.may("get", p)?;
        self.real.get(p, e, f, t, x)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.may("put", up.path)?;
        self.real.put(up)
    }
    fn make_dir(&self, p: &str) -> Got<Made> {
        self.may("make_dir", p)?;
        self.real.make_dir(p)
    }
    fn rename(&self, a: &str, b: &str, e: Option<&str>) -> Got<()> {
        self.may("rename", a)?;
        self.real.rename(a, b, e)
    }
    fn delete(&self, p: &str, e: Option<&str>) -> Got<()> {
        self.may("delete", p)?;
        self.real.delete(p, e)
    }
}

/// What the app has on its list then, by its lines
fn listed(said: &Said) -> Vec<String> {
    let mut l: Vec<String> = Vec::new();
    for e in said.lock().unwrap().iter() {
        match e {
            Event::Blocked(p, _) => {
                l.retain(|x| x != p);
                l.push(p.clone());
            }
            Event::Moved(_, a, b) => {
                let inside =
                    |p: &String| p.strip_prefix(&a[..]).is_some_and(|r| r.starts_with('/'));
                l.retain(|p| p != a && p != b && !inside(p));
            }
            Event::MakingDir(Side::There, p)
            | Event::Settled(p)
            | Event::Uploaded { path: p, .. }
            | Event::Downloaded(p)
            | Event::Deleted(_, p) => l.retain(|x| x != p),
            _ => {}
        }
    }
    l
}

fn lines(said: &Said) -> Vec<String> {
    said.lock()
        .unwrap()
        .iter()
        .flat_map(crate::lines::line)
        .collect()
}

fn setting(f: impl FnOnce(&Path, &'static Odd, &mut Engine<'static>, &Said)) {
    let dir = folder("r26");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let s: &'static Odd = Box::leak(Box::new(Odd {
        real: made_up(|_, _| None),
        no: Mutex::new(Box::new(|_, _| None)),
    }));
    let said: &'static Said = Box::leak(Box::default());
    let stop: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(false)));
    let say: &'static (dyn Fn(Event) + Sync) =
        Box::leak(Box::new(|e: Event| said.lock().unwrap().push(e)));
    let mut e = engine(&dir, s, stop, say);
    f(&root, s, &mut e, said);
    drop(e);
    let _ = fs::remove_dir_all(dir);
}

/// As the program runs: each pass looks where something was heard of. (`full`: everywhere)
fn passes(e: &mut Engine, n: usize, full: bool) {
    for _ in 0..n {
        if full {
            e.dirty = None;
        }
        println!("{:?}", e.pass(false, false));
    }
}

fn heard(e: &mut Engine, dir: &str) {
    if let Some(d) = &mut e.dirty {
        d.insert(PathBuf::from(dir));
    }
}

/// A film that may not be downloaded waits online. Then the server can't list its folder for a moment.
#[test]
fn what_waits_online_isnt_settled_when_its_folder_cant_be_listed() {
    setting(|_, s, e, said| {
        let d = s.real.on().add(TOP_ID, "D", None, 0, false);
        s.real.on().add(d, "film.mkv", Some(b"f".to_vec()), 5, true);
        s.no(|w, _| (w == "get").then(|| No::Local(ErrorKind::StorageFull, "full".into())));
        passes(e, 3, false);
        assert_eq!(listed(said), ["D/film.mkv"]);
        s.no(|w, p| match (w, p) {
            ("get", _) => Some(No::Local(ErrorKind::StorageFull, "full".into())),
            ("list", "D") => Some(No::Busy(None, "not now".into())),
            _ => None,
        });
        s.real.on().touch(d);
        passes(e, 2, false);
        let dark = listed(said);
        s.no(|w, _| (w == "get").then(|| No::Local(ErrorKind::StorageFull, "full".into())));
        passes(e, 3, false);
        println!("{:#?}", lines(said));
        assert_eq!(
            (dark, listed(said)),
            (vec!["D/film.mkv".into()], vec!["D/film.mkv".to_string()])
        );
    });
}

/// Somebody's edit is still there under a hidden name, and can't get its name back (it belongs to another user). The file with
/// that name is the same on both sides, and the edit is on neither.
#[test]
fn an_edit_under_a_hidden_name_isnt_settled() {
    setting(|root, _, e, said| {
        use std::os::unix::fs::PermissionsExt;
        let may = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        may(root, 0o777);
        fs::write(root.join("a.txt"), "a").unwrap();
        may(&root.join("a.txt"), 0o666);
        passes(e, 3, false);
        let id = e.pass(false, false).map(|_| ()).and_then(|_| {
            let p = e.load(About::default(), false)?;
            Ok(p.facts
                .iter()
                .filter_map(|f| f.row.as_ref())
                .find(|r| r.name == "a.txt")
                .unwrap()
                .id)
        });
        let hidden = format!("{}{}{}-1.old", crate::scope::PART, e.disk.own, id.unwrap());
        fs::write(root.join(&hidden), "somebody's edit").unwrap();
        may(&root.join(&hidden), 0o600);
        // SAFETY: only for this thread, which nobody uses after this test. (Without it root may read anything)
        unsafe { libc::setfsuid(65534) };
        heard(e, "");
        let mut l = Vec::new();
        for _ in 0..5 {
            passes(e, 1, false);
            l.push(listed(said));
        }
        // SAFETY: as above
        unsafe { libc::setfsuid(0) };
        println!("{l:?}\n{:#?}", lines(said));
        assert!(root.join(&hidden).exists(), "the setup");
        assert!(l.iter().all(|l| *l == ["a.txt"]), "{l:?}");
    });
}

/// A drive in the folder isn't connected for a while, and then it is again. All's the same.
#[test]
fn a_drive_that_is_back_leaves_the_list() {
    let c = |p: &Path| std::ffi::CString::new(p.to_str().unwrap()).unwrap();
    let none = std::ptr::null();
    let mount = |a: &Path, b: &Path| {
        // SAFETY: plain calls with valid C strings; the mounts are only seen by this test's own thread
        let r = unsafe {
            libc::mount(
                c(a).as_ptr(),
                c(b).as_ptr(),
                std::ptr::null(),
                libc::MS_BIND,
                std::ptr::null(),
            )
        };
        assert_eq!(r, 0);
    };
    // SAFETY: as above
    unsafe {
        libc::unshare(libc::CLONE_NEWNS);
        libc::mount(
            none,
            c"/".as_ptr(),
            none,
            libc::MS_REC | libc::MS_PRIVATE,
            none.cast(),
        );
    }
    setting(|root, s, e, said| {
        let shm = PathBuf::from(format!("/dev/shm/r26-{}", std::process::id()));
        fs::create_dir_all(&shm).unwrap();
        let usb = root.join("usb");
        fs::create_dir(&usb).unwrap();
        let t = c"tmpfs".as_ptr();
        // SAFETY: as above
        assert_eq!(
            unsafe { libc::mount(t, c(&shm).as_ptr(), t, 0, std::ptr::null()) },
            0
        );
        mount(&shm, &usb);
        fs::write(usb.join("x.txt"), "x").unwrap();
        passes(e, 3, true);
        s.no(|w, p| (w == "put" && p.ends_with("big")).then_some(No::TooBig));
        fs::write(usb.join("big"), "big").unwrap();
        passes(e, 3, true);
        assert_eq!(listed(said), ["usb/big"]);
        // SAFETY: as above
        unsafe { libc::umount2(c(&usb).as_ptr(), libc::MNT_DETACH) };
        passes(e, 3, true);
        let away = listed(said);
        mount(&shm, &usb);
        passes(e, 4, true);
        let back = listed(said);
        // SAFETY: as above
        unsafe { libc::umount2(c(&usb).as_ptr(), libc::MNT_DETACH) };
        // SAFETY: as above
        unsafe { libc::umount2(c(&shm).as_ptr(), libc::MNT_DETACH) };
        fs::remove_dir_all(shm).unwrap();
        println!("away {away:?}\nback {back:?}\n{:#?}", lines(said));
        assert_eq!(back, ["usb/big"]);
    });
}

/// A name written in two letters (from a Mac): it can't be uploaded for a while, and then it can.
#[test]
fn a_name_in_two_letters_leaves_the_list() {
    setting(|root, s, e, said| {
        s.no(|w, _| (w == "put").then_some(No::Locked));
        fs::write(root.join("cafe\u{301}.txt"), "c").unwrap();
        heard(e, "");
        passes(e, 2, false);
        println!("{:?}", listed(said));
        s.no(|_, _| None);
        e.waits.all_now();
        passes(e, 3, false);
        println!("{:#?}", lines(said));
        assert_eq!(listed(said), [""; 0]);
    });
}

/// The same edit on both sides, while the server had it locked. As the program runs by itself: when does it leave the list?
#[test]
fn the_same_on_both_sides_leaves_the_list_by_itself() {
    setting(|root, s, e, said| {
        fs::write(root.join("a.txt"), "a").unwrap();
        passes(e, 3, false);
        s.no(|w, _| (w == "put").then_some(No::Locked));
        fs::write(root.join("a.txt"), "edited").unwrap();
        heard(e, "");
        passes(e, 2, false);
        assert_eq!(listed(said), ["a.txt"]);
        s.no(|_, _| None);
        let id = s.real.on().find("a.txt").unwrap();
        s.real.on().write(id, b"edited".to_vec(), 9, true);
        passes(e, 10, false);
        let soon = listed(said);
        passes(e, 1, true);
        println!("{:#?}", lines(said));
        assert_eq!((soon, listed(said)), (vec![], vec![]));
    });
}

/// A new folder that may not be read, as the program runs by itself.
#[test]
fn a_new_folder_that_may_not_be_read_is_on_the_list_by_itself() {
    setting(|root, _, e, said| {
        use std::os::unix::fs::PermissionsExt;
        let may = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        may(root, 0o777);
        passes(e, 3, false);
        fs::create_dir(root.join("db")).unwrap();
        fs::write(root.join("db/data"), "x").unwrap();
        may(&root.join("db"), 0o700);
        // SAFETY: as above
        unsafe { libc::setfsuid(65534) };
        heard(e, "");
        passes(e, 6, false);
        // SAFETY: as above
        unsafe { libc::setfsuid(0) };
        println!("{:#?}", lines(said));
        assert_eq!(listed(said), ["db"]);
    });
}

/// A new folder in a share where nothing may be added. For a moment it can't be read, and then it can: it still doesn't sync.
#[test]
fn can_be_read_again_isnt_settled() {
    setting(|root, s, e, said| {
        use std::os::unix::fs::PermissionsExt;
        let may = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        may(root, 0o777);
        s.real.on().add(TOP_ID, "R", None, 0, false);
        passes(e, 3, true);
        may(&root.join("R"), 0o777);
        fs::create_dir(root.join("R/new")).unwrap();
        fs::write(root.join("R/new/x"), "x").unwrap();
        may(&root.join("R/new"), 0o777);
        // SAFETY: as above
        unsafe { libc::setfsuid(65534) };
        passes(e, 3, true);
        let first = listed(said);
        // SAFETY: as above
        unsafe { libc::setfsuid(0) };
        may(&root.join("R/new"), 0o700);
        // SAFETY: as above
        unsafe { libc::setfsuid(65534) };
        passes(e, 2, true);
        let shut = listed(said);
        // SAFETY: as above
        unsafe { libc::setfsuid(0) };
        may(&root.join("R/new"), 0o777);
        passes(e, 4, true);
        println!("{:#?}", lines(said));
        assert!(!s.real.on().files().contains_key("R/new"), "the setup");
        let last = listed(said);
        assert!(
            [&first, &shut, &last]
                .iter()
                .all(|l| l.contains(&"R/new".to_string())),
            "{first:?} {shut:?} {last:?}"
        );
    });
}

/// A mail program's folder: each file has a name that the server doesn't take. What does a look at it take, and what when the
/// person takes them out again?
#[test]
#[ignore = "slow"]
fn a_hundred_thousand() {
    setting(|root, s, e, _| {
        let many: usize = std::env::var("DD_N").map_or(100_000, |n| n.parse().unwrap());
        fs::create_dir(root.join("d")).unwrap();
        fs::write(root.join("keep"), "k").unwrap();
        passes(e, 2, true);
        for n in 0..many {
            fs::write(root.join(format!("d/{n}\\2,S")), "h").unwrap();
        }
        let _ = s;
        let time = |e: &mut Engine, what: &str| {
            let t = Instant::now();
            let r = e.pass(false, false);
            println!("{what}: {:?} {r:?}, {} told of", t.elapsed(), e.said.len());
        };
        for what in ["first", "second", "third"] {
            heard(e, "d");
            time(e, what);
        }
        heard(e, "");
        time(e, "beside it");
        for n in 0..many {
            fs::remove_file(root.join(format!("d/{n}\\2,S"))).unwrap();
        }
        heard(e, "d");
        time(e, "taken out");
        assert!(e.said.is_empty());
    });
}
