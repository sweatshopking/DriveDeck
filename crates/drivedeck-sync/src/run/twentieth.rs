//! What the twentieth round of reading tried.
use super::*;
use crate::engine::tests::twentieth::{Bad, serve};
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};

/// The server is in maintenance and says "come back in fifteen minutes". Meanwhile some program writes a line into a file in
/// the folder every second or so. How often is the server asked in half a minute?
#[test]
fn come_back_later_while_somebody_writes() {
    let _one = ONE.lock();
    let dir = crate::local::tests::folder("later");
    let root = dir.join("files");
    std::fs::create_dir(&root).unwrap();
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let begin = Instant::now();
    let (base, _f) = serve(Box::new(move |before, _, _| {
        // (all is well at first)
        if begin.elapsed() < Duration::from_secs(8) {
            return None;
        }
        n2.fetch_add(before as usize, Ordering::Relaxed);
        Some(Bad::Says(503, Some(900)))
    }));
    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .build()
        .into();
    let d = Dav::new(agent, &base, "a", "b", "a");
    let store = Store::open(&dir.join("store")).unwrap();
    let said = Mutex::new(Vec::new());
    let hear = |e: Event| said.lock().unwrap().push(format!("{e:?}"));
    let disk = Disk::new(&root);
    let mut e = Engine::new(disk, &d, store, Scope::default(), &STOP, &hear);
    let r2 = root.clone();
    std::thread::spawn(move || {
        for k in 0..45 {
            std::fs::write(r2.join("log.txt"), format!("{k}")).unwrap();
            std::thread::sleep(Duration::from_millis(1000));
        }
        STOP.store(true, Ordering::Relaxed);
    });
    let a = Args {
        confdir: dir.join("conf"),
        monitor: true,
        ..Args::default()
    };
    let cfg = ClientConfig::load(&a.confdir);
    let _ = stay(&a, &cfg, &mut e, &root, &|| false, &mut 0, &Push::default());
    drop(e);
    let _ = std::fs::remove_dir_all(dir);
    STOP.store(false, Ordering::Relaxed);
    let n = n.load(Ordering::Relaxed);
    assert!(n <= 2, "asked {n} times in half a minute");
}

/// (what stops one of these stops the other, too)
static ONE: Mutex<()> = Mutex::new(());

/// The server says that something changed: it's looked at soon. It says so fifty times a second, as when somebody uploads a
/// whole album: then it's looked at now and then. It says so, but it also wants to be left alone: that's what it gets.
#[test]
fn what_the_server_says_by_itself() {
    let _one = ONE.lock();
    let dir = crate::local::tests::folder("push");
    let root = dir.join("files");
    std::fs::create_dir(&root).unwrap();
    let n = Arc::new(AtomicUsize::new(0));
    let busy = Arc::new(AtomicBool::new(false));
    let (n2, busy2) = (n.clone(), busy.clone());
    let (base, _f) = serve(Box::new(move |before, _, _| {
        n2.fetch_add(before as usize, Ordering::Relaxed);
        let busy = busy2.load(Ordering::Relaxed);
        busy.then_some(Bad::Says(503, Some(900)))
    }));
    let agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .build()
        .into();
    let d = Dav::new(agent, &base, "a", "b", "a");
    let store = Store::open(&dir.join("store")).unwrap();
    let hear = |_: Event| ();
    let mut e = Engine::new(Disk::new(&root), &d, store, Scope::default(), &STOP, &hear);
    let a = Args {
        confdir: dir.join("conf"),
        monitor: true,
        ..Args::default()
    };
    let cfg = ClientConfig::load(&a.confdir);
    let push = Push::default();
    let asked = || n.swap(0, Ordering::Relaxed);
    let secs = |s: u64| std::thread::sleep(Duration::from_secs(s));
    std::thread::scope(|s| {
        s.spawn(|| {
            // (whether all is well or not)
            struct End;
            impl Drop for End {
                fn drop(&mut self) {
                    STOP.store(true, Ordering::Relaxed);
                }
            }
            let _end = End;
            secs(5);
            assert!(asked() > 0);
            secs(3);
            assert_eq!(asked(), 0, "nobody said anything");
            push.tell();
            secs(3);
            let one = asked();
            assert!((1..=3).contains(&one), "{one} questions for one look");
            for _ in 0..500 {
                push.tell();
                std::thread::sleep(Duration::from_millis(20));
            }
            let all = asked();
            assert!(
                (3 * one..=7 * one).contains(&all),
                "{all} questions, and {one} in a look"
            );
            busy.store(true, Ordering::Relaxed);
            // (it has to ask once to hear that, and what was said before may have been looked at already)
            push.tell();
            secs(4);
            asked();
            for _ in 0..50 {
                push.tell();
                std::thread::sleep(Duration::from_millis(100));
            }
            assert_eq!(asked(), 0, "it wants to be left alone");
        });
        let _ = stay(&a, &cfg, &mut e, &root, &|| false, &mut 0, &push);
    });
    STOP.store(false, Ordering::Relaxed);
    drop(e);
    let _ = std::fs::remove_dir_all(dir);
}

