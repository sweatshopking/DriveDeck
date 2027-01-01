//! Shared plumbing: finding the onedrive client, accounts, config files, systemd units,
//! app settings and log parsing. Used by both the tray and the settings window.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Local, TimeZone};
use serde::{Deserialize, Serialize};

// accounts' config files, paths and file helpers shared with DriveDeck Photos
pub use drivedeck_core::core::*;

pub const MANAGED_MARK: &str = "# Managed by DriveDeck";
/// The mark units got before the app was renamed (0.4.x); `repair_managed_units` updates it.
pub const OLD_MANAGED_MARK: &str = "# Managed by linux-onedrive-gui";

/// The mark of a Nextcloud account's unit. It's another one because versions before 2.0 make every
/// unit with the usual mark run the OneDrive client.
const NEXTCLOUD_MARK: &str = "# Managed by DriveDeck (Nextcloud)";

fn is_mark(line: &str) -> bool {
    [MANAGED_MARK, OLD_MANAGED_MARK, NEXTCLOUD_MARK].contains(&line)
}

fn mark_for(confdir: &Path) -> &'static str {
    if is_nextcloud(confdir) {
        NEXTCLOUD_MARK
    } else {
        MANAGED_MARK
    }
}

/// A unit file this app wrote (now or under its old name).
pub fn is_managed(text: &str) -> bool {
    text.lines().any(is_mark)
}
/// Session-bus name the tray owns while it runs, so only one tray ever starts.
pub const TRAY_BUS_NAME: &str = "io.github.sweatshopking.DriveDeck.Tray";

// ---------------------------------------------------------------- paths
// (home, config_home, data_home, cache_home, app_dir: drivedeck-core, shared with DriveDeck Photos)

pub fn user_unit_dir() -> PathBuf {
    config_home().join("systemd/user")
}

/// The app's folder for things that only matter while you're logged in (the window's socket,
/// markers, the sign-in helper). It's in $XDG_RUNTIME_DIR, which only you can open; without one,
/// in your own cache folder rather than the shared /tmp, where another account could plant files.
pub fn runtime_dir() -> PathBuf {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(base) => base.join(APP_ID),
        None => std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home().join(".cache"))
            .join(APP_ID)
            .join("run"),
    };
    let _ = create_private_dir(&dir);
    dir
}

/// The command other processes should run to reach this app: the AppImage file when we are
/// inside one (its mount point changes every run), otherwise our own executable.
pub fn self_command() -> PathBuf {
    if let Ok(a) = std::env::var("APPIMAGE") {
        return PathBuf::from(a);
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(APP_ID));
    // After a package upgrade replaces our file, Linux reports the running one as
    // "<path> (deleted)"; the new version is at the original path.
    match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(original) => PathBuf::from(original),
        None => exe,
    }
}

/// Which file `self_command()` is right now: (device, inode, modification time).
fn program_file_identity() -> Option<(u64, u64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(self_command()).ok()?;
    Some((m.dev(), m.ino(), m.mtime()))
}

static STARTED_FROM: std::sync::OnceLock<Option<(u64, u64, i64)>> = std::sync::OnceLock::new();

/// Remembers which program file we were started from; call once at startup.
pub fn note_program_file() {
    STARTED_FROM.get_or_init(program_file_identity);
}

/// True once an update has put a different program file where we were started from (a
/// package upgrade, or a new AppImage saved over the old one). A missing file (moved, or
/// mid-install) doesn't count.
pub fn program_file_replaced() -> bool {
    match (STARTED_FROM.get(), program_file_identity()) {
        (Some(Some(then)), Some(now)) => now != *then,
        _ => false,
    }
}

/// The oldest OneDrive Client for Linux release this app works with. (Ubuntu's and Debian's own
/// `onedrive` packages are older than this and no longer supported by the client's author.)
pub const MIN_CLIENT_VERSION: (u32, u32, u32) = (2, 5, 0);
/// The client author's installation instructions, which cover every distribution.
pub const CLIENT_INSTALL_URL: &str =
    "https://github.com/abraunegg/onedrive/blob/master/docs/install.md";

/// The OneDrive Client for Linux installed on this computer: the one chosen in this app's settings
/// (About > Choose the client), else `onedrive` on PATH, else where a build from source or
/// Homebrew puts it (a desktop session's PATH often lacks ~/.local/bin and Homebrew's bin). The
/// app never ships its own copy, so the client keeps getting updates from its own packages.
pub fn client_binary() -> Option<PathBuf> {
    // lets the automated tests use a stand-in client
    if let Some(p) = std::env::var_os("DRIVEDECK_CLIENT") {
        return Some(PathBuf::from(p));
    }
    find_client(
        chosen_client_path(),
        which("onedrive"),
        std::env::var_os("HOME").map(PathBuf::from),
        std::env::var_os("HOMEBREW_PREFIX").map(PathBuf::from),
        executable_file,
    )
}

/// `client_binary`'s order, with the lookups passed in (for tests): the chosen one (if it is
/// still there and runnable: a removed one falls back to finding one, and the doctor says so),
/// PATH, then the usual places outside a desktop session's PATH.
fn find_client(
    chosen: Option<PathBuf>,
    on_path: Option<PathBuf>,
    home: Option<PathBuf>,
    brew_prefix: Option<PathBuf>,
    runnable: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(c) = chosen.filter(|c| runnable(c)) {
        return Some(c);
    }
    if on_path.is_some() {
        return on_path;
    }
    [
        home.as_ref().map(|h| h.join(".local/bin/onedrive")),
        Some(PathBuf::from("/usr/local/bin/onedrive")),
        // Homebrew on Linux: its own prefix if set, the shared install, a per-user install
        brew_prefix
            .filter(|p| p.is_absolute())
            .map(|p| p.join("bin/onedrive")),
        Some(PathBuf::from("/home/linuxbrew/.linuxbrew/bin/onedrive")),
        home.as_ref().map(|h| h.join(".linuxbrew/bin/onedrive")),
    ]
    .into_iter()
    .flatten()
    .find(|p| runnable(p))
}

/// The client chosen by hand in this app's settings ("client_path"), if any. Read on its own, not
/// through `AppSettings::load`: this runs often, and a damaged settings file must not be copied
/// aside again on every lookup (`load` does that).
pub fn chosen_client_path() -> Option<PathBuf> {
    let text = fs::read_to_string(AppSettings::path()).ok()?;
    chosen_client_from(&text)
}

fn chosen_client_from(settings_json: &str) -> Option<PathBuf> {
    let v: serde_json::Value = serde_json::from_str(settings_json).ok()?;
    let p = PathBuf::from(v.get("client_path")?.as_str()?);
    p.is_absolute().then_some(p)
}

/// Runs `<client> --version` (at most `limit`; a program that doesn't answer is stopped) and
/// returns what it printed (the first 64 KiB). Err(()) when it couldn't be run or didn't answer
/// in time.
fn client_version_of(path: &Path, limit: std::time::Duration) -> Result<String, ()> {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;
    let mut out = child.stdout.take().ok_or(())?;
    // read on a thread, and drain everything past what is kept: a full pipe must not keep the
    // program from exiting
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut std::io::Read::take(&mut out, 64 * 1024), &mut buf);
        let _ = std::io::copy(&mut out, &mut std::io::sink());
        buf
    });
    let until = std::time::Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < until => {
                std::thread::sleep(std::time::Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(());
            }
        }
    }
    Ok(String::from_utf8_lossy(&reader.join().unwrap_or_default()).to_string())
}

/// How long `onedrive --version` may take before the program is taken not to be the client
const CLIENT_VERSION_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Checks a program picked by hand as the client: an absolute path to a runnable file that says it
/// is the OneDrive Client for Linux 2.5.0 or newer. Ok(version text) or Err(what's wrong, for the
/// user).
pub fn validate_client(path: &Path) -> Result<String, String> {
    if !path.is_absolute() {
        return Err(crate::tr!("That isn't a full path to a program."));
    }
    // a copy the desktop's file chooser made for a sandboxed app: the sync service can't run it
    if path.starts_with("/run/user")
        && path
            .components()
            .nth(4)
            .is_some_and(|c| c.as_os_str() == "doc")
    {
        return Err(crate::tr!(
            "That is a temporary copy made by the file chooser, not the program itself. Choose it again from its real folder (for Homebrew: /home/linuxbrew/.linuxbrew/bin)."
        ));
    }
    if !executable_file(path) {
        return Err(crate::tr!(
            "{} isn't a program this computer can run.",
            path.display()
        ));
    }
    // the real client says "onedrive v2.5.7": any other program with a version number isn't it
    let said = client_version_of(path, CLIENT_VERSION_LIMIT).map(|t| {
        t.to_lowercase()
            .contains("onedrive")
            .then(|| parse_client_version(&t))
            .flatten()
    });
    match said {
        Err(()) => Err(crate::tr!(
            "{} didn't answer when asked for its version, so it isn't the OneDrive client.",
            path.display()
        )),
        Ok(None) => Err(crate::tr!(
            "{} doesn't say it is the OneDrive Client for Linux.",
            path.display()
        )),
        Ok(Some((v, label))) if v < MIN_CLIENT_VERSION => Err(crate::tr!(
            "That is version {} of the OneDrive client; this app needs 2.5.0 or newer.",
            label
        )),
        Ok(Some((_, label))) => Ok(label),
    }
}

/// Saves (or, with None, forgets) the client chosen by hand, in this app's own settings; the
/// client's configuration is never touched. Callers then re-point the sync services.
pub fn set_chosen_client(path: Option<&Path>) -> std::io::Result<()> {
    AppSettings::update(|s| s.client_path = path.map(Path::to_path_buf)).map(|_| ())
}

fn executable_file(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path_c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    path.is_file() && unsafe { libc::access(path_c.as_ptr(), libc::X_OK) == 0 }
}

pub fn which(prog: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(prog))
        .find(|p| executable_file(p))
}

/// DriveDeck Photos, the optional companion app, if it's on this PC: installed, or its AppImage
/// in ~/Applications (the newest).
pub fn photos_app() -> Option<PathBuf> {
    which("drivedeck-photos").or_else(|| {
        let dir = PathBuf::from(std::env::var_os("HOME")?).join("Applications");
        photos_appimage(&dir)
    })
}

fn photos_appimage(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n.starts_with("DriveDeck-Photos") && n.ends_with(".AppImage")
            }) && executable_file(p)
        })
        .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok())
}

/// A Command that runs the installed client (the bare name if it's missing, which then fails
/// with a clear "not found" that callers report).
pub fn client_command() -> Command {
    Command::new(client_binary().unwrap_or_else(|| PathBuf::from("onedrive")))
}

/// What we found when looking for the client.
#[derive(Clone, Debug, PartialEq)]
pub enum ClientCheck {
    Missing,
    /// It isn't there, and nothing here is on OneDrive: Nextcloud accounts sync without it
    NotNeeded,
    TooOld {
        path: PathBuf,
        version: String,
    },
    Ok {
        path: PathBuf,
        version: String,
    },
}

impl ClientCheck {
    pub fn is_ok(&self) -> bool {
        matches!(self, ClientCheck::Ok { .. } | ClientCheck::NotNeeded)
    }
}

/// There are accounts, and none of them is on OneDrive.
fn only_nextcloud() -> bool {
    // (the client also runs without a "config", with its defaults)
    let onedrive = |e: fs::DirEntry| {
        e.file_name().to_string_lossy().starts_with("onedrive")
            && ["config", "refresh_token"]
                .iter()
                .any(|f| e.path().join(f).exists())
    };
    !nextcloud_confdirs().is_empty()
        && !fs::read_dir(config_home())
            .into_iter()
            .flatten()
            .flatten()
            .any(onedrive)
}

/// Looks for the client and checks its version (`onedrive --version`, which may not hang this).
pub fn check_client() -> ClientCheck {
    let Some(path) = client_binary() else {
        return match only_nextcloud() {
            true => ClientCheck::NotNeeded,
            false => ClientCheck::Missing,
        };
    };
    match client_version_of(&path, CLIENT_VERSION_LIMIT)
        .ok()
        .and_then(|t| parse_client_version(&t))
    {
        Some((v, label)) if v >= MIN_CLIENT_VERSION => ClientCheck::Ok {
            path,
            version: label,
        },
        Some((_, label)) => ClientCheck::TooOld {
            path,
            version: label,
        },
        // it runs but doesn't say which version it is: too old or not the right program
        None => ClientCheck::TooOld {
            path,
            version: "unknown".into(),
        },
    }
}

/// Reads "onedrive v2.5.11" (or "v2.5.11-3-gabc123", "2.4.25+np1") into (2, 5, 11) and the text.
pub fn parse_client_version(text: &str) -> Option<((u32, u32, u32), String)> {
    text.split_whitespace().find_map(|w| {
        let w = w.trim_start_matches('v');
        let mut nums = w
            .split(|c: char| !c.is_ascii_digit())
            .map(|n| n.parse::<u32>().ok());
        let (a, b) = (nums.next()??, nums.next()??);
        let c = nums.next().flatten().unwrap_or(0);
        w.contains('.').then(|| ((a, b, c), w.to_string()))
    })
}

/// Config keys added after client 2.5.0, with the version that first knows each. The client refuses to
/// start on a key it doesn't know ("Unknown key in config file"), so none is written for an older one.
/// From each release's src/config.d (v2.5.0 to v2.5.12).
pub const KEY_SINCE: &[(&str, (u32, u32, u32))] = &[
    ("max_curl_idle", (2, 5, 3)),
    ("create_new_file_version", (2, 5, 4)),
    ("display_transfer_metrics", (2, 5, 4)),
    ("permanent_delete", (2, 5, 4)),
    ("disable_permission_set", (2, 5, 5)),
    ("write_xattr_data", (2, 5, 5)),
    ("delay_inotify_processing", (2, 5, 6)),
    ("force_session_upload", (2, 5, 6)),
    ("inotify_delay", (2, 5, 6)),
    ("recycle_bin_path", (2, 5, 6)),
    ("use_recycle_bin", (2, 5, 6)),
    ("disable_websocket_support", (2, 5, 8)),
    ("display_manager_integration", (2, 5, 8)),
    ("remove_source_folders", (2, 5, 8)),
    ("disable_version_check", (2, 5, 10)),
    ("mirror_local_state", (2, 5, 11)),
];

/// Whether a client of this version accepts `key` in its config. With the version unknown (no client, or
/// it didn't answer in time) only the keys every 2.5 client knows count: a wrong guess stops it starting.
pub fn client_knows(key: &str, client: Option<(u32, u32, u32)>) -> bool {
    match KEY_SINCE.iter().find(|(k, _)| *k == key) {
        Some((_, since)) => client.is_some_and(|version| version >= *since),
        None => true,
    }
}

type ClientSeen = Option<(
    PathBuf,
    Option<std::time::SystemTime>,
    Option<(u32, u32, u32)>,
)>;
static CLIENT_SEEN: std::sync::Mutex<ClientSeen> = std::sync::Mutex::new(None);

/// The installed client's version numbers, asked once per client program (path and change time),
/// since asking runs it.
pub fn client_numbers() -> Option<(u32, u32, u32)> {
    let path = client_binary()?;
    let changed = fs::metadata(&path).and_then(|m| m.modified()).ok();
    if let Ok(seen) = CLIENT_SEEN.lock()
        && let Some((p, c, v)) = seen.as_ref()
        && *p == path
        && *c == changed
    {
        return *v;
    }
    let numbers = client_version_of(&path, CLIENT_VERSION_LIMIT)
        .ok()
        .and_then(|t| parse_client_version(&t))
        .map(|(n, _)| n);
    if let Ok(mut seen) = CLIENT_SEEN.lock() {
        *seen = Some((path, changed, numbers));
    }
    numbers
}

/// The installed client's version numbers if they have been asked already (`client_numbers`), without
/// running it: for the window's own thread, which mustn't wait on it.
pub fn client_numbers_cached() -> Option<(u32, u32, u32)> {
    let seen = CLIENT_SEEN.lock().ok()?;
    let (p, _, v) = seen.as_ref()?;
    (client_binary().as_ref() == Some(p))
        .then_some(*v)
        .flatten()
}

/// The exit status the client ends with when it needs a full resync: 126 before client 2.5.12, 78 from it
/// (an unknown version gets the newer one). Units made by this app list both.
pub fn resync_exit_code(client: Option<(u32, u32, u32)>) -> u32 {
    match client {
        Some(v) if v < (2, 5, 12) => 126,
        _ => 78,
    }
}

// ---------------------------------------------------------------- app settings

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Schedule {
    pub enabled: bool,
    pub from: String, // "HH:MM"
    pub to: String,
}

impl Schedule {
    /// True when syncing is allowed right now. Windows may cross midnight.
    pub fn allows(&self, now: chrono::NaiveTime) -> bool {
        if !self.enabled {
            return true;
        }
        let (Some(a), Some(b)) = (parse_hhmm(&self.from), parse_hhmm(&self.to)) else {
            return true;
        };
        if a <= b {
            now >= a && now < b
        } else {
            now >= a || now < b
        }
    }
}

pub fn parse_hhmm(s: &str) -> Option<chrono::NaiveTime> {
    chrono::NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
}

fn is_zero_u8(n: &u8) -> bool {
    *n == 0
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct AccountPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// "personal", "business" or "sharepoint"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "is_default")]
    pub schedule: Schedule,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_resync: Option<bool>,
    /// Unix time until which a manual "Sync now" overrides the schedule.
    #[serde(skip_serializing_if = "is_zero")]
    pub override_until: i64,
    /// Unix time until which syncing is paused from the tray.
    #[serde(skip_serializing_if = "is_zero")]
    pub pause_until: i64,
    /// How long that pause was asked to be, as in `pause`: seconds, or -1 until tomorrow.
    #[serde(skip_serializing_if = "is_zero")]
    pub pause_secs: i64,
    /// The tray stopped it for a metered network or battery saver, so it starts it again after.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub device_held: bool,
    /// The drive holding the OneDrive folder went (systemd stopped the sync, see driveguard): the
    /// tray starts it again when the drive is back.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub drive_held: bool,
    /// Which drive the OneDrive folder is on (driveguard::which_drive), as the tray last saw it syncing there.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub drive_seen: String,
    /// Desktop folders (Documents, Pictures…) backed up into this account
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub backups: Vec<crate::backup::Backup>,
    /// The storage warning already given: 0 none, 90 nearly full, 100 full.
    #[serde(skip_serializing_if = "is_zero_u8")]
    pub quota_warned: u8,
}

impl AccountPrefs {
    pub fn paused(&self) -> bool {
        self.pause_until > Local::now().timestamp()
    }
    /// Whether the background service should be running right now. "Sync now" (the override)
    /// gets past a schedule and a metered network or battery saver for an hour.
    pub fn sync_allowed(&self) -> bool {
        self.sync_allowed_with(device_hold())
    }
    /// Checks the last device hold without doing desktop D-Bus work.
    pub fn sync_allowed_cached(&self) -> bool {
        self.sync_allowed_with(cached_device_hold())
    }
    fn sync_allowed_with(&self, hold: Option<Hold>) -> bool {
        let now = Local::now();
        let overridden = self.override_until > now.timestamp();
        !self.paused()
            && (self.schedule.allows(now.time()) || overridden)
            && (hold.is_none() || overridden)
    }
}

/// Which storage warning is due for an account using `used` of `total`, given the one already
/// given: Some(level) to warn now (and remember), None for no change. Back under 85% resets it,
/// so filling up again warns again.
pub fn quota_warning(used: u64, total: u64, warned: u8) -> Option<u8> {
    if total == 0 {
        return None;
    }
    let pct = used as f64 * 100.0 / total as f64;
    let level = if pct >= 100.0 {
        100
    } else if pct >= 90.0 {
        90
    } else if pct < 85.0 {
        0
    } else {
        warned // 85-90%: keep what was said, so it doesn't flap around 90%
    };
    (level != warned).then_some(level)
}

/// Why syncing is held back for the whole computer, as Windows does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// The network connection is marked as metered (a phone hotspot, a capped plan)
    Metered,
    /// The power profile is set to power saving (battery saver)
    PowerSaver,
}

type DeviceHoldCache = std::sync::Mutex<Option<(std::time::Instant, Option<Hold>)>>;
static DEVICE_HOLD_CACHE: std::sync::OnceLock<DeviceHoldCache> = std::sync::OnceLock::new();

fn device_hold_cache() -> &'static DeviceHoldCache {
    DEVICE_HOLD_CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

impl Hold {
    pub fn words(self) -> &'static str {
        match self {
            Hold::Metered => "metered connection",
            Hold::PowerSaver => "power saver",
        }
    }
}

/// The current hold, if the user wants syncing to pause for it (both on unless switched off in
/// App settings). Asked often, so the answer is kept for ten seconds.
pub fn device_hold() -> Option<Hold> {
    {
        let c = device_hold_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((at, h)) = *c
            && at.elapsed() < std::time::Duration::from_secs(10)
        {
            return h;
        }
    }
    // On a thread of its own: the tray icon's D-Bus service asks for this (the tooltip) from
    // inside its async runtime, where a blocking D-Bus call panics.
    let h = std::thread::spawn(|| {
        let s = AppSettings::load();
        if s.pause_on_metered.unwrap_or(true) && crate::dbus::network_metered() {
            Some(Hold::Metered)
        } else if s.pause_on_power_saver.unwrap_or(true) && crate::dbus::power_saver() {
            Some(Hold::PowerSaver)
        } else {
            None
        }
    })
    .join()
    .unwrap_or(None);
    let mut c = device_hold_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some((at, cached)) = *c
        && at.elapsed() < std::time::Duration::from_secs(10)
    {
        return cached;
    }
    *c = Some((std::time::Instant::now(), h));
    h
}

/// Returns the last device hold without waiting for its D-Bus refresh.
pub fn cached_device_hold() -> Option<Hold> {
    device_hold_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|(_, hold)| *hold)
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct AppSettings {
    /// Keyed by config directory path.
    pub accounts: BTreeMap<String, AccountPrefs>,
    /// Config directories the user removed but whose (unmanaged) service still exists.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
    /// The see-through window: None follows the desktop (see ui::glass_wanted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glass: Option<bool>,
    /// The colour of the icon in the app menu (share::MENU_COLOURS). None: the one it comes in
    #[serde(skip_serializing_if = "Option::is_none")]
    pub menu_colour: Option<String>,
    /// The size of the interface in percent (scale.rs). None follows the desktop
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interface_size: Option<u32>,
    /// Quitting the tray icon also stops syncing (until the app starts again)
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stop_sync_on_quit: bool,
    /// Look for new versions once a day (None: yes)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_updates: Option<bool>,
    /// The newest version the user was already told about
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_notified: Option<String>,
    /// The newest OneDrive Client for Linux release the user was already told about
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_update_notified: Option<String>,
    /// The user was told about DriveDeck Photos (photos.rs), or asked while setting up
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub photos_told: bool,
    /// The pictures of what Photos does were shown once, or it was already chosen or turned down
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub photos_shown: bool,
    /// Sync services started outside this app (see OutsideStart) the user chose to leave as they are
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub outside_start_kept: Vec<String>,
    /// Pause syncing on a metered network (None: yes)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pause_on_metered: Option<bool>,
    /// Pause syncing while battery saver is on (None: yes)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pause_on_power_saver: Option<bool>,
    /// Sync badges on files in Dolphin, Nemo and Caja (None: yes)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_badges: Option<bool>,
    /// Search OneDrive from KRunner (None: off; what's typed there goes to Microsoft)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub krunner_search: Option<bool>,
    /// Search OneDrive from the GNOME overview (None: off; what's typed there goes to Microsoft)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gnome_search: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_save: Option<ScreenshotSave>,
    /// The OneDrive client chosen by hand (About > Choose the client); None = found automatically.
    /// Kept as chosen, not resolved: Homebrew's bin/onedrive is a link into a versioned folder
    /// that changes with every upgrade.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_path: Option<PathBuf>,
    /// Prevents a fallback/default value from overwriting settings that could not be loaded.
    #[serde(skip)]
    load_error: Option<String>,
    /// The file as this copy read it: a save writes only what changed since then onto the file as
    /// it is now, so the tray and the window never wipe out each other's changes.
    #[serde(skip)]
    base: SettingsBase,
}

/// What a settings copy last read or wrote (a Mutex, so `save(&self)` can move it on).
#[derive(Debug, Default)]
pub struct SettingsBase(std::sync::Mutex<Option<serde_json::Value>>);

impl Clone for SettingsBase {
    fn clone(&self) -> Self {
        Self(std::sync::Mutex::new(self.get()))
    }
}

