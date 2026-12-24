//! What other sync programs' users ran into over the years, tried here. (od: the OneDrive client for Linux, nc:
//! Nextcloud's own client, with the numbers of their issues.)
use super::*;
use std::sync::atomic::AtomicUsize;

type Way<'a> = Box<dyn Fn(&str, &str) -> Option<No> + Sync + 'a>;

/// The made-up server with something about it that's different for some paths.
struct Odd<'a> {
    s: &'a Made0,
    /// What's answered instead, by request and path
    no: Way<'a>,
    /// An item as it's listed
    seen: Box<dyn Fn(&str, &mut Item) + Sync + 'a>,
    /// What comes instead of a file's content
    body: Box<dyn Fn(&str) -> Option<Vec<u8>> + Sync + 'a>,
    /// While on: what's at the second path is at the first one as well (a folder that's shared by itself, too)
    twice: Option<(&'static str, &'static str, AtomicBool)>,
}

impl<'a> Odd<'a> {
    fn new(s: &'a Made0) -> Self {
        Odd {
            s,
            no: Box::new(|_, _| None),
            seen: Box::new(|_, _| {}),
            body: Box::new(|_| None),
            twice: None,
        }
    }
    fn real(&self, path: &str) -> String {
        if let Some((also, real, on)) = &self.twice
            && on.load(Ordering::Relaxed)
            && let Some(rest) = path.strip_prefix(also)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return format!("{real}{rest}");
        }
        path.to_string()
    }
    fn ask(&self, what: &str, path: &str) -> Got<String> {
        match (self.no)(what, path) {
            Some(no) => {
                self.s.asked.fetch_add(1, Ordering::Relaxed);
                Err(no)
            }
            None => Ok(self.real(path)),
        }
    }
}

impl Server for Odd<'_> {
    fn about(&self) -> Got<About> {
        self.s.about()
    }
    fn look(&self, path: &str) -> Got<Item> {
        let mut i = self.s.look(&self.ask("look", path)?)?;
        (self.seen)(path, &mut i);
        Ok(i)
    }
    fn list(&self, path: &str) -> Got<Listing> {
        let mut l = self.s.list(&self.ask("list", path)?)?;
        if let (true, Some((also, real, on))) = (path.is_empty(), &self.twice)
            && on.load(Ordering::Relaxed)
        {
            let i = self.s.look(real)?;
            l.items.push(Item {
                name: also.to_string(),
                mount: "shared".into(),
                ..i
            });
        }
        for i in &mut l.items {
            let full = join(path, &i.name);
            (self.seen)(&full, i);
        }
        Ok(l)
    }
    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        let real = self.ask("get", path)?;
        match (self.body)(path) {
            Some(b) => Ok(to.write_all(&b[(from as usize).min(b.len())..])?),
            None => self.s.get(&real, etag, from, to, far),
        }
    }
    fn put(&self, up: Upload) -> Got<Made> {
        let real = self.ask("put", up.path)?;
        self.s.put(Upload { path: &real, ..up })
    }
    fn make_dir(&self, path: &str) -> Got<Made> {
        self.s.make_dir(&self.ask("make_dir", path)?)
    }
    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        let from = self.ask("rename", from)?;
        self.s.rename(&from, &self.real(to), etag)
    }
    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        self.s.delete(&self.ask("delete", path)?, etag)
    }
}

/// Some passes, as if enough time had gone by between them for everything to be tried again.
fn hours(e: &mut Engine, n: usize) -> Vec<Got<End>> {
    (0..n)
        .map(|_| {
            e.failed.values_mut().for_each(|f| f.1 = Instant::now());
            e.dirty = None;
            e.pass(false, false)
        })
        .collect()
}

/// A folder here and a server that's odd, both empty.
fn odd(
    make: impl for<'a> Fn(&'a Made0) -> Odd<'a>,
    then: impl FnOnce(&Path, &Made0, &Odd, &mut Engine, &Mutex<Vec<Event>>),
) {
    let dir = folder("known");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let (s, stop, said) = (
        made_up(|_, _| None),
        AtomicBool::new(false),
        Mutex::new(Vec::new()),
    );
    let o = make(&s);
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &o, &stop, &say);
    then(&root, &s, &o, &mut e, &said);
    fs::remove_dir_all(dir).unwrap();
}

fn online(s: &Made0, path: &str) -> Option<Vec<u8>> {
    s.on().files().get(path).cloned().flatten()
}
fn put_online(s: &Made0, names: impl IntoIterator<Item = String>) {
    for n in names {
        s.on()
            .add(TOP_ID, &n, Some(n.clone().into_bytes()), 5, true);
    }
}
fn binned() -> Vec<Vec<u8>> {
    let d = drivedeck_core::core::data_home().join("Trash/files");
    local(&d).into_values().flatten().collect()
}
fn cut_off() -> No {
    No::Offline("the connection was cut off".into())
}

