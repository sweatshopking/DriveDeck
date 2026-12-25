//! Nextcloud, as DriveDeck and DriveDeck Photos use it: signing in on the server's own page, what's
//! in the account and what changed, uploads, its recycle bin, earlier versions, favourites, and links.
//!
//! Every server is another one, so what it can do is asked of it (`can`). Nothing here writes over or
//! deletes anything unless it's still what the caller saw (its ETag), and no name that's taken is ever
//! replaced. Whoever asks gets what the server said, or why not in words (`No`).

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use quick_xml::events::Event;
use serde_json::{Value, json};
use ureq::http::{Method, Request, Response};
use ureq::unversioned::transport::{ConnectProxyConnector, Connector, TcpConnector};

use crate::cloud::{No, Silence};
use crate::graph::enc;
use crate::tr;
pub use crate::trust::{Shown, Wrong};

mod desk;
pub mod timemachine;

type Got<T> = Result<T, No>;

// ---- accounts ----

/// Someone's account on a server. It's signed in with a password made for this app alone, which can be
/// taken back on the server's page of devices at any time. Their own password is never seen here.
#[derive(Clone, PartialEq, Eq)]
pub struct Account {
    /// `https://cloud.example.com/nextcloud`, without a slash at the end.
    pub server: String,
    /// What it's signed in with, and who that is on the server: most often the same, but not with an
    /// e-mail address.
    pub login: String,
    pub user: String,
    /// What people call themselves there.
    pub name: String,
    /// The certificate that was said yes to (its fingerprint), when no authority vouches for it.
    pub certificate: Option<String>,
    /// It's only on Tailscale, and reached with a connection of the apps' own (see `tailnet`).
    pub tailscale: bool,
    password: String,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Account").field(&self.id()).finish()
    }
}

const ID: &str = "nextcloud:";

/// Is that the id of a Nextcloud account?
pub fn is_id(id: &str) -> bool {
    id.starts_with(ID)
}

/// Where the accounts are kept, for both apps.
pub fn dir() -> PathBuf {
    crate::core::app_dir().join("nextcloud")
}

/// A file name for any text, and never the same for two.
fn file_name(text: &str) -> String {
    let short: String = enc(text).chars().take(80).collect();
    let sum = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    format!("{short}-{sum:016x}")
}

/// Things of one name don't go to the recycle bin within one second: Nextcloud files them there by name and second, and
/// throws away what's there under both already. (Hold it until the server has answered.)
pub struct BinTurn(String);

impl BinTurn {
    /// `path`: what's to be deleted. Waits when one of that name was only just deleted, or is being deleted.
    pub fn of(path: &str) -> Self {
        let path = path.trim_end_matches('/');
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        loop {
            let mut all = Self::all();
            let free = match all.get(&name) {
                None => true,
                Some(Some(at)) => at.elapsed() > Self::APART,
                Some(None) => false,
            };
            if free {
                all.insert(name.clone(), None);
                return BinTurn(name);
            }
            drop(all);
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// (from one answer to the next question, so that the server's clock shows another second)
    const APART: Duration = Duration::from_millis(1050);

    /// When it was answered last, by name. None: it's being asked.
    fn all() -> std::sync::MutexGuard<'static, HashMap<String, Option<std::time::Instant>>> {
        static ALL: OnceLock<Mutex<HashMap<String, Option<std::time::Instant>>>> = OnceLock::new();
        let all = ALL.get_or_init(Default::default);
        all.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for BinTurn {
    fn drop(&mut self) {
        let mut all = Self::all();
        all.retain(|_, at| at.is_none_or(|t| t.elapsed() <= Self::APART));
        all.insert(std::mem::take(&mut self.0), Some(std::time::Instant::now()));
    }
}

impl Account {
    /// The same for as long as it's this person on this server, also after signing in again.
    pub fn id(&self) -> String {
        let server = self.server.split_once("://").map_or("", |s| s.1);
        format!("{ID}{}@{server}", self.user)
    }

    /// "cloud.example.com".
    pub fn host(&self) -> &str {
        host_of(&self.server)
    }

    /// Its folder on this computer: the sign-in, and what the apps keep about it.
    pub fn folder(&self) -> PathBuf {
        dir().join(file_name(&self.id()))
    }

    fn file(&self) -> PathBuf {
        self.folder().join("account.json")
    }

    /// Keeps it on this computer, for this person's eyes only.
    pub fn keep(&self) -> std::io::Result<()> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = self.file();
        crate::core::create_private_dir(&self.folder())?;
        // (there and private before anything is in it: what's written over it stays so)
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
        {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let all = json!({"server": self.server, "login": self.login, "user": self.user, "name": self.name,
            "certificate": self.certificate, "tailscale": self.tailscale, "password": self.password});
        crate::core::atomic_write(&file, all.to_string().as_bytes())?;
        Ok(())
    }

    fn read(file: &Path) -> Option<Self> {
        let v: Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        let text = |k: &str| v[k].as_str().map(String::from);
        let a = Account {
            server: text("server")?,
            login: text("login")?,
            user: text("user")?,
            name: text("name").unwrap_or_default(),
            certificate: text("certificate"),
            tailscale: v["tailscale"].as_bool() == Some(true),
            password: text("password")?,
        };
        a.meet();
        Some(a)
    }

    /// The certificate that was said yes to is fine for this server.
    fn meet(&self) {
        if let Some(c) = &self.certificate {
            crate::trust::trust(self.host(), c);
        }
        if self.tailscale {
            crate::tailnet::through(self.host(), true);
        }
    }

    /// Which of the two apps uses it: neither takes it away from the other (see `sign_out`). `app` is a
    /// short name, always the same one for each: "drivedeck", "photos".
    pub fn used_by(&self, app: &str, on: bool) {
        let mark = self.folder().join(format!("used-by-{app}"));
        if !on {
            let _ = std::fs::remove_file(mark);
        } else if self.file().exists() && !mark.exists() {
            let _ = std::fs::write(mark, "");
        }
    }

    /// Does the other app use it?
    /// Whether it's here, and that app is signed in with it.
    pub fn is_used_by(&self, app: &str) -> bool {
        self.file().exists() && self.folder().join(format!("used-by-{app}")).exists()
    }
    pub fn used_by_others(&self, app: &str) -> bool {
        let mine = format!("used-by-{app}");
        std::fs::read_dir(self.folder())
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                n.starts_with("used-by-") && n != mine
            })
    }

    /// `app` doesn't want it any more. If the other one does, that's all: false. Else it's taken off this
    /// computer, and the server is told that its password isn't needed any more. (When it can't be
    /// reached that password stays on its list of devices.) What an app keeps of its own in the
    /// account's folder is its own to remove.
    pub fn sign_out(&self, app: &str) -> bool {
        self.used_by(app, false);
        if self.used_by_others(app) {
            return false;
        }
        self.give_up();
        let _ = std::fs::remove_file(self.file());
        // (while the account's settings stay, somebody may sign in to it again, and want to undo that)
        if !self.folder().join("config").exists() {
            let _ = std::fs::remove_file(self.folder().join(timemachine::WENT_BACK));
        }
        let _ = std::fs::remove_dir(self.folder());
        true
    }

    /// Whether both are the one device on the server's list.
    pub fn same_sign_in(&self, other: &Self) -> bool {
        (&self.server, &self.login, &self.password)
            == (&other.server, &other.login, &other.password)
    }

    /// Tells the server that this password isn't needed any more.
    pub fn give_up(&self) {
        let _ = self
            .ask(
                Method::DELETE,
                &format!("{}/ocs/v2.php/core/apppassword", self.server),
            )
            .map(|r| r.header("OCS-APIRequest", "true"))
            .and_then(|r| send(r, &[]));
    }

    /// For what isn't here: how its server is asked (with its certificate, and without following it
    /// elsewhere), and what the Authorization header says. Only ever to `server`.
    pub fn connection(&self) -> (ureq::Agent, String) {
        let key = base64(format!("{}:{}", self.login, self.password).as_bytes());
        (agent(), format!("Basic {key}"))
    }

    fn ask(&self, how: Method, url: &str) -> Got<ureq::http::request::Builder> {
        // (the sign-in goes along: only ever to this server)
        if !url.starts_with(&format!("{}/", self.server)) {
            return Err(strange());
        }
        Ok(Request::builder()
            .method(how)
            .uri(url)
            .header("Authorization", self.connection().1))
    }

    fn dav(&self, how: &str, url: &str) -> Got<ureq::http::request::Builder> {
        self.ask(method(how), url)
    }

    /// The address of something in it: "Trips/a b.jpg", or "" for all of it.
    fn at(&self, path: &str) -> String {
        format!(
            "{}/remote.php/dav/files/{}/{}",
            self.server,
            enc(&self.user),
            in_address(path)
        )
    }

    fn bin(&self) -> String {
        format!(
            "{}/remote.php/dav/trashbin/{}",
            self.server,
            enc(&self.user)
        )
    }

    /// Its recycle bin, for a browser.
    pub fn bin_page(&self) -> String {
        format!("{}/index.php/apps/files/trashbin", self.server)
    }

    /// A file or folder of it, for a browser.
    pub fn page_of(&self, id: &str) -> String {
        format!("{}/index.php/f/{}", self.server, enc(id))
    }
}

/// All accounts on this computer, always in the same order. (Read each time: the other app may have
/// signed one in again a moment ago.)
pub fn accounts() -> Vec<Account> {
    let mut all: Vec<Account> = std::fs::read_dir(dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|d| Account::read(&d.path().join("account.json")))
        .collect();
    all.sort_by_key(|a| a.id());
    all
}

pub fn account(id: &str) -> Option<Account> {
    accounts().into_iter().find(|a| a.id() == id)
}

fn base64(b: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for three in b.chunks(3) {
        let n = three.iter().fold(0u32, |n, b| n << 8 | u32::from(*b)) << (8 * (3 - three.len()));
        for i in 0..4 {
            out.push(match i <= three.len() {
                true => LETTERS[(n >> (18 - 6 * i) & 63) as usize] as char,
                false => '=',
            });
        }
    }
    out
}

fn in_address(path: &str) -> String {
    let parts: Vec<String> = path.split('/').map(enc).collect();
    parts.join("/")
}

/// "%20" and the like as they were.
fn decoded(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let two = (b[i] == b'%')
            .then(|| s.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(two.unwrap_or(b[i]));
        i += if two.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn host_of(server: &str) -> &str {
    let rest = server.split_once("://").map_or(server, |s| s.1);
    let host = rest.split('/').next().unwrap_or_default();
    match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    }
}

/// The folder in it that Nextcloud's own app keeps on this computer: all of the account, not a part.
pub fn synced_folder(a: &Account) -> Option<PathBuf> {
    app_settings().find_map(|t| synced_in(&t, a))
}

/// The settings of Nextcloud's own app, installed one way or the other.
fn app_settings() -> impl Iterator<Item = String> {
    let home = crate::core::home();
    [
        crate::core::config_home().join("Nextcloud/nextcloud.cfg"),
        home.join(".var/app/com.nextcloud.desktopclient.nextcloud/config/Nextcloud/nextcloud.cfg"),
    ]
    .into_iter()
    .filter_map(|f| std::fs::read_to_string(f).ok())
}

/// Every folder that Nextcloud's own app syncs on this computer, whatever the account.
pub fn app_folders() -> Vec<PathBuf> {
    app_settings().flat_map(|t| folders_in(&t)).collect()
}

fn folders_in(cfg: &str) -> Vec<PathBuf> {
    cfg.lines()
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| k.contains("\\Folders") && k.trim().ends_with("\\localPath"))
        .map(|(_, v)| PathBuf::from(plain(v.trim())))
        .filter(|d| d.is_absolute())
        .collect()
}

fn synced_in(cfg: &str, a: &Account) -> Option<PathBuf> {
    let all: HashMap<String, String> = cfg
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), plain(v.trim())))
        .collect();
    let same = |url: &str| {
        let bare = |u: &str| {
            let u = u.split_once("://").map_or(u, |s| s.1);
            u.trim_end_matches('/').to_lowercase()
        };
        bare(url) == bare(&a.server)
    };
    let mut found: Vec<&String> = all
        .iter()
        .filter(|(k, v)| k.contains("\\Folders") && k.ends_with("\\targetPath") && *v == "/")
        .filter(|(k, _)| {
            let of = |what: &str| {
                let n = k.split('\\').next().unwrap_or_default();
                all.get(&format!("{n}\\{what}"))
            };
            let who = of("dav_user").or(of("http_user")).or(of("webflow_user"));
            of("url").is_some_and(|u| same(u)) && who.is_some_and(|w| *w == a.user || *w == a.login)
        })
        .filter_map(|(k, _)| all.get(&k.replace("\\targetPath", "\\localPath")))
        .collect();
    found.sort();
    let dir = PathBuf::from(found.first()?);
    (dir.is_absolute() && dir.is_dir()).then_some(dir)
}

