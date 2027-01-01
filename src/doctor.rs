//! "Check for problems": every check the app knows, in one list, and a report to attach to a
//! bug with personal details taken out (home folder, user and computer names, email addresses,
//! long ids and tokens, file names). Read only.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::core::{self, Phase};
use crate::uninstall::Installed;

/// One finding: fine or worth a look
pub struct Check {
    pub ok: bool,
    pub text: String,
}

impl Check {
    fn ok(text: impl Into<String>) -> Self {
        Check {
            ok: true,
            text: text.into(),
        }
    }
    fn warn(text: impl Into<String>) -> Self {
        Check {
            ok: false,
            text: text.into(),
        }
    }
}

/// LibreOffice from the distribution or as a Flatpak (it is the editor that warns about the dates)
fn libreoffice_installed() -> bool {
    let flatpak = "flatpak/app/org.libreoffice.LibreOffice";
    core::which("soffice").is_some()
        || core::which("libreoffice").is_some()
        || core::data_home().join(flatpak).is_dir()
        || Path::new("/var/lib").join(flatpak).is_dir()
}

/// Accounts whose client changes local file dates after uploads ("Keep my file dates" off), when
/// LibreOffice is installed (whose "changed by someone else" warning this causes). Signed-out
/// accounts don't upload, so they are left out.
pub fn dates_off(infos: &[core::AccountInfo]) -> Vec<core::AccountInfo> {
    // a client older than 2.5.6 doesn't know the option and wouldn't start with it
    if !core::client_knows("force_session_upload", core::client_numbers()) {
        return Vec::new();
    }
    dates_off_with(infos, libreoffice_installed())
}

fn dates_off_with(infos: &[core::AccountInfo], libreoffice: bool) -> Vec<core::AccountInfo> {
    if !libreoffice {
        return Vec::new();
    }
    infos
        .iter()
        .filter(|a| {
            a.signed_in
                && !a.is_nextcloud()
                && !core::ClientConfig::load(&a.confdir).get_bool("force_session_upload")
        })
        .cloned()
        .collect()
}

/// Turns "Keep my file dates" (force_session_upload) on for these accounts, in each one's client
/// config. Returns the accounts changed, and the ones that couldn't be (name: why).
pub fn keep_file_dates(accounts: &[core::AccountInfo]) -> (Vec<core::AccountInfo>, Vec<String>) {
    let (mut done, mut failed) = (Vec::new(), Vec::new());
    for a in accounts {
        let mut cfg = core::ClientConfig::load(&a.confdir);
        cfg.set("force_session_upload", Some("true"));
        match cfg.save() {
            Ok(()) => done.push(a.clone()),
            Err(e) => failed.push(format!("{}: {e}", a.name)),
        }
    }
    (done, failed)
}

pub fn line(c: &Check) -> String {
    format!("{} {}", if c.ok { "✓" } else { "⚠" }, c.text)
}

/// Free space below this on an account's drive is worth a mention
const LOW_SPACE: u64 = 2 << 30;

pub fn checks() -> Vec<Check> {
    checks_named(true).0
}

/// As `checks`, and whether "Keep my file dates" can be turned on somewhere (the window then
/// offers its button), from the same look at the accounts.
pub fn checks_and_dates() -> (Vec<Check>, bool) {
    checks_named(true)
}