// ---------------------------------------------------------------- one bad thing stops all the others

/// od#3789, od#2652, nc#8388, nc#10594, nc#5464: one file's download always breaks off (the storage behind the server has
/// less of it than the server's records say), and nothing else syncs any more.
#[test]
fn one_download_that_always_breaks_off() {
    odd(
        |s| Odd {
            no: Box::new(|what, path| (what == "get" && path == "a.bin").then(cut_off)),
            ..Odd::new(s)
        },
        |root, s, _, e, _| {
            put_online(s, ["a.bin".to_string()]);
            put_online(s, (0..40).map(|n| format!("b{n}")));
            let r = hours(e, 5);
            let n = local(root).len();
            assert!(n >= 40, "{n} of 40 came in five hours; {:?}", r.last());
        },
    );
}

/// nc#10773, od#2471: as above, but it comes with another length than the list says.
#[test]
fn one_download_that_is_never_as_long_as_said() {
    odd(
        |s| Odd {
            body: Box::new(|path| (path == "a.bin").then(|| b"HBEGIN: something else".to_vec())),
            ..Odd::new(s)
        },
        |root, s, _, e, _| {
            put_online(s, ["a.bin".to_string()]);
            put_online(s, (0..40).map(|n| format!("b{n}")));
            let r = hours(e, 5);
            let n = local(root).len();
            assert!(n >= 40, "{n} of 40 came in five hours; {:?}", r.last());
        },
    );
}

/// nc#5464, nc#7162, nc#4278, od#3536: something in front of the server hangs up on one certain file.
#[test]
fn one_upload_that_always_breaks_off() {
    odd(
        |s| Odd {
            no: Box::new(|what, path| (what == "put" && path == "a.msi").then(cut_off)),
            ..Odd::new(s)
        },
        |root, s, _, e, _| {
            (0..40).for_each(|n| fs::write(root.join(format!("b{n}")), "x").unwrap());
            // (the newest one is looked at first in this kind of folder)
            fs::write(root.join("a.msi"), "x").unwrap();
            let r = hours(e, 5);
            let n = there(s).len();
            assert!(n >= 40, "{n} of 40 went up in five hours; {:?}", r.last());
        },
    );
}

/// nc#1025, nc#3800, nc#5010, nc#4406, nc#10442: one folder can't be listed (a control character in a name makes the
/// answer no XML, or it takes longer than the time that's given).
#[test]
fn one_folder_that_never_answers() {
    odd(
        |s| Odd {
            no: Box::new(|what, path| {
                (what == "list" && path == "a")
                    .then(|| No::Offline("the answer isn't from a Nextcloud server".into()))
            }),
            ..Odd::new(s)
        },
        |root, s, _, e, _| {
            s.on().add(TOP_ID, "a", None, 0, false);
            put_online(s, (0..4).map(|n| format!("b{n}")));
            fs::write(root.join("mine"), "x").unwrap();
            let r = hours(e, 7);
            assert!(
                root.join("b3").exists() && there(s).contains(&"mine".into()),
                "nothing synced: {:?}",
                r.last()
            );
        },
    );
}

/// nc#712, nc#11111, od#2623: a shared folder whose owner has no room left. One's own files have nothing to do with it.
#[test]
fn a_full_share_doesnt_stop_the_rest() {
    odd(
        |s| Odd {
            no: Box::new(|what, path| {
                (what == "put" && path.starts_with("a/")).then_some(No::Full)
            }),
            ..Odd::new(s)
        },
        |root, s, _, e, _| {
            fs::create_dir(root.join("c")).unwrap();
            (0..40).for_each(|n| fs::write(root.join(format!("c/{n}")), "x").unwrap());
            fs::create_dir(root.join("a")).unwrap();
            (0..3).for_each(|n| fs::write(root.join(format!("a/{n}")), "x").unwrap());
            let _ = hours(e, 5);
            let n = there(s).len();
            assert!(n >= 40, "{n} of 40 went up in five tries");
        },
    );
}

/// od#455, od#1970, nc#4070, nc#6040: one file that's bigger than what's free here. All others would fit.
#[test]
fn one_file_too_big_for_this_drive() {
    odd(
        |s| Odd {
            seen: Box::new(|path, i| {
                if path == "a.iso" {
                    i.size = 1 << 60;
                }
            }),
            ..Odd::new(s)
        },
        |root, s, _, e, _| {
            put_online(s, ["a.iso".to_string()]);
            put_online(s, (0..40).map(|n| format!("b{n}")));
            let _ = hours(e, 5);
            let n = local(root).len();
            assert!(n >= 40, "{n} of 40 came in five tries");
        },
    );
}

