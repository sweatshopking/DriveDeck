//! "Back up important folders", as on Windows: Desktop, Documents, Pictures, Music and Videos
//! move into the OneDrive folder, so they upload, and stay where apps expect them (the old
//! place becomes a link to the new one, and the desktop's folder settings point at it).
//!
//! Nothing is ever deleted. Within one drive the files are moved; to another drive they're
//! copied and the original folder is kept, renamed, for the user to delete. Stopping leaves the
//! files in OneDrive and gives the folder back empty, as Windows does.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::core::{self, AccountInfo, AppSettings, ClientConfig};

/// A desktop folder that can be backed up: its xdg-user-dirs name and what people call it.
pub struct Known {
    pub key: &'static str,
    pub label: &'static str,
}

pub const FOLDERS: [Known; 5] = [
    Known {
        key: "DESKTOP",
        label: "Desktop",
    },
    Known {
        key: "DOCUMENTS",
        label: "Documents",
    },
    Known {
        key: "PICTURES",
        label: "Pictures",
    },
    Known {
        key: "MUSIC",
        label: "Music",
    },
    Known {
        key: "VIDEOS",
        label: "Videos",
    },
];

/// A folder being backed up, saved with the account's preferences.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Backup {
    pub key: String,
    /// Where the folder was (now a link to `target`)
    pub original: PathBuf,
    pub target: PathBuf,
}

/// Where a desktop folder is, from xdg-user-dirs (or None if it isn't set up).
pub fn xdg_dir(key: &str) -> Option<PathBuf> {
    let file = core::config_home().join("user-dirs.dirs");
    let text = fs::read_to_string(file).ok()?;
    let prefix = format!("XDG_{key}_DIR=");
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with(&prefix))?;
    parse_xdg_value(line[prefix.len()..].trim(), &core::home())
}

fn parse_xdg_value(value: &str, home: &Path) -> Option<PathBuf> {
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    let mut decoded = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let next = chars.next()?;
            if matches!(next, '\\' | '"' | '$' | '`') {
                decoded.push(next);
            } else {
                decoded.push('\\');
                decoded.push(next);
            }
        } else {
            decoded.push(ch);
        }
    }
    let path = if let Some(rest) = decoded.strip_prefix("$HOME") {
        if (!rest.is_empty() && !rest.starts_with('/')) || rest.contains(['$', '`']) {
            return None;
        }
        home.join(rest.trim_start_matches('/'))
    } else {
        if decoded.contains('$') || decoded.contains('`') {
            return None;
        }
        PathBuf::from(decoded)
    };
    path.is_absolute().then_some(path)
}

fn escape_xdg_quoted(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '"' | '$' | '`') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Points a desktop folder somewhere else (xdg-user-dirs-update, or the file by hand).
fn set_xdg_dir(key: &str, path: &Path) -> Result<(), String> {
    if core::which("xdg-user-dirs-update").is_some() {
        let ok = Command::new("xdg-user-dirs-update")
            .args(["--set", key])
            .arg(path)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return Ok(());
        }
    }
    let file = core::config_home().join("user-dirs.dirs");
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(crate::tr!("Couldn't read {}: {}", file.display(), e)),
    };
    let prefix = format!("XDG_{key}_DIR=");
    let value = match path.strip_prefix(core::home()) {
        Ok(rel) => format!("\"$HOME/{}\"", escape_xdg_quoted(&rel.to_string_lossy())),
        Err(_) => format!("\"{}\"", escape_xdg_quoted(&path.to_string_lossy())),
    };
    let mut lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().starts_with(&prefix))
        .map(String::from)
        .collect();
    lines.push(format!("{prefix}{value}"));
    core::atomic_write(&file, (lines.join("\n") + "\n").as_bytes())
        .map_err(|e| crate::tr!("Couldn't update {}: {}", file.display(), e))
}

/// The account backing up `key`, if any.
pub fn backed_up_by<'a>(
    settings: &AppSettings,
    accounts: &'a [AccountInfo],
    key: &str,
) -> Option<(&'a AccountInfo, Backup)> {
    accounts.iter().find_map(|a| {
        settings
            .prefs(&a.confdir)
            .backups
            .iter()
            .find(|b| b.key == key)
            .map(|b| (a, b.clone()))
    })
}

/// What backing up a folder would do, worked out before asking.
#[derive(Clone, Debug)]
pub struct Plan {
    pub key: String,
    pub label: String,
    pub source: PathBuf,
    pub target: PathBuf,
    pub files: u64,
    pub bytes: u64,
    /// Same drive: moved, instantly. Otherwise copied, and the original kept.
    pub same_drive: bool,
    /// Already has things in it (they're kept; clashing names get a suffix)
    pub target_has_files: bool,
    source_dev: u64,
    source_ino: u64,
    sync_dev: u64,
    target_dev: u64,
}

impl Plan {
    /// The folder's name as shown: the desktop's own folders in the user's language, a chosen
    /// folder as it is called (it is never looked up as a translation).
    pub fn shown_label(&self) -> String {
        if is_custom(&self.key) {
            self.label.clone()
        } else {
            crate::tr!(self.label.clone())
        }
    }
}

/// Counts files and bytes under a folder (not following links).
fn measure(dir: &Path) -> Result<(u64, u64), String> {
    let (mut files, mut bytes) = (0u64, 0u64);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let rd =
            fs::read_dir(&d).map_err(|e| crate::tr!("Couldn't read {}: {}", d.display(), e))?;
        for entry in rd {
            let e = entry.map_err(|e| crate::tr!("Couldn't enumerate {}: {}", d.display(), e))?;
            let path = e.path();
            let file_type = e
                .file_type()
                .map_err(|e| crate::tr!("Couldn't inspect {}: {}", path.display(), e))?;
            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            let m = path
                .symlink_metadata()
                .map_err(|e| crate::tr!("Couldn't inspect {}: {}", path.display(), e))?;
            if m.is_dir() {
                // The entry changed between reading its type and metadata.
                stack.push(path);
            } else {
                files += 1;
                bytes += m.len();
            }
        }
    }
    Ok((files, bytes))
}

