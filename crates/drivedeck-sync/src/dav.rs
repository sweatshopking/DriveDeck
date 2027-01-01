//! A Nextcloud server, by WebDAV. What it does with each request was tried on versions 33, 34, and 35
//! (scripts/nextcloud-server.sh).

use crate::local::Hash;
use crate::plan::Can;
use crate::server::*;
use drivedeck_core::cloud::patient;
use drivedeck_core::nextcloud::BinTurn;
use drivedeck_core::tailnet::{self, Why};
use drivedeck_core::trust;
use sha1::{Digest, Sha1};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};
use ureq::http::{Response, StatusCode};
use ureq::{Agent, Body, SendBody};

const ASK: &str = r#"<?xml version="1.0"?><d:propfind xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns"><d:prop><d:resourcetype/><d:getetag/><d:getcontentlength/><d:getlastmodified/><oc:fileid/><oc:id/><oc:permissions/><oc:checksums/><oc:data-fingerprint/><nc:mount-type/><nc:is-encrypted/><nc:creation_time/><nc:upload_time/></d:prop></d:propfind>"#;
/// Files up to this size go in one request, bigger ones in pieces of it
const PIECE: u64 = 10 << 20;
/// How long an answer may take (a small server at home may think for long, or have to wake its drive)
const ANSWER: Duration = Duration::from_secs(120);
/// And that of something big. (Less than what the app takes for a program that's stuck)
const PATIENCE: Duration = Duration::from_secs(25 * 60);

/// The smallest piece Nextcloud takes (but for the last one)
const LEAST: u64 = 5 << 20;

/// Bytes per second, for all transfers together.
#[derive(Default)]
pub struct Speed {
    pub limit: u64,
    /// When all that was let through so far is paid for
    until: Mutex<Option<Instant>>,
}

impl Speed {
    pub fn new(limit: u64) -> Self {
        Speed {
            limit,
            ..Speed::default()
        }
    }

    fn wait(&self, n: usize) {
        if self.limit == 0 {
            return;
        }
        let now = Instant::now();
        let mut until = self.until.lock().unwrap_or_else(|e| e.into_inner());
        let from = until.unwrap_or(now).max(now);
        *until = Some(from + Duration::from_secs_f64(n as f64 / self.limit as f64));
        drop(until);
        std::thread::sleep(from - now);
    }
}

pub struct Dav {
    pub agent: Agent,
    /// "https://cloud.example.org/nextcloud", without a slash at the end
    pub base: String,
    /// "Basic …"
    pub key: String,
    /// The account's own name on the server (not always what's typed to sign in)
    pub user: String,
    pub speed: Speed,
    pub piece: u64,
    /// Whether something in front of the server only lets small pieces through
    small: AtomicBool,
    /// Whether a piece of the usual size got through
    big: AtomicBool,
    /// By how many seconds the server's clock is ahead of the one here
    ahead: AtomicI64,
    /// Set when the program is to end: then nothing that takes long is waited for
    pub stop: Option<&'static AtomicBool>,
}

/// A name as part of an address.
pub fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn hex(h: &[u8]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Hash> {
    let b: Option<Vec<u8>> = (0..s.len() / 2)
        .map(|n| u8::from_str_radix(s.get(n * 2..n * 2 + 2)?, 16).ok())
        .collect();
    b?.try_into().ok()
}

/// How the words start when the other end hung up in the middle.
const CUT: &str = "it was cut off: ";
/// And when it was gone before it said anything.
const GONE: &str = "it hung up: ";

/// A server lets go of a connection that wasn't used for some seconds. That can be in the very moment in which it's used
/// again, and says nothing about the server. (Only for what changes nothing there.)
fn twice<T>(ask: impl Fn() -> Got<T>) -> Got<T> {
    match ask() {
        Err(No::Offline(w)) if w.starts_with(CUT) || w.starts_with(GONE) => ask(),
        r => r,
    }
}

fn offline(e: ureq::Error) -> No {
    // (these don't pass by themselves)
    if let Some(w @ (Why::SignIn | Why::Approve | Why::Unknown)) = tailnet::why(&e) {
        return No::Offline(format!("{}{}", crate::lines::TAILSCALE, w.word()));
    }
    if let Some(w) = trust::why(&e) {
        return No::Offline(format!("{}{}", crate::lines::CERTIFICATE, w.word()));
    }
    match e {
        ureq::Error::Io(e) => match e.get_ref().and_then(|e| e.downcast_ref::<Ours>()) {
            Some(Ours(no)) => no.clone(),
            None if matches!(e.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) => {
                No::Offline(format!("{CUT}{e}"))
            }
            None if e.kind() == ErrorKind::UnexpectedEof => No::Offline(format!("{GONE}{e}")),
            None => No::Offline(e.to_string()),
        },
        e => No::Offline(e.to_string()),
    }
}

/// A reason of our own to break off, on its way through the network code.
#[derive(Debug)]
struct Ours(No);
impl std::fmt::Display for Ours {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}
impl std::error::Error for Ours {}
fn ours(no: No) -> std::io::Error {
    std::io::Error::other(Ours(no))
}

fn header<'a>(r: &'a Response<Body>, name: &str) -> Option<&'a str> {
    r.headers().get(name)?.to_str().ok()
}

