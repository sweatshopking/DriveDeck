//! Keeps the client away from a OneDrive folder whose drive isn't there: a USB drive that was
//! unplugged, a network share that didn't mount. The client would see an empty folder and could
//! delete everything online, or download it all onto the disk underneath the mount point.
//!
//! The unit this app writes names the drive's mount point (when the OneDrive folder lives on any
//! mount other than the root one or the home folder's):
//!   ConditionPathIsMountPoint=<point>   it doesn't start while the drive is absent
//!   BindsTo=<point>.mount + After=      systemd stops it the moment the drive goes
//! (checked on a real user manager, which tracks every mount as a .mount unit: an unmount stopped
//! the service within a second, cleanly, without a restart; a start while absent did nothing).
//! The tray starts it again when the drive is back, if sync is otherwise allowed.

use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    pub point: PathBuf,
    pub fstype: String,
    /// What's mounted there: "/dev/sdb1", "//server/share"
    pub source: String,
}

/// The mount table, as /proc/self/mountinfo lists it (later entries are mounted on top).
pub fn mounts() -> Vec<Mount> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|t| parse_mountinfo(&t))
        .unwrap_or_default()
}

/// mountinfo lines: "36 35 98:0 /root /mnt/a\040b rw,noatime master:1 - ext3 /dev/sda1 rw"
pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|l| {
            let (left, right) = l.split_once(" - ")?;
            let point = left.split(' ').nth(4)?;
            let mut right = right.split(' ');
            let fstype = right.next()?;
            let source = right.next().unwrap_or_default();
            Some(Mount {
                point: PathBuf::from(unescape(point)),
                fstype: fstype.to_string(),
                source: unescape(source),
            })
        })
        .collect()
}

/// The kernel writes space, tab, newline and backslash in mount points as \040, \011, \012, \134
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..i + 4].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The mount holding `path` (which need not exist): the deepest mount point above it; of several at
/// the same point, the last (the one on top).
fn holder<'a>(path: &Path, mounts: &'a [Mount]) -> Option<&'a Mount> {
    let path = normal(path);
    mounts
        .iter()
        .enumerate()
        .filter(|(_, m)| path.starts_with(&m.point))
        .max_by_key(|(i, m)| (m.point.components().count(), *i))
        .map(|(_, m)| m)
}

/// The mount point holding `path` (one without links on its way).
pub fn mount_point(path: &Path, mounts: &[Mount]) -> Option<PathBuf> {
    holder(path, mounts).map(|m| m.point.clone())
}

/// `path` without "." parts, repeated or trailing slashes (no link is followed: the drive may be absent)
fn normal(path: &Path) -> PathBuf {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

/// `path` with the links on its way followed (Fedora Atomic: /mnt and /home are links into /var; a
/// ~/OneDrive that is a link to another drive), so it can be matched against the mount table. Links
/// are followed through the mounts in `through` (the root one and the home folder's, which are always
/// there); resolving stops at any other mount point, so nothing on another drive or share is looked at
/// and an unreachable one can't hang this. A path that isn't there is resolved as far as it goes.
pub fn resolve(path: &Path, mounts: &[Mount], through: &[PathBuf]) -> PathBuf {
    let mut todo: Vec<std::ffi::OsString> = normal(path)
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_os_string()),
            _ => None,
        })
        .rev()
        .collect();
    let mut at = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = todo.pop() {
        if part == ".." {
            at.pop();
            continue;
        }
        let next = at.join(&part);
        if is_mount_point(&next, mounts) && !through.contains(&next) {
            at = next;
            break;
        }
        match std::fs::symlink_metadata(&next) {
            Ok(m) if m.file_type().is_symlink() && links < 40 => {
                links += 1;
                let Ok(target) = std::fs::read_link(&next) else {
                    at = next;
                    break;
                };
                if target.is_absolute() {
                    at = PathBuf::from("/");
                }
                todo.extend(
                    target
                        .components()
                        .filter_map(|c| match c {
                            Component::Normal(n) => Some(n.to_os_string()),
                            Component::ParentDir => Some("..".into()),
                            _ => None,
                        })
                        .rev(),
                );
            }
            Ok(_) => at = next,
            Err(_) => {
                at = next;
                break; // not there: the rest as written
            }
        }
    }
    while let Some(part) = todo.pop() {
        at.push(part);
    }
    at
}