/// Device for an existing path or its nearest existing ancestor. Only a missing tail is skipped.
fn device(path: &Path) -> Result<u64, String> {
    for ancestor in path.ancestors() {
        match fs::metadata(ancestor) {
            Ok(meta) => return Ok(meta.dev()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(crate::tr!("Couldn't inspect {}: {}", ancestor.display(), e)),
        }
    }
    Err(crate::tr!(
        "Couldn't find a filesystem for {}.",
        path.display()
    ))
}

/// Checks common removable-drive mount roots before writing into a sync directory. If the drive
/// is unplugged, those directories still exist on the root filesystem and metadata alone would
/// make them look like a usable OneDrive location.
fn ensure_user_mount_available(path: &Path) -> Result<(), String> {
    let resolved = fs::canonicalize(path).map_err(|e| {
        crate::tr!(
            "Couldn't resolve the OneDrive folder {}: {}",
            path.display(),
            e
        )
    })?;
    // (/var/mnt: where /mnt really is on Fedora Atomic, which the path resolves to; an unmounted share there is
    // answered by /var's own mount, so it's caught like any other)
    let roots = [
        Path::new("/run/media"),
        Path::new("/media"),
        Path::new("/mnt"),
        Path::new("/var/mnt"),
    ];
    let Some(root) = roots
        .iter()
        .copied()
        .find(|root| resolved.starts_with(root))
    else {
        return Ok(());
    };
    let output = Command::new("findmnt")
        .args(["-rn", "-o", "TARGET", "-T"])
        .arg(&resolved)
        .output()
        .map_err(|e| {
            crate::tr!(
                "Couldn't check the mounted drive for {}: {}",
                path.display(),
                e
            )
        })?;
    if !output.status.success() {
        return Err(crate::tr!(
            "Couldn't check whether the drive for {} is mounted.",
            path.display()
        ));
    }
    let mount = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    if !mount.starts_with(root) {
        return Err(crate::tr!(
            "The drive for {} isn't mounted. Connect it before backing up this folder.",
            path.display()
        ));
    }
    Ok(())
}

/// Whether the account's chosen folders (sync_list) leave `name` out.
fn excluded_by_sync_list(acc: &AccountInfo, name: &str) -> Result<bool, String> {
    let path = acc.confdir.join("sync_list");
    if acc.is_nextcloud() {
        // (its own program has rules of its own: there, capital letters make another folder)
        let scope = drivedeck_sync::scope::Scope::load(&acc.confdir).map_err(|e| {
            crate::tr!(
                "Couldn't check the sync-folder rules in {}: {}",
                path.display(),
                e
            )
        })?;
        return Ok(scope.folder(name) != drivedeck_sync::scope::In::Yes);
    }
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(crate::tr!(
                "Couldn't check the sync-folder rules in {}: {}",
                path.display(),
                e
            ));
        }
    };
    let rules: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let wanted = name.to_lowercase();
    // an exclusion of this folder (or of everything) wins over any inclusion: the client would never
    // upload what's moved in ("!/Documents/*" with "/*" still leaves Documents out)
    let excluded = rules.iter().any(|r| {
        let Some(r) = r.strip_prefix('!').or_else(|| r.strip_prefix('-')) else {
            return false;
        };
        let r = r
            .trim()
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_lowercase();
        let r = r.trim_end_matches("/**").trim_end_matches("/*");
        r == wanted || r == "*" || r == "**" || r.is_empty()
    });
    if excluded {
        return Ok(true);
    }
    // (rules that only leave things out sync nothing: the client wants what syncs to be named)
    if rules.is_empty() {
        return Ok(false);
    }
    Ok(!rules.iter().any(|r| {
        if r.starts_with('!') || r.starts_with('-') {
            return false;
        }
        let r = r
            .trim_start_matches('/')
            .trim_end_matches('/')
            .to_lowercase();
        // "/Documents/*" and "/Documents/**" sync all of it too
        let r = r.trim_end_matches("/**").trim_end_matches("/*");
        r == wanted || r == "*" || r == "**" || r.is_empty()
    }))
}

/// Checks a folder can be backed up into this account, and measures it.
pub fn plan(
    acc: &AccountInfo,
    all: &[AccountInfo],
    settings: &AppSettings,
    key: &str,
) -> Result<Plan, String> {
    let known = FOLDERS
        .iter()
        .find(|k| k.key == key)
        .ok_or_else(|| crate::tr!("Unknown folder.").to_string())?;
    let label = known.label;
    let source = xdg_dir(key)
        .ok_or_else(|| crate::tr!("This computer doesn't have a {} folder set up.", label))?;
    plan_source(acc, all, settings, key, label, source)
}

/// The key a folder chosen by the user (not one of the desktop's own) is recorded under.
pub fn custom_key(source: &Path) -> String {
    format!("{CUSTOM_PREFIX}{}", source.display())
}

/// Keys of folders chosen by the user start with this; the desktop's own are "DESKTOP" and so on.
const CUSTOM_PREFIX: &str = "folder:";

pub fn is_custom(key: &str) -> bool {
    key.starts_with(CUSTOM_PREFIX)
}