impl SettingsBase {
    fn get(&self) -> Option<serde_json::Value> {
        self.0.lock().map(|b| b.clone()).unwrap_or(None)
    }
    fn set(&self, v: serde_json::Value) {
        if let Ok(mut b) = self.0.lock() {
            *b = Some(v);
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ScreenshotTool {
    Spectacle,
    Flameshot,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ScreenshotSave {
    pub tool: ScreenshotTool,
    pub config_file: PathBuf,
    pub account: String,
    pub previous_value: Option<String>,
    pub applied_value: String,
}

impl AppSettings {
    pub fn path() -> PathBuf {
        app_dir().join("settings.json")
    }
    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }
    fn load_from(path: &Path) -> Self {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let s = Self::default();
                s.base.set(s.tidy_value());
                return s;
            }
            Err(e) => {
                return Self {
                    load_error: Some(crate::tr!("Couldn't read {}: {}", path.display(), e)),
                    ..Self::default()
                };
            }
        };
        let loaded: Result<Self, _> = serde_json::from_str(&text);
        if let Ok(s) = loaded {
            s.base.set(s.tidy_value());
            return s;
        }
        serde_json::from_str(&text).unwrap_or_else(|e| {
            // keep the damaged file aside, then carry on with defaults; if no copy can be kept,
            // refuse to save so the only copy isn't overwritten
            let mut settings = Self::default();
            match preserve_damaged_settings(path, &text) {
                Ok(aside) => eprintln!(
                    "{} couldn't be read ({e}); a copy was kept as {}",
                    path.display(),
                    aside.display()
                ),
                Err(copy_error) => {
                    settings.load_error = Some(crate::tr!(
                        "{} is damaged ({}) and no copy could be kept ({}), so it isn't replaced",
                        path.display(),
                        e,
                        copy_error
                    ));
                }
            }
            settings
        })
    }
    /// Applies a settings change while holding the cross-process lock for the whole transaction.
    /// Loading inside the lock prevents concurrent read-modify-write updates from losing fields.
    pub fn update(change: impl FnOnce(&mut Self)) -> std::io::Result<Self> {
        Self::update_at(&Self::path(), change)
    }
    pub fn update_if(change: impl FnOnce(&mut Self) -> bool) -> std::io::Result<Option<Self>> {
        Self::update_at_if(&Self::path(), change)
    }
    fn update_at(path: &Path, change: impl FnOnce(&mut Self)) -> std::io::Result<Self> {
        Self::update_at_if(path, |settings| {
            change(settings);
            true
        })
        .map(|settings| settings.expect("unconditional settings update writes"))
    }
    fn update_at_if(
        path: &Path,
        change: impl FnOnce(&mut Self) -> bool,
    ) -> std::io::Result<Option<Self>> {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        create_private_dir(dir)?;
        let lock = Self::lock_file(dir)?;
        lock.lock()?;
        let mut settings = Self::load_from(path);
        if !change(&mut settings) {
            return Ok(None);
        }
        settings.save_locked(path)?;
        Ok(Some(settings))
    }
    fn lock_file(dir: &Path) -> std::io::Result<fs::File> {
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("settings.lock"))
    }
    fn save_locked(&self, path: &Path) -> std::io::Result<()> {
        if let Some(error) = &self.load_error {
            return Err(std::io::Error::other(error.clone()));
        }
        let mine = self.tidy_value();
        let mine_now = mine.clone();
        let out = match (self.base.get(), fs::read_to_string(path)) {
            (Some(base), Ok(text)) => match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(theirs) => merge3(&base, &mine, &theirs),
                Err(_) => mine,
            },
            _ => mine,
        };
        let written = atomic_write(path, serde_json::to_string_pretty(&out).unwrap().as_bytes());
        if written.is_ok() {
            // a later save from this copy diffs against what this copy holds (not the merged file:
            // its own fields still hold the values it had, which aren't changes of ours)
            self.base.set(mine_now);
        }
        written
    }
    fn tidy_value(&self) -> serde_json::Value {
        let mut tidy = self.clone();
        tidy.base = SettingsBase::default();
        tidy.accounts.retain(|_, p| *p != AccountPrefs::default());
        serde_json::to_value(&tidy).unwrap_or(serde_json::Value::Null)
    }
    pub fn prefs(&self, confdir: &Path) -> AccountPrefs {
        self.accounts
            .get(&confdir.to_string_lossy().to_string())
            .cloned()
            .unwrap_or_default()
    }
    pub fn prefs_mut(&mut self, confdir: &Path) -> &mut AccountPrefs {
        self.accounts
            .entry(confdir.to_string_lossy().to_string())
            .or_default()
    }
}

/// A three-way merge of JSON: what `mine` changed from `base`, applied onto `theirs` (the file as it
/// is now). Objects merge key by key; anything else changed by us is ours, untouched is theirs.
fn merge3(
    base: &serde_json::Value,
    mine: &serde_json::Value,
    theirs: &serde_json::Value,
) -> serde_json::Value {
    use serde_json::Value;
    if mine == base {
        return theirs.clone();
    }
    let (Value::Object(b), Value::Object(m), Value::Object(t)) = (base, mine, theirs) else {
        return mine.clone();
    };
    let mut out = t.clone();
    let keys: std::collections::BTreeSet<&String> = b.keys().chain(m.keys()).collect();
    for k in keys {
        match (b.get(k), m.get(k)) {
            (bv, mv) if bv == mv => {}
            (Some(bv), None) => {
                // gone from ours (an account's choices back to defaults): take back only what we
                // had; what the other side added meanwhile stays
                match (bv, t.get(k)) {
                    (Value::Object(_), Some(tv @ Value::Object(_))) => {
                        let rest = merge3(bv, &Value::Object(Default::default()), tv);
                        if rest.as_object().is_some_and(|o| o.is_empty()) {
                            out.remove(k);
                        } else {
                            out.insert(k.clone(), rest);
                        }
                    }
                    _ => {
                        out.remove(k);
                    }
                }
            }
            (None, None) => {}
            (Some(bv), Some(mv)) => {
                let merged = match t.get(k) {
                    Some(tv) => merge3(bv, mv, tv),
                    None => mv.clone(),
                };
                out.insert(k.clone(), merged);
            }
            (None, Some(mv)) => {
                // new on our side (an account with default choices isn't stored): field by field
                let empty = if mv.is_object() {
                    Value::Object(Default::default())
                } else {
                    Value::Null
                };
                let merged = match t.get(k) {
                    Some(tv) => merge3(&empty, mv, tv),
                    None => mv.clone(),
                };
                out.insert(k.clone(), merged);
            }
        }
    }
    Value::Object(out)
}

/// Keeps each damaged settings file in its own exclusive backup. A pre-existing backup may
/// belong to an earlier incident and is not proof that the current contents were preserved.
fn preserve_damaged_settings(path: &Path, text: &str) -> std::io::Result<PathBuf> {
    static NEXT_DAMAGED: AtomicU64 = AtomicU64::new(0);
    let first = path.with_extension("json.damaged");
    // settings are read often: a backup that already holds exactly this text is enough
    let prefix = first
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    if let Some(dir) = first.parent()
        && let Ok(entries) = fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().starts_with(&prefix)
                && fs::read(entry.path()).is_ok_and(|old| old == text.as_bytes())
            {
                return Ok(entry.path());
            }
        }
    }
    for attempt in 0..32 {
        let backup = if attempt == 0 {
            first.clone()
        } else {
            let n = NEXT_DAMAGED.fetch_add(1, Ordering::Relaxed);
            PathBuf::from(format!("{}-{}-{n}", first.display(), std::process::id()))
        };
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&backup)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let saved = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all());
        if let Err(e) = saved {
            drop(file);
            let _ = fs::remove_file(&backup);
            return Err(e);
        }
        return Ok(backup);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "couldn't allocate a unique damaged-settings backup after 32 attempts",
    ))
}

/// Filesystems that can't store Unix permissions, where the client must not try to set them.
pub fn needs_disable_permission_set(dir: &Path) -> bool {
    let probe = dir
        .ancestors()
        .find(|a| a.exists())
        .unwrap_or(Path::new("/"));
    let out = Command::new("findmnt")
        .args(["-no", "FSTYPE", "-T"])
        .arg(probe)
        .output();
    let fs = out
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    matches!(
        fs.as_str(),
        "ntfs" | "ntfs3" | "fuseblk" | "vfat" | "exfat" | "msdos" | "cifs" | "smb3"
    )
}

// ---------------------------------------------------------------- systemd

pub fn systemctl(args: &[&str]) -> (bool, String) {
    match Command::new("systemctl")
        .arg("--user")
        .args(args)
        .stderr(Stdio::piped())
        .output()
    {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.success(), s)
        }
        Err(e) => (false, e.to_string()),
    }
}

pub fn unit_props(unit: &str, props: &str) -> HashMap<String, String> {
    systemctl(&["show", "-p", props, unit])
        .1
        .lines()
        .filter_map(|l| {
            l.split_once('=')
                .map(|(k, v)| (k.to_string(), v.to_string()))
        })
        .collect()
}

fn unit_props_batch(units: &[String], props: &str) -> HashMap<String, HashMap<String, String>> {
    unit_props_batch_with(units, props, |args| systemctl(args).1)
}

fn unit_props_batch_with(
    units: &[String],
    props: &str,
    run: impl FnOnce(&[&str]) -> String,
) -> HashMap<String, HashMap<String, String>> {
    if units.is_empty() {
        return HashMap::new();
    }
    let mut args = vec!["show", "-p", props];
    args.extend(units.iter().map(String::as_str));
    parse_unit_props_batch(&run(&args))
}

fn parse_unit_props_batch(output: &str) -> HashMap<String, HashMap<String, String>> {
    let mut all = HashMap::new();
    let mut current: HashMap<String, String> = HashMap::new();
    // (under each of its names: a unit file can be a link to another one)
    let mut done = |unit: &mut HashMap<String, String>| {
        let unit = std::mem::take(unit);
        let names = unit
            .get("Names")
            .into_iter()
            .flat_map(|n| n.split_whitespace());
        for name in names.chain(unit.get("Id").map(String::as_str)) {
            all.insert(name.to_string(), unit.clone());
        }
    };
    for line in output.lines() {
        // (an empty line is between two units: which property comes first depends on the version)
        if line.is_empty() {
            done(&mut current);
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key == "Id" && current.contains_key("Id") {
            done(&mut current);
        }
        current.insert(key.to_string(), value.to_string());
    }
    done(&mut current);
    all
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UnitState {
    pub exists: bool,
    pub active: bool,
    pub starting: bool,
    /// Failed and waiting to try again (systemd's Restart=on-failure)
    pub retrying: bool,
    pub failed: bool,
    pub enabled: bool,
    pub exit_status: Option<i32>,
    pub deactivating: bool,
    pub last_run: Option<String>,
    /// When its last stop began (not when it was done: a client can take a while to end)
    pub stop_began_monotonic: Option<u64>,
    pub active_enter_monotonic: Option<u64>,
    pub exec_start: Option<String>,
}

fn unit_state_from_props(p: &HashMap<String, String>) -> UnitState {
    let active = p.get("ActiveState").map(String::as_str).unwrap_or("");
    let sub = p.get("SubState").map(String::as_str).unwrap_or("");
    let retrying = active == "activating" && sub == "auto-restart";
    let at =
        |what: &str| -> Option<u64> { p.get(&format!("{what}TimestampMonotonic"))?.parse().ok() };
    UnitState {
        exists: p.get("LoadState").map(String::as_str) == Some("loaded"),
        active: matches!(active, "active" | "activating" | "reloading"),
        starting: (active == "activating" && !retrying) || sub == "start-pre",
        retrying,
        failed: active == "failed",
        enabled: p.get("UnitFileState").map(String::as_str) == Some("enabled"),
        exit_status: p
            .get("ExecMainStatus")
            .and_then(|s| s.parse().ok())
            .filter(|s| *s != 0),
        deactivating: active == "deactivating",
        last_run: p.get("ExecMainStartTimestampMonotonic").cloned(),
        // (one that never got going has no such moment: then it's when it was over)
        stop_began_monotonic: match (at("InactiveExit"), at("ActiveExit")) {
            (Some(started), Some(stopping)) if stopping >= started => Some(stopping),
            _ => at("InactiveEnter"),
        },
        active_enter_monotonic: at("ActiveEnter"),
        exec_start: p.get("ExecStart").cloned(),
    }
}

pub fn unit_state(unit: &str) -> UnitState {
    let p = unit_props(
        unit,
        "LoadState,ActiveState,SubState,UnitFileState,ExecMainStatus,ExecMainStartTimestampMonotonic,InactiveEnterTimestampMonotonic,InactiveExitTimestampMonotonic,ActiveExitTimestampMonotonic,ActiveEnterTimestampMonotonic,ExecStart",
    );
    unit_state_from_props(&p)
}

/// Reads a unit's state only once while building one account snapshot. Discovery and the status
/// refresh often need the same unit, and each uncached lookup starts a `systemctl` process.
pub(crate) fn cached_unit_state(
    cache: &mut HashMap<String, UnitState>,
    unit: &str,
    load: impl FnOnce(&str) -> UnitState,
) -> UnitState {
    cache
        .entry(unit.to_string())
        .or_insert_with(|| load(unit))
        .clone()
}

/// Name of the transient unit used for a one-off resync of an account: its folder's name, readable,
/// and a short fingerprint of the whole path, so two accounts never share one (`/a/onedrive` and
/// `/b/onedrive`, or `onedrive-work` and `onedrive_work`, whose names give the same slug).
pub fn resync_unit(confdir: &Path) -> String {
    format!(
        "{APP_ID}-resync-{}-{:08x}.service",
        slug(&confdir.file_name().unwrap_or_default().to_string_lossy()),
        path_fingerprint(confdir)
    )
}

/// FNV-1a over the path's parts (so `/x/onedrive/` and `/x//onedrive` give the same), folded to
/// 32 bits: stable between runs and versions.
fn path_fingerprint(p: &Path) -> u32 {
    use std::os::unix::ffi::OsStrExt;
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for part in p.components() {
        for b in part.as_os_str().as_bytes().iter().chain(b"/") {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    (h ^ (h >> 32)) as u32
}

/// The name 1.7.6 and before gave the resync job: one it started may still run after an update.
pub(crate) fn legacy_resync_unit(confdir: &Path) -> String {
    format!(
        "{APP_ID}-resync-{}.service",
        slug(&confdir.file_name().unwrap_or_default().to_string_lossy())
    )
}

/// The folder 1.7.6's job script named: `--confdir '<path>'` (shell-quoted), read back whole.
fn legacy_job_confdir(cmd: &str) -> Option<PathBuf> {
    let rest = cmd.split_once("--confdir '")?.1;
    let mut path = String::new();
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\'' {
            path.push(c);
        } else if rest_starts(&mut chars, "\\''") {
            path.push('\''); // '\'' = a quote in the path
        } else {
            return Some(PathBuf::from(path));
        }
    }
    None
}

fn rest_starts(chars: &mut std::iter::Peekable<std::str::Chars>, s: &str) -> bool {
    let ahead: String = chars.clone().take(s.chars().count()).collect();
    if ahead == s {
        for _ in 0..s.chars().count() {
            chars.next();
        }
        true
    } else {
        false
    }
}

/// The account's resync jobs running now (under today's name or the old one).
/// Only this account's are stopped (recovery, uninstall).
pub fn running_resync_units(confdir: &Path) -> Vec<String> {
    resync_jobs(confdir, false)
}

pub(crate) fn running_resync_units_cached(
    confdir: &Path,
    states: &HashMap<String, UnitState>,
) -> Vec<String> {
    // (one that wasn't among the answers is asked for by itself: these are stopped)
    let state = |unit: &str| {
        let known = states.get(unit).cloned();
        known.unwrap_or_else(|| unit_state(unit))
    };
    let mut out = Vec::new();
    let new = resync_unit(confdir);
    if state(&new).active {
        out.push(new);
    }
    // (another account's may have the same old name: only when it says it's this one's)
    let old = legacy_resync_unit(confdir);
    let job = state(&old);
    let of = job.exec_start.as_deref().and_then(legacy_job_confdir);
    if job.active && of.is_some_and(|p| p.components().eq(confdir.components())) {
        out.push(old);
    }
    out
}

/// Whether to wait for a resync: a 1.7.6 job whose folder can't be read back counts too (waiting
/// a little is safe, a second client isn't).
pub fn resync_running(confdir: &Path) -> bool {
    !resync_jobs(confdir, true).is_empty()
}

pub(crate) fn resync_running_cached(confdir: &Path, states: &HashMap<String, UnitState>) -> bool {
    let new = resync_unit(confdir);
    if states.get(&new).is_none_or(|s| s.active) {
        return true;
    }
    let old = legacy_resync_unit(confdir);
    let Some(state) = states.get(&old) else {
        return true;
    };
    if !state.active {
        return false;
    }
    match state.exec_start.as_deref().and_then(legacy_job_confdir) {
        Some(path) => path.components().eq(confdir.components()),
        None => true,
    }
}

fn resync_jobs(confdir: &Path, unsure_counts: bool) -> Vec<String> {
    let mut out = Vec::new();
    let new = resync_unit(confdir);
    if unit_state(&new).active {
        out.push(new);
    }
    // the old name was shared by folders with the same name: only this account's (its command
    // names this confdir, compared part by part: a trailing / or a // doesn't matter)
    let old = legacy_resync_unit(confdir);
    if unit_state(&old).active {
        let named = unit_props(&old, "ExecStart")
            .get("ExecStart")
            .and_then(|cmd| legacy_job_confdir(cmd));
        let ours = match named {
            Some(p) => p.components().eq(confdir.components()),
            None => unsure_counts,
        };
        if ours {
            out.push(old);
        }
    }
    out
}

pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "account".into()
    } else {
        out
    }
}

pub fn systemd_quote(s: &str) -> String {
    format!(
        "\"{}\"",
        s.chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    )
}

/// Writes (or rewrites) the user unit we manage for an account.
pub fn write_managed_unit(unit: &str, name: &str, confdir: &Path) -> std::io::Result<()> {
    let (client, first) = sync_program(confdir).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            crate::tr!("the OneDrive Client for Linux isn't installed"),
        )
    })?;
    fs::create_dir_all(user_unit_dir())?;
    let path = user_unit_dir().join(unit);
    let mut previous_guard = None;
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                crate::tr!("{} isn't a regular managed unit file", path.display()),
            ));
        }
        Ok(_) => {
            let text = fs::read_to_string(&path)?;
            if !is_managed(&text) || confdir_from_exec(&text).as_deref() != Some(confdir) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    crate::tr!(
                        "{} already belongs to another unit or account",
                        path.display()
                    ),
                ));
            }
            previous_guard = crate::driveguard::from_unit(&text);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let body = format!(
        "[Unit]\n\
         Description={} sync ({})\n\
         Documentation=https://github.com/sweatshopking/DriveDeck\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         {}\n\
         {}{}\n\
         \n\
         [Service]\n\
         {}\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         RestartPreventExitStatus=126 78{}\n\
         TimeoutStopSec=90\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        if first.is_empty() {
            "OneDrive"
        } else {
            "Nextcloud"
        },
        unit_text(name),
        condition_line(&client),
        drive_guard_lines(confdir, previous_guard.as_deref()),
        mark_for(confdir),
        exec_line(&client, first, confdir),
        // (it waits for the person then: `drivedeck_sync::run::WAITS`)
        // (and it has no window: a DriveDeck from before 2.0 in its place, which doesn't know that option, would open one)
        match first.is_empty() {
            true => "",
            false => " 77\nUnsetEnvironment=DISPLAY WAYLAND_DISPLAY",
        },
    );
    atomic_write(&path, body.as_bytes())?;
    let (ok, err) = systemctl(&["daemon-reload"]);
    if !ok {
        return Err(std::io::Error::other(crate::tr!(
            "systemd couldn't reload the user unit files: {}",
            err.trim()
        )));
    }
    Ok(())
}

/// Marks an account as in use by the settings window (a preview's dry run, a sign-in), which runs
/// the client itself with the account's unit stopped. While the marker exists and its window is
/// alive, nothing else may start that unit: two clients on one account can damage its database.
pub struct BusyMarker(PathBuf, String, fs::File);

/// Linux process start time in clock ticks, used with a PID so a recycled PID isn't mistaken for
/// the process that created a runtime marker.
pub fn process_start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let end = stat.rfind(") ")? + 2;
    stat[end..].split_whitespace().nth(19)?.parse().ok()
}

fn busy_path(confdir: &Path) -> PathBuf {
    runtime_dir()
        .join("busy")
        .join(slug(&confdir.to_string_lossy()))
}

impl BusyMarker {
    pub fn try_new(confdir: &Path) -> std::io::Result<Self> {
        Self::try_new_at(busy_path(confdir))
    }

    fn try_new_at(p: PathBuf) -> std::io::Result<Self> {
        if let Some(dir) = p.parent() {
            create_private_dir(dir)?;
        }
        let pid = std::process::id();
        let start = process_start_time(pid).ok_or_else(|| {
            std::io::Error::other(crate::tr!(
                "couldn't identify the current process for the busy marker"
            ))
        })?;
        let token = format!("{pid}:{start}");
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&p)?;
        // Hold an advisory lock for the marker's entire lifetime. Checking a stale PID and then
        // unlinking its path had a race: two contenders could both inspect the stale file, and
        // the slower one could remove the faster one's newly-created live marker.
        match file.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    crate::tr!("this account is already in use by another operation"),
                ));
            }
            Err(fs::TryLockError::Error(e)) => return Err(e),
        }
        let mut existing = String::new();
        file.read_to_string(&mut existing)?;
        let owner_is_live = if let Some((old_pid, old_start)) = existing.trim().split_once(':') {
            old_pid
                .parse::<u32>()
                .ok()
                .zip(old_start.parse::<u64>().ok())
                .is_some_and(|(pid, start)| {
                    Path::new(&format!("/proc/{pid}")).exists()
                        && process_start_time(pid) == Some(start)
                })
        } else {
            existing
                .trim()
                .parse::<u32>()
                .ok()
                .is_some_and(|pid| Path::new(&format!("/proc/{pid}")).exists())
        };
        if owner_is_live {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                crate::tr!("this account is already in use by another operation"),
            ));
        }
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        writeln!(file, "{token}")?;
        file.sync_all()?;
        Ok(BusyMarker(p, token, file))
    }
}

impl Drop for BusyMarker {
    fn drop(&mut self) {
        if fs::read_to_string(&self.0)
            .ok()
            .is_some_and(|token| token.trim() == self.1)
        {
            let _ = fs::remove_file(&self.0);
        }
        // Keep the lock until after the path check and unlink have completed.
        let _ = self.2.unlock();
    }
}

/// Whether the settings window is using this account right now.
/// Busy (a window's task holds the account), or its one-time resync / forced delete job is still
/// running: never start the background sync next to that (two clients on one database).
pub fn account_in_use(confdir: &Path) -> bool {
    account_busy(confdir) || resync_running(confdir)
}

pub fn account_busy(confdir: &Path) -> bool {
    let Some(value) = fs::read_to_string(busy_path(confdir)).ok() else {
        return false;
    };
    let value = value.trim();
    if let Some((pid, start)) = value.split_once(':') {
        let (Ok(pid), Ok(start)) = (pid.parse::<u32>(), start.parse::<u64>()) else {
            return false;
        };
        Path::new(&format!("/proc/{pid}")).exists() && process_start_time(pid) == Some(start)
    } else {
        value
            .parse::<u32>()
            .ok()
            .is_some_and(|pid| Path::new(&format!("/proc/{pid}")).exists())
    }
}

fn hold_path(unit: &str) -> PathBuf {
    runtime_dir().join("hold").join(slug(unit))
}

/// Stops a unit that keeps restarting into big-delete protection (each run would stop again,
/// and the client may notify each time), and keeps automatic starts (schedules, the app
/// starting) from starting it again. Called while systemd waits to restart it. Starting it on
/// purpose (`unit_action`) lifts the hold. Kept in the runtime folder, so a new login tries
/// again.
pub fn hold_for_big_delete(unit: &str) {
    let p = hold_path(unit);
    if let Some(dir) = p.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(&p, b"");
    run_detached("systemctl", &["--user", "stop", unit]);
}

pub fn unit_held(unit: &str) -> bool {
    hold_path(unit).exists()
}

pub fn release_hold(unit: &str) {
    let _ = fs::remove_file(hold_path(unit));
}

/// Restarts the sync units that are running, so they pick up a client that was just updated.
/// `done`: ones already restarted (by `repair_managed_units`).
pub fn restart_active_units(settings: &AppSettings, done: &[String]) {
    for acc in discover(settings) {
        if let Some(u) = &acc.unit
            && !done.contains(u)
            && !account_busy(&acc.confdir)
            && unit_state(u).active
        {
            systemctl(&["try-restart", u]);
        }
    }
}

/// Stops every account's sync service ("Quit and stop syncing"). Doesn't wait: systemd finishes
/// stopping them after we're gone. A full resync under way is left to finish.
pub fn stop_all_units(settings: &AppSettings) {
    let units: Vec<String> = discover(settings)
        .into_iter()
        .filter_map(|a| a.unit)
        .collect();
    if units.is_empty() {
        return;
    }
    let mut args = vec!["stop", "--no-block"];
    args.extend(units.iter().map(String::as_str));
    let _ = systemctl(&args);
}

