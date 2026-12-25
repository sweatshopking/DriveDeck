//! Against a real server: DD_TEST_NEXTCLOUD="http://127.0.0.1:8034" (scripts/nextcloud-server.sh start 34). Without
//! it, only what needs none is tried.
use super::*;
use crate::local::{hash_of, tests::folder};
use std::fs;

pub fn server(who: &str) -> Option<Dav> {
    let base = std::env::var("DD_TEST_NEXTCLOUD").ok()?;
    let agent = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .build()
        .into();
    Some(Dav::new(agent, &base, who, &format!("made-up-{who}"), who))
}

fn go(_: u64) -> bool {
    true
}

fn send(d: &Dav, path: &str, over: Option<&str>, text: &[u8]) -> Got<Made> {
    let dir = folder("dav");
    fs::write(dir.join("f"), text).unwrap();
    let r = d.put(Upload {
        path,
        over,
        file: fs::File::open(dir.join("f")).unwrap(),
        size: text.len() as u64,
        mtime: 1_000_000_000,
        hash: hash_of(&mut &text[..], &|| false).unwrap(),
        far: &go,
        mark: Some(1_700_000_000),
    });
    fs::remove_dir_all(dir).unwrap();
    r
}

fn text(d: &Dav, path: &str, etag: &str, from: u64) -> Got<Vec<u8>> {
    let mut out = Vec::new();
    d.get(path, etag, from, &mut out, &go).map(|_| out)
}

#[test]
fn small_things() {
    assert_eq!(when("Sun, 09 Sep 2001 01:46:40 GMT"), Some(1_000_000_000));
    assert_eq!(when("Thu, 29 Feb 2024 00:00:00 GMT"), Some(1_709_164_800));
    assert_eq!(number("00000092ocpszi52vz63"), Some(92));
    assert_eq!(
        [base64(b"a:b"), base64(b"ab"), base64(b"abcd")],
        ["YTpi", "YWI=", "YWJjZA=="]
    );
    assert_eq!(enc("a b/é"), "a%20b%2F%C3%A9");
    assert!(parse("<html>Sign in to the hotel's Wi-Fi</html>").is_none());
    assert!(parse("<d:multistatus xmlns:d='DAV:'><d:response>").is_none());
}

