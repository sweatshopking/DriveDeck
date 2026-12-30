//! Signing in to OneDrive with the OneDrive Client for Linux, and nothing more: it opens Microsoft's page
//! in the browser, and leaves the sign-in in a folder of settings. It syncs nothing, as it's given
//! nothing to do, and no service is made. (DriveDeck's own window does the same and a lot around it, for
//! an account that syncs.)

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::tr;

/// The oldest client that's right.
const OLDEST: (u32, u32, u32) = (2, 5, 0);

/// How to install it, on every distribution.
pub const INSTALL_PAGE: &str = "https://github.com/abraunegg/onedrive/blob/master/docs/install.md";

/// The client on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Client {
    Missing,
    /// The version it has, "" when it doesn't say.
    TooOld(String),
    Fine(PathBuf),
}

/// Looks for it: the one chosen in DriveDeck, else on PATH, else where it's put when it's built or
/// comes from Homebrew.
pub fn client() -> Client {
    // (it's only for Linux and its like: on Windows, OneDrive's own program does the syncing)
    if cfg!(windows) {
        return Client::Missing;
    }
    let Some(path) = find() else {
        return Client::Missing;
    };
    match version(&path) {
        Some((n, _)) if n >= OLDEST => Client::Fine(path),
        v => Client::TooOld(v.map(|v| v.1).unwrap_or_default()),
    }
}

#[cfg(unix)]
fn runs(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn runs(p: &Path) -> bool {
    p.is_file()
}

fn find() -> Option<PathBuf> {
    // (a stand-in, for tests)
    if let Some(p) = std::env::var_os("DRIVEDECK_CLIENT") {
        return Some(p.into());
    }
    let chosen = || -> Option<PathBuf> {
        let t = std::fs::read_to_string(crate::core::app_dir().join("settings.json")).ok()?;
        let v: serde_json::Value = serde_json::from_str(&t).ok()?;
        Some(PathBuf::from(v["client_path"].as_str()?)).filter(|p| p.is_absolute())
    };
    let home = crate::core::home();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let brew = std::env::var_os("HOMEBREW_PREFIX").map(PathBuf::from);
    chosen()
        .into_iter()
        .chain(std::env::split_paths(&path).map(|d| d.join("onedrive")))
        .chain([
            home.join(".local/bin/onedrive"),
            "/usr/local/bin/onedrive".into(),
        ])
        .chain(brew.map(|b| b.join("bin/onedrive")))
        .chain([
            "/home/linuxbrew/.linuxbrew/bin/onedrive".into(),
            home.join(".linuxbrew/bin/onedrive"),
        ])
        .find(|p| p.is_absolute() && runs(p))
}

/// What it says it is, if it answers soon.
fn version(client: &Path) -> Option<((u32, u32, u32), String)> {
    let mut child = Command::new(client)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = (&mut out).take(64 << 10).read_to_end(&mut b);
        b
    });
    let from = Instant::now();
    while child.try_wait().ok()?.is_none() {
        if from.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    number_in(&String::from_utf8_lossy(&reader.join().ok()?))
}

/// "onedrive v2.5.11-3-gabc123" -> (2, 5, 11), "2.5.11".
fn number_in(said: &str) -> Option<((u32, u32, u32), String)> {
    let word = said.split_whitespace().find_map(|w| {
        let w = w.trim_start_matches('v');
        (w.contains('.') && w.starts_with(|c: char| c.is_ascii_digit())).then_some(w)
    })?;
    let clean = word
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?;
    let mut n = clean.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let three = (n.next()?, n.next()?, n.next().unwrap_or(0));
    Some((three, clean.to_string()))
}

/// Someone is signing in. Dropped before it's done, it's called off.
pub struct SignIn {
    confdir: PathBuf,
    child: Child,
    stdin: Option<ChildStdin>,
    said: Arc<Mutex<String>>,
    readers: Vec<std::thread::JoinHandle<()>>,
    /// Where the address of the page is written down.
    page: PathBuf,
}