/// A value as Qt writes it in its settings: in quotes when it needs them, letters as "\xe9".
fn plain(v: &str) -> String {
    let v = v
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(v);
    let mut out = String::new();
    let mut rest = v.chars().peekable();
    while let Some(c) = rest.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match rest.next() {
            Some('x') => {
                let mut n = 0;
                while let Some(d) = rest.peek().and_then(|c| c.to_digit(16)) {
                    n = n * 16 + d;
                    rest.next();
                    if n > 0xffff {
                        break;
                    }
                }
                out.push(char::from_u32(n).unwrap_or('\u{fffd}'));
            }
            Some(c) => out.push(c),
            None => {}
        }
    }
    out
}

// ---- asking ----

/// How much of a file goes in one piece, and what goes in one go. (Proxies often take no more than
/// 100 MB; the pieces of some storages can't be smaller than 5.)
const PIECE: u64 = 10 << 20;

/// As much as a list may be long: hundreds of thousands of files in one folder.
const LIST: u64 = 2 << 30;

/// Connections are kept for a while, but only as long as each server is reached the way it was.
fn agent() -> ureq::Agent {
    static AGENT: std::sync::Mutex<Option<(usize, ureq::Agent)>> = std::sync::Mutex::new(None);
    let mut is = AGENT.lock().unwrap_or_else(|e| e.into_inner());
    let turns = crate::tailnet::turns();
    match &*is {
        Some((t, a)) if *t == turns => a.clone(),
        _ => is.insert((turns, new_agent())).1.clone(),
    }
}

fn new_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        // (a small server at home may think for long, or have to wake its drive)
        .timeout_recv_response(Some(Duration::from_secs(if cfg!(test) { 3 } else { 120 })))
        .http_status_as_error(false)
        .allow_non_standard_methods(true)
        // (the sign-in goes along, and a list can't be asked for again as something else)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .max_idle_connections(16)
        .max_idle_connections_per_host(8)
        .build();
    let connector =
        ().chain(crate::tailnet::Way)
            .chain(ConnectProxyConnector::default())
            .chain(TcpConnector::default())
            .chain(crate::trust::Secure)
            .chain(Silence(Duration::from_secs(if cfg!(test) {
                1
            } else {
                60
            })));
    ureq::Agent::with_parts(config, connector, crate::tailnet::Names::default())
}

fn unreachable() -> No {
    No {
        status: 0,
        wait: None,
        words: tr!(
            "Couldn't reach your Nextcloud server. Check that it's on and that you're connected, and try again."
        ),
    }
}

fn strange() -> No {
    No {
        status: 1,
        wait: None,
        words: tr!("The Nextcloud server sent an unexpected reply. Try again later."),
    }
}

/// What the server's numbers mean to people.
pub fn words(status: u16) -> String {
    match status {
        300..=399 => {
            tr!("The Nextcloud server has another address now. Connect it again with that one.")
        }
        401 => tr!("The Nextcloud server no longer accepts this sign-in. Connect it again."),
        403 => tr!("The Nextcloud server doesn't allow that here."),
        404 => tr!("It isn't on the Nextcloud server any more. It may have been moved or deleted."),
        409 => tr!("The folder isn't on the Nextcloud server any more."),
        412 => tr!("It was changed on the Nextcloud server meanwhile."),
        413 => tr!("The Nextcloud server doesn't take files that big."),
        423 => tr!("Someone is using it on the Nextcloud server just now. Try again later."),
        429 => tr!("The Nextcloud server is busy. Try again in a minute."),
        503 => tr!("The Nextcloud server is being looked after, or is too busy. Try again later."),
        507 => tr!("There's no room left on the Nextcloud server."),
        _ => tr!("The Nextcloud server couldn't do that ({}).", status),
    }
}

/// A text about OneDrive (already in the person's language), about Nextcloud: what's said of one is nearly
/// always so for the other, in the same words.
pub fn named(text: &str) -> String {
    let mut t = text.to_string();
    // (French and Italian shorten a word before a vowel, Spanish changes one, and Turkish endings follow
    // the last vowel)
    for (from, to) in [
        ("d'OneDrive", "de Nextcloud"),
        ("d\u{2019}OneDrive", "de Nextcloud"),
        ("l'OneDrive", "Nextcloud"),
        ("l\u{2019}OneDrive", "Nextcloud"),
        (" u OneDrive", " o Nextcloud"),
        ("OneDrive'\u{131}", "Nextcloud'u"),
        ("OneDrive\u{2019}\u{131}", "Nextcloud\u{2019}u"),
        ("OneDrive", "Nextcloud"),
    ] {
        t = t.replace(from, to);
    }
    for (from, to) in [
        ("un\u{131}z\u{131}", "unuzu"),
        ("un\u{131}z", "unuz"),
        ("un\u{131}", "unu"),
    ] {
        for mark in ["'", "\u{2019}"] {
            t = t.replace(
                &format!("Nextcloud{mark}{from}"),
                &format!("Nextcloud{mark}{to}"),
            );
        }
    }
    t
}

fn method(name: &str) -> Method {
    Method::from_bytes(name.as_bytes()).unwrap_or(Method::GET)
}

fn send(ask: ureq::http::request::Builder, body: &[u8]) -> Got<Response<ureq::Body>> {
    let ask = ask.body(body).map_err(|_| strange())?;
    checked(agent().run(ask).map_err(no_answer)?)
}

/// Why nothing came back, as far as that's known.
fn no_answer(e: ureq::Error) -> No {
    let why = crate::tailnet::why(&e).map(|w| w.words());
    No {
        words: why
            .or_else(|| Some(crate::trust::why(&e)?.words()))
            .unwrap_or_else(|| unreachable().words),
        ..unreachable()
    }
}

fn checked(resp: Response<ureq::Body>) -> Got<Response<ureq::Body>> {
    let status = resp.status().as_u16();
    if status < 300 {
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
        words: words(status),
    })
}

fn all_of(resp: Response<ureq::Body>) -> Got<Value> {
    resp.into_body()
        .with_config()
        .limit(16 << 20)
        .read_json()
        .map_err(|_| strange())
}

// ---- finding a server ----

/// A server that's there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// Its address, as it's asked from now on.
    pub at: String,
    pub version: String,
    /// The certificate that was said yes to.
    pub certificate: Option<String>,
}