/// Starts the enabled sync units that aren't running, e.g. ones skipped while the client was
/// missing. Pauses and schedules are applied by the tray right after, as usual.
pub fn start_idle_units(settings: &AppSettings) {
    for acc in discover(settings) {
        let Some(u) = &acc.unit else { continue };
        if account_in_use(&acc.confdir) {
            continue; // (a resync job holds no marker: never a client next to it)
        }
        let st = unit_state(u);
        if st.enabled
            && !st.active
            && acc.signed_in
            && !unit_held(u)
            && settings.prefs(&acc.confdir).sync_allowed()
            && drive_missing(&acc).is_none()
        {
            systemctl(&["start", u]);
        }
    }
}

/// This app's command for a .desktop file's Exec= line, quoted by the Desktop Entry rules:
/// `"`, `` ` ``, `$` and `\` escaped inside the quotes, the file format's own backslash escaping on
/// top of that, and `%` doubled so it isn't read as a field code.
pub fn desktop_exec() -> String {
    desktop_exec_arg(&self_command().to_string_lossy())
}

pub fn desktop_exec_arg(arg: &str) -> String {
    let mut out = String::from("\"");
    for c in arg.chars().map(|c| if c.is_control() { ' ' } else { c }) {
        match c {
            '"' | '`' | '$' => {
                out.push_str(r"\\");
                out.push(c);
            }
            '\\' => out.push_str(r"\\\\"),
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Text that is safe in a unit file setting: one line, and `%` (systemd's specifier marker) escaped.
pub fn unit_text(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .replace('%', "%%")
}

/// Why `folder` can't be used as an account's sync folder, if it can't.
pub fn unsuitable_sync_folder(folder: &Path) -> Option<String> {
    let shown = folder.display();
    if !folder.is_absolute() {
        return Some(crate::tr!(
            "The local folder must be a full path, like /home/you/OneDrive."
        ));
    }
    let text = folder.to_string_lossy();
    if text.contains('"') || text.chars().any(char::is_control) {
        return Some(crate::tr!(
            "The sync engine can't use a folder whose name contains double quotes. Pick or rename a folder without them."
        ));
    }
    let Some(checked) = canonicalize_with_missing_tail(folder) else {
        return Some(crate::tr!(
            "Couldn't safely resolve that folder path. Check its parent directories and try again."
        ));
    };
    let Some(home) = canonicalize_with_missing_tail(&home()) else {
        return Some(crate::tr!(
            "Couldn't safely resolve your home folder. Check the home-folder configuration."
        ));
    };
    if checked == home || home.starts_with(&checked) {
        let what = if checked == home {
            crate::tr!("everything in your home folder")
        } else {
            crate::tr!("everything on this computer")
        };
        return Some(crate::tr!(
            "Syncing {} would upload {}. Pick or create a folder inside your home folder, like {}.",
            shown,
            what,
            home.join("OneDrive").display()
        ));
    }
    for own in [config_home(), data_home()] {
        let Some(own) = canonicalize_with_missing_tail(&own) else {
            return Some(crate::tr!(
                "Couldn't safely resolve the application settings folders."
            ));
        };
        if checked.starts_with(&own) || own.starts_with(&checked) {
            return Some(crate::tr!(
                "{} holds your settings. Pick a different folder.",
                shown
            ));
        }
    }
    // where your own drives and shares are mounted. On Fedora Atomic (Silverblue, Kinoite, Bazzite) /mnt is a link
    // to /var/mnt, so a folder picked under /mnt resolves to /var/mnt/... (issue #4)
    let user_mounts = ["/run/media/", "/media/", "/mnt/", "/var/mnt/"];
    let system = [
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/opt", "/proc", "/root", "/run",
        "/sbin", "/srv", "/sys", "/tmp", "/usr", "/var",
    ];
    let under = |top: &str| checked == Path::new(top) || checked.starts_with(format!("{top}/"));
    // inside the home folder is never a system folder, even where /home is really /var/home
    // (Fedora Silverblue, Kinoite, Bazzite)
    if !checked.starts_with(&home)
        && !user_mounts
            .iter()
            .any(|m| checked.to_string_lossy().starts_with(m))
        && system.iter().any(|t| under(t))
    {
        return Some(crate::tr!(
            "{} is a system folder. Pick a folder in your home folder or on a drive of your own.",
            shown
        ));
    }
    if folder.is_file() {
        return Some(crate::tr!("{} is a file, not a folder.", shown));
    }
    None
}

/// Resolve symlinked existing ancestors and normalize a not-yet-created suffix.
fn canonicalize_with_missing_tail(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut resolved = PathBuf::from("/");
    for component in path.components() {
        match component {
            std::path::Component::RootDir => resolved = PathBuf::from("/"),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            std::path::Component::Normal(name) => {
                resolved.push(name);
                match fs::symlink_metadata(&resolved) {
                    Ok(_) => resolved = fs::canonicalize(&resolved).ok()?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return None,
                }
            }
            std::path::Component::Prefix(_) => return None,
        }
    }
    Some(resolved)
}

/// Resolves existing symlinks and normalizes any missing suffix of an absolute path.
pub fn resolve_path(path: &Path) -> Option<PathBuf> {
    canonicalize_with_missing_tail(path)
}

/// Whether two paths overlap after resolving symlinked existing ancestors.
pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    let Some(a) = canonicalize_with_missing_tail(a) else {
        return true;
    };
    let Some(b) = canonicalize_with_missing_tail(b) else {
        return true;
    };
    a.starts_with(&b) || b.starts_with(&a)
}

/// The lines that keep an account's unit off its OneDrive folder while the drive holding it is
/// absent (see driveguard), each ending in a newline; empty when it lives on the root or home drive.
fn drive_guard_lines(confdir: &Path, previous: Option<&Path>) -> String {
    let sync_dir = ClientConfig::load(confdir).sync_dir();
    match crate::driveguard::guard_mount(&sync_dir, &home(), &crate::driveguard::mounts(), previous)
    {
        Some(point) => crate::driveguard::unit_lines(&point) + "\n",
        None => String::new(),
    }
}

/// Makes a unit skip quietly, instead of failing every few seconds, if the client is uninstalled.
fn condition_line(program: &Path) -> String {
    format!(
        "ConditionPathExists={}",
        program.to_string_lossy().replace('%', "%%")
    )
}

/// Keeps our managed units running the installed client: follows it if it moves (e.g. from
/// /usr/local/bin to /usr/bin), and converts units from versions that ran it through this app.
/// Returns the units it restarted.
pub fn repair_managed_units() -> Vec<String> {
    let Ok(rd) = fs::read_dir(user_unit_dir()) else {
        return Vec::new();
    };
    let mut changed = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        let Ok(text) = fs::read_to_string(&p) else {
            continue;
        };
        if !is_managed(&text) {
            continue;
        }
        let Some(confdir) = confdir_from_exec(&text) else {
            continue;
        };
        let Some((client, first)) = sync_program(&confdir) else {
            continue; // nothing to point it at; it skips quietly until the client is installed
        };
        let exec = exec_line(&client, first, &confdir);
        let previous = crate::driveguard::from_unit(&text);
        let guard = drive_guard_lines(&confdir, previous.as_deref());
        let mut new = Vec::new();
        for l in text.lines() {
            if l.starts_with("ConditionPathExists=")
                || crate::driveguard::is_guard_line(l, previous.as_deref())
            {
                continue; // rewritten below
            }
            if is_mark(l) {
                new.push(condition_line(&client));
                new.extend(guard.lines().map(str::to_string));
                new.push(mark_for(&confdir).to_string());
                continue;
            }
            new.push(if l.starts_with("ExecStart=") {
                exec.clone()
            } else {
                l.to_string()
            });
        }
        let new = new.join("\n") + "\n";
        // only the old mark changed: no need to restart a sync for a comment
        let marked = |l| if is_mark(l) { mark_for(&confdir) } else { l };
        let only_mark = new.lines().eq(text.lines().map(marked));
        if new != text && atomic_write(&p, new.as_bytes()).is_ok() && !only_mark {
            changed.push(e.file_name().to_string_lossy().to_string());
        }
    }
    if changed.is_empty() {
        return changed;
    }
    systemctl(&["daemon-reload"]);
    restart_changed_units(
        &changed,
        |u| unit_state(u).enabled,
        |u| {
            systemctl(&["try-restart", u]);
        },
    );
    changed
}

fn restart_changed_units(
    units: &[String],
    mut enabled: impl FnMut(&str) -> bool,
    mut restart: impl FnMut(&str),
) {
    for unit in units {
        if enabled(unit) {
            restart(unit);
        }
    }
}

// ---------------------------------------------------------------- accounts

#[derive(Clone, Debug, PartialEq)]
pub struct AccountInfo {
    pub name: String,
    pub confdir: PathBuf,
    pub unit: Option<String>,
    pub managed: bool,
    pub sync_dir: PathBuf,
    pub drive_id: Option<String>,
    pub kind: String,
    pub signed_in: bool,
}

impl AccountInfo {
    /// Whether another account can't sync `dir` because this one syncs it, or something in it, already. One of another
    /// service can (see `drivedeck_core::shared`).
    pub fn in_the_way(&self, dir: &Path, nextcloud: bool) -> bool {
        self.is_nextcloud() == nextcloud && paths_overlap(&self.sync_dir, dir)
    }

    pub fn key(&self) -> String {
        self.confdir.to_string_lossy().to_string()
    }
    pub fn is_nextcloud(&self) -> bool {
        is_nextcloud(&self.confdir)
    }
    /// How its server is asked. (Read each time: DriveDeck Photos may have signed it in again.)
    pub fn nextcloud(&self) -> Result<Nextcloud, String> {
        nextcloud_account(&self.confdir).ok_or_else(|| drivedeck_core::nextcloud::words(401))
    }
    pub fn service(&self) -> &'static str {
        match self.is_nextcloud() {
            true => "Nextcloud",
            false => "OneDrive",
        }
    }
    /// The heading of a notification about it.
    pub fn title(&self) -> String {
        format!("{}: {}", self.service(), self.name)
    }
    /// A text about OneDrive, for this account.
    pub fn words(&self, text: String) -> String {
        match self.is_nextcloud() {
            true => about_nextcloud(&text),
            false => text,
        }
    }
    /// Takes the sign-in to its Nextcloud off this computer, unless DriveDeck Photos needs it: then it's only
    /// not synced any more.
    pub fn forget_sign_in(&self) {
        if let Some(a) = nextcloud_account(&self.confdir) {
            a.sign_out(APP_ID);
        }
    }
    pub fn kind_label(&self) -> &'static str {
        match self.kind.as_str() {
            "sharepoint" => "SharePoint library",
            "business" => "Work or school",
            "personal" => "Personal",
            "nextcloud" => "Nextcloud",
            _ => "OneDrive",
        }
    }
}

pub use drivedeck_core::nextcloud::Account as Nextcloud;

/// Names with "OneDrive" in them that texts were made with, the last ones.
static NAMES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Something with a name of the person's own, to be put into a text: `about_nextcloud` leaves it as it is.
pub fn a_name(name: &str) -> String {
    if name.contains("OneDrive") {
        let mut all = NAMES.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|n| n != name);
        all.push(name.to_string());
        let over = all.len().saturating_sub(200);
        all.drain(..over);
    }
    name.to_string()
}

/// A text about OneDrive, already in the person's language, for an account on Nextcloud. What's in a path or in quotes is
/// a name and stays: someone's folder may well be called OneDrive.
pub fn about_nextcloud(text: &str) -> String {
    if text.starts_with(&crate::tr!("Microsoft needs you to sign in again")) {
        return crate::tr!("The Nextcloud server needs you to sign in again.");
    }
    if !text.contains("OneDrive") {
        return text.to_string();
    }
    let text = text.replace("Microsoft OneDrive", "OneDrive");
    // (what a folder that was backed up is called from then on, whichever service has it)
    const KEPT: &str = "(copied to OneDrive)";
    let names = NAMES.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let kept = names.iter().map(|n| &n[..]).chain([KEPT]);
    let longest = kept.filter(|n| text.contains(n)).max_by_key(|n| n.len());
    if let Some((name, (a, b))) = longest.and_then(|n| Some((n, text.split_once(n)?))) {
        return format!("{}{name}{}", about_nextcloud(a), about_nextcloud(b));
    }
    let is_name = |w: &str| {
        let after = w.split_once("OneDrive").map_or("", |(_, r)| r);
        w.contains('/')
            || (w
                .trim_start_matches('(')
                .starts_with(['"', '“', '„', '«', '‘', '「'])
                && !after.starts_with(' '))
    };
    let (mut out, mut run) = (String::new(), String::new());
    for w in text.split_inclusive(char::is_whitespace) {
        if is_name(w.trim_end()) {
            out.push_str(&drivedeck_core::nextcloud::named(&run));
            run.clear();
            out.push_str(w);
        } else {
            run.push_str(w);
        }
    }
    out + &drivedeck_core::nextcloud::named(&run)
}

/// Is that the settings folder of a Nextcloud account? Those are all in one place, which DriveDeck Photos knows, too.
pub fn is_nextcloud(confdir: &Path) -> bool {
    confdir.parent() == Some(&drivedeck_core::nextcloud::dir())
}

pub fn nextcloud_account(confdir: &Path) -> Option<Nextcloud> {
    drivedeck_core::nextcloud::accounts()
        .into_iter()
        .find(|a| a.folder() == confdir)
}

/// The settings folders of the Nextcloud accounts that sync. (One that only DriveDeck Photos uses has no `config`.)
fn nextcloud_confdirs() -> Vec<PathBuf> {
    fs::read_dir(drivedeck_core::nextcloud::dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("config").exists())
        .collect()
}

/// The program that syncs an account, with what comes before its options: the OneDrive client, or for a Nextcloud
/// account this app itself. None: the client isn't installed.
pub fn sync_program(confdir: &Path) -> Option<(PathBuf, &'static [&'static str])> {
    match is_nextcloud(confdir) {
        true => Some((self_command(), &["--nextcloud-engine"])),
        false => client_binary().map(|c| (c, &[][..])),
    }
}

/// `sync_program`, ready for more options. Both take the same ones.
pub fn sync_command(confdir: &Path) -> Command {
    if !is_nextcloud(confdir) {
        return client_command();
    }
    let mut c = Command::new(self_command());
    c.arg("--nextcloud-engine");
    c
}

fn exec_line(program: &Path, first: &[&str], confdir: &Path) -> String {
    let first: String = first.iter().map(|f| format!(" {f}")).collect();
    format!(
        "ExecStart={}{first} --monitor --confdir {}",
        systemd_quote(&program.to_string_lossy()),
        systemd_quote(&confdir.to_string_lossy())
    )
}

/// The names of the services that sync accounts.
fn is_sync_unit(name: &str) -> bool {
    (name.starts_with("onedrive") || name.starts_with(NEXTCLOUD_UNIT)) && name.ends_with(".service")
}
const NEXTCLOUD_UNIT: &str = "drivedeck-nextcloud";

fn units_in(dir: &Path) -> Vec<(String, String)> {
    let Ok(rd) = fs::read_dir(dir) else {
        return vec![];
    };
    rd.flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            (is_sync_unit(&n) && !n.contains('@'))
                .then(|| (n, fs::read_to_string(e.path()).unwrap_or_default()))
        })
        .collect()
}

fn confdir_from_exec(text: &str) -> Option<PathBuf> {
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("ExecStart="))?;
    let mut words = shell_words(line.split_once('=')?.1);
    while let Some(w) = words.first() {
        if w == "--confdir" {
            return words
                .get(1)
                .map(|d| expand_tilde(&d.replace("%h", &home().to_string_lossy())));
        }
        if let Some(d) = w.strip_prefix("--confdir=") {
            return Some(expand_tilde(&d.replace("%h", &home().to_string_lossy())));
        }
        words.remove(0);
    }
    Some(config_home().join("onedrive"))
}

fn shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '"' | '\'') => {
                quote = Some(c);
                any = true;
            }
            (Some(q), c) if c == q => quote = None,
            (_, '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            (None, c) if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur).replace("%%", "%"));
                    any = false;
                }
            }
            (_, c) => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur.replace("%%", "%"));
    }
    out
}

fn description_name(text: &str) -> Option<String> {
    let d = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("Description="))?;
    let (a, b) = (d.find('(')?, d.rfind(')')?);
    // undo unit_text()'s escaping of systemd's % specifiers
    (b > a + 1).then(|| d[a + 1..b].replace("%%", "%"))
}

/// A sync service someone switched on outside this app for the whole computer: for every user at
/// login (`systemctl --global enable`, `system` false) or for this user at boot
/// (`systemctl enable onedrive@<user>`). The admin may have set it up on purpose, or an older
/// onedrive package left it behind; it keeps starting whatever this app does, so we only report
/// it, and switch it off only when asked.
/// Homebrew's own service for the client (`brew services start onedrive-cli`) counts too: it
/// syncs the default account alongside this app's service for it.
#[derive(Debug, Clone, PartialEq)]
pub struct OutsideStart {
    pub unit: String,
    pub kind: OutsideKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum OutsideKind {
    /// `systemctl --global enable`: at login, for everyone
    Everyone,
    /// `systemctl enable onedrive@<user>`: at boot
    Boot,
    /// `brew services start`: a user unit Homebrew wrote, switched on or running
    Homebrew,
}

impl OutsideKind {
    /// Switching it off needs the administrator's password
    pub fn needs_password(self) -> bool {
        self != OutsideKind::Homebrew
    }
}

pub fn outside_starts() -> Vec<OutsideStart> {
    let mut out = outside_starts_in(
        Path::new("/etc/systemd/user"),
        Path::new("/etc/systemd/system"),
        &login_name(),
    );
    for unit in homebrew_sync_units(&user_unit_dir()) {
        let st = unit_state(&unit);
        if st.enabled || st.active {
            out.push(OutsideStart {
                unit,
                kind: OutsideKind::Homebrew,
            });
        }
    }
    out
}

/// User units Homebrew's `brew services` wrote (homebrew.<formula>.service) that run the
/// OneDrive client, whatever the formula is called.
fn homebrew_sync_units(dir: &Path) -> Vec<String> {
    let Ok(rd) = fs::read_dir(dir) else {
        return vec![];
    };
    let mut out: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            if !(n.starts_with("homebrew.") && n.ends_with(".service")) {
                return None;
            }
            // a unit file is small; anything big isn't one of these
            let meta = e.metadata().ok()?;
            if !meta.is_file() || meta.len() > 64 * 1024 {
                return None;
            }
            let text = fs::read_to_string(e.path()).ok()?;
            let line = text
                .lines()
                .find(|l| l.trim_start().starts_with("ExecStart="))?;
            let words = shell_words(line.split_once('=')?.1);
            // ExecStart= may start with systemd's prefixes (-, @, +, !, :)
            let program = words.first()?.trim_start_matches(['-', '@', '+', '!', ':']);
            (Path::new(program).file_name()? == "onedrive").then_some(n)
        })
        .collect();
    out.sort();
    out
}

fn login_name() -> String {
    // getpwuid_r rather than getpwuid: the tray reads this from several threads
    // SAFETY: getuid has no preconditions; a zeroed passwd is a valid out-parameter
    let uid = unsafe { libc::getuid() };
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0; 1024];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    while buf.len() <= 1 << 20 {
        // SAFETY: buf outlives the call and its length is passed with it
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
        if rc == libc::ERANGE {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc != 0 || result.is_null() || pwd.pw_name.is_null() {
            break;
        }
        // SAFETY: on success pw_name points into buf, which is still alive
        return unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) }
            .to_string_lossy()
            .into_owned();
    }
    std::env::var("USER").unwrap_or_default()
}

fn outside_starts_in(user_dir: &Path, system_dir: &Path, login: &str) -> Vec<OutsideStart> {
    let mut out: Vec<OutsideStart> = Vec::new();
    let system_unit = format!("onedrive@{login}.service");
    for (dir, system) in [(user_dir, false), (system_dir, true)] {
        let Ok(rd) = fs::read_dir(dir) else { continue };
        for wants in rd.flatten() {
            if !wants.file_name().to_string_lossy().ends_with(".wants") {
                continue;
            }
            let Ok(units) = fs::read_dir(wants.path()) else {
                continue;
            };
            for u in units.flatten() {
                let unit = u.file_name().to_string_lossy().into_owned();
                let ours = if system {
                    !login.is_empty() && unit == system_unit
                } else {
                    unit.starts_with("onedrive") && unit.ends_with(".service")
                };
                let kind = if system {
                    OutsideKind::Boot
                } else {
                    OutsideKind::Everyone
                };
                if ours && !out.iter().any(|o| o.unit == unit && o.kind == kind) {
                    out.push(OutsideStart { unit, kind });
                }
            }
        }
    }
    out.sort_by(|a, b| (a.kind, &a.unit).cmp(&(b.kind, &b.unit)));
    out
}

/// Every account we can find: user units named onedrive*.service, plus config directories
/// (~/.config/onedrive*) that have a config or sign-in but no unit yet.
pub fn discover(settings: &AppSettings) -> Vec<AccountInfo> {
    discover_with_states(settings).0
}

/// Every account, hidden ones too: a hidden account's own service may still sync its folder, so
/// overlap checks (safety copies, backups) must see it even though the window doesn't list it.
pub fn discover_including_hidden(settings: &AppSettings) -> Vec<AccountInfo> {
    let mut all = settings.clone();
    all.hidden.clear();
    discover_with_states(&all).0
}

/// Every account we can find, and the systemd states discovery already read for its units.
/// Callers building live status can reuse those states instead of starting the same processes
/// again in the same refresh.
pub(crate) fn discover_with_states(
    settings: &AppSettings,
) -> (Vec<AccountInfo>, HashMap<String, UnitState>) {
    discover_with_states_and_units(settings, &[])
}

pub(crate) fn discover_with_states_and_units(
    settings: &AppSettings,
    extra_units: &[String],
) -> (Vec<AccountInfo>, HashMap<String, UnitState>) {
    let mut by_dir: BTreeMap<PathBuf, (Option<String>, bool, Option<String>)> = BTreeMap::new();
    let mut sys_units: Vec<(String, String)> = Vec::new();
    for d in [
        "/usr/lib/systemd/user",
        "/lib/systemd/user",
        "/etc/systemd/user",
    ] {
        sys_units.extend(units_in(Path::new(d)));
    }
    let user_units = units_in(&user_unit_dir());
    let user_names: Vec<&String> = user_units.iter().map(|(n, _)| n).collect();
    let mut all: Vec<(String, String, bool)> = user_units
        .iter()
        .map(|(n, t)| (n.clone(), t.clone(), true))
        .collect();
    for (n, t) in &sys_units {
        if !user_names.contains(&n) {
            all.push((n.clone(), t.clone(), false));
        }
    }
    let mut query_units: std::collections::BTreeSet<String> = extra_units.iter().cloned().collect();
    let mut confdirs: std::collections::BTreeSet<PathBuf> =
        settings.accounts.keys().map(PathBuf::from).collect();
    for (unit, text, _) in &all {
        if let Some(dir) = confdir_from_exec(text) {
            query_units.insert(unit.clone());
            confdirs.insert(dir);
            if let Some(point) = crate::driveguard::from_unit(text) {
                query_units.insert(crate::driveguard::mount_unit(&point));
            }
        }
    }
    if let Ok(rd) = fs::read_dir(config_home()) {
        for e in rd.flatten() {
            let p = e.path();
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with("onedrive")
                && p.is_dir()
                && (p.join("config").exists() || p.join("refresh_token").exists())
            {
                confdirs.insert(p);
            }
        }
    }
    confdirs.extend(nextcloud_confdirs());
    for dir in confdirs {
        query_units.insert(resync_unit(&dir));
        query_units.insert(legacy_resync_unit(&dir));
    }
    let properties = unit_props_batch(
        &query_units.iter().cloned().collect::<Vec<_>>(),
        "Id,Names,LoadState,ActiveState,SubState,UnitFileState,ExecMainStatus,ExecMainStartTimestampMonotonic,InactiveEnterTimestampMonotonic,InactiveExitTimestampMonotonic,ActiveExitTimestampMonotonic,ActiveEnterTimestampMonotonic,ExecStart",
    );
    let unit_states: HashMap<String, UnitState> = properties
        .iter()
        .map(|(unit, props)| (unit.clone(), unit_state_from_props(props)))
        .collect();
    for (unit, text, is_user) in all {
        let Some(dir) = confdir_from_exec(&text) else {
            continue;
        };
        if !is_user {
            // a distro-provided unit only counts once it is enabled or the account exists
            let st = unit_states.get(&unit).cloned().unwrap_or_default();
            if !st.enabled && !st.active && !dir.join("refresh_token").exists() {
                continue;
            }
        }
        let managed = is_managed(&text);
        let entry = by_dir.entry(dir).or_insert((None, false, None));
        // prefer an enabled unit if several point at the same config dir
        if entry.0.is_none() || unit_states.get(&unit).is_some_and(|s| s.enabled) {
            *entry = (Some(unit), managed, description_name(&text));
        }
    }
    if let Ok(rd) = fs::read_dir(config_home()) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            let p = e.path();
            if n.starts_with("onedrive")
                && p.is_dir()
                && (p.join("config").exists() || p.join("refresh_token").exists())
            {
                by_dir.entry(p).or_insert((None, false, None));
            }
        }
    }
    for p in nextcloud_confdirs() {
        by_dir.entry(p).or_insert((None, false, None));
    }
    // (its folder was removed, and only the service of it is left)
    by_dir.retain(|p, _| !is_nextcloud(p) || p.join("config").exists());

    let mut out: Vec<AccountInfo> = by_dir
        .into_iter()
        .filter(|(dir, _)| !settings.hidden.contains(&dir.to_string_lossy().to_string()))
        .map(|(confdir, (unit, managed, desc))| {
            let cfg = ClientConfig::load(&confdir);
            let prefs = settings.prefs(&confdir);
            let drive_id = cfg.get("drive_id").filter(|s| !s.is_empty());
            let cloud = is_nextcloud(&confdir);
            let kind = prefs.kind.clone().unwrap_or_else(|| {
                if cloud {
                    "nextcloud".into()
                } else if drive_id.is_some() {
                    "sharepoint".into()
                } else {
                    String::new()
                }
            });
            let base = confdir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let name = prefs.name.clone().or(desc).unwrap_or_else(|| {
                if cloud {
                    "Nextcloud".into()
                } else if base == "onedrive" {
                    match kind.as_str() {
                        "personal" => "Personal".into(),
                        "business" => "Work or school".into(),
                        _ => "OneDrive".into(),
                    }
                } else {
                    base.trim_start_matches("onedrive")
                        .trim_start_matches(['-', '_', '.'])
                        .to_string()
                }
            });
            let name = if name.is_empty() { base.clone() } else { name };
            AccountInfo {
                name,
                sync_dir: cfg.sync_dir(),
                signed_in: if cloud {
                    // (signed out here, DriveDeck Photos may still use it)
                    confdir.join("account.json").exists()
                        && confdir.join(format!("used-by-{APP_ID}")).exists()
                } else {
                    confdir.join("refresh_token").exists()
                },
                confdir,
                unit,
                managed,
                drive_id,
                kind,
            }
        })
        .collect();
    out.sort_by_key(|a| {
        (
            a.confdir != config_home().join("onedrive"),
            a.name.to_lowercase(),
        )
    });
    (out, unit_states)
}

