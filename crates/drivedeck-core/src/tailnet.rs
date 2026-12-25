//! The way to a server that's only on Tailscale, for these two apps alone: the computer itself doesn't join.
//! A small program of ours (`tailnet/` in DriveDeck's repo) is a device of its own in the person's Tailscale and
//! answers at a socket file that only they can open. One of it runs for all of both apps: whoever needs it
//! first starts it, and it ends by itself.
//!
//! A server that's marked with `through` is asked this way and no other: a sign-in never goes to whoever has
//! the same name on the open internet. Everything else is as it always was.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, Transport,
};

use crate::tr;

/// Why Tailscale doesn't bring us there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The person has to sign in to Tailscale, for the first time or again.
    SignIn,
    /// Whoever looks after that Tailscale has to approve this device.
    Approve,
    /// Tailscale itself can't be reached.
    Offline,
    /// There's no such device in this person's Tailscale.
    Unknown,
    /// It's there, and doesn't answer.
    Away,
    /// Our own program isn't there or doesn't work.
    Broken,
}

impl Why {
    pub fn word(self) -> &'static str {
        match self {
            Why::SignIn => "signin",
            Why::Approve => "approve",
            Why::Offline => "offline",
            Why::Unknown => "unknown",
            Why::Away => "away",
            Why::Broken => "broken",
        }
    }

    pub fn from(word: &str) -> Self {
        match word {
            "signin" => Why::SignIn,
            "approve" => Why::Approve,
            "offline" => Why::Offline,
            "unknown" => Why::Unknown,
            "away" | "refused" => Why::Away,
            _ => Why::Broken,
        }
    }

    /// For the person.
    pub fn words(self) -> String {
        match self {
            Why::SignIn => tr!("Sign in to Tailscale to reach this server."),
            Why::Approve => {
                tr!("This device has to be approved in Tailscale before it can reach your server.")
            }
            Why::Offline => tr!("Couldn't reach Tailscale. Check your internet connection."),
            Why::Unknown => {
                tr!("That server isn't in your Tailscale. Check its name, and that it's signed in.")
            }
            Why::Away => {
                tr!("Your server doesn't answer over Tailscale. Check that it's on and connected.")
            }
            Why::Broken => tr!("The Tailscale connection couldn't be started. Try again."),
        }
    }
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.words())
    }
}
impl std::error::Error for Why {}

impl From<Why> for ureq::Error {
    fn from(w: Why) -> Self {
        ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::NotConnected, w))
    }
}

/// Whether that's what a request failed of.
pub fn why(e: &ureq::Error) -> Option<Why> {
    match e {
        ureq::Error::Io(e) => e.get_ref()?.downcast_ref().copied(),
        _ => None,
    }
}

// ---- which servers ----

fn marked() -> std::sync::MutexGuard<'static, HashSet<String>> {
    static HOSTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let hosts = HOSTS.get_or_init(Default::default);
    hosts.lock().unwrap_or_else(|e| e.into_inner())
}

/// From now on, this server is reached through Tailscale (or not any more).
pub fn through(host: &str, on: bool) {
    let host = host.to_lowercase();
    let other = match on {
        true => marked().insert(host),
        false => marked().remove(&host),
    };
    if other {
        TURNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

static TURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How often that changed. A connection from before may be one to somebody else.
pub(crate) fn turns() -> usize {
    TURNS.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn goes_through(host: &str) -> bool {
    marked().contains(&host.to_lowercase())
}

/// All of these servers.
pub fn all_through() -> Vec<String> {
    let mut all: Vec<String> = marked().iter().cloned().collect();
    all.sort();
    all
}

/// Is any server reached that way?
pub fn used() -> bool {
    !marked().is_empty()
}

fn host(uri: &ureq::http::Uri) -> &str {
    let h = uri.host().unwrap_or_default();
    h.trim_start_matches('[').trim_end_matches(']')
}

/// Looks names up as always, but for these servers: only Tailscale knows them, and nobody else is asked.
#[derive(Debug, Default)]
pub struct Names(DefaultResolver);

impl Resolver for Names {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        if !goes_through(host(uri)) {
            return self.0.resolve(uri, config, timeout);
        }
        let mut none = self.empty();
        none.push(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)));
        Ok(none)
    }
}

