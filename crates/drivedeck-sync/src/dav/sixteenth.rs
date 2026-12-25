//! What the sixteenth round of reading tried.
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
    came: usize,
    log: Vec<String>,
    /// Something in front of the server hangs up on more than this at once
    most: Option<usize>,
    /// So many times the last request ends with a 500
    fails: usize,
    /// Something in front of the server stops waiting for the last request (524, as Cloudflare says after 100 seconds), while the
    /// server is still at it
    impatient: bool,
    /// What's done is done, but the answer never comes
    dead: bool,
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

fn one(mut c: std::net::TcpStream, b: &Arc<Mutex<Box0>>) {
    let mut r = BufReader::new(c.try_clone().unwrap());
    loop {
        let (mut first, mut long) = (String::new(), 0usize);
        if r.read_line(&mut first).unwrap_or(0) == 0 {
            return;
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
        let what: Vec<&str> = first.split(' ').collect();
        let (method, url) = (what[0].to_string(), what[1].to_string());
        let name = url.rsplit('/').next().unwrap().to_string();
        b.lock()
            .unwrap()
            .log
            .push(format!("{method} {name} {long}"));
        let most = b.lock().unwrap().most;
        if method == "PUT" && most.is_some_and(|m| long > m) {
            let mut some = vec![0; 1 << 20];
            let _ = r.read_exact(&mut some);
            b.lock().unwrap().came += 1 << 20;
            return;
        }
        let mut left = long;
        let mut buf = vec![0; 1 << 16];
        while left > 0 {
            let n = r.read(&mut buf[..left.min(1 << 16)]).unwrap_or(0);
            if n == 0 {
                return;
            }
            left -= n;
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
        let made = "OC-FileId: 00000007oc\r\nOC-ETag: \"whole\"\r\n";
        let (dir, _) = url.rsplit_once('/').unwrap();
        let up = url.contains("/uploads/");
        let all = b;
        let (status, head, out) = {
            let mut b = b.lock().unwrap();
            if method == "PUT" {
                b.came += long;
            }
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
                "PROPFIND" => ("207 X", "", xml(item(&url, true, 0))),
                "MKCOL" => {
                    b.folders.insert(url.clone(), BTreeMap::new());
                    ("201 Created", "", String::new())
                }
                "PUT" if up => {
                    b.folders.get_mut(dir).unwrap().insert(name, long);
                    ("201 Created", "", String::new())
                }
                "PUT" => {
                    b.file = Some(long);
                    ("201 Created", made, String::new())
                }
                "DELETE" => {
                    b.folders.remove(&url);
                    ("204 No Content", "", String::new())
                }
                "MOVE" if b.fails > 0 => {
                    b.fails -= 1;
                    ("500 Internal Server Error", "", String::new())
                }
                "MOVE" if up && b.impatient && b.folders.contains_key(dir) => {
                    let (all, dir) = (all.clone(), dir.to_string());
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_secs(1));
                        let mut b = all.lock().unwrap();
                        match b.folders.remove(&dir) {
                            Some(p) => b.file = Some(p.values().sum()),
                            None => b.log.push("the pieces are gone!".into()),
                        }
                    });
                    ("524 A Timeout Occurred", "", String::new())
                }
                "MOVE" => {
                    let p = b.folders.remove(dir).unwrap();
                    b.file = Some(p.values().sum());
                    ("201 Created", made, String::new())
                }
                _ => ("501 What", "", String::new()),
            }
        };
        if b.lock().unwrap().dead && method == "DELETE" {
            deaf(&c);
            std::thread::sleep(Duration::from_secs(3600));
        }
        let r = write!(
            c,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{head}\r\n{out}",
            out.len()
        );
        if r.is_err() {
            return;
        }
    }
}

/// Nothing that comes gets through any more, so nothing is answered either, not even by the system.
fn deaf(c: &impl std::os::fd::AsRawFd) {
    let nothing = libc::sock_filter {
        code: (libc::BPF_RET | libc::BPF_K) as u16,
        jt: 0,
        jf: 0,
        k: 0,
    };
    let all = libc::sock_fprog {
        len: 1,
        filter: (&raw const nothing).cast_mut(),
    };
    let size = size_of::<libc::sock_fprog>() as libc::socklen_t;
    let (at, what) = (libc::SOL_SOCKET, libc::SO_ATTACH_FILTER);
    // SAFETY: it's given a filter of one step, which outlives the call
    let r = unsafe { libc::setsockopt(c.as_raw_fd(), at, what, (&raw const all).cast(), size) };
    assert_eq!(r, 0, "{}", std::io::Error::last_os_error());
}

