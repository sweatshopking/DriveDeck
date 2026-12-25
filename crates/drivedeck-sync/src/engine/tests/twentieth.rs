//! What the twentieth round of reading tried.
use super::*;
use std::sync::atomic::AtomicUsize;

/// The server is busy from some moment on: "come back in ten minutes", whatever it's asked.
fn overloaded(busy: &std::sync::Arc<AtomicBool>) -> Made0 {
    let b = busy.clone();
    made_up(move |before, _| {
        let is = before && b.load(Ordering::Relaxed);
        is.then(|| No::Busy(Some(Duration::from_secs(600)), "Too Many Requests".into()))
    })
}

fn busy_from(
    prepare: impl FnOnce(&Path, &Made0),
    after: usize,
) -> (usize, usize, Got<End>, Vec<String>) {
    let dir = folder("busy");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let busy = std::sync::Arc::new(AtomicBool::new(false));
    let count = std::sync::Arc::new(AtomicUsize::new(0));
    let (b2, c2) = (busy.clone(), count.clone());
    let server = made_up(move |before, _| {
        if !before {
            return None;
        }
        let n = c2.fetch_add(1, Ordering::Relaxed);
        let is = b2.load(Ordering::Relaxed) && n >= after;
        is.then(|| No::Busy(Some(Duration::from_secs(600)), "Too Many Requests".into()))
    });
    let _ = overloaded;
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &server, &stop, &say);
    (0..300).for_each(|n| fs::write(root.join(format!("f{n}")), "x").unwrap());
    assert!(settle(&mut e));
    prepare(&root, &server);
    e.dirty = None;
    said.lock().unwrap().clear();
    count.store(0, Ordering::Relaxed);
    busy.store(true, Ordering::Relaxed);
    let r = e.pass(true, false);
    let n = count.load(Ordering::Relaxed) - after;
    drop(e);
    let all = said.lock().unwrap();
    let told: Vec<String> = all
        .iter()
        .filter(|e| {
            matches!(e, Event::Blocked(..))
                || matches!(e, Event::Trouble(t) if t.starts_with("Unable"))
        })
        .map(|e| format!("{e:?}"))
        .collect();
    let out = (n, told.len(), r, told.into_iter().take(3).collect());
    fs::remove_dir_all(dir).unwrap();
    out
}

/// Somebody unpacks a project with 300 folders. After some of them the server says "too many requests, come back in ten
/// minutes" to whatever it's asked.
#[test]
fn asked_to_slow_down_while_folders_are_made() {
    let r = busy_from(
        |root, _| (0..300).for_each(|n| fs::create_dir(root.join(format!("d{n}"))).unwrap()),
        20,
    );
    assert!(
        r.0 < 50 && r.1 < 10,
        "asked {} more times, {} told: {:?}",
        r.0,
        r.1,
        (r.2, r.3)
    );
}

/// The same with 300 single files that get another name here.
#[test]
fn asked_to_slow_down_while_files_are_renamed() {
    let r = busy_from(
        |root, s| {
            let _ = s;
            let store = root.with_file_name("store");
            assert!(store.exists());
            for n in 0..300 {
                fs::rename(root.join(format!("f{n}")), root.join(format!("g{n}"))).unwrap();
            }
        },
        20,
    );
    assert!(
        r.0 < 50 && r.1 < 10,
        "asked {} more times, {} told: {:?}",
        r.0,
        r.1,
        (r.2, r.3)
    );
}

/// Maintenance begins while the folders online are looked at.
#[test]
fn maintenance_begins_while_its_looked() {
    let r = busy_from(
        |_, s| {
            for n in 0..300 {
                let id = s.on().add(TOP_ID, &format!("d{n}"), None, 0, false);
                s.on().add(id, "x", Some(b"x".to_vec()), 5, true);
            }
        },
        20,
    );
    assert!(
        r.0 < 50 && r.1 < 10,
        "asked {} more times, {} told: {:?}",
        r.0,
        r.1,
        (r.2, r.3)
    );
}

/// The synced folder is a link to a drive that comes a moment after this program (as at the start of the computer). Until
/// then the link leads nowhere, so the program goes by the link's own name (`run::go`). `edit`: what's done here since.
fn by_a_link(then: impl FnOnce(&Path, &Made0, &mut Engine, &Mutex<Vec<Event>>)) {
    let dir = folder("bylink");
    let real = dir.join("drive");
    fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, dir.join("files")).unwrap();
    let server = made_up(|_, _| None);
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    {
        // yesterday: `go` had where the link leads
        let mut e = engine(&dir, &server, &stop, &say);
        e.disk = Arc::new(Disk::new(&real.canonicalize().unwrap()));
        for f in ["letter.txt", "old.txt"] {
            fs::write(real.join(f), f).unwrap();
        }
        assert!(settle(&mut e));
    }
    said.lock().unwrap().clear();
    let mut e = engine(&dir, &server, &stop, &say);
    then(&real, &server, &mut e, &said);
    drop(e);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_edit_in_a_folder_behind_a_link() {
    by_a_link(|real, s, e, said| {
        fs::write(real.join("letter.txt"), "edited").unwrap();
        assert!(settle(e));
        let copies: Vec<String> = local(real).into_keys().filter(|p| is_copy(p)).collect();
        let on = s.on().files();
        assert!(
            copies.is_empty(),
            "{copies:?}\nthere {}\n{:?}",
            show(on),
            said.lock().unwrap()
        );
    });
}

