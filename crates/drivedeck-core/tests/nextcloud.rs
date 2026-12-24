//! All of `nextcloud` against a real server, with a made-up account: tools/nextcloud-server.sh in the
//! DriveDeck-Photos repository starts one and says how to run this.

use drivedeck_core::cloud::No;
use drivedeck_core::nextcloud::{self as nc, Account, Over};
use std::path::PathBuf;

fn at() -> (Account, PathBuf) {
    let a = nc::accounts().into_iter().next();
    let a = a.expect("run it as the script says");
    let home = |h: &str| a.server.contains(h);
    assert!(
        home("//127.0.0.1") || home("//localhost"),
        "only a test server"
    );
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("ddc-live-{}-{n}", std::process::id()));
    let _ = std::fs::create_dir_all(&d);
    (a, d)
}

fn fresh(a: &Account, name: &str) -> String {
    let top = format!("Try {name} # 100% é&<x>");
    if a.one(&top).is_ok() {
        a.delete(&top, "").unwrap();
    }
    a.make_folder(&format!("{top}/Deep/er")).unwrap();
    a.make_folder(&format!("{top}/Deep/er")).unwrap();
    top
}

fn no<T: std::fmt::Debug>(r: Result<T, No>) -> u16 {
    r.unwrap_err().status
}

#[test]
#[ignore]
fn files_come_go_and_come_back() {
    let (a, d) = at();
    assert!(a.find(&["999999999".into()]).unwrap().is_empty());
    let can = a.can().unwrap();
    assert!(can.bin && can.versions && can.links, "{can:?}");
    let top = fresh(&a, "files");
    let p = format!("{top}/one ?;'\".jpg");
    a.put(&p, b"first", Over::Nothing, 1_577_934_245).unwrap();
    // a name that's taken stays
    assert_eq!(no(a.put(&p, b"other", Over::Nothing, 5)), 412);
    let one = a.one(&p).unwrap();
    assert_eq!(
        (one.size, one.modified, one.folder),
        (5, 1_577_934_245, false)
    );
    assert!(one.may('D') && one.may('W') && one.may('N'));
    // over it, only when it's that one
    assert_eq!(no(a.put(&p, b"x", Over::This("\"no\""), 5)), 412);
    a.put(&p, b"second", Over::This(&one.etag), 1_577_934_246)
        .unwrap();
    assert_eq!(no(a.put(&p, b"third", Over::This(&one.etag), 5)), 412);
    let two = a.one(&p).unwrap();
    assert!(two.id == one.id && two.etag != one.etag && two.modified == 1_577_934_246);
    assert_eq!(a.part(&p, 2, 3).unwrap(), b"con");
    // moved
    let q = format!("{top}/Deep/two.jpg");
    assert_eq!(no(a.move_to(&p, &one.etag, &q)), 412);
    a.move_to(&p, &two.etag, &q).unwrap();
    let now = a.find(&[one.id.clone(), "999999".into()]).unwrap();
    assert_eq!((now.len(), now.get(&one.id)), (1, Some(&q)));
    a.put(&p, b"in the way", Over::Nothing, 5).unwrap();
    let way = a.one(&p).unwrap();
    assert_eq!(no(a.move_to(&p, &way.etag, &q)), 412);
    assert_eq!(no(a.move_to(&p, "", &format!("{top}/None/x.jpg"))), 409);
    // the lists: a folder's ETag says that something in it changed
    let (folder, inside) = a.list(&top).unwrap();
    assert_eq!(inside.len(), 2);
    let deep = format!("{top}/Deep/er/z.png");
    a.put(&deep, b"z", Over::Nothing, 5).unwrap();
    assert_ne!(a.one(&top).unwrap().etag, folder.etag);
    // deleted, and back
    assert_eq!(no(a.delete(&q, "\"no\"")), 412);
    a.delete(&q, &a.one(&q).unwrap().etag).unwrap();
    assert_eq!(no(a.one(&q)), 404);
    let bin = a.in_bin().unwrap();
    let b = bin.iter().find(|b| b.id == one.id).unwrap();
    assert_eq!((b.from.as_str(), b.folder), (q.as_str(), false));
    a.put(&q, b"another", Over::Nothing, 5).unwrap();
    a.bring_back(b).unwrap();
    let mut now = a.find(std::slice::from_ref(&one.id)).unwrap();
    let back = now.remove(&one.id).unwrap();
    assert!(
        back != q && back.starts_with(&format!("{top}/Deep/")),
        "{back}"
    );
    assert_eq!(a.part(&back, 0, 100).unwrap(), b"second");
    assert_eq!(a.part(&q, 0, 100).unwrap(), b"another");
    // whole files, and none that's half or over another
    let to = d.join("got.jpg");
    assert!(a.save(&back, &to, &mut |_| true).unwrap());
    assert_eq!(std::fs::read(&to).unwrap(), b"second");
    assert!(a.save(&back, &to, &mut |_| true).is_err());
    std::fs::remove_file(&to).unwrap();
    assert!(!a.save(&back, &to, &mut |_| false).unwrap() && !to.exists());
    let none = format!("{top}/none");
    assert_eq!(no(a.save(&none, &to, &mut |_| true)), 404);
    assert_eq!(no(a.one(&none)), 404);
    // hearts
    a.set_favourite(&back, true).unwrap();
    assert!(a.favourites().unwrap().contains(&one.id));
    assert!(a.one(&back).unwrap().favourite);
    a.set_favourite(&back, false).unwrap();
    assert!(!a.favourites().unwrap().contains(&one.id));
    // links
    assert!(a.link(&back).unwrap().contains("/s/"));
    assert!(a.direct(&one.id).unwrap().starts_with(&a.server));
    assert!(a.delete("", "").is_err());
}

