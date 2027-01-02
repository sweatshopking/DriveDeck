//! Checks on an account's own folder that the client doesn't make: Git repositories inside it,
//! and a folder on a Windows (NTFS) drive that Windows' OneDrive app may also be syncing.
//! Read only; each finding is a short note for the account page.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Folders looked at before giving up on finding repositories (a big tree stays quick)
const MAX_DIRS: usize = 20_000;

pub fn notes(sync_dir: &Path, skip_dirs: &str, skip_dotfiles: bool) -> Vec<String> {
    notes_named(sync_dir, skip_dirs, skip_dotfiles, true)
}

/// As `notes`; `names` false leaves the folders' names out (for a problem report)
pub fn notes_named(
    sync_dir: &Path,
    skip_dirs: &str,
    skip_dotfiles: bool,
    names: bool,
) -> Vec<String> {
    let mut notes = Vec::new();
    if let Some(note) = windows_drive_note(sync_dir) {
        notes.push(note);
    }
    if !skip_dotfiles && !skips_git(skip_dirs) {
        let found = git_repos(sync_dir, 3);
        if !found.is_empty() {
            let names_list: Vec<String> = found
                .iter()
                .map(|p| {
                    let rel = p.strip_prefix(sync_dir).unwrap_or(p).display().to_string();
                    if rel.is_empty() {
                        crate::tr!("the top folder")
                    } else {
                        rel
                    }
                })
                .collect();
            let which = if names {
                names_list.join(", ")
            } else {
                match found.len() {
                    n if n >= 3 => crate::tr!("{} or more", n),
                    n => n.to_string(),
                }
            };
            notes.push(crate::tr!(
                "There are Git repositories in this folder ({}). Syncing their .git folders can damage them, because the files arrive one at a time and out of order. Skip .git folders in Options, or keep repositories outside OneDrive.",
                which
            ));
        }
    }
    notes
}

/// Whether the client's skip_dir (`|`-separated names or paths) already leaves out .git
fn skips_git(skip_dirs: &str) -> bool {
    skip_dirs
        .split('|')
        .map(|s| s.trim().trim_start_matches("./").trim_end_matches('/'))
        .any(|s| s == ".git" || s.ends_with("/.git"))
}

/// Up to `max` folders under `root` (itself included) that are Git working copies: they hold a
/// `.git` folder, or a `.git` file (worktrees, submodules). Doesn't follow symbolic links or
/// look inside a repository once found.
fn git_repos(root: &Path, max: usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut todo = vec![root.to_path_buf()];
    let mut seen = 0;
    while let Some(dir) = todo.pop() {
        seen += 1;
        if seen > MAX_DIRS || found.len() >= max {
            break;
        }
        if dir.join(".git").symlink_metadata().is_ok() {
            found.push(dir);
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(e.path());
            }
        }
    }
    found.sort();
    found
}

/// How many links are in `root`, which a Nextcloud's sync leaves alone: None when there are none. In a very big folder
/// not all of it is looked through, so it can be more.
fn links(root: &Path, scope: &drivedeck_sync::scope::Scope) -> Option<usize> {
    let syncs = |dir: &Path| {
        let rel = dir.strip_prefix(root).unwrap_or(dir).to_string_lossy();
        scope.folder(&rel) != drivedeck_sync::scope::In::No
    };
    let (mut todo, mut seen, mut count) = (vec![root.to_path_buf()], 0, 0);
    while let Some(dir) = todo.pop().filter(|_| seen < MAX_DIRS) {
        seen += 1;
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.extend(Some(e.path()).filter(|p| syncs(p))),
                Ok(t) if t.is_symlink() => count += 1,
                _ => {}
            }
        }
    }
    (count > 0).then_some(count)
}

/// What a Nextcloud's own sync leaves alone, in a line.
pub fn links_note(sync_dir: &Path, confdir: &Path) -> Option<String> {
    let scope = drivedeck_sync::scope::Scope::load(confdir).ok()?;
    links(sync_dir, &scope).map(|n| {
        crate::tr!(
            "There's 1 link (a shortcut to something elsewhere) in this folder. Links don't sync, so what it leads to isn't in your Nextcloud."
                | "There are {n} links (shortcuts to something elsewhere) in this folder. Links don't sync, so what they lead to isn't in your Nextcloud." % n
        )
    })
}

/// Kernel and FUSE names of NTFS mounts (ntfs-3g shows as fuseblk)
fn is_windows_fs(fstype: &str) -> bool {
    matches!(fstype, "ntfs" | "ntfs3" | "fuseblk")
}

