//! What DriveDeck Photos needs of Microsoft Graph for photos that aren't on this computer: lists,
//! small pictures, whole files. Deleting goes into OneDrive's recycle
//! bin, and a file that's written over keeps its earlier version there.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport,
};

use serde_json::Value;

use crate::graph::{self, Token};

/// Why Microsoft didn't give it.
#[derive(Debug, Clone, PartialEq)]
pub struct No {
    /// The reply's number; 0: there was no reply (no network).
    pub status: u16,
    /// Asked to wait this long first.
    pub wait: Option<Duration>,
    /// For the user.
    pub words: String,
}

impl No {
    fn unreachable() -> Self {
        No {
            status: 0,
            wait: None,
            words: crate::tr!(
                "Couldn't reach Microsoft. Check your internet connection and try again."
            ),
        }
    }
}

type Got<T> = Result<T, No>;

/// Ends a connection on which nothing comes or goes any more for this long: a network that just
/// disappears says nothing, and the wait would never end.
#[derive(Debug)]
pub(crate) struct Silence(pub(crate) Duration);

#[derive(Debug)]
pub(crate) struct Heard<T> {
    inner: T,
    most: Duration,
}

impl<In: Transport> Connector<In> for Silence {
    type Out = Heard<In>;

    fn connect(
        &self,
        _: &ConnectionDetails,
        chained: Option<In>,
    ) -> Result<Option<Heard<In>>, ureq::Error> {
        Ok(chained.map(|inner| Heard {
            inner,
            most: self.0,
        }))
    }
}

thread_local! {
    /// What this thread asks before it gives up on an answer that doesn't come: see `patient`
    static STILL: std::cell::Cell<Option<*const dyn Fn() -> bool>> = const { std::cell::Cell::new(None) };
}

/// For something that a server may be at for long before it answers, like putting a file of many gigabytes together. While
/// nothing comes, `still` is asked again and again whether it's worth waiting.
pub fn patient<R>(still: &dyn Fn() -> bool, what: impl FnOnce() -> R) -> R {
    struct Over;
    impl Drop for Over {
        fn drop(&mut self) {
            STILL.set(None);
        }
    }
    // SAFETY: only its lifetime is left off. It's gone from there before this function ends, whichever way it does
    let still: *const (dyn Fn() -> bool + 'static) = unsafe { std::mem::transmute(still) };
    STILL.set(Some(still));
    let _over = Over;
    what()
}

/// (what it asks may itself wait for an answer: not with the same patience)
fn worth_waiting() -> bool {
    let Some(still) = STILL.take() else {
        return false;
    };
    // SAFETY: as long as it's there, `patient` is running, and holds on to it
    let is = unsafe { (*still)() };
    STILL.set(Some(still));
    is
}

impl<T> Heard<T> {
    fn at_most(&self, t: NextTimeout) -> NextTimeout {
        if *t.after <= self.most {
            return t;
        }
        NextTimeout {
            after: self.most.into(),
            ..t
        }
    }
}

impl<T: Transport> Transport for Heard<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }
    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let t = self.at_most(timeout);
        self.inner.transmit_output(amount, t)
    }
    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let begin = std::time::Instant::now();
        loop {
            let t = self.at_most(timeout);
            let r = self.inner.await_input(t);
            let none = matches!(r, Err(ureq::Error::Timeout(_)));
            if !none || begin.elapsed() >= *timeout.after || !worth_waiting() {
                return r;
            }
        }
    }
    fn is_open(&mut self) -> bool {
        self.inner.is_open()
    }
    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

/// (whole videos take longer than any one time limit: only a silence ends these)
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        // (its own tests don't wait a minute)
        new_agent(Duration::from_secs(if cfg!(test) { 1 } else { 60 }))
    })
}