pub fn is_mount_point(point: &Path, mounts: &[Mount]) -> bool {
    let point = normal(point);
    mounts.iter().any(|m| m.point == point)
}

/// The home folder with links followed, and the mounts that are always there: the root one and the one that holds it
/// (/home may be a drive of its own). For `resolve`.
pub fn always_there(home: &Path, mounts: &[Mount]) -> (PathBuf, Vec<PathBuf>) {
    let mut through = vec![PathBuf::from("/")];
    let home = resolve(home, mounts, &through);
    if let Some(h) = holder(&home, mounts) {
        through.push(h.point.clone());
    }
    (home, through)
}

/// The mount point the unit for an account syncing `sync_dir` should wait for, if any: the mount
/// holding the OneDrive folder, when that isn't the root one or the home folder's. `previous` is the
/// one the unit named before: kept while that drive is absent (the folder then looks as if it were
/// on the root disk, and the guard is exactly what's needed). Automounted points are left alone: they
/// unmount when idle, which would stop syncing.
pub fn guard_mount(
    sync_dir: &Path,
    home: &Path,
    mounts: &[Mount],
    previous: Option<&Path>,
) -> Option<PathBuf> {
    if !sync_dir.is_absolute() {
        return None;
    }
    // through any links on the way (on Fedora Atomic /mnt/NFS is really /var/mnt/NFS, as the mount table says;
    // ~/OneDrive may be a link to another drive), through the root drive and the home folder's drive only
    let (home, through) = always_there(home, mounts);
    let sync_dir = resolve(sync_dir, mounts, &through);
    let home = home.as_path();
    if let Some(prev) = previous {
        let prev = normal(prev);
        if prev != Path::new("/") && sync_dir.starts_with(&prev) && !is_mount_point(&prev, mounts) {
            return Some(prev);
        }
    }
    let m = holder(&sync_dir, mounts)?;
    let home_point = holder(home, mounts).map(|h| h.point.clone());
    let automounted = mounts
        .iter()
        .any(|o| o.point == m.point && o.fstype == "autofs");
    (m.point != Path::new("/") && Some(&m.point) != home_point.as_ref() && !automounted)
        .then(|| m.point.clone())
}

