//! The parts of DriveDeck's core that DriveDeck Photos uses too: the app's folders, the OneDrive
//! client's config file (ClientConfig) and its sync_list, and safe file writes. DriveDeck re-exports
//! all of it from its own `core` module, so nothing there changed.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const APP_ID: &str = "drivedeck";
pub const APP_NAME: &str = "DriveDeck for OneDrive";

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
}

pub fn config_home() -> PathBuf {
    std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".config"))
}

pub fn data_home() -> PathBuf {
    std::env::var("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".local/share"))
}

/// Every program an AppImage starts inherits its `APPIMAGE` and `APPDIR`. One that isn't inside that
/// AppImage must not take them for its own: it would update, or remove, the other app's file.
///
/// # Safety
/// Changes the environment: only at the start of `main`, before there's another thread.
pub unsafe fn forget_other_appimage() {
    let dir = std::env::var_os("APPDIR").map(PathBuf::from);
    let me = std::env::current_exe().ok();
    if !is_inside(me.as_deref(), dir.as_deref()) {
        // SAFETY: the caller's promise
        unsafe {
            std::env::remove_var("APPIMAGE");
            std::env::remove_var("APPDIR");
        }
    }
}

fn is_inside(program: Option<&Path>, dir: Option<&Path>) -> bool {
    let (Some(p), Some(d)) = (program, dir) else {
        return false;
    };
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    !d.as_os_str().is_empty() && real(p).starts_with(real(d))
}

pub fn cache_home() -> PathBuf {
    std::env::var("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| home().join(".cache"))
}

pub fn app_dir() -> PathBuf {
    config_home().join(APP_ID)
}

/// Renames `from` to `to` only if nothing is at `to` (fails with AlreadyExists otherwise), so a
/// file that appears after a name was checked is never replaced.
pub fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    };
    let (from, to) = (c(from)?, c(to)?);
    // SAFETY: both paths are NUL-terminated and live for the call
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

pub fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let base = path.file_name().unwrap_or_default().to_string_lossy();
    // Keep the temporary component bounded so candidate never exceeds NAME_MAX (255 bytes).
    let short_base = if base.len() > 128 {
        let mut end = 128;
        while !base.is_char_boundary(end) {
            end -= 1;
        }
        &base[..end]
    } else {
        &base
    };
    let mode = fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.file_type().is_file())
        .map(|m| {
            use std::os::unix::fs::PermissionsExt;
            m.permissions().mode()
        });
    let mut created = None;
    for _ in 0..32 {
        let n = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!("{short_base}.tmp-{}-{n}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => {
                if let Some(mode) = mode {
                    use std::os::unix::fs::PermissionsExt;
                    f.set_permissions(fs::Permissions::from_mode(mode))?;
                }
                created = Some((candidate, f));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    let (tmp, mut f) = created.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "couldn't allocate a unique temporary file after 32 attempts",
        )
    })?;
    let written = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Creates a directory readable only by the user (config dirs hold sign-in tokens).
pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

// ---------------------------------------------------------------- client config file

/// The client's `config` file, edited line by line so comments and unknown keys survive.
pub struct ClientConfig {
    pub path: PathBuf,
    lines: Vec<String>,
    /// False when the file exists but isn't UTF-8 text: we then show what we can but never
    /// write it, since saving our partial view would throw the rest of it away.
    writable: bool,
    load_error: Option<String>,
}

/// An error for a file the app can't safely rewrite because it isn't UTF-8 text.
fn not_text_error(p: &Path) -> std::io::Error {
    std::io::Error::other(crate::tr!(
        "{} isn't plain UTF-8 text, so it wasn't changed. Edit it by hand, or save it as UTF-8 and try again.",
        p.display()
    ))
}