/// As `plan`, for any folder the user chose (issue #6: a folder other than Desktop, Documents...).
/// On top of `plan`'s checks: not one of the desktop's own folders (those have their own row), not
/// hidden (app data lives there), not a drive of its own (a mount point can't be moved or replaced
/// by a link), and nowhere near another folder that is already backed up.
pub fn plan_custom(
    acc: &AccountInfo,
    all: &[AccountInfo],
    settings: &AppSettings,
    source: &Path,
) -> Result<Plan, String> {
    let shown = source.display();
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .ok_or_else(|| crate::tr!("{} can't be backed up.", shown))?;
    if !source.is_absolute()
        || source
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(crate::tr!("{} can't be backed up.", shown));
    }
    // hidden itself, or inside a hidden folder (~/.var/app/... holds Flatpak apps' own data)
    if source.components().any(
        |c| matches!(c, std::path::Component::Normal(n) if n.to_string_lossy().starts_with('.')),
    ) {
        return Err(crate::tr!(
            "{} is a hidden folder, where apps keep their own data, so it can't be backed up.",
            shown
        ));
    }
    // the same folder however it is spelled (/home may really be /var/home)
    let same = |a: &Path| match (fs::canonicalize(a), fs::canonicalize(source)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == source,
    };
    for k in FOLDERS.iter() {
        if xdg_dir(k.key).is_some_and(|p| same(&p)) {
            return Err(crate::tr!(
                "{} is your {} folder: back it up with its own button.",
                shown,
                crate::tr!(k.label)
            ));
        }
    }
    let meta = fs::symlink_metadata(source).map_err(|_| crate::tr!("{} doesn't exist.", shown))?;
    if !meta.file_type().is_symlink()
        && let Some(parent) = source.parent()
    {
        let parent_dev = fs::metadata(parent)
            .map_err(|e| crate::tr!("Couldn't inspect {}: {}", parent.display(), e))?
            .dev();
        if parent_dev != meta.dev() {
            return Err(crate::tr!(
                "{} is a whole drive of its own, which can't be moved into OneDrive. Back up a folder on it instead.",
                shown
            ));
        }
    }
    for a in all {
        for b in &settings.prefs(&a.confdir).backups {
            if core::paths_overlap(source, &b.original) || core::paths_overlap(source, &b.target) {
                return Err(crate::tr!(
                    "{} is inside, or holds, {}, which is already backed up.",
                    shown,
                    b.original.display()
                ));
            }
        }
    }
    plan_source(
        acc,
        all,
        settings,
        &custom_key(source),
        &name,
        source.to_path_buf(),
    )
}

/// Folders directly in the home folder that could be backed up with `plan_custom`, for the list
/// the Status tab offers: real folders (no links, no other drives), not hidden, not one of the
/// desktop's own (`skip`), not holding or inside a OneDrive folder (`sync_dirs`), and not backed up
/// already (`backed_up`: where those were). `plan_custom` still checks the one picked in full.
pub fn candidates(
    home: &Path,
    skip: &[PathBuf],
    sync_dirs: &[PathBuf],
    backed_up: &[PathBuf],
) -> Vec<PathBuf> {
    let Ok(home_meta) = fs::metadata(home) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(home) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.dev() == home_meta.dev()))
        .filter(|p| !skip.contains(p) && !backed_up.contains(p))
        .filter(|p| !sync_dirs.iter().any(|d| core::paths_overlap(p, d)))
        .collect();
    out.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    out
}