/// od#815, od#978, od#1304, nc#9441, nc#6202: the server says "too many requests, come back in ten minutes".
#[test]
fn asked_to_slow_down() {
    odd(
        |s| Odd {
            no: Box::new(|what, _| {
                (what == "put")
                    .then(|| No::Busy(Some(Duration::from_secs(600)), "Too Many Requests".into()))
            }),
            ..Odd::new(s)
        },
        |root, s, _, e, said| {
            (0..300).for_each(|n| fs::write(root.join(format!("b{n}")), "x").unwrap());
            let before = s.asked.load(Ordering::Relaxed);
            let _ = e.pass(false, false);
            let n = s.asked.load(Ordering::Relaxed) - before;
            let said = said.lock().unwrap();
            let bad = said.iter().filter(|e| matches!(e, Event::Blocked(..)));
            assert!(
                n < 50,
                "asked {n} more times, and {} files said to be refused",
                bad.count()
            );
        },
    );
}

// ---------------------------------------------------------------- changes that are none

/// nc#11345, nc#943, nc#2467, nc#3913, nc#1250: a file that came to the server by the web page has no sum there. Its ETag
/// changes when it's locked, shared, or scanned. Nobody changed it there, so an edit here is just an edit.
#[test]
fn only_the_etag_changed_and_theres_no_sum() {
    with(&["b.txt"], |root, s, e, _| {
        let id = s
            .on()
            .add(TOP_ID, "a.txt", Some(b"first".to_vec()), 5, false);
        assert!(settle(e));
        s.on().write(id, b"first".to_vec(), 5, false);
        fs::write(root.join("a.txt"), "edited").unwrap();
        e.dirty = None;
        assert!(settle(e));
        let here: Vec<String> = local(root).into_keys().collect();
        assert_eq!(here, ["a.txt", "b.txt"]);
        assert_eq!(online(s, "a.txt").unwrap(), b"edited");
    });
}

/// nc#8576, nc#4952, nc#4016: the same, with nothing changed here: all of it is fetched again, each time. (Also when an
/// external storage was scanned anew and everything in it has other numbers.)
#[test]
fn only_the_etag_changed_and_nothing_is_fetched() {
    let got = AtomicUsize::new(0);
    let s = made_up(|_, _| None);
    let o = Odd {
        no: Box::new(|what, _| {
            got.fetch_add((what == "get") as usize, Ordering::Relaxed);
            None
        }),
        ..Odd::new(&s)
    };
    let dir = folder("known");
    fs::create_dir(dir.join("files")).unwrap();
    let (stop, say) = (AtomicBool::new(false), |_: Event| {});
    let mut e = engine(&dir, &o, &stop, &say);
    let id = s
        .on()
        .add(TOP_ID, "a.txt", Some(b"first".to_vec()), 5, false);
    assert!(settle(&mut e));
    let once = got.swap(0, Ordering::Relaxed);
    for _ in 0..3 {
        s.on().write(id, b"first".to_vec(), 5, false);
        assert!(settle(&mut e));
    }
    let more = got.load(Ordering::Relaxed);
    fs::remove_dir_all(dir).unwrap();
    assert_eq!((once, more), (1, 0));
}

// ---------------------------------------------------------------- things that look gone, or come back