fn no(mut r: Response<Body>) -> No {
    let status = r.status().as_u16();
    let wait = header(&r, "retry-after").and_then(|v| v.trim().parse().ok());
    let wait = wait.map(|s: u64| Duration::from_secs(s.min(3600)));
    let body = r.body_mut().with_config().limit(64 << 10).read_to_string();
    let said = body.ok().and_then(|b| {
        let (_, m) = b.split_once("<s:message>")?;
        let m = m.split_once("</s:message>")?.0;
        let m = m
            .replace("&quot;", "\"")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&amp;", "&");
        Some(
            m.chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect::<String>(),
        )
    });
    let said = said.unwrap_or_else(|| {
        let name = StatusCode::from_u16(status).ok();
        let name = name
            .and_then(|s| s.canonical_reason())
            .unwrap_or("no reason given");
        format!("{status} {name}")
    });
    match status {
        401 => No::SignIn,
        404 => No::NotFound,
        409 | 412 => No::Changed,
        403 => No::Denied(said),
        423 => No::Locked,
        507 => No::Full,
        413 => No::TooBig,
        // (520 and up: something in front of the server that doesn't reach it, or doesn't wait for it)
        429 | 502..=504 | 520..=530 => No::Busy(wait, said),
        _ => No::Refused(status, said),
    }
}

/// "Sun, 09 Sep 2001 01:46:40 GMT" in seconds
fn when(s: &str) -> Option<i64> {
    let p: Vec<&str> = s.split([' ', ':']).filter(|x| !x.is_empty()).collect();
    let [_, d, m, y, h, min, sec, ..] = p[..] else {
        return None;
    };
    let m = "JanFebMarAprMayJunJulAugSepOctNovDec".find(m)? as i64 / 3 + 1;
    let (d, y): (i64, i64) = (d.parse().ok()?, y.parse().ok()?);
    // (days since 1970, as in Howard Hinnant's days_from_civil)
    let y = if m <= 2 { y - 1 } else { y };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let n = |s: &str| s.parse::<i64>().ok();
    Some(days * 86_400 + n(h)? * 3600 + n(min)? * 60 + n(sec)?)
}

/// The number at the start of "00000092ocpszi52vz63"
fn number(id: &str) -> Option<i64> {
    let digits = id.len() - id.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    id[..digits].parse().ok()
}

struct Read1 {
    item: Item,
    path: String,
    oc_id: String,
    fingerprint: String,
}

/// Whether its tags are too deep in each other for any list. (Reading it goes as deep as they do, and there's an end to that.)
fn too_deep(xml: &str) -> bool {
    let mut deep = 0i64;
    xml.split('<').skip(1).any(|t| {
        deep += match t.as_bytes() {
            [b'/', ..] => -1,
            [b'?' | b'!', ..] => 0,
            _ if t.split('>').next().is_some_and(|t| t.ends_with('/')) => 0,
            _ => 1,
        };
        deep > 100
    })
}

