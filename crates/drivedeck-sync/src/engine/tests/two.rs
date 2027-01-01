//! One folder that two services sync at once, on two computers: what one brings, the other sees as a change made here.
//! (The other service is our own program too, with a server of its own: it stands for any that does its job.)

use super::*;

struct Pc {
    dir: PathBuf,
    root: PathBuf,
    stores: [PathBuf; 2],
}

fn pc(top: &Path, name: &str) -> Pc {
    let dir = top.join(name);
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    let stores = [dir.join("one"), dir.join("two")];
    stores.iter().for_each(|s| fs::create_dir(s).unwrap());
    Pc { dir, root, stores }
}

/// One person at two computers with a folder in two services. They change things in one place at a time and wait a moment
/// before they go on, but not for the services: those run when they please, and one may be far behind.
fn side_by_side(seed: u64) -> bool {
    let top = folder("two");
    let pcs = [pc(&top, "pc1"), pc(&top, "pc2")];
    let servers = [made_up(|_, _| None), made_up(|_, _| None)];
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let stop = AtomicBool::new(false);
    let log = Mutex::new(Vec::new());
    let say: Vec<Box<dyn Fn(Event) + Sync>> = (0..4)
        .map(|i| {
            let log = &log;
            let at = format!("pc{} service{}", i / 2 + 1, i % 2 + 1);
            Box::new(move |e: Event| log.lock().unwrap().push(format!("{at} {e:?}"))) as _
        })
        .collect();
    let mut engines: Vec<Engine> = (0..4)
        .map(|i| {
            let (p, s) = (&pcs[i / 2], i % 2);
            let mut e = engine(&p.stores[s], &servers[s], &stop, &say[i]);
            let mut d = Disk::new(&p.root);
            d.own = format!("s{s}-");
            e.disk = Arc::new(d);
            e.set.rules.guest = true;
            // (whatever isn't settled by itself must not need it)
            e.set.patience = Duration::from_secs(3600);
            e
        })
        .collect();
    let mut people: Vec<People> = pcs
        .iter()
        .map(|p| People {
            dice: Dice(dice.roll(1 << 30) as u64 | 1),
            root: p.root.clone(),
            dear: HashSet::new(),
            moved: Vec::new(),
            old: HashSet::new(),
            cut: Vec::new(),
            was: HashMap::new(),
            n: 0,
            online: false,
            between: false,
            by: HashMap::new(),
            log: Log::default(),
            names: names(6),
        })
        .collect();
    let tell = |why: &str| {
        let log = log.lock().unwrap();
        format!(
            "seed {seed}: {why}\npc1 {}\npc2 {}\none {}\ntwo {}\n{}",
            show(local(&pcs[0].root)),
            show(local(&pcs[1].root)),
            show(servers[0].on().files()),
            show(servers[1].on().files()),
            log[log
                .len()
                .saturating_sub(std::env::var("DD_LOG").map_or(12, |n| n.parse().unwrap()))..]
                .join("\n")
        )
    };
    let (mut n, mut dear) = (0, HashSet::new());
    for _ in 0..2 + dice.roll(4) {
        // someone sits down at one of them, which has at least one of the services up to date
        let at = dice.roll(2);
        let s = dice.roll(2);
        for e in [(1 - at) * 2 + s, at * 2 + s] {
            engines[e].dirty = None;
            // (a clash that waits for the other service may be in the way)
            settle(&mut engines[e]);
        }
        for _ in 0..1 + dice.roll(4) {
            people[at].n = n;
            people[at].dear = std::mem::take(&mut dear);
            people[at].here();
            n = people[at].n + 1;
            dear = std::mem::take(&mut people[at].dear);
            log.lock().unwrap().push(format!(
                "-- someone at pc{}: {}",
                at + 1,
                show(local(&pcs[at].root))
            ));
        }
        for _ in 0..dice.roll(8) {
            let e = dice.roll(4);
            engines[e].dirty = None;
            let r = engines[e].pass(true, false);
            assert!(r.is_ok(), "{}", tell(&format!("{r:?}")));
        }
    }
    // all four till none has anything to do any more: a loop never gets there
    let calm = |e: &mut Engine| e.pass(true, false) == Ok(End::Done(false)) && !e.began;
    let rest = |engines: &mut Vec<Engine>| {
        (0..30).any(|_| {
            engines.iter_mut().for_each(|e| {
                e.waits.all_now();
                e.said.clear();
                e.dirty = None;
            });
            let all: Vec<bool> = engines.iter_mut().map(calm).collect();
            all.iter().all(|c| *c)
        })
    };
    // (now and then nothing but time tells that the other service won't bring the same any more)
    let patient = !rest(&mut engines);
    if patient {
        engines
            .iter_mut()
            .for_each(|e| e.set.patience = Duration::ZERO);
        assert!(rest(&mut engines), "{}", tell("no rest"));
    }
    // (a file and a folder with one name: that's for the person to settle, and it was said)
    if log.lock().unwrap().iter().any(|l| l.contains("SameName")) {
        fs::remove_dir_all(top).unwrap();
        return false;
    }
    let sides = [
        local(&pcs[0].root),
        local(&pcs[1].root),
        servers[0].on().files(),
        servers[1].on().files(),
    ];
    let copies = sides.iter().flat_map(|s| s.keys()).filter(|p| is_copy(p));
    let copies = copies.count();
    assert!(patient || copies == 0, "{}", tell("a needless copy"));
    // (one that clashed in both services, where the older version came first: see `brought_late`)
    assert!(copies <= 3, "{}", tell("too many copies"));
    for t in &dear {
        let there = |s: &BTreeMap<_, Option<Vec<u8>>>| s.values().flatten().any(|x| x == t);
        let lost = format!("lost {:?}", String::from_utf8_lossy(t));
        assert!(sides.iter().any(there), "{}", tell(&lost));
    }
    let sides = sides.map(|s| {
        s.into_iter()
            .filter(|(p, _)| !is_copy(p))
            .map(|(p, t)| (nfc(&p), t))
            .collect::<BTreeMap<_, _>>()
    });
    assert!(
        sides.iter().all(|s| *s == sides[0]),
        "{}",
        tell("not the same")
    );
    fs::remove_dir_all(&pcs[0].dir).unwrap();
    fs::remove_dir_all(top).unwrap();
    copies > 0
}

#[test]
fn two_services_in_one_folder_come_to_rest() {
    let (from, to) = how_many(300);
    let next = std::sync::atomic::AtomicU64::new(from);
    let copies = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= to {
                        return;
                    }
                    copies.fetch_add(side_by_side(seed) as u64, Ordering::Relaxed);
                }
            });
        }
    });
    let copies = copies.into_inner();
    println!("{copies} of {} left a copy that nobody needs", to - from);
    assert!(copies <= 2 + (to - from) / 50);
}

/// Somebody puts a folder into a new one with its name, and does the same on the other computer through the other service: a
/// folder's own ETag doesn't change when it's moved, and yet what's in it now has to be listed.
#[test]
fn a_folder_put_into_itself_is_listed_again() {
    side_by_side(610227);
}