fn new_agent(silence: Duration) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .http_status_as_error(false)
        .max_idle_connections(64)
        .max_idle_connections_per_host(40)
        .build();
    let connector = DefaultConnector::new().chain(Silence(silence));
    ureq::Agent::with_parts(config, connector, DefaultResolver::default())
}

/// `https://…/me/drive`, or the library's own.
pub fn drive(tok: &Token, drive_id: Option<&str>) -> String {
    graph::drive_base(tok, drive_id)
}

/// An id as part of an address.
pub fn part(id: &str) -> String {
    graph::enc(id)
}

enum How<'a> {
    Get,
    Delete,
    Post(Value),
    Patch(Value),
    /// The second: only when it's still that version.
    Put(&'a [u8], Option<&'a str>),
}

fn call(tok: &Token, url: &str) -> Got<ureq::http::Response<ureq::Body>> {
    send(tok, url, How::Get)
}

/// Puts a file in OneDrive's recycle bin.
pub fn delete(tok: &Token, item: &str) -> Got<()> {
    send(tok, item, How::Delete).map(|_| ())
}

/// Gets a file back out of the recycle bin (Microsoft only does that in personal accounts), and
/// says what it is now.
pub fn restore(tok: &Token, item: &str) -> Got<Value> {
    post(tok, &format!("{item}/restore"), serde_json::json!({}))
}

fn said(mut r: ureq::http::Response<ureq::Body>) -> Got<Value> {
    r.body_mut()
        .with_config()
        .limit(64 << 20)
        .read_json()
        .map_err(|_| No::unreachable())
}

pub fn post(tok: &Token, url: &str, what: Value) -> Got<Value> {
    said(send(tok, url, How::Post(what))?)
}

/// Changes what's said here of a file (its name, folder, times), and says what it is now.
pub fn patch(tok: &Token, item: &str, what: Value) -> Got<Value> {
    said(send(tok, item, How::Patch(what))?)
}

/// Writes a file's content, and says what it is now.
pub fn put(tok: &Token, url: &str, bytes: &[u8]) -> Got<Value> {
    said(send(tok, url, How::Put(bytes, None))?)
}

/// The same, but only over the version with this eTag: 412 when it's another one by now.
pub fn put_over(tok: &Token, url: &str, bytes: &[u8], etag: Option<&str>) -> Got<Value> {
    said(send(tok, url, How::Put(bytes, etag))?)
}

fn send(tok: &Token, url: &str, how: How) -> Got<ureq::http::Response<ureq::Body>> {
    // (the sign-in goes along: only ever to Microsoft Graph. A redirect to where the file is kept
    // doesn't take it along)
    if !graph::is_graph(url, &tok.graph) {
        return Err(No {
            status: 400,
            wait: None,
            words: crate::tr!("Microsoft sent an unexpected reply. Try again later."),
        });
    }
    let (url, key) = (graph::at(url), format!("Bearer {}", tok.access));
    let resp = match how {
        How::Get => agent().get(url).header("Authorization", &key).call(),
        How::Delete => agent().delete(url).header("Authorization", &key).call(),
        How::Post(v) => agent().post(url).header("Authorization", &key).send_json(v),
        How::Patch(v) => agent()
            .patch(url)
            .header("Authorization", &key)
            .send_json(v),
        How::Put(b, over) => {
            let mut r = agent()
                .put(url)
                .header("Authorization", &key)
                .header("Content-Type", "application/octet-stream");
            if let Some(tag) = over {
                r = r.header("If-Match", tag);
            }
            r.send(b)
        }
    }
    .map_err(|_| No::unreachable())?;
    let status = resp.status().as_u16();
    if status < 400 {
        return Ok(resp);
    }
    let wait = resp
        .headers()
        .get("retry-after")
        .and_then(|v| v.to_str().ok()?.trim().parse().ok())
        .map(|s: u64| Duration::from_secs(s.min(600)));
    Err(No {
        status,
        wait,
        words: graph::request_problem(status),
    })
}