fn parse(xml: &str) -> Option<Vec<Read1>> {
    if too_deep(xml) {
        return None;
    }
    let opt = roxmltree::ParsingOptions {
        nodes_limit: u32::MAX,
        ..Default::default()
    };
    let doc = roxmltree::Document::parse_with_options(xml, opt).ok()?;
    let top = doc.root_element();
    if top.tag_name().name() != "multistatus" {
        return None;
    }
    let mut out = Vec::new();
    for r in top.children().filter(|c| c.tag_name().name() == "response") {
        let mut one = Read1 {
            item: Item {
                name: String::new(),
                dir: false,
                id: 0,
                etag: String::new(),
                size: 0,
                mtime: 0,
                hash: None,
                can: Can {
                    delete: false,
                    rename: false,
                    write: false,
                    add: false,
                },
                mount: String::new(),
                away: false,
                sealed: false,
                made: 0,
                came: 0,
            },
            path: String::new(),
            oc_id: String::new(),
            fingerprint: String::new(),
        };
        let href = r
            .children()
            .find(|c| c.tag_name().name() == "href")?
            .text()?;
        let path = drivedeck_core::core::percent_decode(href.trim());
        one.path = String::from_utf8(path)
            .ok()?
            .trim_end_matches('/')
            .to_string();
        one.item.name = one.path.rsplit('/').next()?.to_string();
        let ok = r
            .children()
            .filter(|c| c.tag_name().name() == "propstat")
            .find(|p| {
                p.children()
                    .find(|c| c.tag_name().name() == "status")
                    .and_then(|s| s.text())
                    .is_some_and(|s| s.contains(" 200"))
            })?;
        let props = ok.children().find(|c| c.tag_name().name() == "prop")?;
        let (mut perms, i) = ("", &mut one.item);
        for p in props.children().filter(|c| c.is_element()) {
            let text = p.text().unwrap_or("").trim();
            match p.tag_name().name() {
                "resourcetype" => i.dir = p.children().any(|c| c.tag_name().name() == "collection"),
                "getetag" => i.etag = text.trim_start_matches("W/").trim_matches('"').to_string(),
                "getcontentlength" => i.size = text.parse().unwrap_or(0),
                "getlastmodified" => i.mtime = when(text).unwrap_or(0),
                "fileid" => i.id = text.parse().unwrap_or(0),
                "id" => one.oc_id = text.to_string(),
                "permissions" => perms = text,
                "checksums" => {
                    i.hash = p
                        .children()
                        .filter_map(|c| c.text())
                        .flat_map(str::split_whitespace)
                        .find_map(|c| unhex(c.strip_prefix("SHA1:")?))
                }
                "data-fingerprint" => one.fingerprint = text.to_string(),
                // ("external-session": one that's opened with the person's own password. It's no other kind)
                "mount-type" if text.starts_with("external") => i.mount = "external".into(),
                "mount-type" => i.mount = text.to_string(),
                "is-encrypted" => i.sealed = text == "1",
                "creation_time" => i.made = text.parse().unwrap_or(0),
                "upload_time" => i.came = text.parse().unwrap_or(0),
                _ => {}
            }
        }
        i.can = Can {
            delete: perms.contains('D'),
            rename: perms.contains('N') && perms.contains('V'),
            write: perms.contains('W'),
            add: perms.contains('C') && perms.contains('K'),
        };
        i.away = i.id <= 0 || !i.mount.is_empty() && i.etag.is_empty();
        out.push(one);
    }
    Some(out)
}

/// Reads a file for an upload; when it isn't the promised content, the end never comes and the server drops it.
struct Watched<'a> {
    from: std::io::Take<&'a mut std::fs::File>,
    seen: &'a mut Sha1,
    /// What it must have been by its end
    whole: Option<Hash>,
    left: u64,
    sent: u64,
    far: Far<'a>,
    speed: &'a Speed,
}

impl Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 || buf.is_empty() {
            return Ok(0);
        }
        let most = buf.len().min(64 << 10);
        let n = self.from.read(&mut buf[..most])?;
        if n == 0 {
            return Err(ours(crate::local::changing().into()));
        }
        self.seen.update(&buf[..n]);
        self.left -= n as u64;
        if self.left == 0
            && let Some(h) = self.whole
            && h[..] != self.seen.clone().finalize()[..]
        {
            return Err(ours(crate::local::changing().into()));
        }
        self.speed.wait(n);
        self.sent += n as u64;
        if !(self.far)(self.sent) {
            return Err(ours(No::Stopped));
        }
        Ok(n)
    }
}

impl Dav {
    fn wanted(&self) -> bool {
        !self.stop.is_some_and(|s| s.load(Ordering::Relaxed))
    }