/// The files the client keeps in a configuration folder, plus the "-shm"/"-wal" companions of its
/// databases and its resume files (`session_upload.*`, `resume_download.*`).
const CLIENT_FILES: &[&str] = &[
    "config",
    ".config.backup",
    ".config.hash",
    "refresh_token",
    "intune_account",
    "items.sqlite3",
    "items-dryrun.sqlite3",
    "sync_list",
    "sync_list.saved",
    ".sync_list.hash",
    "business_shared_items",
    ".business_shared_items.hash",
    // our own program's, for Nextcloud (the sign-in belongs to `Nextcloud::sign_out`)
    "sync.sqlite3",
    "sync.sqlite3.damaged",
    "history.sqlite3",
    "sync.lock",
    "client-push",
    "went-back.jsonl",
];

fn is_client_file(name: &str) -> bool {
    let db = name
        .strip_suffix("-shm")
        .or_else(|| name.strip_suffix("-wal"))
        .unwrap_or(name);
    CLIENT_FILES.contains(&db)
        || name.starts_with("session_upload.")
        || name.starts_with("resume_download.")
}

/// An account's settings folder must be a folder (a link to one is fine: dotfile managers make
/// those).
pub fn validate_confdir(confdir: &Path) -> std::io::Result<()> {
    let meta = fs::metadata(confdir)?;
    if !meta.is_dir() {
        return Err(std::io::Error::other(crate::tr!(
            "{} isn't a folder",
            confdir.display()
        )));
    }
    Ok(())
}

/// Deletes an account's configuration (its settings, sign-in and database). Only the client's
/// own files are deleted, and then the folder if that left it empty: a unit written by hand can
/// point the client at any folder, even the home folder or the one with the synced files, and
/// nothing else in it may go. Returns true when the folder itself is gone.
pub fn delete_confdir(confdir: &Path) -> std::io::Result<bool> {
    match validate_confdir(confdir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e),
    }
    for entry in fs::read_dir(confdir)? {
        let e = entry?;
        let is_file = !e.file_type()?.is_dir();
        if is_file && is_client_file(&e.file_name().to_string_lossy()) {
            fs::remove_file(e.path())?;
        }
    }
    // a linked folder (dotfile managers) keeps the link and what it points at
    if fs::symlink_metadata(confdir)?.file_type().is_symlink() {
        return Ok(false);
    }
    match fs::remove_dir(confdir) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e)
            if e.kind() == std::io::ErrorKind::DirectoryNotEmpty
                || e.raw_os_error() == Some(libc::ENOTEMPTY) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Makes sure an account has a background service, creating a managed one if needed.
pub fn ensure_unit(acc: &AccountInfo) -> std::io::Result<String> {
    if let Some(u) = &acc.unit {
        return Ok(u.clone());
    }
    let base = acc
        .confdir
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let stem = if acc.is_nextcloud() {
        format!("{NEXTCLOUD_UNIT}-{}", slug(&acc.name))
    } else if base == "onedrive" {
        "onedrive".to_string()
    } else {
        format!("onedrive-{}", slug(base.trim_start_matches("onedrive")))
    };
    for n in 1..=1000 {
        let unit = if n == 1 {
            format!("{stem}.service")
        } else {
            format!("{stem}-{n}.service")
        };
        let path = user_unit_dir().join(&unit);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match write_managed_unit(&unit, &acc.name, &acc.confdir) {
                    Ok(()) => return Ok(unit),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            }
            Ok(_) => {
                let belongs_here = fs::read_to_string(&path).is_ok_and(|text| {
                    is_managed(&text)
                        && confdir_from_exec(&text).as_deref() == Some(acc.confdir.as_path())
                });
                if belongs_here {
                    write_managed_unit(&unit, &acc.name, &acc.confdir)?;
                    return Ok(unit);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "couldn't find an unused service name after 1,000 attempts",
    ))
}

// ---------------------------------------------------------------- log parsing

#[derive(Clone, Debug, PartialEq)]
pub enum LogEvent {
    Syncing,
    Complete,
    /// The run finished, but some files didn't make it
    Partial,
    Error(String),
    /// The client couldn't reach Microsoft (no network yet after a resume, Wi-Fi gone, DNS down). It tries again on
    /// its own; not an error worth an alarm (issue #5). The text is the reason, or empty to keep the one before.
    Offline(String),
    /// The client reached Microsoft again ("Successfully reached the Microsoft OneDrive Service")
    Reachable,
    /// Microsoft told the client about a change: it's online, and it syncs that without a word when all is well
    Signal,
    File {
        kind: &'static str,
        path: String,
    },
    /// Our own program for Nextcloud made a folder online, or moved something on either side: nothing holds that back any more.
    /// The folder, or "this to that".
    Placed(String),
    /// Something that didn't sync is gone, the same on both sides, or can be read again
    Settled(String),
    /// One file the client couldn't sync; the rest of the account is fine.
    Blocked {
        path: String,
        reason: BlockReason,
    },
    /// A new client run: it re-checks every pending file, so old blocks are re-reported if
    /// they still apply.
    ClientStart,
    /// The client stopped rather than delete many items online ("big delete" protection)
    BigDelete,
    /// How far a large file's transfer has got (the client reports these every 5% or so)
    Progress {
        up: bool,
        path: String,
        percent: u8,
        /// "hh:mm:ss" left, when the client could tell
        eta: Option<String>,
        done: bool,
    },
    NeedsResync,
    NeedsLogin,
    /// The server shows another certificate than the one that was said yes to: that's asked when signing in
    NewCertificate,
    /// Linux's per-user limit on watched folders ran out: some folders' local changes go
    /// unnoticed until the next full check
    WatchLimit,
}

/// Why the client left one file alone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BlockReason {
    /// Open for editing (checked out or locked) by someone in SharePoint or Office
    Locked,
    /// Shared with this account as read-only, so changes can't go up
    ReadOnly,
    /// Shared as view-only without download permission
    NoDownload,
    /// OneDrive turned the upload away for now
    NotNow,
    // from here on only our own program for Nextcloud says so
    /// The server doesn't allow such a name
    Name,
    /// Two names that are the same on this drive or on the server
    SameName,
    /// Changed on both sides, and only one direction syncs
    BothChanged,
    /// No room for the account on the server
    ServerFull,
    /// No room on this computer
    DiskFull,
    TooBig,
    /// Someone has it open or locked on the server
    InUse,
    /// A link where a file or folder was
    Link,
    /// The drive that belongs there isn't connected
    Away,
    /// Left out by the settings by now, as it has grown too big
    LeftOut,
    /// Deleted online, and a program here has it open
    Open,
    /// Written to all the time
    Writing,
    /// The server, or this computer, said no for a reason of its own (which is in the log)
    Refused,
}

/// "Left alone (why): path"
fn left_alone(msg: &str) -> Option<LogEvent> {
    let (why, path) = drivedeck_sync::lines::left_alone(msg)?;
    Some(LogEvent::Blocked {
        path: path.trim().to_string(),
        reason: match why {
            "locked" => BlockReason::InUse,
            "read-only" => BlockReason::ReadOnly,
            "no-download" => BlockReason::NoDownload,
            "name" => BlockReason::Name,
            "same-name" => BlockReason::SameName,
            "both-changed" => BlockReason::BothChanged,
            "server-full" => BlockReason::ServerFull,
            "disk-full" => BlockReason::DiskFull,
            "too-big" => BlockReason::TooBig,
            "link" => BlockReason::Link,
            "away" => BlockReason::Away,
            "left-out" => BlockReason::LeftOut,
            "open" => BlockReason::Open,
            "writing" => BlockReason::Writing,
            _ => BlockReason::Refused,
        },
    })
}

/// The client's messages for a single file it couldn't sync, and why.
const BLOCKED_MESSAGES: [(&str, BlockReason); 4] = [
    (
        "Unable to upload this modified file as this is currently checked out or locked for editing by another user: ",
        BlockReason::Locked,
    ),
    (
        "Unable to upload this modified file as this was shared as read-only: ",
        BlockReason::ReadOnly,
    ),
    (
        "Unable to download this file as this was shared as read-only without download permission: ",
        BlockReason::NoDownload,
    ),
    (
        "Unable to upload this modified file at this point in time: ",
        BlockReason::NotNow,
    ),
];

/// A file left unsynced, kept until it syncs, goes away, or a new client run stops reporting it.
#[derive(Clone, Debug, PartialEq)]
pub struct Blocked {
    pub path: String,
    pub reason: BlockReason,
}

/// The journal snapshot and the tray both keep the newest 200 blocked files.
pub const MAX_TRACKED_BLOCKED: usize = 200;

/// Whether `LogEvent::Placed` is about this one. (A name may hold " to ", too: then any way to read it counts, as what still
/// waits is told of again under its new name.)
fn placed(what: &str, path: &str) -> bool {
    let from = what.strip_prefix(path);
    let to = what.strip_suffix(path);
    what == path
        || from.is_some_and(|r| r.starts_with(" to "))
        || to.is_some_and(|r| r.ends_with(" to "))
        || what.match_indices(" to ").any(|(at, _)| {
            path.strip_prefix(&what[..at])
                .is_some_and(|r| r.starts_with('/'))
        })
}

/// Keeps the list of blocked files up to date with one log event.
pub fn track_blocked(list: &mut Vec<Blocked>, ev: &LogEvent) {
    match ev {
        LogEvent::Blocked { path, reason } => {
            list.retain(|b| &b.path != path);
            list.push(Blocked {
                path: path.clone(),
                reason: *reason,
            });
            if list.len() > MAX_TRACKED_BLOCKED {
                list.remove(0);
            }
        }
        // uploaded, downloaded or deleted since: nothing left to do for it
        LogEvent::File { path, .. } | LogEvent::Settled(path) => list.retain(|b| &b.path != path),
        LogEvent::Placed(what) => list.retain(|b| !placed(what, &b.path)),
        LogEvent::ClientStart => list.clear(),
        _ => {}
    }
}

impl BlockReason {
    /// Changes the user made that aren't online. A view-only file is the sharer's choice, not
    /// something to keep flagging.
    pub fn needs_attention(self) -> bool {
        self != BlockReason::NoDownload
    }
}

/// The file's own name, safe to show: no control characters (a name can hold a newline) and
/// short enough for a menu or a line of text.
pub fn shown_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let name: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if name.chars().count() > 60 {
        let head: String = name.chars().take(57).collect();
        a_name(&format!("{head}…"))
    } else {
        a_name(&name)
    }
}

/// Plain words for the files that didn't sync, or "" when there are none.
pub fn blocked_text(list: &[Blocked]) -> String {
    let mut out = Vec::new();
    for b in list.iter().take(3) {
        let name = shown_name(&b.path);
        out.push(match b.reason {
            BlockReason::Locked => crate::tr!(
                "“{}” didn't upload: it's open for editing in SharePoint or Office (by someone else, or by you on another device), which locks it. Your changes are still on this PC. Once it's closed there, press “Sync now” to upload them.",
                name
            ),
            BlockReason::ReadOnly => crate::tr!(
                "“{}” didn't upload: it's shared with you as read-only, so your changes stay only on this PC.",
                name
            ),
            BlockReason::NoDownload => crate::tr!(
                "“{}” isn't on this PC: it's shared as view-only, without permission to download. Open it on the OneDrive website instead.",
                name
            ),
            BlockReason::NotNow => crate::tr!(
                "“{}” didn't upload: OneDrive turned it away for now. Your changes are still on this PC. Press “Sync now” to try again.",
                name
            ),
            BlockReason::Name => crate::tr!(
                "“{}” didn't upload: the server doesn't allow this name. Rename it and it syncs.",
                name
            ),
            BlockReason::SameName => crate::tr!(
                "“{}” doesn't sync: another file or folder has the same name there, or one that differs only in how it's written. Rename one of them.",
                name
            ),
            BlockReason::BothChanged => crate::tr!(
                "“{}” changed on this PC and online, and this account only syncs one way. Both stay as they are.",
                name
            ),
            BlockReason::ServerFull => crate::tr!(
                "“{}” didn't upload: there's no room left online. It's still on this PC.",
                name
            ),
            BlockReason::DiskFull => crate::tr!(
                "“{}” waits: there's no room left on this PC.",
                name
            ),
            BlockReason::TooBig => crate::tr!(
                "“{}” didn't upload: it's bigger than the server takes at once. Ask whoever looks after the server.",
                name
            ),
            BlockReason::InUse => crate::tr!(
                "“{}” didn't upload: someone is using it on the server just now. Your changes are still on this PC, and they're sent once it's free.",
                name
            ),
            BlockReason::Link => crate::tr!(
                "“{}” is a link to another place now, and links don't sync. What was in it is still online.",
                name
            ),
            BlockReason::Away => crate::tr!(
                "“{}” is on a drive that isn't connected. Nothing in it is changed online until it's back.",
                name
            ),
            BlockReason::Open => crate::tr!(
                "“{}” waits until it's closed: a program has it open.",
                name
            ),
            BlockReason::Refused => crate::tr!(
                "“{}” doesn't sync for now: the server or this computer refused it. It's tried again by itself.",
                name
            ),
            BlockReason::Writing => crate::tr!(
                "“{}” is being written to all the time, so it's sent once that stops.",
                name
            ),
            BlockReason::LeftOut => crate::tr!(
                "“{}” doesn't sync now: your settings leave it out, for its name or its size. What was synced before stays online.",
                name
            ),
        });
    }
    if list.len() > 3 {
        out.push(crate::tr!(
            "…and 1 more file." | "…and {n} more files." % (list.len() - 3)
        ));
    }
    out.join("\n")
}

/// A large file's progress line: `Uploading: <path> ... 62%  |  ETA    00:01:20`, or
/// `... 100% | DONE in 00:00:03` at the end (`Downloading: ` likewise).
fn parse_progress(msg: &str) -> Option<LogEvent> {
    let (up, rest) = if let Some(r) = msg.strip_prefix("Uploading: ") {
        (true, r)
    } else {
        (false, msg.strip_prefix("Downloading: ")?)
    };
    // the path can hold " ... " itself; the progress is after the last one
    let (path, tail) = rest.rsplit_once(" ... ")?;
    let (pct, after) = tail.trim_start().split_once('%')?;
    let percent: u8 = pct.trim().parse().ok().filter(|p| *p <= 100)?;
    let after = after.trim_start().strip_prefix('|')?.trim();
    let done = after.starts_with("DONE");
    let eta = after
        .strip_prefix("ETA")
        .map(str::trim)
        .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_digit() || c == ':'))
        .map(String::from);
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    Some(LogEvent::Progress {
        up,
        path: path.strip_prefix("./").unwrap_or(path).to_string(),
        percent,
        eta,
        done,
    })
}

/// One finished upload, download, deletion or new folder.
#[derive(Clone, Debug, PartialEq)]
pub struct FileActivity {
    pub when: DateTime<Local>,
    /// "↑", "↓", "✕" or "+", as in LogEvent::File
    pub kind: &'static str,
    pub path: String,
}

/// A large file on its way up or down.
#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    pub up: bool,
    pub path: String,
    pub percent: u8,
    pub eta: Option<String>,
    pub when: DateTime<Local>,
}

/// A transfer with no news for this long is taken to have stopped (the client was stopped, or
/// gave up on it without saying).
const TRANSFER_STALE_SECS: i64 = 600;

/// Recent file activity (newest first, at most `max`) and the transfers still under way, from
/// `journalctl` lines oldest first.
pub fn files_from(
    lines: &[String],
    now: DateTime<Local>,
    max: usize,
) -> (Vec<FileActivity>, Vec<Transfer>) {
    let mut recent: VecDeque<FileActivity> = VecDeque::new();
    let mut transfers: Vec<Transfer> = Vec::new();
    for line in lines {
        let Some((when, msg)) = split_journal_line(line) else {
            continue;
        };
        match parse_log(msg) {
            Some(LogEvent::Progress {
                up,
                path,
                percent,
                eta,
                done,
            }) => {
                transfers.retain(|t| t.path != path);
                if !done {
                    transfers.push(Transfer {
                        up,
                        path,
                        percent,
                        eta,
                        when,
                    });
                }
            }
            Some(LogEvent::File { kind, path }) => {
                transfers.retain(|t| t.path != path);
                recent.retain(|r| r.path != path);
                recent.push_front(FileActivity { when, kind, path });
                recent.truncate(max);
            }
            // a new run: whatever was under way was cut off
            Some(LogEvent::ClientStart) => transfers.clear(),
            _ => {}
        }
    }
    transfers.retain(|t| (now - t.when).num_seconds() < TRANSFER_STALE_SECS);
    (recent.into(), transfers)
}

/// The log lines `files_from` reads.
const FILE_LINE_PREFIXES: [&str; 12] = [
    "Uploading new file: ",
    "Uploading modified file: ",
    "Downloading file: ",
    "Deleting local file: ",
    "Moving this local file to the configured 'Recycle Bin': ",
    "Moving this local directory to the configured 'Recycle Bin': ",
    "Successfully deleted item from Microsoft OneDrive: ",
    "Created local directory: ",
    "Creating local directory: ",
    "Uploading: ",
    "Downloading: ",
    "Reading configuration file: ",
];

/// Recent file activity and transfers under way for one unit.
pub fn account_files(unit: &str, max: usize) -> (Vec<FileActivity>, Vec<Transfer>) {
    let pattern = FILE_LINE_PREFIXES
        .iter()
        .map(|p| for_both(&regex_escape(p.trim_end())))
        .collect::<Vec<_>>()
        .join("|");
    // newest first with -n, then turned around; plenty more than `max`, as transfers and
    // repeated files take lines too
    let lines = journal_grep(unit, &pattern, &["-n", "1500", "--reverse"])
        .map(oldest_first)
        .unwrap_or_else(|| journal_tail(unit, 1500));
    files_from(&lines, Local::now(), max)
}

/// The kind of file, for its icon: 0 other, 1 folder, 2 document, 3 spreadsheet, 4
/// presentation, 5 PDF, 6 picture, 7 video, 8 audio, 9 archive, 10 code, 11 text.
pub fn file_kind(path: &str, folder: bool) -> i32 {
    if folder {
        return 1;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let Some((_, ext)) = name.rsplit_once('.') else {
        return 0;
    };
    match ext.to_ascii_lowercase().as_str() {
        "doc" | "docx" | "docm" | "odt" | "rtf" | "pages" | "dot" | "dotx" => 2,
        "xls" | "xlsx" | "xlsm" | "ods" | "csv" | "tsv" | "numbers" => 3,
        "ppt" | "pptx" | "pptm" | "odp" | "key" | "pps" | "ppsx" => 4,
        "pdf" => 5,
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "heif" | "bmp" | "tif" | "tiff"
        | "svg" | "avif" | "raw" | "dng" | "cr2" | "cr3" | "nef" | "arw" | "orf" | "rw2"
        | "ico" => 6,
        "mp4" | "mov" | "mkv" | "avi" | "webm" | "m4v" | "wmv" | "mpg" | "mpeg" | "3gp" => 7,
        "mp3" | "wav" | "flac" | "m4a" | "aac" | "ogg" | "opus" | "wma" | "aiff" | "mid" => 8,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "iso" => 9,
        "rs" | "py" | "js" | "ts" | "html" | "htm" | "css" | "json" | "xml" | "sh" | "c"
        | "cpp" | "h" | "hpp" | "java" | "go" | "rb" | "php" | "yaml" | "yml" | "toml" | "sql"
        | "kt" | "swift" | "cs" => 10,
        "txt" | "md" | "log" | "ini" | "cfg" | "conf" => 11,
        _ => 0,
    }
}

const BIG_DELETE_COUNT: &str = "ERROR: The total number of items being deleted is: ";
const DELETING_ONLINE: &str = "Deleting item from Microsoft OneDrive: ";

/// What a big delete the client stopped for would have removed: the item it was deleting
/// online (a folder, usually) and how many items that is in all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BigDelete {
    pub path: Option<String>,
    pub count: Option<u64>,
    /// The other way round: gone from the server, and still here (our own program for Nextcloud stops for that too)
    pub here: bool,
}

/// Reads the newest big delete's details from `journalctl --reverse` lines (newest first).
fn big_delete_from(newest_first: &[String]) -> BigDelete {
    let mut out = BigDelete::default();
    for line in newest_first {
        let Some((_, msg)) = split_journal_line(line) else {
            continue;
        };
        let msg = drivedeck_sync::lines::as_onedrive(msg.trim());
        let msg = msg.as_ref();
        if out.count.is_none() {
            if let Some(n) = msg.strip_prefix(BIG_DELETE_COUNT) {
                out.count = n.trim().parse().ok();
            }
        } else if let Some(p) = msg.strip_prefix(drivedeck_sync::lines::WOULD_DELETE_HERE) {
            out.path = Some(p.trim().to_string());
            out.here = true;
            break;
        } else if let Some(p) = msg.strip_prefix(DELETING_ONLINE) {
            // the item it was about to delete, logged just before the count
            let p = p.trim();
            out.path = Some(p.strip_prefix("./").unwrap_or(p).to_string());
            break;
        }
    }
    out
}

/// Details of the newest big delete in the unit's log.
pub fn big_delete(unit: &str) -> BigDelete {
    let pattern = format!(
        "{}|{}|{}",
        regex_escape(BIG_DELETE_COUNT.trim_end()),
        regex_escape(drivedeck_sync::lines::WOULD_DELETE_HERE.trim_end()),
        for_both(&regex_escape(DELETING_ONLINE.trim_end()))
    );
    journal_grep(unit, &pattern, &["-n", "20", "--reverse"])
        .map(|lines| big_delete_from(&lines))
        .unwrap_or_default()
}

/// Plain words for a big delete the client stopped for.
pub fn big_delete_text(b: &BigDelete) -> String {
    if b.here {
        return crate::tr!(
            "{} are gone from the server. Syncing stopped before deleting them on this computer too, in case that was a mistake.\nChoose what to do below.",
            big_delete_what(b)
        );
    }
    crate::tr!(
        "{} were deleted on this computer. Syncing stopped before deleting them online too, in case that was a mistake.\nIf it was a mistake, put them back (for example from the Trash) and press “Sync now”. Otherwise choose what to do below.",
        big_delete_what(b)
    )
}

/// What a big delete removed, as the start of a sentence
pub fn big_delete_what(b: &BigDelete) -> String {
    // the client names what it was deleting (a folder, usually) and counts it with its contents
    match (&b.path, b.count) {
        (Some(p), Some(n)) => crate::tr!(
            "“{}” and what was in it ({} items in all)",
            shown_path(p),
            n
        ),
        (Some(p), None) => crate::tr!("“{}” and what was in it", shown_path(p)),
        (None, Some(n)) => crate::tr!("{} items", n),
        (None, None) => crate::tr!("Many items"),
    }
}