pub fn json(tok: &Token, url: &str) -> Got<Value> {
    call(tok, url)?
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_json()
        .map_err(|_| No::unreachable())
}

/// Asks for up to 20 things at once; each one's number and reply, in the same order.
pub fn batch(tok: &Token, urls: &[String]) -> Got<Vec<(u16, Value)>> {
    let requests: Vec<Value> = urls
        .iter()
        .enumerate()
        .map(|(n, u)| {
            let u = u.strip_prefix(&tok.graph).unwrap_or(u);
            serde_json::json!({"id": n.to_string(), "method": "GET", "url": u})
        })
        .collect();
    let url = format!("{}/$batch", tok.graph);
    let mut v = post(tok, &url, serde_json::json!({"requests": requests}))?;
    let mut out = vec![(0, Value::Null); urls.len()];
    for r in v["responses"].as_array_mut().into_iter().flatten() {
        let n = r["id"].as_str().and_then(|n| n.parse::<usize>().ok());
        if let Some(o) = n.and_then(|n| out.get_mut(n)) {
            *o = (r["status"].as_u64().unwrap_or(0) as u16, r["body"].take());
        }
    }
    Ok(out)
}

/// Only to Microsoft's own storage, or a test's.
fn is_storage(url: &str) -> bool {
    url.starts_with("https://")
        || cfg!(any(test, feature = "test-driver")) && url.starts_with("http://127.0.0.1:")
}

/// How much of a file goes in one piece (Microsoft wants a multiple of 320 KiB).
const PIECE: u64 = 32 * 320 * 1024;