/// Whether a file exists but can't be read as UTF-8 text.
impl ClientConfig {
    pub fn load(confdir: &Path) -> Self {
        let path = confdir.join("config");
        let (lines, writable, load_error) = match fs::read(&path) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(s) => (s.lines().map(String::from).collect(), true, None),
                Err(e) => (
                    String::from_utf8_lossy(e.as_bytes())
                        .lines()
                        .map(String::from)
                        .collect(),
                    false,
                    Some(not_text_error(&path).to_string()),
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), true, None),
            Err(e) => (
                Vec::new(),
                false,
                Some(crate::tr!("Couldn't read {}: {}", path.display(), e)),
            ),
        };
        ClientConfig {
            path,
            lines,
            writable,
            load_error,
        }
    }

    fn key_of(line: &str) -> Option<&str> {
        let l = line.trim();
        if l.starts_with('#') {
            return None;
        }
        Some(l.split_once('=')?.0.trim())
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.lines
            .iter()
            .rev()
            .find(|l| Self::key_of(l) == Some(key))
            .map(|l| {
                let v = l.split_once('=').unwrap().1.trim();
                v.strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(v)
                    .to_string()
            })
    }

    /// Every value of a key that may be given more than once (`skip_dir`), joined with `|` as
    /// the client joins them; None if it isn't set.
    pub fn get_joined(&self, key: &str) -> Option<String> {
        let all: Vec<String> = self
            .lines
            .iter()
            .filter(|l| Self::key_of(l) == Some(key))
            .map(|l| {
                let v = l.split_once('=').unwrap().1.trim();
                v.strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(v)
                    .to_string()
            })
            .filter(|v| !v.is_empty())
            .collect();
        (!all.is_empty()).then(|| all.join("|"))
    }

    pub fn get_bool(&self, key: &str) -> bool {
        self.get(key)
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    }

    /// Sets (or with `None` removes) a key.
    pub fn set(&mut self, key: &str, value: Option<&str>) {
        let pos = self.lines.iter().position(|l| Self::key_of(l) == Some(key));
        self.lines.retain(|l| Self::key_of(l) != Some(key));
        if let Some(v) = value {
            let value = v
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>();
            let line = format!("{key} = \"{}\"", value.replace('"', "\\\""));
            let at = pos.unwrap_or(self.lines.len()).min(self.lines.len());
            self.lines.insert(at, line);
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        if !self.writable {
            return Err(std::io::Error::other(
                self.load_error
                    .clone()
                    .unwrap_or_else(|| not_text_error(&self.path).to_string()),
            ));
        }
        if let Some(d) = self.path.parent().filter(|d| !d.exists()) {
            create_private_dir(d)?;
        }
        let mut s = self.lines.join("\n");
        s.push('\n');
        atomic_write(&self.path, s.as_bytes())
    }

    pub fn sync_dir(&self) -> PathBuf {
        let raw = self.get("sync_dir").unwrap_or_else(|| "~/OneDrive".into());
        expand_tilde(&raw)
    }
}

pub fn expand_tilde(p: &str) -> PathBuf {
    if let Some(rest) = p.strip_prefix("~/") {
        home().join(rest)
    } else if p == "~" {
        home()
    } else {
        PathBuf::from(p)
    }
}

/// The selective-sync list. Empty means "sync everything".
pub fn read_sync_list(confdir: &Path) -> std::io::Result<Vec<String>> {
    let path = confdir.join("sync_list");
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        // (a name may end in one of the other kinds of space)
        .map(|l| l.trim_matches([' ', '\t', '\r']))
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect())
}

