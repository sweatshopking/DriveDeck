//! What DriveDeck Photos needs of Microsoft Graph for photos that aren't on this computer: lists,
//! small pictures, whole files. Deleting goes into OneDrive's recycle
//! bin, and a file that's written over keeps its earlier version there.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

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

/// (whole videos take longer than any one time limit: only a silence ends these)
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            .http_status_as_error(false)
            .max_idle_connections(64)
            .max_idle_connections_per_host(40)
            .build()
            .into()
    })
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
    Put(&'a [u8]),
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
    r.body_mut().read_json().map_err(|_| No::unreachable())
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
    said(send(tok, url, How::Put(bytes))?)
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
        How::Put(b) => agent()
            .put(url)
            .header("Authorization", &key)
            .header("Content-Type", "application/octet-stream")
            .send(b),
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

/// A small file from an address Microsoft gave for it, which works without the sign-in: that isn't
/// sent along.
pub fn open_bytes(url: &str, most: u64) -> Got<Vec<u8>> {
    let test = cfg!(feature = "test-driver") && url.starts_with("http://127.0.0.1:");
    if !url.starts_with("https://") && !test {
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
/// that is Ok(false).
pub fn save(tok: &Token, url: &str, dest: &Path, far: &mut dyn FnMut(u64) -> bool) -> Got<bool> {
    let failed = |e: std::io::Error| No {
        status: 1,
        wait: None,
        words: crate::tr!("Couldn't save it: {}", e),
    };
    let resp = call(tok, url)?;
    let expected: Option<u64> = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse().ok());
    let mut from = resp.into_body().into_reader();
    let mut to = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(failed)?;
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
}