impl Server {
    /// Whoever is on the same network could read all that goes there, the sign-in too.
    pub fn open_to_all(&self) -> bool {
        // (what goes through Tailscale is private whatever the server does)
        self.at.starts_with("http://") && !crate::tailnet::goes_through(host_of(&self.at))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum NoServer {
    /// Its certificate isn't trusted: it can be, once the person said so.
    Certificate(String, Shown),
    /// Why not, in words.
    Words(String),
}

/// What people type or copy ("cloud.example.com/index.php/apps/files/?dir=/"), as a server's address.
/// It's only ever asked over an open line when "http://" was typed.
pub fn address(typed: &str) -> Option<String> {
    let t = typed.trim();
    let (how, rest) = match t.split_once("://") {
        Some((h, r)) if h.eq_ignore_ascii_case("http") => ("http", r),
        Some((h, r)) if h.eq_ignore_ascii_case("https") => ("https", r),
        Some(_) => return None,
        None => ("https", t),
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let mut rest = rest.to_string();
    for page in [
        "/index.php",
        "/apps/",
        "/login",
        "/remote.php",
        "/ocs/",
        "/s/",
        "/f/",
        "/settings/",
        "/status.php",
    ] {
        if let Some(at) = rest.find(page) {
            rest.truncate(at);
        }
    }
    let rest = rest.trim_end_matches('/');
    let host = rest.split('/').next().unwrap_or_default();
    let fine = !host.is_empty()
        // (a name and password in an address would be sent along)
        && !rest.contains(['@', ' ', '\\', '"', '<', '>'])
        && !rest.chars().any(char::is_control);
    fine.then(|| format!("{how}://{}{}", host.to_lowercase(), &rest[host.len()..]))
}

/// Whose address that is: "cloud.example.com".
pub fn typed_host(typed: &str) -> Option<String> {
    address(typed).map(|a| host_of(&a).to_string())
}

/// The server at an address as someone typed it. Many at home have no "https://", and few people know: when
/// none was said and there's nothing at the private one, the open one is tried. (`open_to_all` then says so:
/// nothing of theirs is sent before they were asked.)
pub fn look_for(typed: &str) -> Result<Server, NoServer> {
    let at = address(typed).ok_or_else(|| NoServer::Words(nothing_there()))?;
    match look_up(&at, None) {
        Err(NoServer::Words(why)) if !typed.contains("://") => {
            look_up(&at.replacen("https://", "http://", 1), None).map_err(|e| match e {
                NoServer::Words(_) => NoServer::Words(why),
                shown => shown,
            })
        }
        r => r,
    }
}

/// Is there a Nextcloud at this address (from `address`)? `certificate`: the one that was said yes to.
pub fn look_up(at: &str, certificate: Option<&str>) -> Result<Server, NoServer> {
    let host = host_of(at).to_string();
    if let Some(c) = certificate {
        crate::trust::trust(&host, c);
    }
    crate::trust::forget_shown(&host);
    let mut at = at.to_string();
    // (it may send on to where it really is: that's where it's asked from then on)
    for _ in 0..5 {
        let ask = Request::builder().uri(format!("{at}/status.php")).body(());
        let ask = ask.map_err(|_| NoServer::Words(nothing_there()))?;
        let resp = match agent().run(ask) {
            Ok(r) => r,
            Err(_) => {
                return Err(match crate::trust::shown(host_of(&at)) {
                    Some(s) => NoServer::Certificate(at, s),
                    None => NoServer::Words(tr!(
                        "Couldn't reach that address. Check that it's right and that the server is on."
                    )),
                });
            }
        };
        let status = resp.status().as_u16();
        if (300..400).contains(&status) {
            let to = resp.headers().get("location").and_then(|l| l.to_str().ok());
            let to = to.and_then(|l| elsewhere(&at, l));
            match to {
                // (never from a private line to an open one)
                Some(new)
                    if new != at && (new.starts_with("https://") || at.starts_with("http://")) =>
                {
                    // (a short name for one in a Tailscale sends on to its full one, which is nowhere else)
                    let next = host_of(&new);
                    if crate::tailnet::goes_through(host_of(&at)) && crate::tailnet::surely(next) {
                        crate::tailnet::through(next, true);
                    }
                    at = new;
                    continue;
                }
                _ => return Err(NoServer::Words(nothing_there())),
            }
        }
        let said: Value = resp
            .into_body()
            .with_config()
            .limit(1 << 20)
            .read_json()
            .unwrap_or_default();
        if said["maintenance"].as_bool() == Some(true) {
            return Err(NoServer::Words(words(503)));
        }
        if said["installed"].as_bool() != Some(true) {
            return Err(NoServer::Words(nothing_there()));
        }
        let version = said["versionstring"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let product = said["productname"].as_str().unwrap_or_default();
        if product.to_lowercase().contains("owncloud") || first_number(&version) < 20 {
            return Err(NoServer::Words(tr!(
                "That server is an ownCloud or a very old Nextcloud, which isn't supported."
            )));
        }
        // (the sync program is another one, which only knows what's saved: also when the yes was for an earlier try)
        let agreed = match at.starts_with("https://") {
            true => crate::trust::agreed_to(host_of(&at)),
            false => None,
        };
        return Ok(Server {
            at,
            version,
            certificate: agreed.or(certificate.map(String::from)),
        });
    }
    Err(NoServer::Words(nothing_there()))
}

fn first_number(version: &str) -> u32 {
    version
        .split('.')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn nothing_there() -> String {
    tr!(
        "There's no Nextcloud at that address. Copy it from your browser while your files are open there."
    )
}

/// Where a server's own page said that its status is.
fn elsewhere(at: &str, to: &str) -> Option<String> {
    let full = match to {
        t if t.starts_with("//") => format!("{}:{t}", at.split(':').next()?),
        t if t.starts_with('/') => {
            let (how, rest) = at.split_once("://")?;
            format!("{how}://{}{t}", rest.split('/').next()?)
        }
        t => t.to_string(),
    };
    address(&full)
}

/// Someone is signing in, on the server's own page.
#[derive(Clone)]
pub struct SigningIn {
    /// To be opened in the browser.
    pub page: String,
    server: Server,
    app: String,
    token: String,
    /// Access was granted, which the server tells only once. Who it's for may have to be asked for again.
    granted: std::sync::Arc<std::sync::Mutex<Option<Account>>>,
}

/// Starts signing in. `app`: what the server calls it, on that page and in its list of devices.
pub fn sign_in(server: &Server, app: &str) -> Got<SigningIn> {
    let ask = Request::builder()
        .method(Method::POST)
        .uri(format!("{}/index.php/login/v2", server.at))
        .header("User-Agent", app);
    let v = all_of(send(ask, &[])?)?;
    let text = |v: &Value| v.as_str().map(String::from).ok_or_else(strange);
    let page = text(&v["login"])?;
    // (what's opened in the browser is a web page, and nothing else)
    if !(page.starts_with("https://") || page.starts_with("http://")) {
        return Err(strange());
    }
    let page = kept_private(page, &server.at);
    Ok(SigningIn {
        page,
        server: server.clone(),
        app: app.into(),
        token: text(&v["poll"]["token"])?,
        granted: Default::default(),
    })
}

/// Many servers behind a proxy don't know that they're reached over a private line, and give their
/// addresses as open ones: a password would be typed into that.
fn kept_private(page: String, server: &str) -> String {
    match page.strip_prefix("http://") {
        Some(rest) if server.starts_with("https://") && host_of(&page) == host_of(server) => {
            format!("https://{rest}")
        }
        _ => page,
    }
}

impl SigningIn {
    /// Has it been done? To be asked every other second or so, for up to 20 minutes. It's only told
    /// once, and isn't kept here: that's `keep`. (After an error it can be asked again.)
    pub fn done(&self) -> Got<Option<Account>> {
        let text = |v: &Value| v.as_str().map(String::from).ok_or_else(strange);
        let mut granted = self.granted.lock().unwrap_or_else(|e| e.into_inner());
        if granted.is_none() {
            // (its own idea of its address may be one that can't be reached from here: ours can)
            let ask = Request::builder()
                .method(Method::POST)
                .uri(format!("{}/index.php/login/v2/poll", self.server.at))
                .header("User-Agent", &self.app)
                .header("Content-Type", "application/x-www-form-urlencoded");
            let v = match send(ask, format!("token={}", enc(&self.token)).as_bytes()) {
                Err(e) if e.status == 404 => return Ok(None),
                r => all_of(r?)?,
            };
            *granted = Some(Account {
                server: self.server.at.clone(),
                login: text(&v["loginName"])?,
                user: String::new(),
                name: String::new(),
                certificate: self.server.certificate.clone(),
                tailscale: crate::tailnet::goes_through(host_of(&self.server.at)),
                password: text(&v["appPassword"])?,
            });
        }
        let mut a = granted.clone().expect("just put there");
        // (that password is only told once: a moment without a network doesn't lose it)
        let who = a.ocs(Method::GET, "cloud/user", &[])?;
        a.user = text(&who["id"])?;
        let name = [&who["displayname"], &who["display-name"]];
        a.name = name
            .iter()
            .find_map(|n| n.as_str())
            .unwrap_or(&a.user)
            .into();
        *granted = None;
        Ok(Some(a))
    }

    /// Nobody waits for it any more: when access was granted, the server needn't keep that.
    pub fn give_up(&self) {
        let a = self
            .granted
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(a) = a {
            a.give_up();
        }
    }
}

/// What a server can do for this account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Can {
    /// What's deleted goes into a recycle bin (as a rule: see `delete`).
    pub bin: bool,
    /// What's written over is kept as an earlier version.
    pub versions: bool,
    pub links: bool,
    /// A link needs a password there, which these don't have.
    pub links_need_password: bool,
    /// Letters no name may have.
    pub never_in_names: Vec<String>,
    /// The most it takes in one piece.
    pub piece: Option<u64>,
}

impl Account {
    /// One of the server's own questions and answers (its "OCS"): what's in the answer.
    fn ocs(&self, how: Method, what: &str, form: &[(&str, &str)]) -> Got<Value> {
        let mark = if what.contains('?') { '&' } else { '?' };
        let ask = self
            .ask(
                how,
                &format!("{}/ocs/v2.php/{what}{mark}format=json", self.server),
            )?
            .header("OCS-APIRequest", "true")
            .header("Accept", "application/json")
            .header("Content-Type", "application/x-www-form-urlencoded");
        let form: Vec<String> = form
            .iter()
            .map(|(k, v)| format!("{k}={}", enc(v)))
            .collect();
        let ask = ask
            .body(form.join("&").into_bytes())
            .map_err(|_| strange())?;
        let resp = agent().run(ask).map_err(no_answer)?;
        let status = resp.status().as_u16();
        let wait = checked_wait(&resp);
        let v = all_of(resp);
        if status < 300 {
            return Ok(v?["ocs"]["data"].take());
        }
        // (its own reason tells more, like "Password protection is enforced")
        let said = v
            .ok()
            .and_then(|v| Some(v["ocs"]["meta"]["message"].as_str()?.trim().to_string()));
        let words = match said.filter(|m| !m.is_empty() && m.len() <= 300 && status != 401) {
            Some(m) => tr!("{} (The server says: {})", words(status), m),
            None => words(status),
        };
        Err(No {
            status,
            wait,
            words,
        })
    }

    pub fn can(&self) -> Got<Can> {
        let v = self.ocs(Method::GET, "cloud/capabilities", &[])?;
        Ok(can_in(&v["capabilities"]))
    }
}

fn checked_wait(resp: &Response<ureq::Body>) -> Option<Duration> {
    let after = resp.headers().get("retry-after")?.to_str().ok()?;
    Some(Duration::from_secs(
        after.trim().parse::<u64>().ok()?.min(600),
    ))
}

fn can_in(c: &Value) -> Can {
    let (files, share) = (&c["files"], &c["files_sharing"]);
    let on = |v: &Value| v.as_bool().or(v.as_u64().map(|n| n > 0)).unwrap_or(false);
    let public = &share["public"];
    Can {
        bin: on(&files["undelete"]),
        versions: on(&files["versioning"]),
        links: on(&share["api_enabled"]) && on(&public["enabled"]),
        links_need_password: on(&public["password"]["enforced"]),
        never_in_names: files["forbidden_filename_characters"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| c.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_else(|| vec!["/".into(), "\\".into()]),
        piece: files["chunked_upload"]["max_size"]
            .as_u64()
            .filter(|n| *n > 0),
    }
}

// ---- lists ----

/// What a folder's things have to do with the person's own space.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Own,
    /// Someone shared it with them.
    Shared,
    /// A folder of a team.
    Team,
    /// Another place that the server shows as a folder.
    External,
}

/// A file or folder on the server.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Entry {
    /// Stays the same when it's renamed, moved, deleted, and brought back.
    pub id: String,
    /// "Trips/a.jpg"; "" is all of it.
    pub path: String,
    pub folder: bool,
    /// Another one whenever its content changes; a folder's, whenever anything in it does. "": the
    /// server doesn't say.
    pub etag: String,
    pub size: u64,
    /// Unix seconds.
    pub modified: i64,
    pub mime: String,
    /// What may be done with it: D delete, N rename, V move, W write, C and K add files and folders.
    pub may: String,
    pub kind: Kind,
    /// It's the very folder that was shared or connected: "deleting" it only takes it off this account.
    pub mounted_here: bool,
    /// End-to-end encrypted: only Nextcloud's own apps can read what's in it.
    pub locked: bool,
    /// The place it's connected to can't be reached now: nothing is known of what's in it, and its id
    /// isn't one.
    pub away: bool,
    pub favourite: bool,
    pub preview: bool,
    /// The SHA-1 of its content, when whoever put it there told the server.
    pub sha1: Option<String>,
    /// What the server read of a photo: "DateTimeOriginal", "Make", "latitude", "width"…, as it says it.
    pub photo: BTreeMap<String, String>,
}

impl Entry {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or_default()
    }
    pub fn may(&self, what: char) -> bool {
        self.may.contains(what)
    }
}

const PROPS: &str = "<d:resourcetype/><d:getetag/><d:getlastmodified/><d:getcontentlength/><d:getcontenttype/>\
<oc:fileid/><oc:permissions/><oc:favorite/><nc:has-preview/><nc:mount-type/><nc:is-mount-root/><nc:is-encrypted/>\
<oc:checksums/><nc:metadata-photos-exif/><nc:metadata-photos-ifd0/><nc:metadata-photos-gps/><nc:metadata-photos-size/>";
const SPACES: &str =
    r#"xmlns:d="DAV:" xmlns:oc="http://owncloud.org/ns" xmlns:nc="http://nextcloud.org/ns""#;

/// What's said of one thing: its address, and each word of it that the server knows.
type Said = (String, HashMap<String, String>);

/// Reads a list as it comes. One that's cut off is never taken for the whole.
fn read_list(from: impl BufRead, each: &mut dyn FnMut(Said)) -> Got<()> {
    let mut xml = quick_xml::Reader::from_reader(from);
    let (mut buf, mut open): (Vec<u8>, Vec<String>) = (Vec::new(), Vec::new());
    let (mut href, mut status) = (String::new(), String::new());
    let (mut said, mut some) = (HashMap::new(), HashMap::new());
    let mut text = String::new();
    let mut whole = false;
    let name = |n: quick_xml::name::LocalName| String::from_utf8_lossy(n.as_ref()).into_owned();
    // (what's below <prop>, as "metadata-photos-exif/Make")
    let key = |open: &[String]| {
        let at = open.iter().position(|o| o == "prop")?;
        (open.len() > at + 1).then(|| open[at + 1..].join("/"))
    };
    loop {
        let e = xml.read_event_into(&mut buf).map_err(|_| unreachable())?;
        match e {
            Event::Start(e) => {
                let n = name(e.local_name());
                match n.as_str() {
                    "response" => (href, said) = (String::new(), HashMap::new()),
                    "propstat" => (status, some) = (String::new(), HashMap::new()),
                    _ => {}
                }
                open.push(n);
                text.clear();
                if let Some(k) = key(&open) {
                    some.insert(k, String::new());
                }
            }
            Event::Empty(e) => {
                open.push(name(e.local_name()));
                if let Some(k) = key(&open) {
                    some.insert(k, String::new());
                }
                // (a list with nothing in it is one too)
                whole |= open.len() == 1 && open[0] == "multistatus";
                open.pop();
            }
            Event::Text(t) => text.push_str(&t.decode().map_err(|_| strange())?),
            Event::CData(t) => text.push_str(&String::from_utf8_lossy(&t)),
            Event::GeneralRef(r) => match r.resolve_char_ref() {
                Ok(Some(c)) => text.push(c),
                _ => text.push_str(match r.as_ref() {
                    b"amp" => "&",
                    b"lt" => "<",
                    b"gt" => ">",
                    b"quot" => "\"",
                    b"apos" => "'",
                    _ => "",
                }),
            },
            Event::End(_) => {
                let n = open.last().cloned().unwrap_or_default();
                if let Some(k) = key(&open) {
                    // (one that holds others keeps none of the space between them)
                    if let Some(v) = some.get_mut(&k)
                        && !text.trim().is_empty()
                    {
                        *v = std::mem::take(&mut text);
                    }
                } else {
                    match n.as_str() {
                        "href" => href = std::mem::take(&mut text),
                        "status" => status = std::mem::take(&mut text),
                        "propstat" if status.contains(" 200 ") => said.extend(some.drain()),
                        "response" => each((std::mem::take(&mut href), std::mem::take(&mut said))),
                        "multistatus" => whole = true,
                        _ => {}
                    }
                }
                text.clear();
                open.pop();
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    if whole { Ok(()) } else { Err(unreachable()) }
}

/// Where in the account an address of a list is.
fn path_in(href: &str, user: &str) -> Option<String> {
    let href = decoded(href.trim());
    let at = format!("/files/{user}/");
    let start = href.find(&at)? + at.len();
    Some(href[start..].trim_end_matches('/').to_string())
}

fn kind_of(mount: &str) -> Kind {
    match mount {
        "shared" => Kind::Shared,
        "group" => Kind::Team,
        t if t.starts_with("external") => Kind::External,
        _ => Kind::Own,
    }
}

fn entry(path: String, s: &HashMap<String, String>) -> Option<Entry> {
    let text = |k: &str| s.get(k).map(|t| t.trim().to_string()).unwrap_or_default();
    let id = text("fileid");
    if id.is_empty() {
        return None;
    }
    let yes = |k: &str| matches!(text(k).as_str(), "1" | "true");
    let kind = kind_of(&text("mount-type"));
    let may = text("permissions");
    let etag = text("getetag");
    Some(Entry {
        folder: s.contains_key("resourcetype/collection"),
        etag: if etag.trim_matches('"').is_empty() {
            String::new()
        } else {
            etag
        },
        size: text("getcontentlength").parse().unwrap_or(0),
        modified: http_date(&text("getlastmodified")).unwrap_or(0),
        mime: text("getcontenttype"),
        kind,
        // (a file that was shared by itself has no other word for it)
        mounted_here: yes("is-mount-root") || (kind == Kind::Shared && !path.contains('/')),
        locked: yes("is-encrypted"),
        away: id.starts_with('-'),
        favourite: yes("favorite"),
        preview: yes("has-preview"),
        // ("SHA1:… MD5:…")
        sha1: s
            .get("checksums/checksum")
            .and_then(|c| c.split_whitespace().find_map(|c| c.strip_prefix("SHA1:")))
            .map(str::to_lowercase),
        photo: s
            .iter()
            .filter_map(|(k, v)| {
                let (_, name) = k.strip_prefix("metadata-photos-")?.split_once('/')?;
                Some((name.to_string(), v.trim().to_string()))
            })
            .collect(),
        id,
        path,
        may,
    })
}

/// "Thu, 02 Jan 2020 03:04:05 GMT" in Unix seconds.
fn http_date(t: &str) -> Option<i64> {
    let mut p = t.split_whitespace().skip(1);
    let day: i64 = p.next()?.parse().ok()?;
    let month = p.next()?;
    let month = "JanFebMarAprMayJunJulAugSepOctNovDec".find(month)? as i64 / 3 + 1;
    let year: i64 = p.next()?.parse().ok()?;
    let mut clock = p.next()?.split(':').map(|n| n.parse::<i64>().ok());
    let (h, m, s) = (clock.next()??, clock.next()??, clock.next()??);
    // (days since 1970, counting years from March)
    let y = if month <= 2 { year - 1 } else { year };
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    Some(days * 86_400 + h * 3600 + m * 60 + s)
}

fn xml(t: &str) -> String {
    t.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

impl Account {
    fn list_at(
        &self,
        how: &str,
        url: &str,
        deep: &str,
        what: &str,
        each: &mut dyn FnMut(Said),
    ) -> Got<()> {
        let ask = self
            .dav(how, url)?
            .header("Depth", deep)
            .header("Content-Type", "application/xml; charset=utf-8");
        let resp = send(ask, what.as_bytes())?;
        read_list(
            BufReader::new(resp.into_body().into_reader().take(LIST)),
            each,
        )
    }

    fn propfind(&self, path: &str, deep: &str) -> Got<Vec<Entry>> {
        let what = format!(
            r#"<?xml version="1.0"?><d:propfind {SPACES}><d:prop>{PROPS}</d:prop></d:propfind>"#
        );
        let (mut out, mut told, mut all) = (Vec::new(), 0, true);
        self.list_at("PROPFIND", &self.at(path), deep, &what, &mut |(href, s)| {
            told += 1;
            // (the first is what was asked for, and the others are in it: by their names, as a proxy may
            // give their addresses another start)
            let at = if told == 1 {
                path.trim_matches('/').to_string()
            } else {
                let name = decoded(href.trim().trim_end_matches('/'));
                let name = name.rsplit('/').next().unwrap_or_default();
                match path.trim_matches('/') {
                    "" => name.to_string(),
                    p => format!("{p}/{name}"),
                }
            };
            let e = entry(at, &s);
            // (left out in silence, one would look as if it had been deleted)
            all &= e.is_some();
            out.extend(e);
        })?;
        if all && !out.is_empty() {
            Ok(out)
        } else {
            Err(strange())
        }
    }

    /// A folder, and what's right in it.
    pub fn list(&self, path: &str) -> Got<(Entry, Vec<Entry>)> {
        let mut all = self.propfind(path, "1")?;
        let inside = all.split_off(1);
        Ok((all.remove(0), inside))
    }

    /// One thing, as it is now. 404: it isn't there.
    pub fn one(&self, path: &str) -> Got<Entry> {
        self.propfind(path, "0").map(|mut v| v.remove(0))
    }

    /// Where these are now, wherever they were moved to. What isn't there any more isn't told.
    pub fn find(&self, ids: &[String]) -> Got<HashMap<String, String>> {
        let all = self.find_with_kind(ids)?.into_iter();
        Ok(all.map(|(id, (path, _))| (id, path)).collect())
    }

    /// The same, with whose they are.
    pub(crate) fn find_with_kind(&self, ids: &[String]) -> Got<HashMap<String, (String, Kind)>> {
        let mut out = HashMap::new();
        for some in ids.chunks(50) {
            let each: String = some
                .iter()
                .map(|i| {
                    format!(
                        "<d:eq><d:prop><oc:fileid/></d:prop><d:literal>{}</d:literal></d:eq>",
                        xml(i)
                    )
                })
                .collect();
            let each = if some.len() > 1 {
                format!("<d:or>{each}</d:or>")
            } else {
                each
            };
            let what = format!(
                r#"<?xml version="1.0"?><d:searchrequest {SPACES}><d:basicsearch><d:select><d:prop><oc:fileid/><nc:mount-type/></d:prop></d:select><d:from><d:scope><d:href>/files/{}</d:href><d:depth>infinity</d:depth></d:scope></d:from><d:where>{each}</d:where><d:orderby/></d:basicsearch></d:searchrequest>"#,
                xml(&enc(&self.user))
            );
            let url = format!("{}/remote.php/dav/", self.server);
            self.list_at("SEARCH", &url, "infinity", &what, &mut |(href, s)| {
                if let (Some(id), Some(p)) = (s.get("fileid"), path_in(&href, &self.user)) {
                    let kind = kind_of(s.get("mount-type").map_or("", |t| t.trim()));
                    out.insert(id.trim().to_string(), (p, kind));
                }
            })?;
        }
        Ok(out)
    }

    /// How much more it holds. None: there's no limit, or the server doesn't know.
    pub fn room(&self, folder: &str) -> Got<Option<u64>> {
        let what = format!(
            r#"<?xml version="1.0"?><d:propfind {SPACES}><d:prop><d:quota-available-bytes/></d:prop></d:propfind>"#
        );
        let mut room = None;
        self.list_at("PROPFIND", &self.at(folder), "0", &what, &mut |(_, s)| {
            room = s
                .get("quota-available-bytes")
                .and_then(|n| n.trim().parse::<i64>().ok());
        })?;
        Ok(room.and_then(|n| u64::try_from(n).ok()))
    }

    // ---- favourites ----

    /// The ids of all favourites.
    pub fn favourites(&self) -> Got<Vec<String>> {
        let what = format!(
            r#"<?xml version="1.0"?><oc:filter-files {SPACES}><d:prop><oc:fileid/></d:prop><oc:filter-rules><oc:favorite>1</oc:favorite></oc:filter-rules></oc:filter-files>"#
        );
        let mut out = Vec::new();
        self.list_at("REPORT", &self.at(""), "infinity", &what, &mut |(_, s)| {
            out.extend(s.get("fileid").map(|i| i.trim().to_string()));
        })?;
        Ok(out)
    }

    pub fn set_favourite(&self, path: &str, on: bool) -> Got<()> {
        let what = format!(
            r#"<?xml version="1.0"?><d:propertyupdate {SPACES}><d:set><d:prop><oc:favorite>{}</oc:favorite></d:prop></d:set></d:propertyupdate>"#,
            u8::from(on)
        );
        let mut fine = false;
        self.list_at("PROPPATCH", &self.at(path), "0", &what, &mut |(_, s)| {
            fine = s.contains_key("favorite");
        })?;
        if fine {
            Ok(())
        } else {
            Err(No {
                status: 403,
                wait: None,
                words: words(403),
            })
        }
    }

    // ---- the recycle bin ----

    /// What's in the recycle bin.
    pub fn in_bin(&self) -> Got<Vec<Binned>> {
        let what = format!(
            r#"<?xml version="1.0"?><d:propfind {SPACES}><d:prop><d:resourcetype/><oc:fileid/><d:getcontentlength/><nc:trashbin-filename/><nc:trashbin-original-location/><nc:trashbin-deletion-time/></d:prop></d:propfind>"#
        );
        let mut out = Vec::new();
        self.list_at(
            "PROPFIND",
            &format!("{}/trash", self.bin()),
            "1",
            &what,
            &mut |(href, s)| {
                let text = |k: &str| s.get(k).map(|t| t.trim().to_string());
                let href = href.trim().trim_end_matches('/');
                if let (Some(id), Some(from)) = (text("fileid"), text("trashbin-original-location"))
                {
                    out.push(Binned {
                        id,
                        key: decoded(href.rsplit('/').next().unwrap_or_default()),
                        from,
                        gone: text("trashbin-deletion-time")
                            .and_then(|t| t.parse().ok())
                            .unwrap_or(0),
                        folder: s.contains_key("resourcetype/collection"),
                    });
                }
            },
        )?;
        Ok(out)
    }

    /// Deletes it, if it's still the one with this ETag ("": whatever it is; a folder always needs that, as
    /// the server compares files only). As a rule it goes into the
    /// recycle bin, but not always, and the server says nothing then: `in_bin` tells.
    pub fn delete(&self, path: &str, etag: &str) -> Got<()> {
        if path.trim_matches('/').is_empty() {
            return Err(No {
                status: 403,
                wait: None,
                words: words(403),
            });
        }
        let ask = over(self.dav("DELETE", &self.at(path))?, etag);
        let _turn = BinTurn::of(path);
        send(ask, &[]).map(|_| ())
    }

    /// Takes something out of the recycle bin again: to where it was, under another name if that's taken.
    pub fn bring_back(&self, b: &Binned) -> Got<()> {
        let to = format!("{}/restore/{}", self.bin(), enc(&b.key));
        let ask = self
            .dav("MOVE", &format!("{}/trash/{}", self.bin(), enc(&b.key)))?
            .header("Destination", to);
        send(ask, &[]).map(|_| ())
    }

    // ---- changes ----

    /// Gives it another name or folder. 412: it's another one by now, or the name is taken (`one` says
    /// which); 409: the folder isn't there.
    pub fn move_to(&self, from: &str, etag: &str, to: &str) -> Got<()> {
        let ask = over(self.dav("MOVE", &self.at(from))?, etag)
            .header("Destination", self.at(to))
            .header("Overwrite", "F");
        send(ask, &[]).map(|_| ())
    }

    /// Makes a folder, and those above it. One that's there is fine.
    pub fn make_folder(&self, path: &str) -> Got<()> {
        let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
        // (from the deepest one that's there, down)
        let mut there = parts.len();
        while there > 0 {
            match self.one(&parts[..there].join("/")) {
                Ok(e) if e.folder => break,
                Ok(_) => {
                    return Err(No {
                        status: 409,
                        wait: None,
                        words: tr!("A file has that name already."),
                    });
                }
                Err(e) if e.status == 404 => there -= 1,
                Err(e) => return Err(e),
            }
        }
        for n in there + 1..=parts.len() {
            match send(self.dav("MKCOL", &self.at(&parts[..n].join("/")))?, &[]) {
                // (405: someone else made it just now)
                Err(e) if e.status != 405 => return Err(e),
                _ => {}
            }
        }
        Ok(())
    }

    /// Writes a small file: a new one (`Over::Nothing`: 412 when the name is taken), or over the one
    /// with that ETag (412 when it's another one by now). `modified`: the date it gets.
    pub fn put(&self, path: &str, bytes: &[u8], onto: Over, modified: i64) -> Got<()> {
        let ask = self
            .dav("PUT", &self.at(path))?
            .header("Content-Type", "application/octet-stream");
        let ask = match onto {
            Over::Nothing => ask.header("If-None-Match", "*"),
            Over::This(etag) => over(ask, etag),
        };
        let ask = summed(ask, &sha1(bytes));
        send(dated(ask, modified), bytes).map(|_| ())
    }

    /// What was just uploaded. (It's all there: one lost answer now doesn't make that a failure.)
    fn now_there(&self, path: &str) -> Got<Entry> {
        let mut tries = 0;
        loop {
            match self.one(path) {
                Err(e) if tries < 5 && (e.status == 0 || e.status >= 500) => {
                    tries += 1;
                    std::thread::sleep(Duration::from_secs(tries));
                }
                r => return r,
            }
        }
    }

    /// Uploads a file, a big one in pieces: when the network goes away it goes on where it was. The name
    /// must be free (412: it's taken). `far` hears how many bytes are there, and says whether to go on:
    /// None when it didn't. Nothing is at `path` until all of it is.
    pub fn upload(
        &self,
        file: &Path,
        path: &str,
        piece: Option<u64>,
        far: &mut dyn FnMut(u64) -> bool,
    ) -> Got<Option<Entry>> {
        use std::io::Seek;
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
                words: tr!("The file is empty."),
            });
        }
        let modified = was
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(1, |d| d.as_secs() as i64);
        let mut read = |at: u64, long: u64| -> Got<Vec<u8>> {
            let mut b = vec![0; long as usize];
            from.seek(std::io::SeekFrom::Start(at))
                .and_then(|_| from.read_exact(&mut b))
                .map_err(unread)?;
            // (written to meanwhile: what's there would be half the old one and half the new)
            let same = |now: std::fs::Metadata| {
                now.len() == size && now.modified().ok() == was.modified().ok()
            };
            if from.metadata().is_ok_and(same) {
                return Ok(b);
            }
            Err(No {
                status: 1,
                wait: None,
                words: tr!("The file changed meanwhile. Try again."),
            })
        };
        // (what came of the last step, if only the answer to it was lost: the very same file is there)
        let ours = |sum: &str| {
            let e = self.one(path).ok()?;
            (e.size == size && e.sha1.as_deref() == Some(sum)).then_some(e)
        };
        // (no more than 10,000 pieces)
        let most = piece.unwrap_or(u64::MAX).max(5 << 20);
        let long = PIECE.min(most).max(size.div_ceil(9000));
        if size <= long {
            let bytes = read(0, size)?;
            let mut lost = false;
            let put = &mut |_| self.put(path, &bytes, Over::Nothing, modified);
            return match patient(far, 0, put, &mut lost)? {
                None => Ok(None),
                Some(Err(e)) if e.status == 412 && lost => {
                    far(size);
                    ours(&sha1(&bytes)).map(Some).ok_or(e)
                }
                Some(r) => {
                    r?;
                    far(size);
                    self.now_there(path).map(Some)
                }
            };
        }
        static NUMBER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let n = NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let parts = format!(
            "{}/remote.php/dav/uploads/{}/drivedeck-{}-{since:x}-{n}",
            self.server,
            enc(&self.user),
            std::process::id()
        );
        let to = self.at(path);
        let step = |how: &str, at: &str| -> Got<ureq::http::request::Builder> {
            Ok(self
                .dav(how, at)?
                .header("Destination", &to)
                .header("OC-Total-Length", size.to_string()))
        };
        let mut lost = false;
        // (405: made the first time, only the answer didn't come)
        match patient(
            far,
            0,
            &mut |_| send(step("MKCOL", &parts)?, &[]).map(|_| ()),
            &mut lost,
        )? {
            None => return Ok(None),
            Some(Err(e)) if e.status == 405 && lost => {}
            Some(r) => r?,
        }
        let away = || {
            if let Ok(ask) = self.dav("DELETE", &parts) {
                let _ = send(ask, &[]);
            }
        };
        let mut done = || -> Got<Option<Entry>> {
            let (mut at, mut n) = (0, 1);
            let mut sum = ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY);
            while at < size {
                let bytes = read(at, long.min(size - at))?;
                sum.update(&bytes);
                let url = format!("{parts}/{n:05}");
                match patient(
                    far,
                    at,
                    &mut |_| send(step("PUT", &url)?, &bytes).map(|_| ()),
                    &mut false,
                )? {
                    None => return Ok(None),
                    Some(r) => r?,
                }
                (at, n) = (at + bytes.len() as u64, n + 1);
            }
            // (the last step can take the server long for a big one: an answer that didn't come may
            // still mean that it's done)
            let sum = hex(sum.finish().as_ref());
            let mut lost = false;
            let put = &mut |_| {
                let ask = step("MOVE", &format!("{parts}/.file"))?.header("Overwrite", "F");
                match send(dated(summed(ask, &sum), modified), &[]) {
                    Err(e) if e.status == 0 => match ours(&sum) {
                        Some(_) => Ok(()),
                        None => Err(e),
                    },
                    r => r.map(|_| ()),
                }
            };
            match patient(far, size, put, &mut lost)? {
                None => Ok(None),
                Some(Err(e)) if lost && matches!(e.status, 404 | 412) => {
                    ours(&sum).map(Some).ok_or(e)
                }
                Some(r) => {
                    r?;
                    self.now_there(path).map(Some)
                }
            }
        };
        let r = done();
        if !matches!(r, Ok(Some(_))) {
            away();
        }
        r
    }

    // ---- content ----

    /// A whole file, into `dest` (a new one). `far` hears how many bytes came; false stops it, and that's
    /// Ok(false). Unless all of it came, nothing is left at `dest`.
    pub fn save(&self, path: &str, dest: &Path, far: &mut dyn FnMut(u64) -> bool) -> Got<bool> {
        self.save_at(&self.at(path), dest, far)
    }

    fn save_at(&self, url: &str, dest: &Path, far: &mut dyn FnMut(u64) -> bool) -> Got<bool> {
        let failed = |e: std::io::Error| No {
            status: 1,
            wait: None,
            words: tr!("Couldn't save it: {}", e),
        };
        let resp = send(self.dav("GET", url)?, &[])?;
        let packed = resp.headers().contains_key("content-encoding");
        let long: Option<u64> = resp
            .headers()
            .get("content-length")
            .filter(|_| !packed)
            .and_then(|v| v.to_str().ok()?.parse().ok());
        let mut from = resp.into_body().into_reader();
        let mut to = std::fs::File::create_new(dest).map_err(failed)?;
        let done = (|| {
            let (mut got, mut piece) = (0u64, vec![0u8; 256 << 10]);
            loop {
                let n = from.read(&mut piece).map_err(|_| unreachable())?;
                if n == 0 {
                    break;
                }
                to.write_all(&piece[..n]).map_err(failed)?;
                got += n as u64;
                if !far(got) {
                    return Ok(false);
                }
            }
            if long.is_some_and(|l| l != got) {
                return Err(unreachable());
            }
            to.sync_all().map_err(failed)?;
            Ok(true)
        })();
        if !matches!(done, Ok(true)) {
            let _ = std::fs::remove_file(dest);
        }
        done
    }

    /// A part of a file: up to `long` bytes from `from` on.
    pub fn part(&self, path: &str, from: u64, long: u64) -> Got<Vec<u8>> {
        let ask = self
            .dav("GET", &self.at(path))?
            .header("Range", format!("bytes={from}-{}", from + long.max(1) - 1));
        let resp = send(ask, &[])?;
        // (one that doesn't do parts sends all of it, from the start)
        if resp.status().as_u16() != 206 && from > 0 {
            return Err(strange());
        }
        let mut out = Vec::new();
        let mut body = resp.into_body().into_reader().take(long);
        body.read_to_end(&mut out).map_err(|_| unreachable())?;
        Ok(out)
    }

    /// A small picture of it, about `px` wide or high. 404: the server can't make one.
    pub fn preview(&self, id: &str, px: u32, most: u64) -> Got<Vec<u8>> {
        let url = format!(
            "{}/index.php/core/preview?fileId={}&x={px}&y={px}&a=1&forceIcon=0&mimeFallback=0",
            self.server,
            enc(id)
        );
        let resp = send(self.ask(Method::GET, &url)?, &[])?;
        let kind = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok());
        if !kind.is_some_and(|k| k.starts_with("image/")) {
            return Err(No {
                status: 404,
                wait: None,
                words: words(404),
            });
        }
        resp.into_body()
            .with_config()
            .limit(most)
            .read_to_vec()
            .map_err(|_| unreachable())
    }

    /// An address where one file can be read for some hours by whoever has it, with no sign-in: for the
    /// video player.
    pub fn direct(&self, id: &str) -> Got<String> {
        let v = self.ocs(Method::POST, "apps/dav/api/v1/direct", &[("fileId", id)])?;
        let url = v["url"].as_str().ok_or_else(strange)?;
        // (its own idea of its address may be one that can't be reached from here)
        let at = url.find("/remote.php/direct/").ok_or_else(strange)?;
        Ok(format!("{}{}", self.server, &url[at..]))
    }

    /// A link with which anyone can look at a file or folder, and not change anything.
    pub fn link(&self, path: &str) -> Got<String> {
        let path = format!("/{}", path.trim_matches('/'));
        // (3: a public link; 1: only to look)
        let form = [
            ("path", path.as_str()),
            ("shareType", "3"),
            ("permissions", "1"),
        ];
        let v = self.ocs(Method::POST, "apps/files_sharing/api/v1/shares", &form)?;
        let url = v["url"].as_str().ok_or_else(strange)?;
        // (the server may give more than was asked for: then it isn't what was said to the person)
        let may = v["permissions"].as_u64().unwrap_or(1);
        if may & (2 | 4 | 8) != 0 {
            let _ = v["id"]
                .as_str()
                .map(String::from)
                .or(v["id"].as_u64().map(|n| n.to_string()))
                .map(|id| {
                    let what = format!("apps/files_sharing/api/v1/shares/{}", enc(&id));
                    self.ocs(Method::DELETE, &what, &[])
                });
            return Err(No {
                status: 1,
                wait: None,
                words: tr!("The server would have let people change it, so no link was made."),
            });
        }
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(strange());
        }
        Ok(kept_private(url.to_string(), &self.server))
    }
}