    fn files(&self, path: &str) -> String {
        let p: String = path
            .split('/')
            .filter(|n| !n.is_empty())
            .map(|n| format!("/{}", enc(n)))
            .collect();
        format!("{}/remote.php/dav/files/{}{p}", self.base, enc(&self.user))
    }

    fn send(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: SendBody,
    ) -> Got<Response<Body>> {
        self.within(ANSWER, method, url, headers, body)
    }

    /// `most`: how long its answer may take, if there's a sign of life meanwhile.
    fn within(
        &self,
        most: Duration,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: SendBody,
    ) -> Got<Response<Body>> {
        let mut r = ureq::http::Request::builder()
            .method(method)
            .uri(url)
            .header("Authorization", &self.key)
            .header("OCS-APIRequest", "true");
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        let r = r.body(body).map_err(|e| No::Offline(e.to_string()))?;
        let r = self.agent.configure_request(r);
        let r = r.timeout_recv_response(Some(most)).build();
        let r = self.agent.run(r).map_err(offline)?;
        if let Some(t) = header(&r, "date").and_then(when) {
            self.ahead
                .store(t - crate::engine::now(), Ordering::Relaxed);
        }
        match r.status().as_u16() {
            200..=299 => Ok(r),
            // (some page in between, as on a hotel's Wi-Fi: the sign-in doesn't go there)
            300..=399 => Err(No::Offline("the server sent somewhere else".into())),
            _ => Err(no(r)),
        }
    }

    /// What the server says it can do.
    fn capabilities(&self) -> Got<serde_json::Value> {
        let url = format!("{}/ocs/v2.php/cloud/capabilities?format=json", self.base);
        let mut r = self.simple("GET", &url, &[])?;
        r.body_mut()
            .with_config()
            .limit(16 << 20)
            .read_json()
            .map_err(offline)
    }

    /// Where the server's Client Push is, if it has that and it tells of files.
    pub fn push(&self) -> Got<Option<String>> {
        let v = self.capabilities()?;
        let all = &v["ocs"]["data"]["capabilities"];
        if !all.is_object() {
            return Err(No::Offline(
                "the answer isn't from a Nextcloud server".into(),
            ));
        }
        let p = &all["notify_push"];
        let files = p["type"]
            .as_array()
            .is_some_and(|t| t.iter().any(|t| t == "files"));
        let at = p["endpoints"]["websocket"].as_str();
        Ok(at.filter(|_| files).map(String::from))
    }