/// As `checks_and_dates`; `names` false leaves out names of folders inside OneDrive (for a report)
fn checks_named(names: bool) -> (Vec<Check>, bool) {
    let mut out = Vec::new();
    let client_check = core::check_client();
    let resync_code = core::resync_exit_code(match &client_check {
        core::ClientCheck::Ok { version, .. } | core::ClientCheck::TooOld { version, .. } => {
            core::parse_client_version(version).map(|(numbers, _)| numbers)
        }
        core::ClientCheck::Missing | core::ClientCheck::NotNeeded => None,
    });
    match client_check {
        core::ClientCheck::Ok { version, .. } => match crate::update::client_news() {
            Some((_, latest)) => out.push(Check::warn(crate::tr!(
                "OneDrive Client for Linux {} is installed; {} is out.",
                version,
                latest
            ))),
            None => out.push(Check::ok(crate::tr!(
                "OneDrive Client for Linux {} is installed.",
                version
            ))),
        },
        core::ClientCheck::TooOld { version, .. } => out.push(Check::warn(crate::tr!(
            "OneDrive Client for Linux {} is too old for this app.",
            version
        ))),
        core::ClientCheck::NotNeeded => out.push(Check::ok(crate::tr!(
            "DriveDeck itself syncs Nextcloud; the OneDrive Client for Linux isn't needed."
        ))),
        core::ClientCheck::Missing => out.push(Check::warn(crate::tr!(
            "The OneDrive Client for Linux isn't installed."
        ))),
    }
    // chosen by hand (About > Choose the client…) but no longer there: another one is used, or none
    if let Some(chosen) = core::chosen_client_path()
        && core::client_binary().as_deref() != Some(chosen.as_path())
    {
        out.push(Check::warn(crate::tr!(
            "The OneDrive client you chose ({}) isn't there any more. Choose it again in About, or press \"Find it automatically\".",
            chosen.display()
        )));
    }
    if crate::dbus::name_owner_pid(core::TRAY_BUS_NAME).is_some() {
        out.push(Check::ok(crate::tr!("The tray icon is running.")));
    } else {
        out.push(Check::warn(crate::tr!(
            "The tray icon isn't running, so pauses, schedules and notifications aren't working."
        )));
    }
    let snap = crate::ui::take_snapshot();
    if snap.infos.is_empty() {
        out.push(Check::warn(crate::tr!("No accounts are set up yet.")));
    }
    let dates = dates_off(&snap.infos);
    if !dates.is_empty() {
        let names: Vec<&str> = dates.iter().map(|a| a.name.as_str()).collect();
        out.push(Check::warn(crate::tr!(
            "LibreOffice is installed, and \"Keep my file dates\" is off for {}: after a document uploads, LibreOffice may warn that someone else changed it. Turn it on in each account's Advanced > Transfers, or with \"Keep my file dates\" under Check for problems.",
            names.join(", ")
        )));
    }
    let mut dirs = 0usize;
    let mounts = crate::driveguard::mounts();
    for (info, status) in snap.infos.iter().zip(&snap.statuses) {
        let prefs = snap.settings.prefs(&info.confdir);
        let text = crate::tr!("{}: {}", info.name, status.text(&prefs));
        let fine = matches!(
            status.phase,
            Phase::UpToDate | Phase::Syncing | Phase::Paused | Phase::Off
        ) && status.unsynced_changes() == 0;
        out.push(if fine {
            Check::ok(text)
        } else {
            Check::warn(text)
        });
        if let Some(e) = &status.last_error {
            out.push(Check::warn(crate::tr!(
                "{}: {}",
                info.name,
                info.words(e.clone())
            )));
        }
        if info.signed_in && first_sync_with_notices(&info.confdir, status) {
            out.push(Check::warn(crate::tr!(
                "{}: its first sync hasn't finished and the client's own notifications are on. If syncing stops partway, the client can show a notification for every file it hadn't downloaded yet (thousands, for a big OneDrive). Turn off \"Show desktop notifications for synced files\" in Options until the first sync is done.",
                info.name
            )));
        }
        if let Some(u) = &info.unit
            && core::watch_limit_hit(u)
        {
            out.push(Check::warn(crate::tr!(
                "{}: ran out of folder watches; some changes aren't noticed.",
                info.name
            )));
        }
        // a service somebody else wrote: after the client says "needs a full resync" (exit 78),
        // systemd must not keep restarting it. Ours say so; this is only reported, never edited.
        if let Some(u) = &info.unit
            && !info.managed
        {
            // its folder on another drive (a USB drive, a share): does the service wait for it?
            if let Some(point) =
                crate::driveguard::guard_mount(&info.sync_dir, &core::home(), &mounts, None)
            {
                let binds = core::unit_props(u, "BindsTo")
                    .remove("BindsTo")
                    .unwrap_or_default();
                let wanted = crate::driveguard::mount_unit(&point);
                if !binds.split_whitespace().any(|b| b == wanted) {
                    out.push(Check::warn(crate::tr!(
                        "{}: its OneDrive folder is on another drive ({}), and its service (set up outside this app) doesn't wait for that drive. If the drive isn't there, the client sees an empty folder and may delete your files online. Add \"BindsTo={}\" and \"After={}\" to the [Unit] part of that file, or let this app manage the service.",
                        info.name,
                        point.display(),
                        wanted,
                        wanted
                    )));
                }
            }
            let value = core::unit_props(u, "RestartPreventExitStatus")
                .remove("RestartPreventExitStatus")
                .unwrap_or_default();
            if !exit_status_listed(&value, resync_code) {
                out.push(Check::warn(crate::tr!(
                    "{}: its service file (set up outside this app) doesn't list exit status {} in RestartPreventExitStatus, so after the client asks for a full resync it is started again and again. Add \"RestartPreventExitStatus={}\" to that file, or let this app manage the service.",
                    info.name,
                    resync_code,
                    resync_code
                )));
            }
        }
        match core::free_space(&info.sync_dir) {
            Some(free) if free < LOW_SPACE => out.push(Check::warn(crate::tr!(
                "{}: only {} free on its drive.",
                info.name,
                crate::graph::human_size(free)
            ))),
            _ => {}
        }
        let cfg = core::ClientConfig::load(&info.confdir);
        let skip_dirs = cfg.get_joined("skip_dir").unwrap_or_default();
        let dotfiles = cfg.get_bool("skip_dotfiles");
        for note in crate::folderchecks::notes_named(&info.sync_dir, &skip_dirs, dotfiles, names) {
            out.push(Check::warn(format!("{}: {note}", info.name)));
        }
        dirs += count_dirs(&info.sync_dir, 2_000_000);
    }
    // every program you run shares the watch limit; the client needs about one per folder
    if let Some(limit) = core::watch_limit()
        && dirs as u64 > limit / 2
    {
        out.push(Check::warn(crate::tr!(
            "Your OneDrive folders hold {} folders, more than half of Linux's limit on watched folders ({}). Other programs need some too.",
            dirs,
            limit
        )));
    }
    for o in core::outside_starts() {
        out.push(Check::warn(if o.kind == core::OutsideKind::Homebrew {
            crate::tr!(
                "{} (Homebrew's brew services) also syncs your main account. If this app syncs it too, the same files are synced twice; turn one off.",
                o.unit
            )
        } else {
            crate::tr!("{} is started outside this app.", o.unit)
        }));
    }
    (out, !dates.is_empty())
}