#[test]
fn a_delete_online_and_an_edit_behind_a_link() {
    by_a_link(|real, s, e, said| {
        let id = s.on().find("old.txt").unwrap();
        s.on().delete(id);
        fs::write(real.join("letter.txt"), "edited").unwrap();
        assert!(settle(e));
        let is: Vec<String> = local(real).into_keys().collect();
        assert_eq!(is, ["letter.txt"], "{:?}", said.lock().unwrap());
    });
}

#[test]
fn a_new_file_behind_a_link_is_heard_of() {
    by_a_link(|real, s, e, _| {
        let w = Arc::new(crate::watch::Watch::new(&e.disk.root).unwrap());
        e.watch = Some(w.clone());
        assert!(settle(e));
        e.heard(w.wait(Duration::ZERO));
        assert!(settle(e));
        fs::write(real.join("new.txt"), "new").unwrap();
        e.heard(w.wait(Duration::from_secs(1)));
        e.pass(false, false).unwrap();
        assert!(
            s.on().find("new.txt").is_some(),
            "nobody heard of it: {:?}",
            e.dirty
        );
    });
}

// ---------------------------------------------------------------- the real `dav`, and a server that misbehaves

/// What happens to a request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Bad {
    /// It hangs up without a word
    Gone,
    /// The same, not politely
    Reset,
    /// Something else answers: its status, and "come back in so many seconds"
    Says(u16, Option<u64>),
    /// Only half of the answer gets through
    Half,
    /// A page of a hotel's Wi-Fi
    Page,
    /// Something in front doesn't wait (524), and the server is done much later. (Only when pieces are put together)
    Late,
    /// An answer without what Nextcloud says of it in its headers
    Bare,
}

type Trouble = Box<dyn Fn(bool, &str, &str) -> Option<Bad> + Send + Sync>;

/// The made-up server as a real one, by HTTP.
pub(crate) struct Front {
    on: Made0,
    ups: Mutex<BTreeMap<String, BTreeMap<String, Vec<u8>>>>,
    trouble: Trouble,
    /// What the server is still at: after so many more requests it's done
    late: Mutex<Vec<(usize, String, HashMap<String, String>)>>,
    pub(crate) log: Mutex<Vec<String>>,
}

pub(crate) fn serve(trouble: Trouble) -> (String, Arc<Front>) {
    let f = Arc::new(Front {
        on: made_up(|_, _| None),
        ups: Default::default(),
        trouble,
        late: Default::default(),
        log: Default::default(),
    });
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let f2 = f.clone();
    std::thread::spawn(move || {
        for c in l.incoming().flatten() {
            let f = f2.clone();
            std::thread::spawn(move || f.talk(c));
        }
    });
    (base, f)
}

fn url(s: &str) -> String {
    String::from_utf8(drivedeck_core::core::percent_decode(s)).unwrap()
}

fn httpdate(t: i64) -> String {
    // SAFETY: plain C calls that write into tm
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&t, &mut tm);
        tm
    };
    let m = &"JanFebMarAprMayJunJulAugSepOctNovDec"[tm.tm_mon as usize * 3..][..3];
    let (y, h, min, s) = (tm.tm_year + 1900, tm.tm_hour, tm.tm_min, tm.tm_sec);
    format!("Xxx, {:02} {m} {y} {h:02}:{min:02}:{s:02} GMT", tm.tm_mday)
}

type Answer = (u16, String, Vec<u8>);

impl Front {
    fn item(&self, href: &str, i: &Item, top: bool) -> String {
        let sum = i.hash.map(|h| {
            let h: String = h.iter().map(|b| format!("{b:02x}")).collect();
            format!("<oc:checksums><oc:checksum>SHA1:{h}</oc:checksum></oc:checksums>")
        });
        let what = match i.dir {
            true => "<d:resourcetype><d:collection/></d:resourcetype>".to_string(),
            false => format!(
                "<d:resourcetype/><d:getcontentlength>{}</d:getcontentlength>",
                i.size
            ),
        };
        let slash = if i.dir { "/" } else { "" };
        let print = if top { "<oc:data-fingerprint/>" } else { "" };
        format!(
            "<d:response><d:href>{href}{slash}</d:href><d:propstat><d:prop>{what}<d:getetag>&quot;{}&quot;</d:getetag><d:getlastmodified>{}</d:getlastmodified><oc:fileid>{}</oc:fileid><oc:id>{:08}ocx</oc:id><oc:permissions>RGDNVWCK</oc:permissions>{}{print}<nc:mount-type></nc:mount-type><nc:creation_time>{}</nc:creation_time><nc:upload_time>{}</nc:upload_time></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat><d:propstat><d:prop><nc:is-encrypted/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>",
            i.etag,
            httpdate(i.mtime),
            i.id,
            i.id,
            sum.unwrap_or_default(),
            i.made,
            i.came
        )
    }