/// Makes the connection to a server that's marked. (First in the chain: what's connected stays so.)
#[derive(Debug, Default)]
pub struct Way;

impl<In: Transport> Connector<In> for Way {
    type Out = Line;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _: Option<In>,
    ) -> Result<Option<Line>, ureq::Error> {
        let config = details.config;
        let line = |end| Line {
            end,
            buffers: LazyBuffers::new(config.input_buffer_size(), config.output_buffer_size()),
        };
        let host = host(details.uri);
        if !goes_through(host) {
            return match config.proxy() {
                // (whatever can't be reached at once is left to the usual way, which says why)
                // (the way to a proxy comes past here, too)
                Some(p) if !p.is_no_proxy(details.uri) => Ok(None),
                _ => Ok(straight(details)?.map(|c| line(End::Tcp(c)))),
            };
        }
        let port = match (details.uri.port_u16(), details.needs_tls()) {
            (Some(p), _) => p,
            (None, true) => 443,
            (None, false) => 80,
        };
        let most = (*details.timeout.after).clamp(Duration::from_secs(1), Duration::from_secs(60));
        let end = match by_the_computers_own(host, port) {
            Some(tcp) => End::Tcp(tcp),
            None => End::Ours(ask(&format!("CONNECT {host} {port}"), most)?.0),
        };
        Ok(Some(line(end)))
    }
}

/// The usual connection, but one that notices by itself when the other end can't be reached any more, as after a laptop got
/// another network: else what waits for an answer on it would wait for as long as it may.
fn straight(details: &ConnectionDetails) -> Result<Option<TcpStream>, ureq::Error> {
    let end = Instant::now() + (*details.timeout.after).min(Duration::from_secs(3600));
    let left = details.addrs.len() as u32;
    for (n, to) in details.addrs.iter().enumerate() {
        // (when there are several, no single one takes all the time)
        let most = end.saturating_duration_since(Instant::now());
        let most = most / (left - n as u32).min(2);
        match TcpStream::connect_timeout(to, most.max(Duration::from_millis(10))) {
            Ok(c) => {
                let _ = c.set_nodelay(details.config.no_delay());
                keep_alive(&c);
                return Ok(Some(c));
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut && Instant::now() >= end => {
                return Err(ureq::Error::Timeout(details.timeout.reason));
            }
            Err(_) => {}
        }
    }
    Ok(None)
}

/// Asked after half a minute of silence, and given up after another minute without an answer from its system.
fn keep_alive(c: &TcpStream) {
    use std::os::fd::AsRawFd;
    let set = |level, what, to: libc::c_int| {
        let size = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: the connection is open, and it's given a number of that size
        unsafe { libc::setsockopt(c.as_raw_fd(), level, what, (&raw const to).cast(), size) };
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 30);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 10);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 6);
    // (and what was sent, but never taken)
    set(libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, 90_000);
}

enum End {
    Ours(UnixStream),
    Tcp(TcpStream),
}

pub struct Line {
    end: End,
    buffers: LazyBuffers,
}

impl std::fmt::Debug for Line {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Line")
    }
}

macro_rules! end {
    ($l:expr, $e:ident => $do:expr) => {
        match &mut $l.end {
            End::Ours($e) => $do,
            End::Tcp($e) => $do,
        }
    };
}

/// The system says "would block" when a time limit is over.
fn over(e: std::io::Error, t: NextTimeout) -> ureq::Error {
    match e.kind() {
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => {
            ureq::Error::Timeout(t.reason)
        }
        _ => e.into(),
    }
}