#[test]
fn a_real_server() {
    let Some(d) = server("anna") else { return };
    let top = format!("dav test {}", std::process::id());
    let about = d.about().unwrap();
    assert!(
        about.trash
            && about.instance.starts_with("oc")
            && !about.takes("a\\b")
            && !about.takes("x.part")
            && about.takes("é.txt")
    );
    let made = d.make_dir(&top).unwrap();
    assert_eq!(d.make_dir(&top), Err(No::Changed));
    assert_eq!(d.make_dir(&format!("{top}/no/no")), Err(No::Changed));
    let f = format!("{top}/f #1 é.txt");
    let one = send(&d, &f, None, b"one").unwrap();
    assert_eq!(send(&d, &f, None, b"two"), Err(No::Changed));
    assert_eq!(send(&d, &f, Some("wrong"), b"two"), Err(No::Changed));
    let l = d.list(&top).unwrap();
    assert_eq!((l.me.id, l.items.len()), (made.id, 1));
    let i = &l.items[0];
    assert_eq!(
        (i.name.as_str(), i.id, &i.etag, i.size, i.mtime),
        ("f #1 é.txt", one.id, &one.etag, 3, 1_000_000_000)
    );
    assert_eq!(i.hash, Some(hash_of(&mut &b"one"[..], &|| false).unwrap()));
    assert!(
        i.can
            == (Can {
                add: false,
                ..Can::ALL
            })
            && l.me.can.add
            && !i.away
    );
    assert_eq!(text(&d, &f, &one.etag, 1).unwrap(), b"ne");
    // (another size: with the same size and date the ETag can stay the same)
    let two = send(&d, &f, Some(&one.etag), b"two!").unwrap();
    assert_eq!(
        (two.id, text(&d, &f, &one.etag, 0)),
        (one.id, Err(No::Changed))
    );
    // in pieces: new, over the known one, over another one, and going on
    let mut small = server("anna").unwrap();
    small.piece = LEAST;
    let big: Vec<u8> = (0..LEAST as usize * 2 + 7)
        .map(|n| ((n * n) >> 7) as u8)
        .collect();
    let b = format!("{top}/big");
    let made = send(&small, &b, None, &big).unwrap();
    assert_eq!(d.look(&b).unwrap().etag, made.etag);
    assert_eq!(text(&d, &b, &made.etag, 0).unwrap(), big);
    assert_eq!(send(&small, &b, None, &big), Err(No::Changed));
    assert_eq!(send(&small, &b, Some("wrong"), &big), Err(No::Changed));
    let dir = folder("cut");
    fs::write(dir.join("f"), &big).unwrap();
    let most = std::sync::atomic::AtomicU64::new(0);
    let hash = hash_of(&mut &big[..], &|| false).unwrap();
    let up = |far: Far| {
        small.put(Upload {
            path: &b,
            over: Some(&made.etag),
            file: fs::File::open(dir.join("f")).unwrap(),
            size: big.len() as u64,
            mtime: 0,
            hash,
            far,
            mark: None,
        })
    };
    assert_eq!(up(&|n| n < LEAST + 100_000), Err(No::Stopped));
    let again = up(&|n| {
        most.fetch_max(n, std::sync::atomic::Ordering::Relaxed);
        true
    });
    assert_eq!(again.unwrap().id, made.id);
    // (a file that changes while it's read never arrives)
    let bad = small.put(Upload {
        path: &format!("{top}/bad"),
        over: None,
        file: fs::File::open(dir.join("f")).unwrap(),
        size: 100,
        mtime: 0,
        hash,
        far: &go,
        mark: Some(1_700_000_000),
    });
    assert!(
        matches!(bad, Err(No::Local(std::io::ErrorKind::ResourceBusy, _))),
        "{bad:?}"
    );
    assert_eq!(d.look(&format!("{top}/bad")), Err(No::NotFound));
    fs::remove_dir_all(dir).unwrap();
    // moving and deleting
    let g = format!("{top}/g");
    assert_eq!(d.rename(&f, &b, None), Err(No::Changed));
    assert_eq!(d.rename(&f, &g, Some("wrong")), Err(No::Changed));
    d.rename(&f, &g, Some(&two.etag)).unwrap();
    assert_eq!(d.look(&g).unwrap().id, one.id);
    assert_eq!(d.delete(&g, Some("wrong")), Err(No::Changed));
    d.delete(&g, Some(&two.etag)).unwrap();
    d.delete(&top, None).unwrap();
    assert_eq!(d.list(&top), Err(No::NotFound));
    let wrong = Dav::new(d.agent.clone(), &d.base, "anna", "wrong", "anna");
    assert_eq!(wrong.look(""), Err(No::SignIn));
}

// ---------------------------------------------------------------- a small server that does as Nextcloud does

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::sync::Arc;

#[derive(Default)]
struct Desk {
    folder: bool,
    pieces: BTreeMap<String, Vec<u8>>,
    file: Vec<u8>,
    etag: String,
    /// Another device writes right after our upload, and something in front of the server drops the answer's own headers
    rival: bool,
}

fn desk(rival: bool) -> (Dav, Arc<Mutex<Desk>>) {
    let desk = Arc::new(Mutex::new(Desk {
        rival,
        ..Desk::default()
    }));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let d2 = desk.clone();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let mut c = c.unwrap();
            let mut r = BufReader::new(c.try_clone().unwrap());
            let (mut first, mut long) = (String::new(), 0usize);
            if r.read_line(&mut first).unwrap_or(0) == 0 {
                continue;
            }
            loop {
                let mut h = String::new();
                if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                    break;
                }
                if let Some(v) = h.to_lowercase().strip_prefix("content-length:") {
                    long = v.trim().parse().unwrap();
                }
            }
            let mut body = Vec::new();
            let _ = r.take(long as u64).read_to_end(&mut body);
            let what: Vec<&str> = first.split(' ').collect();
            let (method, url) = (what[0], what[1]);
            let mut d = d2.lock().unwrap();
            let name = url.rsplit('/').next().unwrap().to_string();
            let item = |url: &str, dir: bool, size: usize, etag: &str| {
                format!(
                    "<d:response><d:href>{url}</d:href><d:propstat><d:prop><d:resourcetype>{}</d:resourcetype><d:getetag>\"{etag}\"</d:getetag><d:getcontentlength>{size}</d:getcontentlength><oc:fileid>7</oc:fileid><oc:permissions>RGDNVWCK</oc:permissions></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
                    if dir { "<d:collection/>" } else { "" }
                )
            };
            let (mut status, mut out, mut head) = ("201 Created", String::new(), String::new());
            match (method, url.contains("/uploads/")) {
                ("PROPFIND", true) if !d.folder => status = "404 Not Found",
                ("PROPFIND", up) => {
                    status = "207 Multi-Status";
                    let all: String = match up {
                        true => std::iter::once(item(url, true, 0, "d"))
                            .chain(
                                d.pieces
                                    .iter()
                                    .map(|(n, p)| item(&format!("{url}/{n}"), false, p.len(), n)),
                            )
                            .collect(),
                        false => item(url, false, d.file.len(), &d.etag),
                    };
                    out = format!(
                        "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">{all}</d:multistatus>"
                    );
                }
                ("MKCOL", _) => d.folder = true,
                ("PUT", true) if body.len() == long => drop(d.pieces.insert(name, body)),
                ("PUT", false) if body.len() == long => {
                    (d.file, d.etag) = (body, "ours".into());
                    if d.rival {
                        (d.file, d.etag) = (b"the other device's".to_vec(), "theirs".into());
                    }
                }
                ("MOVE", _) => {
                    d.file = std::mem::take(&mut d.pieces)
                        .into_values()
                        .flatten()
                        .collect();
                    d.folder = false;
                    head = "OC-FileId: 00000007oc\r\nOC-ETag: \"whole\"\r\n".into();
                }
                _ => {}
            }
            let _ = write!(
                c,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{head}\r\n{out}",
                out.len()
            );
        }
    });
    let agent = Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .build()
        .into();
    (Dav::new(agent, &base, "a", "b", "a"), desk)
}

