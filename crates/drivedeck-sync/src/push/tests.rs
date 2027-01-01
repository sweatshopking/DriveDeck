//! A made-up server with Client Push, and what it's told and tells.

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;

/// How the server behaves.
#[derive(Clone, Copy, PartialEq)]
enum How {
    Well,
    Without,
    /// There's a page where the WebSocket should be
    NoSocket,
    /// It says "yes" to everybody, but not as somebody who understood
    Wrong,
    /// It lets nobody in
    Refuses,
    /// Nothing comes after the greeting, not even "are you there?"
    Dies,
    /// It hangs up at once
    Drops,
    Busy,
    /// The whole server wants to be left alone
    AllBusy,
    /// It says "are you there?", but never that somebody may come in
    Mute,
    /// A message that never ends
    Trickles,
}

struct Made {
    at: String,
    how: Arc<Mutex<How>>,
    /// What came in: the first lines and the headers of each question, and the words said on the open line
    asked: Arc<Mutex<Vec<String>>>,
    said: Arc<Mutex<Vec<String>>>,
    /// What's to be said on the open line
    say: Arc<Mutex<Vec<String>>>,
    pongs: Arc<Mutex<u32>>,
}

fn server(how: How) -> Made {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let m = Made {
        at: format!("http://{}", l.local_addr().unwrap()),
        how: Arc::new(Mutex::new(how)),
        asked: Default::default(),
        said: Default::default(),
        say: Default::default(),
        pongs: Default::default(),
    };
    let (how, asked, said, say, pongs) = (
        m.how.clone(),
        m.asked.clone(),
        m.said.clone(),
        m.say.clone(),
        m.pongs.clone(),
    );
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let (how, asked) = (*how.lock().unwrap(), asked.clone());
            let (said, say, pongs) = (said.clone(), say.clone(), pongs.clone());
            std::thread::spawn(move || answer(c, how, &asked, &said, &say, &pongs));
        }
    });
    m
}

type Words = Mutex<Vec<String>>;

fn answer(c: TcpStream, how: How, asked: &Words, said: &Words, say: &Words, pongs: &Mutex<u32>) {
    let mut c = BufReader::new(c);
    loop {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            if c.read_line(&mut head).unwrap_or(0) == 0 {
                return;
            }
        }
        let low = head.to_lowercase();
        let of = |h: &str| {
            let l = low.lines().position(|l| l.starts_with(h))?;
            Some(head.lines().nth(l)?.split_once(':')?.1.trim().to_string())
        };
        let mut body = vec![0; of("content-length:").map_or(0, |n| n.parse().unwrap())];
        c.read_exact(&mut body).unwrap();
        asked.lock().unwrap().push(head.clone());
        let path = head.split(' ').nth(1).unwrap().to_string();
        let plain = |status: &str, more: &str, text: &str| {
            format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{more}\r\n{text}",
                text.len()
            )
        };
        let text = if how == How::AllBusy {
            plain("503 No", "Retry-After: 1\r\n", "")
        } else if path.contains("capabilities") {
            // (another name than the one it's asked by, and no lock on it)
            let push = r#""notify_push":{"type":["files","activities"],"endpoints":{"websocket":"ws://elsewhere.example:81/push/ws","pre_auth":"http://elsewhere.example/index.php/apps/notify_push/pre_auth"}},"#;
            let push = if how == How::Without { "" } else { push };
            plain(
                "200 OK",
                "",
                &format!(r#"{{"ocs":{{"data":{{"capabilities":{{{push}"files":{{}}}}}}}}}}"#),
            )
        } else if path.contains("pre_auth") {
            match how {
                How::Busy => plain("503 No", "Retry-After: 1\r\n", ""),
                _ => plain("200 OK", "", "on+ce/4711"),
            }
        } else if path == "/push/ws" && how != How::NoSocket {
            let key = of("sec-websocket-key:").unwrap();
            let key = if how == How::Wrong { "x".into() } else { key };
            let yes = format!(
                "HTTP/1.1 101 Switching Protocols\r\nConnection: upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                accept(&key)
            );
            c.get_mut().write_all(yes.as_bytes()).unwrap();
            return talk(c.into_inner(), how, said, say, pongs);
        } else {
            plain("404 No", "", "<html>")
        };
        if c.get_mut().write_all(text.as_bytes()).is_err() {
            return;
        }
    }
}