    /// A word that lets one connection to Client Push in, instead of the password.
    pub fn push_pass(&self) -> Got<String> {
        let url = format!("{}/index.php/apps/notify_push/pre_auth", self.base);
        let mut r = self.simple("POST", &url, &[("Content-Length", "0")])?;
        let word = r
            .body_mut()
            .with_config()
            .limit(4096)
            .read_to_string()
            .map_err(offline)?;
        let fine = !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric());
        match fine {
            true => Ok(word),
            false => Err(No::NotFound),
        }
    }

    fn simple(&self, method: &str, url: &str, headers: &[(&str, &str)]) -> Got<Response<Body>> {
        let ask = || self.send(method, url, headers, SendBody::none());
        match method {
            "GET" => twice(ask),
            _ => ask(),
        }
    }

    /// For what a server may be at for long: a file of many gigabytes that it puts together, or a folder that goes to another
    /// storage. As long as it's still there otherwise, its answer is waited for. `far`: whether anybody here still wants it.
    /// `done`: whether it was done, by what's there now: a connection can be gone without a word, as when a laptop gets
    /// another network. (Then there's no answer: `None`.)
    fn long(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        far: Far,
        done: &dyn Fn() -> bool,
    ) -> Got<Option<Response<Body>>> {
        let is = std::cell::Cell::new(false);
        let still = || {
            is.set(done());
            !is.get() && far(0) && self.look("").is_ok()
        };
        let r = patient(&still, || {
            self.within(PATIENCE, method, url, headers, SendBody::none())
        });
        match r {
            Err(e) if e.unsure() && (is.get() || done()) => Ok(None),
            r => r.map(Some),
        }
    }

    fn propfind(&self, url: &str, depth: &str) -> Got<Vec<Read1>> {
        twice(|| self.propfind_once(url, depth))
    }

    fn propfind_once(&self, url: &str, depth: &str) -> Got<Vec<Read1>> {
        let mut r = self.send(
            "PROPFIND",
            url,
            &[
                ("Depth", depth),
                // (not every proxy passes on what comes without its length)
                ("Content-Length", &ASK.len().to_string()),
                ("Content-Type", "application/xml"),
            ],
            SendBody::from_reader(&mut ASK.as_bytes()),
        )?;
        let odd = || No::Offline("the answer isn't from a Nextcloud server".into());
        if r.status().as_u16() != 207 {
            return Err(odd());
        }
        let xml = r
            .body_mut()
            .with_config()
            .limit(1 << 30)
            .read_to_string()
            .map_err(offline)?;
        let all = parse(&xml).filter(|a| !a.is_empty()).ok_or_else(odd)?;
        // (the first one is what was asked for)
        let want = url.split_once("/remote.php/").map_or("", |u| u.1);
        let want =
            String::from_utf8(drivedeck_core::core::percent_decode(want)).unwrap_or_default();
        match all[0]
            .path
            .ends_with(&format!("/remote.php/{}", want.trim_end_matches('/')))
        {
            true => Ok(all),
            false => Err(odd()),
        }
    }

    fn made(&self, r: &Response<Body>, path: &str, up: Option<&Upload>) -> Got<Made> {
        let etag = header(r, "oc-etag")
            .or(header(r, "etag"))
            .map(|e| e.trim_matches('"').to_string());
        let id = header(r, "oc-fileid").and_then(number);
        match (id, etag) {
            (Some(id), Some(etag)) => Ok(Made { id, etag }),
            _ => {
                let i = self.look(path)?;
                // (it may be another device's by now)
                let ours = up.is_none_or(|u| {
                    let same = match i.hash {
                        Some(h) => h == u.hash,
                        None => u.mtime <= 0 || i.mtime == u.mtime,
                    };
                    same && i.size == u.size
                });
                match ours {
                    true => Ok(Made {
                        id: i.id,
                        etag: i.etag,
                    }),
                    false => Err(No::Changed),
                }
            }
        }
    }

    fn one_piece(&self, up: &mut Upload) -> Got<Made> {
        let (size, sum) = (up.size.to_string(), format!("SHA1:{}", hex(&up.hash)));
        let mtime = up.mtime.to_string();
        let mark = up.mark.map(|m| m.to_string());
        let tag = up.over.map(|e| format!("\"{e}\""));
        let mut headers = vec![
            ("Content-Length", size.as_str()),
            ("Content-Type", "application/octet-stream"),
            ("OC-Checksum", &sum),
            match &tag {
                Some(t) => ("If-Match", t),
                None => ("If-None-Match", "*"),
            },
        ];
        // (it doesn't take dates in the first day of all)
        if up.mtime > 86_400 {
            headers.push(("X-OC-MTime", &mtime));
        }
        if let Some(m) = &mark {
            headers.push(("X-OC-CTime", m));
        }
        up.file.seek(SeekFrom::Start(0))?;
        let mut from = Watched {
            from: (&mut up.file).take(up.size),
            seen: &mut Sha1::new(),
            whole: Some(up.hash),
            left: up.size,
            sent: 0,
            far: up.far,
            speed: &self.speed,
        };
        let r = self.send(
            "PUT",
            &self.files(up.path),
            &headers,
            SendBody::from_reader(&mut from),
        )?;
        self.made(&r, up.path, Some(up))
    }

    /// What's in each piece, if the whole is still what it was.
    fn sums(&self, up: &mut Upload, piece: u64) -> Got<Vec<Hash>> {
        let (mut whole, mut out, mut buf) = (Sha1::new(), Vec::new(), vec![0; 256 << 10]);
        up.file.seek(SeekFrom::Start(0))?;
        for at in (0..up.size).step_by(piece as usize) {
            let (mut one, mut left) = (Sha1::new(), piece.min(up.size - at));
            while left > 0 {
                let most = buf.len().min(left as usize);
                let n = up.file.read(&mut buf[..most])?;
                if n == 0 {
                    return Err(crate::local::changing().into());
                }
                whole.update(&buf[..n]);
                one.update(&buf[..n]);
                left -= n as u64;
                if !(up.far)(0) {
                    return Err(No::Stopped);
                }
            }
            out.push(one.finalize().into());
        }
        match whole.finalize()[..] == up.hash[..] {
            true => Ok(out),
            false => Err(crate::local::changing().into()),
        }
    }

    /// Big files go in pieces, into a folder named after what's in each of them: what arrived before a connection was lost
    /// is found there again. (After the whole content alone wouldn't do: a file that's changed for a moment, while a program
    /// has it open, would leave a piece of that behind.)
    fn pieces(&self, up: &mut Upload, piece: u64) -> Got<Made> {
        let dest = self.files(up.path);
        let mut id = Sha1::new();
        for s in [
            up.path,
            up.over.unwrap_or(""),
            &piece.to_string(),
            &hex(&up.hash),
        ] {
            id.update(s.as_bytes());
            id.update([0]);
        }
        let sums = self.sums(up, piece)?;
        sums.iter().for_each(|s| id.update(s));
        let dir = format!(
            "{}/remote.php/dav/uploads/{}/dd-{}",
            self.base,
            enc(&self.user),
            hex(&id.finalize())
        );
        let to = [("Destination", dest.as_str())];
        let there = match self.propfind(&dir, "1") {
            Ok(all) => all,
            Err(No::NotFound) => {
                // (the server may have got done with the last try only now, or somebody else put another one there: then all
                // of it would be sent only to be refused)
                match (self.look(up.path), up.over) {
                    (Err(No::NotFound), None) => {}
                    (Ok(i), Some(e)) if i.etag == e => {}
                    (Ok(i), _) if i.dir || i.etag.is_empty() => {}
                    (Ok(_) | Err(No::NotFound), _) => return Err(No::Changed),
                    (Err(e), _) => return Err(e),
                }
                match self.simple("MKCOL", &dir, &to) {
                    // (405: made by a request whose answer was lost)
                    Ok(_) | Err(No::Refused(405, _)) => Vec::new(),
                    Err(e) => return Err(e),
                }
            }
            Err(e) => return Err(e),
        };
        let total = up.size.to_string();
        for (n, at) in (0..up.size).step_by(piece as usize).enumerate() {
            let (name, long) = (format!("{:05}", n + 1), piece.min(up.size - at));
            let has = there
                .iter()
                .any(|t| !t.item.dir && t.item.name == name && t.item.size == long);
            if has {
                continue;
            }
            up.file.seek(SeekFrom::Start(at))?;
            let mut from = Watched {
                from: (&mut up.file).take(long),
                seen: &mut Sha1::new(),
                whole: Some(sums[n]),
                left: long,
                sent: at,
                far: up.far,
                speed: &self.speed,
            };
            let long = long.to_string();
            let headers = [
                ("Content-Length", long.as_str()),
                ("OC-Total-Length", &total),
                to[0],
            ];
            self.send(
                "PUT",
                &format!("{dir}/{name}"),
                &headers,
                SendBody::from_reader(&mut from),
            )?;
            if from.sent - at > LEAST {
                self.big.store(true, Ordering::Relaxed);
            }
        }
        let sum = format!("SHA1:{}", hex(&up.hash));
        let mtime = up.mtime.to_string();
        let mark = up.mark.map(|m| m.to_string());
        // (If-Match would be about the pieces here: this is how it's said of the file they become)
        let only = up.over.map(|e| format!("<{dest}> ([\"{e}\"])"));
        let mut headers = vec![to[0], ("OC-Total-Length", &total), ("OC-Checksum", &sum)];
        match &only {
            Some(o) => headers.push(("If", o)),
            None => headers.push(("Overwrite", "F")),
        }
        // (it doesn't take dates in the first day of all)
        if up.mtime > 86_400 {
            headers.push(("X-OC-MTime", &mtime));
        }
        if let Some(m) = &mark {
            headers.push(("X-OC-CTime", m));
        }
        let there = std::cell::RefCell::new(None);
        let done = || {
            let is = self.look(up.path).ok().filter(|i| match up.mark {
                Some(m) => i.made == m && i.size == up.size,
                None => Some(&i.etag[..]) != up.over && i.hash == Some(up.hash),
            });
            is.map(|i| there.replace(Some(i))).is_some()
        };
        match self.long("MOVE", &format!("{dir}/.file"), &headers, up.far, &done) {
            Ok(Some(r)) => self.made(&r, up.path, Some(up)),
            Ok(None) => {
                let i = there.into_inner().ok_or(No::Changed)?;
                Ok(Made {
                    id: i.id,
                    etag: i.etag,
                })
            }
            Err(e) => {
                // (not when it may go on later. Locked it may be by the server itself, that's still at it, and one that had to
                // give up, or something in front of it that did, says 5xx)
                let later =
                    e.passing() || matches!(e, No::Locked | No::Full | No::Refused(500.., _));
                if !later || e == No::Changed {
                    let _ = self.simple("DELETE", &dir, &[]);
                }
                Err(e)
            }
        }
    }
}

