//! Goes back in time on a throwaway Nextcloud (scripts/nextcloud-server.sh):
//!     DDC_NEXTCLOUD="http://127.0.0.1:8034 anna made-up-anna" cargo test -p drivedeck-core --test nextcloud_timemachine -- --ignored --nocapture

use drivedeck_core::cloud::No;
use drivedeck_core::nextcloud::timemachine::{Back, Do};
use drivedeck_core::nextcloud::{self, Account, Over};
use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// (Written as the app keeps it: nothing else may make one up.)
fn account() -> Account {
    let all = std::env::var("DDC_NEXTCLOUD").expect("DDC_NEXTCLOUD");
    let w: Vec<&str> = all.split_whitespace().collect();
    let home = std::env::temp_dir().join(format!("ddc-desk-{}", std::process::id()));
    let dir = home.join("drivedeck/nextcloud/made-up");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        r#"{{"server":"{}","login":"{1}","user":"{1}","name":"{1}","password":"{2}"}}"#,
        w[0], w[1], w[2]
    );
    std::fs::write(dir.join("account.json"), text).unwrap();
    // SAFETY: this is the only test here, and it hasn't started anything yet.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &home) };
    let a = nextcloud::accounts().remove(0);
    std::fs::remove_dir_all(&home).unwrap();
    a
}

fn now() -> i64 {
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    t.as_secs() as i64
}