fn limit(t: NextTimeout) -> Option<Duration> {
    (!t.after.is_not_happening()).then(|| (*t.after).max(Duration::from_millis(1)))
}

impl Transport for Line {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let out = &self.buffers.output()[..amount];
        end!(self, e => {
            e.set_write_timeout(limit(timeout))?;
            e.write_all(out)
        })
        .map_err(|e| over(e, timeout))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let to = self.buffers.input_append_buf();
        let n = end!(self, e => {
            e.set_read_timeout(limit(timeout))?;
            e.read(to)
        })
        .map_err(|e| over(e, timeout))?;
        self.buffers.input_appended(n);
        Ok(n > 0)
    }

    fn is_open(&mut self) -> bool {
        // (nothing may have come by itself, and the other end must still be there)
        end!(self, e => {
            let quiet = e.set_nonblocking(true).is_ok()
                && matches!(e.read(&mut [0]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock);
            e.set_nonblocking(false).is_ok() && quiet
        })
    }
}

// ---- a computer that has Tailscale itself ----

fn in_tailscale(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.octets()[0] == 100 && a.octets()[1] & 0xc0 == 64,
        IpAddr::V6(a) => a.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

fn at_home(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => a.is_private(),
        IpAddr::V6(a) => a.segments()[0] & 0xfe00 == 0xfc00,
    }
}

/// When the computer is in Tailscale already and that brings us there, ours isn't needed. It only counts when
/// the connection really goes out that way, to a device of it or to a home network behind one.
fn by_the_computers_own(host: &str, port: u16) -> Option<TcpStream> {
    let there = std::fs::read_dir("/sys/class/net").ok()?.flatten();
    let there = there
        .map(|d| d.file_name())
        .any(|n| n.to_string_lossy().starts_with("tailscale"));
    if !there {
        return None;
    }
    (host, port).to_socket_addrs().ok()?.find_map(|to| {
        if !in_tailscale(to.ip()) && !at_home(to.ip()) {
            return None;
        }
        let c = TcpStream::connect_timeout(&to, Duration::from_secs(3)).ok()?;
        let _ = c.set_nodelay(true);
        keep_alive(&c);
        in_tailscale(c.local_addr().ok()?.ip()).then_some(c)
    })
}

/// Does the computer's own Tailscale bring us to that address, so that a browser gets there too?
pub fn by_itself(url: &str) -> bool {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return false;
    };
    let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
        Some("http") => 80,
        _ => 443,
    });
    by_the_computers_own(host(&uri), port).is_some()
}

/// Is that an address that only exists in a Tailscale? (Others may be in one, too.)
pub fn surely(host: &str) -> bool {
    host.to_lowercase().ends_with(".ts.net") || host.parse().is_ok_and(in_tailscale)
}

// ---- our program ----

/// Where its keys are. They're what makes it this person's device.
fn keys() -> PathBuf {
    crate::core::app_dir().join("tailscale")
}

fn socket() -> PathBuf {
    let run = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    match run.filter(|d| d.is_absolute() && d.is_dir()) {
        Some(d) => d.join("drivedeck/tailnet.sock"),
        None => keys().join("tailnet.sock"),
    }
}

const NAME: &str = "drivedeck-tailnet";

/// The program, and what comes first after its name.
fn program() -> Option<(PathBuf, Option<&'static str>)> {
    if let Some(p) = std::env::var_os("DRIVEDECK_TAILNET") {
        return Some((p.into(), None));
    }
    // (what's inside an AppImage is only there while it runs: it's started as one of its own)
    if let Some(p) = std::env::var_os("APPIMAGE") {
        return Some((p.into(), Some("--tailnet")));
    }
    ours(NAME).map(|p| (p, None))
}

