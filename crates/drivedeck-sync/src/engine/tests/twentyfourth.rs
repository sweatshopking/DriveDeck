//! What the twenty-fourth round of reading tried: how programs really save, what a server really refuses, and what the
//! person is told.
use super::*;
use crate::scope::PART;
use std::fs::File;

// ---------------------------------------------------------------- programs that save in their own ways

type Do = Box<dyn FnOnce(&Path)>;

/// Steps of one program, each a call or two to the system. Whatever fails was in some other program's way.
fn program(d: &mut Dice, root: &Path, n: &mut usize, steady: bool) -> Vec<Do> {
    let all = local(root);
    let pick = |d: &mut Dice, dir: bool| -> Option<String> {
        let some: Vec<&String> = all
            .iter()
            .filter(|(_, t)| t.is_none() == dir)
            .map(|x| x.0)
            .collect();
        (!some.is_empty()).then(|| some[d.roll(some.len())].clone())
    };
    let dir = match d.roll(3) {
        0 => pick(d, true).unwrap_or_default(),
        _ => String::new(),
    };
    let names = ["a.odt", "b.db", "c", "sub", "log", "log.1", "log.2"];
    let new = join(&dir, names[d.roll(names.len())]);
    let f = pick(d, false).unwrap_or(new.clone());
    *n += 1;
    let k = *n;
    let text = format!("text {k} {}", "x".repeat(k % 7));
    let mut out: Vec<Do> = Vec::new();
    macro_rules! go {
        ($r:ident; $($e:tt)*) => { out.push(Box::new(move |$r: &Path| { let _ = $r; let _ = (|| -> std::io::Result<()> { $($e)*; Ok(()) })(); })) };
    }
    let old = |p: &Path, s: u64| -> std::io::Result<()> {
        std::fs::File::options()
            .write(true)
            .open(p)?
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(s))
    };
    let (f2, f3, t2) = (f.clone(), f.clone(), text.clone());
    match d.roll(16) {
        // vim: the old one aside, a new one, and the old one away
        0 => {
            let b = format!("{f}~");
            let b2 = b.clone();
            go!(r; fs::rename(r.join(&f), r.join(&b))?);
            go!(r; fs::write(r.join(&f2), &text[..3])?);
            go!(r; fs::write(r.join(&f3), &t2)?);
            go!(r; fs::remove_file(r.join(&b2))?);
        }
        // over itself: emptied, and written in two goes with the file open all the time
        1 | 2 => {
            let h = std::sync::Arc::new(Mutex::new(None));
            let (h2, h3, h4) = (h.clone(), h.clone(), h.clone());
            go!(r; *h.lock().unwrap() = Some(File::create(r.join(&f))?));
            go!(r; if let Some(f) = &mut *h2.lock().unwrap() {
                f.write_all(&text.as_bytes()[..4])?
            });
            go!(r; if let Some(f) = &mut *h3.lock().unwrap() {
                f.write_all(&t2.as_bytes()[4..])?
            });
            go!(r; *h4.lock().unwrap() = None);
        }
        // KDE and GNOME: beside it, and over it
        3 => {
            let t = format!("{f}.Xy{k}");
            let t4 = t.clone();
            go!(r; fs::write(r.join(&t), &text)?);
            go!(r; fs::rename(r.join(&t4), r.join(&f2))?);
        }
        // LibreOffice with a backup
        4 => {
            let (t, b) = (join(&dir, &format!("lu{k}.tmp")), format!("{f}.bak"));
            let (t4, b2) = (t.clone(), b.clone());
            go!(r; fs::write(r.join(&t), &text)?);
            go!(r; fs::rename(r.join(&f), r.join(&b))?);
            go!(r; fs::rename(r.join(&t4), r.join(&f2))?);
            go!(r; fs::remove_file(r.join(&b2))?);
        }
        // a second name as the backup, and a new one over the first
        5 => {
            let (t, b) = (format!("{f}.new{k}"), format!("{f}~"));
            let t4 = t.clone();
            go!(r; fs::hard_link(r.join(&f), r.join(&b))?);
            go!(r; fs::write(r.join(&t), &text)?);
            go!(r; fs::rename(r.join(&t4), r.join(&f2))?);
        }
        // logs move up
        6 => {
            let at = |x: &str| join(&dir, x);
            let (a, b, c) = (at("log"), at("log.1"), at("log.2"));
            let (a2, b2, a3) = (a.clone(), b.clone(), a.clone());
            go!(r; fs::remove_file(r.join(&c))?);
            let c = at("log.2");
            go!(r; fs::rename(r.join(&b), r.join(&c))?);
            go!(r; fs::rename(r.join(&a), r.join(&b2))?);
            go!(r; fs::write(r.join(&a2), &text)?);
            go!(r; {
                let mut f = File::options().append(true).open(r.join(&a3))?;
                f.write_all(b"more")?
            });
        }
        // two change places at once
        7 | 8 => {
            let dirs = d.roll(2) == 0;
            let (a, b) = (pick(d, dirs), pick(d, d.0.is_multiple_of(3)));
            if let (Some(a), Some(b)) = (a, b) {
                go!(r; crate::local::exchange(&r.join(&a), &r.join(&b))?);
            }
        }
        // rsync -t: a hidden one, with its old date, and over it
        9 if steady => {
            let t = format!("{f}.rs{k}");
            let (t4, t5) = (t.clone(), t.clone());
            go!(r; fs::write(r.join(&t), &text)?);
            go!(r; old(&r.join(&t4), 1_000_000_000 + (k % 2) as u64)?);
            go!(r; fs::rename(r.join(&t5), r.join(&f2))?);
        }
        // one file under two names, written to by the second, and the first goes
        10 => {
            let b = new.clone();
            let b2 = b.clone();
            go!(r; fs::hard_link(r.join(&f), r.join(&b))?);
            go!(r; {
                let mut f = File::options().append(true).open(r.join(&b2))?;
                f.write_all(b"+2")?
            });
            go!(r; fs::remove_file(r.join(&f2))?);
        }
        // a program brings its folder up to date: a new one beside it, the old one aside, the new one in its place
        11 | 12 => {
            let Some(dir) = pick(d, true) else {
                go!(r; fs::create_dir_all(r.join("sub/in"))?);
                go!(r; fs::write(r.join("sub/in/x"), &text)?);
                return out;
            };
            let (a, b) = (format!("{dir}.new"), format!("{dir}.old"));
            let (a1, a2, a3, b2) = (a.clone(), a.clone(), a.clone(), b.clone());
            let d2 = dir.clone();
            go!(r; fs::create_dir(r.join(&a))?);
            go!(r; fs::write(r.join(&a1).join("x"), &text)?);
            // (some of it is only linked over from the old one)
            let d3 = dir.clone();
            go!(r; for e in fs::read_dir(r.join(&d3))? {
                let e = e?;
                let _ = fs::hard_link(e.path(), r.join(&a2).join(e.file_name()));
            });
            go!(r; fs::rename(r.join(&dir), r.join(&b))?);
            go!(r; fs::rename(r.join(&a3), r.join(&d2))?);
            go!(r; fs::remove_dir_all(r.join(&b2))?);
        }
        // a folder is unpacked, with old dates
        13 => {
            let at = join(&dir, &format!("pack{}", k % 3));
            let (a2, a3) = (at.clone(), at.clone());
            go!(r; fs::create_dir(r.join(&at))?);
            for x in ["one", "two"] {
                let (p, p2, t) = (
                    format!("{a2}/{x}"),
                    format!("{a2}/{x}"),
                    format!("{text}{x}"),
                );
                go!(r; fs::write(r.join(&p), &t)?);
                if steady {
                    go!(r; old(&r.join(&p2), 1_100_000_000)?);
                }
            }
            if d.roll(2) == 0 {
                go!(r; fs::remove_dir_all(r.join(&a3))?);
            }
        }
        // copied to another place with its date, and then away from the first one, as over a drive's edge
        14 => {
            let (a, b) = (f.clone(), new.clone());
            let (a2, b2, a3) = (a.clone(), b.clone(), a.clone());
            if a != b {
                go!(r; fs::copy(r.join(&a), r.join(&b)).map(drop)?);
                go!(r; {
                    let t = fs::metadata(r.join(&a2))?.modified()?;
                    File::options().write(true).open(r.join(&b2))?.set_modified(t)?
                });
                go!(r; fs::remove_file(r.join(&a3))?);
            }
        }
        _ => {
            go!(r; fs::remove_file(r.join(&f))?);
            go!(r; fs::write(r.join(&new), &text)?);
        }
    }
    out
}

