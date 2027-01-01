//! Conflicting copies: when a file changed both here and online, the client keeps this
//! computer's version under a new name ("Report-myhost-safeBackup-0001.docx") and downloads
//! OneDrive's. This finds those copies and settles them the way the user picks.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::SystemTime;
use std::{io, os::unix::fs::MetadataExt};

/// A copy the client kept, and the file it clashed with.
#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    /// This computer's version, as the client renamed it
    pub copy: PathBuf,
    /// The file it clashed with (OneDrive's version); may be gone since
    pub original: PathBuf,
    /// Whether that's the file for certain: otherwise nothing may be replaced, or taken for the other version
    pub sure: bool,
    /// The kept copy's last modification time, read during the scan.
    pub modified: Option<SystemTime>,
    /// The synced folder that it's in
    root: PathBuf,
    copy_identity: Option<FileIdentity>,
    original_identity: Option<FileIdentity>,
}

#[derive(Clone, Debug, PartialEq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: i64,
    mtime_nsec: i64,
    ctime: i64,
    ctime_nsec: i64,
}

fn identity_from_metadata(m: &fs::Metadata) -> FileIdentity {
    FileIdentity {
        dev: m.dev(),
        ino: m.ino(),
        len: m.len(),
        mtime: m.mtime(),
        mtime_nsec: m.mtime_nsec(),
        ctime: m.ctime(),
        ctime_nsec: m.ctime_nsec(),
    }
}

fn identity(path: &Path) -> Option<FileIdentity> {
    fs::symlink_metadata(path)
        .ok()
        .as_ref()
        .map(identity_from_metadata)
}

impl Conflict {
    /// Whether the other version is there, too
    pub fn has_other(&self) -> bool {
        self.original_identity.is_some()
    }
}

const MARK: &str = "-safeBackup-";

/// What a kept copy has of the computer that made it: the client takes its name as it is, our own engine without what
/// doesn't belong in a file name.
fn hosts() -> [String; 2] {
    let raw = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    [raw.trim().to_string(), drivedeck_sync::local::host()]
}

/// The file a kept copy belongs to: "name-host-safeBackup-0001.ext" -> "name.ext". And whether that's certain, as it is for a
/// copy made on this computer. One from another computer comes here by way of OneDrive, and that computer's name isn't known
/// here. It can hold dashes, too, so the file may be this one, or another that is there as well: it's only a guess.
fn original_of(copy: &Path, hosts: &[String]) -> Option<(PathBuf, bool)> {
    let file = copy.file_name()?.to_string_lossy().to_string();
    // The original filename may itself contain the marker; the client appends its own final one.
    let at = file.rfind(MARK)?;
    let (before, after) = (&file[..at], &file[at + MARK.len()..]);
    let digits = after.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let ext = &after[digits..];
    if !(ext.is_empty() || ext.starts_with('.')) {
        return None;
    }
    let dir = copy.parent()?;
    let named = |stem: &str| dir.join(format!("{stem}{ext}"));
    let ours = hosts.iter().filter(|h| !h.is_empty());
    let ours = ours.filter_map(|h| before.strip_suffix(&h[..])?.strip_suffix('-'));
    if let Some(stem) = ours.max_by_key(|s| s.len()) {
        return Some((named(stem), true));
    }
    Some((named(&before[..before.rfind('-')?]), false))
}

