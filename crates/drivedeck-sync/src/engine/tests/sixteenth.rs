//! What the sixteenth round of reading tried.
use super::*;
use crate::watch::Watch;

fn later(e: &mut Engine) {
    e.waits.all_now();
    e.dirty = None;
    e.pass(false, false).unwrap();
}

/// On the train, the connection breaks while a new photo is sent: it never gets there. It's deleted here. In the evening the
/// very same photo is put online from the phone. Nobody deleted that one.
fn never_arrived(act: impl FnOnce(&Path), want: &str) {
    let dir = folder("sixteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("x"), "x").unwrap();
    let next = Arc::new(AtomicBool::new(false));
    let n2 = next.clone();
    let s = made_up(move |before, what| {
        let cut = before && what == "put" && n2.swap(false, Ordering::Relaxed);
        cut.then(|| No::Refused(0, "cut off".into()))
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::write(root.join("photo.jpg"), "photo").unwrap();
    next.store(true, Ordering::Relaxed);
    e.dirty = None;
    e.pass(false, false).unwrap();
    assert!(s.on().find("photo.jpg").is_none());
    act(&root);
    // (hours go by)
    for _ in 0..5 {
        later(&mut e);
    }
    assert!(s.on().find("photo.jpg").is_none());
    s.on()
        .add(TOP_ID, "photo.jpg", Some(b"photo".to_vec()), 5, true);
    for _ in 0..5 {
        later(&mut e);
    }
    let up = show(s.on().files());
    let trash = s.on().trash.clone();
    fs::remove_dir_all(dir).unwrap();
    assert_eq!((up.as_str(), trash.len()), (want, 0), "{:?}", said.lock());
}
#[test]
fn a_photo_that_never_arrived_and_comes_from_the_phone() {
    never_arrived(
        |r| fs::remove_file(r.join("photo.jpg")).unwrap(),
        "photo.jpg=photo  x=x",
    );
}

/// As the engine looks at folders by what the watch tells, with somebody doing things in every gap: in the end, whatever is
/// written anywhere is heard of.
#[test]
fn whatever_happens_every_folder_is_heard_of() {
    use std::os::unix::fs::MetadataExt;
    let seeds: u64 = std::env::var("DD_SEEDS").map_or(400, |s| s.parse().unwrap());
    let from: u64 = std::env::var("DD_FROM").map_or(1, |s| s.parse().unwrap());
    for seed in from..from + seeds {
        let base = folder("sixteenth-watch");
        let (root, out) = (base.join("files"), base.join("out"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&out).unwrap();
        let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let w = Watch::new(&root).unwrap();
        let mut log = Vec::new();
        let dirs = |at: &Path| -> Vec<PathBuf> {
            let all = local(at).into_iter().filter(|(_, t)| t.is_none());
            all.map(|(p, _)| at.join(p)).collect()
        };
        let act = |dice: &mut Dice, log: &mut Vec<String>| {
            let mut ups = dirs(&root);
            ups.push(root.clone());
            let up = ups[dice.roll(ups.len())].clone();
            let to = up.join(["a", "b", "c"][dice.roll(3)]);
            let all = dirs(&root);
            let any = (!all.is_empty()).then(|| all[dice.roll(all.len())].clone());
            let outs: Vec<PathBuf> = fs::read_dir(&out)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            let r = match (dice.roll(6), any) {
                (0 | 1, _) => (fs::create_dir(&to), format!("mkdir {to:?}")),
                (2 | 3, Some(a)) => (fs::rename(&a, &to), format!("mv {a:?} {to:?}")),
                (4, Some(a)) => {
                    let t = out.join(format!("{}", log.len()));
                    (fs::rename(&a, &t), format!("out {a:?} {t:?}"))
                }
                (_, _) if !outs.is_empty() => {
                    let o = &outs[dice.roll(outs.len())];
                    (fs::rename(o, &to), format!("in {o:?} {to:?}"))
                }
                _ => return,
            };
            if r.0.is_ok() {
                log.push(r.1.replace(base.to_str().unwrap(), ""));
            }
        };
        // what the looker knows: folder -> its number
        let mut known: BTreeMap<PathBuf, u64> = BTreeMap::new();
        let mut news = crate::watch::News {
            all: true,
            ..Default::default()
        };
        let ino = |p: &Path| fs::symlink_metadata(root.join(p)).ok().map(|m| m.ino());
        for round in 0..40 {
            let busy = round < 12;
            let mut todo: Vec<(PathBuf, bool)> = Vec::new();
            if news.all {
                known.clear();
                todo.push((PathBuf::new(), true));
            } else {
                for d in &news.dirs {
                    let d = d
                        .ancestors()
                        .find(|a| known.contains_key(*a))
                        .unwrap_or(Path::new(""));
                    todo.push((d.to_path_buf(), false));
                }
            }
            log.push(format!("look {:?} all {}", todo, news.all));
            let mut gone: Vec<PathBuf> = Vec::new();
            while let Some((d, deep)) = todo.pop() {
                if busy && dice.roll(4) == 0 {
                    act(&mut dice, &mut log);
                }
                // (asked before: whatever takes its place from here on is seen to be another one)
                let n = ino(&d);
                w.add(&d);
                log.push(format!("  add {d:?} deep {deep} {:?}", ino(&d)));
                if busy && dice.roll(6) == 0 {
                    act(&mut dice, &mut log);
                }
                let (Some(n), Some(_)) = (n, ino(&d)) else {
                    known.retain(|k, _| !k.starts_with(&d));
                    gone.extend(d.parent().map(Path::to_path_buf));
                    continue;
                };
                known.insert(d.clone(), n);
                let mut kids = Vec::new();
                for e in fs::read_dir(root.join(&d)).into_iter().flatten().flatten() {
                    kids.push(d.join(e.file_name()));
                }
                let was: Vec<PathBuf> = known
                    .keys()
                    .filter(|k| k.parent() == Some(&d) && **k != d)
                    .cloned()
                    .collect();
                for k in was.iter().filter(|k| !kids.contains(k)) {
                    known.retain(|x, _| !x.starts_with(k));
                }
                for k in kids {
                    let same = known.get(&k).copied() == ino(&k) && known.contains_key(&k);
                    if deep || !same {
                        known.retain(|x, _| !x.starts_with(&k) || deep && *x == k);
                        todo.push((k, true));
                    }
                }
            }
            if busy {
                for _ in 0..dice.roll(4) {
                    act(&mut dice, &mut log);
                }
            }
            news = w.wait(Duration::ZERO);
            // (as the engine does, the one above is looked at again)
            news.dirs.extend(gone.drain(..));
            log.push(format!("heard {news:?}"));
            if !busy && news == Default::default() {
                break;
            }
        }
        for d in dirs(&root) {
            fs::write(d.join("f"), "1").unwrap();
            let n = w.wait(Duration::ZERO);
            let rel = d.strip_prefix(&root).unwrap();
            assert!(
                n.all || n.dirs.contains(rel),
                "seed {seed}: {rel:?} heard {n:?}\n{}",
                log.join("\n")
            );
        }
        fs::remove_dir_all(base).unwrap();
    }
}

/// Something in front of the server (a filter against attacks) hangs up on whatever has one certain name in its address.
struct Filter(Made0);
impl Filter {
    fn no(&self, path: &str) -> Got<()> {
        match path.contains("passwd") {
            true => Err(No::Offline("it hung up".into())),
            false => Ok(()),
        }
    }
}
impl Server for Filter {
    fn about(&self) -> Got<About> {
        self.0.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        self.no(path)?;
        self.0.look(path)
    }
    fn list(&self, path: &str) -> Got<Listing> {
        self.no(path)?;
        self.0.list(path)
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        self.no(path)?;
        self.0.get(path, etag, from, to, far)
    }
    fn put(&self, up: Upload) -> Got<Made> {
        self.no(up.path)?;
        self.0.put(up)
    }
    fn make_dir(&self, path: &str) -> Got<Made> {
        self.no(path)?;
        self.0.make_dir(path)
    }
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        self.no(from)?;
        self.no(to)?;
        self.0.rename(from, to, etag)
    }
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        self.no(path)?;
        self.0.delete(path, etag)
    }
}

/// A new file has such a name. That one can't sync. And all the others?
#[test]
fn one_new_file_that_nobody_can_ask_about() {
    let dir = folder("sixteenth");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("x"), "x").unwrap();
    let s = Filter(made_up(|_, _| None));
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    fs::write(root.join("passwd.txt"), "p").unwrap();
    e.dirty = None;
    let mut all = vec![e.pass(false, false)];
    fs::write(root.join("letter.txt"), "a letter").unwrap();
    for _ in 0..5 {
        e.waits.all_now();
        e.dirty = None;
        all.push(e.pass(false, false));
    }
    let up = show(s.0.on().files());
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up, "letter.txt=a letter  x=x", "{all:?}");
}