/// The file an upload made, when only the answer to its last piece was lost. A name that was taken
/// got a number, so the first few of those are looked at too. `old`: what was in the folder before (their
/// ids), as the very same photo may have been there. A problem isn't "no": it may be there.
pub fn made_there(
    tok: &Token,
    url: &str,
    about: &Value,
    size: u64,
    old: &HashSet<String>,
) -> Got<Option<Value>> {
    let Some(at) = url.strip_suffix(":/createUploadSession") else {
        return Ok(None);
    };
    let (stem, ext) = match at.rsplit_once('.') {
        Some((a, b)) if !b.contains('/') => (a, format!(".{b}")),
        _ => (at, String::new()),
    };
    let time = |v: &Value| {
        let t = v["fileSystemInfo"]["lastModifiedDateTime"].as_str()?;
        // (to the second: fractions aren't kept the same)
        Some(t.trim_end_matches('Z').split('.').next()?.to_string())
    };
    for n in 0..10 {
        let one = match n {
            0 => at.to_string(),
            n => format!("{stem}%20{n}{ext}"),
        };
        let v = match json(tok, &one) {
            Err(e) if e.status == 404 => return Ok(None),
            v => v?,
        };
        if v["id"].as_str().is_some_and(|i| old.contains(i)) {
            continue;
        }
        if v["size"].as_u64() == Some(size) && time(&v).is_some() && time(&v) == time(about) {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

/// Uploads a file in pieces, so a big one goes on where it was after the network was away. `url`:
/// where the upload is asked for; `about`: what's said of the new file. `far` hears how many bytes
/// are there, and says whether to go on: None when it didn't. `old`: as for `made_there`. Nothing is there until all of it is.
pub fn upload(
    tok: &Token,
    url: &str,
    about: Value,
    file: &Path,
    old: &HashSet<String>,
    far: &mut dyn FnMut(u64) -> bool,
) -> Got<Option<Value>> {
    use std::io::Seek;
    let odd = || No {
        status: 400,
        wait: None,
        words: crate::tr!("Microsoft sent an unexpected reply. Try again later."),
    };
    let unread = |e: std::io::Error| No {
        status: 1,
        wait: None,
        words: e.to_string(),
    };
    let mut from = std::fs::File::open(file).map_err(unread)?;
    let was = from.metadata().map_err(unread)?;
    let size = was.len();
    if size == 0 {
        return Err(No {
            status: 1,
            wait: None,
            words: crate::tr!("The file is empty."),
        });
    }
    let made = post(tok, url, serde_json::json!({ "item": &about }))?;
    // (this address is the permission: the sign-in stays here)
    let to = made["uploadUrl"].as_str().ok_or_else(odd)?.to_string();
    if !is_storage(&to) {
        return Err(odd());
    }
    let (mut at, mut tries) = (0, 0);
    // (all of it went, but nothing was heard back)
    let mut all_sent = false;
    loop {
        if !far(at) {
            let _ = agent().delete(&to).call();
            return Ok(None);
        }
        let mut piece = vec![0; PIECE.min(size - at) as usize];
        from.seek(std::io::SeekFrom::Start(at))
            .and_then(|_| from.read_exact(&mut piece))
            .map_err(|e| {
                let _ = agent().delete(&to).call();
                unread(e)
            })?;
        // (written to meanwhile: what's online would be half the old one and half the new)
        let same = |now: std::fs::Metadata| {
            now.len() == size && now.modified().ok() == was.modified().ok()
        };
        if !from.metadata().is_ok_and(same) {
            let _ = agent().delete(&to).call();
            return Err(No {
                status: 1,
                wait: None,
                words: crate::tr!("The file changed meanwhile. Try again."),
            });
        }
        let last = at + piece.len() as u64 - 1;
        let said = agent()
            .put(&to)
            .header("Content-Range", format!("bytes {at}-{last}/{size}"))
            .send(&piece[..]);
        let mut said = said.ok();
        let mut status = said.as_ref().map_or(0, |r| r.status().as_u16());
        if let (200 | 201, Some(r)) = (status, &mut said) {
            if let Ok(v) = r.body_mut().read_json() {
                far(size);
                return Ok(Some(v));
            }
            // (cut off in the middle of the answer: as if there was none)
            (status, said) = (0, None);
        }
        match (status, said) {
            (202, _) => {
                (at, tries) = (last + 1, 0);
                if at >= size {
                    return Err(odd());
                }
            }
            (0 | 408 | 409 | 416 | 429 | 500.., said) if tries < 8 => {
                tries += 1;
                let wait =
                    said.and_then(|r| r.headers().get("retry-after")?.to_str().ok()?.parse().ok());
                let wait = wait.unwrap_or(1u64 << tries.min(5)).min(120);
                for _ in 0..wait * 2 {
                    if !far(at) {
                        let _ = agent().delete(&to).call();
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                // (which part they have: it may have come through although the answer didn't)
                all_sent |= last + 1 == size;
                let there = agent().get(&to).call();
                if all_sent
                    && there.as_ref().is_ok_and(|r| r.status().as_u16() == 404)
                    && let Ok(Some(v)) = made_there(tok, url, &about, size, old)
                {
                    far(size);
                    return Ok(Some(v));
                }
                if let Ok(mut r) = there
                    && let Ok(v) = r.body_mut().read_json::<Value>()
                    && let Some(n) = v["nextExpectedRanges"][0]
                        .as_str()
                        .and_then(|r| r.split('-').next()?.parse::<u64>().ok())
                        .filter(|n| *n < size)
                {
                    at = n;
                }
            }
            (0, _) => return Err(No::unreachable()),
            (404, _) if all_sent => match made_there(tok, url, &about, size, old) {
                Ok(Some(v)) => {
                    far(size);
                    return Ok(Some(v));
                }
                Err(e) if tries < 8 && (matches!(e.status, 0 | 429) || e.status >= 500) => {
                    tries += 1;
                    for _ in 0..e.wait.map_or(1 << tries.min(5), |w| w.as_secs().min(120)) * 2 {
                        if !far(at) {
                            return Ok(None);
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
                Err(e) => return Err(e),
                Ok(None) => {
                    return Err(No {
                        status: 404,
                        wait: None,
                        words: graph::request_problem(404),
                    });
                }
            },
            _ => {
                let _ = agent().delete(&to).call();
                return Err(No {
                    status,
                    wait: None,
                    words: graph::request_problem(status),
                });
            }
        }
    }
}

/// A small file from an address Microsoft gave for it, which works without the sign-in: that isn't
/// sent along.
pub fn open_bytes(url: &str, most: u64) -> Got<Vec<u8>> {
    if !is_storage(url) {
        return Err(No::unreachable());
    }
    let mut r = agent().get(url).call().map_err(|_| No::unreachable())?;
    let status = r.status().as_u16();
    if status >= 400 {
        return Err(No {
            status,
            wait: None,
            words: graph::request_problem(status),
        });
    }
    r.body_mut()
        .with_config()
        .limit(most)
        .read_to_vec()
        .map_err(|_| No::unreachable())
}

/// A small file (a preview): never more than `most` bytes.
pub fn bytes(tok: &Token, url: &str, most: u64) -> Got<Vec<u8>> {
    call(tok, url)?
        .body_mut()
        .with_config()
        .limit(most)
        .read_to_vec()
        .map_err(|_| No::unreachable())
}

/// A whole file, into `dest` (a new file). `far` hears how many bytes came; false stops it, and
/// that is Ok(false). Unless all of it came, nothing is left at `dest`.
pub fn save(tok: &Token, url: &str, dest: &Path, far: &mut dyn FnMut(u64) -> bool) -> Got<bool> {
    let failed = |e: std::io::Error| No {
        status: 1,
        wait: None,
        words: crate::tr!("Couldn't save it: {}", e),
    };
    let resp = call(tok, url)?;
    // (sent packed, that's how long it was packed; one that's cut off can't be unpacked anyway)
    let packed = resp.headers().contains_key("content-encoding");
    let expected: Option<u64> = resp
        .headers()
        .get("content-length")
        .filter(|_| !packed)
        .and_then(|v| v.to_str().ok()?.parse().ok());
    let mut from = resp.into_body().into_reader();
    let mut to = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(failed)?;
    let done = (|| {
        let (mut got, mut piece) = (0u64, vec![0u8; 256 << 10]);
        loop {
            let n = from.read(&mut piece).map_err(|_| No::unreachable())?;
            if n == 0 {
                break;
            }
            to.write_all(&piece[..n]).map_err(failed)?;
            got += n as u64;
            if !far(got) {
                return Ok(false);
            }
        }
        // (cut off on the way: never taken for the whole)
        if expected.is_some_and(|e| e != got) {
            return Err(No::unreachable());
        }
        to.sync_all().map_err(failed)?;
        Ok(true)
    })();
    if !matches!(done, Ok(true)) {
        let _ = std::fs::remove_file(dest);
    }
    done
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    /// A server that answers with what `how` says to each request (its first line and how many came
    /// before it): the answer, and whether it hangs up afterwards or just goes quiet.
    pub(crate) fn server(how: impl Fn(&str, usize) -> (String, bool) + Send + 'static) -> Token {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let graph = format!("http://{}/v1.0", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut quiet = Vec::new();
            for (n, c) in l.incoming().enumerate() {
                let mut r = BufReader::new(c.unwrap());
                let (mut first, mut long) = (String::new(), 0);
                r.read_line(&mut first).unwrap();
                loop {
                    let mut h = String::new();
                    r.read_line(&mut h).unwrap();
                    if let Some(v) = h.to_lowercase().strip_prefix("content-length:") {
                        long = v.trim().parse().unwrap();
                    }
                    if h.trim().is_empty() {
                        break;
                    }
                }
                r.read_exact(&mut vec![0; long]).unwrap();
                let (answer, stay) = how(first.trim(), n);
                r.get_mut().write_all(answer.as_bytes()).unwrap();
                if stay {
                    quiet.push(r);
                }
            }
        });
        Token {
            access: "x".into(),
            expires: std::time::Instant::now(),
            graph,
        }
    }

    pub(crate) fn answer(status: &str, body: &str) -> String {
        let n = body.len();
        format!("HTTP/1.1 {status}\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n{body}")
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("drivedeck-cloud-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_download_that_goes_quiet_ends_and_leaves_nothing() {
        let half = "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nhalf";
        for stay in [true, false] {
            let t = server(move |_, _| (half.into(), stay));
            let d = folder(if stay { "quiet" } else { "cut" });
            let (url, dest) = (format!("{}/a", t.graph), d.join("a.mp4"));
            let from = std::time::Instant::now();
            assert!(save(&t, &url, &dest, &mut |_| true).is_err());
            assert!(from.elapsed() < Duration::from_secs(20));
            assert!(!dest.exists());
            assert!(matches!(save(&t, &url, &dest, &mut |_| false), Ok(false)));
            assert!(!dest.exists());
            // (small things too)
            assert!(bytes(&t, &url, 1000).is_err());
            // (what was there before isn't touched)
            std::fs::write(&dest, "mine").unwrap();
            assert!(save(&t, &url, &dest, &mut |_| true).is_err());
            assert_eq!(std::fs::read(&dest).unwrap(), b"mine");
            std::fs::remove_dir_all(d).unwrap();
        }
        let t = server(|_, _| (answer("200 OK", "whole"), false));
        let d = folder("whole");
        assert!(save(&t, &format!("{}/a", t.graph), &d.join("a"), &mut |_| true).unwrap());
        assert_eq!(std::fs::read(d.join("a")).unwrap(), b"whole");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn an_upload_whose_last_answer_was_lost_is_found() {
        let when = "2026-01-02T03:04:05";
        let about =
            serde_json::json!({"fileSystemInfo": {"lastModifiedDateTime": format!("{when}Z")}});
        let d = folder("up");
        std::fs::write(d.join("a.jpg"), "12345").unwrap();
        // (it became "a 1.jpg", as there's another "a.jpg"; or it isn't there)
        // (nothing was heard, or only the start of it)
        for (there, heard) in [
            (true, ""),
            (true, "HTTP/1.1 201 Created\r\nContent-Length: 90\r\n\r\n{"),
            (false, ""),
        ] {
            let port = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
            let known = port.clone();
            let t = server(move |first, _| {
                let made = |name: &str, size: u32| {
                    let v = serde_json::json!({"name": name, "size": size,
                        "fileSystemInfo": {"lastModifiedDateTime": format!("{when}.000Z")}});
                    answer("200 OK", &v.to_string())
                };
                let a = match first.split(' ').take(2).collect::<Vec<_>>()[..] {
                    ["POST", _] => {
                        let to = format!("{}/up", known.get().unwrap());
                        answer("200 OK", &serde_json::json!({"uploadUrl": to}).to_string())
                    }
                    ["PUT", "/v1.0/up"] => heard.to_string(),
                    ["GET", "/v1.0/items/f:/a.jpg"] => made("a.jpg", 7),
                    ["GET", "/v1.0/items/f:/a%201.jpg"] if there => made("a 1.jpg", 5),
                    _ => answer("404 Not Found", "{}"),
                };
                (a, false)
            });
            port.set(t.graph.clone()).unwrap();
            let url = format!("{}/items/f:/a.jpg:/createUploadSession", t.graph);
            // (one that isn't there is asked for no longer than this)
            let mut left = 12;
            let r = upload(
                &t,
                &url,
                about.clone(),
                &d.join("a.jpg"),
                &HashSet::new(),
                &mut |_| {
                    left -= 1;
                    left > 0
                },
            );
            if there {
                assert_eq!(r.ok().flatten().unwrap()["name"], "a 1.jpg");
            } else {
                assert!(!matches!(r, Ok(Some(_))));
            }
        }
        std::fs::remove_dir_all(d).unwrap();
    }
}