#[test]
#[ignore]
fn a_big_file_goes_up_in_pieces_and_never_over_another() {
    let (a, d) = at();
    let top = fresh(&a, "big");
    let f = d.join("big.mp4");
    let bytes: Vec<u8> = (0..23_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(&f, &bytes).unwrap();
    let p = format!("{top}/big.mp4");
    let mut heard = Vec::new();
    let mut far = |n| {
        heard.push(n);
        true
    };
    let e = a.upload(&f, &p, None, &mut far).unwrap().unwrap();
    assert_eq!(e.size, bytes.len() as u64);
    assert!(heard.len() > 3 && heard.is_sorted(), "{heard:?}");
    assert_eq!(heard.last(), Some(&e.size));
    assert_eq!(e.sha1.as_deref().map(str::len), Some(40));
    let when = std::fs::metadata(&f).unwrap().modified().unwrap();
    let when = when.duration_since(std::time::UNIX_EPOCH).unwrap();
    assert!((e.modified - when.as_secs() as i64).abs() <= 1);
    let to = d.join("back.mp4");
    assert!(a.save(&p, &to, &mut |_| true).unwrap());
    assert!(std::fs::read(&to).unwrap() == bytes);
    // the name is taken: what's there stays, whether the new one is small or big
    let small = d.join("small.mp4");
    std::fs::write(&small, b"small").unwrap();
    assert_eq!(no(a.upload(&small, &p, None, &mut |_| true)), 412);
    std::fs::write(&f, &bytes[1..]).unwrap();
    assert_eq!(no(a.upload(&f, &p, None, &mut |_| true)), 412);
    assert_eq!(a.one(&p).unwrap().etag, e.etag);
    // stopped: nothing is there
    let q = format!("{top}/stopped.mp4");
    let stopped = a.upload(&f, &q, None, &mut |n| n < 15_000_000);
    assert!(stopped.unwrap().is_none());
    assert_eq!(no(a.one(&q)), 404);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
#[ignore]
fn a_photo_is_known_and_has_a_preview() {
    let (a, _) = at();
    let top = fresh(&a, "photo");
    let jpg = std::fs::read(std::env::var("DDC_PHOTO").expect("a made-up photo")).unwrap();
    let p = format!("{top}/dated.jpg");
    a.put(&p, &jpg, Over::Nothing, 1_700_000_000).unwrap();
    let (_, inside) = a.list(&top).unwrap();
    let e = inside.iter().find(|e| e.path == p).unwrap();
    println!("{:?}", e.photo);
    let taken = e.photo.get("DateTimeOriginal").map(String::as_str);
    assert_eq!(taken, Some("2019:07:01 12:00:00"));
    let small = a.preview(&e.id, 256, 1 << 20).unwrap();
    assert!(small.starts_with(&[0xff, 0xd8]));
    let v = format!("{top}/no.mp4");
    a.put(&v, b"no video", Over::Nothing, 5).unwrap();
    let id = a.one(&v).unwrap().id;
    assert_eq!(no(a.preview(&id, 256, 1 << 20)), 404);
}

#[test]
#[ignore]
fn what_was_connected_is_told_apart() {
    let (a, _) = at();
    let (_, inside) = a.list("").unwrap();
    let e = inside.iter().find(|e| e.name() == "OneDrive").unwrap();
    assert_eq!(e.kind, nc::Kind::External);
    assert!(e.mounted_here || !e.may('D'), "{e:?}");
}

/// `DDC_SERVERS`: addresses, with a space between; `DDC_GRANT`: the program that signs in on a page.
#[test]
#[ignore]
fn signing_in_and_out_as_people_do() {
    let Ok(servers) = std::env::var("DDC_SERVERS") else {
        return;
    };
    for typed in servers.split_whitespace() {
        let at = nc::address(&format!("{typed}/index.php/apps/files/?dir=/")).unwrap();
        let mut found = nc::look_up(&at, None);
        if at.starts_with("https") {
            // (the one it made itself: never taken without asking, and only that one)
            let Err(nc::NoServer::Certificate(there, shown)) = found else {
                panic!("{found:?}");
            };
            assert_eq!(shown.wrong, nc::Wrong::Unknown);
            assert!(nc::look_up(&there, Some("AB:CD")).is_err());
            found = nc::look_up(&there, Some(&shown.fingerprint));
            println!("{}", shown.fingerprint);
        }
        let server = found.unwrap();
        println!("{server:?}");
        // (typed as many would: without what it begins with)
        match nc::look_for(at.split_once("://").unwrap().1) {
            Ok(s) => assert_eq!((s.at, s.certificate), (server.at.clone(), None)),
            Err(nc::NoServer::Certificate(..)) => assert!(at.starts_with("https")),
            Err(e) => panic!("{e:?}"),
        }
        assert_eq!(server.open_to_all(), at.starts_with("http://"));
        let s = nc::sign_in(&server, "DriveDeck Photos").unwrap();
        assert!(s.done().unwrap().is_none(), "not yet");
        let grant = std::env::var("DDC_GRANT").unwrap();
        let done = std::process::Command::new("python3")
            .args([
                &grant,
                &s.page,
                "josh",
                "made-up-josh-1",
                at.trim_end_matches("/cloud"),
            ])
            .status();
        assert!(done.unwrap().success());
        let a = s.done().unwrap().unwrap();
        assert_eq!((a.user.as_str(), a.server.as_str()), ("josh", at.as_str()));
        a.keep().unwrap();
        let same = nc::account(&a.id()).unwrap();
        assert_eq!(same, a);
        println!("{:?}", same.can().unwrap());
        same.one("").unwrap();
        // the other app still wants it: it stays, for both
        same.used_by("photos", true);
        same.used_by("drivedeck", true);
        assert!(!same.sign_out("photos"));
        nc::account(&a.id()).unwrap().one("").unwrap();
        assert!(same.sign_out("drivedeck"));
        assert!(!same.folder().exists());
        assert!(nc::account(&a.id()).is_none());
        assert_eq!(no(same.one("")), 401, "its password is gone there too");
    }
    // sent on to where it is; never from a private line to an open one
    if let Some(tls) = servers.split_whitespace().find(|s| s.starts_with("https")) {
        let top = tls.trim_end_matches("/cloud");
        assert_eq!(nc::look_up(&format!("{top}/old"), None).unwrap().at, tls);
        assert!(nc::look_up(&format!("{top}/down"), None).is_err());
    }
    assert!(nc::look_up("http://127.0.0.1:1", None).is_err());
}

/// Passes everything on to the server, but sometimes the answer gets lost on the way back, or the
/// request on the way there: `how(first line, how many came before)`.
fn bad_line(to: &str, how: impl Fn(&str, usize) -> Lost + Send + Sync + 'static) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let to = to.trim_start_matches("http://").to_string();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    let how = std::sync::Arc::new((how, std::sync::atomic::AtomicUsize::new(0)));
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (to, how) = (to.clone(), how.clone());
            std::thread::spawn(move || {
                let mut r = BufReader::new(c);
                let (mut head, mut first, mut long) = (String::new(), String::new(), 0);
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 {
                        return;
                    }
                    let low = h.to_lowercase();
                    if let Some(n) = low.strip_prefix("content-length:") {
                        long = n.trim().parse().unwrap();
                    }
                    if h.trim().is_empty() {
                        break;
                    }
                    match first.is_empty() {
                        true => (first, head) = (h.trim().to_string(), h),
                        false if low.starts_with("connection:") => {}
                        false => head.push_str(&h),
                    }
                }
                let mut body = vec![0; long];
                r.read_exact(&mut body).unwrap();
                let n = how.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let lost = (how.0)(&first, n);
                if lost == Lost::Question {
                    return;
                }
                let mut s = std::net::TcpStream::connect(&to).unwrap();
                write!(s, "{head}Connection: close\r\n\r\n").unwrap();
                s.write_all(&body).unwrap();
                let mut answer = Vec::new();
                s.read_to_end(&mut answer).unwrap();
                if lost == Lost::Half {
                    answer.truncate(answer.len() / 2);
                }
                if lost != Lost::Answer {
                    let _ = r.get_mut().write_all(&answer);
                }
            });
        }
    });
    at
}

