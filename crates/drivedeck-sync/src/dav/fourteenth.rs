//! What the fourteenth round of reading tried.
use super::*;
use crate::local::{hash_of, tests::folder};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::sync::Arc;

#[derive(Default)]
struct Box0 {
    folders: BTreeMap<String, BTreeMap<String, usize>>,
    file: Option<usize>,
    /// Bytes that came in all
    came: usize,
    log: Vec<String>,
    /// So many times the last request finds the file locked
    locked: usize,
    /// The connection breaks in this piece (counted from the first of all), once
    cut: Option<usize>,
    puts: usize,
    /// How long it takes to put the pieces together
    slow: Duration,
    working: usize,
}

fn serve() -> (String, Arc<Mutex<Box0>>) {
    let b = Arc::new(Mutex::new(Box0::default()));
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let b2 = b.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let b = b2.clone();
            std::thread::spawn(move || one(c, &b));
        }
    });
    (base, b)
}

fn one(mut c: std::net::TcpStream, b: &Mutex<Box0>) {
    let mut r = BufReader::new(c.try_clone().unwrap());
    loop {
        let (mut first, mut long, mut none) = (String::new(), 0usize, false);
        if r.read_line(&mut first).unwrap_or(0) == 0 {
            return;
        }
        loop {
            let mut h = String::new();
            if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                break;
            }
            let h = h.to_lowercase();
            if let Some(v) = h.strip_prefix("content-length:") {
                long = v.trim().parse().unwrap();
            }
            none |= h.starts_with("overwrite: f") || h.starts_with("if-none-match");
        }
        let what: Vec<&str> = first.split(' ').collect();
        let (method, url) = (what[0].to_string(), what[1].to_string());
        let mut left = long;
        let mut buf = vec![0; 1 << 16];
        let piece = method == "PUT";
        let breaks = {
            let mut b = b.lock().unwrap();
            if piece {
                b.puts += 1;
            }
            b.log
                .push(format!("{method} {}", url.rsplit('/').next().unwrap()));
            piece && b.cut == Some(b.puts)
        };
        while left > 0 {
            if breaks && left < long / 2 {
                // (a router in between restarts, say)
                b.lock().unwrap().came += long - left;
                return;
            }
            let n = r.read(&mut buf[..left.min(1 << 16)]).unwrap_or(0);
            if n == 0 {
                return;
            }
            left -= n;
        }
        if piece {
            b.lock().unwrap().came += long;
        }
        let item = |url: &str, dir: bool, size: usize| {
            format!(
                "<d:response><d:href>{url}</d:href><d:propstat><d:prop><d:resourcetype>{}</d:resourcetype><d:getetag>\"e\"</d:getetag><d:getcontentlength>{size}</d:getcontentlength><oc:fileid>7</oc:fileid><oc:permissions>RGDNVWCK</oc:permissions></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>",
                if dir { "<d:collection/>" } else { "" }
            )
        };
        let xml = |all: String| {
            format!(
                "<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\">{all}</d:multistatus>"
            )
        };
        let (dir, name) = url.rsplit_once('/').unwrap();
        let up = url.contains("/uploads/");
        let mut wait = Duration::ZERO;
        let (status, head, out) = {
            let mut b = b.lock().unwrap();
            match &method[..] {
                "PROPFIND" if up => match b.folders.get(&url) {
                    None => ("404 Not Found", "", String::new()),
                    Some(p) => {
                        let all: String = p
                            .iter()
                            .map(|(n, s)| item(&format!("{url}/{n}"), false, *s))
                            .collect();
                        ("207 X", "", xml(item(&url, true, 0) + &all))
                    }
                },
                "PROPFIND" => match (b.file, url.ends_with("/f")) {
                    (Some(n), true) => ("207 X", "", xml(item(&url, false, n))),
                    (None, true) => ("404 Not Found", "", String::new()),
                    _ => ("207 X", "", xml(item(&url, true, 0))),
                },
                "MKCOL" => {
                    b.folders.insert(url.clone(), BTreeMap::new());
                    ("201 Created", "", String::new())
                }
                "PUT" if up => match b.folders.get_mut(dir) {
                    Some(f) => {
                        f.insert(name.into(), long);
                        ("201 Created", "", String::new())
                    }
                    None => ("404 Not Found", "", String::new()),
                },
                "DELETE" => {
                    b.folders.remove(&url);
                    ("204 No Content", "", String::new())
                }
                "MOVE" if b.locked > 0 || b.working > 0 => {
                    b.locked = b.locked.saturating_sub(1);
                    ("423 Locked", "", String::new())
                }
                "MOVE" if none && b.file.is_some() => {
                    ("412 Precondition Failed", "", String::new())
                }
                "MOVE" => {
                    wait = b.slow;
                    b.working += 1;
                    (
                        "201 Created",
                        "OC-FileId: 00000007oc\r\nOC-ETag: \"whole\"\r\n",
                        String::new(),
                    )
                }
                _ => ("500 What", "", String::new()),
            }
        };
        if method == "MOVE" && status.starts_with("201") {
            std::thread::sleep(wait);
            let mut b = b.lock().unwrap();
            b.working -= 1;
            // (somebody took the pieces away meanwhile)
            match b.folders.remove(dir) {
                Some(p) => b.file = Some(p.values().sum()),
                None => b.log.push("the pieces are gone!".into()),
            }
        }
        if write!(
            c,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{head}\r\n{out}",
            out.len()
        )
        .is_err()
        {
            return;
        }
    }
}