impl Server for Dav {
    fn about(&self) -> Got<About> {
        let top = self.propfind(&self.files(""), "0")?.remove(0);
        let mut about = About {
            instance: format!(
                "{}/{}",
                top.oc_id.trim_start_matches(|c: char| c.is_ascii_digit()),
                top.item.id
            ),
            fingerprint: top.fingerprint,
            ..About::default()
        };
        let v = self.capabilities()?;
        let f = &v["ocs"]["data"]["capabilities"]["files"];
        if !f.is_object() {
            return Err(No::Offline(
                "the answer isn't from a Nextcloud server".into(),
            ));
        }
        about.trash = f["undelete"].as_bool().unwrap_or(false);
        let list = |k: &str| -> Vec<String> {
            let v = f[k]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| s.as_str());
            v.map(str::to_lowercase).collect()
        };
        about.bad_names = list("forbidden_filenames");
        about.bad_names.extend(
            list("forbidden_filename_basenames")
                .iter()
                .map(|b| format!("{b}.*")),
        );
        about.bad_letters = list("forbidden_filename_characters")
            .iter()
            .flat_map(|s| s.chars())
            .collect();
        about.bad_letters.push('\\');
        about.bad_ends = list("forbidden_filename_extensions");
        Ok(about)
    }

    fn look(&self, path: &str) -> Got<Item> {
        Ok(self.propfind(&self.files(path), "0")?.remove(0).item)
    }

    fn list(&self, path: &str) -> Got<Listing> {
        let mut all = self.propfind(&self.files(path), "1")?;
        let me = all.remove(0);
        if !me.item.dir {
            return Err(No::Changed);
        }
        let inside = format!("{}/", me.path);
        // (each one straight in it: anything else isn't an answer to this)
        if all.iter().any(|i| {
            i.path
                .strip_prefix(&inside)
                .is_none_or(|n| matches!(n, "" | "." | "..") || n.contains(['/', '\0']))
        }) {
            return Err(No::Offline("the list of a folder makes no sense".into()));
        }
        Ok(Listing {
            me: me.item,
            items: all.into_iter().map(|i| i.item).collect(),
        })
    }

    fn get(&self, path: &str, etag: &str, from: u64, to: &mut dyn Write, far: Far) -> Got<()> {
        let (tag, range) = (format!("\"{etag}\""), format!("bytes={from}-"));
        let mut headers = vec![("If-Match", tag.as_str()), ("Accept-Encoding", "identity")];
        if from > 0 {
            headers.push(("Range", &range));
        }
        let r = self.simple("GET", &self.files(path), &headers)?;
        let start = header(&r, "content-range").and_then(|v| {
            v.strip_prefix("bytes ")?
                .split('-')
                .next()?
                .parse::<u64>()
                .ok()
        });
        if from > 0 && (r.status().as_u16() != 206 || start != Some(from)) {
            return Err(No::Refused(
                200,
                "the server can't go on in the middle of a file".into(),
            ));
        }
        let long = header(&r, "content-length").and_then(|v| v.parse::<u64>().ok());
        let mut body = r.into_body().into_with_config().limit(u64::MAX).reader();
        let (mut got, mut piece) = (0u64, vec![0; 64 << 10]);
        loop {
            let n = body
                .read(&mut piece)
                .map_err(|e| No::Offline(e.to_string()))?;
            if n == 0 {
                break;
            }
            self.speed.wait(n);
            to.write_all(&piece[..n])?;
            got += n as u64;
            if long.is_some_and(|l| got > l) {
                return Err(No::Offline("more came than was promised".into()));
            }
            if !far(from + got) {
                return Err(No::Stopped);
            }
        }
        match long.is_none_or(|l| l == got) {
            true => Ok(()),
            false => Err(No::Offline("the connection was cut off".into())),
        }
    }

    fn clock(&self) -> i64 {
        crate::engine::now() + self.ahead.load(Ordering::Relaxed)
    }

    fn put(&self, mut up: Upload) -> Got<Made> {
        // (Nextcloud takes 10,000 pieces at most)
        let mut piece = self
            .piece
            .max(PIECE.min(self.piece))
            .max(up.size.div_ceil(9_000));
        let less = up.size > LEAST && up.size / LEAST < 9_000;
        if less && self.small.load(Ordering::Relaxed) {
            piece = LEAST;
        }
        let mut cuts = 0;
        loop {
            let r = match up.size <= piece {
                true => self.one_piece(&mut up),
                false => self.pieces(&mut up, piece),
            };
            match r {
                // (something in front of the server takes less at once. Some say so, and some just hang up)
                Err(No::TooBig) if piece > LEAST && less => piece = LEAST,
                Err(No::Offline(w)) if w.starts_with(CUT) && piece > LEAST && less => {
                    match self.big.load(Ordering::Relaxed) {
                        false => piece = LEAST,
                        // (others did get through: then it was only the line, and it goes on where it was)
                        true if cuts < 3 && (up.far)(0) => cuts += 1,
                        // (or it's another network by now, where less gets through)
                        true => {
                            self.big.store(false, Ordering::Relaxed);
                            return Err(No::Offline(w));
                        }
                    }
                }
                r => {
                    if r.is_ok() && piece == LEAST {
                        self.small.store(true, Ordering::Relaxed);
                    }
                    return r;
                }
            }
        }
    }

    fn make_dir(&self, path: &str) -> Got<Made> {
        match self.simple("MKCOL", &self.files(path), &[]) {
            Ok(r) => self.made(&r, path, None),
            // (there's something by that name)
            Err(No::Refused(405, _)) => Err(No::Changed),
            Err(e) => Err(e),
        }
    }

    fn rename(&self, from: &str, to: &str, etag: Option<&str>) -> Got<()> {
        let (to, tag) = (self.files(to), etag.map(|e| format!("\"{e}\"")));
        let mut headers = vec![("Destination", to.as_str()), ("Overwrite", "F")];
        if let Some(t) = &tag {
            headers.push(("If-Match", t));
        }
        // (to another storage it's copied, however much it is)
        let url = self.files(from);
        let done = || {
            let gone = self.propfind(&url, "0").err() == Some(No::NotFound);
            gone && self.propfind(&to, "0").is_ok()
        };
        self.long("MOVE", &url, &headers, &|_| self.wanted(), &done)
            .map(|_| ())
    }

    fn delete(&self, path: &str, etag: Option<&str>) -> Got<()> {
        let tag = etag.map(|e| format!("\"{e}\""));
        let headers: Vec<_> = tag.iter().map(|t| ("If-Match", t.as_str())).collect();
        let _turn = BinTurn::of(path);
        let done = || self.look(path).err() == Some(No::NotFound);
        let url = self.files(path);
        self.long("DELETE", &url, &headers, &|_| self.wanted(), &done)
            .map(|_| ())
    }
}