    fn xml(all: String) -> Vec<u8> {
        format!("<?xml version=\"1.0\"?><d:multistatus xmlns:d=\"DAV:\" xmlns:oc=\"http://owncloud.org/ns\" xmlns:nc=\"http://nextcloud.org/ns\">{all}</d:multistatus>").into_bytes()
    }

    fn no(e: No) -> Answer {
        let n = match e {
            No::NotFound => 404,
            No::Changed => 412,
            No::Denied(_) => 403,
            _ => 500,
        };
        (n, String::new(), Vec::new())
    }

    fn stored(m: Made) -> Answer {
        let etag = match m.etag.is_empty() {
            true => String::new(),
            false => format!("OC-ETag: \"{}\"\r\n", m.etag),
        };
        (
            201,
            format!("OC-FileId: {:08}ocx\r\n{etag}", m.id),
            Vec::new(),
        )
    }

    fn store(
        &self,
        path: &str,
        text: Vec<u8>,
        over: Option<String>,
        h: &HashMap<String, String>,
    ) -> Answer {
        let sum = hash_of(&mut &text[..], &|| false).unwrap();
        let sum: String = sum.iter().map(|b| format!("{b:02x}")).collect();
        if h.get("oc-checksum")
            .is_some_and(|s| *s != format!("SHA1:{sum}"))
        {
            return (
                400,
                String::new(),
                b"<s:message>The computed checksum does not match</s:message>".to_vec(),
            );
        }
        let at = self.on.on();
        let _ = &at;
        drop(at);
        let r = self.on.ask("put", |s| {
            let mtime = h.get("x-oc-mtime").map_or(1, |m| m.parse().unwrap());
            let id = match (s.find(path), &over) {
                (Some(id), Some(e)) if s.things[&id].etag == *e => {
                    s.write(id, text, mtime, true);
                    id
                }
                (None, None) => {
                    let (dir, name) = s.split(path)?;
                    let id = s.add(dir, &name, Some(text), mtime, true);
                    s.things.get_mut(&id).unwrap().made =
                        h.get("x-oc-ctime").map_or(0, |m| m.parse().unwrap());
                    id
                }
                _ => return Err(No::Changed),
            };
            Ok(Made {
                id,
                etag: s.things[&id].etag.clone(),
            })
        });
        r.map_or_else(Self::no, Self::stored)
    }

    fn answer(&self, method: &str, at: &str, h: &HashMap<String, String>, body: Vec<u8>) -> Answer {
        if at.starts_with("/ocs/") {
            let caps = r#"{"ocs":{"data":{"capabilities":{"files":{"undelete":true,"forbidden_filename_characters":["\\","/"]}}}}}"#;
            return (200, String::new(), caps.into());
        }
        let quoted = |v: &String| v.trim_matches('"').to_string();
        let path = |u: &str| {
            let (_, p) = u.split_once("/remote.php/dav/files/a").unwrap();
            url(p.trim_matches('/'))
        };
        if at.contains("/dav/uploads/") {
            let (dir, name) = at.rsplit_once('/').unwrap();
            let mut ups = self.ups.lock().unwrap();
            return match method {
                "MKCOL" if ups.contains_key(at) => (405, String::new(), Vec::new()),
                "MKCOL" => {
                    ups.insert(at.into(), BTreeMap::new());
                    (201, String::new(), Vec::new())
                }
                "PROPFIND" => match ups.get(at) {
                    None => (404, String::new(), Vec::new()),
                    Some(all) => {
                        let mut i = self.on.on().item(TOP_ID);
                        let mut out = self.item(at, &i, false);
                        for (n, t) in all {
                            (i.dir, i.size) = (false, t.len() as u64);
                            out += &self.item(&format!("{at}/{n}"), &i, false);
                        }
                        (207, String::new(), Self::xml(out))
                    }
                },
                "PUT" => match ups.get_mut(dir) {
                    None => (409, String::new(), Vec::new()),
                    Some(all) => {
                        all.insert(name.into(), body);
                        (201, String::new(), Vec::new())
                    }
                },
                "DELETE" => {
                    let is = ups.remove(at).is_some();
                    (if is { 204 } else { 404 }, String::new(), Vec::new())
                }
                "MOVE" => {
                    let Some(all) = ups.get(dir).cloned() else {
                        return (404, String::new(), Vec::new());
                    };
                    let text = all.into_values().flatten().collect();
                    let to = &h["destination"];
                    let over = h.get("if").map(|v| {
                        let v = v.split_once("([\"").unwrap().1;
                        v.split_once('"').unwrap().0.to_string()
                    });
                    let to = path(to);
                    let r = self.store(&to, text, over, h);
                    if r.0 < 300 {
                        ups.remove(dir);
                    }
                    r
                }
                _ => (501, String::new(), Vec::new()),
            };
        }
        let p = path(at);
        let only = h.get("if-match").map(quoted);
        match method {
            "PROPFIND" => {
                let base = at.trim_end_matches('/');
                let r = match &h["depth"][..] {
                    "0" => self.on.look(&p).map(|i| self.item(base, &i, p.is_empty())),
                    _ => self.on.list(&p).map(|l| {
                        let kids = l.items.iter().map(|i| {
                            self.item(&format!("{base}/{}", crate::dav::enc(&i.name)), i, false)
                        });
                        kids.fold(self.item(base, &l.me, p.is_empty()), |a, b| a + &b)
                    }),
                };
                r.map_or_else(Self::no, |x| (207, String::new(), Self::xml(x)))
            }
            "GET" => {
                let from = h.get("range").map_or(0, |r| {
                    let r = r.strip_prefix("bytes=").unwrap();
                    r.trim_end_matches('-').parse().unwrap()
                });
                let mut text = Vec::new();
                match self.on.get(&p, &only.unwrap(), 0, &mut text, &|_| true) {
                    Err(e) => Self::no(e),
                    Ok(()) if from > 0 && from < text.len() => {
                        let (n, end) = (text.len(), text.len() - 1);
                        let head = format!("Content-Range: bytes {from}-{end}/{n}\r\n");
                        (206, head, text.split_off(from))
                    }
                    Ok(()) if from > 0 => (416, String::new(), Vec::new()),
                    Ok(()) => (200, String::new(), text),
                }
            }
            "PUT" => self.store(&p, body, only, h),
            "MKCOL" => match self.on.make_dir(&p) {
                Err(No::Changed) if self.on.on().find(&p).is_some() => {
                    (405, String::new(), Vec::new())
                }
                Err(No::Changed) => (409, String::new(), Vec::new()),
                r => r.map_or_else(Self::no, Self::stored),
            },
            "MOVE" => {
                let r = self
                    .on
                    .rename(&p, &path(&h["destination"]), only.as_deref());
                r.map_or_else(Self::no, |_| (201, String::new(), Vec::new()))
            }
            "DELETE" => {
                let r = self.on.delete(&p, only.as_deref());
                r.map_or_else(Self::no, |_| (204, String::new(), Vec::new()))
            }
            _ => (501, String::new(), Vec::new()),
        }
    }