fn plain() -> Agent {
    Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .build()
        .into()
}

fn send(d: &Dav, size: u64) -> Got<Made> {
    let dir = folder("sixteenth-dav");
    let at = dir.join("f");
    fs::File::create(&at).unwrap().set_len(size).unwrap();
    let hash = hash_of(&mut fs::File::open(&at).unwrap(), &|| false).unwrap();
    let r = d.put(Upload {
        path: "f",
        over: None,
        file: fs::File::open(&at).unwrap(),
        size,
        mtime: 1_000_000_000,
        hash,
        far: &|_| true,
        mark: Some(1_700_000_000),
    });
    fs::remove_dir_all(dir).unwrap();
    r
}

/// At home a video goes up in the usual pieces. Then the laptop is elsewhere, and what's in front of the server there hangs up
/// on more than eight megabytes at once (or on a piece that takes longer than a minute). `home`: whether anything went up
/// before that.
fn elsewhere(home: bool) {
    let (base, b) = serve();
    let d = Dav::new(plain(), &base, "a", "b", "a");
    if home {
        assert!(send(&d, 25 << 20).is_ok());
    }
    b.lock().unwrap().most = Some(8 << 20);
    b.lock().unwrap().came = 0;
    // (every try of the engine's, for hours)
    let all: Vec<bool> = (0..5).map(|_| send(&d, 25 << 20).is_ok()).collect();
    let b = b.lock().unwrap();
    assert!(
        all.contains(&true),
        "{all:?}, {} MB sent: {:?}",
        b.came >> 20,
        b.log
    );
}
#[test]
fn a_piece_that_is_too_big_elsewhere() {
    elsewhere(true);
}
/// (as it is when nothing went up before)
#[test]
fn a_piece_that_is_too_big_from_the_start() {
    elsewhere(false);
}

/// A big file is there in all its pieces, and the server gives up while it puts them together (PHP's time limit: a 500). It's
/// tried again after a while. Do all the pieces go again?
#[test]
fn a_server_that_gives_up_at_the_end() {
    let (base, b) = serve();
    let d = Dav::new(plain(), &base, "a", "b", "a");
    b.lock().unwrap().fails = 2;
    let size = 45 << 20;
    assert!(send(&d, size).is_err());
    assert!(send(&d, size).is_err());
    assert!(send(&d, size).is_ok());
    let b = b.lock().unwrap();
    assert!(
        b.came as u64 <= size,
        "{} MB came for one of 45 MB: {:?}",
        b.came >> 20,
        b.log
    );
}

/// The same with something in front of the server that doesn't wait as long as the server needs. (That goes on all the same.)
#[test]
fn something_in_front_that_doesnt_wait() {
    let (base, b) = serve();
    let d = Dav::new(plain(), &base, "a", "b", "a");
    b.lock().unwrap().impatient = true;
    assert!(send(&d, 45 << 20).is_err());
    std::thread::sleep(Duration::from_secs(2));
    let b = b.lock().unwrap();
    assert_eq!(b.file, Some(45 << 20), "{:?}", b.log);
}

/// The laptop goes to another Wi-Fi just as a file is deleted online: the server did it, but its answer goes nowhere, and
/// nobody says that the connection is dead. All others work. How long is that answer waited for?
#[test]
#[ignore = "takes two minutes"]
fn an_answer_that_never_comes() {
    let (base, b) = serve();
    let dir = folder("sixteenth-conf");
    // SAFETY: only this test asks for it
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
    let at = drivedeck_core::nextcloud::dir().join("x");
    fs::create_dir_all(&at).unwrap();
    let text = format!(
        "{{\"server\":\"{base}\",\"login\":\"a\",\"user\":\"a\",\"name\":\"a\",\"password\":\"b\"}}"
    );
    fs::write(at.join("account.json"), text).unwrap();
    let a = drivedeck_core::nextcloud::accounts().remove(0);
    b.lock().unwrap().dead = true;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(Dav::of(&a).delete("old.txt", None)));
    let r = rx.recv_timeout(Duration::from_secs(115));
    let b = b.lock().unwrap();
    assert!(r.is_ok(), "still waiting after 115 seconds: {:?}", b.log);
}

/// Somebody keeps a backup of a web server in the folder: a folder in it is called "remote.php".
#[test]
fn a_folder_called_remote_php() {
    let (base, _b) = serve();
    let d = Dav::new(plain(), &base, "a", "b", "a");
    assert!(d.list("web/remote").is_ok());
    let r = d.list("web/remote.php/old");
    assert!(r.is_ok(), "{r:?}");
}