/// A relative path, safe to show: no control characters, and shortened from the front.
pub fn shown_path(path: &str) -> String {
    let p: Vec<char> = path
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if p.len() > 80 {
        let tail: String = p[p.len() - 77..].iter().collect();
        format!("\u{2026}{tail}")
    } else {
        p.into_iter().collect()
    }
}

/// A pattern for a line of the OneDrive client that finds our own program's, too.
fn for_both(pattern: &str) -> String {
    pattern.replace("Microsoft OneDrive", "(Microsoft OneDrive|Nextcloud)")
}

pub fn parse_log(msg: &str) -> Option<LogEvent> {
    let msg = drivedeck_sync::lines::as_onedrive(msg.trim());
    let msg = msg.as_ref();
    if let Some(e) = left_alone(msg) {
        return Some(e);
    }
    if let Some(path) = drivedeck_sync::lines::settled(msg) {
        return Some(LogEvent::Settled(path.to_string()));
    }
    if let Some(what) = drivedeck_sync::lines::placed(msg) {
        return Some(LogEvent::Placed(what.to_string()));
    }
    if msg.starts_with("Starting a sync with Microsoft OneDrive") {
        return Some(LogEvent::Syncing);
    }
    if msg.starts_with("Sync with Microsoft OneDrive is complete") {
        return Some(LogEvent::Complete);
    }
    if msg.starts_with("Sync with Microsoft OneDrive has completed, however") {
        return Some(LogEvent::Partial);
    }
    // the client's ways of saying so; its "--resync needed" debug lines and "cannot be used
    // with --resync" errors are not this
    if msg.contains("--resync")
        && (msg.contains("required")
            || msg.contains("must")
            || msg.contains("is needed to rebuild")
            || msg.starts_with("Please")
            || msg.starts_with("FATAL")
            || msg.starts_with("Re-run the client with"))
    {
        return Some(LogEvent::NeedsResync);
    }
    if msg.contains("requires authentication")
        || msg.contains("Please authorise this application")
        || msg.contains("re-authenticate")
        || msg.contains("re-authorise")
        || msg.contains("--reauth")
        || msg.contains("invalid_grant")
    {
        return Some(LogEvent::NeedsLogin);
    }
    if let Some(why) = msg.strip_prefix(drivedeck_sync::lines::CERTIFICATE) {
        return Some(match drivedeck_core::trust::Odd::from(why) {
            drivedeck_core::trust::Odd::Another => LogEvent::NewCertificate,
            why => LogEvent::Error(why.words()),
        });
    }
    if let Some(why) = msg.strip_prefix(drivedeck_sync::lines::TAILSCALE) {
        return Some(LogEvent::Error(
            drivedeck_core::tailnet::Why::from(why).words(),
        ));
    }
    // the client's three lines before it exits; checked before the general ERROR rule
    if msg.contains("An attempt to remove a large volume of data from OneDrive has been detected")
        || msg.starts_with(BIG_DELETE_COUNT)
        || msg.starts_with("ERROR: To delete a large volume of data use --force")
        || msg.starts_with(drivedeck_sync::lines::BIG_DELETE_HERE)
    {
        return Some(LogEvent::BigDelete);
    }
    if let Some(p) = parse_progress(msg) {
        return Some(p);
    }
    for (prefix, reason) in BLOCKED_MESSAGES {
        if let Some(path) = msg.strip_prefix(prefix) {
            let path = path.trim();
            let path = path.strip_prefix("./").unwrap_or(path).to_string();
            return Some(LogEvent::Blocked { path, reason });
        }
    }
    if msg.starts_with("Reading configuration file: ") {
        return Some(LogEvent::ClientStart);
    }
    if msg.contains(WATCH_LIMIT_MSG) {
        return Some(LogEvent::WatchLimit);
    }
    // can't reach Microsoft at all: the client says so either side of the API error, and tries again by itself
    // ("Cannot connect to the Microsoft OneDrive Service - Network Connection Issue: <reason>", then "Microsoft
    // OneDrive service is not reachable at this time. Will re-try on next sync attempt.")
    if let Some(rest) = msg.strip_prefix("Cannot connect to the Microsoft OneDrive Service") {
        let reason = rest.split_once(':').map(|(_, r)| r).unwrap_or("");
        return Some(LogEvent::Offline(if network_detail(reason) {
            api_error_text(reason)
        } else {
            String::new()
        }));
    }
    if msg.contains("OneDrive service is not reachable at this time") {
        return Some(LogEvent::Offline(String::new()));
    }
    if msg.starts_with("Successfully reached the Microsoft OneDrive Service") {
        return Some(LogEvent::Reachable);
    }
    if msg.starts_with("Received ") && msg.contains(" from WebSocket handler") {
        return Some(LogEvent::Signal);
    }
    // the client's API errors are a header ("...returned an error with the following message:")
    // and the reason on the next line; the reason replaces the header
    if let Some(detail) = msg.strip_prefix("Error Message:") {
        return Some(if network_detail(detail) {
            LogEvent::Offline(api_error_text(detail))
        } else {
            LogEvent::Error(api_error_text(detail))
        });
    }
    if msg.starts_with("ERROR") || msg.contains("ERROR:") || msg.starts_with("Unable to ") {
        return Some(LogEvent::Error(msg.to_string()));
    }
    for (prefix, kind, needs_done) in [
        ("Uploading new file: ", "↑", true),
        ("Uploading modified file: ", "↑", true),
        ("Downloading file: ", "↓", true),
        ("Deleting local file: ", "✕", false),
        // the same with the Trash on, where a folder goes as one
        (
            "Moving this local file to the configured 'Recycle Bin': ",
            "✕",
            false,
        ),
        (
            "Moving this local directory to the configured 'Recycle Bin': ",
            "✕",
            false,
        ),
        (
            "Successfully deleted item from Microsoft OneDrive: ",
            "✕",
            false,
        ),
        ("Created local directory: ", "+", false),
        // older clients said "Creating"
        ("Creating local directory: ", "+", false),
    ] {
        if let Some(rest) = msg.strip_prefix(prefix) {
            if needs_done && !msg.ends_with("done") {
                return None;
            }
            // (a path can hold " ... " itself: "done" comes after the last one)
            let path = match rest.rsplit_once(" ... ") {
                Some((path, _)) if needs_done => path,
                _ => rest.split(" ... ").next().unwrap_or(rest),
            };
            let path = path.trim();
            // newer clients print paths relative to the sync folder as "./a/b"
            let path = path.strip_prefix("./").unwrap_or(path).to_string();
            return Some(LogEvent::File { kind, path });
        }
    }
    None
}

/// curl's errors end with " on handle 7F54...", which means nothing to anyone
fn without_handle(detail: &str) -> &str {
    let detail = detail.trim();
    match detail.rsplit_once(" on handle ") {
        Some((d, h)) if !h.is_empty() && h.chars().all(|c| c.is_ascii_hexdigit()) => d,
        _ => detail,
    }
}

/// An API error that only means Microsoft couldn't be reached (no network, DNS down, a timeout)
fn network_detail(detail: &str) -> bool {
    let d = without_handle(detail).to_lowercase();
    d.contains("could not resolve")
        || d.contains("couldn't resolve")
        || d.contains("couldn't connect")
        || d.contains("could not connect")
        || d.contains("timeout was reached")
}

/// The reason from an API error's "Error Message:" line, in plain words where we know it
fn api_error_text(detail: &str) -> String {
    let detail = without_handle(detail);
    if network_detail(detail) {
        crate::tr!(
            "Couldn't reach Microsoft OneDrive ({}). Check your internet connection; syncing carries on once it's back.",
            detail
        )
    } else {
        crate::tr!("Microsoft OneDrive reported an error: {}", detail)
    }
}

/// Splits a `journalctl -o short-unix` line into (time, message).
pub fn split_journal_line(line: &str) -> Option<(DateTime<Local>, &str)> {
    let (ts, rest) = line.split_once(' ')?;
    let (_, msg) = rest.split_once("]: ")?;
    let secs = ts.split('.').next()?.parse::<i64>().ok()?;
    Some((Local.timestamp_opt(secs, 0).single()?, msg))
}