/// The first sync of an account hasn't finished (no sync database yet, or one being built by a sync
/// that has never completed) while the client's own desktop notifications are on: stopped partway, the
/// client sent one "Not downloaded" notification per file still to come (5,485 seen on 2026-11-17).
/// Only reported: the setting is the user's.
fn first_sync_with_notices(confdir: &Path, status: &core::Status) -> bool {
    // (our own program for Nextcloud keeps no such file and shows none)
    if core::is_nextcloud(confdir)
        || core::ClientConfig::load(confdir).get_bool("disable_notifications")
    {
        return false;
    }
    let no_database = !confdir.join("items.sqlite3").exists();
    let never_finished = status.last_complete.is_none()
        && matches!(
            status.phase,
            Phase::Syncing | Phase::Unknown | Phase::Resyncing
        );
    no_database || never_finished
}

/// Whether a RestartPreventExitStatus value ("78 126", "SIGTERM 78") names this exit status
fn exit_status_listed(value: &str, code: u32) -> bool {
    value
        .split_whitespace()
        .any(|word| word.parse::<u32>().ok() == Some(code))
}

/// Folders under `root`, counting up to `max`
fn count_dirs(root: &Path, max: usize) -> usize {
    let mut todo = vec![root.to_path_buf()];
    let mut n = 0;
    while let Some(dir) = todo.pop() {
        n += 1;
        if n >= max {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        todo.extend(
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path()),
        );
    }
    n
}

/// Client settings whose values are safe to show as they are; any other set key shows as "set"
const PLAIN_KEYS: &[&str] = &[
    "monitor_interval",
    "monitor_fullscan_frequency",
    "rate_limit",
    "threads",
    "classify_as_big_delete",
    "skip_dotfiles",
    "skip_symlinks",
    "download_only",
    "upload_only",
    "local_first",
    "no_remote_delete",
    "cleanup_local_files",
    "sync_business_shared_items",
    "check_nosync",
    "dry_run",
    "force_http_11",
    "ip_protocol_version",
    "use_recycle_bin",
    "disable_notifications",
    "remove_source_files",
    "skip_size",
];