/// Several programs save, each in its way, while this one runs. Nobody does anything online. So nothing here may change, no
/// copies may come, and in the end both sides are the same.
fn programs(seed: u64, steady: bool, hears: bool) -> Result<(), String> {
    let dir = folder("programs");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    // (each of another size: on a simple drive two of one size and date can change places without anybody seeing it)
    for f in ["a.odt", "b.db", "log", "log.1 "] {
        fs::write(root.join(f.trim()), f).unwrap();
    }
    fs::create_dir_all(root.join("sub/in")).unwrap();
    fs::write(root.join("sub/in/y"), "y").unwrap();
    fs::write(root.join("sub/z"), "zz").unwrap();
    let mut d = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let (stop, log) = (AtomicBool::new(false), Log::default());
    let (l2, l3) = (log.clone(), log.clone());
    let trouble = Mutex::new(Dice(seed.wrapping_mul(77) | 1));
    let on = std::sync::Arc::new(AtomicBool::new(false));
    let o2 = on.clone();
    let s = made_up(move |before, what| {
        // (DD_LOOKS: also when one is asked for by itself. See `a_new_file_deleted_here_after_two_lost_answers`)
        let all = !["look", "list"].contains(&what) || std::env::var("DD_LOOKS").is_ok();
        let bad = o2.load(Ordering::Relaxed) && all && trouble.lock().unwrap().roll(25) == 0;
        l3.lock()
            .unwrap()
            .push(format!("      {before} {what} {bad}"));
        bad.then(|| No::Offline("cut".into()))
    });
    let say = move |e: Event| l2.lock().unwrap().push(format!("   {e:?}"));
    let start = || {
        let mut e = engine(&dir, &s, &stop, &say);
        Arc::get_mut(&mut e.disk).unwrap().steady = steady;
        if hears {
            e.watch = Some(Arc::new(crate::watch::Watch::new(&root).unwrap()));
        }
        e
    };
    let mut e = start();
    assert!(settle(&mut e));
    let mut n = 0;
    let mut bad = Ok(());
    let mut all: Vec<std::collections::VecDeque<Do>> = Vec::new();
    let pass = |e: &mut Engine| {
        if let (true, Some(w)) = (hears, e.watch.clone()) {
            e.heard(w.wait(Duration::ZERO));
        } else {
            e.dirty = None;
        }
        e.waits.all_now();
        let was = local(&root);
        let r = e.pass(true, false);
        let is = local(&root);
        log.lock().unwrap().push(format!("pass {r:?}"));
        match was == is {
            true => Ok(()),
            false => Err(format!("changed here\n{}\n{}", show(was), show(is))),
        }
    };
    if seed.is_multiple_of(2) {
        on.store(true, Ordering::Relaxed);
    }
    for _ in 0..30 {
        if all.len() < 2 {
            all.push(program(&mut d, &root, &mut n, steady).into());
        }
        let i = d.roll(all.len());
        for _ in 0..1 + d.roll(3) {
            if let Some(go) = all[i].pop_front() {
                go(&root);
                log.lock()
                    .unwrap()
                    .push(format!("person {}", show(local(&root))));
            }
        }
        all.retain(|a| !a.is_empty());
        if d.roll(3) > 0 {
            bad = pass(&mut e);
        }
        if d.roll(12) == 0 {
            drop(e);
            e = start();
        }
        if bad.is_err() {
            break;
        }
    }
    on.store(false, Ordering::Relaxed);
    if bad.is_ok() {
        all.into_iter().flatten().for_each(|go| go(&root));
        let was = local(&root);
        for n in 0..6 {
            // (what's written to a file by a second name in another folder is only heard of there. All is looked at once an hour)
            if n == 3 {
                e.dirty = None;
            }
            if bad.is_ok() {
                bad = pass(&mut e);
            }
        }
        let there = s.on().files();
        let here = local(&root);
        if bad.is_ok() && (here != there || was != here) {
            bad = Err(format!(
                "was   {}\nhere  {}\nthere {}",
                show(was),
                show(here),
                show(there)
            ));
        }
    }
    drop(e);
    let _ = fs::remove_dir_all(&dir);
    bad.map_err(|b| {
        format!(
            "seed {seed} {steady} {hears}: {b}\n{}",
            log.lock().unwrap().join("\n")
        )
    })
}