    fn done_later(&self, now: bool) {
        let mut all = self.late.lock().unwrap();
        all.iter_mut().for_each(|x| x.0 -= 1);
        let due: Vec<_> = all.extract_if(.., |x| now || x.0 == 0).collect();
        drop(all);
        for (_, at, h) in due {
            let r = self.answer("MOVE", &at, &h, Vec::new());
            self.log
                .lock()
                .unwrap()
                .push(format!("## done late: {} {}", at, r.0));
        }
    }

    fn talk(&self, c: std::net::TcpStream) {
        use std::io::{BufRead, BufReader};
        let mut w = c.try_clone().unwrap();
        let mut r = BufReader::new(c);
        let hang = |w: &std::net::TcpStream, hard: bool| {
            if hard {
                let l = libc::linger {
                    l_onoff: 1,
                    l_linger: 0,
                };
                let n = size_of::<libc::linger>() as libc::socklen_t;
                use std::os::fd::AsRawFd;
                // SAFETY: the option's own type, for the call
                unsafe {
                    libc::setsockopt(
                        w.as_raw_fd(),
                        libc::SOL_SOCKET,
                        libc::SO_LINGER,
                        (&raw const l).cast(),
                        n,
                    )
                };
            } else {
                let _ = w.shutdown(std::net::Shutdown::Both);
            }
        };
        loop {
            let mut first = String::new();
            if r.read_line(&mut first).unwrap_or(0) == 0 {
                return;
            }
            let mut h = HashMap::new();
            loop {
                let mut l = String::new();
                if r.read_line(&mut l).unwrap_or(0) == 0 || l == "\r\n" {
                    break;
                }
                let (k, v) = l.trim_end().split_once(": ").unwrap();
                h.insert(k.to_lowercase(), v.to_string());
            }
            let what: Vec<&str> = first.split(' ').collect();
            let (method, at) = (what[0], what[1]);
            let bad = (self.trouble)(true, method, at);
            self.done_later(false);
            let long = h.get("content-length").map_or(0, |l| l.parse().unwrap());
            let mut body = Vec::new();
            if matches!(bad, Some(Bad::Gone | Bad::Reset)) {
                let _ = r.by_ref().take(long / 2).read_to_end(&mut body);
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("{method} {} {bad:?}!", url(at)));
                hang(&w, bad == Some(Bad::Reset));
                return;
            }
            let _ = r.by_ref().take(long).read_to_end(&mut body);
            if (body.len() as u64) < long {
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("{method} {} came in part", url(at)));
                return;
            }
            if bad == Some(Bad::Late) && method == "MOVE" && at.contains("/uploads/") {
                let n = 1 + body.len() + self.log.lock().unwrap().len() % 9;
                self.late
                    .lock()
                    .unwrap()
                    .push((n, at.to_string(), h.clone()));
            }
            let (mut a, bad) = match bad {
                Some(Bad::Late) => ((524, String::new(), Vec::new()), Some(Bad::Late)),
                Some(b) => ((500, String::new(), Vec::new()), Some(b)),
                None => (
                    self.answer(method, at, &h, body),
                    (self.trouble)(false, method, at),
                ),
            };
            self.log
                .lock()
                .unwrap()
                .push(format!("{method} {} {} {bad:?}", url(at), a.0));
            match bad {
                Some(Bad::Gone | Bad::Reset) => return hang(&w, bad == Some(Bad::Reset)),
                Some(Bad::Says(n, wait)) => {
                    let wait = wait.map_or(String::new(), |s| format!("Retry-After: {s}\r\n"));
                    a = (n, wait, Vec::new());
                }
                Some(Bad::Page) => {
                    a = (
                        200,
                        String::new(),
                        b"<html>Sign in to the Wi-Fi</html>".to_vec(),
                    )
                }
                Some(Bad::Bare) => a.1 = String::new(),
                _ => {}
            }
            let long = match a.0 {
                204 => String::new(),
                _ => format!("Content-Length: {}\r\n", a.2.len()),
            };
            let date = httpdate(crate::engine::now());
            let head = format!("HTTP/1.1 {} X\r\nDate: {date}\r\n{long}{}\r\n", a.0, a.1);
            let mut all = head.into_bytes();
            all.extend(a.2);
            if bad == Some(Bad::Half) {
                all.truncate(all.len() * 2 / 3);
                let _ = w.write_all(&all);
                return hang(&w, false);
            }
            if w.write_all(&all).is_err() {
                return;
            }
        }
    }
}