fn windows_drive_note(sync_dir: &Path) -> Option<String> {
    let out = Command::new("findmnt")
        .args(["-n", "-o", "FSTYPE", "--target"])
        .arg(sync_dir)
        .output()
        .ok()?;
    let fstype = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !is_windows_fs(&fstype) {
        return None;
    }
    Some(if windows_onedrive_folder(sync_dir) {
        crate::tr!(
            "This folder is on a Windows drive, and Windows' OneDrive app uses it too. Files that Windows keeps online-only can't be opened from Linux, and the two apps can undo each other's changes. A separate folder for Linux is safer."
        )
    } else {
        crate::tr!(
            "This folder is on a Windows (NTFS) drive. If Windows' OneDrive app also syncs it, files that Windows keeps online-only can't be opened from Linux, and the two apps can undo each other's changes. A separate folder for Linux is safer."
        )
    })
}

/// Signs Windows' OneDrive app leaves in the top of its folder: its hidden marker file, or a
/// desktop.ini that names OneDrive (Windows writes it in UTF-16, so both encodings are checked).
fn windows_onedrive_folder(dir: &Path) -> bool {
    if dir.join(".849C9593-D756-4E56-8D6E-42412F2A707B").exists() {
        return true;
    }
    let Ok(bytes) = std::fs::read(dir.join("desktop.ini")) else {
        return false;
    };
    let utf16: Vec<u8> = "OneDrive".bytes().flat_map(|b| [b, 0]).collect();
    bytes.windows(8).any(|w| w == b"OneDrive") || bytes.windows(16).any(|w| w == utf16)
}

/// Where safety copies of `sync_dir` go: beside it (reflinks only work within one drive), in
/// a hidden folder, never inside it (that would sync)
fn safety_dir(sync_dir: &Path) -> Option<PathBuf> {
    Some(sync_dir.parent()?.join(".drivedeck-safety"))
}

/// Safety copies of one folder kept at a time; older ones are removed when a new one is made
const SAFETY_KEEP: usize = 2;

/// Before a full resync: a copy of `sync_dir` made with reflinks (btrfs, XFS), which share the
/// files' data with the originals, so it's quick and takes no space until files change. Ok(None)
/// when that can't be done here at all (nothing is copied the slow way), and what went wrong when
/// it can, but there's no whole copy. `others` are the other accounts' folders: a copy is never
/// put inside one of them.
pub fn safety_copy(sync_dir: &Path, others: &[PathBuf]) -> Result<Option<PathBuf>, String> {
    // (of a folder that's a link only the link would be copied)
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let sync_dir = &real(sync_dir);
    let Some(base) = safety_dir(sync_dir) else {
        return Ok(None);
    };
    if others.iter().any(|o| base.starts_with(real(o))) || !sync_dir.is_dir() {
        return Ok(None);
    }
    let name = sync_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "OneDrive".into());
    if let Err(e) = std::fs::create_dir_all(&base) {
        use std::io::ErrorKind::{PermissionDenied, ReadOnlyFilesystem};
        // (the folder is a whole drive, say: there's no place beside it)
        if matches!(e.kind(), PermissionDenied | ReadOnlyFilesystem) {
            return Ok(None);
        }
        return Err(crate::tr!("Couldn't make {}: {}", base.display(), e));
    }
    let stamp = chrono::Local::now().format("%Y-%m-%d %H.%M.%S");
    let dest = base.join(format!("{name} {stamp}"));
    // (only a whole copy gets the name of one)
    let part = base.join(format!("{name} {stamp} (unfinished)"));
    let copied = Command::new("cp")
        .env("LC_ALL", "C")
        .args(["-a", "--reflink=always", "-T", "--"])
        .arg(sync_dir)
        .arg(&part)
        .stdout(std::process::Stdio::null())
        .output();
    let wrong = match &copied {
        Ok(o) if o.status.success() => std::fs::rename(&part, &dest).err().map(|e| e.to_string()),
        Ok(o) => gone_wrong(&String::from_utf8_lossy(&o.stderr)).map(String::from),
        Err(e) => Some(format!("cp: {e}")),
    };
    if wrong.is_some() || !copied.is_ok_and(|o| o.status.success()) {
        // leave nothing half-made behind
        remove_copy(&part);
        let _ = std::fs::remove_dir(&base);
        return wrong.map_or(Ok(None), Err);
    }
    prune_safety_copies(&base, &name, &dest);
    Ok(Some(dest))
}

/// What `cp` couldn't do, if it's more than that files can't be shared here: a drive without reflinks,
/// another drive mounted in the folder, or files kept out of it (No_COW). None: only that.
fn gone_wrong(said: &str) -> Option<&str> {
    const NOT_HERE: [&str; 4] = [
        ": Operation not supported",
        ": Invalid cross-device link",
        ": Invalid argument",
        ": Inappropriate ioctl for device",
    ];
    let not_here = |l: &str| {
        l.starts_with("cp: failed to clone ") && NOT_HERE.iter().any(|why| l.ends_with(why))
    };
    let mut lines = said.lines().filter(|l| !l.is_empty()).peekable();
    if lines.peek().is_none() {
        return Some("cp");
    }
    lines.find(|l| !not_here(l))
}