fn many_programs(steady: bool, hears: bool) {
    let from: u64 = std::env::var("DD_SEED").map_or(1, |s| s.parse().unwrap());
    let many: u64 = std::env::var("DD_MANY").map_or(60, |s| s.parse().unwrap());
    let mut bad = 0;
    for seed in from..from + many {
        if let Err(e) = programs(seed, steady, hears) {
            bad += 1;
            if bad == 1 {
                println!("{e}");
            } else {
                println!("{}", e.lines().take(4).collect::<Vec<_>>().join("\n"));
            }
        }
    }
    assert_eq!(bad, 0, "of {many}");
}

#[test]
fn programs_save_in_their_ways() {
    many_programs(true, false);
}
#[test]
fn programs_save_in_their_ways_and_its_heard() {
    many_programs(true, true);
}
#[test]
fn programs_save_in_their_ways_on_a_stick() {
    many_programs(false, false);
}
#[test]
fn programs_save_in_their_ways_on_a_stick_and_its_heard() {
    many_programs(false, true);
}

// ---------------------------------------------------------------- what's told

fn told(said: &Mutex<Vec<Event>>) -> Vec<String> {
    let all = said.lock().unwrap();
    all.iter()
        .flat_map(crate::lines::line)
        .filter(|l| l.starts_with(crate::lines::LEFT))
        .collect()
}