/// Where our icons live when we're not installed system-wide (AppImage or a source checkout).
pub fn icon_theme_path() -> Option<PathBuf> {
    let mut cands = Vec::new();
    if let Ok(appdir) = std::env::var("APPDIR") {
        cands.push(PathBuf::from(appdir).join("usr/share/icons"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        cands.push(dir.join("../share/icons"));
        cands.push(dir.join("../../../assets/icons")); // target/<profile>/<bin> in a checkout
        cands.push(dir.join("../../../../assets/icons"));
    }
    cands
        .into_iter()
        .find(|p| {
            p.join("hicolor/scalable/status/drivedeck-error.svg")
                .exists()
        })
        .map(|p| p.canonicalize().unwrap_or(p))
}

/// Only the log lines that matter for status, however busy the log is, oldest first.
/// Falls back to a plain tail on systems whose journalctl lacks --grep.
pub fn journal_status_lines(unit: &str) -> Vec<String> {
    // (the network lines too: "can't reach Microsoft" and "reached it again", issue #5)
    let pattern = &for_both(
        "Reading configuration file: |Starting a sync|Sync with Microsoft OneDrive is complete|Sync with Microsoft OneDrive has completed|ERROR|Error Message:|Unable to |--resync|--reauth|requires authentication|re-authenticate|re-authorise|invalid_grant|Cannot connect to the Microsoft OneDrive Service|not reachable at this time|Successfully reached the Microsoft OneDrive Service|signal.s. from WebSocket handler",
    );
    let out = Command::new("journalctl")
        .args([
            "--user",
            "-u",
            unit,
            "-n",
            // (Microsoft's signals can come twice a minute: what's between them still has to fit)
            "200",
            "-o",
            "short-unix",
            "--no-pager",
            "-q",
            // newest first, the one order every systemd version agrees on with --grep and -n
            "--reverse",
            "--grep",
            pattern,
        ])
        .output();
    match out {
        // exit status 1 with nothing on stderr just means "no matching lines"
        Ok(o) if o.status.success() || (o.status.code() == Some(1) && o.stderr.is_empty()) => {
            oldest_first(
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(String::from)
                    .collect(),
            )
        }
        _ => journal_tail(unit, 400),
    }
}

/// Sorts `short-unix` journal lines by their timestamp. journalctl --grep together with -n
/// returns the newest match first, unlike a plain tail.
/// Turns `journalctl --reverse` output around. The journal's own order is kept rather than
/// sorting by time: lines the client wrote together share a timestamp, and sorting can't tell
/// "sync started" from "sync complete" then.
fn oldest_first(mut newest_first: Vec<String>) -> Vec<String> {
    newest_first.reverse();
    newest_first
}

/// The files still blocked: the client's latest run reported them and they haven't synced since.
pub fn blocked_files(unit: &str) -> Vec<Blocked> {
    // the block messages and client starts only, newest first, then turned around
    let mut pattern = String::from("Reading configuration file: ");
    for (prefix, _) in BLOCKED_MESSAGES {
        pattern.push('|');
        pattern.push_str(&regex_escape(prefix.trim_end()));
    }
    pattern.push('|');
    pattern.push_str(&regex_escape(drivedeck_sync::lines::LEFT));
    let Some(lines) = journal_grep(unit, &pattern, &["-n", "200", "--reverse"]) else {
        return Vec::new();
    };
    let mut list = Vec::new();
    let mut since = None;
    for line in oldest_first(lines) {
        let Some((when, msg)) = split_journal_line(&line) else {
            continue;
        };
        if let Some(ev) = parse_log(msg) {
            match ev {
                LogEvent::Blocked { .. } if since.is_none() => since = Some(when),
                LogEvent::ClientStart => since = None,
                _ => {}
            }
            track_blocked(&mut list, &ev);
        }
    }
    let Some(since) = since.filter(|_| !list.is_empty()) else {
        return list;
    };
    // A file blocked earlier may have synced since, which only the busy file lines show. Read
    // newest first and stop once each currently blocked path's latest event is known; retaining
    // the entire journal since the first block would grow with the account's lifetime.
    let moved = drivedeck_sync::lines::MOVED.map(regex_escape);
    let pattern = list
        .iter()
        .map(|b| regex_escape(&b.path))
        .chain(moved)
        .collect::<Vec<_>>()
        .join("|");
    let since = format!("@{}", since.timestamp());
    replay_blocked_from_journal(unit, &pattern, &since, &list).unwrap_or(list)
}

struct BlockedReplay {
    wanted: HashSet<String>,
    latest: HashMap<String, Option<BlockReason>>,
}

impl BlockedReplay {
    fn new(blocked: &[Blocked]) -> Self {
        Self {
            wanted: blocked.iter().map(|b| b.path.clone()).collect(),
            latest: HashMap::new(),
        }
    }

    /// Lines arrive newest first, so the first file or blocked event wins for each path.
    fn observe(&mut self, event: &LogEvent) {
        let update = match event {
            LogEvent::Blocked { path, reason } => Some((path, Some(*reason))),
            LogEvent::File { path, .. } | LogEvent::Settled(path) => Some((path, None)),
            LogEvent::Placed(what) => {
                for p in self.wanted.iter().filter(|p| placed(what, p)) {
                    self.latest.entry(p.clone()).or_insert(None);
                }
                None
            }
            _ => None,
        };
        if let Some((path, state)) = update
            && self.wanted.contains(path)
        {
            self.latest.entry(path.clone()).or_insert(state);
        }
    }

    fn complete(&self) -> bool {
        self.latest.len() == self.wanted.len()
    }

    fn finish(self, blocked: &[Blocked]) -> Vec<Blocked> {
        blocked
            .iter()
            .filter_map(|b| match self.latest.get(&b.path) {
                Some(Some(reason)) => Some(Blocked {
                    path: b.path.clone(),
                    reason: *reason,
                }),
                Some(None) => None,
                None => Some(b.clone()),
            })
            .collect()
    }
}

fn replay_blocked_from_journal(
    unit: &str,
    pattern: &str,
    since: &str,
    blocked: &[Blocked],
) -> Option<Vec<Blocked>> {
    let mut child = Command::new("journalctl")
        .args([
            "--user",
            "-u",
            unit,
            "-o",
            "short-unix",
            "--no-pager",
            "-q",
            "--since",
            since,
            "--reverse",
            "--grep",
            pattern,
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let mut reader = BufReader::new(stdout);
    let mut replay = BlockedReplay::new(blocked);
    let mut line = String::new();
    loop {
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
        if let Some((_, msg)) = split_journal_line(&line)
            && let Some(event) = parse_log(msg)
        {
            replay.observe(&event);
            if replay.complete() {
                break;
            }
        }
        line.clear();
    }
    drop(reader);
    if replay.complete() {
        let _ = child.kill();
        let _ = child.wait();
        Some(replay.finish(blocked))
    } else {
        child.wait().ok()?.success().then(|| replay.finish(blocked))
    }
}

/// Lines of the unit's journal matching a PCRE2 pattern, or None if journalctl can't grep.
fn journal_grep(unit: &str, pattern: &str, extra: &[&str]) -> Option<Vec<String>> {
    let o = Command::new("journalctl")
        .args(["--user", "-u", unit, "-o", "short-unix", "--no-pager", "-q"])
        .args(extra)
        .args(["--grep", pattern])
        .stderr(Stdio::piped())
        .output()
        .ok()?;
    // exit status 1 with nothing on stderr just means "no matching lines"
    if !(o.status.success() || (o.status.code() == Some(1) && o.stderr.is_empty())) {
        return None;
    }
    Some(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(String::from)
            .collect(),
    )
}

/// Whether the newest run left out only files it gave a harmless reason for (see syncrun::LeftOut).
pub fn only_told_files_left(unit: &str) -> bool {
    let pattern = "Starting a sync with Microsoft OneDrive|\\.\\.\\. failed|Skipping uploading |Unable to (upload|download) this |File disappeared locally before ";
    let lines = journal_grep(unit, pattern, &["-n", "200", "--reverse"]).unwrap_or_default();
    let mut left = crate::syncrun::LeftOut::default();
    let mut whole = false;
    for line in oldest_first(lines) {
        if let Some((when, msg)) = split_journal_line(&line)
            && let Some(n) = crate::syncrun::parse(when.timestamp(), msg)
        {
            whole |= n == crate::syncrun::Note::Start;
            left.note(&n);
        }
    }
    // (a longer run than that could have had another one before)
    whole && left.only_told()
}

/// Escapes text for journalctl's --grep (PCRE2), so a file name matches literally.
fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if "\\.^$|?*+()[]{}".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Where to start following a unit's log: its last 400 lines, or the whole of the run under way when that is
/// longer, so that its files can be counted from the first.
pub fn follow_from(unit: &str) -> Vec<String> {
    let tail = vec!["-n".to_string(), "400".into()];
    let start = journal_grep(
        unit,
        &for_both("Starting a sync with Microsoft OneDrive|Reading configuration file: "),
        &["-n", "1", "--reverse"],
    );
    let Some(since) = start
        .as_deref()
        .and_then(|l| split_journal_line(l.first()?))
        .map(|(when, _)| format!("@{}", when.timestamp()))
    else {
        return tail;
    };
    // (well under 400, as more lines can come before the following starts)
    let long = Command::new("journalctl")
        .args(["--user", "-u", unit, "-o", "cat", "--no-pager", "-q"])
        .args(["-n", "300", "--since", &since])
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|o| o.stdout.iter().filter(|b| **b == b'\n').count() >= 300);
    if long {
        vec!["--no-tail".into(), "--since".into(), since]
    } else {
        tail
    }
}

pub fn journal_tail(unit: &str, lines: usize) -> Vec<String> {
    Command::new("journalctl")
        .args([
            "--user",
            "-u",
            unit,
            "-n",
            &lines.to_string(),
            "-o",
            "short-unix",
            "--no-pager",
            "-q",
        ])
        .stderr(Stdio::null())
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Unknown,
    Syncing,
    UpToDate,
    Error,
    Stopped,
    Off,
    Paused,
    Resyncing,
    SignedOut,
    NeedsResync,
    /// Stopped rather than delete many items online; the user decides
    BigDelete,
    /// The service is running but the client has gone quiet for far longer than its
    /// monitor_interval: stuck (a hung network call, a wedged process)
    Stalled,
    /// The client couldn't reach Microsoft and is waiting to try again (issue #5): no network yet after waking
    /// from sleep, Wi-Fi gone. Not an error: it carries on by itself once it gets through.
    Offline,
    /// The drive holding the OneDrive folder (a USB drive, a network share) isn't there: the service
    /// waits for it (driveguard) and starts again when it is back.
    NoDrive,
}

impl Phase {
    /// Our own status icons (assets/icons), so the tray looks the same on every desktop. They take the
    /// colour of the panel's text, and a problem is red.
    pub fn icon(self) -> &'static str {
        match self {
            Phase::Syncing | Phase::Unknown | Phase::Resyncing => "drivedeck-sync-symbolic",
            Phase::UpToDate => "drivedeck-ok-symbolic",
            Phase::Error
            | Phase::NeedsResync
            | Phase::SignedOut
            | Phase::BigDelete
            | Phase::Stalled => "drivedeck-error",
            Phase::Stopped | Phase::Off | Phase::Paused | Phase::Offline | Phase::NoDrive => {
                "drivedeck-off-symbolic"
            }
        }
    }
}

pub fn short_time(t: DateTime<Local>) -> String {
    if t.date_naive() == Local::now().date_naive() {
        t.format("%H:%M").to_string()
    } else {
        t.format("%b %-d, %H:%M").to_string()
    }
}

/// Live status of one account, combining systemd, the log and our own settings.
#[derive(Clone, Debug)]
pub struct Status {
    pub phase: Phase,
    pub last_complete: Option<DateTime<Local>>,
    /// When the client was last heard from, while it is Stalled
    pub stalled_since: Option<DateTime<Local>>,
    pub last_error: Option<String>,
    /// Files the client left unsynced while the account itself is fine
    pub blocked: Vec<Blocked>,
    /// What the big delete would remove (read only while the phase is BigDelete)
    pub big_delete: Option<BigDelete>,
    pub unit: UnitState,
}

impl Status {
    /// Files the user changed that couldn't go up.
    pub fn unsynced_changes(&self) -> usize {
        self.blocked
            .iter()
            .filter(|b| b.reason.needs_attention())
            .count()
    }

    pub fn text(&self, prefs: &AccountPrefs) -> String {
        match self.phase {
            Phase::Syncing if self.unit.starting => crate::tr!("Starting…"),
            Phase::Syncing => crate::tr!("Syncing…"),
            Phase::UpToDate if self.unsynced_changes() > 0 => {
                let n = self.unsynced_changes();
                crate::tr!("1 file not synced" | "{n} files not synced" % n)
            }
            Phase::UpToDate => match self.last_complete {
                Some(t) => crate::tr!("Up to date ({})", short_time(t)),
                None => crate::tr!("Up to date"),
            },
            Phase::Error => crate::tr!("Error"),
            Phase::Stopped => crate::tr!("Stopped"),
            Phase::Off => crate::tr!("Background sync off"),
            Phase::Paused if prefs.paused() => {
                match Local.timestamp_opt(prefs.pause_until, 0).single() {
                    Some(t) => crate::tr!("Paused until {}", short_time(t)),
                    None => crate::tr!("Paused"),
                }
            }
            Phase::Paused => match cached_device_hold() {
                Some(h) if prefs.schedule.allows(Local::now().time()) => {
                    crate::tr!("Paused: {}", h.words())
                }
                _ => crate::tr!("Paused by schedule until {}", prefs.schedule.from),
            },
            // a full resync, or the deletions the user approved after a big delete
            Phase::Resyncing => crate::tr!("Applying changes…"),
            Phase::SignedOut => crate::tr!("Signed out"),
            Phase::NeedsResync => crate::tr!("Needs a full resync"),
            Phase::BigDelete => crate::tr!("Stopped to protect your files"),
            Phase::Stalled => match self.stalled_since {
                Some(t) => crate::tr!("Not responding since {}", short_time(t)),
                None => crate::tr!("Not responding"),
            },
            Phase::Unknown => crate::tr!("Waiting for first sync"),
            Phase::Offline => crate::tr!("Waiting for the network"),
            Phase::NoDrive => crate::tr!("Waiting for the drive"),
        }
    }
}

/// What the client logs (once, while setting up its folder watches) when the limit runs out
pub const WATCH_LIMIT_MSG: &str =
    "The user limit on the total number of inotify watches has been reached";

/// Linux's per-user limit on folders watched for changes (shared by every program you run)
pub fn watch_limit() -> Option<u64> {
    fs::read_to_string("/proc/sys/fs/inotify/max_user_watches")
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// What to raise it to: double, at least the 524288 most desktops use now, at most 8 million
/// (each watch costs about 1 KB of kernel memory, and only while it's in use).
pub fn suggested_watch_limit(now: u64) -> u64 {
    now.saturating_mul(2).clamp(524_288, 8_388_608).max(now)
}

/// Whether the client running in `unit` hit the watch limit since it last started.
pub fn watch_limit_hit(unit: &str) -> bool {
    let out = Command::new("journalctl")
        .args([
            "--user",
            "-u",
            unit,
            "-n",
            "1",
            "-o",
            "cat",
            "--no-pager",
            "-q",
        ])
        .args(["--reverse", "--grep"])
        .arg(format!("Reading configuration file: |{WATCH_LIMIT_MSG}"))
        .output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(WATCH_LIMIT_MSG))
}

/// Raises the watch limit now and for good, after the user asked to: one password prompt. Our
/// own file in /etc/sysctl.d, so it's clear where it came from and simple to remove.
pub fn raise_watch_limit(to: u64) -> Result<(), String> {
    let script = r#"mkdir -p /etc/sysctl.d &&
printf '# Written by DriveDeck when you chose "Raise the limit". Delete this file to undo.\nfs.inotify.max_user_watches = %s\n' "$1" >/etc/sysctl.d/90-drivedeck-inotify.conf &&
echo "$1" >/proc/sys/fs/inotify/max_user_watches"#;
    let out = Command::new(crate::clientinstall::elevate())
        .args(["/bin/sh", "-c", script, "sh", &to.to_string()])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| crate::tr!("Couldn't ask for the password: {}", e))?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(126) => Err(crate::tr!(
            "Nothing was changed (the password window was closed)."
        )),
        Some(127) => Err(crate::tr!(
            "Nothing was changed: your computer didn't allow it."
        )),
        _ => Err(crate::tr!(
            "That didn't work: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Bytes free for you on the drive holding `path` (or its nearest existing parent: a sync
/// folder may not exist yet).
pub fn free_space(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|p| p.exists())?;
    let c = std::ffi::CString::new(existing.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: c is a valid C string and st a writable statvfs for the call
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

/// How long a running client may stay silent before it counts as stuck. In --monitor mode it
/// logs "Sync with Microsoft OneDrive is complete" after every pass (every monitor_interval,
/// 300 s by default), and large transfers log their progress, so three missed passes, and never
/// less than half an hour, is well past normal. (Checked against the client 2.5.12 with its default
/// monitor_log_frequency of 12: it still logs "Starting a sync" and "complete" on every pass, even
/// when idle, so that setting doesn't stretch the quiet time.)
pub fn stall_limit(confdir: &Path) -> std::time::Duration {
    let interval = ClientConfig::load(confdir)
        .get("monitor_interval")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(300);
    std::time::Duration::from_secs(interval.saturating_mul(3).max(30 * 60))
}

/// The phase to show once the tray has found the client stuck: only a state that claims all is
/// well (or in progress) is replaced; a stop, pause or known problem says more.
pub fn with_stall(phase: Phase, stalled_since: Option<DateTime<Local>>) -> Phase {
    match (phase, stalled_since) {
        (Phase::UpToDate | Phase::Syncing | Phase::Unknown, Some(_)) => Phase::Stalled,
        (p, _) => p,
    }
}

/// The tray's list of stuck accounts, shared with the window and panel (which can't tell by
/// themselves: they don't watch the log over time). The tray rewrites it every few seconds while
/// anything is stuck and removes it when nothing is, so an old file (a tray that quit) is ignored.
fn stalls_file() -> PathBuf {
    runtime_dir().join("stalled")
}

pub fn write_stalls(stalls: &[(PathBuf, DateTime<Local>)]) {
    let file = stalls_file();
    if stalls.is_empty() {
        let _ = fs::remove_file(&file);
        return;
    }
    let text: String = stalls
        .iter()
        .map(|(confdir, since)| format!("{}\t{}\n", since.timestamp(), confdir.display()))
        .collect();
    if let Some(dir) = file.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = atomic_write(&file, text.as_bytes());
}

pub fn read_stalls() -> HashMap<PathBuf, DateTime<Local>> {
    let file = stalls_file();
    let fresh = fs::metadata(&file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs() < 30);
    if !fresh {
        return HashMap::new();
    }
    parse_stalls(&fs::read_to_string(&file).unwrap_or_default())
}

fn parse_stalls(text: &str) -> HashMap<PathBuf, DateTime<Local>> {
    text.lines()
        .filter_map(|line| {
            let (ts, confdir) = line.split_once('\t')?;
            let since = Local.timestamp_opt(ts.parse().ok()?, 0).single()?;
            Some((PathBuf::from(confdir), since))
        })
        .collect()
}

/// Works out the phase from a fresh look at systemd plus log-derived state.
pub fn compose_phase(
    acc: &AccountInfo,
    prefs: &AccountPrefs,
    unit: &UnitState,
    resyncing: bool,
    log_phase: Phase,
) -> Phase {
    compose_phase_with_cache(acc, prefs, unit, resyncing, log_phase, false)
}

/// Computes status using only the cached device hold, for tray runtime callbacks.
pub fn compose_phase_cached(
    acc: &AccountInfo,
    prefs: &AccountPrefs,
    unit: &UnitState,
    resyncing: bool,
    log_phase: Phase,
) -> Phase {
    compose_phase_with_cache(acc, prefs, unit, resyncing, log_phase, true)
}

fn compose_phase_with_cache(
    acc: &AccountInfo,
    prefs: &AccountPrefs,
    unit: &UnitState,
    resyncing: bool,
    log_phase: Phase,
    cached: bool,
) -> Phase {
    if resyncing {
        return Phase::Resyncing;
    }
    if !acc.signed_in {
        return Phase::SignedOut;
    }
    if unit.starting {
        return Phase::Syncing;
    }
    let problem = matches!(
        log_phase,
        Phase::Error | Phase::NeedsResync | Phase::SignedOut | Phase::BigDelete | Phase::Offline
    );
    if unit.retrying {
        // it failed and systemd will try again; say what went wrong rather than "Starting…"
        return if problem { log_phase } else { Phase::Error };
    }
    if !unit.active {
        if unit.failed && matches!(unit.exit_status, Some(126) | Some(78)) {
            return Phase::NeedsResync;
        }
        if matches!(
            log_phase,
            Phase::NeedsResync | Phase::SignedOut | Phase::BigDelete
        ) {
            return log_phase;
        }
        if unit.enabled && drive_missing(acc).is_some() {
            return Phase::NoDrive;
        }
        if unit.enabled
            && !(if cached {
                prefs.sync_allowed_cached()
            } else {
                prefs.sync_allowed()
            })
        {
            return Phase::Paused;
        }
        if unit.failed {
            return Phase::Error;
        }
        return if unit.enabled {
            Phase::Stopped
        } else {
            Phase::Off
        };
    }
    log_phase
}

/// The drive an account's (managed) unit waits for, if any
pub fn drive_guard_of(acc: &AccountInfo) -> Option<PathBuf> {
    let unit = acc.unit.as_ref()?;
    let text = fs::read_to_string(user_unit_dir().join(unit)).ok()?;
    crate::driveguard::from_unit(&text)
}

pub fn drive_mount_unit(acc: &AccountInfo) -> Option<String> {
    drive_guard_of(acc).map(|point| crate::driveguard::mount_unit(&point))
}

/// The drive an account's (managed) unit waits for, when it isn't there now
pub fn drive_missing(acc: &AccountInfo) -> Option<PathBuf> {
    let unit = acc.unit.as_ref()?;
    let text = fs::read_to_string(user_unit_dir().join(unit)).ok()?;
    crate::driveguard::missing_drive(&text, &crate::driveguard::mounts())
}

/// Where an account's OneDrive folder is now, when its drive isn't where it was but the same folder
/// is there on the drive's new place. (One place only: nothing is guessed. It may ask the drive, so
/// never on the window's thread.) Never what another account syncs, also one that was removed from this app.
pub fn moved_folder(acc: &AccountInfo) -> Option<PathBuf> {
    let gone = drive_missing(acc)?;
    let mounts = crate::driveguard::mounts();
    let (_, through) = crate::driveguard::always_there(&home(), &mounts);
    let was = crate::driveguard::resolve(&acc.sync_dir, &mounts, &through);
    let inside = was.strip_prefix(&gone).ok()?;
    if inside.as_os_str().is_empty() {
        return None; // (the whole drive: nothing tells it from another one)
    }
    // (only the very same drive: a backup of it can have a name like it, and the same folders)
    let seen = AppSettings::load().prefs(&acc.confdir).drive_seen;
    if seen.is_empty() {
        return None;
    }
    let mut found = crate::driveguard::moved_to(&gone, &mounts)
        .into_iter()
        .filter(|p| crate::driveguard::which_drive(p, &mounts).as_ref() == Some(&seen))
        .map(|p| p.join(inside))
        .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
        // (an empty one is no OneDrive folder)
        .filter(|p| fs::read_dir(p).is_ok_and(|mut d| d.next().is_some()));
    // (all the accounts are only looked up now that there's something to compare them with)
    let first = found.next()?;
    let all = discover_including_hidden(&AppSettings::load());
    let mut found = std::iter::once(first)
        .chain(found)
        .filter(|p| !anothers_folder(p, acc, &all));
    let one = found.next()?;
    found.next().is_none().then_some(one)
}

fn anothers_folder(at: &Path, acc: &AccountInfo, all: &[AccountInfo]) -> bool {
    all.iter()
        .any(|a| a.key() != acc.key() && a.in_the_way(at, acc.is_nextcloud()))
}

/// systemctl calls `unit_action` has started and not finished yet
static UNIT_ACTIONS_IN_FLIGHT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Counts as a systemctl call in flight (see `wait_for_unit_actions`) for as long as it lives: for work that decides
/// on its own thread whether to call `unit_action` (create it before that thread starts, move it in).
pub struct UnitActionPending(());

impl UnitActionPending {
    pub fn new() -> Self {
        UNIT_ACTIONS_IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        UnitActionPending(())
    }
}

impl Drop for UnitActionPending {
    fn drop(&mut self) {
        UNIT_ACTIONS_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Waits (up to `limit`) for the systemctl calls `unit_action` started in the background. A
/// command-line run (`--pause`, `--sync-now`) must call this before it exits, or the process
/// ends first and the start/stop never happens.
pub fn wait_for_unit_actions(limit: std::time::Duration) {
    let until = std::time::Instant::now() + limit;
    while UNIT_ACTIONS_IN_FLIGHT.load(std::sync::atomic::Ordering::SeqCst) > 0
        && std::time::Instant::now() < until
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Starts, restarts or stops a sync unit in the background. A unit that failed, or that systemd
/// stopped for restarting too often (5 starts in 10 s, easy with a few quick "Sync now" clicks),
/// refuses to start until its failure is cleared, so that is cleared first. Repeated restarts of
/// one unit within a few seconds, from the tray or the window, are dropped: the first one
/// already starts a fresh sync.
pub fn unit_action(verb: &'static str, unit: &str) {
    if verb != "stop" {
        // started on purpose: if it was held after a big delete, the user wants another try
        release_hold(unit);
    }
    if verb == "restart" && restarted_recently(unit) {
        return;
    }
    let unit = unit.to_string();
    UNIT_ACTIONS_IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::thread::spawn(move || {
        if verb != "stop" {
            let _ = systemctl(&["reset-failed", &unit]);
        }
        let _ = systemctl(&[verb, &unit]);
        UNIT_ACTIONS_IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    });
}

/// "Sync now": a fresh sync right away. Outside the schedule it's allowed for an hour, and a
/// pause is lifted. Returns the unit (made now if the account had none).
pub fn sync_now(info: &AccountInfo) -> Result<String, String> {
    if sync_program(&info.confdir).is_none() {
        return Err(crate::tr!("The OneDrive Client for Linux isn't installed.").to_string());
    }
    if account_in_use(&info.confdir) {
        return Err(crate::tr!(
            "This account is busy with another task. Try again when it has finished."
        ));
    }
    if let Some(drive) = drive_missing(info) {
        return Err(crate::tr!(
            "The drive with this account's OneDrive folder ({}) isn't connected. Syncing starts again by itself when it is back.",
            drive.display()
        ));
    }
    AppSettings::update_if(|s| {
        if !s.prefs(&info.confdir).sync_allowed() {
            let p = s.prefs_mut(&info.confdir);
            p.override_until = Local::now().timestamp() + 3600;
            p.pause_until = 0;
            true
        } else {
            false
        }
    })
    .map_err(|e| crate::tr!("Couldn't save the sync override: {}", e))?;
    match &info.unit {
        Some(u) => {
            unit_action("restart", u);
            Ok(u.clone())
        }
        None => {
            let u = ensure_unit(info).map_err(|e| e.to_string())?;
            unit_action("start", &u);
            Ok(u)
        }
    }
}

/// Pauses for `secs` seconds (-1 = until 06:00 tomorrow, 0 = resume). Returns when it ends
/// (0 for resumed).
/// "Until tomorrow morning": the next 06:00 at least two hours away, so a pause chosen after
/// midnight lasts until that morning rather than the one after.
pub fn next_morning(now: DateTime<Local>) -> i64 {
    [0u64, 1, 2]
        .iter()
        .filter_map(|d| {
            (now.date_naive() + chrono::Days::new(*d))
                .and_hms_opt(6, 0, 0)?
                .and_local_timezone(Local)
                .earliest()
        })
        .map(|t| t.timestamp())
        .find(|t| *t >= now.timestamp() + 2 * 3600)
        .unwrap_or(now.timestamp() + 12 * 3600)
}

pub fn pause(info: &AccountInfo, secs: i64) -> Result<i64, String> {
    let now = Local::now();
    let until = match secs {
        0 => 0,
        -1 => next_morning(now),
        s => now.timestamp() + s,
    };
    let mut allowed = false;
    // (its drive is back, only the tray hasn't seen it sync again yet: this stop is the pause's, and must not look like
    // the user's own, or nothing would start it again afterwards)
    let drive_back = until != 0 && drive_missing(info).is_none();
    AppSettings::update(|s| {
        let p = s.prefs_mut(&info.confdir);
        p.pause_until = until;
        p.pause_secs = secs;
        p.drive_held &= !drive_back;
        p.override_until = 0;
        allowed = p.sync_allowed();
    })
    .map_err(|e| crate::tr!("Couldn't save the pause setting: {}", e))?;
    if let Some(u) = &info.unit {
        if until != 0 {
            unit_action("stop", u);
        } else if allowed && unit_state(u).enabled && !account_in_use(&info.confdir) {
            // resuming doesn't start an account whose background sync is off, or whose
            // schedule says not now (the tray would only stop it again)
            unit_action("start", u);
        }
    }
    Ok(until)
}

fn restarted_recently(unit: &str) -> bool {
    restart_guard_at(&runtime_dir().join("restarted").join(slug(unit)))
        // the throttle only stops duplicates; if its marker can't be used, restart anyway
        .unwrap_or(false)
}

fn restart_guard_at(mark: &Path) -> std::io::Result<bool> {
    if let Some(dir) = mark.parent() {
        create_private_dir(dir)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(mark)?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(true),
        Err(std::fs::TryLockError::Error(e)) => return Err(e),
    }
    let metadata = file.metadata()?;
    let recent = metadata.len() > 0
        && metadata
            .modified()
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < std::time::Duration::from_secs(5));
    if !recent {
        file.set_len(0)?;
        file.seek(SeekFrom::Start(0))?;
        file.write_all(b"restart")?;
        file.sync_all()?;
    }
    Ok(recent)
}

/// The desktop's permission for the next program the window starts to come to the front
/// (xdg-activation on Wayland, startup notification on X11). Without it GNOME opens a browser
/// behind the window. The window asks for a fresh one on every click and key press.
static ACTIVATION_TOKEN: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_activation_token(token: String) {
    *ACTIVATION_TOKEN.lock().unwrap() = Some(token);
}

pub fn current_activation_token() -> Option<String> {
    ACTIVATION_TOKEN.lock().unwrap().clone()
}

/// The token this process was started with to show its window in front (from the program that
/// started it, after a click there), if any.
pub fn startup_token() -> Option<String> {
    ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|t| !t.is_empty()))
}

/// Lets a program started from the window (a browser, a file manager) show up in front of it.
pub fn activate(cmd: &mut Command) -> &mut Command {
    crate::scale::leave_out(cmd);
    if let Some(t) = ACTIVATION_TOKEN.lock().unwrap().as_deref() {
        cmd.env("XDG_ACTIVATION_TOKEN", t)
            .env("DESKTOP_STARTUP_ID", t);
    }
    cmd
}

pub fn run_detached(prog: &str, args: &[&str]) {
    if let Ok(mut c) = activate(&mut Command::new(prog))
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        std::thread::spawn(move || {
            let _ = c.wait();
        });
    }
}

pub fn open_path(p: &Path) {
    run_detached("xdg-open", &[&p.to_string_lossy()]);
}

/// Opens an account's synced folder. One that doesn't exist (a new account before its first sync, or a drive that isn't
/// connected) is not handed to the file manager: KDE's helper would answer with an error window of its own, with no app icon
/// (the generic Wayland "W") and no word about why. Say so with a notification instead. True when it was opened.
pub fn open_sync_dir(p: &Path) -> bool {
    let there = sync_dir_there(p);
    if there {
        open_path(p);
    }
    there
}

/// Whether an account's synced folder is there; a notification says so when it isn't.
pub fn sync_dir_there(p: &Path) -> bool {
    if p.is_dir() {
        return true;
    }
    crate::share::notify(
        &crate::tr!("This folder isn't there yet"),
        &crate::tr!(
            "{} doesn't exist yet. It is created when the account first syncs (sign in first), or the drive it lives on isn't connected.",
            p.display()
        ),
    );
    false
}

/// A `file://` URI for a path, percent-encoding everything but unreserved characters and `/`.
pub fn file_uri(p: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut uri = String::from("file://");
    for &b in p.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

/// The local path of a `file://` URI (the inverse of [`file_uri`]).
pub fn path_from_uri(uri: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    rest.starts_with('/')
        .then(|| PathBuf::from(std::ffi::OsString::from_vec(percent_decode(rest))))
}

/// Shows a file in the user's file manager with it selected, falling back to opening its folder.
pub fn show_in_folder(p: &Path) {
    if p.exists() && crate::dbus::show_items(&file_uri(p)) {
        return;
    }
    if let Some(parent) = p.parent().and_then(|p| p.ancestors().find(|a| a.exists())) {
        open_path(parent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photos_is_found_as_an_appimage() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("dd-photos-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        for n in [
            "DriveDeck-1.7.7.AppImage",
            "DriveDeck-Photos-0.1.0.AppImage",
        ] {
            std::fs::write(d.join(n), "").unwrap();
        }
        let photos = d.join("DriveDeck-Photos-0.1.0.AppImage");
        assert_eq!(photos_appimage(&d), None, "not one that can be started");
        std::fs::set_permissions(&photos, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(photos_appimage(&d), Some(photos));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn batched_systemd_properties_in_another_order_and_under_other_names() {
        // (older systemd: the service's own first, an empty line between two)
        let all = parse_unit_props_batch(
            "ExecMainStatus=0\nExecStart=A\nId=a.service\nNames=a.service\n\n\
             ExecMainStatus=126\nExecStart=B\nId=my.service\nNames=my.service onedrive.service\nActiveState=active\n",
        );
        assert_eq!(all["a.service"]["ExecStart"], "A");
        assert_eq!(unit_state_from_props(&all["a.service"]).exit_status, None);
        for name in ["my.service", "onedrive.service"] {
            let st = unit_state_from_props(&all[name]);
            assert!(st.active && st.exit_status == Some(126), "{name}");
        }
    }

    #[test]
    fn a_stop_counts_from_when_it_began() {
        let st = |exit: &str, started: &str, over: &str| {
            let p = [
                ("ActiveExit", exit),
                ("InactiveExit", started),
                ("InactiveEnter", over),
            ]
            .map(|(k, v)| (format!("{k}TimestampMonotonic"), v.to_string()));
            unit_state_from_props(&p.into()).stop_began_monotonic
        };
        assert_eq!(st("100", "50", "115"), Some(100));
        assert_eq!(st("0", "0", "0"), Some(0), "never run");
        assert_eq!(
            st("100", "200", "210"),
            Some(210),
            "never got going the last time"
        );
    }

    #[test]
    fn batched_systemd_properties_are_separated_per_unit() {
        let units = vec!["onedrive-a.service".into(), "mnt-drive.mount".into()];
        let calls = std::cell::Cell::new(0);
        let output = "\
Id=onedrive-a.service
LoadState=loaded
ActiveState=inactive
InactiveEnterTimestampMonotonic=120
ExecMainStartTimestampMonotonic=80
Id=mnt-drive.mount
LoadState=loaded
ActiveState=active
ActiveEnterTimestampMonotonic=150
";
        let props = unit_props_batch_with(
            &units,
            "Id,ActiveState,InactiveEnterTimestampMonotonic,ActiveEnterTimestampMonotonic",
            |args| {
                calls.set(calls.get() + 1);
                assert_eq!(args[0], "show");
                assert!(args.contains(&"onedrive-a.service"));
                assert!(args.contains(&"mnt-drive.mount"));
                output.to_string()
            },
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(
            props["onedrive-a.service"]["InactiveEnterTimestampMonotonic"],
            "120"
        );
        assert_eq!(
            props["mnt-drive.mount"]["ActiveEnterTimestampMonotonic"],
            "150"
        );
        assert_eq!(props.len(), 2);
    }

    #[test]
    fn unit_state_is_read_once_per_snapshot() {
        let mut cache = HashMap::new();
        let reads = std::cell::Cell::new(0);
        let load = |_: &str| {
            reads.set(reads.get() + 1);
            UnitState {
                active: true,
                ..Default::default()
            }
        };
        assert!(cached_unit_state(&mut cache, "onedrive.service", load).active);
        assert!(
            cached_unit_state(&mut cache, "onedrive.service", |_| {
                reads.set(reads.get() + 1);
                UnitState::default()
            })
            .active
        );
        assert_eq!(reads.get(), 1);
    }

    /// (1.8.0 and before look for a line that is one of theirs, and make that unit run the OneDrive client)
    #[test]
    fn older_versions_leave_nextcloud_units_alone() {
        let nextcloud = mark_for(&drivedeck_core::nextcloud::dir().join("a"));
        assert!(is_managed(nextcloud));
        assert!(nextcloud != MANAGED_MARK && nextcloud != OLD_MANAGED_MARK);
        assert_eq!(
            mark_for(Path::new("/home/a/.config/onedrive")),
            MANAGED_MARK
        );
    }

    #[test]
    fn repairing_units_does_not_restart_disabled_services() {
        let changed = vec!["enabled.service".into(), "disabled.service".into()];
        let mut restarted = Vec::new();
        restart_changed_units(
            &changed,
            |unit| unit == "enabled.service",
            |unit| restarted.push(unit.to_string()),
        );
        assert_eq!(restarted, ["enabled.service"]);
    }

    #[test]
    fn outside_starts_found() {
        let root = std::env::temp_dir().join(format!("lodg-os-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (user, system) = (root.join("user"), root.join("system"));
        let link = |dir: &Path, wants: &str, unit: &str| {
            fs::create_dir_all(dir.join(wants)).unwrap();
            std::os::unix::fs::symlink("/usr/lib/systemd/user/x", dir.join(wants).join(unit))
                .unwrap();
        };
        link(&user, "default.target.wants", "onedrive.service");
        link(&user, "default.target.wants", "pipewire.service");
        link(&user, "graphical-session.target.wants", "onedrive.service");
        link(&system, "multi-user.target.wants", "onedrive@ann.service");
        link(
            &system,
            "multi-user.target.wants",
            "onedrive@someone.service",
        );
        let found = outside_starts_in(&user, &system, "ann");
        assert_eq!(
            found,
            vec![
                OutsideStart {
                    unit: "onedrive.service".into(),
                    kind: OutsideKind::Everyone
                },
                OutsideStart {
                    unit: "onedrive@ann.service".into(),
                    kind: OutsideKind::Boot
                },
            ]
        );
        assert_eq!(
            outside_starts_in(&root.join("none"), &root.join("none"), "ann"),
            vec![]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn homebrew_sync_service_found() {
        let root = std::env::temp_dir().join(format!("lodg-brew-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let unit = |name: &str, exec: &str| {
            fs::write(
                root.join(name),
                format!(
                    "[Unit]\nDescription=Homebrew generated unit\n\n[Service]\nExecStart={exec}\n"
                ),
            )
            .unwrap();
        };
        // what brew services writes for onedrive-cli, quoted or not
        unit(
            "homebrew.onedrive-cli.service",
            "\"/home/linuxbrew/.linuxbrew/opt/onedrive-cli/bin/onedrive\" \"--monitor\"",
        );
        unit(
            "homebrew.onedrive-other.service",
            "-/home/me/.linuxbrew/bin/onedrive --monitor",
        );
        // other Homebrew services, and units that only mention onedrive, are not it
        unit(
            "homebrew.redis.service",
            "/home/linuxbrew/.linuxbrew/opt/redis/bin/redis-server",
        );
        unit(
            "homebrew.backup.service",
            "/usr/bin/rsync -a /home/me/OneDrive /mnt/b/onedrive",
        );
        unit("onedrive.service", "/usr/bin/onedrive --monitor");
        fs::create_dir_all(root.join("homebrew.dir.service")).unwrap();
        assert_eq!(
            homebrew_sync_units(&root),
            vec![
                "homebrew.onedrive-cli.service".to_string(),
                "homebrew.onedrive-other.service".to_string()
            ]
        );
        assert!(homebrew_sync_units(&root.join("none")).is_empty());
        assert!(!OutsideKind::Homebrew.needs_password());
        assert!(OutsideKind::Boot.needs_password() && OutsideKind::Everyone.needs_password());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn schedule_windows() {
        let t = |s: &str| parse_hhmm(s).unwrap();
        let night = Schedule {
            enabled: true,
            from: "23:00".into(),
            to: "07:00".into(),
        };
        assert!(night.allows(t("23:30")));
        assert!(night.allows(t("03:00")));
        assert!(!night.allows(t("12:00")));
        let day = Schedule {
            enabled: true,
            from: "09:00".into(),
            to: "17:00".into(),
        };
        assert!(day.allows(t("09:00")) && !day.allows(t("17:00")));
        assert!(Schedule::default().allows(t("12:00")));
    }

    #[test]
    fn schedule_times() {
        assert_eq!(parse_hhmm("7:00"), parse_hhmm("07:00"));
        assert!(parse_hhmm(" 23:30 ").is_some());
        for bad in ["24:00", "07:60", "7", "", "ab:cd", "-1:00"] {
            assert!(parse_hhmm(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn unreachable_is_offline_and_reaching_it_again_says_so() {
        // the client's real lines around a network timeout (2.5.x, 2026-11-23)
        assert!(matches!(
            parse_log("Cannot connect to the Microsoft OneDrive Service - Network Connection Issue: Timeout was reached on handle 56144B648230"),
            Some(LogEvent::Offline(t)) if t.contains("Timeout was reached") && !t.contains("handle")
        ));
        assert_eq!(
            parse_log(
                "Microsoft OneDrive service is not reachable at this time. Will re-try on next sync attempt."
            ),
            Some(LogEvent::Offline(String::new()))
        );
        assert_eq!(
            parse_log("Successfully reached the Microsoft OneDrive Service"),
            Some(LogEvent::Reachable)
        );
        // the header between them is still caught as an error line; the reason after it decides
        assert!(matches!(
            parse_log(
                "ERROR: Microsoft OneDrive API returned an error with the following message:"
            ),
            Some(LogEvent::Error(_))
        ));
        for reason in [
            "Couldn't connect to server",
            "Could not connect to server",
            "Couldn't resolve host name",
        ] {
            assert!(
                matches!(
                    parse_log(&format!("  Error Message:       {reason}")),
                    Some(LogEvent::Offline(_))
                ),
                "{reason}"
            );
        }
        // unreachable with no reason given: still waiting, the reason before kept
        assert_eq!(
            parse_log(
                "Cannot connect to the Microsoft OneDrive Service - Network Connection Issue"
            ),
            Some(LogEvent::Offline(String::new()))
        );
    }

    #[test]
    fn two_processes_saving_settings_keep_each_other_s_changes() {
        use serde_json::json;
        let base = json!({"accounts": {"/a": {"x": 1}}, "backups": {}});
        // the tray sets a hold on account A; meanwhile the window recorded a backup and saved
        let tray = json!({"accounts": {"/a": {"x": 1, "drive_held": true}}, "backups": {}});
        let file = json!({"accounts": {"/a": {"x": 1}}, "backups": {"Documents": "/home/d"}});
        let out = merge3(&base, &tray, &file);
        assert_eq!(
            out["backups"]["Documents"], "/home/d",
            "the window's backup record survives"
        );
        assert_eq!(
            out["accounts"]["/a"]["drive_held"], true,
            "the tray's hold is saved"
        );
        // a field we cleared goes; one we didn't touch keeps the other's newer value
        let base = json!({"p": 5, "q": 1});
        let mine = json!({"q": 1});
        let theirs = json!({"p": 5, "q": 2});
        assert_eq!(merge3(&base, &mine, &theirs), json!({"q": 2}));
        // an account new on our side doesn't wipe what the tray just put there
        let base = json!({"accounts": {}});
        let window = json!({"accounts": {"/a": {"schedule": 1}}});
        let file = json!({"accounts": {"/a": {"drive_held": true}}});
        assert_eq!(
            merge3(&base, &window, &file),
            json!({"accounts": {"/a": {"schedule": 1, "drive_held": true}}})
        );
        // ours back to defaults (gone): only our fields go, the tray's new one stays
        let base = json!({"accounts": {"/a": {"schedule": 1}}});
        let window = json!({"accounts": {}});
        let file = json!({"accounts": {"/a": {"schedule": 1, "drive_held": true}}});
        assert_eq!(
            merge3(&base, &window, &file),
            json!({"accounts": {"/a": {"drive_held": true}}})
        );
    }

    #[test]
    fn a_1_7_6_resync_job_is_matched_to_its_own_account_only() {
        let cmd = "argv[]=/bin/sh -c 'onedrive' --confdir '/b/a/onedrive' --sync --resync ;";
        assert_eq!(
            legacy_job_confdir(cmd),
            Some(PathBuf::from("/b/a/onedrive"))
        );
        let quoted = "x --confdir '/home/o'\\''b/onedrive' --sync";
        assert_eq!(
            legacy_job_confdir(quoted),
            Some(PathBuf::from("/home/o'b/onedrive"))
        );
        let slash = legacy_job_confdir("x --confdir '/h/.config/w/' --sync").unwrap();
        assert!(
            slash
                .components()
                .eq(Path::new("/h/.config/w").components())
        );
        assert!(
            !Path::new("/b/a/onedrive")
                .components()
                .eq(Path::new("/a/onedrive").components())
        );
        assert_eq!(legacy_job_confdir("no confdir here"), None);
    }

    #[test]
    fn resync_units_never_shared_between_accounts() {
        let a = resync_unit(Path::new("/a/onedrive"));
        let b = resync_unit(Path::new("/b/onedrive"));
        let c = resync_unit(Path::new("/home/x/.config/onedrive-work"));
        let d = resync_unit(Path::new("/home/x/.config/onedrive_work"));
        assert_ne!(a, b);
        assert_ne!(c, d);
        assert_eq!(a, resync_unit(Path::new("/a/onedrive")));
        assert!(c.contains("-resync-onedrive-work-") && c.ends_with(".service"));
        assert_eq!(
            resync_unit(Path::new("/home/x/.config/onedrive-work/")),
            resync_unit(Path::new("/home/x//.config/onedrive-work")),
            "the same folder written two ways"
        );
    }

    #[test]
    fn a_missing_batched_resync_status_blocks_automatic_starts() {
        let confdir = Path::new("/a/onedrive");
        assert!(resync_running_cached(confdir, &HashMap::new()));
        let states = HashMap::from([
            (resync_unit(confdir), UnitState::default()),
            (legacy_resync_unit(confdir), UnitState::default()),
        ]);
        assert!(!resync_running_cached(confdir, &states));
    }

    #[test]
    fn only_a_job_known_to_be_the_accounts_is_stopped() {
        let confdir = Path::new("/a/onedrive");
        let old = legacy_resync_unit(confdir);
        let with = |exec: Option<&str>| {
            let job = UnitState {
                active: true,
                exec_start: exec.map(Into::into),
                ..UnitState::default()
            };
            let states = HashMap::from([
                (resync_unit(confdir), UnitState::default()),
                (old.clone(), job),
            ]);
            running_resync_units_cached(confdir, &states)
        };
        assert!(with(None).is_empty());
        assert!(with(Some("onedrive --confdir '/b/onedrive' --sync")).is_empty());
        assert_eq!(
            with(Some("onedrive --confdir '/a/onedrive' --sync")),
            [old.as_str()]
        );
    }

    #[test]
    fn sync_folder_safety() {
        let home = home();
        let bad = |p: &Path| unsuitable_sync_folder(p).is_some();
        assert!(bad(&home));
        assert!(bad(Path::new("/")));
        assert!(bad(home.parent().unwrap()));
        assert!(bad(Path::new("/usr/share/x")));
        assert!(bad(Path::new("/tmp")));
        assert!(bad(&config_home().join("onedrive")));
        assert!(bad(Path::new("relative/path")));
        assert!(bad(&home.join("My \"Quoted\" Drive")));
        assert!(!bad(&home.join("OneDrive")));
        assert!(!bad(&home.join("Ünïcode & spaces #1")));
        assert!(!bad(Path::new("/run/media/me/USB/OneDrive")));
        assert!(!bad(Path::new("/mnt/data/OneDrive")));
        // Fedora Atomic (Silverblue, Kinoite, Bazzite): /mnt is a link to /var/mnt, and a folder there resolves to it
        // (issue #4: an NFS share at /mnt/NFS was refused as a system folder)
        assert!(!bad(Path::new("/var/mnt/NFS/OneDrive")));
        assert!(!bad(Path::new("/var/mnt/NFS")));
        assert!(bad(Path::new("/var/lib/OneDrive")));
        assert!(bad(Path::new("/var/mnt")));
    }

    #[test]
    fn desktop_exec_quoting() {
        assert_eq!(
            desktop_exec_arg("/home/a/x.AppImage"),
            r#""/home/a/x.AppImage""#
        );
        assert_eq!(
            desktop_exec_arg("/home/a b/100% \"$x\".AppImage"),
            r#""/home/a b/100%% \\"\\$x\\".AppImage""#
        );
        assert_eq!(desktop_exec_arg(r"/a\b"), r#""/a\\\\b""#);
        assert_eq!(
            desktop_exec_arg("/home/me\nExec=/bin/evil"),
            "\"/home/me Exec=/bin/evil\""
        );
    }

    #[test]
    fn atomic_write_keeps_existing_file_permissions() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let dir = std::env::temp_dir().join(format!("lodg-atomic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config");
        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write(&path, b"new").unwrap();
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(metadata.nlink(), 1);
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unit_text_is_safe() {
        assert_eq!(unit_text("100% Work"), "100%% Work");
        assert_eq!(
            description_name(&format!(
                "Description=OneDrive sync ({})\n",
                unit_text("100% Work")
            )),
            Some("100% Work".into())
        );
        assert_eq!(unit_text("two\nlines"), "two lines");
        assert_eq!(
            systemd_quote("/home/me\nExecStart=/bin/evil"),
            "\"/home/me ExecStart=/bin/evil\""
        );
        assert_eq!(systemd_quote("100%\twork"), "\"100%% work\"");
    }

    #[test]
    fn sync_everything_keeps_own_rules() {
        let dir = std::env::temp_dir().join(format!("lodg-sl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("sync_list"), "# mine\n!/Junk/*\n/Documents\n").unwrap();
        write_sync_list(&dir, &[]).unwrap();
        assert!(!dir.join("sync_list").exists());
        assert!(
            fs::read_to_string(dir.join("sync_list.saved"))
                .unwrap()
                .contains("!/Junk/*")
        );
        // a left-out folder added by hand to a file this app wrote is kept aside too
        let _ = fs::remove_file(dir.join("sync_list.saved"));
        write_sync_list(&dir, &["/Docs".into()]).unwrap();
        let mut text = fs::read_to_string(dir.join("sync_list")).unwrap();
        text.push_str("!/Private\n");
        fs::write(dir.join("sync_list"), text).unwrap();
        write_sync_list(&dir, &[]).unwrap();
        assert!(
            fs::read_to_string(dir.join("sync_list.saved"))
                .unwrap()
                .contains("!/Private")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn deleting_a_config_folder_never_takes_other_files() {
        let conf = std::env::temp_dir().join(format!("lodg-dc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&conf);
        let fill = || {
            fs::create_dir_all(&conf).unwrap();
            for f in [
                "config",
                "refresh_token",
                "items.sqlite3-wal",
                "session_upload.abc",
            ] {
                fs::write(conf.join(f), "x").unwrap();
            }
        };
        // the client's own folder goes completely
        fill();
        assert!(delete_confdir(&conf).unwrap());
        assert!(!conf.exists());
        // anything else in it stays, and so does the folder
        fill();
        fs::create_dir_all(conf.join("OneDrive")).unwrap();
        fs::write(conf.join("OneDrive/report.docx"), "mine").unwrap();
        fs::write(conf.join("notes.txt"), "mine").unwrap();
        fs::write(conf.join("config.bak-2026"), "mine").unwrap();
        assert!(!delete_confdir(&conf).unwrap());
        let mut left: Vec<_> = fs::read_dir(&conf)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["OneDrive", "config.bak-2026", "notes.txt"]);
        assert!(conf.join("OneDrive/report.docx").exists());
        fs::remove_dir_all(&conf).unwrap();
    }

    #[test]
    fn runtime_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = runtime_dir();
        assert!(!d.starts_with("/tmp"));
        assert_eq!(
            fs::metadata(&d).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn busy_marker_lock_has_one_owner_and_releases_cleanly() {
        let dir = std::env::temp_dir().join(format!("lodg-busy-{}", std::process::id()));
        let path = dir.join("marker");
        let _ = fs::remove_dir_all(&dir);
        let first = BusyMarker::try_new_at(path.clone()).unwrap();
        assert!(BusyMarker::try_new_at(path.clone()).is_err());
        drop(first);
        assert!(!path.exists());
        let second = BusyMarker::try_new_at(path.clone()).unwrap();
        drop(second);
        assert!(!path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restart_throttle_is_written_and_checked_under_one_lock() {
        let dir = std::env::temp_dir().join(format!("lodg-restart-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mark = dir.join("unit");
        assert!(!restart_guard_at(&mark).unwrap());
        assert!(restart_guard_at(&mark).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn files_that_are_not_utf8_are_never_rewritten() {
        let dir = std::env::temp_dir().join(format!("lodg-nt-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // "Bücher" in Latin-1, as an older editor might have saved it
        let config = b"sync_dir = \"~/B\xfccher\"\nmonitor_interval = \"300\"\n".to_vec();
        fs::write(dir.join("config"), &config).unwrap();
        let mut c = ClientConfig::load(&dir);
        assert_eq!(c.get("monitor_interval").as_deref(), Some("300"));
        c.set("rate_limit", Some("1000"));
        assert!(c.save().is_err());
        assert_eq!(fs::read(dir.join("config")).unwrap(), config);
        let list = b"/B\xfccher\n".to_vec();
        fs::write(dir.join("sync_list"), &list).unwrap();
        assert_eq!(read_sync_list(&dir).unwrap().len(), 1);
        assert!(write_sync_list(&dir, &["/Documents".into()]).is_err());
        assert!(write_sync_list(&dir, &[]).is_err());
        assert_eq!(fs::read(dir.join("sync_list")).unwrap(), list);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unreadable_client_config_is_not_replaced() {
        let dir = std::env::temp_dir().join(format!("lodg-unreadable-cfg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("config")).unwrap();
        let mut config = ClientConfig::load(&dir);
        config.set("sync_dir", Some("~/OneDrive"));
        assert!(config.save().is_err());
        assert!(dir.join("config").is_dir());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_with_load_errors_cannot_be_saved() {
        let settings = AppSettings {
            load_error: Some("simulated settings read failure".into()),
            ..AppSettings::default()
        };
        assert!(settings.save_locked(Path::new("settings.json")).is_err());
    }

    #[test]
    fn concurrent_settings_updates_keep_both_fields() {
        let dir = std::env::temp_dir().join(format!("lodg-settings-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let first = {
            let path = path.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                AppSettings::update_at(&path, |s| s.glass = Some(true)).unwrap();
            })
        };
        let second = {
            let path = path.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                AppSettings::update_at(&path, |s| s.stop_sync_on_quit = true).unwrap();
            })
        };
        barrier.wait();
        first.join().unwrap();
        second.join().unwrap();
        let final_settings = AppSettings::load_from(&path);
        assert_eq!(final_settings.glass, Some(true));
        assert!(final_settings.stop_sync_on_quit);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn client_lookup_order() {
        let p = |s: &str| Some(PathBuf::from(s));
        let only =
            |ok: &'static [&'static str]| move |x: &Path| ok.iter().any(|o| Path::new(o) == x);
        // chosen by hand wins, even over PATH
        assert_eq!(
            find_client(
                p("/opt/od/onedrive"),
                p("/usr/bin/onedrive"),
                p("/home/me"),
                None,
                only(&["/opt/od/onedrive"])
            ),
            p("/opt/od/onedrive")
        );
        // chosen but gone: falls back to PATH, then the usual places
        assert_eq!(
            find_client(
                p("/opt/gone/onedrive"),
                p("/usr/bin/onedrive"),
                p("/home/me"),
                None,
                only(&[])
            ),
            p("/usr/bin/onedrive")
        );
        // Homebrew: the shared install, a per-user one, and HOMEBREW_PREFIX (GitHub report, 2026-11)
        assert_eq!(
            find_client(
                None,
                None,
                p("/home/me"),
                None,
                only(&["/home/linuxbrew/.linuxbrew/bin/onedrive"])
            ),
            p("/home/linuxbrew/.linuxbrew/bin/onedrive")
        );
        assert_eq!(
            find_client(
                None,
                None,
                p("/home/me"),
                None,
                only(&["/home/me/.linuxbrew/bin/onedrive"])
            ),
            p("/home/me/.linuxbrew/bin/onedrive")
        );
        assert_eq!(
            find_client(
                None,
                None,
                p("/home/me"),
                p("/opt/brew"),
                only(&["/opt/brew/bin/onedrive"])
            ),
            p("/opt/brew/bin/onedrive")
        );
        // a relative HOMEBREW_PREFIX is ignored (it would depend on the current folder)
        assert_eq!(
            find_client(
                None,
                None,
                p("/home/me"),
                p("brew"),
                only(&["brew/bin/onedrive"])
            ),
            None
        );
        // a source build in ~/.local/bin comes before Homebrew, as before
        assert_eq!(
            find_client(
                None,
                None,
                p("/home/me"),
                None,
                only(&[
                    "/home/me/.local/bin/onedrive",
                    "/home/linuxbrew/.linuxbrew/bin/onedrive"
                ])
            ),
            p("/home/me/.local/bin/onedrive")
        );
        assert_eq!(find_client(None, None, None, None, only(&[])), None);
    }

    #[test]
    fn chosen_client_is_read_without_loading_settings() {
        assert_eq!(
            chosen_client_from(r#"{"client_path": "/home/linuxbrew/.linuxbrew/bin/onedrive"}"#),
            Some(PathBuf::from("/home/linuxbrew/.linuxbrew/bin/onedrive"))
        );
        assert_eq!(
            chosen_client_from(r#"{"client_path": "bin/onedrive"}"#),
            None
        );
        assert_eq!(chosen_client_from(r#"{"client_path": 5}"#), None);
        assert_eq!(chosen_client_from(r#"{}"#), None);
        assert_eq!(chosen_client_from("not json {"), None);
        // and it survives a round trip through the settings file format; absent = not written
        let s = AppSettings {
            client_path: Some(PathBuf::from("/a b/onedrive")),
            ..AppSettings::default()
        };
        let text = serde_json::to_string(&s).unwrap();
        assert_eq!(
            chosen_client_from(&text),
            Some(PathBuf::from("/a b/onedrive"))
        );
        assert!(
            !serde_json::to_string(&AppSettings::default())
                .unwrap()
                .contains("client_path")
        );
    }

    #[test]
    fn a_client_chosen_by_hand_is_checked() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("lodg-pick-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let script = |name: &str, body: &str| {
            let p = dir.join(name);
            fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let good = script("good", "echo 'onedrive v2.5.7'");
        assert_eq!(validate_client(&good).unwrap(), "2.5.7");
        let python = script("python", "echo 'Python 3.12.1'");
        assert!(
            validate_client(&python)
                .unwrap_err()
                .contains("doesn't say"),
            "any program with a version number isn't the client"
        );
        let old = script("old", "echo 'onedrive v2.4.25'");
        assert!(
            validate_client(&old)
                .unwrap_err()
                .contains("2.5.0 or newer")
        );
        let other = script("other", "echo 'hello'");
        assert!(validate_client(&other).unwrap_err().contains("doesn't say"));
        let plain = dir.join("plain");
        fs::write(&plain, "x").unwrap();
        assert!(validate_client(&plain).unwrap_err().contains("can run"));
        assert!(
            validate_client(&dir).unwrap_err().contains("can run"),
            "a folder isn't a program"
        );
        assert!(
            validate_client(Path::new("onedrive")).is_err(),
            "not a full path"
        );
        assert!(
            validate_client(Path::new("/run/user/1000/doc/abc123/onedrive"))
                .unwrap_err()
                .contains("temporary copy")
        );
        // one that never answers is stopped, not waited on
        let hang = script("hang", "exec sleep 30");
        let t = std::time::Instant::now();
        assert!(client_version_of(&hang, std::time::Duration::from_millis(300)).is_err());
        assert!(t.elapsed() < std::time::Duration::from_secs(5));
        // lots of output doesn't block it
        let chatty = script("chatty", "yes onedrive v2.5.9 | head -c 200000");
        assert!(
            client_version_of(&chatty, std::time::Duration::from_secs(10))
                .unwrap()
                .contains("v2.5.9")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keys_newer_than_the_client_are_not_accepted() {
        assert!(!client_knows("force_session_upload", Some((2, 5, 5))));
        assert!(client_knows("force_session_upload", Some((2, 5, 6))));
        assert!(!client_knows("use_recycle_bin", Some((2, 5, 5))));
        assert!(!client_knows("recycle_bin_path", Some((2, 5, 5))));
        assert!(client_knows("use_recycle_bin", Some((2, 5, 6))));
        assert!(!client_knows("disable_permission_set", Some((2, 5, 4))));
        assert!(client_knows("disable_permission_set", Some((2, 5, 5))));
        assert!(!client_knows("mirror_local_state", Some((2, 5, 10))));
        // keys every 2.5 client knows, and an unknown version
        assert!(client_knows("sync_dir", Some((2, 5, 0))));
        assert!(!client_knows("force_session_upload", None));
        assert!(client_knows("sync_dir", None));
        // every key in the table is one the Advanced section or this app writes
        for (k, _) in KEY_SINCE {
            assert!(
                crate::advanced::SPECS.iter().any(|s| s.key == *k)
                    || ["disable_permission_set", "use_recycle_bin"].contains(k),
                "{k}"
            );
        }
    }

    #[test]
    fn the_resync_exit_status_depends_on_the_client_version() {
        // 126 before client 2.5.12, 78 from it; no known version gets the newer one
        assert_eq!(resync_exit_code(Some((2, 4, 25))), 126);
        assert_eq!(resync_exit_code(Some((2, 5, 11))), 126);
        assert_eq!(resync_exit_code(Some((2, 5, 12))), 78);
        assert_eq!(resync_exit_code(Some((2, 6, 0))), 78);
        assert_eq!(resync_exit_code(None), 78);
        let n = |t: &str| parse_client_version(t).map(|(n, _)| n);
        assert_eq!(resync_exit_code(n("onedrive v2.5.11")), 126);
        assert_eq!(resync_exit_code(n("onedrive v2.5.12-1-gabc")), 78);
    }

    #[test]
    fn client_versions() {
        let v = |t: &str| parse_client_version(t).map(|(n, _)| n);
        assert_eq!(v("onedrive v2.5.11"), Some((2, 5, 11)));
        assert_eq!(v("onedrive v2.5.11-12-g1a2b3c4"), Some((2, 5, 11)));
        assert_eq!(v("onedrive v2.4.25+np1"), Some((2, 4, 25)));
        assert_eq!(v("onedrive 2.6"), Some((2, 6, 0)));
        assert_eq!(v("onedrive"), None);
        assert_eq!(v(""), None);
        assert!(v("onedrive v2.4.25").unwrap() < MIN_CLIENT_VERSION);
        assert!(v("onedrive v2.5.0").unwrap() >= MIN_CLIENT_VERSION);
        assert!(v("onedrive v3.0.0").unwrap() >= MIN_CLIENT_VERSION);
    }

    #[test]
    fn exec_parsing() {
        let u = "ExecStart=\"/home/a b/x.AppImage\" --client --monitor --confdir \"/home/x/.config/onedrive-work\"\n";
        assert_eq!(
            confdir_from_exec(u),
            Some(PathBuf::from("/home/x/.config/onedrive-work"))
        );
        let u = "ExecStart=/usr/bin/onedrive --monitor\n";
        assert_eq!(confdir_from_exec(u), Some(config_home().join("onedrive")));
    }

    #[test]
    fn sync_list_rules() {
        assert_eq!(sync_list_folder("/Documents/"), Some("/Documents".into()));
        assert_eq!(sync_list_folder("Pictures/*"), Some("/Pictures".into()));
        assert_eq!(sync_list_folder("!/Junk"), None);
    }

    #[test]
    fn journal_order() {
        // as `journalctl --reverse` prints them: newest first, the last two written together
        let lines: Vec<String> = [
            "20.5 h onedrive[1]: Sync with Microsoft OneDrive is complete",
            "20.5 h onedrive[1]: Starting a sync with Microsoft OneDrive",
            "10.0 h onedrive[1]: a",
        ]
        .map(String::from)
        .into();
        let ordered = oldest_first(lines);
        assert_eq!(ordered[0], "10.0 h onedrive[1]: a");
        let last = split_journal_line(ordered.last().unwrap()).unwrap().1;
        assert!(matches!(parse_log(last), Some(LogEvent::Complete)));
    }

    #[test]
    fn uris() {
        assert_eq!(
            file_uri(Path::new("/home/a b/Ann's #1.txt")),
            "file:///home/a%20b/Ann%27s%20%231.txt"
        );
        for p in ["/home/a b/Ann's #1.txt", "/tmp/café/100%", "/"] {
            assert_eq!(path_from_uri(&file_uri(Path::new(p))), Some(p.into()));
        }
        assert_eq!(
            path_from_uri("file://localhost/srv/x"),
            Some("/srv/x".into())
        );
        assert_eq!(path_from_uri("https://example.com/x"), None);
        assert_eq!(path_from_uri("file://server/share"), None);
    }

    #[test]
    fn blocked_files_are_tracked() {
        let locked = "Unable to upload this modified file as this is currently checked out or locked for editing by another user: LSAs FILES/Agendas/28.LSA agenda 20.10.26.docx";
        let ev = parse_log(locked).unwrap();
        assert!(
            matches!(&ev, LogEvent::Blocked { path, reason: BlockReason::Locked } if path == "LSAs FILES/Agendas/28.LSA agenda 20.10.26.docx")
        );
        assert!(matches!(
            parse_log("Unable to upload this modified file as this was shared as read-only: ./a/b.txt"),
            Some(LogEvent::Blocked { path, reason: BlockReason::ReadOnly }) if path == "a/b.txt"
        ));
        assert!(matches!(
            parse_log(
                "Unable to download this file as this was shared as read-only without download permission: x.pdf"
            ),
            Some(LogEvent::Blocked {
                reason: BlockReason::NoDownload,
                ..
            })
        ));
        assert!(matches!(
            parse_log("Unable to upload this modified file at this point in time: x.pdf"),
            Some(LogEvent::Blocked {
                reason: BlockReason::NotNow,
                ..
            })
        ));
        // other "Unable to" lines are still account errors
        assert!(matches!(
            parse_log(
                "Unable to upload modified file as the creation of the upload session URL failed"
            ),
            Some(LogEvent::Error(_))
        ));
        // an API error's reason is on the line after its header; one that only means Microsoft couldn't be reached is
        // waiting for the network, not an error (issue #5: no network yet after waking from sleep)
        assert_eq!(
            parse_log("  Error Message:       Could not resolve hostname on handle 7F5420052920"),
            Some(LogEvent::Offline(
                "Couldn't reach Microsoft OneDrive (Could not resolve hostname). Check your internet connection; syncing carries on once it's back.".into()
            ))
        );
        assert_eq!(
            parse_log("  Error Message:       Something else went wrong on handle 7F5420052920"),
            Some(LogEvent::Error(
                "Microsoft OneDrive reported an error: Something else went wrong".into()
            ))
        );
        assert_eq!(
            parse_log("Error Message:    Item not found"),
            Some(LogEvent::Error(
                "Microsoft OneDrive reported an error: Item not found".into()
            ))
        );
        assert!(matches!(
            parse_log("Reading configuration file: /home/j/.config/onedrive/config"),
            Some(LogEvent::ClientStart)
        ));
        // the failed upload line that follows the block is not a file event
        assert!(
            parse_log("Uploading modified file: LSAs FILES/Agendas/28.LSA agenda 20.10.26.docx ... failed!").is_none()
        );

        let path = "LSAs FILES/Agendas/28.LSA agenda 20.10.26.docx";
        let mut list = Vec::new();
        track_blocked(&mut list, &ev);
        // a finished sync doesn't mean the file went up
        track_blocked(&mut list, &LogEvent::Complete);
        track_blocked(&mut list, &LogEvent::Syncing);
        assert_eq!(list.len(), 1);
        // blocked again: still one entry
        track_blocked(&mut list, &ev);
        assert_eq!(list.len(), 1);
        // another file's upload leaves it alone
        track_blocked(
            &mut list,
            &parse_log("Uploading new file: other.docx ... done").unwrap(),
        );
        assert_eq!(list.len(), 1);
        // its own upload clears it
        track_blocked(
            &mut list,
            &parse_log(&format!("Uploading modified file: {path} ... done")).unwrap(),
        );
        assert!(list.is_empty());
        // a new client run forgets old blocks (it reports them again if they still apply)
        track_blocked(&mut list, &ev);
        track_blocked(&mut list, &LogEvent::ClientStart);
        assert!(list.is_empty());
    }

    #[test]
    fn blocked_tracking_keeps_only_the_newest_files() {
        let mut list = Vec::new();
        for n in 0..=MAX_TRACKED_BLOCKED {
            track_blocked(
                &mut list,
                &LogEvent::Blocked {
                    path: format!("file-{n}"),
                    reason: BlockReason::Locked,
                },
            );
        }
        assert_eq!(list.len(), MAX_TRACKED_BLOCKED);
        assert_eq!(list.first().unwrap().path, "file-1");
        assert_eq!(
            list.last().unwrap().path,
            format!("file-{MAX_TRACKED_BLOCKED}")
        );
    }

    #[test]
    fn what_was_moved_or_made_after_all_isnt_blocked_any_more() {
        let all = ["Trip", "Trip/a.txt", "Trips", "From A to B", "new/Trip"];
        let left = |line: &str| {
            let mut list: Vec<Blocked> = Vec::new();
            for p in all {
                let ev = parse_log(&format!("Left alone (name): {p}")).unwrap();
                track_blocked(&mut list, &ev);
            }
            assert_eq!(list.len(), all.len());
            let mut replay = BlockedReplay::new(&list);
            let ev = parse_log(line).unwrap();
            replay.observe(&ev);
            let replayed = replay.finish(&list);
            track_blocked(&mut list, &ev);
            assert_eq!(list, replayed);
            list.into_iter().map(|b| b.path).collect::<Vec<_>>()
        };
        for line in [
            "Moved on Nextcloud: Trip to new/Trip",
            "Moved here: Trip to new/Trip",
        ] {
            assert_eq!(left(line), ["Trips", "From A to B"]);
        }
        assert_eq!(
            left("Moved here: From A to B to C"),
            ["Trip", "Trip/a.txt", "Trips", "new/Trip"]
        );
        assert_eq!(
            left("Created directory on Nextcloud: Trip"),
            ["Trip/a.txt", "Trips", "From A to B", "new/Trip"]
        );
        assert_eq!(
            left("Nothing left to do for: Trip"),
            ["Trip/a.txt", "Trips", "From A to B", "new/Trip"]
        );
    }

    #[test]
    fn blocked_replay_keeps_only_each_paths_newest_event() {
        let blocked = vec![
            Blocked {
                path: "a.txt".into(),
                reason: BlockReason::Locked,
            },
            Blocked {
                path: "b.txt".into(),
                reason: BlockReason::NotNow,
            },
        ];
        let mut replay = BlockedReplay::new(&blocked);
        replay.observe(&LogEvent::File {
            kind: "↑",
            path: "b.txt".into(),
        });
        replay.observe(&LogEvent::Blocked {
            path: "a.txt".into(),
            reason: BlockReason::ReadOnly,
        });
        // Older lines must not override the newest event for either path.
        replay.observe(&LogEvent::File {
            kind: "↑",
            path: "a.txt".into(),
        });
        replay.observe(&LogEvent::Blocked {
            path: "b.txt".into(),
            reason: BlockReason::Locked,
        });
        assert!(replay.complete());
        assert_eq!(
            replay.finish(&blocked),
            vec![Blocked {
                path: "a.txt".into(),
                reason: BlockReason::ReadOnly,
            }]
        );
    }

    #[test]
    fn blocked_words() {
        assert_eq!(blocked_text(&[]), "");
        let one = |p: &str, r| Blocked {
            path: p.into(),
            reason: r,
        };
        let t = blocked_text(&[one("a/b/Agenda.docx", BlockReason::Locked)]);
        assert!(t.starts_with("\u{201c}Agenda.docx\u{201d} didn't upload: it's open for editing"));
        assert!(t.contains("Sync now"));
        let many: Vec<_> = (0..5)
            .map(|i| one(&format!("f{i}.txt"), BlockReason::ReadOnly))
            .collect();
        let t = blocked_text(&many);
        assert_eq!(t.lines().count(), 4);
        assert!(t.ends_with("…and 2 more files."));

        let mut st = Status {
            phase: Phase::UpToDate,
            last_complete: None,
            stalled_since: None,
            last_error: None,
            big_delete: None,
            blocked: vec![one("a.txt", BlockReason::Locked)],
            unit: UnitState::default(),
        };
        let prefs = AccountPrefs::default();
        assert_eq!(st.text(&prefs), "1 file not synced");
        st.blocked.push(one("b.txt", BlockReason::Locked));
        assert_eq!(st.text(&prefs), "2 files not synced");
        st.blocked.clear();
        assert_eq!(st.text(&prefs), "Up to date");
    }

    #[test]
    fn blocked_names_are_safe() {
        assert_eq!(shown_name("a/b/c.docx"), "c.docx");
        // a name with a newline stays on one line
        assert_eq!(shown_name("dir/evil\nname.txt"), "evil name.txt");
        let long = format!("x/{}", "y".repeat(200));
        let shown = shown_name(&long);
        assert_eq!(shown.chars().count(), 58);
        assert!(shown.ends_with('…'));
        let t = blocked_text(&[Blocked {
            path: "two\nlines.txt".into(),
            reason: BlockReason::Locked,
        }]);
        assert_eq!(t.lines().count(), 1);

        // a view-only file is mentioned but doesn't flag the account
        let mut st = Status {
            phase: Phase::UpToDate,
            last_complete: None,
            stalled_since: None,
            last_error: None,
            big_delete: None,
            blocked: vec![Blocked {
                path: "v.pdf".into(),
                reason: BlockReason::NoDownload,
            }],
            unit: UnitState::default(),
        };
        assert_eq!(st.unsynced_changes(), 0);
        assert_eq!(st.text(&AccountPrefs::default()), "Up to date");
        st.blocked.push(Blocked {
            path: "w.docx".into(),
            reason: BlockReason::ReadOnly,
        });
        assert_eq!(st.text(&AccountPrefs::default()), "1 file not synced");
    }

    #[test]
    fn quota_levels() {
        assert_eq!(quota_warning(50, 100, 0), None);
        assert_eq!(quota_warning(91, 100, 0), Some(90));
        assert_eq!(quota_warning(91, 100, 90), None);
        assert_eq!(quota_warning(87, 100, 90), None);
        assert_eq!(quota_warning(100, 100, 90), Some(100));
        assert_eq!(quota_warning(80, 100, 100), Some(0));
        assert_eq!(quota_warning(5, 0, 0), None);
    }

    #[test]
    fn big_delete() {
        // the client's lines, as in sync.d
        for l in [
            "ERROR: An attempt to remove a large volume of data from OneDrive has been detected. Exiting client to preserve your data on Microsoft OneDrive",
            "ERROR: The total number of items being deleted is: 1532",
            "ERROR: To delete a large volume of data use --force or increase the config value 'classify_as_big_delete' to a larger value",
        ] {
            assert!(matches!(parse_log(l), Some(LogEvent::BigDelete)), "{l}");
        }
        // newest first, as journalctl --reverse gives them; an older ordinary delete is ignored
        let lines: Vec<String> = [
            "1700000010.0 h onedrive[1]: ERROR: The total number of items being deleted is: 1532",
            "1700000009.0 h onedrive[1]: Deleting item from Microsoft OneDrive: ./Documents/Old projects",
            "1700000001.0 h onedrive[1]: Deleting item from Microsoft OneDrive: other.txt",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let b = big_delete_from(&lines);
        assert_eq!(b.count, Some(1532));
        assert_eq!(b.path.as_deref(), Some("Documents/Old projects"));
        let t = big_delete_text(&b);
        assert!(t.starts_with(
            "\u{201c}Documents/Old projects\u{201d} and what was in it (1532 items in all) were deleted"
        ));
        let t = big_delete_text(&BigDelete {
            here: false,
            path: None,
            count: Some(1532),
        });
        assert!(t.starts_with("1532 items were deleted"));
        // nothing found: still says something sensible
        let t = big_delete_text(&BigDelete::default());
        assert!(t.starts_with("Many items were deleted"));
        assert_eq!(big_delete_from(&[]), BigDelete::default());
        // long or hostile paths stay on one short line
        let long = format!("{}/end", "d".repeat(200));
        let p = shown_path(&long);
        assert_eq!(p.chars().count(), 78);
        assert!(p.starts_with('…') && p.ends_with("/end"));
        assert_eq!(shown_path("a\nb"), "a b");

        // the phase: shown while stopped or waiting to restart, not while a new run starts
        let acc = AccountInfo {
            name: "x".into(),
            confdir: "/c".into(),
            unit: Some("u".into()),
            managed: true,
            sync_dir: "/s".into(),
            drive_id: None,
            kind: "personal".into(),
            signed_in: true,
        };
        let prefs = AccountPrefs::default();
        let stopped = UnitState {
            exists: true,
            enabled: true,
            ..Default::default()
        };
        assert_eq!(
            compose_phase(&acc, &prefs, &stopped, false, Phase::BigDelete),
            Phase::BigDelete
        );
        let retrying = UnitState {
            retrying: true,
            active: true,
            ..stopped.clone()
        };
        assert_eq!(
            compose_phase(&acc, &prefs, &retrying, false, Phase::BigDelete),
            Phase::BigDelete
        );
        let starting = UnitState {
            starting: true,
            active: true,
            ..stopped.clone()
        };
        assert_eq!(
            compose_phase(&acc, &prefs, &starting, false, Phase::BigDelete),
            Phase::Syncing
        );
        // the approved deletions running
        assert_eq!(
            compose_phase(&acc, &prefs, &stopped, true, Phase::BigDelete),
            Phase::Resyncing
        );
    }

    #[test]
    fn transfers_and_recent_files() {
        // as the client writes them (two spaces after a short percentage, one after 100%)
        let p = |l: &str| parse_log(l);
        assert_eq!(
            p("Uploading: Music/a ... b.mp3 ... 62%  |  ETA    00:01:20"),
            Some(LogEvent::Progress {
                up: true,
                path: "Music/a ... b.mp3".into(),
                percent: 62,
                eta: Some("00:01:20".into()),
                done: false
            })
        );
        assert!(matches!(
            p("Uploading: x.mp3 ... 0%   |  ETA    --:--:--"),
            Some(LogEvent::Progress {
                percent: 0,
                eta: None,
                done: false,
                ..
            })
        ));
        assert!(matches!(
            p("Downloading: ./d/x.iso ... 100% | DONE in 00:00:03"),
            Some(LogEvent::Progress { up: false, percent: 100, done: true, ref path, .. }) if path == "d/x.iso"
        ));
        // not progress: still the usual file lines
        assert!(matches!(
            p("Uploading modified file: x.mp3 ... done"),
            Some(LogEvent::File { .. })
        ));
        assert!(p("Uploading: x.mp3 ... 250%  |  ETA 00:00:01").is_none());
        assert!(p("Uploading: x.mp3 ... soon").is_none());

        let t0 = 1_700_000_000i64;
        let line = |dt: i64, m: &str| format!("{}.0 h onedrive[1]: {m}", t0 + dt);
        let now = Local.timestamp_opt(t0 + 30, 0).unwrap();
        let lines = vec![
            line(0, "Downloading file: a.txt ... done"),
            line(1, "Uploading: big.mp4 ... 0%   |  ETA    --:--:--"),
            line(2, "Uploading: big.mp4 ... 40%  |  ETA    00:00:09"),
            line(3, "Downloading: done.iso ... 95%  |  ETA    00:00:01"),
            line(4, "Downloading: done.iso ... 100% | DONE in 00:00:20"),
            line(5, "Downloading file: done.iso ... done"),
            line(6, "Uploading new file: ./b.docx ... done"),
            line(7, "Downloading file: a.txt ... done"),
        ];
        let (recent, transfers) = files_from(&lines, now, 10);
        assert_eq!(
            recent.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(),
            ["a.txt", "b.docx", "done.iso"]
        );
        assert_eq!(transfers.len(), 1);
        assert_eq!(
            (transfers[0].path.as_str(), transfers[0].percent),
            ("big.mp4", 40)
        );
        // the client restarting cuts transfers off; so does a long silence
        let mut cut = lines.clone();
        cut.push(line(8, "Reading configuration file: /c/config"));
        assert!(files_from(&cut, now, 10).1.is_empty());
        let later = Local
            .timestamp_opt(t0 + 2 + TRANSFER_STALE_SECS, 0)
            .unwrap();
        assert!(files_from(&lines, later, 10).1.is_empty());
        // at most `max`, newest kept
        assert_eq!(files_from(&lines, now, 1).0[0].path, "a.txt");

        assert_eq!(file_kind("a/Report.DOCX", false), 2);
        assert_eq!(file_kind("x.tar.gz", false), 9);
        assert_eq!(file_kind("Makefile", false), 0);
        assert_eq!(file_kind(".bashrc", false), 0);
        assert_eq!(file_kind("Photos", true), 1);
    }

    #[test]
    fn the_folder_of_another_account_is_not_where_this_one_moved_to() {
        let acc = |name: &str, dir: &str| AccountInfo {
            name: name.into(),
            confdir: Path::new("/none").join(name),
            unit: None,
            managed: true,
            sync_dir: dir.into(),
            drive_id: None,
            kind: "personal".into(),
            signed_in: true,
        };
        let all = [
            acc("a", "/none/Data/OneDrive"),
            acc("b", "/none/Data2/OneDrive"),
        ];
        let taken = |p: &str| anothers_folder(Path::new(p), &all[0], &all);
        assert!(taken("/none/Data2/OneDrive") && taken("/none/Data2/OneDrive/Work"));
        assert!(!taken("/none/Data3/OneDrive") && !taken("/none/Data/OneDrive"));
    }

    #[test]
    fn pause_until_morning() {
        let at = |d: u32, h: u32, m: u32| {
            Local
                .with_ymd_and_hms(2026, 10, d, h, m, 0)
                .single()
                .unwrap()
        };
        let hours = |from: DateTime<Local>| (next_morning(from) - from.timestamp()) / 3600;
        // after midnight: this morning
        assert_eq!(next_morning(at(21, 1, 0)), at(21, 6, 0).timestamp());
        // in the evening: tomorrow morning
        assert_eq!(next_morning(at(20, 22, 0)), at(21, 6, 0).timestamp());
        // just before six: not a few minutes, the next morning
        assert_eq!(next_morning(at(21, 5, 30)), at(22, 6, 0).timestamp());
        assert!((2..=26).contains(&hours(at(21, 12, 0))));
    }

    #[test]
    fn repeated_keys_are_joined() {
        let dir = std::env::temp_dir().join(format!("lodg-cfg-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("config"),
            "skip_dir = \"Temp\"\n# skip_dir = \"commented\"\nskip_dir = \"Projects/Old\"\nsync_dir = \"~/x\"\n",
        )
        .unwrap();
        let mut c = ClientConfig::load(&dir);
        assert_eq!(
            c.get_joined("skip_dir").as_deref(),
            Some("Temp|Projects/Old")
        );
        assert_eq!(c.get_joined("skip_file"), None);
        c.set("sync_dir", Some("~/OneDrive\nmalicious = true"));
        assert_eq!(
            c.get("sync_dir").as_deref(),
            Some("~/OneDrive malicious = true")
        );
        c.save().unwrap();
        let saved = fs::read_to_string(dir.join("config")).unwrap();
        assert!(!saved.contains("\nmalicious = true"));
        // writing it back makes one line in place of the first
        c.set("skip_dir", Some("Temp|Projects/Old|Cache"));
        assert_eq!(
            c.get_joined("skip_dir").as_deref(),
            Some("Temp|Projects/Old|Cache")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn grep_escape() {
        assert_eq!(regex_escape("a (1).txt"), "a \\(1\\)\\.txt");
        assert_eq!(regex_escape("x|y$[z]"), "x\\|y\\$\\[z\\]");
        assert_eq!(regex_escape("Bahá'í"), "Bahá'í");
    }

    #[test]
    fn log_lines() {
        assert!(matches!(
            parse_log("Uploading new file: a/b.txt ... done"),
            Some(LogEvent::File { kind: "↑", .. })
        ));
        assert!(parse_log("Uploading new file: a/b.txt ... failed").is_none());
        assert!(
            matches!(parse_log("Created local directory: ./Pictures/2026"), Some(LogEvent::File { kind: "+", path }) if path == "Pictures/2026")
        );
        assert!(
            matches!(parse_log("Downloading file: ./x/y.pdf ... done"), Some(LogEvent::File { path, .. }) if path == "x/y.pdf")
        );
        // deleted online with the Trash on: a folder goes as one, and only its own line says so
        for line in [
            "Moving this local file to the configured 'Recycle Bin': Old/notes.txt",
            "Moving this local directory to the configured 'Recycle Bin': Old/notes.txt",
        ] {
            assert!(
                matches!(parse_log(line), Some(LogEvent::File { kind: "✕", path }) if path == "Old/notes.txt"),
                "{line}"
            );
            assert!(FILE_LINE_PREFIXES.iter().any(|p| line.starts_with(p)));
        }
        assert!(matches!(
            parse_log("Sync with Microsoft OneDrive is complete"),
            Some(LogEvent::Complete)
        ));
        // what the client prints when Microsoft no longer accepts the saved sign-in
        for revoked in [
            "ERROR: Check your configuration as your refresh_token may be empty or invalid. You may need to issue a --reauth and re-authorise this client.",
            "ERROR: You will need to issue a --reauth and re-authorise this client to obtain a fresh auth token.",
        ] {
            assert!(matches!(parse_log(revoked), Some(LogEvent::NeedsLogin)));
        }
        assert!(matches!(
            parse_log(
                "An application configuration change has been detected where a --resync is required"
            ),
            Some(LogEvent::NeedsResync)
        ));
        for msg in [
            "Please restart the application with --resync to potentially fix any local database issues.",
            "Please perform a --resync operation.",
            "ERROR: A database consistency issue has been caught. A --resync is needed to rebuild the database.",
            "FATAL: The DB record mtime entry is not a valid ISO timestamp entry. Please attempt a --resync to fix the local database.",
            "Re-run the client with '--resync' appended to your normal '--sync' or '--monitor' command.",
        ] {
            assert!(
                matches!(parse_log(msg), Some(LogEvent::NeedsResync)),
                "{msg}"
            );
        }
        for msg in [
            "skip_dir newly added ... --resync needed",
            "ERROR: --get-file-link cannot be used with --resync or --resync-auth",
            "Removing interrupted download file due to --resync for: x",
        ] {
            assert!(
                !matches!(parse_log(msg), Some(LogEvent::NeedsResync)),
                "{msg}"
            );
        }
    }

    #[test]
    fn atomic_write_handles_long_filename() {
        let dir = std::env::temp_dir().join(format!("lodg-long-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let long_name = "a".repeat(240) + ".txt";
        let path = dir.join(long_name);
        atomic_write(&path, b"test content").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"test content");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stall_limit_follows_the_monitor_interval() {
        let dir = std::env::temp_dir().join(format!("lodg-stall-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let limit = |config: &str| {
            fs::write(dir.join("config"), config).unwrap();
            stall_limit(&dir).as_secs()
        };
        assert_eq!(limit(""), 1800);
        assert_eq!(limit("monitor_interval = \"300\"\n"), 1800);
        assert_eq!(limit("monitor_interval = \"1200\"\n"), 3600);
        assert_eq!(limit("monitor_interval = \"soon\"\n"), 1800);
        assert_eq!(limit("monitor_interval = \"0\"\n"), 1800);
        // the client logs every pass whatever monitor_log_frequency says (checked on 2.5.12)
        assert_eq!(limit("monitor_log_frequency = \"1\"\n"), 1800);
        assert_eq!(limit("monitor_log_frequency = \"50\"\n"), 1800);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stall_only_replaces_a_state_that_claims_all_is_well() {
        let t = Some(Local::now());
        assert_eq!(with_stall(Phase::UpToDate, t), Phase::Stalled);
        assert_eq!(with_stall(Phase::Syncing, t), Phase::Stalled);
        assert_eq!(with_stall(Phase::Paused, t), Phase::Paused);
        assert_eq!(with_stall(Phase::Error, t), Phase::Error);
        assert_eq!(with_stall(Phase::UpToDate, None), Phase::UpToDate);
    }

    #[test]
    fn stalls_file_round_trips() {
        let a = Local.timestamp_opt(1_800_000_000, 0).single().unwrap();
        let text = format!(
            "{}\t/home/u/.config/onedrive work\nnonsense\n",
            a.timestamp()
        );
        let got = parse_stalls(&text);
        assert_eq!(got.len(), 1);
        assert_eq!(got[&PathBuf::from("/home/u/.config/onedrive work")], a);
    }

    #[test]
    fn the_watch_limit_message_is_recognised() {
        assert!(matches!(
            parse_log("The user limit on the total number of inotify watches has been reached."),
            Some(LogEvent::WatchLimit)
        ));
        assert_eq!(suggested_watch_limit(8192), 524_288);
        assert_eq!(suggested_watch_limit(524_288), 1_048_576);
        assert_eq!(suggested_watch_limit(4_194_304), 8_388_608);
        // never lower than it is now
        assert_eq!(suggested_watch_limit(u64::MAX), u64::MAX);
    }
}

#[cfg(test)]
mod reader4 {
    use super::*;

    /// backup.rs names the kept folder "Documents (copied to OneDrive)", whichever service it was copied to.
    #[test]
    fn the_kept_folder_is_called_what_it_is_called() {
        let kept = "/home/a/Documents (copied to OneDrive)";
        let said = format!("Your original folder is kept at {kept}: delete it yourself.");
        println!("{}", about_nextcloud(&said));
        assert!(about_nextcloud(&said).contains(kept));
    }
}

#[cfg(test)]
mod reader5 {
    use super::*;

    #[test]
    fn a_new_certificate_isnt_the_network() {
        let is = |w: &str| parse_log(&format!("{}{w}", drivedeck_sync::lines::CERTIFICATE));
        assert!(matches!(is("another"), Some(LogEvent::NewCertificate)));
        assert!(matches!(is("old"), Some(LogEvent::Error(_))));
    }

    #[test]
    fn names_with_spaces_stay() {
        let one = |reason| Blocked {
            path: "a/My OneDrive.zip".into(),
            reason,
        };
        let t = about_nextcloud(&blocked_text(&[one(BlockReason::NotNow)]));
        assert!(
            t.contains("“My OneDrive.zip”") && t.contains("Nextcloud turned"),
            "{t}"
        );
        let t = format!(
            "The OneDrive folder: {}",
            a_name("/run/media/a/Old OneDrive")
        );
        let t = about_nextcloud(&t);
        assert_eq!(t, "The Nextcloud folder: /run/media/a/Old OneDrive");
    }
}