/// The checks and measuring both kinds of folder share.
fn plan_source(
    acc: &AccountInfo,
    all: &[AccountInfo],
    settings: &AppSettings,
    key: &str,
    label: &str,
    source: PathBuf,
) -> Result<Plan, String> {
    if !acc.sync_dir.is_dir() {
        return Err(crate::tr!(
            "The OneDrive folder {} isn't available. Connect its drive and try again.",
            acc.sync_dir.display()
        ));
    }
    ensure_user_mount_available(&acc.sync_dir)?;
    // the drive the sync service waits for isn't there: the OneDrive folder seen now is the empty
    // folder under its mount point, and anything moved there would be hidden when the drive is back
    if let Some(drive) = core::drive_missing(acc) {
        return Err(crate::tr!(
            "The drive with this account's OneDrive folder ({}) isn't connected. Connect it and try again.",
            drive.display()
        ));
    }
    let sync_meta = fs::metadata(&acc.sync_dir)
        .map_err(|e| crate::tr!("Couldn't inspect {}: {}", acc.sync_dir.display(), e))?;
    let home = core::home();
    if is_custom(key) && (source == home || home.starts_with(&source)) {
        return Err(crate::tr!(
            "{} holds your whole home folder, so it can't be backed up. Choose a folder inside it.",
            source.display()
        ));
    }
    if source == home || home.starts_with(&source) {
        return Err(crate::tr!(
            "Your {} folder is set to {}, which holds everything in your home folder, so it can't be backed up. Point {} at its own folder in your desktop's settings first.",
            label,
            source.display(),
            label
        ));
    }
    // XDG paths are editable and may resolve through `..` or symlinked parents. Do not let a
    // misplaced Desktop/Documents setting make the backup move a system or app-settings tree.
    if let Some(reason) = core::unsuitable_sync_folder(&source) {
        return Err(crate::tr!(
            "Your {} folder can't be backed up: {}",
            label,
            reason
        ));
    }
    let meta = fs::symlink_metadata(&source)
        .map_err(|_| crate::tr!("{} doesn't exist.", source.display()))?;
    if meta.file_type().is_symlink() {
        return Err(crate::tr!(
            "{} is already a link to somewhere else, so it's left alone.",
            source.display()
        ));
    }
    if !meta.is_dir() {
        return Err(crate::tr!("{} isn't a folder.", source.display()));
    }
    for a in all {
        if core::paths_overlap(&source, &a.sync_dir) {
            return Err(crate::tr!(
                "Your {} folder overlaps the OneDrive folder for account \"{}\" ({}).",
                label,
                a.name,
                a.sync_dir.display()
            ));
        }
    }
    let cfg = ClientConfig::load(&acc.confdir);
    if cfg.get_bool("download_only") {
        return Err(crate::tr!(
            "This account only downloads, so nothing here would be backed up. Change its direction under Options first."
        ));
    }
    let name = source
        .file_name()
        .map_or_else(|| label.to_string(), |n| n.to_string_lossy().to_string());
    // the sync engine's own rules for what it uploads (a name OneDrive refuses, "Never sync folders
    // named", a .nosync in the OneDrive folder): moved there, the folder would never upload
    let rules = crate::localfolders::Rules::load(&acc.confdir);
    if let Some(b) = crate::localfolders::blocked(&acc.sync_dir, &format!("/{name}"), &rules) {
        return Err(crate::tr!(
            "\"{}\" can't be backed up into this account ({}).",
            name,
            b.text()
        ));
    }
    if excluded_by_sync_list(acc, &name)? {
        return Err(crate::tr!(
            "This account only syncs the folders you chose, and \"{}\" isn't one of them. Make an empty folder called \"{}\" in {}, tick it under Folders and apply, then back up again.",
            name,
            name,
            acc.sync_dir.display()
        ));
    }
    let target = acc.sync_dir.join(&name);
    // another folder already backed up there (two folders of the same name: ~/Work/Documents after
    // Documents): they'd share one OneDrive folder and each show the other's files
    for a in all {
        if let Some(b) = settings
            .prefs(&a.confdir)
            .backups
            .iter()
            .find(|b| b.key != key && core::paths_overlap(&b.target, &target))
        {
            return Err(crate::tr!(
                "{} is already where {} is backed up, so {} can't go there too. Rename one of the two folders first.",
                target.display(),
                b.original.display(),
                source.display()
            ));
        }
    }
    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(crate::tr!(
                "There's a symbolic link called \"{}\" in your OneDrive folder. Resolve or rename it before backing up this folder.",
                name
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(crate::tr!(
                "There's a file called \"{}\" in your OneDrive folder. Rename it first.",
                name
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(crate::tr!("Couldn't inspect {}: {}", target.display(), e)),
    }
    let target_dev = device(&target)?;
    let target_has_files = match fs::read_dir(&target) {
        Ok(mut entries) => entries
            .next()
            .transpose()
            .map_err(|e| crate::tr!("Couldn't inspect {}: {}", target.display(), e))?
            .is_some(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(crate::tr!("Couldn't inspect {}: {}", target.display(), e)),
    };
    let (files, bytes) = measure(&source)?;
    Ok(Plan {
        key: key.into(),
        label: label.into(),
        same_drive: meta.dev() == target_dev,
        source,
        target,
        files,
        bytes,
        target_has_files,
        source_dev: meta.dev(),
        source_ino: meta.ino(),
        sync_dev: sync_meta.dev(),
        target_dev,
    })
}

fn hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "this computer".into())
}

/// A name in `dir` that isn't taken: the same name, or "name (from host)", "name (from host 2)"…
fn free_name(dir: &Path, name: &str, host: &str) -> Result<PathBuf, String> {
    let p = dir.join(name);
    match fs::symlink_metadata(&p) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(p),
        Err(e) => return Err(crate::tr!("Couldn't inspect {}: {}", p.display(), e)),
        Ok(_) => {}
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    for n in 1..=10_000 {
        let tag = if n == 1 {
            format!("from {host}")
        } else {
            format!("from {host} {n}")
        };
        let suffix = format!(" ({tag}){ext}");
        if suffix.len() >= 255 {
            return Err(crate::tr!(
                "The suffix for {} is too long to make a collision-safe name.",
                name
            ));
        }
        let mut end = stem.len().min(255 - suffix.len());
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            return Err(crate::tr!(
                "The name for {} is too long to make a collision-safe copy.",
                name
            ));
        }
        let candidate = dir.join(format!("{}{suffix}", &stem[..end]));
        match fs::symlink_metadata(&candidate) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(candidate),
            Err(e) => {
                return Err(crate::tr!(
                    "Couldn't inspect {}: {}",
                    candidate.display(),
                    e
                ));
            }
            Ok(_) => {}
        }
    }
    Err(crate::tr!(
        "Couldn't find an unused name for {} after 10,000 attempts.",
        name
    ))
}

/// Copies an entry into a unique staging directory, then publishes it with a no-replace rename.
/// Passing a destination that appears mid-copy to `cp` can make it nest the entry inside that
/// new directory while still exiting successfully.
fn copy_noreplace(
    source: &Path,
    target_dir: &Path,
    name: &str,
    host: &str,
) -> Result<PathBuf, String> {
    static NEXT_STAGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..10_000 {
        let dest = free_name(target_dir, name, host)?;
        let n = NEXT_STAGE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stage = target_dir.join(format!(".lodg-stage-{}-{n}", std::process::id()));
        use std::os::unix::fs::DirBuilderExt;
        match fs::DirBuilder::new().mode(0o700).create(&stage) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(crate::tr!("Couldn't prepare a safe copy: {}", e)),
        }
        let staged = source
            .file_name()
            .map(|name| stage.join(name))
            .ok_or_else(|| crate::tr!("{} has no usable name", source.display()))?;
        let copied = Command::new("cp")
            .args(["-a", "--reflink=auto", "--"])
            .arg(source)
            .arg(&stage)
            .stdin(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !copied {
            let _ = fs::remove_dir_all(&stage);
            return Err(crate::tr!(
                "Copying {} failed (is there enough space?)",
                source.display()
            ));
        }
        match core::rename_noreplace(&staged, &dest) {
            Ok(()) => {
                fs::remove_dir(&stage).map_err(|e| {
                    crate::tr!(
                        "The copy was published, but couldn't clean up {}: {}",
                        stage.display(),
                        e
                    )
                })?;
                return Ok(dest);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                fs::remove_dir_all(&stage).map_err(|cleanup| {
                    crate::tr!(
                        "The destination changed during copy ({}); couldn't clean up {}: {}",
                        e,
                        stage.display(),
                        cleanup
                    )
                })?;
            }
            Err(e) => {
                let _ = fs::remove_dir_all(&stage);
                return Err(crate::tr!("Couldn't publish the completed copy: {}", e));
            }
        }
    }
    Err(crate::tr!(
        "Couldn't find an unused destination for {} after 10,000 attempts.",
        name
    ))
}

/// What happened, for telling the user.
pub struct Done {
    /// Items whose name was taken in OneDrive, saved under a new name
    pub renamed: usize,
    /// Copied to another drive: the original folder, kept under this name
    pub kept_original: Option<PathBuf>,
    /// Why the desktop's folder setting couldn't be updated, if it couldn't
    pub desktop_setting: Option<String>,
}