/// (alone: it takes minutes, and stops all that runs here)
#[test]
#[ignore = "takes minutes"]
fn fuzz_as_it_runs() {
    let from: u64 = std::env::var("DD_SEED").map_or(1, |s| s.parse().unwrap());
    let many: u64 = std::env::var("DD_MANY").map_or(12, |s| s.parse().unwrap());
    let wait = std::sync::Barrier::new(many as usize);
    let run = |e: &mut Engine, root: &Path| {
        let a = Args {
            confdir: "/dev/shm/dd-none".into(),
            monitor: true,
            force: true,
            ..Args::default()
        };
        let cfg = ClientConfig::load(&a.confdir);
        let _ = stay(&a, &cfg, e, root, &|| false, &mut 0, &Push::default());
    };
    let bad: Vec<String> = std::thread::scope(|s| {
        let all: Vec<_> = (from..from + many)
            .map(|n| {
                let (wait, run) = (&wait, &run);
                s.spawn(move || crate::engine::tests::twentieth::it_runs(n, &STOP, run, wait))
            })
            .collect();
        all.into_iter()
            .filter_map(|t| t.join().unwrap().err())
            .collect()
    });
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// The folder is a link to a drive that comes a moment after this program. Yesterday all was the same. Before the drive was
/// unplugged somebody wrote on in "letter.txt". Nobody did anything online.
#[test]
#[ignore = "alone: it stops all that runs here"]
fn a_link_to_a_drive_that_comes_a_moment_later() {
    let dir = crate::local::tests::folder("golink");
    // SAFETY: only this test runs
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", dir.join("conf"));
        std::env::set_var("XDG_DATA_HOME", dir.join("data"));
    }
    let (base, _f) = serve(Box::new(|_, _, _| None));
    let first = drivedeck_core::nextcloud::dir().join("x");
    std::fs::create_dir_all(&first).unwrap();
    let text = format!(
        "{{\"server\":\"{base}\",\"login\":\"a\",\"user\":\"a\",\"name\":\"a\",\"password\":\"b\"}}"
    );
    std::fs::write(first.join("account.json"), text).unwrap();
    let who = drivedeck_core::nextcloud::accounts().remove(0);
    std::fs::remove_dir_all(&first).unwrap();
    who.keep().unwrap();
    let (drive, link) = (dir.join("drive"), dir.join("Nextcloud"));
    std::fs::create_dir(&drive).unwrap();
    std::os::unix::fs::symlink(&drive, &link).unwrap();
    for n in ["letter.txt", "b.txt"] {
        std::fs::write(drive.join(n), n).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(1000);
        File::options()
            .write(true)
            .open(drive.join(n))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    std::fs::write(
        who.folder().join("config"),
        format!("sync_dir = \"{}\"\n", link.display()),
    )
    .unwrap();
    let a = Args {
        confdir: who.folder(),
        monitor: true,
        ..Args::default()
    };
    let cfg = ClientConfig::load(&a.confdir);
    let run = |during: &dyn Fn()| {
        STOP.store(false, Ordering::Relaxed);
        std::thread::scope(|s| {
            let t = s.spawn(|| go(&a, &cfg, &|| false));
            during();
            STOP.store(true, Ordering::Relaxed);
            println!("{:?}", t.join().unwrap());
        });
    };
    run(&|| std::thread::sleep(Duration::from_secs(6)));
    let away = dir.join("unplugged");
    std::fs::rename(&drive, &away).unwrap();
    std::fs::write(away.join("letter.txt"), "letter.txt, and more").unwrap();
    std::thread::sleep(Duration::from_secs(4));
    run(&|| {
        std::thread::sleep(Duration::from_secs(2));
        std::fs::rename(&away, &drive).unwrap();
        std::thread::sleep(Duration::from_secs(45));
        std::fs::write(drive.join("new.txt"), "new").unwrap();
        std::thread::sleep(Duration::from_secs(40));
    });
    let mut is: Vec<String> = std::fs::read_dir(&drive)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    is.sort();
    let there = crate::engine::tests::twentieth::names_on(&_f);
    let _ = std::fs::remove_dir_all(dir);
    assert_eq!(
        (is.join(" "), there),
        (
            "b.txt letter.txt new.txt".into(),
            "b.txt letter.txt new.txt".into()
        )
    );
}