/// nc#10122, nc#9036, nc#786, nc#5342, od#3671: a folder deleted on another device holds something here that never syncs, two
/// folders down. That stays here, but the folder must not come back online, empty, for everybody.
#[test]
fn a_deleted_folder_with_something_left_out_in_it() {
    with(&["a/b/c.txt", "z.txt"], |root, s, e, _| {
        std::os::unix::fs::symlink("/nowhere", root.join("a/b/link")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        for _ in 0..3 {
            let a = s.on().find("a");
            a.into_iter().for_each(|a| s.on().delete(a));
            e.dirty = None;
            assert!(settle(e));
        }
        assert!(root.join("a/b/link").symlink_metadata().is_ok());
        let all: Vec<String> = s.on().files().into_keys().collect();
        assert_eq!(all, ["z.txt"]);
    });
}

/// nc#11776, nc#1898, nc#6948, od#826, od#2292: a ticked folder is renamed here, and its new name isn't ticked. All of it
/// is still here, so nobody deleted it. (As with a name that the server doesn't take.)
#[test]
fn a_ticked_folder_renamed_here() {
    with(
        &["Pics/2024/a.jpg", "Pics/b.jpg", "Docs/c.txt", "Docs/d.txt"],
        |root, s, e, _| {
            e.scope.set_list(&["/Pics".into(), "/Docs".into()]);
            e.dirty = None;
            assert!(settle(e));
            fs::rename(root.join("Pics"), root.join("Photos")).unwrap();
            let r = hours(e, 3);
            let up = there(s);
            assert!(
                up.iter().any(|p| p.ends_with("a.jpg")),
                "{r:?}: online there's only {up:?}"
            );
        },
    );
}

/// nc#5120, nc#11114, nc#7577, nc#11423: a server update switches the Team folders off for a while. The whole folder is
/// missing from the list then, with much in it, though less than half of everything.
#[test]
fn a_team_folder_that_vanishes_as_a_whole() {
    let files: Vec<String> = (0..300)
        .map(|n| format!("{}/f{n}", if n < 100 { "Team" } else { "own" }))
        .collect();
    let files: Vec<&str> = files.iter().map(|f| &f[..]).collect();
    with(&files, |root, s, e, _| {
        let team = s.on().find("Team").unwrap();
        let ids = s.on().below(team);
        for id in ids {
            s.on().things.get_mut(&id).unwrap().mount = "group";
        }
        s.on().touch(team);
        assert!(settle(e));
        let ids = s.on().below(team);
        ids.iter().for_each(|i| drop(s.on().things.remove(i)));
        s.on().touch(TOP_ID);
        let r = e.pass(false, false);
        let n = local(root)
            .keys()
            .filter(|p| p.starts_with("Team/"))
            .count();
        assert!(
            n == 100 && matches!(r, Ok(End::TooMany(..))),
            "{r:?}, {n} of 100 left here"
        );
    });
}

/// The same with a small one, in which something was edited here just then. The edit has to stay, but not by making a plain
/// folder with that name online: it's in the way when the real one is back.
#[test]
fn a_team_folder_that_vanishes_with_an_edit_here() {
    with(&["Team/a", "Team/b", "x", "y", "z"], |root, s, e, _| {
        let team = s.on().find("Team").unwrap();
        let ids = s.on().below(team);
        for id in &ids {
            s.on().things.get_mut(id).unwrap().mount = "group";
        }
        s.on().touch(team);
        assert!(settle(e));
        ids.iter().for_each(|i| drop(s.on().things.remove(i)));
        s.on().touch(TOP_ID);
        fs::write(root.join("Team/a"), "edited").unwrap();
        e.dirty = None;
        let r = e.pass(false, false);
        assert_eq!(fs::read(root.join("Team/a")).unwrap(), b"edited");
        assert!(s.on().find("Team").is_none(), "made anew: {r:?}");
    });
}

/// nc#5108, nc#6462, nc#10106: a folder is shared with me, and one in it as well by itself. Everything in that one is there
/// twice, with the same numbers.
#[test]
fn a_share_inside_a_share() {
    odd(
        |s| Odd {
            twice: Some(("sub", "P/sub", AtomicBool::new(false))),
            ..Odd::new(s)
        },
        |root, s, o, e, _| {
            let p = s.on().add(TOP_ID, "P", None, 0, false);
            s.on().things.get_mut(&p).unwrap().mount = "shared";
            let sub = s.on().add(p, "sub", None, 0, false);
            s.on().add(sub, "x.txt", Some(b"x".to_vec()), 5, true);
            s.on().add(p, "keep.txt", Some(b"k".to_vec()), 5, true);
            assert!(settle(e));
            let on = &o.twice.as_ref().unwrap().2;
            // it's shared by itself now, too: that changes nothing about P
            on.store(true, Ordering::Relaxed);
            s.on().things.get_mut(&TOP_ID).unwrap().etag = "with sub".into();
            assert!(settle(e));
            assert!(root.join("sub/x.txt").exists());
            let first = root.join("P/sub/x.txt").exists();
            // and then not any more
            on.store(false, Ordering::Relaxed);
            s.on().things.get_mut(&TOP_ID).unwrap().etag = "without sub".into();
            e.dirty = None;
            assert!(settle(e));
            let then = root.join("P/sub/x.txt").exists();
            assert_eq!(there(s), ["P/keep.txt", "P/sub/x.txt"]);
            assert!(
                first && then,
                "P/sub/x.txt is here while it's shared twice: {first}, and after: {then}"
            );
        },
    );
}

/// nc#5108: both of them from the start, and someone renames, edits, and deletes in there.
#[test]
fn a_share_inside_a_share_from_the_start() {
    odd(
        |s| Odd {
            twice: Some(("sub", "P/sub", AtomicBool::new(true))),
            ..Odd::new(s)
        },
        |root, s, _, e, _| {
            let p = s.on().add(TOP_ID, "P", None, 0, false);
            let sub = s.on().add(p, "sub", None, 0, false);
            let x = s.on().add(sub, "x.txt", Some(b"x".to_vec()), 5, true);
            let y = s.on().add(sub, "y.txt", Some(b"y".to_vec()), 5, true);
            assert!(settle(e));
            s.on().mv(x, sub, "z.txt");
            s.on().write(y, b"yy".to_vec(), 6, true);
            e.dirty = None;
            assert!(settle(e));
            let is = local(root);
            for d in ["P/sub", "sub"] {
                assert_eq!(is.get(&format!("{d}/z.txt")), Some(&Some(b"x".to_vec())));
                assert_eq!(is.get(&format!("{d}/y.txt")), Some(&Some(b"yy".to_vec())));
                assert!(!is.contains_key(&format!("{d}/x.txt")));
            }
            // here, too
            fs::write(root.join("sub/y.txt"), "mine").unwrap();
            fs::remove_file(root.join("sub/z.txt")).unwrap();
            e.dirty = None;
            assert!(settle(e));
            assert_eq!(there(s), ["P/sub/y.txt"]);
            assert_eq!(online(s, "P/sub/y.txt").unwrap(), b"mine");
            assert_eq!(fs::read(root.join("P/sub/y.txt")).unwrap(), b"mine");
            assert!(!root.join("P/sub/z.txt").exists());
            // and then there's peace
            let before = s.asked.load(Ordering::Relaxed);
            assert_eq!(e.pass(false, false), Ok(End::Done(false)));
            let asked = s.asked.load(Ordering::Relaxed) - before;
            assert!(asked <= 2, "{asked} questions with nothing new");
        },
    );
}

/// nc#10028, nc#10596: a storage that's only connected to the server isn't ticked, and there's a folder with its name here.
#[test]
fn a_folder_with_the_name_of_something_left_out_online() {
    with(&["c.txt"], |root, s, e, said| {
        let id = s.on().add(TOP_ID, "Photos", None, 0, false);
        s.on().things.get_mut(&id).unwrap().mount = "external";
        fs::create_dir(root.join("Photos")).unwrap();
        fs::write(root.join("Photos/mine.jpg"), "x").unwrap();
        let _ = hours(e, 5);
        let said = said.lock().unwrap();
        assert!(
            said.iter()
                .any(|e| matches!(e, Event::Blocked(p, _) if p.starts_with("Photos"))),
            "nobody said why it doesn't sync"
        );
    });
}

// ---------------------------------------------------------------- old and broken versions

/// nc#10215, nc#10547, nc#9910, od#1171, od#2952: a broken upload of another device left an empty file online. The good one
/// here is replaced by it: it has to be in the trash.
#[test]
fn an_empty_one_comes_instead_of_a_good_one() {
    with(&["b.txt"], |root, s, e, _| {
        fs::write(root.join("a.txt"), "three hours of work").unwrap();
        e.dirty = None;
        assert!(settle(e));
        let id = s.on().find("a.txt").unwrap();
        s.on().write(id, Vec::new(), 2_000_000_000, true);
        assert!(settle(e));
        assert!(
            local(root)
                .values()
                .any(|t| t.as_deref() == Some(b"three hours of work"))
                || binned().iter().any(|t| t == b"three hours of work")
        );
    });
}

/// od#558, nc#8388, nc#7689: what comes has the right length and isn't what the server's sum says, however often it's asked.
/// It's taken as it is after a while, but then the good one here must not be gone.
#[test]
fn a_broken_one_comes_instead_of_a_good_one() {
    let bad = AtomicBool::new(false);
    let s = made_up(|_, _| None);
    let o = Odd {
        body: Box::new(|path| {
            (path == "a.txt" && bad.load(Ordering::Relaxed)).then(|| vec![0; 11])
        }),
        ..Odd::new(&s)
    };
    let dir = folder("known");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("a.txt"), "good before").unwrap();
    let (stop, say) = (AtomicBool::new(false), |_: Event| {});
    let mut e = engine(&dir, &o, &stop, &say);
    assert!(settle(&mut e));
    bad.store(true, Ordering::Relaxed);
    let id = s.on().find("a.txt").unwrap();
    s.on()
        .write(id, b"new version".to_vec(), 2_000_000_000, true);
    assert!(settle(&mut e));
    let kept = local(&root)
        .values()
        .any(|t| t.as_deref() == Some(b"good before"))
        || binned().iter().any(|t| t == b"good before");
    fs::remove_dir_all(dir).unwrap();
    assert!(kept, "replaced by zeros, and not in the trash either");
}