// ---------------------------------------------------------------- settings that change while there's unfinished work

// ---------------------------------------------------------------- dates

// ---------------------------------------------------------------- drives

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}

/// A folder is unticked for some weeks ("Folders you stop syncing stay on this computer"). Meanwhile somebody edits a file of it
/// online. Nobody does anything to it here. Then it's ticked again.
#[test]
fn unticked_for_a_while_and_only_edited_online() {
    let dir = folder("weeks");
    let root = dir.join("files");
    fs::create_dir_all(root.join("Work")).unwrap();
    fs::write(root.join("Work/plan.ods"), "old").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let start = |rules: &[&str]| {
        let mut e = engine(&dir, &s, &stop, &say);
        e.scope
            .set_list(&rules.iter().map(|r| r.to_string()).collect::<Vec<_>>());
        assert!(settle(&mut e));
    };
    start(&[]);
    start(&["/*", "!/Work/*"]);
    let id = s.on().find("Work/plan.ods").unwrap();
    s.on()
        .write(id, b"newer, from the office".to_vec(), 1_700_000_000, true);
    start(&["/*", "!/Work/*"]);
    start(&[]);
    let here = show(local(&root));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(here, "Work=(dir)  Work/plan.ods=newer, from the office");
}

/// The other way round: the person goes on working in the folder that stayed here, and nobody touches it online. Then it's ticked
/// again. Which one has the file's name, and does the work go up?
#[test]
fn unticked_for_a_while_and_only_edited_here() {
    let dir = folder("weeks2");
    let root = dir.join("files");
    fs::create_dir_all(root.join("Work")).unwrap();
    fs::write(root.join("Work/plan.ods"), "old").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let start = |rules: &[&str]| {
        let mut e = engine(&dir, &s, &stop, &say);
        e.scope
            .set_list(&rules.iter().map(|r| r.to_string()).collect::<Vec<_>>());
        assert!(settle(&mut e));
    };
    start(&[]);
    start(&["/*", "!/Work/*"]);
    fs::write(root.join("Work/plan.ods"), "weeks of work").unwrap();
    start(&["/*", "!/Work/*"]);
    start(&[]);
    let (here, up) = (show(local(&root)), show(s.on().files()));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(up, "Work=(dir)  Work/plan.ods=weeks of work", "here {here}");
}