fn plain() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .allow_non_standard_methods(true)
        .build()
        .into()
}

/// People on both sides, the real `dav`, and all kinds of trouble on the way. In the end nothing is lost, both sides are the
/// same, and it's quiet.
fn by_http(seed: u64) {
    let dir = folder("http");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let log = Log::default();
    let mut p = People {
        dice: Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        root: root.clone(),
        dear: HashSet::new(),
        moved: Vec::new(),
        old: HashSet::new(),
        cut: Vec::new(),
        was: HashMap::new(),
        n: 0,
        online: false,
        between: false,
        by: HashMap::new(),
        log: log.clone(),
        names: names(7),
    };
    let often = Arc::new(AtomicUsize::new(0));
    let (o2, dice) = (often.clone(), Mutex::new(Dice(seed.wrapping_mul(77) | 1)));
    let late = std::env::var("DD_LATE").is_ok();
    let (base, f) = serve(Box::new(move |before, method, at| {
        let often = o2.load(Ordering::Relaxed);
        if late && often > 0 && before && method == "MOVE" && at.contains("/uploads/") {
            let mut d = dice.lock().unwrap();
            return (d.roll(3) == 0).then_some(Bad::Late);
        }
        let mut d = dice.lock().unwrap();
        if often == 0 || d.roll(often) != 0 {
            return None;
        }
        Some(match d.roll(12) {
            0 | 1 => Bad::Gone,
            2 | 3 => Bad::Reset,
            4 => Bad::Says(503, Some(5)),
            5 => Bad::Says([502, 504, 524][d.roll(3)], None),
            6 => Bad::Says(500, None),
            7 if before => Bad::Says(423, None),
            8 if before => Bad::Says(429, Some(5)),
            9 if !before => Bad::Half,
            10 => Bad::Page,
            11 if !before && method == "PUT" => Bad::Bare,
            _ => Bad::Gone,
        })
    }));
    let mut d = crate::dav::Dav::new(plain(), &base, "a", "b", "a");
    // (most go in two or three pieces)
    d.piece = if seed.is_multiple_of(3) { 1 << 20 } else { 5 };
    let stop = AtomicBool::new(false);
    let l2 = log.clone();
    let f2 = f.clone();
    let say = move |e: Event| {
        l2.lock().unwrap().append(&mut f2.log.lock().unwrap());
        l2.lock().unwrap().push(format!("{e:?}"));
    };
    let tell = |why: &str| {
        let mut l = log.lock().unwrap();
        l.append(&mut f.log.lock().unwrap());
        if let Ok(d) = std::env::var("DD_LOGS") {
            fs::write(format!("{d}/{seed}"), l.join("\n")).unwrap();
        }
        format!(
            "seed {seed}: {why}\nhere  {}\nthere {}",
            show(local(&root)),
            show(f.on.on().files())
        )
    };
    for _ in 0..2 + p.dice.roll(4) {
        (0..p.dice.roll(8)).for_each(|_| p.here());
        (0..p.dice.roll(8)).for_each(|_| p.there(&mut f.on.on()));
        p.log("here", local(&root));
        p.log("there", f.on.on().files());
        often.store(4 + p.dice.roll(30), Ordering::Relaxed);
        let mut e = engine(&dir, &d, &stop, &say);
        for _ in 0..3 {
            let r = e.pass(true, false);
            let mut l = log.lock().unwrap();
            l.append(&mut f.log.lock().unwrap());
            l.push(format!("-- {r:?}"));
            drop(l);
            if p.dice.roll(2) == 0 {
                e.waits.all_now();
            }
        }
        often.store(0, Ordering::Relaxed);
    }
    f.done_later(true);
    let mut e = engine(&dir, &d, &stop, &say);
    log.lock().unwrap().push("-- all is well".into());
    assert!(settle(&mut e), "{}", tell("no rest"));
    f.log.lock().unwrap().clear();
    for _ in 0..3 {
        e.pass(false, false).unwrap();
    }
    let n = f.log.lock().unwrap().len();
    assert!(n <= 15, "{}", tell(&format!("{n} questions at rest")));
    if std::env::var("DD_LOGS").is_ok() {
        tell("");
    }
    let mut here = local(&root);
    let there = f.on.on().files();
    let trash = f.on.on().trash.clone();
    let seen: HashSet<Vec<u8>> = here
        .values()
        .chain(there.values())
        .flatten()
        .cloned()
        .collect();
    for t in &p.dear {
        assert!(
            seen.contains(t) || trash.contains(t),
            "{}",
            tell(&format!("lost {:?}", String::from_utf8_lossy(t)))
        );
    }
    here.retain(|p, _| !is_copy(p));
    let mut names = HashSet::new();
    let twins = here.keys().any(|h| !names.insert(nfc(h)));
    let here: BTreeMap<String, _> = here.into_iter().map(|(p, t)| (nfc(&p), t)).collect();
    let copies = local(&root).keys().any(|p| is_copy(p));
    if !twins && !copies {
        assert!(here == there, "{}", tell("not the same"));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn fuzz_the_real_dav() {
    let (a, b) = how_many(150);
    let next = std::sync::atomic::AtomicU64::new(a);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                loop {
                    let seed = next.fetch_add(1, Ordering::Relaxed);
                    if seed >= b {
                        return;
                    }
                    by_http(seed);
                }
            });
        }
    });
}