/// nc#9910, nc#4983, nc#8059: the server took an upload and has only a part of it. Its list says so by the size.
#[test]
fn an_upload_that_arrived_in_part() {
    with(&["b.txt"], |root, s, e, _| {
        fs::write(root.join("a.txt"), "all of it").unwrap();
        e.dirty = None;
        assert!(settle(e));
        let id = s.on().find("a.txt").unwrap();
        let (etag, sum) = {
            let i = s.on().item(id);
            (i.etag, i.hash)
        };
        assert!(sum.is_some());
        // (the sum is what we said it was, not what it is)
        s.on().things.get_mut(&id).unwrap().text = Some(b"all".to_vec());
        s.on().things.get_mut(&id).unwrap().hashed = false;
        s.on().things.get_mut(&id).unwrap().etag = etag;
        s.on().touch(TOP_ID);
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(online(s, "a.txt").unwrap(), b"all of it");
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"all of it");
    });
}

/// nc#2913, nc#3860, nc#1468, od#3501: the folder here is put back from an older backup, at the same place, and what's
/// remembered is newer. The older versions aren't edits: what's online stays as well.
#[test]
fn the_folder_here_comes_from_a_backup() {
    let files: Vec<String> = (0..60).map(|n| format!("f{n}")).collect();
    let files: Vec<&str> = files.iter().map(|f| &f[..]).collect();
    with(&files, |root, s, e, _| {
        let backup = root.with_file_name("backup");
        fs::create_dir(&backup).unwrap();
        for f in &files {
            fs::copy(root.join(f), backup.join(f)).unwrap();
        }
        fs::write(root.join("f1"), "newer, by this computer").unwrap();
        e.dirty = None;
        assert!(settle(e));
        fs::rename(root, root.with_file_name("broken")).unwrap();
        fs::rename(&backup, root).unwrap();
        e.dirty = None;
        let r = e.pass(false, false);
        let now = online(s, "f1").unwrap();
        assert_eq!(
            String::from_utf8_lossy(&now),
            "newer, by this computer",
            "{r:?}"
        );
    });
}