/// What to take out of report text
struct Private {
    /// Longest first, so a folder inside home is replaced before home itself
    paths: Vec<(String, &'static str)>,
    words: Vec<(String, String)>,
}

impl Private {
    fn of(infos: &[core::AccountInfo]) -> Self {
        let mut paths: Vec<(String, &'static str)> = infos
            .iter()
            .flat_map(|i| {
                [
                    (
                        i.sync_dir.to_string_lossy().into_owned(),
                        "<OneDrive folder>",
                    ),
                    (i.confdir.to_string_lossy().into_owned(), "<config folder>"),
                ]
            })
            .collect();
        paths.push((core::home().to_string_lossy().into_owned(), "~"));
        paths.retain(|(p, _)| p.len() > 1);
        paths.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        // account names are often an organisation's, and services are named after them
        let mut words: Vec<(String, String)> = Vec::new();
        for (n, i) in infos.iter().enumerate() {
            words.push((i.name.clone(), format!("Account {}", n + 1)));
            if let Some(u) = &i.unit
                && u != "onedrive.service"
            {
                words.push((u.clone(), format!("<service {}>", n + 1)));
            }
        }
        // (what a server is called says whose it is)
        for (n, i) in infos.iter().enumerate() {
            let Some(a) = core::nextcloud_account(&i.confdir) else {
                continue;
            };
            let (server, person) = (format!("<server {}>", n + 1), format!("<person {}>", n + 1));
            words.push((a.host().to_string(), server));
            for w in [&a.user, &a.login, &a.name] {
                // (two letters are in every other word)
                if w.len() > 2 {
                    words.push((w.clone(), person.clone()));
                }
            }
        }
        words.retain(|(w, _)| !w.is_empty());
        if let Ok(user) = std::env::var("USER")
            && user.len() > 2
        {
            words.push((user, "<user>".into()));
        }
        if let Ok(host) = std::fs::read_to_string("/etc/hostname")
            && host.trim().len() > 2
        {
            words.push((host.trim().to_string(), "<computer>".into()));
        }
        // longest first, so "LSA business account" goes before a user named "LSA"
        words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
        Private { paths, words }
    }

    fn scrub(&self, text: &str) -> String {
        // file names first: the path substitutions below would hide the ": /" they key on
        let mut s = scrub_names(text);
        for (p, with) in &self.paths {
            s = s.replace(p.as_str(), with);
        }
        for (w, with) in &self.words {
            s = replace_word(&s, w, with);
        }
        scrub_tokens(&scrub_emails(&s))
    }
}

/// `word` only where it stands alone (not inside a longer word)
fn replace_word(s: &str, word: &str, with: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find(word) {
        let before = rest[..i].chars().next_back();
        let after = rest[i + word.len()..].chars().next();
        let alone = |c: Option<char>| !c.is_some_and(|c| c.is_alphanumeric() || c == '_');
        out.push_str(&rest[..i]);
        out.push_str(if alone(before) && alone(after) {
            with
        } else {
            word
        });
        rest = &rest[i + word.len()..];
    }
    out.push_str(rest);
    out
}

fn scrub_emails(s: &str) -> String {
    let edge = |c: char| c.is_whitespace() || "<>()[]\"',;:".contains(c);
    s.split_inclusive(edge)
        .map(|w| {
            let word = w.trim_end_matches(|c: char| edge(c) || c == '.');
            let end = &w[word.len()..];
            match word.split_once('@') {
                Some((a, b)) if !a.is_empty() && b.contains('.') => format!("<email>{end}"),
                _ => w.to_string(),
            }
        })
        .collect()
}

/// Runs of 24 or more id-like characters (drive and item ids, tokens, long hashes)
fn scrub_tokens(s: &str) -> String {
    let mut out = String::new();
    let mut run = String::new();
    let id_char = |c: char| c.is_ascii_alphanumeric() || "-_+/=!".contains(c);
    for c in s.chars().chain(std::iter::once('\n')) {
        if id_char(c) {
            run.push(c);
            continue;
        }
        out.push_str(&scrub_run(&run));
        run.clear();
        out.push(c);
    }
    out.pop();
    out
}

/// One run of id-like characters: hidden when it is long and has a digit. A setting written
/// `Name=value` keeps its name, which is never private, and its value only when that is a few
/// characters (`RestartPreventExitStatus=78`); a longer one (`resid=1A2B…!123`) is hidden whatever
/// its own length, as the whole run always was.
fn scrub_run(run: &str) -> String {
    if !(run.len() >= 24 && run.chars().any(|c| c.is_ascii_digit())) {
        return run.into();
    }
    match run.split_once('=') {
        Some((name, value))
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphabetic() || c == '_') =>
        {
            if value.len() <= 6 {
                run.into()
            } else {
                format!("{name}=<id>")
            }
        }
        _ => "<id>".into(),
    }
}

/// What the client says about a file ends with its name: keep the message, not the name
/// Without what's in quotes.
fn unquoted(l: &str) -> String {
    let parts = l.split('"').enumerate();
    let parts: Vec<&str> = parts
        .map(|(n, w)| if n % 2 == 1 { "<name>" } else { w })
        .collect();
    parts.join("\"")
}

fn scrub_names(s: &str) -> String {
    s.lines()
        .map(|l| {
            // (our own sync program's words come before the name, or around it)
            if let Some(l) = drivedeck_sync::lines::nameless(l) {
                return l;
            }
            let folder = ["look into", "read"].map(|w| format!("Unable to {w} the folder "));
            let folder = folder.iter().find_map(|w| Some(l.find(&w[..])? + w.len()));
            match (folder, l.find(": ./").or_else(|| l.find(": /"))) {
                (Some(i), _) => format!("{}<folder>", &l[..i]),
                (_, Some(i)) => format!("{}: <file>", &l[..i]),
                // (a wrong certificate is told of with the names that it's for, and the one that was asked for)
                _ if l.contains("certificate") => unquoted(l),
                _ => l.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn report_for_snapshot(snap: &crate::ui::Snapshot) -> String {
    let private = Private::of(&snap.infos);
    let os = crate::clientinstall::os_release();
    // written as is: nothing personal in it, and a computer named after its distribution must
    // not turn the distribution into "<computer>"
    let mut head = String::new();
    let _ = writeln!(
        head,
        "DriveDeck problem report, {}",
        chrono::Local::now().format("%Y-%m-%d %H:%M")
    );
    let _ = writeln!(
        head,
        "App: {} {}",
        core::APP_NAME,
        env!("CARGO_PKG_VERSION")
    );
    let _ = writeln!(
        head,
        "System: {}; desktop: {}; session: {}",
        os.get("PRETTY_NAME")
            .map(String::as_str)
            .unwrap_or("unknown"),
        std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
        std::env::var("XDG_SESSION_TYPE").unwrap_or_default()
    );
    let mut r = String::new();
    let _ = writeln!(r, "\n== Checks");
    for c in checks_named(false).0 {
        let _ = writeln!(r, "{}", line(&c));
    }
    for (info, status) in snap.infos.iter().zip(&snap.statuses) {
        let _ = writeln!(
            r,
            "\n== Account ({}, {})",
            info.kind,
            if info.managed {
                "set up here"
            } else {
                "set up outside"
            }
        );
        let _ = writeln!(
            r,
            "Phase: {:?}; service: {}",
            status.phase,
            info.unit.as_deref().unwrap_or("none")
        );
        let cfg = core::ClientConfig::load(&info.confdir);
        for key in PLAIN_KEYS {
            if let Some(v) = cfg.get(key) {
                let _ = writeln!(r, "{key} = {v}");
            }
        }
        for key in ["skip_dir", "skip_file", "sync_list"] {
            if cfg.get(key).is_some() {
                let _ = writeln!(r, "{key} = (set)");
            }
        }
        if let Some(u) = &info.unit {
            let _ = writeln!(r, "-- recent status lines");
            for l in core::journal_status_lines(u).iter().rev().take(40).rev() {
                let _ = writeln!(r, "{l}");
            }
        }
    }
    head + &private.scrub(&r)
}

pub fn report() -> String {
    report_for_snapshot(&crate::ui::take_snapshot())
}

/// Writes the report to a new file in the home folder (only you can read it) and returns it.
pub fn save_report() -> Result<PathBuf, String> {
    save_text(&report())
}

pub fn save_text(text: &str) -> Result<PathBuf, String> {
    let file = core::home().join(format!(
        "drivedeck-report-{}.txt",
        chrono::Local::now().format("%Y-%m-%d-%H%M%S")
    ));
    save_text_at(text, &file)?;
    Ok(file)
}

fn save_text_at(text: &str, file: &Path) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
        .map_err(|e| format!("Couldn't write {}: {e}", file.display()))?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("Couldn't write {}: {e}", file.display()))?;
    Ok(())
}

fn install_name(installed: &Installed) -> &'static str {
    match installed {
        Installed::AppImage(_) => "AppImage",
        Installed::BuildDirectory => "built from source",
        Installed::Package(args) => {
            if args.iter().any(|a| a == "pacman") {
                "AUR"
            } else if args.iter().any(|a| a == "apt-get" || a == "dpkg") {
                "deb"
            } else if args
                .iter()
                .any(|a| a == "dnf" || a == "zypper" || a == "rpm")
            {
                "rpm"
            } else {
                "unknown"
            }
        }
        Installed::PackageManual => "unknown",
    }
}

fn kernel_version() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn client_version() -> Option<String> {
    match core::check_client() {
        core::ClientCheck::Ok { version, .. } | core::ClientCheck::TooOld { version, .. } => {
            Some(version)
        }
        core::ClientCheck::Missing | core::ClientCheck::NotNeeded => None,
    }
}

fn bug_report_details_for_snapshot(
    snap: &crate::ui::Snapshot,
    install: &str,
    kernel: &str,
    client: Option<&str>,
) -> String {
    let diagnostic = report_for_snapshot(snap);
    let private = Private::of(&snap.infos);
    let mut metadata = format!("== Install\n{install}\n== Kernel\n{kernel}\n",);
    if let Some(version) = client {
        let _ = writeln!(metadata, "== OneDrive client\n{version}");
    }
    private.scrub(&format!("{metadata}{diagnostic}"))
}

pub fn compose_bug_report(description: &str, details: &str) -> String {
    format!("== What happened\n{description}\n\n{details}")
}

pub fn bug_report_details() -> String {
    let snap = crate::ui::take_snapshot();
    let install = install_name(&crate::uninstall::installed());
    let client = client_version();
    bug_report_details_for_snapshot(&snap, install, &kernel_version(), client.as_deref())
}

pub fn bug_report_body(description: &str) -> String {
    compose_bug_report(description, &bug_report_details())
}

pub struct BugIssue {
    pub url: String,
    pub needs_paste: bool,
}

pub(crate) fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for byte in s.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(byte) {
            out.push(*byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub fn bug_title(description: &str) -> String {
    let first = description
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    if first.is_empty() {
        return "Bug report".into();
    }
    let first: String = first.chars().take(68).collect();
    format!("Bug report: {first}")
}

pub fn bug_issue_url(description: &str, report: &str) -> BugIssue {
    let title = percent_encode(&bug_title(description));
    let base = "https://github.com/sweatshopking/DriveDeck/issues/new?title=";
    let body_prefix = "&body=";
    let encoded_report = percent_encode(report);
    let url_prefix = format!("{base}{title}{body_prefix}");
    let full_url = format!("{url_prefix}{encoded_report}");
    if full_url.len() <= 6000 {
        return BugIssue {
            url: full_url,
            needs_paste: false,
        };
    }
    let notice = "(The full report was copied to your clipboard: paste it below this line.)";
    let encoded_notice = percent_encode(notice);
    let encoded_newline = percent_encode("\n");
    let available = 5999usize
        .saturating_sub(url_prefix.len())
        .saturating_sub(encoded_newline.len())
        .saturating_sub(encoded_notice.len());
    let mut encoded_prefix = String::new();
    for ch in report.chars() {
        let encoded_char = percent_encode(&ch.to_string());
        if encoded_prefix.len() + encoded_char.len() > available {
            break;
        }
        encoded_prefix.push_str(&encoded_char);
    }
    BugIssue {
        url: format!("{url_prefix}{encoded_prefix}{encoded_newline}{encoded_notice}"),
        needs_paste: true,
    }
}

/// The page on GitHub where what was written in the Feedback section can be posted: the text and nothing else. None when
/// it's too long for an address (or nothing was written).
pub fn feedback_url(text: &str) -> Option<String> {
    let text = text.trim();
    let title: String = text.lines().next()?.trim().chars().take(68).collect();
    let url = format!(
        "https://github.com/sweatshopking/DriveDeck/discussions/new?category=general&title={}&body={}",
        percent_encode(&title),
        percent_encode(text)
    );
    (url.len() <= 6000).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_first_sync_with_the_clients_notifications_on_is_reported() {
        let confdir = std::env::temp_dir().join(format!("lodg-firstsync-{}", std::process::id()));
        let _ = fs::remove_dir_all(&confdir);
        fs::create_dir_all(&confdir).unwrap();
        let status = |phase, done: bool| core::Status {
            phase,
            last_complete: done.then(chrono::Local::now),
            stalled_since: None,
            last_error: None,
            blocked: vec![],
            big_delete: None,
            unit: core::UnitState::default(),
        };
        // no database yet: the first sync hasn't even started
        assert!(first_sync_with_notices(
            &confdir,
            &status(Phase::Stopped, false)
        ));
        // a database, a sync under way that never finished
        fs::write(confdir.join("items.sqlite3"), b"x").unwrap();
        assert!(first_sync_with_notices(
            &confdir,
            &status(Phase::Syncing, false)
        ));
        // finished once, or not syncing now: nothing to say
        assert!(!first_sync_with_notices(
            &confdir,
            &status(Phase::Syncing, true)
        ));
        assert!(!first_sync_with_notices(
            &confdir,
            &status(Phase::UpToDate, false)
        ));
        // the client's notifications off: nothing to say either
        fs::remove_file(confdir.join("items.sqlite3")).unwrap();
        fs::write(confdir.join("config"), "disable_notifications = \"true\"\n").unwrap();
        assert!(!first_sync_with_notices(
            &confdir,
            &status(Phase::Stopped, false)
        ));
        let _ = fs::remove_dir_all(&confdir);
    }

    #[test]
    fn keep_my_file_dates_is_offered_and_turned_on() {
        let root = std::env::temp_dir().join(format!("lodg-dates-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let acc = |name: &str, signed_in: bool| {
            let confdir = root.join(name);
            fs::create_dir_all(&confdir).unwrap();
            core::AccountInfo {
                name: name.into(),
                confdir,
                unit: None,
                managed: true,
                sync_dir: root.join("od"),
                drive_id: None,
                kind: "personal".into(),
                signed_in,
            }
        };
        let off = acc("off", true);
        fs::write(
            off.confdir.join("config"),
            "# mine\nsync_dir = \"~/OneDrive\"\nmonitor_interval = \"300\"\n",
        )
        .unwrap();
        let no = acc("no", true);
        fs::write(
            no.confdir.join("config"),
            "force_session_upload = \"false\"\n",
        )
        .unwrap();
        let on = acc("on", true);
        fs::write(
            on.confdir.join("config"),
            "force_session_upload = \"true\"\n",
        )
        .unwrap();
        let out = acc("out", false); // signed out: doesn't upload, not offered
        let all = vec![off.clone(), no.clone(), on.clone(), out.clone()];

        // without LibreOffice nothing is offered; with it, the ones that change dates
        assert!(dates_off_with(&all, false).is_empty());
        let names = |v: Vec<core::AccountInfo>| v.into_iter().map(|a| a.name).collect::<Vec<_>>();
        assert_eq!(names(dates_off_with(&all, true)), ["off", "no"]);

        let (done, failed) = keep_file_dates(&dates_off_with(&all, true));
        assert_eq!(names(done), ["off", "no"]);
        assert!(failed.is_empty());
        let off_cfg = fs::read_to_string(off.confdir.join("config")).unwrap();
        assert!(
            off_cfg.contains("# mine") && off_cfg.contains("monitor_interval = \"300\""),
            "the rest is kept: {off_cfg}"
        );
        assert!(core::ClientConfig::load(&off.confdir).get_bool("force_session_upload"));
        assert!(core::ClientConfig::load(&no.confdir).get_bool("force_session_upload"));
        assert_eq!(
            fs::read_to_string(no.confdir.join("config"))
                .unwrap()
                .matches("force_session_upload")
                .count(),
            1
        );
        assert!(
            dates_off_with(&all, true).is_empty(),
            "nothing left to offer"
        );

        // a config that can't be written is reported, not skipped silently
        let ro = acc("ro", true);
        fs::write(ro.confdir.join("config"), "sync_dir = \"~/x\"\n").unwrap();
        fs::set_permissions(&ro.confdir, fs::Permissions::from_mode(0o500)).unwrap();
        fs::set_permissions(ro.confdir.join("config"), fs::Permissions::from_mode(0o400)).unwrap();
        let (done, failed) = keep_file_dates(std::slice::from_ref(&ro));
        fs::set_permissions(&ro.confdir, fs::Permissions::from_mode(0o700)).unwrap();
        if !done.is_empty() {
            // running as root: permissions don't stop the write, nothing to check here
            assert!(failed.is_empty());
        } else {
            assert_eq!(failed.len(), 1);
            assert!(failed[0].starts_with("ro: "), "{failed:?}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn file_names_after_an_absolute_path_are_left_out() {
        let p = Private {
            paths: vec![
                ("/home/ann/OneDrive".into(), "<OneDrive folder>"),
                ("/home/ann".into(), "~"),
            ],
            words: vec![],
        };
        let s = p.scrub(
            "ERROR: Unable to read: /home/ann/OneDrive/Taxes/2025 return.pdf\n\
             ERROR: Unable to read: /home/ann/Documents/letter.docx",
        );
        assert!(!s.contains("Taxes"), "{s}");
        assert!(!s.contains("letter"), "{s}");
        assert!(!s.contains("2025"), "{s}");
    }

    #[test]
    fn reports_leave_out_personal_details() {
        let p = Private {
            paths: vec![
                ("/home/ann/OneDrive".into(), "<OneDrive folder>"),
                ("/home/ann".into(), "~"),
            ],
            words: vec![
                ("Smith Family".into(), "Account 1".into()),
                ("annpc".into(), "<computer>".into()),
                ("ann".into(), "<user>".into()),
            ],
        };
        let s = p.scrub(
            "ERROR: Unable to upload: ./Taxes/2025 return.pdf\n\
             Sync dir /home/ann/OneDrive, config /home/ann/.config/onedrive\n\
             Signed in as ann.lee@example.com (drive b!Xy7_abc123DEF456ghi789JKL012mno)\n\
             Smith Family: Up to date\n\
             Sync with Microsoft OneDrive is complete",
        );
        assert!(s.contains("Account 1: Up to date"), "{s}");
        assert!(!s.contains("Taxes"), "{s}");
        assert!(!s.contains("example.com"), "{s}");
        assert!(!s.contains("Xy7_abc123"), "{s}");
        assert!(!s.contains("/home/ann"), "{s}");
        assert!(s.contains("ERROR: Unable to upload: <file>"), "{s}");
        assert!(
            s.contains("Sync dir <OneDrive folder>, config ~/.config/onedrive"),
            "{s}"
        );
        assert!(
            s.contains("Sync with Microsoft OneDrive is complete"),
            "{s}"
        );
    }

    #[test]
    fn names_are_replaced_only_as_whole_words() {
        assert_eq!(
            replace_word("ann planning ann.", "ann", "<user>"),
            "<user> planning <user>."
        );
    }

    #[test]
    fn short_words_and_versions_stay() {
        assert_eq!(
            scrub_tokens("onedrive v2.5.12 monitor_interval = 300"),
            "onedrive v2.5.12 monitor_interval = 300"
        );
        assert_eq!(scrub_emails("a@b and x@y.org."), "a@b and <email>.");
    }

    // issue #3: the doctor's own advice reached the report as `Add "<id>" to that file`
    #[test]
    fn setting_names_stay_and_only_long_values_are_hidden() {
        let advice = "Add \"RestartPreventExitStatus=78\" to that file";
        assert_eq!(scrub_tokens(advice), advice);
        assert_eq!(
            scrub_tokens("drive_id=b!Ab12Cd34Ef56Gh78Ij90Kl12Mn34"),
            "drive_id=<id>"
        );
        // ids and tokens alone are still hidden, also with base64 padding
        assert_eq!(scrub_tokens("id 01H5FV3A56Y2GOVW7725BZO354PWSE"), "id <id>");
        assert_eq!(scrub_tokens("t=Ab12Cd34Ef56Gh78Ij90Kl12Mn34=="), "t=<id>");
        assert_eq!(scrub_tokens("Ab12Cd34Ef56Gh78Ij90Kl12Mn34=="), "<id>");
        // review: a shorter value after a short name was hidden as a whole run, and still is
        assert_eq!(scrub_tokens("resid=1A2B3C4D5E6F7A8B!123"), "resid=<id>");
        assert_eq!(scrub_tokens("sig=Ab12Cd34Ef56Gh78Ij90"), "sig=<id>");
        // short runs were never hidden
        assert_eq!(scrub_tokens("cid=EE7F19F0"), "cid=EE7F19F0");
    }

    #[test]
    fn restart_prevention_is_read_from_the_units_value() {
        assert!(exit_status_listed("78 126", 78));
        assert!(exit_status_listed("126 78", 78));
        assert!(exit_status_listed("78", 78));
        assert!(!exit_status_listed("", 78));
        assert!(!exit_status_listed("126", 78));
        assert!(!exit_status_listed("780", 78));
    }

    #[test]
    fn percent_encoding_handles_special_and_non_ascii_text() {
        assert_eq!(
            percent_encode(" spaces\n&=#%é日本"),
            "%20spaces%0A%26%3D%23%25%C3%A9%E6%97%A5%E6%9C%AC"
        );
        assert_eq!(percent_encode(""), "");
    }

    #[test]
    fn short_issue_url_keeps_the_whole_report() {
        let issue = bug_issue_url("It stopped", "short report");
        assert!(!issue.needs_paste);
        assert!(issue.url.contains(&percent_encode("short report")));
    }

    #[test]
    fn issue_url_contains_description_once_for_short_report() {
        let description = "The screen froze";
        let report = compose_bug_report(description, "details");
        let issue = bug_issue_url(description, &report);
        let body = issue.url.split("&body=").nth(1).expect("body");
        assert_eq!(
            decode_percent_encoding(body).matches(description).count(),
            1
        );
    }

    #[test]
    fn long_issue_url_contains_description_once_and_needs_clipboard() {
        let description = "The screen froze";
        let report = compose_bug_report(description, &"x".repeat(20_000));
        let issue = bug_issue_url(description, &report);
        assert!(issue.needs_paste);
        assert!(issue.url.len() < 6000);
        let body = issue.url.split("&body=").nth(1).expect("body");
        assert_eq!(
            decode_percent_encoding(body).matches(description).count(),
            1
        );
        assert!(issue.url.ends_with(&percent_encode(
            "(The full report was copied to your clipboard: paste it below this line.)"
        )));
    }

    #[test]
    fn issue_titles_use_first_line_and_are_limited() {
        assert_eq!(bug_title(""), "Bug report");
        assert_eq!(bug_title("  \n\n"), "Bug report");
        assert_eq!(
            bug_title("  \nThe tray crashes"),
            "Bug report: The tray crashes"
        );
        assert_eq!(
            bug_title("first line\nsecond line"),
            "Bug report: first line"
        );
        let title = bug_title(&"a".repeat(200));
        assert!(title.len() <= 80);
        assert!(title.starts_with("Bug report: "));
    }

    #[test]
    fn bug_body_keeps_description_and_scrubs_fake_snapshot_data() {
        let account = core::AccountInfo {
            name: "Fake Account".into(),
            confdir: "/home/fakeuser/.config/onedrive".into(),
            unit: Some("fakeuser.service".into()),
            managed: true,
            sync_dir: "/home/fakeuser/OneDrive".into(),
            drive_id: None,
            kind: "personal".into(),
            signed_in: true,
        };
        let status = core::Status {
            phase: core::Phase::UpToDate,
            last_complete: None,
            stalled_since: None,
            last_error: Some(
                "sent to fakeuser@example.com with token abcdefghijklmnopqrstuvwxyz123456".into(),
            ),
            blocked: vec![],
            big_delete: None,
            unit: core::UnitState {
                exists: true,
                active: true,
                starting: false,
                retrying: false,
                failed: false,
                enabled: true,
                exit_status: None,
                ..core::UnitState::default()
            },
        };
        let snap = crate::ui::Snapshot {
            settings: core::AppSettings::default(),
            infos: vec![account],
            statuses: vec![status],
            moved: vec![None],
        };
        let details =
            bug_report_details_for_snapshot(&snap, "built from source", "6.1.2", Some("2.5.0"));
        let body = compose_bug_report("The screen froze while I was opening a folder.", &details);
        assert!(body.contains("The screen froze while I was opening a folder."));
        assert!(!body.contains("fakeuser@example.com"));
        assert!(!body.contains("abcdefghijklmnopqrstuvwxyz123456"));
        assert!(!body.contains("/home/fakeuser"));
        assert!(body.contains("== Install\nbuilt from source"));
        assert!(body.contains("== Kernel\n6.1.2"));
        assert!(body.contains("== OneDrive client\n2.5.0"));
    }

    #[test]
    fn feedback_holds_what_was_written_and_nothing_else() {
        assert_eq!(
            feedback_url("  Love it & more\nA dark tray icon?\n").unwrap(),
            "https://github.com/sweatshopking/DriveDeck/discussions/new?category=general&title=Love%20it%20%26%20more&body=Love%20it%20%26%20more%0AA%20dark%20tray%20icon%3F"
        );
        assert_eq!(feedback_url(" \n "), None);
        // never cut short without a word
        assert!(feedback_url(&"ж".repeat(900)).is_some());
        assert_eq!(feedback_url(&"ж".repeat(1100)), None);
    }

    #[test]
    fn compose_bug_report_puts_description_before_details() {
        assert_eq!(
            compose_bug_report("It froze", "== Install\nAppImage"),
            "== What happened\nIt froze\n\n== Install\nAppImage"
        );
    }

    #[test]
    fn save_to_file_is_private_and_never_overwrites() {
        let dir =
            std::env::temp_dir().join(format!("drivedeck-doctor-test-{}", std::process::id()));
        std::fs::create_dir(&dir).expect("temporary directory");
        let file = dir.join("report.txt");
        save_text_at("report", &file).expect("write report");
        assert_eq!(
            std::fs::metadata(&file)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(save_text_at("changed", &file).is_err());
        assert_eq!(
            std::fs::read_to_string(file).expect("read report"),
            "report"
        );
        std::fs::remove_dir_all(dir).expect("remove temporary directory");
    }

    fn decode_percent_encoding(s: &str) -> String {
        let mut out = Vec::new();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                let value =
                    u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).expect("hex"), 16)
                        .expect("percent byte");
                out.push(value);
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).expect("UTF-8 body")
    }
}

#[cfg(test)]
mod reader {
    use super::*;

    /// What our own sync program says of a folder it can't read has the folder's name in it.
    #[test]
    fn a_report_leaves_out_the_folders_our_own_program_names() {
        let p = Private {
            paths: vec![],
            words: vec![],
        };
        for l in [
            "Unable to look into the folder Clients/Smith divorce on the server for now",
            "Unable to read the folder Clients/Smith divorce: Permission denied (os error 13)",
        ] {
            let s = p.scrub(l);
            assert!(!s.contains("Smith"), "{s}");
        }
    }
}

#[cfg(test)]
mod reader2 {
    use super::*;

    /// Someone on a hotel's Wi-Fi: another certificate than the server's comes back, and what's said of that names it.
    #[test]
    fn a_report_leaves_out_the_servers_address() {
        let info = core::AccountInfo {
            name: "Nextcloud".into(),
            sync_dir: "/home/x/Nextcloud".into(),
            confdir: drivedeck_core::nextcloud::dir().join("a"),
            unit: None,
            managed: true,
            signed_in: true,
            drive_id: None,
            kind: "nextcloud".into(),
        };
        let p = Private::of(&[info]);
        let said = "Cannot connect to the Nextcloud Service: could not connect (io: invalid peer certificate: certificate not valid for name \"cloud.smith-family.example\"; certificate is only valid for DnsName(\"login.hotel.example\"))";
        let s = p.scrub(said);
        println!("{s}");
        assert!(!s.contains("smith-family"), "{s}");
    }

    /// Our own program keeps no "items.sqlite3" and shows no notifications of its own.
    #[test]
    fn a_nextcloud_in_sync_isnt_told_to_turn_off_the_clients_notifications() {
        let d = drivedeck_core::nextcloud::dir().join("reader2");
        let status = core::Status {
            phase: Phase::UpToDate,
            last_complete: Some(chrono::Local::now()),
            stalled_since: None,
            last_error: None,
            blocked: Vec::new(),
            big_delete: None,
            unit: Default::default(),
        };
        assert!(!first_sync_with_notices(&d, &status));
    }
}

#[cfg(test)]
mod reader3 {
    use super::*;

    /// An account can be called "HR" or "Me" (it was left out of reports before Nextcloud came).
    #[test]
    fn a_report_leaves_out_short_names_of_onedrive_accounts() {
        let info = core::AccountInfo {
            name: "HR".into(),
            sync_dir: "/home/x/Files".into(),
            confdir: "/home/x/.config/onedrive-hr".into(),
            unit: None,
            managed: true,
            signed_in: true,
            drive_id: None,
            kind: "business".into(),
        };
        let p = Private::of(&[info]);
        assert_eq!(p.scrub("✓ HR: Up to date"), "✓ Account 1: Up to date");
    }
}

#[cfg(test)]
mod reader4 {
    use super::*;

    /// The lines for a report are looked up by words like "ERROR", which a file's name can have, too.
    #[test]
    fn a_report_leaves_out_files_that_our_own_program_names() {
        let p = Private {
            paths: vec![],
            words: vec![],
        };
        // (as the OneDrive client writes it)
        assert!(
            !p.scrub("Uploading new file: ./Smith divorce/ERROR.txt ... done")
                .contains("Smith")
        );
        for l in [
            "Uploading new file: Smith divorce/ERROR.txt ... done",
            "Downloading file: Smith divorce/ERROR.txt ... done",
            "Left alone (locked): Smith divorce/ERROR.txt",
        ] {
            let s = p.scrub(l);
            println!("{s}");
            assert!(!s.contains("Smith"), "{s}");
        }
    }
}