/// A film goes up in pieces, and the server puts them together for longer than something in front of it waits (524). The
/// next pass asks whether it's there: not yet. Then the film is read, twice, which takes minutes. Meanwhile the server gets
/// done. How much of the film is sent once more?
fn done_while_its_read(new: bool) {
    let dir = folder("film");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    // 0: nothing special. 1: the next one that's put together takes long. 2: it's at it
    let state = Arc::new(AtomicUsize::new(0));
    let front: Arc<Mutex<Option<Arc<Front>>>> = Arc::default();
    let (s2, f2) = (state.clone(), front.clone());
    let kept: Mutex<Option<(String, Vec<u8>, i64)>> = Mutex::new(None);
    let (base, f) = serve(Box::new(move |before, method, at| {
        let up = at.contains("/dav/uploads/");
        let f = f2.lock().unwrap().clone()?;
        if before && method == "MOVE" && up && s2.load(Ordering::Relaxed) == 1 {
            s2.store(2, Ordering::Relaxed);
            let dir = at.rsplit_once('/').unwrap().0.to_string();
            let text = f.ups.lock().unwrap()[&dir]
                .clone()
                .into_values()
                .flatten()
                .collect();
            *kept.lock().unwrap() = Some((dir, text, crate::engine::now()));
            return Some(Bad::Says(524, None));
        }
        // (as soon as the second pass has read the file, it's done)
        if before && method == "PROPFIND" && up && s2.load(Ordering::Relaxed) == 2 {
            s2.store(0, Ordering::Relaxed);
            let (dir, text, _) = kept.lock().unwrap().take().unwrap();
            f.ups.lock().unwrap().remove(&dir);
            let mut s = f.on.on();
            match s.find("film") {
                Some(id) => s.write(id, text, 1_600_000_000, true),
                None => drop(s.add(TOP_ID, "film", Some(text), 1_600_000_000, true)),
            }
        }
        None
    }));
    *front.lock().unwrap() = Some(f.clone());
    let mut d = crate::dav::Dav::new(plain(), &base, "a", "b", "a");
    d.piece = 10;
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &d, &stop, &say);
    if !new {
        fs::write(root.join("film"), "first").unwrap();
    }
    assert!(settle(&mut e));
    fs::write(root.join("film"), "a film of 95 letters ".repeat(5)).unwrap();
    e.dirty = None;
    state.store(1, Ordering::Relaxed);
    let _ = e.pass(false, false);
    assert_eq!(state.load(Ordering::Relaxed), 2);
    f.log.lock().unwrap().clear();
    e.waits.all_now();
    e.dirty = None;
    let _ = e.pass(false, false);
    assert_eq!(state.load(Ordering::Relaxed), 0);
    let log = f.log.lock().unwrap().clone();
    let puts = log.iter().filter(|l| l.starts_with("PUT")).count();
    assert!(settle(&mut e));
    let is: Vec<String> = local(&root).into_keys().collect();
    assert_eq!((is.len(), f.on.on().files().len()), (1, 1));
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(puts, 0, "pieces sent for nothing\n{}", log.join("\n"));
}

#[test]
fn a_new_film_thats_done_while_its_read() {
    done_while_its_read(true);
}

#[test]
fn an_edited_film_thats_done_while_its_read() {
    done_while_its_read(false);
}