impl SignIn {
    /// Starts it: the browser opens. `confdir`: the folder that gets the sign-in, private and with
    /// nothing else syncing with it. `run`: a private folder for a moment's files.
    pub fn start(client: &Path, confdir: &Path, run: &Path) -> std::io::Result<SignIn> {
        let mut cmd = Command::new(client);
        cmd.arg("--confdir").arg(confdir);
        // (one that Microsoft doesn't take any more is replaced, not tried again)
        if confdir.join("refresh_token").exists() {
            cmd.arg("--reauth");
        }
        // (the client's libraries are the computer's, not those of an app that brings its own)
        cmd.env_remove("LD_LIBRARY_PATH").env_remove("APPDIR");
        let page = browser(&mut cmd, run)?;
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let said = Arc::new(Mutex::new(String::new()));
        let out = child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>);
        let err = child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>);
        let readers = [out, err]
            .into_iter()
            .flatten()
            .map(|mut from| {
                let said = said.clone();
                std::thread::spawn(move || {
                    let mut b = [0u8; 4096];
                    while let Ok(n @ 1..) = from.read(&mut b) {
                        let mut s = said.lock().unwrap_or_else(|e| e.into_inner());
                        // (as much as could matter)
                        if s.len() < 256 << 10 {
                            s.push_str(&String::from_utf8_lossy(&b[..n]));
                        }
                    }
                })
            })
            .collect();
        Ok(SignIn {
            confdir: confdir.into(),
            stdin: child.stdin.take(),
            child,
            said,
            readers,
            page,
        })
    }

    fn said(&self) -> String {
        self.said.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Microsoft's page, to open it again or copy it.
    pub fn page(&self) -> Option<String> {
        let noted = std::fs::read_to_string(&self.page).ok();
        noted
            .map(|p| p.trim().to_string())
            .filter(|p| p.starts_with("https://"))
            .or_else(|| {
                self.said()
                    .split_whitespace()
                    .find(|w| w.starts_with("https://login.") && w.contains("authorize"))
                    .map(String::from)
            })
    }

    /// The browser can't hand the sign-in back by itself: the address of the blank page it ends on is
    /// asked for (`address`).
    pub fn wants_address(&self) -> bool {
        self.stdin.is_some() && self.said().contains("Paste redirect URI here")
    }

    /// That address. An error, in words, when it can't be it.
    pub fn address(&mut self, typed: &str) -> Result<(), String> {
        let typed = typed.trim();
        if !typed.contains("code=") || typed.contains(char::is_whitespace) {
            return Err(tr!(
                "That doesn't look like the right address — it should contain \"code=\". Copy the whole address of the blank page you land on after logging in."
            ));
        }
        if let Some(mut to) = self.stdin.take() {
            let _ = writeln!(to, "{typed}");
            let _ = to.flush();
        }
        Ok(())
    }

    /// Has it ended, and how? To be asked twice a second or so.
    pub fn ended(&mut self) -> Option<Result<(), String>> {
        self.child.try_wait().ok().flatten()?;
        // (the last it says is often why)
        let from = Instant::now();
        while !self.readers.iter().all(|r| r.is_finished())
            && from.elapsed() < Duration::from_secs(1)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        if self.confdir.join("refresh_token").exists() {
            return Some(Ok(()));
        }
        let said = self.said();
        let last = said
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("Paste"));
        Some(Err(
            last.map_or_else(|| tr!("The sign-in didn't finish."), why_not)
        ))
    }
}

impl Drop for SignIn {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = std::fs::remove_file(&self.page);
    }
}

/// What the client says when it didn't work, as something a person can act on.
fn why_not(said: &str) -> String {
    let d = said.to_lowercase();
    let any = |w: &[&str]| w.iter().any(|w| d.contains(w));
    if any(&["--reauth", "invalid_grant", "authorisation code"]) {
        tr!(
            "Microsoft didn't accept the sign-in. Please try again, and make sure you finish logging in in the browser."
        )
    } else if any(&["timed out", "timeout"]) {
        tr!("The sign-in timed out. Please try again.")
    } else if any(&["aadsts"]) {
        tr!("Microsoft reported a problem: {}", said)
    } else if any(&["unable to reach", "network", "could not resolve"]) {
        tr!("Couldn't reach Microsoft. Check your internet connection and try again.")
    } else {
        said.to_string()
    }
}