/// Backs the folder up: moves (or copies) everything into OneDrive, links the old place to the
/// new one, and records it with the account.
pub fn start(acc: &AccountInfo, plan: &Plan) -> Result<Done, String> {
    let _busy = core::BusyMarker::try_new(&acc.confdir).map_err(|e| {
        crate::tr!(
            "Couldn't protect this account from another operation, so the folder wasn't backed up: {}",
            e
        )
    })?;
    if core::resync_running(&acc.confdir) {
        return Err(crate::tr!(
            "A one-time sync is running. Wait for it to finish before backing up this folder."
        ));
    }
    let was_active = acc
        .unit
        .as_deref()
        .is_some_and(|unit| core::unit_state(unit).active);
    if let Some(unit) = acc.unit.as_deref() {
        let (ok, err) = core::systemctl(&["stop", unit]);
        if !ok {
            return Err(crate::tr!(
                "Couldn't stop the sync engine, so the folder wasn't changed: {}",
                err.trim()
            ));
        }
    }

    let operation = start_files(acc, plan);
    let restarted = if was_active {
        acc.unit.as_deref().map(|unit| {
            let (ok, err) = core::systemctl(&["start", unit]);
            if ok {
                Ok(())
            } else {
                Err(err.trim().to_string())
            }
        })
    } else {
        None
    };
    match (operation, restarted) {
        (Ok(done), Some(Ok(()))) | (Ok(done), None) => Ok(done),
        (Err(e), Some(Ok(()))) | (Err(e), None) => Err(e),
        (Ok(_), Some(Err(restart))) => Err(crate::tr!(
            "The folder backup finished, but the sync engine couldn't be restarted: {}",
            restart
        )),
        (Err(operation), Some(Err(restart))) => Err(crate::tr!(
            "{}; the sync engine couldn't be restarted: {}",
            operation,
            restart
        )),
    }
}