#[derive(PartialEq, Clone, Copy)]
enum Lost {
    No,
    Question,
    Answer,
    Half,
}

#[test]
#[ignore]
fn a_bad_line_makes_nothing_twice_and_takes_nothing_for_gone() {
    let (good, d) = at();
    let top = fresh(&good, "line");
    let f = d.join("v.mp4");
    let bytes: Vec<u8> = (0..23_000_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&f, &bytes).unwrap();
    let small = d.join("s.jpg");
    std::fs::write(&small, b"small").unwrap();
    for how in [Lost::Question, Lost::Answer, Lost::Half] {
        // (every second change goes wrong)
        let mut a = good.clone();
        let changes = std::sync::atomic::AtomicUsize::new(0);
        a.server = bad_line(&good.server, move |first, _| {
            let change = ["PUT", "MOVE", "MKCOL"]
                .iter()
                .any(|m| first.starts_with(m));
            let odd = || changes.fetch_add(1, std::sync::atomic::Ordering::SeqCst) % 2 == 1;
            match change && !odd() {
                true => how,
                false => Lost::No,
            }
        });
        let mut names = Vec::new();
        for (n, file) in [&f, &small].into_iter().enumerate() {
            let p = format!("{top}/{n}-{}.bin", how as u8);
            let e = a.upload(file, &p, None, &mut |_| true).unwrap().unwrap();
            assert_eq!(e.size, std::fs::metadata(file).unwrap().len());
            names.push(p);
        }
        for p in names {
            let to = d.join("got");
            assert!(good.save(&p, &to, &mut |_| true).unwrap());
            let n = std::fs::read(&to).unwrap().len();
            assert!(n == bytes.len() || n == 5);
            std::fs::remove_file(&to).unwrap();
        }
    }
    let (_, inside) = good.list(&top).unwrap();
    assert_eq!(inside.len(), 7, "six files and a folder: nothing twice");
    // lists and files that are cut off are no lists and no files
    let mut a = good.clone();
    a.server = bad_line(&good.server, |_, _| Lost::Half);
    assert_eq!(no(a.list(&top)), 0);
    assert_eq!(no(a.in_bin()), 0);
    assert_eq!(no(a.favourites()), 0);
    let to = d.join("half");
    assert_eq!(no(a.save(&format!("{top}/0-1.bin"), &to, &mut |_| true)), 0);
    assert!(!to.exists());
    let _ = std::fs::remove_dir_all(d);
}