/// nc#2015, nc#5399, nc#3324: a program writes into a file and puts its date back (encrypted containers, picture dates), on
/// a drive where change times mean nothing (NTFS, FAT, a network drive). The system told which folder it was.
#[test]
fn written_to_with_its_date_kept_on_a_simple_drive() {
    with(&["b.txt"], |root, s, e, _| {
        let mut d = Disk::new(root);
        d.steady = false;
        e.disk = Arc::new(d);
        fs::write(root.join("vault"), "secret 1").unwrap();
        e.dirty = None;
        assert!(settle(e));
        let p = root.join("vault");
        let t = fs::metadata(&p).unwrap().modified().unwrap();
        let mut f = fs::File::options().write(true).open(&p).unwrap();
        f.write_all(b"secret 2").unwrap();
        f.set_modified(t).unwrap();
        drop(f);
        // (as `Watch` says it)
        e.heard(crate::watch::News {
            dirs: HashSet::from([PathBuf::new()]),
            files: HashSet::from(["vault".into()]),
            all: false,
        });
        assert!(settle(e));
        assert_eq!(online(s, "vault").unwrap(), b"secret 2");
    });
}

/// nc#11703, nc#1499, nc#1964, nc#4925, nc#9289: some changes online don't reach the ETag of the folders above (a storage
/// that's written to by others, some shares). An hourly look at everything finds them.
#[test]
fn a_change_online_that_the_top_doesnt_tell_of() {
    with(&["a/b.txt"], |root, s, e, _| {
        assert!(settle(e));
        let a = s.on().find("a").unwrap();
        let top = s.on().things[&TOP_ID].etag.clone();
        s.on().add(a, "new.txt", Some(b"new".to_vec()), 5, true);
        s.on().things.get_mut(&TOP_ID).unwrap().etag = top;
        // (as if a day had gone by)
        e.store.set_about("listed", "1").unwrap();
        let _ = hours(e, 1);
        assert!(root.join("a/new.txt").exists(), "not here after a day");
    });
}