fn start_files(acc: &AccountInfo, plan: &Plan) -> Result<Done, String> {
    if !acc.sync_dir.is_dir() {
        return Err(crate::tr!(
            "The OneDrive folder {} isn't available. Connect its drive and try again.",
            acc.sync_dir.display()
        ));
    }
    ensure_user_mount_available(&acc.sync_dir)?;
    let source_meta = fs::symlink_metadata(&plan.source)
        .map_err(|e| crate::tr!("Couldn't inspect {}: {}", plan.source.display(), e))?;
    if source_meta.file_type().is_symlink()
        || !source_meta.is_dir()
        || source_meta.dev() != plan.source_dev
        || source_meta.ino() != plan.source_ino
    {
        return Err(crate::tr!(
            "The source folder changed after the backup was reviewed. Review it again before continuing."
        ));
    }
    let sync_meta = fs::metadata(&acc.sync_dir)
        .map_err(|e| crate::tr!("Couldn't inspect {}: {}", acc.sync_dir.display(), e))?;
    if !sync_meta.is_dir() || sync_meta.dev() != plan.sync_dev {
        return Err(crate::tr!(
            "The OneDrive folder or its mounted drive changed after the backup was reviewed. Connect the right drive and review again."
        ));
    }
    let expected_target = acc.sync_dir.join(
        plan.source
            .file_name()
            .ok_or_else(|| crate::tr!("The source folder has no usable name."))?,
    );
    if expected_target != plan.target || core::paths_overlap(&plan.source, &acc.sync_dir) {
        return Err(crate::tr!(
            "The backup paths changed or overlap. Review the folder backup again."
        ));
    }
    match fs::symlink_metadata(&plan.target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(crate::tr!(
                "The OneDrive destination became a symbolic link after review. Resolve it and review the backup again."
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(crate::tr!(
                "The OneDrive destination became a file after review. Review the backup again."
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(crate::tr!(
                "Couldn't inspect {}: {}",
                plan.target.display(),
                e
            ));
        }
    }
    if device(&plan.target)? != plan.target_dev {
        return Err(crate::tr!(
            "The destination filesystem changed after the backup was reviewed. Review the backup again."
        ));
    }
    fs::create_dir_all(&plan.target)
        .map_err(|e| crate::tr!("Couldn't create {}: {}", plan.target.display(), e))?;
    if device(&plan.target)? != plan.target_dev {
        return Err(crate::tr!(
            "The destination filesystem changed while preparing the backup. No files were moved."
        ));
    }
    let host = hostname();
    let mut renamed = 0;
    let entries: Vec<_> = fs::read_dir(&plan.source)
        .map_err(|e| crate::tr!("Couldn't read {}: {}", plan.source.display(), e))?
        .collect::<Result<_, _>>()
        .map_err(|e| crate::tr!("Couldn't enumerate {}: {}", plan.source.display(), e))?;
    for e in entries {
        let name = e.file_name().to_string_lossy().to_string();
        if plan.same_drive {
            let dest = free_name(&plan.target, &name, &host).map_err(|e| {
                crate::tr!(
                    "Stopped at \"{}\": {}. Everything moved so far is in {}; the rest is still in {}.",
                    name,
                    e,
                    plan.target.display(),
                    plan.source.display()
                )
            })?;
            if dest
                .file_name()
                .map(|n| n.to_string_lossy() != name.as_str())
                == Some(true)
            {
                renamed += 1;
            }
            core::rename_noreplace(&e.path(), &dest).map_err(|err| {
                crate::tr!(
                    "Stopped at \"{}\": {}. Everything moved so far is in {}; the rest is still in {}.",
                    name,
                    err,
                    plan.target.display(),
                    plan.source.display()
                )
            })?;
        } else {
            let dest = copy_noreplace(&e.path(), &plan.target, &name, &host).map_err(|err| {
                crate::tr!(
                    "Stopped at \"{}\": {}. Your {} folder is still in {}; completed copies are in {}.",
                    name,
                    err,
                    plan.shown_label(),
                    plan.source.display(),
                    plan.target.display()
                )
            })?;
            if dest
                .file_name()
                .map(|n| n.to_string_lossy() != name.as_str())
                == Some(true)
            {
                renamed += 1;
            }
        }
    }
    // the old place: emptied (same drive) and removed, or kept under a new name (copied)
    let kept_original = if plan.same_drive {
        fs::remove_dir(&plan.source).map_err(|e| {
            crate::tr!(
                "Everything was moved, but {} couldn't be replaced: {}",
                plan.source.display(),
                e
            )
        })?;
        None
    } else {
        let parent = plan.source.parent().unwrap_or(Path::new("/"));
        let base = format!("{} (copied to OneDrive)", plan.label);
        let kept = free_name(parent, &base, &host)?;
        core::rename_noreplace(&plan.source, &kept).map_err(|e| {
            crate::tr!(
                "Everything was copied, but {} couldn't be renamed: {}",
                plan.source.display(),
                e
            )
        })?;
        Some(kept)
    };
    std::os::unix::fs::symlink(&plan.target, &plan.source).map_err(|e| {
        crate::tr!(
            "Your files are in {}, but the link at {} couldn't be made: {}",
            plan.target.display(),
            plan.source.display(),
            e
        )
    })?;
    // recorded before anything else can fail, so the app can always stop the backup again
    AppSettings::update(|s| {
        let p = s.prefs_mut(&acc.confdir);
        p.backups.retain(|b| b.key != plan.key);
        p.backups.push(Backup {
            key: plan.key.clone(),
            original: plan.source.clone(),
            target: plan.target.clone(),
        });
    })
    .map_err(|e| {
        crate::tr!(
            "Your files are in {}, but the backup couldn't be recorded: {}",
            plan.target.display(),
            e
        )
    })?;
    // apps that ask the desktop where the folder is (and sandboxed apps) get the real place;
    // the link at the old place works meanwhile, so a failure here is only a warning
    let desktop_setting = if is_custom(&plan.key) {
        None // not one of the desktop's own folders: nothing to tell it
    } else {
        set_xdg_dir(&plan.key, &plan.target).err()
    };
    Ok(Done {
        renamed,
        kept_original,
        desktop_setting,
    })
}

/// The account's OneDrive folder is at `new` now: the links at the old places of its backed-up
/// folders, the desktop's settings for them and what's noted go along. Gives the folders for which
/// that didn't work; those stay as they were.
pub fn follow(confdir: &Path, old: &Path, new: &Path) -> Vec<String> {
    let mut left = Vec::new();
    for b in AppSettings::load().prefs(confdir).backups {
        let Ok(inside) = b.target.strip_prefix(old) else {
            continue;
        };
        let target = new.join(inside);
        let done = relink(&b.original, &b.target, &target).and_then(|()| {
            AppSettings::update(|s| {
                for x in &mut s.prefs_mut(confdir).backups {
                    if x.key == b.key {
                        x.target.clone_from(&target);
                    }
                }
            })
            .map(|_| ())
            // (what's noted still says the old place: so does the link, or it could never be turned off)
            .inspect_err(|_| {
                let _ = repoint(&b.original, &b.target);
            })
        });
        // (only where it said the old place: anything else is someone's own choice)
        let told = done.is_err()
            || is_custom(&b.key)
            || xdg_dir(&b.key).is_none_or(|d| d != b.target)
            || set_xdg_dir(&b.key, &target).is_ok();
        if let Err(e) = &done {
            eprintln!("drivedeck: {}: {e}", b.original.display());
        }
        if done.is_err() || !told {
            left.push(b.original.display().to_string());
        }
    }
    left
}

/// Points our link at `link` from `old` to `new`, in one step. No link there: nothing to do.
fn relink(link: &Path, old: &Path, new: &Path) -> std::io::Result<()> {
    use std::io::{Error, ErrorKind};
    match fs::symlink_metadata(link) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
        // (a folder again, or a link to somewhere else: not ours any more)
        Ok(m) if !m.file_type().is_symlink() || fs::read_link(link)? != old => {
            return Err(Error::other("it isn't the link that was made there"));
        }
        Ok(_) => {}
    }
    if !new.is_dir() {
        return Err(ErrorKind::NotFound.into());
    }
    repoint(link, new)
}

fn repoint(link: &Path, new: &Path) -> std::io::Result<()> {
    let name = link.file_name().unwrap_or_default().to_string_lossy();
    let beside = link.with_file_name(format!(".{name}.drivedeck-{}", std::process::id()));
    std::os::unix::fs::symlink(new, &beside)?;
    fs::rename(&beside, link).inspect_err(|_| {
        let _ = fs::remove_file(&beside);
    })
}

/// Stops backing a folder up. Its files stay in OneDrive; the folder comes back empty at its
/// old place, and the desktop points there again.
pub fn stop(acc: &AccountInfo, key: &str) -> Result<Backup, String> {
    let s = AppSettings::load();
    let b = s
        .prefs(&acc.confdir)
        .backups
        .iter()
        .find(|b| b.key == key)
        .cloned()
        .ok_or_else(|| crate::tr!("That folder isn't being backed up."))?;
    match fs::symlink_metadata(&b.original) {
        Ok(m) if m.file_type().is_symlink() => {
            let link_target = fs::read_link(&b.original)
                .map_err(|e| crate::tr!("Couldn't inspect the link: {}", e))?;
            if link_target != b.target {
                return Err(crate::tr!(
                    "{} now points somewhere unexpected, so the backup record was kept. Resolve the link before stopping the backup.",
                    b.original.display()
                ));
            }
            fs::remove_file(&b.original)
                .map_err(|e| crate::tr!("Couldn't remove the link: {}", e))?;
            fs::create_dir_all(&b.original).map_err(|e| e.to_string())?;
        }
        // something else is there now: leave it be
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(&b.original).map_err(|e| e.to_string())?
        }
        Err(e) => {
            return Err(crate::tr!(
                "Couldn't inspect {}: {}",
                b.original.display(),
                e
            ));
        }
    }
    if !is_custom(&b.key) {
        set_xdg_dir(&b.key, &b.original)?;
    }
    AppSettings::update(|s| {
        s.prefs_mut(&acc.confdir).backups.retain(|x| x.key != key);
    })
    .map_err(|e| e.to_string())?;
    Ok(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_value_parses_home_and_escaped_paths() {
        let home = Path::new("/home/test");
        assert_eq!(
            parse_xdg_value("\"$HOME/My Docs\"", home),
            Some(home.join("My Docs"))
        );
        assert_eq!(
            parse_xdg_value("\"/tmp/a\\\"b\\\\c\"", home),
            Some(PathBuf::from("/tmp/a\"b\\c"))
        );
        assert_eq!(parse_xdg_value("\"$HOMEevil\"", home), None);
        assert_eq!(parse_xdg_value("\"$(touch /tmp/x)\"", home), None);
    }

    #[test]
    fn a_link_follows_the_folder_to_its_new_place() {
        use std::os::unix::fs::symlink;
        let d = std::env::temp_dir().join(format!("lodg-relink-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let (old, new, link) = (d.join("media/Docs"), d.join("run/Docs"), d.join("Docs"));
        fs::create_dir_all(&new).unwrap();
        symlink(&old, &link).unwrap();
        relink(&link, &old, &new).unwrap();
        assert_eq!(fs::read_link(&link).unwrap(), new);
        // someone's own link or folder, or nowhere to go: left as it is
        assert!(relink(&link, &old, &d.join("else")).is_err());
        assert!(relink(&link, &new, &d.join("gone")).is_err());
        assert_eq!(fs::read_link(&link).unwrap(), new);
        assert!(relink(&new, &old, &new).is_err() && new.is_dir());
        // none there: fine
        relink(&d.join("none"), &old, &new).unwrap();
        assert_eq!(
            fs::read_dir(&d).unwrap().count(),
            2,
            "nothing is left beside it"
        );
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn xdg_quoted_paths_escape_shell_expansions() {
        assert_eq!(
            escape_xdg_quoted("a$HOME`x`\\\""),
            "a\\$HOME\\`x\\`\\\\\\\""
        );
    }

    #[test]
    fn staged_copy_publishes_the_entry_at_its_final_name() {
        let dir = std::env::temp_dir().join(format!("lodg-copy-{}", std::process::id()));
        let source = dir.join("source");
        let target = dir.join("target");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(source.join("item.txt"), "contents").unwrap();
        let dest = copy_noreplace(&source.join("item.txt"), &target, "item.txt", "host").unwrap();
        assert_eq!(fs::read_to_string(dest).unwrap(), "contents");
        assert_eq!(fs::read_dir(&target).unwrap().count(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn measure_counts_but_does_not_follow_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!("lodg-measure-{}", std::process::id()));
        let source = dir.join("source");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("root.txt"), "ab").unwrap();
        fs::write(source.join("nested/item.txt"), "wxyz").unwrap();
        symlink("nested", source.join("shortcut")).unwrap();
        let link_bytes = fs::symlink_metadata(source.join("shortcut")).unwrap().len();

        assert_eq!(measure(&source).unwrap(), (3, 2 + 4 + link_bytes));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_list_rules() {
        let dir = std::env::temp_dir().join(format!("lodg-synclist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let acc = AccountInfo {
            name: "x".into(),
            confdir: dir.clone(),
            unit: None,
            managed: false,
            sync_dir: "/s".into(),
            drive_id: None,
            kind: "personal".into(),
            signed_in: true,
        };
        let excluded = |rules: &str| {
            fs::write(dir.join("sync_list"), rules).unwrap();
            excluded_by_sync_list(&acc, "Documents").unwrap()
        };
        // only exclusions: nothing syncs, as nothing is named
        assert!(excluded("!/Junk/*\n"));
        assert!(!excluded("") && !excluded("!/Junk/*\n/*\n"));
        // the whole folder, however it's written
        assert!(!excluded("/Documents\n"));
        assert!(!excluded("/Documents/*\n"));
        assert!(!excluded("Documents/**\n"));
        // only part of it syncs, or another folder
        assert!(excluded("/Documents/Work\n"));
        assert!(excluded("/Pictures\n"));
        // an exclusion of this folder wins, with or without inclusions; part of it is still allowed
        assert!(excluded("!/Documents/*\n"));
        assert!(excluded("/*\n!/Documents\n"));
        assert!(excluded("-Documents\n"));
        assert!(excluded("!/*\n"));
        assert!(!excluded("/*\n!/Documents/Old\n"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn candidates_are_plain_folders_in_home() {
        let home = std::env::temp_dir().join(format!("drivedeck-cand-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        for d in [
            "Projects",
            "games",
            ".config",
            "OneDrive/Inside",
            "Documents",
            "Done",
        ] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        fs::write(home.join("notes.txt"), "").unwrap();
        std::os::unix::fs::symlink(home.join("Projects"), home.join("LinkToProjects")).unwrap();
        let found = candidates(
            &home,
            &[home.join("Documents")],
            &[home.join("OneDrive")],
            &[home.join("Done")],
        );
        assert_eq!(found, [home.join("games"), home.join("Projects")]);
        // a OneDrive folder inside a home folder rules that folder out too
        let found = candidates(&home, &[], &[home.join("Projects/OneDrive")], &[]);
        assert!(!found.contains(&home.join("Projects")));
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn chosen_folders_that_are_refused() {
        // inside the home folder (the system-folder check refuses /tmp): the build's own target folder
        let base = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-custom-backup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        for d in [
            "home/.secret",
            "home/Stuff/Inner",
            "home/OneDrive",
            "home/Done",
            "conf",
        ] {
            fs::create_dir_all(base.join(d)).unwrap();
        }
        let acc = AccountInfo {
            name: "x".into(),
            confdir: base.join("conf"),
            unit: None,
            managed: false,
            sync_dir: base.join("home/OneDrive"),
            drive_id: None,
            kind: "personal".into(),
            signed_in: true,
        };
        let all = [acc.clone()];
        let mut settings = AppSettings::default();
        let refused = |settings: &AppSettings, p: &Path| plan_custom(&acc, &all, settings, p);
        assert!(
            refused(&settings, &base.join("home/.secret"))
                .unwrap_err()
                .contains("hidden")
        );
        fs::create_dir_all(base.join("home/.var/app/x/Stuff")).unwrap();
        let e = refused(&settings, &base.join("home/.var/app/x/Stuff")).unwrap_err();
        assert!(e.contains("hidden"), "{e}");
        assert!(refused(&settings, Path::new("relative/Stuff")).is_err());
        assert!(refused(&settings, &base.join("home/Stuff/../Stuff")).is_err());
        assert!(
            refused(&settings, &base.join("home/Missing"))
                .unwrap_err()
                .contains("doesn't exist")
        );
        let e = refused(&settings, &base.join("home/OneDrive")).unwrap_err();
        assert!(e.contains("overlaps"), "{e}");
        // near a folder that is already backed up
        settings.prefs_mut(&acc.confdir).backups.push(Backup {
            key: custom_key(&base.join("home/Stuff/Inner")),
            original: base.join("home/Stuff/Inner"),
            target: base.join("home/OneDrive/Inner"),
        });
        let e = refused(&settings, &base.join("home/Stuff")).unwrap_err();
        assert!(e.contains("already backed up"), "{e}");
        // a name OneDrive refuses, or one the account's "Never sync folders named" leaves out
        fs::create_dir_all(base.join("home/Trailing.")).unwrap();
        let e = refused(&settings, &base.join("home/Trailing.")).unwrap_err();
        assert!(e.contains("doesn't allow this name"), "{e}");
        fs::write(base.join("conf/config"), "skip_dir = \"Stuff\"\n").unwrap();
        let e = refused(&AppSettings::default(), &base.join("home/Stuff")).unwrap_err();
        assert!(e.contains("Never sync folders named"), "{e}");
        fs::remove_file(base.join("conf/config")).unwrap();
        // two folders of the same name: the second can't share the first one's OneDrive folder
        fs::create_dir_all(base.join("home/Other/Stuff")).unwrap();
        let mut taken = AppSettings::default();
        taken.prefs_mut(&acc.confdir).backups.push(Backup {
            key: custom_key(&base.join("home/Stuff")),
            original: base.join("home/Stuff"),
            target: base.join("home/OneDrive/Stuff"),
        });
        let e = refused(&taken, &base.join("home/Other/Stuff")).unwrap_err();
        assert!(e.contains("is already where"), "{e}");
        // the home folder itself, chosen: said in words that fit a chosen folder
        let e = plan_source(
            &acc,
            &all,
            &AppSettings::default(),
            &custom_key(&core::home()),
            "x",
            core::home(),
        )
        .unwrap_err();
        assert!(e.contains("holds your whole home folder"), "{e}");
        // a plain folder is planned under its own key and name
        let p = refused(&AppSettings::default(), &base.join("home/Stuff")).unwrap();
        assert_eq!(p.key, custom_key(&base.join("home/Stuff")));
        assert_eq!(p.label, "Stuff");
        assert_eq!(p.shown_label(), "Stuff");
        assert_eq!(p.target, base.join("home/OneDrive/Stuff"));
        assert!(p.same_drive);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn custom_keys() {
        let k = custom_key(Path::new("/home/a/Stuff"));
        assert_eq!(k, "folder:/home/a/Stuff");
        assert!(is_custom(&k));
        assert!(FOLDERS.iter().all(|f| !is_custom(f.key)));
    }

    #[test]
    fn free_names() {
        let dir = std::env::temp_dir().join(format!("lodg-backup-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(free_name(&dir, "a.txt", "pc").unwrap(), dir.join("a.txt"));
        fs::write(dir.join("a.txt"), "").unwrap();
        assert_eq!(
            free_name(&dir, "a.txt", "pc").unwrap(),
            dir.join("a (from pc).txt")
        );
        fs::write(dir.join("a (from pc).txt"), "").unwrap();
        assert_eq!(
            free_name(&dir, "a.txt", "pc").unwrap(),
            dir.join("a (from pc 2).txt")
        );
        fs::create_dir_all(dir.join("Notes")).unwrap();
        assert_eq!(
            free_name(&dir, "Notes", "pc").unwrap(),
            dir.join("Notes (from pc)")
        );
        assert_eq!(
            free_name(&dir, ".bashrc", "pc").unwrap(),
            dir.join(".bashrc")
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod reader6 {
    use super::*;

    /// "documents" is ticked, which on a Nextcloud isn't "Documents": that one doesn't sync, so backing it up there backs nothing up.
    #[test]
    fn another_folder_that_differs_in_capitals_isnt_the_one_that_syncs() {
        let confdir =
            drivedeck_core::nextcloud::dir().join(format!("reader6-{}", std::process::id()));
        fs::create_dir_all(&confdir).unwrap();
        core::write_sync_list(&confdir, &["/documents".into()]).unwrap();
        let acc = AccountInfo {
            name: "Nextcloud".into(),
            sync_dir: "/tmp/none".into(),
            confdir: confdir.clone(),
            unit: None,
            managed: true,
            signed_in: true,
            drive_id: None,
            kind: "nextcloud".into(),
        };
        let left_out = excluded_by_sync_list(&acc, "Documents").unwrap();
        let engine = drivedeck_sync::scope::Scope::load(&confdir)
            .unwrap()
            .folder("Documents");
        let _ = fs::remove_dir_all(&confdir);
        println!("the app says it's left out: {left_out}; the sync program: {engine:?}");
        assert!(acc.is_nextcloud());
        assert_eq!(left_out, engine == drivedeck_sync::scope::In::No);
    }
}