pub fn write_sync_list(confdir: &Path, entries: &[String]) -> std::io::Result<()> {
    let p = confdir.join("sync_list");
    let existing = match fs::read(&p) {
        Ok(bytes) => Some(String::from_utf8(bytes).map_err(|_| not_text_error(&p))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    if entries.is_empty() {
        if let Some(text) = existing {
            // keep any rules the user wrote by hand, which syncing everything can't honour. Folders the Folders tab left
            // out are kept aside too: a hand-added "!/Private" in a file this app wrote looks just the same, and a copy
            // too many costs nothing (review: telling them apart by the file's first line lost such a rule).
            let own_rules = text
                .lines()
                .map(str::trim)
                .any(|l| !l.is_empty() && !l.starts_with('#') && sync_list_folder(l).is_none());
            if own_rules {
                fs::copy(&p, confdir.join("sync_list.saved"))?;
            }
            fs::remove_file(p)?;
        }
        return Ok(());
    }
    let mut s =
        format!("# Written by {APP_NAME}. One folder per line; '/' is the top of your OneDrive.\n");
    for e in entries {
        s.push_str(e);
        s.push('\n');
    }
    atomic_write(&p, s.as_bytes())
}

/// A folder's path as it's written in a sync_list: a * or ? that's really in its name (which only a Nextcloud allows) isn't
/// one that stands for others, and a space at its end isn't lost with the line's.
pub fn as_rule(path: &str) -> String {
    let (path, end) = match path.strip_suffix(' ') {
        Some(p) => (p, "\\s"),
        None => (path, ""),
    };
    let mut out = path.replace('*', "\\*").replace('?', "\\?");
    out.push_str(end);
    out
}

/// The other way round.
fn from_rule(rule: &str) -> String {
    let r = rule.replace("\\*", "*").replace("\\?", "?");
    r.replace("\\s", " ")
}

/// Without what's marked as really being in a name: what's left of * and ? stands for others.
pub fn patterns_of(rule: &str) -> String {
    rule.replace("\\*", "").replace("\\?", "")
}

/// Turns a sync_list line into the folder path it selects ("/A/B"), if it is a plain folder rule.
pub fn sync_list_folder(rule: &str) -> Option<String> {
    if rule.starts_with('!') || rule.starts_with('-') {
        return None;
    }
    let r = from_rule(rule.trim_end_matches("/*").trim_end_matches('/'));
    let r = if r.starts_with('/') {
        r.to_string()
    } else {
        format!("/{r}")
    };
    (r.len() > 1).then_some(r)
}

/// Turns a sync_list exclusion ("!/A/B", "!/A/B/*", "-/A/B/") into the folder it leaves out ("/A/B"), if it is a plain
/// folder path from the top of the drive. A pattern ("!*.tmp", "!Junk", "!/A/*/Old") stays the user's own rule.
pub fn sync_list_exclusion(rule: &str) -> Option<String> {
    let rest = rule.strip_prefix('!').or_else(|| rule.strip_prefix('-'))?;
    if !rest.starts_with('/') {
        return None;
    }
    let r = rest.trim_end_matches("/*").trim_end_matches('/');
    if patterns_of(r).contains(['*', '?']) {
        return None;
    }
    (r.len() > 1).then(|| from_rule(r))
}

/// A sync_list rule that lets in all there is.
pub fn is_everything(rule: &str) -> bool {
    ["/*", "/**", "*", "**", "/"].contains(&rule)
}

/// Whether a folder ("/A/B") syncs with these sync_list rules. None: rules other than plain folders might decide.
pub fn folder_syncs(rules: &[String], path: &str) -> Option<bool> {
    let within = |f: &str| path == f || path.strip_prefix(f).is_some_and(|r| r.starts_with('/'));
    let (mut anywhere, mut ticked) = (false, false);
    for r in rules {
        if let Some(out) = sync_list_exclusion(r) {
            if within(&out) {
                // (after one that lets it in: that one is found first)
                return (!ticked && !anywhere).then_some(false);
            }
            continue;
        }
        if is_everything(r) {
            ticked = true;
            continue;
        }
        // (files by their ending: nothing about folders)
        let ending = r
            .strip_prefix(['!', '-'])
            .and_then(|r| r.strip_prefix("*."));
        if ending.is_some_and(|e| !e.contains(['/', '*', '?', '['])) {
            continue;
        }
        match sync_list_folder(r) {
            Some(f) if !patterns_of(r.trim_end_matches("/*")).contains(['*', '?']) => {
                // (without a slash it's a name that counts anywhere, also as a part of another one)
                ticked |= within(&f);
                anywhere |= !r.starts_with('/') && !within(&f);
            }
            _ => return None,
        }
    }
    // (a list that only leaves things out syncs nothing: the client wants what syncs to be named)
    match ticked || rules.is_empty() {
        true => Some(true),
        false => (!anywhere).then_some(false),
    }
}

/// Decodes `%XX` escapes; anything that isn't a valid escape is kept as it is.
pub fn percent_decode(s: &str) -> Vec<u8> {
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(&h), Some(&l)) = (b.get(i + 1), b.get(i + 2))
            && let (Some(h), Some(l)) = (hex(h), hex(l))
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_syncs_as_its_rules_say() {
        let syncs = |r: &[&str], p: &str| {
            folder_syncs(&r.iter().map(|r| r.to_string()).collect::<Vec<_>>(), p)
        };
        assert_eq!(syncs(&[], "/A"), Some(true));
        assert_eq!(syncs(&["!*.tmp", "/A"], "/A/B"), Some(true));
        assert_eq!(syncs(&["/A"], "/AB"), Some(false));
        assert_eq!(syncs(&["/A/B"], "/A"), Some(false));
        assert_eq!(syncs(&["!/A/B/*", "/A"], "/A/B/C"), Some(false));
        assert_eq!(syncs(&["!/A/B/*"], "/C"), Some(false));
        assert_eq!(syncs(&["!*.tmp"], "/C"), Some(false));
        assert_eq!(syncs(&["/A", "!/A/B/*"], "/A/B/C"), None);
        assert_eq!(syncs(&["Photos"], "/Photos/Trip"), Some(true));
        assert_eq!(syncs(&["Photos"], "/Family/Photos"), None);
        assert_eq!(syncs(&["Photos", "/A"], "/A"), Some(true));
        assert_eq!(syncs(&["!Junk", "/A"], "/A/B"), None);
        assert_eq!(syncs(&["/A/*/C"], "/A/B/C"), None);
        assert_eq!(syncs(&["!/Junk/*", "/*"], "/Pictures/Trip"), Some(true));
        assert_eq!(syncs(&["!/Junk/*", "/*"], "/Junk/Old"), Some(false));
    }

    #[test]
    fn another_apps_appimage_isnt_ours() {
        let p = |s: &'static str| Some(Path::new(s));
        assert!(is_inside(p("/tmp/.mount_a/usr/bin/x"), p("/tmp/.mount_a")));
        assert!(!is_inside(
            p("/tmp/.mount_ab/usr/bin/x"),
            p("/tmp/.mount_a")
        ));
        assert!(!is_inside(p("/usr/bin/x"), p("/tmp/.mount_a")));
        assert!(!is_inside(p("/usr/bin/x"), None));
        assert!(!is_inside(p("/usr/bin/x"), p("")));
    }
}

#[cfg(test)]
mod reader8 {
    use super::*;

    /// Names on a Nextcloud can end in a wide space (as Japanese keyboards type it) or a no-break space (as Macs do).
    #[test]
    fn a_folder_that_ends_in_another_kind_of_space_is_ticked_too() {
        let dir = std::env::temp_dir().join(format!("reader8-list-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let all = ["/\u{5199}\u{771f}\u{3000}", "/Docs\u{a0}", "/Docs "];
        let rules: Vec<String> = all.iter().map(|p| as_rule(p)).collect();
        write_sync_list(&dir, &rules).unwrap();
        let read = read_sync_list(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        println!("{read:?}");
        let folders: Vec<_> = read.iter().filter_map(|r| sync_list_folder(r)).collect();
        assert_eq!(folders, all);
    }
}