fn talk(c: TcpStream, how: How, said: &Words, say: &Words, pongs: &Mutex<u32>) {
    let mut ws = WebSocket::from_raw_socket(c, Role::Server, None);
    for _ in 0..2 {
        let Ok(m) = ws.read() else { return };
        said.lock().unwrap().push(m.to_text().unwrap().to_string());
    }
    match how {
        How::Refuses => {
            let _ = ws.send(Message::text("err: Invalid credentials"));
            return;
        }
        How::Drops => {
            let _ = ws.send(Message::text("authenticated"));
            return;
        }
        How::Mute => {}
        How::Trickles => {
            ws.send(Message::text("authenticated")).unwrap();
            let c = ws.get_mut();
            let _ = c.write_all(&[0x81, 0x7e, 0x40, 0x00]);
            while c.write_all(b"x").is_ok() {
                std::thread::sleep(Duration::from_millis(30));
            }
            *pongs.lock().unwrap() += 1000;
            return;
        }
        _ => ws.send(Message::text("authenticated")).unwrap(),
    }
    if how == How::Dies {
        std::thread::sleep(Duration::from_secs(20));
        return;
    }
    let c = ws.get_ref().try_clone().unwrap();
    c.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
    loop {
        for w in std::mem::take(&mut *say.lock().unwrap()) {
            if ws.send(Message::text(w)).is_err() {
                return;
            }
        }
        if ws.send(Message::Ping(vec![1, 2].into())).is_err() {
            return;
        }
        match ws.read() {
            Ok(Message::Pong(_)) => *pongs.lock().unwrap() += 1,
            Ok(Message::Close(_)) => return,
            Ok(m) => said.lock().unwrap().push(format!("{m:?}")),
            Err(tungstenite::Error::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return,
        }
    }
}

fn listen(m: &Made, name: &str) -> (Push, PathBuf) {
    let dir = std::env::temp_dir().join(format!("dd-push-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let at = m.at.clone();
    let agent = || {
        let c = ureq::Agent::config_builder().http_status_as_error(false);
        ureq::Agent::new_with_config(c.build())
    };
    let dav = move || Dav::at(agent(), &at, "Basic c2VjcmV0".into(), "anna");
    let p = Push::new(dav, &dir);
    p.begin();
    (p, dir)
}

/// Within a few seconds, or it never will be.
fn comes(mut is: impl FnMut() -> bool) -> bool {
    (0..400).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        is()
    })
}

#[test]
fn a_word_from_the_server_is_heard_and_the_sign_in_stays_at_home() {
    let m = server(How::Well);
    let (p, dir) = listen(&m, "well");
    // (the first is its own: something may have changed before)
    assert!(comes(|| p.take()));
    assert_eq!(Is::of(&dir), Some(Is::Here));
    std::thread::sleep(Duration::from_millis(100));
    assert!(!p.take());
    for w in ["notify_activity", "notify_notification", "something 1"] {
        m.say.lock().unwrap().push(w.into());
    }
    std::thread::sleep(Duration::from_millis(300));
    assert!(!p.take(), "that isn't about files");
    for w in ["notify_file", "notify_file_id [1,2]"] {
        m.say.lock().unwrap().push(w.into());
        assert!(comes(|| p.take()), "{w}");
    }
    assert!(*m.pongs.lock().unwrap() > 2);
    // it waits as long as the server says "are you there?", and doesn't come again
    std::thread::sleep(QUIET * 2);
    let asked = m.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(asked[1].starts_with("POST /index.php/apps/notify_push/pre_auth "));
    assert!(asked[2].starts_with("GET /push/ws "));
    assert!(!asked[2].to_lowercase().contains("authorization"));
    assert_eq!(*m.said.lock().unwrap(), ["", "on+ce/4711"]);
    drop(p);
    let n = *m.pongs.lock().unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let then = *m.pongs.lock().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        n > 0 && *m.pongs.lock().unwrap() == then,
        "it still listens"
    );
}

#[test]
fn a_server_without_it_is_asked_again_some_time() {
    let m = server(How::Without);
    let (p, dir) = listen(&m, "without");
    assert!(comes(|| Is::of(&dir) == Some(Is::Missing)));
    assert!(!p.take());
    std::thread::sleep(MISSING / 2);
    assert_eq!(m.asked.lock().unwrap().len(), 1);
    *m.how.lock().unwrap() = How::Well;
    assert!(comes(|| Is::of(&dir) == Some(Is::Here)));
}