/// A spreadsheet is open in a program that writes over the file itself. A newer version comes from another computer, so the
/// open one waits, hidden, for what the program still writes to it. Then the person unticks that folder (the app starts this
/// program anew), saves in the spreadsheet, and closes it. Where's what they wrote?
#[test]
fn saved_to_a_replaced_file_whose_folder_was_unticked_meanwhile() {
    let dir = folder("untick");
    let root = dir.join("files");
    fs::create_dir_all(root.join("Work")).unwrap();
    fs::write(root.join("Work/plan.ods"), "old").unwrap();
    fs::write(root.join("other.txt"), "o").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    let mut open = File::options()
        .read(true)
        .write(true)
        .open(root.join("Work/plan.ods"))
        .unwrap();
    let id = s.on().find("Work/plan.ods").unwrap();
    s.on()
        .write(id, b"from the other computer".to_vec(), 1_700_000_000, true);
    let _ = e.pass(false, false);
    assert_eq!(
        fs::read(root.join("Work/plan.ods")).unwrap(),
        b"from the other computer"
    );
    drop(e);
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope.set_list(&["/*".into(), "!/Work/*".into()]);
    let _ = e.pass(false, false);
    open.write_all(b"an hour of work").unwrap();
    drop(open);
    for _ in 0..4 {
        e.dirty = None;
        let _ = e.pass(false, false);
    }
    drop(e);
    let here = local(&root);
    let was = show(here.clone());
    fs::remove_dir_all(dir).unwrap();
    let seen = here
        .iter()
        .any(|(p, t)| !p.contains(".~dd-") && t.as_deref() == Some(&b"an hour of work"[..]));
    assert!(seen, "only under a hidden name: {was}");
}

/// The same with no other computer around, when a power cut left the only one of an edit hidden: it's found again when its
/// folder is looked at, which nobody does when it isn't ticked any more.
#[test]
fn an_edit_that_a_power_cut_left_hidden_whose_folder_was_unticked() {
    let dir = folder("untick2");
    let root = dir.join("files");
    fs::create_dir_all(root.join("Work")).unwrap();
    fs::write(root.join("Work/plan.ods"), "old").unwrap();
    let s = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    assert!(settle(&mut e));
    let id = s.on().find("Work/plan.ods").unwrap();
    let own = e.disk.own.clone();
    drop(e);
    // (right after the two changed places: see `Disk::put`)
    fs::write(
        root.join(format!("Work/{PART}{own}{id}-aa.swap")),
        "an hour of work",
    )
    .unwrap();
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope.set_list(&["/*".into(), "!/Work/*".into()]);
    for _ in 0..4 {
        e.dirty = None;
        let _ = e.pass(false, false);
    }
    drop(e);
    let here = local(&root);
    let was = show(here.clone());
    fs::remove_dir_all(dir).unwrap();
    assert!(
        !here.keys().any(|p| p.contains(".~dd-")),
        "still hidden: {was}"
    );
}

/// Half a film is here, and it's too much for this drive after all: the person unticks its folder. What's here of it stays
/// under a hidden name.
#[test]
fn half_a_download_in_a_folder_that_was_unticked() {
    let dir = folder("untick3");
    let root = dir.join("files");
    fs::create_dir_all(&root).unwrap();
    let s = made_up(|before, what| (before && what == "body").then(|| No::Offline("cut".into())));
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let id = s.on().add(TOP_ID, "Films", None, 0, false);
    s.on().add(id, "film.mkv", Some(vec![7; 100_000]), 5, true);
    let mut e = engine(&dir, &s, &stop, &say);
    let _ = e.pass(false, false);
    drop(e);
    let half = |root: &Path| local(root).keys().any(|p| p.contains(".~dd-"));
    assert!(half(&root));
    let mut e = engine(&dir, &s, &stop, &say);
    e.scope.set_list(&["/*".into(), "!/Films/*".into()]);
    for _ in 0..4 {
        e.dirty = None;
        let _ = e.pass(false, false);
    }
    drop(e);
    let (is, all) = (half(&root), local(&root));
    fs::remove_dir_all(dir).unwrap();
    let all: Vec<_> = all
        .into_iter()
        .map(|(p, t)| (p, t.map(|t| t.len())))
        .collect();
    assert!(!is, "{all:?}");
}