/// nc#9555, nc#3741, nc#6889: Nextcloud refuses dates within a day of 1970 (HTTP 400 or 500). Files of some package systems
/// and unpacked archives are from the first second of 1970.
#[test]
fn a_file_from_the_first_day_of_1970() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let t = std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let (mut head, mut one) = (Vec::new(), [0u8]);
        while !head.ends_with(b"\r\n\r\n") && c.read(&mut one).unwrap() == 1 {
            head.push(one[0]);
        }
        let head = String::from_utf8_lossy(&head).to_lowercase();
        let date = head.lines().find_map(|l| l.strip_prefix("x-oc-mtime:"));
        let date = date.map(|d| d.trim().parse::<i64>().unwrap());
        let _ = c.read(&mut [0; 9]);
        // (as in Nextcloud's MtimeSanitizer)
        let status = match date.is_some_and(|d| d <= 86_400) {
            true => "500 Internal Server Error\r\n",
            false => "201 Created\r\nOC-FileId: 00000007oc\r\nOC-ETag: \"e\"\r\n",
        };
        let _ = write!(
            c,
            "HTTP/1.1 {status}Content-Length: 0\r\nConnection: close\r\n\r\n"
        );
    });
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let dav = crate::dav::Dav::new(agent, &base, "a", "b", "a");
    let dir = folder("known");
    fs::write(dir.join("f"), "x").unwrap();
    let r = dav.put(Upload {
        path: "f",
        over: None,
        file: fs::File::open(dir.join("f")).unwrap(),
        size: 1,
        mtime: 1,
        hash: hash_of(&mut &b"x"[..], &|| false).unwrap(),
        far: &|_| true,
    });
    t.join().unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert!(r.is_ok(), "{r:?}");
}

// ---------------------------------------------------------------- handled, and it has cost people files elsewhere

/// nc#2617, nc#11114, nc#11266: a folder deleted online takes nothing with it that never was online.
#[test]
fn what_never_syncs_stays_when_its_folder_is_deleted_online() {
    with(&["a/b.txt", "z.txt"], |root, s, e, _| {
        for f in ["a/x.tmp", "a/~lock"] {
            fs::write(root.join(f), f).unwrap();
        }
        e.scope = {
            let c = root.with_file_name("conf");
            fs::create_dir(&c).unwrap();
            Scope::load(&c).unwrap()
        };
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(there(s), ["a/b.txt", "z.txt"]);
        let a = s.on().find("a").unwrap();
        s.on().delete(a);
        assert!(settle(e));
        assert_eq!(
            local(root).into_keys().collect::<Vec<_>>(),
            ["a", "a/x.tmp", "a/~lock", "z.txt"]
        );
    });
}