fn put(d: &Dav, on_disk: &[u8], meant: &[u8]) -> Got<Made> {
    let dir = folder("desk");
    fs::write(dir.join("f"), on_disk).unwrap();
    let r = d.put(Upload {
        path: "f",
        over: None,
        file: fs::File::open(dir.join("f")).unwrap(),
        size: meant.len() as u64,
        mtime: 1_000_000_000,
        hash: hash_of(&mut &meant[..], &|| false).unwrap(),
        far: &go,
        mark: Some(1_700_000_000),
    });
    fs::remove_dir_all(dir).unwrap();
    r
}

/// A file that a program marks while it has it open (a first byte, say): the upload breaks off, and goes on once the file
/// is as it was before.
#[test]
fn pieces_of_another_content_arent_used() {
    let (mut d, desk) = desk(false);
    d.piece = 8;
    let (whole, open) = (b"0aaaaaaabbbbbbbbcccccccc", b"1aaaaaaabbbbbbbbcccccccc");
    let r = put(&d, open, whole);
    assert!(
        matches!(r, Err(No::Local(ErrorKind::ResourceBusy, _))),
        "{r:?}"
    );
    put(&d, whole, whole).unwrap();
    let is = desk.lock().unwrap().file.clone();
    assert_eq!(String::from_utf8_lossy(&is), String::from_utf8_lossy(whole));
}

/// Without OC-ETag in the answer, the version asked for afterwards may be somebody else's.
#[test]
fn what_was_made_is_ours() {
    let (d, _desk) = desk(true);
    let r = put(&d, b"ours", b"ours");
    assert_ne!(r.map(|m| m.etag), Ok("theirs".to_string()));
}

/// The server lets go of a connection just as it's used again.
#[test]
fn a_connection_that_went_away_meanwhile() {
    use std::io::{BufRead, BufReader, Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let at = format!("http://{}", l.local_addr().unwrap());
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            std::thread::spawn(move || {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let mut c = c;
                // (one answer, and none to what comes next)
                for n in 0..2 {
                    let (mut long, mut line) = (0, String::new());
                    while r.read_line(&mut line).unwrap_or(0) > 0 && !line.trim().is_empty() {
                        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                            long = n.trim().parse().unwrap();
                        }
                        line.clear();
                    }
                    r.read_exact(&mut vec![0; long]).unwrap();
                    if n == 1 {
                        return;
                    }
                    let body = "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"o\"><d:response>\
                        <d:href>/remote.php/dav/files/anna/</d:href><d:propstat><d:prop><d:resourcetype><d:collection/>\
                        </d:resourcetype><oc:fileid>1</oc:fileid><d:getetag>\"e\"</d:getetag></d:prop>\
                        <d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>";
                    let _ = write!(
                        c,
                        "HTTP/1.1 207 X\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                }
            });
        }
    });
    let agent = Agent::config_builder()
        .allow_non_standard_methods(true)
        .build()
        .into();
    let d = Dav::new(agent, &at, "anna", "x", "anna");
    for _ in 0..4 {
        assert_eq!(d.look("").unwrap().etag, "e");
    }
}