struct Dice(u64);
impl Dice {
    fn roll(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

type Files = BTreeMap<String, Option<Vec<u8>>>;

/// All files with their content, and all folders.
fn all(a: &Account, top: &str) -> Files {
    let (mut out, mut todo) = (BTreeMap::new(), vec![top.to_string()]);
    while !todo.is_empty() {
        let some: Vec<String> = std::mem::take(&mut todo);
        let look = |at: &String| {
            let read = |e: &nextcloud::Entry| match e.size {
                0 => Vec::new(),
                n => (0..5)
                    .find_map(|_| {
                        let r = a.part(&e.path, 0, n);
                        // (now and then a busy server says so)
                        if r.is_err() {
                            std::thread::sleep(Duration::from_secs(1));
                        }
                        r.ok()
                    })
                    .expect("the file"),
            };
            let all = sure(|| a.list(at)).1.into_iter();
            all.map(|e| ((!e.folder).then(|| read(&e)), e.path))
                .collect::<Vec<_>>()
        };
        std::thread::scope(|s| {
            let all: Vec<_> = some.iter().map(|at| s.spawn(move || look(at))).collect();
            for (is, path) in all.into_iter().flat_map(|t| t.join().unwrap()) {
                if is.is_none() {
                    todo.push(path.clone());
                }
                out.insert(path, is);
            }
        });
    }
    out
}

/// (now and then a busy server says so)
fn sure<T>(work: impl Fn() -> Result<T, No>) -> T {
    for _ in 0..5 {
        match work() {
            Err(e) if e.status == 503 => std::thread::sleep(Duration::from_secs(1)),
            r => return r.unwrap(),
        }
    }
    work().unwrap()
}

/// Something that a person might do, on the server and in `is` alike.
fn act(a: &Account, d: &mut Dice, top: &str, is: &mut Files, date: i64) {
    let files: Vec<&String> = is.iter().filter(|x| x.1.is_some()).map(|x| x.0).collect();
    let folders: Vec<&String> = is.iter().filter(|x| x.1.is_none()).map(|x| x.0).collect();
    let any: Vec<&String> = is.keys().collect();
    let pick =
        |d: &mut Dice, all: &[&String]| (!all.is_empty()).then(|| all[d.roll(all.len())].clone());
    let up = pick(d, &folders).filter(|_| d.roll(3) > 0);
    let new = format!(
        "{}/{}",
        up.unwrap_or(top.into()),
        ["a", "b", "c.txt", "d"][d.roll(4)]
    );
    let text = format!("{}", d.roll(1 << 30)).into_bytes();
    let (file, old) = (pick(d, &files), pick(d, &any));
    let within = |p: &str, f: &str| p == f || p.starts_with(&format!("{f}/"));
    match (d.roll(10), file, old) {
        (0 | 1, ..) if !is.contains_key(&new) => {
            sure(|| a.make_folder(&new));
            is.insert(new, None);
        }
        (2..=4, ..) if !is.contains_key(&new) => {
            sure(|| a.put(&new, &text, Over::Nothing, date));
            is.insert(new, Some(text));
        }
        (5 | 6, Some(p), _) => {
            // (the server knows a version by its date, and keeps one in two seconds at most)
            std::thread::sleep(Duration::from_millis(2100));
            let etag = sure(|| a.one(&p)).etag;
            sure(|| a.put(&p, &text, Over::This(&etag), date));
            is.insert(p, Some(text));
        }
        (7, _, Some(p)) => {
            sure(|| a.delete(&p, ""));
            is.retain(|x, _| !within(x, &p));
        }
        (8 | 9, _, Some(p)) if !is.contains_key(&new) && !within(&new, &p) => {
            sure(|| a.move_to(&p, "", &new));
            let all = std::mem::take(is);
            is.extend(all.into_iter().map(|(x, c)| match within(&x, &p) {
                true => (format!("{new}{}", &x[p.len()..]), c),
                false => (x, c),
            }));
        }
        _ => {}
    }
}

#[test]
#[ignore = "needs a throwaway Nextcloud"]
fn everything_is_as_it_was() {
    let a = account();
    let seed = std::env::var("SEED").ok().and_then(|s| s.parse().ok());
    let mut d = Dice(seed.unwrap_or(now() as u64 | 1));
    let rounds = std::env::var("ROUNDS").ok().and_then(|s| s.parse().ok());
    for round in 0..rounds.unwrap_or(3) {
        println!("round {round}, seed {}", d.0);
        let top = format!("Back {}", now());
        a.make_folder(&top).unwrap();
        let mut is = Files::new();
        for n in 0..25 {
            act(&a, &mut d, &top, &mut is, now() - 90_000 * (30 - n));
        }
        std::thread::sleep(Duration::from_millis(1500));
        let to = now();
        let was = is.clone();
        std::thread::sleep(Duration::from_millis(1500));
        for _ in 0..25 {
            act(&a, &mut d, &top, &mut is, now());
        }
        let between = all(&a, &top);
        assert_eq!(between, is);
        let aside = format!("Newer {to}");
        let go = |to: i64, was: &Files, aside: &str| {
            let events = a
                .events(to, &|| true)
                .unwrap()
                .expect("the Activity app is on")
                .events;
            let back = Back {
                to,
                ahead: 0,
                inside: &top,
                aside,
                date: &|_| None,
                go: &|| true,
            };
            let plan = a.way_back(&events, &back).unwrap();
            println!("{} events, {} steps", events.len(), plan.len());
            let mut trouble = Vec::new();
            a.go_back(&events, &back, &mut |s, r| {
                println!(
                    "  {:?} {}{}",
                    s.what,
                    s.path,
                    if r.is_ok() { "" } else { " !" }
                );
                if r.is_err() || matches!(s.what, Do::Gone | Do::NoVersion) {
                    trouble.push(format!("{s:?} {r:?}"));
                }
            })
            .unwrap();
            let is = all(&a, &top);
            assert!(trouble.is_empty(), "{trouble:#?}");
            assert_eq!(is, *was);
            // (nothing left to do)
            let left = a.way_back(&events, &back).unwrap();
            assert!(left.iter().all(|s| s.what == Do::Clear), "{left:?}");
        };
        std::thread::sleep(Duration::from_millis(1500));
        let then = now();
        std::thread::sleep(Duration::from_millis(1500));
        go(to, &was, &aside);
        // and that undone
        std::thread::sleep(Duration::from_millis(1500));
        go(then, &between, &format!("{aside} (2)"));
        for p in [&top, &aside, &format!("{aside} (2)")] {
            if a.one(p).is_ok() {
                a.delete(p, "").unwrap();
            }
        }
    }
}

/// On a server without its apps for the recycle bin and for versions:
///     for a in files_trashbin files_versions; do scripts/nextcloud-server.sh occ 34 app:disable $a; done
#[test]
#[ignore = "needs a throwaway Nextcloud without a recycle bin and versions"]
fn without_a_bin_or_versions() {
    let a = account();
    let top = format!("Bare {}", now());
    let at = |p: &str| format!("{top}/{p}");
    let wait = || std::thread::sleep(Duration::from_millis(2100));
    a.make_folder(&top).unwrap();
    for p in ["gone.txt", "changed.txt", "moved.txt"] {
        a.put(&at(p), b"then", Over::Nothing, now() - 9000).unwrap();
    }
    wait();
    let to = now();
    wait();
    a.delete(&at("gone.txt"), "").unwrap();
    let etag = a.one(&at("changed.txt")).unwrap().etag;
    a.put(&at("changed.txt"), b"now", Over::This(&etag), now())
        .unwrap();
    a.move_to(&at("moved.txt"), "", &at("elsewhere.txt"))
        .unwrap();
    a.put(&at("new.txt"), b"new", Over::Nothing, now()).unwrap();
    let events = a.events(to, &|| true).unwrap().unwrap().events;
    let aside = format!("{top} newer");
    let back = Back {
        to,
        ahead: 0,
        inside: &top,
        aside: &aside,
        date: &|_| None,
        go: &|| true,
    };
    let mut cant = Vec::new();
    a.go_back(&events, &back, &mut |s, r| {
        r.unwrap();
        if !s.works() {
            cant.push((s.path.clone(), s.what.clone()));
        }
    })
    .unwrap();
    // (told of what can't come back, and the rest is as it was)
    cant.sort_by(|a, b| a.0.cmp(&b.0));
    let want = vec![
        (at("changed.txt"), Do::NoVersion),
        (at("gone.txt"), Do::Gone),
    ];
    assert_eq!(cant, want);
    let is: Vec<_> = all(&a, &top).into_iter().collect();
    let want = vec![
        (at("changed.txt"), Some(b"now".to_vec())),
        (at("moved.txt"), Some(b"then".to_vec())),
    ];
    assert_eq!(is, want);
    let new = format!("{aside}/{}", at("new.txt"));
    assert_eq!(a.part(&new, 0, 3).unwrap(), b"new");
    a.delete(&top, "").unwrap();
    a.delete(&aside, "").unwrap();
}