/// What a file is written onto.
#[derive(Debug, Clone, Copy)]
pub enum Over<'a> {
    Nothing,
    This(&'a str),
}

/// Something in the recycle bin.
#[derive(Debug, Clone, PartialEq)]
pub struct Binned {
    pub id: String,
    /// Its name in there.
    key: String,
    /// Where it was.
    pub from: String,
    pub gone: i64,
    pub folder: bool,
}

fn over(ask: ureq::http::request::Builder, etag: &str) -> ureq::http::request::Builder {
    match etag {
        "" => ask,
        e => ask.header("If-Match", e),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha1(b: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, b).as_ref())
}

/// With what its content adds up to, which the server tells again (`Entry::sha1`). It doesn't check it.
fn summed(ask: ureq::http::request::Builder, sum: &str) -> ureq::http::request::Builder {
    ask.header("OC-Checksum", format!("SHA1:{sum}"))
}

/// With the date it gets. (The server refuses all of it for one from before 2 January 1970.)
fn dated(ask: ureq::http::request::Builder, modified: i64) -> ureq::http::request::Builder {
    match modified {
        86_401.. => ask.header("X-OC-Mtime", modified.to_string()),
        _ => ask,
    }
}

/// Tries one step of an upload till it's through, as long as it's worth it. None: `far` said to stop.
/// `lost`: an answer didn't come at least once, so what it was about may have been done.
fn patient(
    far: &mut dyn FnMut(u64) -> bool,
    at: u64,
    step: &mut dyn FnMut(()) -> Got<()>,
    lost: &mut bool,
) -> Got<Option<Got<()>>> {
    let mut tries = 0;
    loop {
        if !far(at) {
            return Ok(None);
        }
        match step(()) {
            // (one that fails of itself seldom does better later)
            Err(e)
                if tries < (if e.status == 500 { 3 } else { 8 })
                    && matches!(e.status, 0 | 408 | 423 | 429 | 500 | 502..=504) =>
            {
                tries += 1;
                *lost |= e.status != 429;
                let wait = e
                    .wait
                    .map_or(1u64 << tries.min(5), |w| w.as_secs())
                    .min(120);
                for _ in 0..(if cfg!(test) { 1 } else { wait * 2 }) {
                    if !far(at) {
                        return Ok(None);
                    }
                    std::thread::sleep(Duration::from_millis(if cfg!(test) { 10 } else { 500 }));
                }
            }
            r => return Ok(Some(r)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_is_taken_as_people_type_or_copy_it() {
        let is = |t: &str| address(t);
        let yes = |t: &str, u: &str| assert_eq!(is(t).as_deref(), Some(u), "{t}");
        yes("cloud.example.com", "https://cloud.example.com");
        yes(" Cloud.Example.com/ ", "https://cloud.example.com");
        yes(
            "https://example.com/Nextcloud/",
            "https://example.com/Nextcloud",
        );
        yes(
            "https://example.com/nc/index.php/apps/files/files/12?dir=/A",
            "https://example.com/nc",
        );
        yes("https://example.com/apps/dashboard/", "https://example.com");
        yes(
            "https://example.com/login?redirect_url=/apps/files",
            "https://example.com",
        );
        yes("http://192.168.1.5:8080/", "http://192.168.1.5:8080");
        yes("[fd00::1]:8080/nc", "https://[fd00::1]:8080/nc");
        for no in [
            "",
            "   ",
            "ftp://example.com",
            "me:secret@example.com",
            "a b",
            "https:///x",
            "file:///etc",
        ] {
            assert_eq!(is(no), None, "{no}");
        }
        assert_eq!(host_of("https://[fd00::1]:8080/nc"), "fd00::1");
        assert_eq!(host_of("http://a.b:80/x"), "a.b");
        assert_eq!(
            elsewhere("https://a.b/x", "/nc/status.php").as_deref(),
            Some("https://a.b/nc")
        );
        assert_eq!(
            elsewhere("http://a.b", "https://c.d/status.php").as_deref(),
            Some("https://c.d")
        );
    }

    #[test]
    fn no_password_is_typed_into_an_open_page_of_a_private_server() {
        let is = |p: &str, s: &str| kept_private(p.into(), s);
        assert_eq!(is("http://a.b/x", "https://a.b/nc"), "https://a.b/x");
        assert_eq!(is("http://a.b/x", "http://a.b"), "http://a.b/x");
        assert_eq!(is("http://c.d/x", "https://a.b"), "http://c.d/x");
        assert_eq!(is("https://c.d/x", "https://a.b"), "https://c.d/x");
    }

    #[test]
    fn a_text_about_onedrive_is_said_of_nextcloud() {
        for (one, next) in [
            ("OneDrive's bin", "Nextcloud's bin"),
            ("le site d'OneDrive", "le site de Nextcloud"),
            ("Microsoft u OneDrive", "Microsoft o Nextcloud"),
            (
                "OneDrive\u{2019}\u{131}n\u{131}zda",
                "Nextcloud\u{2019}unuzda",
            ),
            ("OneDrive'\u{131}n\u{131}z\u{131}", "Nextcloud'unuzu"),
            ("OneDrive'\u{131}na", "Nextcloud'una"),
            ("OneDrive'\u{131}n", "Nextcloud'un"),
            ("OneDrive'da", "Nextcloud'da"),
            ("OneDrive\u{304c}", "Nextcloud\u{304c}"),
        ] {
            assert_eq!(named(one), next);
        }
    }

    #[test]
    fn dates_and_letters() {
        assert_eq!(
            http_date("Thu, 02 Jan 2020 03:04:05 GMT"),
            Some(1_577_934_245)
        );
        assert_eq!(
            http_date("Sat, 29 Feb 2020 00:00:00 GMT"),
            Some(1_582_934_400)
        );
        assert_eq!(http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(http_date("nonsense"), None);
        assert_eq!(base64(b"josh:a"), "am9zaDph");
        assert_eq!(base64(b"josh:ab"), "am9zaDphYg==");
        let odd = "Beach # 100% é&<x> \u{1f600}.jpg";
        assert_eq!(decoded(&in_address(odd)), odd);
        assert_eq!(decoded("100%"), "100%");
        assert_eq!(decoded("%zz%4"), "%zz%4");
        assert_eq!(plain(r#""/home/j\xf6rg/A b\\c""#), "/home/j\u{f6}rg/A b\\c");
        assert_ne!(file_name("a/b"), file_name("a_b"));
    }

    const LIST: &str = r#"<?xml version="1.0"?>
<d:multistatus xmlns:d="DAV:" xmlns:oc="o" xmlns:nc="n">
 <d:response><d:href>/remote.php/dav/files/josh%40home/A%20%26%20B/</d:href>
  <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype><d:getetag>&quot;f1&quot;</d:getetag><oc:fileid>7</oc:fileid><nc:mount-type/></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat>
  <d:propstat><d:prop><d:getcontentlength/></d:prop><d:status>HTTP/1.1 404 Not Found</d:status></d:propstat></d:response>
 <d:response><d:href>/remote.php/dav/files/josh%40home/A%20%26%20B/x%26y.jpg</d:href>
  <d:propstat><d:prop><d:resourcetype/><d:getetag>&quot;e&quot;</d:getetag><d:getcontentlength>12</d:getcontentlength><oc:fileid>8</oc:fileid><oc:permissions>SRMGDNVW</oc:permissions><nc:mount-type>shared</nc:mount-type>
   <nc:metadata-photos-ifd0><Make>A &amp; B</Make><Model/></nc:metadata-photos-ifd0></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>
</d:multistatus>"#;

    #[test]
    fn a_list_is_read_and_half_a_one_never_counts() {
        let mut all = Vec::new();
        read_list(LIST.as_bytes(), &mut |s| all.push(s)).unwrap();
        assert_eq!(
            path_in(&all[1].0, "josh@home").as_deref(),
            Some("A & B/x&y.jpg")
        );
        let folder = entry("A & B".into(), &all[0].1).unwrap();
        assert!(folder.folder && folder.etag == "\"f1\"" && folder.kind == Kind::Own);
        let f = entry("A & B/x&y.jpg".into(), &all[1].1).unwrap();
        assert!(!f.folder && f.size == 12 && f.kind == Kind::Shared && f.may('D') && !f.may('C'));
        assert_eq!(f.photo.get("Make").map(String::as_str), Some("A & B"));
        assert_eq!(f.photo.get("Model").map(String::as_str), Some(""));
        for cut in [LIST.len() - 5, LIST.len() / 2, 40, 0] {
            assert!(
                read_list(&LIST.as_bytes()[..cut], &mut |_| {}).is_err(),
                "{cut}"
            );
        }
        let none = br#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:"/>"#;
        read_list(&none[..], &mut |_| panic!("nothing is in it")).unwrap();
        assert!(read_list(&b"<html><body>Sign in</body></html>"[..], &mut |_| {}).is_err());
    }

    #[test]
    fn finds_the_folder_nextclouds_own_app_keeps() {
        let d = std::env::temp_dir().join(format!("ddc-nc-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let a = |server: &str, user: &str| Account {
            server: server.into(),
            login: "me@example.com".into(),
            user: user.into(),
            name: String::new(),
            certificate: None,
            tailscale: false,
            password: String::new(),
        };
        let cfg = |target: &str| {
            format!(
                "[Accounts]\n0\\url=https://cloud.example.com\n0\\dav_user=josh\n0\\Folders\\1\\localPath={}/\n0\\Folders\\1\\targetPath={target}\n1\\url=https://other.example.com\n1\\dav_user=josh\n",
                d.display()
            )
        };
        let mine = a("https://cloud.example.com", "josh");
        assert_eq!(synced_in(&cfg("/"), &mine), Some(d.join("")));
        assert_eq!(synced_in(&cfg("/Photos"), &mine), None, "only a part of it");
        assert_eq!(
            synced_in(&cfg("/"), &a("https://other.example.com", "josh")),
            None
        );
        assert_eq!(
            synced_in(&cfg("/"), &a("https://cloud.example.com", "kate")),
            None
        );
        std::fs::remove_dir_all(d).unwrap();
        assert!(mine.connection().1.starts_with("Basic "));
        assert_eq!(mine.id(), "nextcloud:josh@cloud.example.com");
        assert!(!format!("{mine:?}").contains("password"));
    }

    #[test]
    fn asks_what_a_server_can_do() {
        let c = can_in(
            &json!({"files": {"undelete": true, "versioning": 1, "chunked_upload": {"max_size": 5},
                "forbidden_filename_characters": ["\\", "/", "?"]},
            "files_sharing": {"api_enabled": true, "public": {"enabled": true, "password": {"enforced": true}}}}),
        );
        assert!(c.bin && c.versions && c.links && c.links_need_password);
        assert_eq!((c.piece, c.never_in_names.len()), (Some(5), 3));
        let none = can_in(&json!({}));
        assert!(!none.bin && !none.versions && !none.links);
    }
}

#[cfg(test)]
mod reader3 {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Something else on this network has the server's name. Once it's said to be on Tailscale, that one isn't asked again.
    #[test]
    fn an_old_connection_isnt_used_once_its_on_tailscale() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://localhost:{}", l.local_addr().unwrap().port());
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let h = heard.clone();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let h = h.clone();
                std::thread::spawn(move || {
                    let mut r = BufReader::new(c.try_clone().unwrap());
                    let mut line = String::new();
                    while r.read_line(&mut line).unwrap_or(0) > 0 {
                        if line.trim().is_empty() {
                            h.lock().unwrap().push("asked".into());
                            let _ = write!(
                                c,
                                "HTTP/1.1 302 Found\r\nLocation: /login\r\nContent-Length: 0\r\n\r\n"
                            );
                        }
                        line.clear();
                    }
                });
            }
        });
        assert!(look_up(&at, None).is_err());
        assert_eq!(heard.lock().unwrap().len(), 1);
        crate::tailnet::through("localhost", true);
        let r = look_up(&at, None);
        println!("{r:?}");
        crate::tailnet::through("localhost", false);
        assert_eq!(heard.lock().unwrap().len(), 1);
    }
}

#[cfg(test)]
mod reader5 {
    use super::*;
    use std::process::{Child, Command, Stdio};

    struct Tls(Child);
    impl Drop for Tls {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn tls(dir: &Path, n: u32, port: u16) -> Tls {
        let (k, c) = (dir.join(format!("k{n}")), dir.join(format!("c{n}")));
        let made = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "30",
                "-subj",
                "/CN=localhost",
            ])
            .args(["-addext", "subjectAltName=DNS:localhost"])
            .arg("-keyout")
            .arg(&k)
            .arg("-out")
            .arg(&c)
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(made.success());
        let s = Command::new("openssl")
            .args(["s_server", "-quiet", "-www", "-accept", &port.to_string()])
            .arg("-key")
            .arg(&k)
            .arg("-cert")
            .arg(&c)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        Tls(s)
    }

    /// A server at home that makes its own certificate makes a new one (every year; some programs do it twice a day).
    #[test]
    fn a_new_certificate_is_told_of() {
        let dir = std::env::temp_dir().join(format!("rd6-tls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let at = format!("https://localhost:{port}");
        let first = tls(&dir, 1, port);
        let Err(NoServer::Certificate(_, shown)) = look_up(&at, None) else {
            panic!()
        };
        crate::trust::trust("localhost", &shown.fingerprint);
        let a = Account {
            server: at,
            login: "x".into(),
            user: "x".into(),
            name: String::new(),
            certificate: Some(shown.fingerprint.clone()),
            tailscale: false,
            password: String::new(),
        };
        // (it's reached now: whatever it says, it isn't about the line)
        println!("the same one: {:?}", a.one("").map(|_| ()));
        drop(first);
        let _next = tls(&dir, 2, port);
        let e = a.one("").unwrap_err();
        let now = crate::trust::shown("localhost");
        println!("another one: {e:?}\nknown inside: {now:?}");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(now.is_some_and(|n| n.fingerprint != shown.fingerprint));
        assert_eq!(e.words, crate::trust::Odd::Another.words());
    }
}

#[cfg(test)]
mod reader7 {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// They've granted access, and just then the server is too busy to say who they are, for a quarter of a minute.
    #[test]
    fn a_busy_moment_after_granting_access_doesnt_lose_it() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let heard: Arc<Mutex<Vec<String>>> = Arc::default();
        let h = heard.clone();
        let begin = std::time::Instant::now();
        std::thread::spawn(move || {
            let mut told = false;
            for mut c in l.incoming().flatten() {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let (mut first, mut long) = (String::new(), 0);
                r.read_line(&mut first).unwrap();
                loop {
                    let mut l = String::new();
                    r.read_line(&mut l).unwrap();
                    if l.trim().is_empty() {
                        break;
                    }
                    if let Some(n) = l.to_lowercase().strip_prefix("content-length:") {
                        long = n.trim().parse().unwrap()
                    }
                }
                r.read_exact(&mut vec![0; long]).unwrap();
                let (n, body) = if first.contains("/poll") {
                    match std::mem::replace(&mut told, true) {
                        false => (
                            200,
                            r#"{"server":"x","loginName":"anna","appPassword":"p"}"#,
                        ),
                        true => (404, "[]"),
                    }
                } else if begin.elapsed() < Duration::from_secs(15) {
                    (503, "{}")
                } else {
                    (
                        200,
                        r#"{"ocs":{"data":{"id":"anna","displayname":"Anna"}}}"#,
                    )
                };
                h.lock().unwrap().push(format!("{} {n}", first.trim()));
                let _ = write!(
                    c,
                    "HTTP/1.1 {n} X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let on = SigningIn {
            page: String::new(),
            server: Server {
                at,
                version: "34".into(),
                certificate: None,
            },
            app: "DriveDeck".into(),
            token: "t".into(),
            granted: Default::default(),
        };
        // (as the window asks: every other second, and an error for less than two minutes is no reason to stop)
        let mut found = None;
        while found.is_none() && begin.elapsed() < Duration::from_secs(25) {
            let r = on.done();
            println!("{:?} {r:?}", begin.elapsed());
            found = r.ok().flatten();
            std::thread::sleep(Duration::from_secs(1));
        }
        println!("{:#?}", heard.lock().unwrap());
        assert!(found.is_some());
    }
}

#[cfg(test)]
mod reader8 {
    use super::*;
    use std::process::{Child, Command, Stdio};

    struct Tls(Child);
    impl Drop for Tls {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A server at home with a certificate that it made itself, which only says what `status.php` says.
    fn home(dir: &Path) -> (Tls, String) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("status.php"),
            r#"{"installed":true,"maintenance":false,"versionstring":"34.0.4","productname":"Nextcloud"}"#,
        )
        .unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let made = Command::new("openssl")
            .current_dir(dir)
            .args([
                "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "30",
            ])
            .args(["-subj", "/CN=localhost", "-keyout", "k", "-out", "c"])
            .args(["-addext", "subjectAltName=DNS:localhost"])
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(made.success());
        let s = Command::new("openssl")
            .current_dir(dir)
            .args(["s_server", "-quiet", "-WWW", "-key", "k", "-cert", "c"])
            .args(["-accept", &port.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        (Tls(s), format!("https://localhost:{port}"))
    }

    /// They said yes to its certificate once. Then a second person's account on that server is added, or they sign out and in
    /// again: nobody is asked any more, as this DriveDeck knows it. The sync program is another one, and only reads what's
    /// kept with the account: without the certificate it never gets through.
    #[test]
    fn the_second_sign_in_keeps_the_certificate_too() {
        let dir = std::env::temp_dir().join(format!("reader8-tls-{}", std::process::id()));
        let (_server, at) = home(&dir);
        let Err(NoServer::Certificate(_, shown)) = look_for(&at) else {
            panic!("it should be asked about")
        };
        // ("Connect anyway")
        let first = look_up(&at, Some(&shown.fingerprint)).unwrap();
        assert_eq!(first.certificate.as_ref(), Some(&shown.fingerprint));
        // the next one, as "Add an account" and "Sign in" look for it
        let second = look_for(&at).unwrap();
        let again = look_up(&at, None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        println!("{second:?}\n{again:?}");
        assert_eq!(second.certificate.as_ref(), Some(&shown.fingerprint));
        assert_eq!(again.certificate.as_ref(), Some(&shown.fingerprint));
    }
}