/// Something in the synced folder may not be read, as the folders of databases in containers. It never syncs. "Unable to read
/// the folder" makes the app show an error, which "Sync with Nextcloud is complete" takes away again right after (see
/// `LogEvent::Complete` in tray.rs), and it's said only once. So nobody hears of it: that takes a line of `lines::LEFT`.
#[test]
fn a_folder_that_may_not_be_read_is_told_of() {
    with(&["a.txt"], |root, s, e, said| {
        use std::os::unix::fs::PermissionsExt;
        let may = |p: &Path, m| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        may(root, 0o777);
        fs::create_dir(root.join("db")).unwrap();
        fs::write(root.join("db/data"), "x").unwrap();
        may(&root.join("db"), 0o700);
        // SAFETY: only for this thread, which nobody uses after this test. (Without it root may read anything)
        unsafe { libc::setfsuid(65534) };
        let mut r = Vec::new();
        for _ in 0..4 {
            e.dirty = None;
            e.waits.all_now();
            r.push(e.pass(false, false));
        }
        e.tell_waiting();
        // SAFETY: as above
        unsafe { libc::setfsuid(0) };
        let all: Vec<_> = said
            .lock()
            .unwrap()
            .iter()
            .flat_map(crate::lines::line)
            .collect();
        assert!(!there(s).iter().any(|p| p == "db/data"));
        assert!(!told(said).is_empty(), "{r:?}\n{}", all.join("\n"));
    });
}

/// A drive by way of FUSE is mounted in the synced folder, like a vault or a folder of another computer, and its program
/// crashed: whoever looks at it is told "Transport endpoint is not connected". Everything beside it is as well as ever.
#[test]
#[ignore = "needs root and ntfs-3g"]
fn a_mount_in_the_folder_that_crashed() {
    let sh = |c: &str| {
        let r = std::process::Command::new("sh").args(["-c", c]).status();
        assert!(r.unwrap().success(), "{c}");
    };
    with(&["a.txt", "d/b.txt"], |root, s, e, said| {
        let (at, img) = (root.join("Vault"), root.with_file_name("img"));
        fs::create_dir(&at).unwrap();
        let (at, img) = (at.display(), img.display());
        sh(&format!(
            "truncate -s 16M {img} && mkfs.ntfs -F -q {img} >/dev/null 2>&1 && ntfs-3g {img} {at}"
        ));
        e.dirty = None;
        for _ in 0..3 {
            e.pass(false, false).unwrap();
        }
        sh(&format!("pkill -9 -f 'ntfs-[3]g {img}'"));
        std::thread::sleep(Duration::from_millis(300));
        said.lock().unwrap().clear();
        fs::write(root.join("new.txt"), "new").unwrap();
        fs::write(root.join("d/b.txt"), "an edit").unwrap();
        s.on()
            .add(TOP_ID, "online.txt", Some(b"o".to_vec()), 5, true);
        let mut r = Vec::new();
        for _ in 0..4 {
            e.dirty = None;
            e.waits.all_now();
            r.push(e.pass(false, false));
        }
        e.tell_waiting();
        let said: Vec<_> = said
            .lock()
            .unwrap()
            .iter()
            .flat_map(crate::lines::line)
            .collect();
        let (up, edit) = (there(s), online(s, "d/b.txt"));
        let here = root.join("online.txt").exists();
        sh(&format!("umount -l {at}"));
        assert!(
            up.contains(&"new.txt".into()) && edit.as_deref() == Some(b"an edit") && here,
            "{r:?}\nonline {up:?} {here}\n{}",
            said.join("\n")
        );
    });
}

/// Nextcloud's own program has its record in ".sync_1f2e3d4c5b6a.db". These are a person's.
#[test]
fn a_persons_file_that_starts_like_nextclouds_own() {
    with(&["a.txt"], |root, s, e, said| {
        fs::write(root.join(".sync_settings.json"), "{}").unwrap();
        fs::create_dir(root.join(".sync_scripts")).unwrap();
        fs::write(root.join(".sync_scripts/backup.sh"), "#!/bin/sh").unwrap();
        e.dirty = None;
        for _ in 0..3 {
            e.pass(false, false).unwrap();
            e.dirty = None;
        }
        let (all, up) = (told(said), there(s));
        assert!(
            up.len() == 3 || all.len() == 2,
            "online {up:?}, told {all:?}"
        );
    });
}