/// The client opens the browser with `xdg-open`: a small one that's first in its PATH notes the address
/// down before it does. Says where.
#[cfg(unix)]
fn browser(cmd: &mut Command, run: &Path) -> std::io::Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let quoted = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let dir = run.join("sign-in");
    crate::core::create_private_dir(&dir)?;
    let page = dir.join("page");
    let _ = std::fs::remove_file(&page);
    let path = std::env::var_os("PATH")
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let open = dir.join("xdg-open");
    std::fs::write(
        &open,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$1\" > {}\nPATH={}\nexec xdg-open \"$@\"\n",
            quoted(&page.to_string_lossy()),
            quoted(&path)
        ),
    )?;
    std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o700))?;
    cmd.env("PATH", format!("{}:{path}", dir.display()));
    Ok(page)
}

/// (There's no such client there: see `client`.)
#[cfg(windows)]
fn browser(_: &mut Command, _: &Path) -> std::io::Result<PathBuf> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    #[test]
    fn no_client_is_looked_for() {
        assert_eq!(client(), Client::Missing);
        let d = std::env::temp_dir();
        let e = SignIn::start(Path::new("onedrive.exe"), &d, &d);
        assert!(e.is_err_and(|e| e.kind() == std::io::ErrorKind::Unsupported));
    }
}

// (their stand-ins for the client are shell scripts)
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn client(dir: &Path, does: &str) -> PathBuf {
        let p = dir.join("onedrive");
        std::fs::write(&p, format!("#!/bin/sh\n{does}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        p
    }

    /// (A program that was only just written is busy for a moment, when another test starts one meanwhile.)
    fn start(client: &Path, conf: &Path, run: &Path) -> std::io::Result<SignIn> {
        for _ in 0..50 {
            match SignIn::start(client, conf, run) {
                Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                done => return done,
            }
        }
        SignIn::start(client, conf, run)
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ddc-signin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("conf")).unwrap();
        d
    }

    fn wait(s: &mut SignIn) -> Result<(), String> {
        for _ in 0..200 {
            if let Some(r) = s.ended() {
                return r;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("it never ended");
    }

    #[test]
    fn versions() {
        let v = |t: &str| number_in(t).map(|v| v.0);
        assert_eq!(v("onedrive v2.5.11-3-gabc123"), Some((2, 5, 11)));
        assert_eq!(v("onedrive 2.4.25+np1"), Some((2, 4, 25)));
        assert_eq!(v("usage: onedrive"), None);
    }

    #[test]
    fn signs_in_when_the_browser_hands_it_back() {
        let d = folder("back");
        // (as the client does it: it's told only where its settings are)
        let c = client(
            &d,
            "[ \"$1\" = --confdir ] && [ $# = 2 ] || exit 3\necho token > \"$2/refresh_token\"",
        );
        let mut s = start(&c, &d.join("conf"), &d).unwrap();
        assert_eq!(wait(&mut s), Ok(()));
        // again: the old sign-in isn't the one that counts
        let c = client(
            &d,
            "[ \"$3\" = --reauth ] || { rm \"$2/refresh_token\"; echo no; }",
        );
        let mut s = start(&c, &d.join("conf"), &d).unwrap();
        assert_eq!(wait(&mut s), Ok(()));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn asks_for_the_address_and_says_what_went_wrong() {
        let d = folder("address");
        let c = client(
            &d,
            "echo 'Go to https://login.microsoftonline.com/common/authorize?x=1 now'\necho 'Paste redirect URI here: '\nread a\ncase \"$a\" in *code=good*) echo t > \"$2/refresh_token\";; *) echo 'invalid_grant';; esac",
        );
        for (typed, fine) in [
            ("https://x/?code=good", true),
            ("https://x/?code=bad", false),
        ] {
            let _ = std::fs::remove_file(d.join("conf/refresh_token"));
            let mut s = start(&c, &d.join("conf"), &d).unwrap();
            while !s.wants_address() {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(s.page().unwrap().contains("authorize"));
            assert!(s.ended().is_none());
            assert!(s.address("https://x/").is_err() && s.address("a code=b").is_err());
            s.address(typed).unwrap();
            assert_eq!(wait(&mut s).is_ok(), fine);
        }
        // called off: nothing goes on running
        let c = client(&d, "echo $$ > \"$2/pid\"; exec sleep 60");
        let s = start(&c, &d.join("conf"), &d).unwrap();
        let pid = loop {
            match std::fs::read_to_string(d.join("conf/pid")) {
                Ok(p) if !p.is_empty() => break p.trim().to_string(),
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        drop(s);
        assert!(!Path::new("/proc").join(pid).exists());
        std::fs::remove_dir_all(d).unwrap();
    }
}