/// Most of a big film is online in pieces from yesterday. How long will the rest take to go up?
#[test]
fn how_long_the_rest_of_a_big_one_takes_to_go_up() {
    let dir = folder("rest");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let broken = Arc::new(AtomicBool::new(true));
    let b2 = broken.clone();
    let (base, _f) = serve(Box::new(move |before, method, at| {
        let is = before
            && method == "PUT"
            && at.ends_with("/00011")
            && b2.swap(false, Ordering::Relaxed);
        is.then_some(Bad::Says(500, None))
    }));
    let mut d = crate::dav::Dav::new(plain(), &base, "a", "b", "a");
    d.piece = 2 << 20;
    fs::write(root.join("film"), vec![7; 24 << 20]).unwrap();
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| {
        if let Event::Progress { percent, left, .. } = e {
            said.lock()
                .unwrap()
                .push((Instant::now(), percent, left.unwrap()));
        }
    };
    {
        let mut e = engine(&dir, &d, &stop, &say);
        let _ = e.pass(false, false);
        assert!(!broken.load(Ordering::Relaxed));
    }
    said.lock().unwrap().clear();
    d.speed = crate::dav::Speed::new(400 << 10);
    let mut e = engine(&dir, &d, &stop, &say);
    e.pass(false, false).unwrap();
    let end = Instant::now();
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    let said = said.lock().unwrap();
    let all: Vec<String> = said
        .iter()
        .map(|(at, p, left)| {
            format!(
                "at {p}%: said {left} s, took {:.1} s",
                (end - *at).as_secs_f64()
            )
        })
        .collect();
    assert!(
        said.iter()
            .all(|(at, _, left)| (*left as f64 + 1.5) * 2.0 >= (end - *at).as_secs_f64()),
        "{all:#?}"
    );
}

/// Files with nothing in them, both ways and back.
#[test]
fn nothing_in_them() {
    let dir = folder("empty");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let (base, f) = serve(Box::new(|_, _, _| None));
    let d = crate::dav::Dav::new(plain(), &base, "a", "b", "a");
    let (stop, said) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let say = |e: Event| said.lock().unwrap().push(e);
    let mut e = engine(&dir, &d, &stop, &say);
    fs::write(root.join("a"), "").unwrap();
    f.on.on().add(TOP_ID, "b", Some(Vec::new()), 5, true);
    f.on.on().add(TOP_ID, "c", Some(Vec::new()), 5, false);
    assert!(settle(&mut e));
    fs::write(root.join("a"), "1").unwrap();
    fs::write(root.join("b"), "2").unwrap();
    e.dirty = None;
    assert!(settle(&mut e));
    fs::write(root.join("a"), "").unwrap();
    let b = f.on.on().find("b").unwrap();
    f.on.on().write(b, Vec::new(), 9, false);
    e.dirty = None;
    assert!(settle(&mut e));
    assert_eq!(local(&root), f.on.on().files());
    assert_eq!(show(local(&root)), "a=  b=  c=");
    fs::remove_dir_all(dir).unwrap();
}

/// The program as it runs (`run`: see `run::stay`), with the real watch, the real `dav`, a server that misbehaves for a
/// while, and people on both sides. Then nobody does anything any more: soon both sides are the same.
pub(crate) fn it_runs(
    seed: u64,
    stop: &'static AtomicBool,
    run: &(dyn Fn(&mut Engine, &Path) + Sync),
    wait: &std::sync::Barrier,
) -> Result<(), String> {
    let dir = folder("runs");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let log = Log::default();
    let mut p = People {
        dice: Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        root: root.clone(),
        dear: HashSet::new(),
        moved: Vec::new(),
        old: HashSet::new(),
        cut: Vec::new(),
        was: HashMap::new(),
        n: 0,
        online: false,
        between: false,
        by: HashMap::new(),
        log: log.clone(),
        names: names(6),
    };
    let often = Arc::new(AtomicUsize::new(0));
    let (o2, dice) = (often.clone(), Mutex::new(Dice(seed.wrapping_mul(77) | 1)));
    let (base, f) = serve(Box::new(move |before, _, _| {
        let often = o2.load(Ordering::Relaxed);
        let mut d = dice.lock().unwrap();
        if often == 0 || d.roll(often) != 0 {
            return None;
        }
        Some(match d.roll(9) {
            0 | 1 => Bad::Gone,
            2 | 3 => Bad::Reset,
            4 => Bad::Says(503, Some(5)),
            5 => Bad::Says(504, None),
            6 => Bad::Says(500, None),
            7 if before => Bad::Says(423, None),
            8 if before => Bad::Says(401, None),
            _ => Bad::Half,
        })
    }));
    let mut d = crate::dav::Dav::new(plain(), &base, "a", "b", "a");
    d.piece = if seed.is_multiple_of(3) { 1 << 20 } else { 5 };
    let l2 = log.clone();
    let begin = Instant::now();
    let say = move |e: Event| {
        l2.lock()
            .unwrap()
            .push(format!("{:.1} {e:?}", begin.elapsed().as_secs_f64()));
    };
    let mut out = Ok(());
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(Ordering::Relaxed) {
                let mut e = engine(&dir, &d, stop, &say);
                if std::env::var("DD_SIMPLE").is_ok() {
                    Arc::get_mut(&mut e.disk).unwrap().steady = false;
                }
                run(&mut e, &root);
                // (as for a 401)
                if !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        });
        if !seed.is_multiple_of(4) {
            often.store(8 + p.dice.roll(60), Ordering::Relaxed);
        }
        while begin.elapsed() < Duration::from_secs(75) {
            match p.dice.roll(3) {
                0 => p.there(&mut f.on.on()),
                _ => p.here(),
            }
            let ms = [5, 30, 300, 1500, 4000][p.dice.roll(5)];
            std::thread::sleep(Duration::from_millis(ms));
        }
        often.store(0, Ordering::Relaxed);
        let quiet = Instant::now();
        let same = || {
            let mut here = local(&root);
            here.retain(|p, _| !is_copy(p) && !p.contains(".~dd-"));
            here == f.on.on().files()
        };
        let mut since: Option<Instant> = None;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            match same() {
                true if since.get_or_insert_with(Instant::now).elapsed().as_secs() > 5 => break,
                true => {}
                false => since = None,
            }
            if quiet.elapsed() > Duration::from_secs(400) {
                out = Err("not the same after all that time".to_string());
                break;
            }
        }
        println!("{seed}: {} s, {} texts", quiet.elapsed().as_secs(), p.n);
        // (at rest)
        f.log.lock().unwrap().clear();
        std::thread::sleep(Duration::from_secs(65));
        let n = f.log.lock().unwrap().len();
        if out.is_ok() && n > 16 {
            out = Err(format!("{n} questions in a minute at rest"));
        }
        wait.wait();
        stop.store(true, Ordering::Relaxed);
    });
    let there = f.on.on().files();
    let trash = f.on.on().trash.clone();
    let mut seen: HashSet<Vec<u8>> = local(&root).into_values().flatten().collect();
    seen.extend(there.values().flatten().cloned());
    seen.extend(trash);
    if let Some(t) = p.dear.iter().find(|t| !seen.contains(*t)) {
        out = Err(format!("lost {:?}", String::from_utf8_lossy(t)));
    }
    if out.is_err() || std::env::var("DD_LOGS").is_ok() {
        let d = std::env::var("DD_LOGS").unwrap_or("/dev/shm".into());
        fs::write(format!("{d}/dd-run-{seed}"), log.lock().unwrap().join("\n")).unwrap();
    }
    let what = format!("here  {}\nthere {}", show(local(&root)), show(there));
    fs::remove_dir_all(dir).unwrap();
    out.map_err(|e| format!("seed {seed}: {e}\n{what}"))
}