/// On a drive by way of FUSE (NTFS with ntfs-3g, exfat-fuse, sshfs) a file that's deleted while some program has it open gets a
/// name like ".fuse_hidden0000000200000001" till that's closed. (Tried with ntfs-3g. NFS does the same with ".nfs…".)
/// Nextcloud's own program leaves these out.
#[test]
fn a_file_deleted_while_its_open_on_a_fuse_drive() {
    for hidden in [
        ".fuse_hidden0000000200000001",
        ".nfs00000000012345670000000a",
    ] {
        with(&["a.txt", "b.txt"], |root, s, e, said| {
            Arc::get_mut(&mut e.disk).unwrap().steady = false;
            fs::rename(root.join("a.txt"), root.join(hidden)).unwrap();
            for _ in 0..3 {
                e.dirty = None;
                e.pass(false, false).unwrap();
            }
            let open = there(s);
            fs::remove_file(root.join(hidden)).unwrap();
            for _ in 0..3 {
                e.dirty = None;
                e.pass(false, false).unwrap();
            }
            assert_eq!(there(s), ["b.txt"]);
            let said: Vec<_> = said
                .lock()
                .unwrap()
                .iter()
                .flat_map(crate::lines::line)
                .collect();
            assert!(
                !open.iter().any(|f| f == hidden),
                "online {open:?}\n{}",
                said.join("\n")
            );
        });
    }
}

/// A date from before 1678 or after 2262 doesn't fit in a number of nanoseconds. On NTFS a file without one has 1601.
#[test]
fn a_file_without_a_date() {
    with(&["a.txt"], |root, s, e, _| {
        fs::write(root.join("b.txt"), "b").unwrap();
        let at = std::ffi::CString::new(root.join("b.txt").to_str().unwrap()).unwrap();
        let t = libc::timespec {
            tv_sec: -11_644_473_600,
            tv_nsec: 0,
        };
        // SAFETY: a valid C string and two times for the call
        let r = unsafe { libc::utimensat(libc::AT_FDCWD, at.as_ptr(), [t, t].as_ptr(), 0) };
        assert_eq!(r, 0);
        e.dirty = None;
        assert!(settle(e));
        let id = s.on().find("b.txt").unwrap();
        let there = s.on().item(id).mtime;
        assert!(
            there < 0,
            "the server has it from {}",
            1970 + there / 31_556_952
        );
    });
}

/// Somebody shares a folder and doesn't allow downloads ("Allow download and sync" is off): the server lists the files, and
/// answers 403 to whoever wants one. The app says "Didn't upload: shared with you read-only" for "read-only".
#[test]
fn a_file_that_may_not_be_downloaded_isnt_an_upload() {
    let dir = folder("nodownload");
    fs::create_dir(dir.join("files")).unwrap();
    let s = made_up(|before, what| {
        (before && what == "get").then(|| No::Denied("download permission is disabled".into()))
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    let id = s.on().add(TOP_ID, "Plans", None, 0, false);
    s.on().add(id, "a.pdf", Some(b"a".to_vec()), 5, true);
    for _ in 0..3 {
        let _ = e.pass(false, false);
    }
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    let all = told(&said);
    assert!(!all.is_empty());
    assert!(!all.iter().any(|l| l.contains("(read-only)")), "{all:?}");
}

/// A virus scanner, an access rule, or a firewall in front of the server says no to one file, in a folder of the person's
/// own, and says why.
#[test]
fn a_file_that_a_rule_refuses_isnt_shared_read_only() {
    let dir = folder("refused");
    fs::create_dir(dir.join("files")).unwrap();
    let s = made_up(|before, what| {
        (before && what == "put").then(|| No::Denied("Virus Eicar is detected in the file".into()))
    });
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &s, &stop, &say);
    fs::write(dir.join("files/a.zip"), "a").unwrap();
    for _ in 0..3 {
        let _ = e.pass(false, false);
    }
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    let all = told(&said);
    assert!(!all.is_empty());
    assert!(!all.iter().any(|l| l.contains("(read-only)")), "{all:?}");
}