/// Removes a safety copy, also one with folders that may not be written to.
fn remove_copy(copy: &Path) {
    if std::fs::remove_dir_all(copy).is_err() && copy.exists() {
        let _ = Command::new("chmod")
            .args(["-R", "u+rwX", "--"])
            .arg(copy)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let _ = std::fs::remove_dir_all(copy);
    }
}

/// Keeps SAFETY_KEEP copies of `name`: the one just made, and the newest others (their names sort by date)
fn prune_safety_copies(base: &Path, name: &str, made: &Path) {
    let prefix = format!("{name} ");
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let mut copies: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.strip_prefix(&prefix).is_some_and(is_stamp) && e.file_type().is_ok_and(|t| t.is_dir())
        })
        .map(|e| e.path())
        // (the clock may have gone back: by its name the new one could be the oldest)
        .filter(|p| p != made)
        .collect();
    copies.sort();
    let old = copies.len().saturating_sub(SAFETY_KEEP - 1);
    for p in &copies[..old] {
        remove_copy(p);
    }
}

/// "2026-10-30 14.05.09"
fn is_stamp(s: &str) -> bool {
    chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H.%M.%S").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dd-fc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn finds_repositories_but_not_inside_them() {
        let d = tmp("git");
        std::fs::create_dir_all(d.join("Projects/app/.git/objects")).unwrap();
        std::fs::create_dir_all(d.join("Projects/app/vendor/lib/.git")).unwrap();
        std::fs::create_dir_all(d.join("Projects/wt")).unwrap();
        std::fs::write(d.join("Projects/wt/.git"), "gitdir: /elsewhere").unwrap();
        std::fs::create_dir_all(d.join("Documents")).unwrap();
        let found = git_repos(&d, 10);
        assert_eq!(found, vec![d.join("Projects/app"), d.join("Projects/wt")]);
        let n = notes(&d, "", false);
        assert!(
            n.iter().any(|t| t.contains("Projects/app, Projects/wt")),
            "{n:?}"
        );
        // skipped already: nothing to say
        assert!(notes(&d, "node_modules|.git", false).is_empty());
        assert!(notes(&d, "", true).is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reads_skip_dir_the_way_the_client_writes_it() {
        assert!(skips_git(".git"));
        assert!(skips_git("node_modules | .git"));
        assert!(skips_git("Projects/.git/"));
        assert!(!skips_git(".github|git"));
        assert!(!skips_git(""));
    }

    #[test]
    fn knows_windows_onedrive_folders() {
        let d = tmp("win");
        assert!(!windows_onedrive_folder(&d));
        let ini: Vec<u8> =
            "[.ShellClassInfo]\r\nIconResource=C:\\Program Files\\Microsoft OneDrive\\OneDrive.exe"
                .encode_utf16()
                .flat_map(|u| u.to_le_bytes())
                .collect();
        std::fs::write(d.join("desktop.ini"), ini).unwrap();
        assert!(windows_onedrive_folder(&d));
        assert!(is_windows_fs("ntfs3") && is_windows_fs("fuseblk") && !is_windows_fs("btrfs"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn safety_copies_are_pruned_to_the_newest_two_of_ours() {
        let d = tmp("safety");
        for n in [
            "OneDrive 2026-10-01 10.00.00",
            "OneDrive 2026-10-02 10.00.00",
            "OneDrive 2026-10-03 10.00.00",
            "OneDrive my own folder",
            "Work 2026-09-01 10.00.00",
        ] {
            std::fs::create_dir_all(d.join(n)).unwrap();
        }
        prune_safety_copies(&d, "OneDrive", &d.join("OneDrive 2026-10-03 10.00.00"));
        let mut left: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "OneDrive 2026-10-02 10.00.00",
                "OneDrive 2026-10-03 10.00.00",
                "OneDrive my own folder",
                "Work 2026-09-01 10.00.00"
            ]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_safety_copy_is_never_made_inside_another_account() {
        let d = tmp("nested");
        std::fs::create_dir_all(d.join("Work/Personal")).unwrap();
        assert_eq!(
            safety_copy(&d.join("Work/Personal"), &[d.join("Work")]),
            Ok(None)
        );
        assert!(!d.join("Work/.drivedeck-safety").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// "~/OneDrive" is a link to another drive: a copy of the link is no copy.
    #[test]
    fn a_safety_copy_of_a_link_has_the_files() {
        let d = tmp("safety-link");
        std::fs::create_dir_all(d.join("drive/Files")).unwrap();
        std::fs::write(d.join("drive/Files/a.txt"), "a").unwrap();
        std::os::unix::fs::symlink(d.join("drive/Files"), d.join("OneDrive")).unwrap();
        // (a drive that can't do it says so)
        if let Some(copy) = safety_copy(&d.join("OneDrive"), &[]).unwrap() {
            std::fs::write(d.join("drive/Files/a.txt"), "b").unwrap();
            assert_eq!(std::fs::read_to_string(copy.join("a.txt")).unwrap(), "a");
        }
        let inside = [d.join("OneDrive"), d.join("drive")];
        assert_eq!(safety_copy(&inside[0], &inside[1..]), Ok(None));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// One file that can't be read, and there is no copy: that's told, and not taken for a drive that can't do it.
    #[test]
    fn a_safety_copy_that_went_wrong_is_told() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmp("safety-wrong");
        std::fs::create_dir_all(d.join("Files")).unwrap();
        std::fs::write(d.join("Files/a.txt"), "a").unwrap();
        // (a drive that can't do it at all: nothing to see here)
        let able = safety_copy(&d.join("Files"), &[]).unwrap().is_some();
        let _ = std::fs::remove_dir_all(d.join(".drivedeck-safety"));
        let locked = d.join("Files/locked.txt");
        std::fs::write(&locked, "b").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // (an administrator can read it all the same)
        if able && std::fs::read(&locked).is_err() {
            let why = safety_copy(&d.join("Files"), &[]).unwrap_err();
            assert!(why.contains("locked.txt"), "{why}");
            assert!(!d.join(".drivedeck-safety").exists());
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A drive that can't share files isn't a copy that went wrong; anything else is, also among those.
    #[test]
    fn what_cp_says_is_told_apart() {
        let other = "cp: failed to clone 'b/x' from 'a/x': Invalid cross-device link";
        let plain = "cp: failed to clone 'b/y' from 'a/y': Operation not supported";
        let locked = "cp: cannot open 'a/z' for reading: Permission denied";
        let full = "cp: failed to clone 'b/x' from 'a/x': No space left on device";
        assert_eq!(gone_wrong(&format!("{other}\n{plain}\n")), None);
        assert_eq!(gone_wrong(&format!("{other}\n{locked}\n")), Some(locked));
        assert_eq!(gone_wrong(full), Some(full));
        assert_eq!(gone_wrong(""), Some("cp"));
    }

    /// What's half made goes again, also where a folder in it may not be written to.
    #[test]
    fn nothing_half_made_is_left_or_taken_for_a_copy() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        let d = tmp("safety-half");
        let fixed = d.join("Files/fixed");
        std::fs::create_dir_all(&fixed).unwrap();
        std::fs::write(fixed.join("a.txt"), "a").unwrap();
        std::fs::write(d.join("Files/locked.txt"), "b").unwrap();
        mode(&fixed, 0o555);
        mode(&d.join("Files/locked.txt"), 0);
        let made = safety_copy(&d.join("Files"), &[]);
        if std::fs::read(d.join("Files/locked.txt")).is_err() {
            assert!(!matches!(made, Ok(Some(_))), "{made:?}");
            assert!(!d.join(".drivedeck-safety").exists());
        }
        // the folder itself is as it was
        assert_eq!(
            std::fs::metadata(&fixed).unwrap().permissions().mode() & 0o777,
            0o555
        );
        assert!(fixed.join("a.txt").exists());
        assert!(!is_stamp("2026-10-30 14.05.09 (unfinished)"));
        mode(&fixed, 0o755);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn links_are_counted_wherever_they_are() {
        let d = std::env::temp_dir().join(format!("dd-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/file"), "x").unwrap();
        let all = drivedeck_sync::scope::Scope::default();
        assert_eq!(links(&d, &all), None);
        std::os::unix::fs::symlink(&d, d.join("a/b/up")).unwrap();
        std::os::unix::fs::symlink("nowhere", d.join("gone")).unwrap();
        assert_eq!(links(&d, &all), Some(2));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// The clock went back, or was wrong once: the copy just made isn't the one that goes.
    #[test]
    fn the_safety_copy_just_made_stays() {
        let d = std::env::temp_dir().join(format!("dd-fc-clock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Files")).unwrap();
        std::fs::write(d.join("Files/a.txt"), "a").unwrap();
        let base = d.join(".drivedeck-safety");
        for day in ["2099-01-01", "2099-01-02"] {
            std::fs::create_dir_all(base.join(format!("Files {day} 10.00.00"))).unwrap();
        }
        let made = safety_copy(&d.join("Files"), &[]).unwrap();
        let there = made.as_ref().map(|m| m.join("a.txt").exists());
        let many = std::fs::read_dir(&base).map(|r| r.count());
        let _ = std::fs::remove_dir_all(&d);
        // (None: a drive that can't make one)
        if let Some(there) = there {
            assert!(there, "said to be in {made:?}, and it isn't there");
            assert_eq!(many.unwrap(), SAFETY_KEEP);
        }
    }
}