/// nc#1295, nc#1385, nc#4770: a folder deleted online has a link in it here. What it leads to stays.
#[test]
fn nothing_is_deleted_through_a_link() {
    with(&["a/b.txt", "z.txt"], |root, s, e, _| {
        let out = root.with_file_name("outside");
        fs::create_dir(&out).unwrap();
        fs::write(out.join("dear"), "x").unwrap();
        std::os::unix::fs::symlink(&out, root.join("a/link")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        let a = s.on().find("a").unwrap();
        s.on().delete(a);
        assert!(settle(e));
        assert!(out.join("dear").exists());
        assert!(!root.join("a/b.txt").exists());
    });
}

/// nc#5739, od#249: numbered backups move up by one, and a new first one is written.
#[test]
fn numbered_backups_move_up() {
    with(&["log.1", "log.2", "log.3"], |root, s, e, _| {
        for day in 0..3 {
            fs::remove_file(root.join("log.3")).unwrap();
            fs::rename(root.join("log.2"), root.join("log.3")).unwrap();
            fs::rename(root.join("log.1"), root.join("log.2")).unwrap();
            fs::write(root.join("log.1"), format!("day {day}")).unwrap();
            e.dirty = None;
            assert!(settle(e));
            assert!(local(root) == s.on().files());
        }
        assert_eq!(online(s, "log.3").unwrap(), b"day 0");
    });
}

/// nc#11185: two names for one file (hard links), one of them renamed, the other deleted.
#[test]
fn two_names_for_one_file() {
    with(&["a.txt", "z.txt"], |root, s, e, _| {
        fs::hard_link(root.join("a.txt"), root.join("b.txt")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        fs::rename(root.join("a.txt"), root.join("c.txt")).unwrap();
        fs::hard_link(root.join("c.txt"), root.join("d.txt")).unwrap();
        fs::remove_file(root.join("b.txt")).unwrap();
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(there(s), ["c.txt", "d.txt", "z.txt"]);
        assert!(local(root) == s.on().files());
    });
}

/// nc#2689, nc#7425: another computer gets a copy of the settings and of what's remembered, and its folder has only some
/// of the files.
#[test]
fn a_copy_of_the_settings_on_another_computer() {
    let files: Vec<String> = (0..200).map(|n| format!("f{n}")).collect();
    let files: Vec<&str> = files.iter().map(|f| &f[..]).collect();
    with(&files, |root, s, e, _| {
        fs::rename(root, root.with_file_name("first")).unwrap();
        fs::create_dir(root).unwrap();
        for f in &files[..190] {
            fs::copy(root.with_file_name("first").join(f), root.join(f)).unwrap();
        }
        e.dirty = None;
        let r = e.pass(false, false);
        assert!(matches!(r, Ok(End::TooMany(..))), "{r:?}");
        assert_eq!(there(s).len(), 200);
    });
}

/// nc#845, nc#998, nc#1601: many single files go at once in a big folder. It has to stay a matter of seconds.
#[test]
fn many_single_deletes_in_a_big_folder() {
    odd(
        |s| Odd::new(s),
        |root, s, _, e, _| {
            for d in 0..100 {
                fs::create_dir(root.join(format!("d{d}"))).unwrap();
                for f in 0..200 {
                    fs::write(root.join(format!("d{d}/{f}")), "x").unwrap();
                }
            }
            e.dirty = None;
            assert!(settle(e));
            assert_eq!(there(s).len(), 20_000);
            for d in 0..100 {
                for f in 0..20 {
                    fs::remove_file(root.join(format!("d{d}/{f}"))).unwrap();
                }
            }
            e.dirty = None;
            let begin = Instant::now();
            let r = e.pass(true, false);
            let took = begin.elapsed();
            assert_eq!(r, Ok(End::Done(false)));
            println!("2,000 of 20,000 deleted online in {took:?}");
        },
    );
}

/// od#142, nc#467, nc#5479, nc#34: Nextcloud counts letters, this computer bytes. What can't be here is said, and the rest
/// comes.
#[test]
fn names_that_are_too_long_for_this_drive() {
    odd(
        |s| Odd::new(s),
        |root, s, _, e, said| {
            let long = "語".repeat(100);
            let d = s.on().add(TOP_ID, &long, None, 0, false);
            s.on().add(d, "in.txt", Some(b"x".to_vec()), 5, true);
            put_online(s, [format!("{long}.txt"), "b.txt".to_string()]);
            let r = hours(e, 4);
            assert!(root.join("b.txt").exists(), "{r:?}");
            assert_eq!(there(s).len(), 3);
            let is = Event::Blocked(format!("{long}.txt"), Block::BadName);
            assert!(said.lock().unwrap().contains(&is));
        },
    );
}

/// nc#4172, od#2181: tags and ratings that the desktop keeps with a file (extended attributes), and its rights, are still
/// there after a newer version came.
#[test]
fn tags_and_rights_stay_with_a_file() {
    use std::os::unix::{ffi::OsStrExt, fs::PermissionsExt};
    with(&["a.sh"], |root, s, e, _| {
        let p = root.join("a.sh");
        fs::set_permissions(&p, fs::Permissions::from_mode(0o750)).unwrap();
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        let name = c"user.xdg.tags";
        // SAFETY: both names end with a zero byte, and the value is as long as said
        let r = unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), b"red".as_ptr().cast(), 3, 0) };
        if r != 0 {
            println!("no tags on this drive: nothing shown");
            return;
        }
        let id = s.on().find("a.sh").unwrap();
        s.on().write(id, b"newer".to_vec(), 2_000_000_000, true);
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(fs::read(&p).unwrap(), b"newer");
        assert_eq!(
            fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o750
        );
        let mut got = [0u8; 8];
        // SAFETY: the buffer is ours and as long as said
        let n = unsafe { libc::getxattr(c.as_ptr(), name.as_ptr(), got.as_mut_ptr().cast(), 8) };
        assert_eq!(&got[..n.max(0) as usize], b"red");
    });
}

/// od#3769: a folder is marked with .nosync for a while. What changed in the folders below it meanwhile syncs once the mark
/// is gone.
#[test]
fn a_mark_that_goes_away_again() {
    with(&["a/b/c.txt", "z.txt"], |root, s, e, _| {
        e.scope.nosync = true;
        e.dirty = None;
        assert!(settle(e));
        fs::write(root.join("a/.nosync"), "").unwrap();
        e.dirty = None;
        assert!(settle(e));
        // (the program starts anew: folders below the mark aren't watched)
        fs::write(root.join("a/b/c.txt"), "more").unwrap();
        e.dirty = None;
        assert!(settle(e));
        assert_eq!(online(s, "a/b/c.txt").unwrap(), b"a/b/c.txt");
        fs::remove_file(root.join("a/.nosync")).unwrap();
        e.dirty = Some(HashSet::from([PathBuf::from("a")]));
        assert!(settle(e));
        assert_eq!(online(s, "a/b/c.txt").unwrap(), b"more");
    });
}