pub(crate) fn names_on(f: &Front) -> String {
    let all: Vec<String> = f.on.on().files().into_keys().collect();
    all.join(" ")
}

/// How often any of these files is opened from now on, until it's asked.
struct Opened(i32);
impl Opened {
    fn of(root: &Path) -> Self {
        let c = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        // SAFETY: a valid C string for the call
        unsafe {
            let fd = libc::inotify_init1(libc::IN_NONBLOCK);
            assert!(libc::inotify_add_watch(fd, c.as_ptr(), libc::IN_OPEN) >= 0);
            Opened(fd)
        }
    }
    fn files(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 1 << 20];
        // SAFETY: the buffer is ours and as long as said
        let n = unsafe { libc::read(self.0, buf.as_mut_ptr().cast(), buf.len()) };
        let (n, mut at) = (n.max(0) as usize, 0);
        while at < n {
            let num = |o: usize| u32::from_ne_bytes(buf[at + o..at + o + 4].try_into().unwrap());
            let (mask, long) = (num(4), num(12) as usize);
            let name = String::from_utf8_lossy(&buf[at + 16..at + 16 + long]);
            let name = name.trim_end_matches('\0').to_string();
            if mask & libc::IN_ISDIR == 0 && !name.is_empty() && !name.starts_with(".~dd-") {
                out.push(name);
            }
            at += 16 + long;
        }
        out
    }
}

/// An external drive (NTFS, exFAT), or a network one. Forty films come from the server, and forty go there. Once all is the
/// same nobody touches any of them. How many are read all over again?
fn read_again(steady: bool, up: bool) -> usize {
    let dir = folder("again");
    let root = dir.join("files");
    fs::create_dir(&root).unwrap();
    let (server, stop) = (made_up(|_, _| None), AtomicBool::new(false));
    let say = |_: Event| {};
    let mut e = engine(&dir, &server, &stop, &say);
    Arc::get_mut(&mut e.disk).unwrap().steady = steady;
    let w = Arc::new(crate::watch::Watch::new(&root).unwrap());
    e.watch = Some(w.clone());
    e.pass(false, false).unwrap();
    for n in 0..40 {
        let (name, text) = (format!("film{n}"), format!("{n}").into_bytes());
        match up {
            true => fs::write(root.join(name), text).unwrap(),
            false => drop(
                server
                    .on()
                    .add(TOP_ID, &name, Some(text), 1_600_000_000, true),
            ),
        }
    }
    // (as `run::stay` does it)
    e.heard(w.wait(Duration::ZERO));
    e.pass(false, false).unwrap();
    assert_eq!(local(&root).into_values().flatten().count(), 40);
    assert_eq!(server.on().files().len(), 40);
    let opened = Opened::of(&root);
    for _ in 0..4 {
        e.heard(w.wait(Duration::ZERO));
        e.pass(false, false).unwrap();
    }
    let n = opened.files().len();
    drop(e);
    fs::remove_dir_all(dir).unwrap();
    n
}

#[test]
fn what_came_isnt_read_again_on_a_simple_drive() {
    assert_eq!(read_again(false, false), 0, "of 40 that came");
    // (the other kind of drive can't be made up on one that has no lasting numbers)
    if std::env::var("DD_ON").is_err() {
        assert_eq!(read_again(true, false), 0);
    }
}

#[test]
fn what_went_up_isnt_read_again_on_a_simple_drive() {
    assert_eq!(read_again(true, true), 0);
    assert_eq!(read_again(false, true), 0, "of 40 that went up");
}