impl Dav {
    pub fn new(agent: Agent, base: &str, login: &str, password: &str, user: &str) -> Self {
        Dav {
            agent,
            base: base.trim_end_matches('/').into(),
            key: format!("Basic {}", base64(format!("{login}:{password}").as_bytes())),
            user: user.into(),
            speed: Speed::default(),
            piece: PIECE,
            small: AtomicBool::new(false),
            big: AtomicBool::new(false),
            ahead: AtomicI64::new(0),
            stop: None,
        }
    }

    pub fn of(a: &drivedeck_core::nextcloud::Account) -> Self {
        let (agent, key) = a.connection();
        Dav::at(agent, &a.server, key, &a.user)
    }

    pub(crate) fn at(agent: Agent, base: &str, key: String, user: &str) -> Self {
        Dav {
            agent,
            base: base.into(),
            key,
            user: user.into(),
            speed: Speed::default(),
            piece: PIECE,
            small: AtomicBool::new(false),
            big: AtomicBool::new(false),
            ahead: AtomicI64::new(0),
            stop: None,
        }
    }
}

pub(crate) fn base64(b: &[u8]) -> String {
    const ABC: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for k in 0..4 {
            match k <= c.len() {
                true => out.push(ABC[(n >> (18 - 6 * k) & 63) as usize] as char),
                false => out.push('='),
            }
        }
    }
    out
}

#[cfg(test)]
mod fourteenth;
#[cfg(test)]
mod nineteenth;
#[cfg(test)]
mod sixteenth;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod twentieth;
