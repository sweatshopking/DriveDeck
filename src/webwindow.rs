//! Pages of a server that's only on Tailscale: the person's browser can't get there, as the computer isn't in it.
//! They open in a window of that same browser with a profile of its own, in which this one server (and what else is
//! in that Tailscale) goes through our connection. Everything else in it, such as a company's sign-in page, goes the
//! usual way. The way in is there for as long as the window is.

use crate::core;
use drivedeck_core::{nextcloud, tailnet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Opens a web page in the browser: as always, or in such a window.
pub fn open(url: &str) {
    match through(url) {
        true => core::run_detached(
            &core::self_command().to_string_lossy(),
            &["--web-window", url],
        ),
        false => core::run_detached("xdg-open", &[url]),
    }
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or("", |s| s.1);
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => host.split(':').next().unwrap_or_default(),
    }
}

/// Does a page need such a window?
pub fn through(url: &str) -> bool {
    // (reading the accounts marks their servers)
    nextcloud::accounts();
    // (the server may call itself by its full name there, whatever was typed)
    let there = host(url);
    let there = tailnet::goes_through(there) || tailnet::used() && tailnet::surely(there);
    there && !tailnet::by_itself(url)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Family {
    Chromium,
    Firefox,
}

/// What a browser is, by the name of its program or its Flatpak.
fn family(name: &str) -> Option<Family> {
    let n = name.to_lowercase();
    let is = |all: &[&str]| all.iter().any(|w| n.contains(w));
    if is(&[
        "firefox",
        "librewolf",
        "waterfox",
        "floorp",
        "zen-browser",
        "zen_browser",
    ]) {
        Some(Family::Firefox)
    } else if is(&["chrom", "vivaldi", "brave", "edge", "opera", "thorium"]) {
        Some(Family::Chromium)
    } else {
        None
    }
}

#[derive(Debug, PartialEq)]
struct Browser {
    /// The program with what always comes first ("flatpak run org.mozilla.firefox").
    line: Vec<String>,
    family: Family,
    /// Where it may keep a profile: Flatpaks and Snaps see little of the home folder.
    profile: PathBuf,
}

/// The start line of a .desktop file, without the places for addresses.
fn exec(desktop: &str) -> Option<Vec<String>> {
    let main = desktop.split("\n[").next()?;
    let line = main.lines().find_map(|l| l.strip_prefix("Exec="))?;
    let mut all = Vec::new();
    let (mut word, mut quoted, mut any) = (String::new(), false, false);
    let mut it = line.chars();
    while let Some(c) = it.next() {
        match c {
            '"' => (quoted, any) = (!quoted, true),
            '\\' if quoted => word.extend(it.next()),
            ' ' if !quoted => {
                if any || !word.is_empty() {
                    all.push(std::mem::take(&mut word));
                }
                any = false;
            }
            c => word.push(c),
        }
    }
    if any || !word.is_empty() {
        all.push(word);
    }
    // ("@@u %U @@" is how Flatpaks pass files on)
    all.retain(|w| !w.starts_with('%') && !w.starts_with("@@") && w != "--file-forwarding");
    (!all.is_empty()).then_some(all)
}

fn browser_of(line: Vec<String>, home: &Path, usual: &Path) -> Option<Browser> {
    let program = Path::new(&line[0])
        .file_name()?
        .to_string_lossy()
        .into_owned();
    if program == "flatpak" {
        let id = line.iter().skip(2).find(|w| !w.starts_with('-'))?.clone();
        return Some(Browser {
            family: family(&id)?,
            profile: home
                .join(".var/app")
                .join(&id)
                .join("data/drivedeck-window"),
            line,
        });
    }
    let snap = line.iter().find_map(|w| w.strip_prefix("/snap/bin/"));
    let snap = snap.map(|s| s.split('.').next().unwrap_or(s).to_string());
    // ("env BAMF_DESKTOP_FILE_HINT=… /snap/bin/firefox")
    let named = line.iter().find(|w| *w != "env" && !w.contains('='))?;
    Some(Browser {
        family: family(&Path::new(named).file_name()?.to_string_lossy())?,
        profile: match &snap {
            Some(s) => home.join("snap").join(s).join("common/drivedeck-window"),
            None => usual.to_path_buf(),
        },
        line,
    })
}

fn desktop_file(id: &str) -> Option<String> {
    let data = std::env::var("XDG_DATA_DIRS").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = vec![core::home().join(".local/share")];
    dirs.extend(data.split(':').filter(|d| !d.is_empty()).map(Into::into));
    dirs.push(core::home().join(".local/share/flatpak/exports/share"));
    for d in [
        "/usr/local/share",
        "/usr/share",
        "/var/lib/flatpak/exports/share",
        "/var/lib/snapd/desktop",
    ] {
        dirs.push(d.into());
    }
    dirs.iter()
        .find_map(|d| std::fs::read_to_string(d.join("applications").join(id)).ok())
}

/// Where such a window keeps what a browser keeps, unless the browser is a Flatpak or a Snap.
pub fn profile() -> PathBuf {
    drivedeck_core::core::data_home()
        .join(core::APP_ID)
        .join("window")
}

/// All that such windows have kept, whichever browser it was.
pub fn profiles() -> Vec<PathBuf> {
    let home = core::home();
    let inside = |dir: &str, then: &str| {
        let all = std::fs::read_dir(home.join(dir))
            .into_iter()
            .flatten()
            .flatten();
        let all = all.map(|e| e.path().join(then).join("drivedeck-window"));
        all.filter(|p| p.join(LOCK).is_file()).collect::<Vec<_>>()
    };
    let mut all = vec![profile()];
    all.extend(inside(".var/app", "data"));
    all.extend(inside("snap", "common"));
    all
}

/// Whoever has it is the first window, and holds the way in open.
const LOCK: &str = "drivedeck.lock";

/// The person's own browser, or else one that's there and can do it.
fn browser() -> Option<Browser> {
    let (home, own) = (core::home(), profile());
    let id = Command::new("xdg-settings")
        .args(["get", "default-web-browser"])
        .stderr(Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let theirs = id
        .filter(|i| !i.is_empty() && !i.contains('/'))
        .and_then(|i| desktop_file(&i))
        .and_then(|d| exec(&d))
        .and_then(|l| browser_of(l, &home, &own));
    theirs.or_else(|| {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        [
            "firefox",
            "chromium",
            "google-chrome-stable",
            "google-chrome",
            "chromium-browser",
            "vivaldi-stable",
            "vivaldi",
            "brave-browser",
            "brave",
            "microsoft-edge",
            "librewolf",
        ]
        .into_iter()
        .find(|b| dirs.iter().any(|d| d.join(b).is_file()))
        .and_then(|b| browser_of(vec![b.into()], &home, &own))
    })
}

/// Can such a window be opened here?
pub fn possible() -> bool {
    browser().is_some()
}

/// Which addresses go through the entrance: these servers' own, and other devices' of that Tailscale.
fn rules(hosts: &[String], device: &str, port: u16) -> String {
    let near = device.split_once('.').map_or(String::new(), |(_, net)| {
        format!("||dnsDomainIs(h,{})", serde_json::json!(format!(".{net}")))
    });
    let pac = format!(
        "function FindProxyForURL(u,h){{return {}.indexOf(h)>=0{near}?\"SOCKS5 127.0.0.1:{port}\":\"DIRECT\"}}",
        serde_json::json!(hosts)
    );
    format!(
        "data:application/x-ns-proxy-autoconfig,{}",
        drivedeck_core::cloud::part(&pac)
    )
}

fn command(b: &Browser, url: &str, rules: Option<&str>) -> std::io::Result<Command> {
    let mut c = Command::new(&b.line[0]);
    c.args(&b.line[1..]);
    let profile = b.profile.to_string_lossy();
    match b.family {
        Family::Chromium => {
            c.arg(format!("--user-data-dir={profile}"))
                .args(["--no-first-run", "--no-default-browser-check"]);
            if let Some(r) = rules {
                c.arg(format!("--proxy-pac-url={r}"));
            }
            c.arg(format!("--app={url}"));
        }
        Family::Firefox => {
            if let Some(r) = rules {
                let prefs = [
                    ("network.proxy.type", "2".to_string()),
                    (
                        "network.proxy.autoconfig_url",
                        serde_json::json!(r).to_string(),
                    ),
                    ("network.proxy.socks_remote_dns", "true".into()),
                    ("browser.shell.checkDefaultBrowser", "false".into()),
                    ("browser.aboutwelcome.enabled", "false".into()),
                    ("datareporting.policy.dataSubmissionEnabled", "false".into()),
                ];
                let all: String = prefs
                    .map(|(k, v)| format!("user_pref(\"{k}\", {v});\n"))
                    .concat();
                core::atomic_write(&b.profile.join("user.js"), all.as_bytes())?;
            }
            c.args(["--profile", &profile, "--new-window", url]);
        }
    }
    Ok(c)
}

/// `drivedeck --web-window <address>`: the window's own process, which holds the way in open.
pub fn run(url: &str) -> i32 {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return 2;
    }
    let failed = |why: &str| {
        crate::share::notify(&crate::tr!("Couldn't open the server's page"), why);
        1
    };
    let Some(b) = browser() else {
        return failed(&crate::tr!(
            "This needs Firefox, or a browser like Chrome. You can also open it on another device that's on your Tailscale."
        ));
    };
    if let Err(e) = core::create_private_dir(&b.profile) {
        return failed(&e.to_string());
    }
    // One of these for the profile: a second page goes to the browser that's there already, and its way in.
    let lock = std::fs::File::create(b.profile.join(LOCK));
    let first = lock.as_ref().is_ok_and(|f| f.try_lock().is_ok());
    let way = match first {
        false => None,
        true => {
            let made = tailnet::status().and_then(|s| Ok((s.device, tailnet::entrance()?)));
            match made {
                Ok(w) => Some(w),
                Err(why) => return failed(&why.words()),
            }
        }
    };
    // (the window stays open, and another server's page may come into it later on)
    nextcloud::accounts();
    let mut hosts = tailnet::all_through();
    hosts.push(host(url).to_lowercase());
    let rules = way
        .as_ref()
        .map(|(device, e)| rules(&hosts, device, e.port));
    let started = command(&b, url, rules.as_deref()).and_then(|mut c| {
        core::activate(&mut c)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    });
    match started {
        Ok(mut c) => {
            let _ = c.wait();
            0
        }
        Err(e) => failed(&e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(desktop: &str) -> Option<(Family, String, Vec<String>)> {
        let b = browser_of(exec(desktop)?, Path::new("/h"), Path::new("/d"))?;
        Some((b.family, b.profile.to_string_lossy().into_owned(), b.line))
    }

    #[test]
    fn browsers_are_known_however_they_are_installed() {
        let f = found(
            "[Desktop Entry]\nExec=firefox %u\n[Desktop Action x]\nExec=firefox --private-window",
        )
        .unwrap();
        assert_eq!(f, (Family::Firefox, "/d".into(), vec!["firefox".into()]));
        let v = found("[Desktop Entry]\nExec=/usr/bin/vivaldi-stable %U\n").unwrap();
        assert_eq!((v.0, v.1.as_str()), (Family::Chromium, "/d"));
        let p = found("[Desktop Entry]\nExec=/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=firefox --file-forwarding org.mozilla.firefox @@u %u @@\n").unwrap();
        assert_eq!(
            (p.0, p.1.as_str()),
            (
                Family::Firefox,
                "/h/.var/app/org.mozilla.firefox/data/drivedeck-window"
            )
        );
        assert_eq!(p.2.last().unwrap(), "org.mozilla.firefox");
        let s = found(
            "[Desktop Entry]\nExec=env BAMF_DESKTOP_FILE_HINT=/x.desktop /snap/bin/firefox %u\n",
        )
        .unwrap();
        assert_eq!(
            (s.0, s.1.as_str()),
            (Family::Firefox, "/h/snap/firefox/common/drivedeck-window")
        );
        let q = found("[Desktop Entry]\nExec=\"/opt/my apps/brave\" %U\n").unwrap();
        assert_eq!(q.2, ["/opt/my apps/brave"]);
        assert_eq!(found("[Desktop Entry]\nExec=konqueror %u\n"), None);
    }

    #[test]
    fn only_that_tailscale_goes_through() {
        let r = rules(
            &["cloud".into(), "nas".into()],
            "drivedeck-laptop.tail.test",
            4000,
        );
        let r = r
            .replace("%22", "\"")
            .replace("%28", "(")
            .replace("%29", ")")
            .replace("%2C", ",")
            .replace("%3D", "=")
            .replace("%7C", "|");
        assert!(
            r.contains("%5B\"cloud\",\"nas\"%5D.indexOf(h)%3E=0||dnsDomainIs(h,\".tail.test\")%3F"),
            "{r}"
        );
        assert_eq!(host("http://cloud:8080/x?y"), "cloud");
        assert_eq!(host("https://[fd7a::1]:1/x"), "fd7a::1");
    }
}

#[cfg(test)]
mod reader2 {
    use super::*;

    /// "nas" (or its number) was typed, and the server gives its full name, as its own settings say.
    #[test]
    fn the_servers_full_name_goes_through_too() {
        tailnet::through("nas", true);
        tailnet::through("100.101.102.103", true);
        assert!(through("https://nas/login"));
        assert!(through(
            "https://nas.tail1234.ts.net/index.php/login/v2/flow/x"
        ));
    }
}