/// Finds kept copies under the OneDrive folder, newest first. Stops looking after `limit`
/// entries, so a huge folder can't hold things up. Folders that can't be read are skipped; the
/// note then says the list may be incomplete. Only an unreadable top folder is an error.
pub fn find(root: &Path, limit: usize) -> Result<(Vec<Conflict>, Option<String>), String> {
    let mut out: Vec<(SystemTime, Conflict)> = Vec::new();
    let hosts = hosts();
    let mut stack = vec![root.to_path_buf()];
    let (mut seen, mut unreadable, mut stopped) = (0usize, 0usize, false);
    'walk: while let Some(d) = stack.pop() {
        let rd = match fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(e) if d == root => {
                return Err(crate::tr!("Couldn't look in {}: {}", d.display(), e));
            }
            Err(_) => {
                unreadable += 1;
                continue;
            }
        };
        for e in rd {
            let Ok(e) = e else {
                unreadable += 1;
                continue;
            };
            seen += 1;
            if seen > limit {
                stopped = true;
                break 'walk;
            }
            let p = e.path();
            let Ok(ft) = e.file_type() else {
                unreadable += 1;
                continue;
            };
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file()
                && e.file_name().to_string_lossy().contains(MARK)
                && let Some((original, sure)) = original_of(&p, &hosts)
            {
                let metadata = fs::symlink_metadata(&p).ok();
                let modified = metadata.as_ref().and_then(|m| m.modified().ok());
                let t = modified.unwrap_or(SystemTime::UNIX_EPOCH);
                out.push((
                    t,
                    Conflict {
                        root: root.to_path_buf(),
                        copy_identity: metadata.as_ref().map(identity_from_metadata),
                        original_identity: identity(&original),
                        copy: p,
                        original,
                        sure,
                        modified,
                    },
                ));
            }
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.0));
    let note = if stopped {
        Some(crate::tr!(
            "Stopped looking after {} items, so there may be more copies than shown.",
            limit
        ))
    } else if unreadable > 0 {
        Some(crate::tr!(
            "{} item(s) couldn't be read, so there may be more copies than shown.",
            unreadable
        ))
    } else {
        None
    };
    Ok((out.into_iter().map(|(_, c)| c).collect(), note))
}

/// Moves a file to the desktop's Trash (never deletes it outright).
pub fn to_trash(p: &Path) -> Result<(), String> {
    let tries: [(&str, Vec<String>); 3] = [
        (
            "gio",
            vec!["trash".into(), "--".into(), p.to_string_lossy().into()],
        ),
        (
            "kioclient",
            vec!["move".into(), p.to_string_lossy().into(), "trash:/".into()],
        ),
        ("trash-put", vec!["--".into(), p.to_string_lossy().into()]),
    ];
    for (prog, args) in tries {
        if crate::core::which(prog).is_none() {
            continue;
        }
        let ok = Command::new(prog)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok && !p.exists() {
            return Ok(());
        }
    }
    Err(crate::tr!(
        "There's no Trash to move it to on this computer, so it was left as it is. Delete it yourself if you're sure."
    ))
}

/// Why not every choice is offered for a copy.
pub fn why_not(c: &Conflict) -> Option<String> {
    if !c.sure {
        Some(crate::tr!(
            "This copy seems to be from another computer. Choose on that computer, or keep both here."
        ))
    } else if !c.has_other() {
        Some(crate::tr!(
            "The other version isn't there any more, so this copy is the only one."
        ))
    } else {
        None
    }
}

/// How to settle a conflict.
#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(clippy::enum_variant_names)] // the words people see: keep mine, keep online, keep both
pub enum Choice {
    /// This computer's version becomes the file (the other one goes to the Trash)
    KeepMine,
    /// OneDrive's version stays; this computer's copy goes to the Trash
    KeepOnline,
    /// Both stay, the copy under a clearer name
    KeepBoth,
}

fn clear_name_numbered(c: &Conflict, n: u64) -> Result<PathBuf, String> {
    let dir = c.copy.parent().unwrap_or(Path::new("/"));
    let name = c
        .original
        .file_name()
        .map_or_else(|| "file".to_string(), |n| n.to_string_lossy().to_string());
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name, String::new()),
    };
    let tag = if n == 1 {
        "this computer's copy".to_string()
    } else {
        format!("this computer's copy {n}")
    };
    let suffix = format!(" ({tag}){ext}");
    if suffix.len() >= 255 {
        return Err(crate::tr!(
            "The file extension is too long to make a Keep Both copy safely."
        ));
    }
    let mut end = stem.len().min(255 - suffix.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    if end == 0 {
        return Err(crate::tr!(
            "The filename is too long to make a Keep Both copy safely."
        ));
    }
    Ok(dir.join(format!("{}{suffix}", &stem[..end])))
}

pub fn settle(c: &Conflict, choice: Choice) -> Result<String, String> {
    match choice {
        Choice::KeepMine => settle_with(c, choice, &|p| {
            crate::trash::keep(p, &c.root).map_err(|e| crate::tr!("Couldn't replace it: {}", e))
        }),
        _ => settle_with(c, choice, &to_trash),
    }
}