fn plain() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .build()
        .into()
}

fn big(d: &Dav, size: u64) -> Got<Made> {
    let dir = folder("fourteenth-dav");
    fs::File::create(dir.join("f"))
        .unwrap()
        .set_len(size)
        .unwrap();
    let hash = hash_of(&mut fs::File::open(dir.join("f")).unwrap(), &|| false).unwrap();
    let r = d.put(Upload {
        path: "f",
        over: None,
        file: fs::File::open(dir.join("f")).unwrap(),
        size,
        mtime: 1_000_000_000,
        hash,
        far: &|_| true,
        mark: Some(1_700_000_000),
    });
    fs::remove_dir_all(dir).unwrap();
    r
}

/// A big file is sent, and right at the end the server says that it's locked (somebody has it open there). It's tried again
/// every few minutes. Do all the pieces go again each time?
#[test]
fn locked_at_the_end() {
    let (base, b) = serve();
    let d = Dav::new(plain(), &base, "a", "b", "a");
    b.lock().unwrap().locked = 1;
    let size = 45 << 20;
    assert_eq!(big(&d, size), Err(No::Locked));
    assert!(big(&d, size).is_ok());
    let b = b.lock().unwrap();
    assert!(
        b.came as u64 <= size + (1 << 20),
        "{} MB came for one of 45 MB: {:?}",
        b.came >> 20,
        b.log
    );
}

/// The connection breaks once in the middle of a big file.
#[test]
fn cut_off_once_in_the_middle() {
    let (base, b) = serve();
    let d = Dav::new(plain(), &base, "a", "b", "a");
    b.lock().unwrap().cut = Some(9);
    let size = 95 << 20;
    let r = big(&d, size);
    if r.is_err() {
        assert!(big(&d, size).is_ok());
    }
    let b = b.lock().unwrap();
    assert!(
        b.came as u64 <= size + (20 << 20),
        "{} MB came for one of 95 MB: {:?}",
        b.came >> 20,
        b.log
    );
}

/// The server needs 70 seconds to put a big file together (some gigabytes on a disk that turns).
#[test]
#[ignore = "takes 85 seconds"]
fn a_server_that_takes_its_time_at_the_end() {
    let dir = folder("fourteenth-conf");
    let (base, b) = serve();
    let a: drivedeck_core::nextcloud::Account = account(&dir, &base);
    let d = Dav::of(&a);
    b.lock().unwrap().slow = Duration::from_secs(70);
    let size = 25 << 20;
    let from = Instant::now();
    let r = big(&d, size);
    println!("{r:?} after {:?}", from.elapsed());
    // (what the engine does next, a minute later)
    let r2 = r.is_err().then(|| big(&d, size));
    std::thread::sleep(Duration::from_secs(12));
    let b = b.lock().unwrap();
    assert!(
        r.is_ok(),
        "{r:?}, then {r2:?}: {:?}, there: {:?}",
        b.log,
        b.file
    );
}

fn account(dir: &std::path::Path, base: &str) -> drivedeck_core::nextcloud::Account {
    // SAFETY: only this test asks for it
    unsafe { std::env::set_var("XDG_CONFIG_HOME", dir) };
    let at = drivedeck_core::nextcloud::dir().join("x");
    fs::create_dir_all(&at).unwrap();
    fs::write(
        at.join("account.json"),
        format!("{{\"server\":\"{base}\",\"login\":\"a\",\"user\":\"a\",\"name\":\"a\",\"password\":\"b\"}}"),
    )
    .unwrap();
    drivedeck_core::nextcloud::accounts().remove(0)
}