#[test]
fn one_that_doesnt_answer_is_told_of_and_tried_again() {
    for (name, how) in [
        ("nosocket", How::NoSocket),
        ("wrong", How::Wrong),
        ("refuses", How::Refuses),
        ("busy", How::Busy),
        ("mute", How::Mute),
    ] {
        let m = server(how);
        let (p, dir) = listen(&m, name);
        assert!(comes(|| Is::of(&dir) == Some(Is::Silent)), "{name}");
        assert!(!p.take(), "{name}");
        *m.how.lock().unwrap() = How::Well;
        assert!(
            comes(|| p.take() && Is::of(&dir) == Some(Is::Here)),
            "{name}"
        );
    }
}

#[test]
fn one_that_asks_for_time_gets_it() {
    let m = server(How::Busy);
    let (_p, _) = listen(&m, "time");
    std::thread::sleep(Duration::from_millis(900));
    let n = m.asked.lock().unwrap().len();
    assert_eq!(n, 2, "it asked for a second");
}

#[test]
fn a_server_thats_away_and_asks_for_time_gets_it_too() {
    let m = server(How::AllBusy);
    let (_p, dir) = listen(&m, "all-busy");
    std::thread::sleep(Duration::from_millis(900));
    assert_eq!(m.asked.lock().unwrap().len(), 1, "it asked for a second");
    // (nobody knows whether it has Client Push)
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(Is::of(&dir), None);
}

#[test]
fn a_message_without_an_end_keeps_nobody() {
    let m = server(How::Trickles);
    let (p, _) = listen(&m, "trickles");
    assert!(comes(|| p.take()));
    drop(p);
    assert!(
        comes(|| *m.pongs.lock().unwrap() == 1000),
        "it still listens"
    );
}

/// (the sign-in is tried by the sync first: a wrong one isn't shown to the server twice)
#[test]
fn nothing_is_asked_before_it_begins() {
    let m = server(How::Well);
    let at = m.at.clone();
    let agent = ureq::Agent::new_with_defaults();
    let dir = std::env::temp_dir();
    let p = Push::new(
        move || Dav::at(agent.clone(), &at, "x".into(), "anna"),
        &dir.join("dd-push-none"),
    );
    std::thread::sleep(Duration::from_millis(300));
    assert!(m.asked.lock().unwrap().is_empty());
    p.begin();
    p.begin();
    assert!(comes(|| p.take()));
    assert_eq!(m.asked.lock().unwrap().len(), 3);
}

#[test]
fn a_line_thats_dead_is_left_and_another_one_begins() {
    for (name, how) in [("dies", How::Dies), ("drops", How::Drops)] {
        let m = server(how);
        let (p, dir) = listen(&m, name);
        assert!(comes(|| p.take()), "{name}");
        *m.how.lock().unwrap() = How::Well;
        assert!(comes(|| *m.pongs.lock().unwrap() > 0), "{name}");
        // (what changed in between was said to nobody)
        assert!(comes(|| p.take()), "{name}");
        assert_eq!(Is::of(&dir), Some(Is::Here));
    }
}

#[test]
fn one_that_always_hangs_up_isnt_asked_all_the_time() {
    let m = server(How::Drops);
    let _p = listen(&m, "drops-on");
    std::thread::sleep(MOST * 15);
    let n = m.asked.lock().unwrap().len();
    assert!((9..=60).contains(&n), "{n}");
}

#[test]
fn nothing_goes_to_another_server() {
    let on = |a: &str, b: &str| on(a, b).unwrap_or_default();
    let home = "https://cloud.example:8443/nc";
    assert_eq!(
        on(home, "wss://other.example/push/ws"),
        "https://cloud.example:8443/push/ws"
    );
    assert_eq!(
        on("http://127.0.0.1:80", "wss://x:1/ws?a=b"),
        "http://127.0.0.1:80/ws?a=b"
    );
    for bad in [
        "",
        "push/ws",
        "wss://x",
        "wss://x?/a",
        "wss://x/a b",
        "wss://x/a\r\nb",
    ] {
        assert_eq!(on(home, bad), "", "{bad:?}");
    }
    // the example of RFC 6455
    assert_eq!(
        accept("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}