/// Where the packages put it: "/usr/libexec/drivedeck" for a "/usr/bin/drivedeck", in an AppImage too. (Beside
/// the app when it was built by hand. Either app's will do.)
fn ours(name: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let bin = exe.parent()?;
    let beside = bin.join(name);
    let all =
        ["drivedeck", "drivedeck-photos"].map(|app| bin.join("../libexec").join(app).join(name));
    std::iter::once(beside).chain(all).find(|p| p.is_file())
}

fn device_name() -> String {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    format!("drivedeck-{}", name.trim())
}

/// Starts it, beside whoever asked: it goes on when that one ends, and a sync service that's stopped
/// doesn't take it along. It sees to it by itself that there's only one.
fn start() -> Result<(), Why> {
    let (program, first) = program().ok_or(Why::Broken)?;
    let mut line: Vec<std::ffi::OsString> = vec![program.into()];
    line.extend(first.map(Into::into));
    for (k, v) in [
        ("--dir", keys().into_os_string()),
        ("--socket", socket().into()),
        ("--name", device_name().into()),
    ] {
        line.extend([k.into(), v]);
    }
    if let Some(at) = std::env::var_os("DRIVEDECK_TAILNET_CONTROL") {
        line.extend(["--control".into(), at]);
    }
    let quiet = |c: &mut Command| {
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    };
    let mut c = Command::new("systemd-run");
    c.args(["--user", "--quiet", "--collect", "--unit=drivedeck-tailnet"]);
    c.arg("--description=DriveDeck's own Tailscale connection");
    for k in [
        "HTTPS_PROXY",
        "https_proxy",
        "NO_PROXY",
        "no_proxy",
        "SSL_CERT_FILE",
    ] {
        if std::env::var_os(k).is_some() {
            c.arg(format!("--setenv={k}"));
        }
    }
    c.arg("--").args(&line);
    quiet(&mut c);
    if c.status().is_ok_and(|s| s.success()) {
        return Ok(());
    }
    // (no systemd for this person, or another one was quicker)
    if UnixStream::connect(socket()).is_ok() {
        return Ok(());
    }
    let mut c = Command::new(&line[0]);
    c.args(&line[1..]);
    quiet(&mut c);
    use std::os::unix::process::CommandExt;
    c.process_group(0);
    let mut child = c.spawn().map_err(|_| Why::Broken)?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// The way in, started if need be.
fn enter() -> Result<UnixStream, Why> {
    // (many connections at once start it once)
    static ONE: Mutex<()> = Mutex::new(());
    let at = socket();
    if let Ok(c) = UnixStream::connect(&at) {
        return Ok(c);
    }
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(c) = UnixStream::connect(&at) {
        return Ok(c);
    }
    start()?;
    let since = Instant::now();
    while since.elapsed() < Duration::from_secs(5) {
        if let Ok(c) = UnixStream::connect(&at) {
            return Ok(c);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(Why::Broken)
}

/// Says one line and hears one: what came after "OK", and the line itself, which goes on from there.
fn ask(what: &str, most: Duration) -> Result<(UnixStream, String), Why> {
    let mut c = enter()?;
    c.set_read_timeout(Some(most)).map_err(|_| Why::Broken)?;
    writeln!(c, "{what}").map_err(|_| Why::Broken)?;
    // (letter by letter: what comes after the line belongs to someone else)
    let mut said = Vec::new();
    let mut b = [0];
    while said.len() < 4096 {
        match c.read(&mut b) {
            Ok(1) if b[0] == b'\n' => break,
            Ok(1) => said.push(b[0]),
            Ok(_) => return Err(Why::Broken),
            Err(_) => return Err(Why::Offline),
        }
    }
    let said = String::from_utf8_lossy(&said).into_owned();
    let mut words = said.split(' ');
    match words.next() {
        Some("OK") => {
            c.set_read_timeout(None).map_err(|_| Why::Broken)?;
            Ok((c, words.next().unwrap_or_default().into()))
        }
        Some("NO") => Err(Why::from(words.next().unwrap_or_default())),
        _ => Err(Why::Broken),
    }
}

/// How it is with Tailscale, for the settings and the sign-in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// None: connected.
    pub why: Option<Why>,
    /// Where to sign in, in any browser: Tailscale's own page, or the approval of the device.
    pub page: Option<String>,
    /// "drivedeck-laptop.example.ts.net", who it belongs to, and when that has to be said again.
    pub device: String,
    pub person: String,
    pub expires: String,
}

fn status_of(line: &str) -> Option<Status> {
    let v: Value = serde_json::from_str(line).ok()?;
    let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let state = text("state");
    // (what's opened in the browser is a web page, and nothing else)
    let page = Some(text("page")).filter(|p| p.starts_with("https://"));
    Some(Status {
        why: (state != "connected").then(|| Why::from(&state)),
        page,
        device: text("device"),
        person: text("person"),
        expires: text("expires"),
    })
}

fn tell(what: &str) -> Result<Status, Why> {
    let mut c = enter()?;
    let _ = c.set_read_timeout(Some(Duration::from_secs(30)));
    writeln!(c, "{what}").map_err(|_| Why::Broken)?;
    let mut line = String::new();
    BufReader::new(c)
        .read_line(&mut line)
        .map_err(|_| Why::Offline)?;
    status_of(&line).ok_or(Why::Broken)
}

/// How it is now. Starts it if need be, so only for someone who uses it (`known`).
pub fn status() -> Result<Status, Why> {
    tell("STATUS")
}

/// For `drivedeck --tailnet`: becomes the program that an AppImage has inside. Only comes back if it can't.
pub fn become_it(args: &[String]) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    match ours(NAME) {
        Some(p) => Command::new(p).args(args).exec(),
        None => std::io::ErrorKind::NotFound.into(),
    }
}

/// Has this computer been signed in before?
pub fn known() -> bool {
    keys().join("tailscaled.state").exists()
}

/// Starts signing in: `page` is to be opened. It's done when `status` says so.
pub fn sign_in() -> Result<Status, Why> {
    tell("SIGNIN")
}

/// Takes this device out of the person's Tailscale.
pub fn sign_out() -> Result<(), Why> {
    ask("SIGNOUT", Duration::from_secs(20)).map(|_| ())
}

/// An entrance for a browser window of its own, there until this is dropped.
pub struct Entrance {
    pub port: u16,
    _line: UnixStream,
}

pub fn entrance() -> Result<Entrance, Why> {
    let (line, port) = ask("BROWSER", Duration::from_secs(20))?;
    let port = port.trim().parse().map_err(|_| Why::Broken)?;
    Ok(Entrance { port, _line: line })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_helper_says_is_understood() {
        let s = status_of(r#"{"protocol":1,"state":"signin","page":"https://login.example/a/1"}"#)
            .unwrap();
        assert_eq!(s.why, Some(Why::SignIn));
        assert_eq!(s.page.as_deref(), Some("https://login.example/a/1"));
        let s = status_of(
            r#"{"protocol":9,"state":"connected","page":"file:///etc/passwd","device":"d.t.net"}"#,
        )
        .unwrap();
        assert_eq!((s.why, s.page, s.device.as_str()), (None, None, "d.t.net"));
        assert_eq!(status_of("NO unknown nonsense"), None);
    }

    #[test]
    fn only_what_is_tailscales_counts_as_that() {
        let is = |s: &str| in_tailscale(s.parse().unwrap());
        assert!(is("100.64.0.1") && is("100.127.255.255") && is("fd7a:115c:a1e0::1"));
        assert!(!is("100.63.0.1") && !is("100.128.0.1") && !is("192.168.1.2") && !is("fd00::1"));
    }

    #[test]
    fn a_reason_is_found_again_in_what_failed() {
        assert_eq!(why(&Why::SignIn.into()), Some(Why::SignIn));
        assert_eq!(why(&ureq::Error::HostNotFound), None);
    }
}