/// systemd's name for the mount unit at `point` (as `systemd-escape --path --suffix=mount`)
pub fn mount_unit(point: &Path) -> String {
    let s = normal(point).to_string_lossy().into_owned();
    let trimmed = s.trim_matches('/');
    if trimmed.is_empty() {
        return "-.mount".into();
    }
    let mut out = String::new();
    for (i, b) in trimmed.bytes().enumerate() {
        match b {
            b'/' => out.push('-'),
            b'.' if i == 0 => out.push_str("\\x2e"),
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b':' | b'_' | b'.' => out.push(b as char),
            _ => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out + ".mount"
}

const CONDITION: &str = "ConditionPathIsMountPoint=";

/// The [Unit] lines that make a unit wait for the drive at `point`
pub fn unit_lines(point: &Path) -> String {
    let unit = mount_unit(point);
    format!(
        "{CONDITION}{}\nBindsTo={unit}\nAfter={unit}",
        point.to_string_lossy().replace('%', "%%")
    )
}

/// Whether a unit line is one of ours for the drive at `point` (rewritten together); other lines,
/// even other mounts' After=, are left as they are
pub fn is_guard_line(line: &str, point: Option<&Path>) -> bool {
    let Some(point) = point else { return false };
    let unit = mount_unit(point);
    line.starts_with(CONDITION)
        || line.strip_prefix("BindsTo=") == Some(unit.as_str())
        || line.strip_prefix("After=") == Some(unit.as_str())
}

/// The mount point a unit waits for (its ConditionPathIsMountPoint=)
pub fn from_unit(text: &str) -> Option<PathBuf> {
    text.lines()
        .find_map(|l| l.strip_prefix(CONDITION))
        .map(|p| PathBuf::from(p.trim().replace("%%", "%")))
}

/// The drive an account's unit waits for, when it isn't there now
pub fn missing_drive(unit_text: &str, mounts: &[Mount]) -> Option<PathBuf> {
    from_unit(unit_text).filter(|p| !is_mount_point(p, mounts))
}

/// Which drive is mounted at `point`, wherever and in whatever order it's plugged in: by the number its file system was
/// given when it was made.
pub fn which_drive(point: &Path, mounts: &[Mount]) -> Option<String> {
    let m = mounts.iter().rev().find(|m| m.point == point)?;
    if !m.source.starts_with("/dev/") {
        return Some(format!("{}:{}", m.fstype, m.source));
    }
    let device = std::fs::canonicalize(&m.source).ok()?;
    let all = std::fs::read_dir("/dev/disk/by-uuid").ok()?;
    let mut uuids: Vec<String> = all
        .flatten()
        .filter(|e| std::fs::canonicalize(e.path()).is_ok_and(|d| d == device))
        .map(|e| format!("uuid:{}", e.file_name().to_string_lossy()))
        .collect();
    uuids.sort();
    uuids.into_iter().next()
}

/// Where a drive the desktop mounts by itself is, if `point` is such a place: whose, and its name
/// (/run/media/ann/Photos, /media/ann/Photos, and /media/Photos of long ago).
fn plugged(point: &Path) -> Option<(Option<&str>, &str)> {
    let inside = point
        .strip_prefix("/run/media")
        .or_else(|_| point.strip_prefix("/media"))
        .ok()?;
    let parts: Vec<&str> = inside.iter().filter_map(|p| p.to_str()).collect();
    match parts[..] {
        [name] => Some((None, name)),
        [user, name] => Some((Some(user), name)),
        _ => None,
    }
}

/// Where the drive that was at `gone` may be now: a system upgrade moves such drives from /media to
/// /run/media, and a folder left at the old place makes "Photos" into "Photos1".
pub fn moved_to(gone: &Path, mounts: &[Mount]) -> Vec<PathBuf> {
    let gone = normal(gone);
    let Some((user, name)) = plugged(&gone) else {
        return Vec::new();
    };
    let numbered = |a: &str, b: &str| {
        a.strip_prefix(b)
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
    };
    let mut found: Vec<PathBuf> = mounts
        .iter()
        .filter(|m| m.point != gone && m.fstype != "autofs")
        .filter(|m| {
            plugged(&m.point).is_some_and(|(u, n)| {
                (u.is_none() || user.is_none() || u == user)
                    && (n == name || numbered(n, name) || numbered(name, n))
            })
        })
        .map(|m| m.point.clone())
        .collect();
    found.sort();
    found.dedup();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_is_known_by_more_than_its_name() {
        let ms = parse_mountinfo(
            "41 22 0:50 / /media/ann/A\\040B rw - tmpfs disk rw\n42 22 8:9 / /media/ann/C rw - ext4 /dev/none-such rw\n",
        );
        assert_eq!(ms[0].source, "disk");
        let which = |p: &str| which_drive(Path::new(p), &ms);
        assert_eq!(which("/media/ann/A B").as_deref(), Some("tmpfs:disk"));
        assert_eq!((which("/media/ann/C"), which("/media/ann/D")), (None, None));
        // (a real one, where there is one: always the same answer)
        let real = mounts();
        for m in real.iter().filter(|m| m.source.starts_with("/dev/")) {
            assert_eq!(which_drive(&m.point, &real), which_drive(&m.point, &real));
        }
    }

    #[test]
    fn a_drive_that_moved_is_found_again() {
        let at = |points: &[&str]| -> Vec<Mount> {
            points
                .iter()
                .map(|p| Mount {
                    point: PathBuf::from(p),
                    fstype: "ext4".into(),
                    source: String::new(),
                })
                .collect()
        };
        let find = |gone: &str, points: &[&str]| -> Vec<String> {
            moved_to(Path::new(gone), &at(points))
                .iter()
                .map(|p| p.display().to_string())
                .collect()
        };
        let old = "/media/ann/My Drive";
        assert_eq!(
            find(
                old,
                &["/", "/run/media/ann/My Drive", "/run/media/ann/Other"]
            ),
            ["/run/media/ann/My Drive"]
        );
        assert_eq!(
            find(old, &["/media/ann/My Drive1"]),
            ["/media/ann/My Drive1"]
        );
        assert_eq!(
            find("/run/media/ann/D1", &["/run/media/ann/D"]),
            ["/run/media/ann/D"]
        );
        assert_eq!(
            find("/media/D", &["/run/media/ann/D"]),
            ["/run/media/ann/D"]
        );
        // someone else's, another drive, a folder below, and places the desktop doesn't mount at
        assert!(find(old, &["/run/media/bob/My Drive"]).is_empty());
        assert!(find(old, &["/run/media/ann/My Drive backup"]).is_empty());
        assert!(find(old, &["/run/media/ann/My Drive/in/it"]).is_empty());
        assert!(find("/mnt/D", &["/run/media/ann/D"]).is_empty());
        assert!(find(old, &["/mnt/My Drive"]).is_empty());
        // two of them: both, so nobody guesses
        assert_eq!(
            find(old, &["/media/ann/My Drive1", "/run/media/ann/My Drive"]).len(),
            2
        );
    }

    const INFO: &str = "\
22 1 0:21 / / rw,relatime shared:1 - btrfs /dev/nvme0n1p2 rw
23 22 0:22 /@home /zz-home rw,relatime shared:2 - btrfs /dev/nvme0n1p2 rw
40 22 8:17 / /zz-mnt/data rw,relatime shared:9 - btrfs /dev/sdb1 rw
41 22 0:50 / /zz-run/media/ann/My\\040Drive rw,nosuid - exfat /dev/sdc1 rw
42 22 0:51 / /zz-mnt/share rw - nfs4 server:/export rw
43 22 0:52 / /zz-mnt/auto rw - autofs systemd-1 rw
44 43 0:53 / /zz-mnt/auto rw - cifs //nas/x rw
";

    fn m() -> Vec<Mount> {
        parse_mountinfo(INFO)
    }

    #[test]
    fn the_mount_table_is_read_with_escaped_names() {
        let ms = m();
        assert_eq!(ms.len(), 7);
        assert_eq!(ms[3].point, PathBuf::from("/zz-run/media/ann/My Drive"));
        assert_eq!(ms[3].fstype, "exfat");
        assert_eq!(unescape("a\\134b\\011c"), "a\\b\tc");
        assert_eq!(unescape("end\\04"), "end\\04"); // a cut-off escape stays as it was
    }

    #[test]
    fn a_link_is_followed_from_a_home_on_a_drive_of_its_own() {
        let d = std::env::temp_dir().join(format!("drivedeck-homes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let home = d.join("home/ann");
        std::fs::create_dir_all(&home).unwrap();
        let d = std::fs::canonicalize(&d).unwrap();
        let away = d.join("media/ann/Data/OneDrive");
        std::os::unix::fs::symlink(&away, home.join("OneDrive")).unwrap();
        let table = format!(
            "20 1 0:20 / / rw - ext4 /dev/a rw\n21 20 0:21 / {}/home rw - ext4 /dev/b rw\n",
            d.display()
        );
        let ms = parse_mountinfo(&table);
        let home = d.join("home/ann");
        let (_, through) = always_there(&home, &ms);
        assert_eq!(resolve(&home.join("OneDrive"), &ms, &through), away);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_folders_on_other_drives_are_guarded() {
        let home = Path::new("/zz-home/ann");
        let ms = m();
        // the home folder's mount and the root one: nothing to wait for
        assert_eq!(
            guard_mount(Path::new("/zz-home/ann/OneDrive"), home, &ms, None),
            None
        );
        assert_eq!(
            guard_mount(Path::new("/zz-srv/OneDrive"), home, &ms, None),
            None
        );
        // a second disk, a USB drive (spaces in the name), a network share
        assert_eq!(
            guard_mount(Path::new("/zz-mnt/data/OneDrive"), home, &ms, None),
            Some(PathBuf::from("/zz-mnt/data"))
        );
        assert_eq!(
            guard_mount(Path::new("/zz-run/media/ann/My Drive/OD/"), home, &ms, None),
            Some(PathBuf::from("/zz-run/media/ann/My Drive"))
        );
        assert_eq!(
            guard_mount(Path::new("/zz-mnt/share"), home, &ms, None),
            Some(PathBuf::from("/zz-mnt/share"))
        );
        // automounted (unmounts when idle): left alone
        assert_eq!(
            guard_mount(Path::new("/zz-mnt/auto/OD"), home, &ms, None),
            None
        );
        // a relative path is never guessed at
        assert_eq!(guard_mount(Path::new("OneDrive"), home, &ms, None), None);
    }

    #[test]
    fn a_guard_is_kept_while_its_drive_is_absent() {
        let home = Path::new("/zz-home/ann");
        let ms = m();
        let gone = Path::new("/zz-run/media/ann/Stick");
        // unplugged: the folder now looks as if it were on the root disk; the old guard stays
        assert_eq!(
            guard_mount(
                Path::new("/zz-run/media/ann/Stick/OD"),
                home,
                &ms,
                Some(gone)
            ),
            Some(gone.to_path_buf())
        );
        // the folder moved home: the old guard goes
        assert_eq!(
            guard_mount(Path::new("/zz-home/ann/OD"), home, &ms, Some(gone)),
            None
        );
        // the drive is back under another guard-worthy mount: the current one wins
        assert_eq!(
            guard_mount(
                Path::new("/zz-mnt/data/OD"),
                home,
                &ms,
                Some(Path::new("/zz-mnt/data"))
            ),
            Some(PathBuf::from("/zz-mnt/data"))
        );
    }

    #[test]
    fn links_on_the_way_are_followed_up_to_the_drive() {
        let base = std::env::temp_dir().join(format!("drivedeck-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("var/mnt/NFS")).unwrap();
        std::fs::create_dir_all(base.join("var/home/me")).unwrap();
        // as on Fedora Atomic: /mnt -> var/mnt (relative), /home -> /var/home (absolute)
        std::os::unix::fs::symlink("var/mnt", base.join("mnt")).unwrap();
        std::os::unix::fs::symlink(base.join("var/home"), base.join("home")).unwrap();
        let share = base.join("var/mnt/NFS");
        let ms = vec![
            Mount {
                point: "/".into(),
                fstype: "btrfs".into(),
                source: String::new(),
            },
            Mount {
                point: share.clone(),
                fstype: "nfs4".into(),
                source: String::new(),
            },
        ];
        // nothing inside the share is looked at: the rest is kept as written
        assert_eq!(
            resolve(&base.join("mnt/NFS/OneDrive/x"), &ms, &[]),
            share.join("OneDrive/x")
        );
        assert_eq!(
            resolve(&base.join("home/me/OneDrive"), &ms, &[]),
            base.join("var/home/me/OneDrive")
        );
        assert_eq!(
            resolve(&base.join("missing/a"), &ms, &[]),
            base.join("missing/a")
        );
        // ~/OneDrive a link to another drive, with the home folder its own mount (Fedora Workstation,
        // CachyOS): followed through the home folder's mount, stopping at the other drive
        let home_mount = base.join("var/home");
        let disk = base.join("disk");
        std::fs::create_dir_all(disk.join("OneDrive")).unwrap();
        std::os::unix::fs::symlink(disk.join("OneDrive"), base.join("var/home/me/OneDrive"))
            .unwrap();
        let ms_home = vec![
            Mount {
                point: "/".into(),
                fstype: "btrfs".into(),
                source: String::new(),
            },
            Mount {
                point: home_mount.clone(),
                fstype: "btrfs".into(),
                source: String::new(),
            },
            Mount {
                point: disk.clone(),
                fstype: "ext4".into(),
                source: String::new(),
            },
        ];
        assert_eq!(
            guard_mount(
                &base.join("var/home/me/OneDrive"),
                &base.join("var/home/me"),
                &ms_home,
                None
            ),
            Some(disk.clone()),
            "a linked OneDrive folder on another drive is guarded"
        );
        // without the home folder's mount passed through, resolving stops there and misses the link
        assert_eq!(
            resolve(&base.join("var/home/me/OneDrive"), &ms_home, &[]),
            base.join("var/home/me/OneDrive")
        );
        std::fs::remove_file(base.join("var/home/me/OneDrive")).unwrap();
        assert_eq!(
            guard_mount(
                &base.join("mnt/NFS/OneDrive"),
                &base.join("home/me"),
                &ms,
                None
            ),
            Some(share.clone())
        );
        // the share gone (the folder under it is a plain empty one now): the guard named before stays
        let ms_gone = vec![Mount {
            point: "/".into(),
            fstype: "btrfs".into(),
            source: String::new(),
        }];
        assert_eq!(
            guard_mount(
                &base.join("mnt/NFS/OneDrive"),
                &base.join("home/me"),
                &ms_gone,
                Some(&share)
            ),
            Some(share.clone()),
            "the previous guard is matched on the resolved folder, and kept"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn mount_unit_names_match_systemd_escape() {
        // as `systemd-escape -p --suffix=mount`
        assert_eq!(mount_unit(Path::new("/mnt/data")), "mnt-data.mount");
        assert_eq!(
            mount_unit(Path::new("/home/ann/dd-guard/my-drive")),
            "home-ann-dd\\x2dguard-my\\x2ddrive.mount"
        );
        assert_eq!(
            mount_unit(Path::new("/run/media/ann/My Drive/")),
            "run-media-ann-My\\x20Drive.mount"
        );
        assert_eq!(mount_unit(Path::new("/.hidden/x")), "\\x2ehidden-x.mount");
        assert_eq!(mount_unit(Path::new("/")), "-.mount");
    }

    #[test]
    fn unit_lines_round_trip_and_tell_whether_the_drive_is_there() {
        let point = Path::new("/run/media/ann/100% Drive");
        let lines = unit_lines(point);
        assert!(lines.contains("ConditionPathIsMountPoint=/run/media/ann/100%% Drive\n"));
        assert!(lines.contains("BindsTo=run-media-ann-100\\x25\\x20Drive.mount\n"));
        assert!(lines.lines().all(|l| is_guard_line(l, Some(point))));
        assert!(!is_guard_line("After=network-online.target", Some(point)));
        assert!(!is_guard_line("After=other.mount", Some(point)));
        assert!(!is_guard_line(&lines, None));
        let unit = format!("[Unit]\nDescription=x\n{lines}\n[Service]\n");
        assert_eq!(from_unit(&unit), Some(point.to_path_buf()));
        assert_eq!(missing_drive(&unit, &m()), Some(point.to_path_buf()));
        let here = format!("[Unit]\n{}\n", unit_lines(Path::new("/zz-mnt/share")));
        assert_eq!(missing_drive(&here, &m()), None);
        assert_eq!(missing_drive("[Unit]\n", &m()), None);
    }
}