/// `trash`: for the file that's replaced it puts a second one there, and that stays. The copy is moved.
fn settle_with(
    c: &Conflict,
    choice: Choice,
    trash: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<String, String> {
    if identity(&c.copy) != c.copy_identity || c.copy_identity.is_none() {
        return Err(crate::tr!("That copy isn't there any more."));
    }
    let changed = || {
        crate::tr!(
            "The OneDrive version changed since this list was loaded. Refresh the list and choose again."
        )
    };
    if identity(&c.original) != c.original_identity {
        return Err(changed());
    }
    if let Some(why) = why_not(c)
        && (choice == Choice::KeepOnline || choice == Choice::KeepMine && !c.sure)
    {
        return Err(why);
    }
    let name = |p: &Path| {
        p.file_name()
            .map_or_else(String::new, |n| crate::core::a_name(&n.to_string_lossy()))
    };
    match choice {
        Choice::KeepMine => {
            let replace =
                |r: io::Result<()>| r.map_err(|e| crate::tr!("Couldn't replace it: {}", e));
            let Some(was) = &c.original_identity else {
                // (nothing is there, and nothing that came just now may be replaced)
                match crate::core::rename_noreplace(&c.copy, &c.original) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(changed()),
                    Err(_) if identity(&c.original).is_some() => return Err(changed()),
                    Err(_) => replace(fs::rename(&c.copy, &c.original))?,
                    Ok(()) => {}
                }
                return Ok(crate::tr!(
                    "\"{}\" is now this computer's version.",
                    name(&c.original)
                ));
            };
            // (what's replaced may hold an edit that never got online, so nobody's history has it. And it's replaced in one
            // step: a name without a file for a moment looks deleted, and two that are swapped look renamed to OneDrive's
            // client, which then does that online)
            trash(&c.original)?;
            // (a second name in the Trash gives it a new ctime, and no more)
            let same = |is: FileIdentity| {
                let (ctime, ctime_nsec) = (was.ctime, was.ctime_nsec);
                FileIdentity {
                    ctime,
                    ctime_nsec,
                    ..is
                } == *was
            };
            if !identity(&c.original).is_some_and(same) {
                return Err(changed());
            }
            replace(fs::rename(&c.copy, &c.original))?;
            Ok(crate::tr!(
                "\"{}\" is now this computer's version. The other one is in the Trash.",
                name(&c.original)
            ))
        }
        Choice::KeepOnline => {
            trash(&c.copy)?;
            Ok(crate::tr!(
                "Kept OneDrive's version of \"{}\". This computer's copy is in the Trash.",
                name(&c.original)
            ))
        }
        Choice::KeepBoth => {
            let mut to = None;
            for n in 1..=10_000 {
                let candidate = clear_name_numbered(c, n)?;
                match crate::core::rename_noreplace(&c.copy, &candidate) {
                    Ok(()) => {
                        to = Some(candidate);
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(crate::tr!("Couldn't rename it: {}", e)),
                }
            }
            let Some(to) = to else {
                return Err(crate::tr!(
                    "Couldn't find an unused name for the local copy after 10,000 attempts."
                ));
            };
            Ok(crate::tr!(
                "Kept both: this computer's version is \"{}\".",
                name(&to)
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn originals() {
        let dir = std::env::temp_dir().join(format!("lodg-conflict-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("my-report.docx"), "online").unwrap();
        let copy = dir.join("my-report-dev-box-safeBackup-0001.docx");
        fs::write(&copy, "mine").unwrap();
        let hosts = ["dev-box".to_string(), "devbox".to_string()];
        let is = |copy: &Path| original_of(copy, &hosts);
        assert_eq!(is(&copy), Some((dir.join("my-report.docx"), true)));
        let marked_original = dir.join("file-safeBackup-name.docx");
        let marked_copy = dir.join("file-safeBackup-name-pc-safeBackup-0001.docx");
        fs::write(&marked_original, "online").unwrap();
        assert_eq!(is(&marked_copy), Some((marked_original.clone(), false)));
        // original gone: best guess drops the last dash part
        let lone = dir.join("notes-pc-safeBackup-0002");
        assert_eq!(is(&lone), Some((dir.join("notes"), false)));
        assert_eq!(is(&dir.join("x-safeBackup-abc.txt")), None);
        let (found, note) = find(&dir, 1000).unwrap();
        assert_eq!(note, None);
        assert_eq!(found.len(), 1);
        assert!(found[0].modified.is_some());
        // (made on another computer, as far as can be told here)
        assert!(!found[0].sure);
        let msg = settle(&found[0], Choice::KeepBoth).unwrap();
        assert!(msg.contains("my-report-dev (this computer's copy).docx"));
        assert!(
            dir.join("my-report-dev (this computer's copy).docx")
                .is_file()
        );
        let long = Conflict {
            copy: dir.join("long-safeBackup-pc-safeBackup-0001.txt"),
            original: dir.join(format!("{}.txt", "x".repeat(245))),
            sure: true,
            modified: None,
            root: dir.clone(),
            copy_identity: None,
            original_identity: None,
        };
        let candidate = clear_name_numbered(&long, 1).unwrap();
        assert!(candidate.file_name().unwrap().to_string_lossy().len() <= 255);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Somebody went on working in the file after the clash, offline: nobody else has that.
    #[test]
    fn what_is_replaced_goes_to_the_trash_with_its_last_edit() {
        let dir = made("last-edit", &["a.txt", &ours()]);
        fs::write(dir.join("a.txt"), "an edit that isn't online").unwrap();
        let bin = made("last-edit-trash", &[]);
        let (found, _) = find(&dir, 1000).unwrap();
        let second = |p: &Path| fs::hard_link(p, bin.join("a.txt")).map_err(|e| e.to_string());
        let msg = settle_with(&found[0], Choice::KeepMine, &second).unwrap();
        assert!(msg.contains("The other one is in the Trash"), "{msg}");
        let is = |p: PathBuf| fs::read_to_string(p).unwrap();
        assert_eq!(is(bin.join("a.txt")), "an edit that isn't online");
        assert_eq!(is(dir.join("a.txt")), ours());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&bin).unwrap();
    }

    /// Saved once more while it's on its way to the Trash
    #[test]
    fn an_edit_at_the_last_moment_isnt_replaced() {
        let dir = made("last-moment", &["a.txt", &ours()]);
        let (found, _) = find(&dir, 1000).unwrap();
        let busy = |p: &Path| fs::write(p, "the newest of all").map_err(|e| e.to_string());
        assert!(settle_with(&found[0], Choice::KeepMine, &busy).is_err());
        let left = fs::read_to_string(dir.join("a.txt")).unwrap();
        assert_eq!(left, "the newest of all");
        assert!(found[0].copy.is_file());
        // (nor what came where nothing was)
        fs::remove_file(dir.join("a.txt")).unwrap();
        let (found, _) = find(&dir, 1000).unwrap();
        let msg = settle(&found[0], Choice::KeepMine).unwrap();
        assert!(msg.ends_with("is now this computer's version."), "{msg}");
        fs::remove_dir_all(&dir).unwrap();
    }

    fn ours() -> String {
        format!("a-{}-safeBackup-0001.txt", hosts()[1])
    }

    fn made(name: &str, files: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dd-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for f in files {
            fs::write(dir.join(f), f).unwrap();
        }
        dir
    }

    /// "report-final.docx" clashed, and was renamed or deleted since. "report.docx" is another document.
    #[test]
    fn a_kept_copy_never_goes_over_another_document() {
        for host in ["pc".to_string(), hosts()[1].clone()] {
            let copy = format!("report-final-{host}-safeBackup-0001.docx");
            let dir = made("wrong-original", &["report.docx", &copy]);
            let (found, _) = find(&dir, 1000).unwrap();
            assert_eq!(found[0].original, dir.join("report-final.docx"));
            // (and it's the only version, so it doesn't go to the Trash as if the other one were kept)
            assert!(settle(&found[0], Choice::KeepOnline).is_err());
            assert!(found[0].copy.is_file());
            let r = settle(&found[0], Choice::KeepMine);
            // (this computer's own name is known, so the copy takes the name that it had)
            assert_eq!(r.is_ok(), host != "pc", "{r:?}");
            let left = fs::read_to_string(dir.join("report.docx")).unwrap();
            assert_eq!(left, "report.docx");
            assert_eq!(dir.join("report-final.docx").is_file(), host != "pc");
            fs::remove_dir_all(&dir).unwrap();
        }
    }

    #[test]
    fn which_file_a_copy_belongs_to() {
        let hosts = ["my.dev-box".to_string(), "mydev-box".to_string()];
        let is = |files: &[&str], copy: &str| {
            let dir = made("whose-copy", files);
            let (original, sure) =
                original_of(&dir.join(format!("{copy}-safeBackup-0001.txt")), &hosts).unwrap();
            fs::remove_dir_all(&dir).unwrap();
            (
                original.file_name().unwrap().to_str().unwrap().to_string(),
                sure,
            )
        };
        let all = ["a.txt", "a-b.txt", "a-b-my.txt", "a-b-my.dev.txt"];
        for copy in ["a-b-my.dev-box", "a-b-mydev-box"] {
            for files in [&all[..], &all[..1], &[]] {
                assert_eq!(is(files, copy), ("a-b.txt".into(), true), "{files:?}");
            }
        }
        // from another computer, perhaps "pc", and perhaps "b-pc"
        for files in [&all[..], &all[..1], &[]] {
            assert_eq!(is(files, "a-b-pc"), ("a-b.txt".into(), false), "{files:?}");
        }
    }

    #[test]
    fn keep_both_numbers_start_at_one_for_each_file() {
        let dir = std::env::temp_dir().join(format!("lodg-keepboth-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in ["a", "b"] {
            fs::write(dir.join(format!("{name}.txt")), "online").unwrap();
            fs::write(dir.join(format!("{name}-pc-safeBackup-0001.txt")), "mine").unwrap();
        }
        let (found, _) = find(&dir, 1000).unwrap();
        assert_eq!(found.len(), 2);
        for c in &found {
            settle(c, Choice::KeepBoth).unwrap();
        }
        assert!(dir.join("a (this computer's copy).txt").is_file());
        assert!(dir.join("b (this computer's copy).txt").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_folders_are_noted_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("lodg-unreadable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("locked")).unwrap();
        fs::write(dir.join("a.txt"), "online").unwrap();
        fs::write(dir.join("a-pc-safeBackup-0001.txt"), "mine").unwrap();
        fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let readable = fs::read_dir(dir.join("locked")).is_ok(); // true when run as root
        let (found, note) = find(&dir, 1000).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(note.is_some(), !readable);
        fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_limit_is_reported_with_the_partial_list() {
        let dir = std::env::temp_dir().join(format!("lodg-conflict-limit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("one"), "1").unwrap();
        fs::write(dir.join("two"), "2").unwrap();
        let (_, note) = find(&dir, 1).unwrap();
        assert!(note.unwrap().contains("after 1 items"));
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod reader5 {
    use super::*;

    /// "Keep this computer's version" where the Trash can't take the other one: "it was left as it is", and tried again.
    #[test]
    fn keep_mine_without_a_trash() {
        let dir = std::env::temp_dir().join(format!("rd6-conflict-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let none = |_: &Path| Err("no Trash here".to_string());
        let (orig, copy) = (
            dir.join("a.txt"),
            dir.join(format!("a-{}-safeBackup-0001.txt", hosts()[1])),
        );
        fs::write(&orig, "online").unwrap();
        fs::write(&copy, "mine").unwrap();
        let (found, _) = find(&dir, 1000).unwrap();
        let r = settle_with(&found[0], Choice::KeepMine, &none);
        println!("{r:?}");
        let now = fs::read_to_string(&orig).unwrap();
        println!("a.txt after the first try: {now}");
        // (the window reads the list again, and it's still there)
        let (found, _) = find(&dir, 1000).unwrap();
        let r2 = settle_with(&found[0], Choice::KeepMine, &none);
        let again = fs::read_to_string(&orig).unwrap();
        println!("{r2:?}\na.txt after the second: {again}");
        let _ = fs::remove_dir_all(&dir);
        assert!(r.is_err() && r2.is_err() && again == "online");
        assert_eq!(now, "online", "left as it is");
    }
}
