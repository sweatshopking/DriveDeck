//! The synced folder on this computer. Nothing in here unlinks a file that someone may still want: what's replaced
//! is looked at once it's out, and what's deleted goes to the desktop's trash.

use crate::scope::{COPY, PART};
use drivedeck_core::core::rename_noreplace;
use sha1::{Digest, Sha1};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

pub type Hash = [u8; 20];

/// Enough to tell whether a file is still the one that was looked at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stat {
    pub ino: u64,
    pub size: u64,
    /// In nanoseconds, as are both times
    pub mtime: i64,
    pub ctime: i64,
}

impl Stat {
    pub fn of(m: &fs::Metadata) -> Stat {
        Stat {
            ino: m.ino(),
            size: m.len(),
            mtime: m
                .mtime()
                .wrapping_mul(1_000_000_000)
                .wrapping_add(m.mtime_nsec()),
            ctime: m
                .ctime()
                .wrapping_mul(1_000_000_000)
                .wrapping_add(m.ctime_nsec()),
        }
    }

    pub fn seconds(&self) -> i64 {
        self.mtime.div_euclid(1_000_000_000)
    }

    /// The same file with the same content, as far as that can be seen from outside.
    pub fn like(&self, now: &Stat, steady: bool) -> bool {
        let same = self.size == now.size && self.mtime == now.mtime;
        same && (!steady || self.ino == now.ino && self.ctime == now.ctime)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Dir,
    File,
    /// Links, sockets, devices: never synced
    Other,
}

#[derive(Clone, Debug)]
pub struct Found {
    pub name: OsString,
    pub what: What,
    pub stat: Stat,
    pub dev: u64,
}

pub struct Disk {
    pub root: PathBuf,
    /// File numbers and change times mean something on this drive. (On FAT, NTFS, and network drives they can be
    /// others after every start.)
    pub steady: bool,
    /// What this account's half-finished files start with, after `PART`
    pub own: String,
    host: String,
    /// Replaced files that some program still has open
    open: Mutex<Vec<Open>>,
}

/// A replaced file that some program has open.
struct Open {
    /// Where it is, hidden (".open")
    at: PathBuf,
    /// The name it had
    name: PathBuf,
    /// Its change time since then. None: found after a new start
    ctime: Option<i64>,
}

/// What became of a file that was to be put in place.
#[derive(Debug, PartialEq)]
pub enum Put {
    Done(Stat),
    /// In place too; what was there had changed meanwhile and now has this name
    Kept(Stat, PathBuf),
}

impl Disk {
    pub fn new(root: &Path) -> Self {
        Disk {
            root: root.to_path_buf(),
            steady: steady(root),
            own: String::new(),
            host: host(),
            open: Mutex::default(),
        }
    }

    pub fn full(&self, rel: &Path) -> PathBuf {
        match rel.as_os_str().is_empty() {
            true => self.root.clone(),
            false => self.root.join(rel),
        }
    }

    /// What's in a folder. One thing that can't be looked at makes the whole folder unknown: it isn't gone.
    pub fn list(&self, rel: &Path) -> io::Result<Vec<Found>> {
        let mut out = Vec::new();
        for e in fs::read_dir(self.full(rel))? {
            let e = e?;
            let m = match e.path().symlink_metadata() {
                Ok(m) => m,
                // (deleted just now)
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let t = m.file_type();
            out.push(Found {
                name: e.file_name(),
                what: match () {
                    _ if t.is_dir() => What::Dir,
                    _ if t.is_file() => What::File,
                    _ => What::Other,
                },
                stat: Stat::of(&m),
                dev: m.dev(),
            });
        }
        Ok(out)
    }

    /// What tells this folder from another one at the same place: the drive that's meant to be there may be away.
    pub fn number(&self) -> io::Result<String> {
        let c = CString::new(self.root.as_os_str().as_bytes())?;
        // SAFETY: c is a valid C string and st a writable statfs for the call
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let kind = st.f_type as u32;
        // (ext4 and btrfs: the same for as long as the drive has its files, and another one for a clone's snapshot. Elsewhere
        // it's only where the drive is plugged in)
        let of = match kind {
            // SAFETY: fsid_t is two plain numbers
            0xEF53 | 0x9123_683E => unsafe {
                std::mem::transmute::<libc::fsid_t, [u32; 2]>(st.f_fsid)
            },
            _ => [0, 0],
        };
        let of = format!("{:x}{:08x}", of[0], of[1]);
        Ok(match self.steady {
            true => format!("{kind:x} {of} {}", self.stat(Path::new(""))?.ino),
            false => format!("{kind:x}"),
        })
    }

    /// What tells a file from others on this drive: its number, or for want of one that lasts, what else is known of it.
    pub fn mark(&self, s: &Stat) -> u64 {
        match self.steady {
            true => s.ino,
            false => (s.mtime as u64).rotate_left(20) ^ s.size,
        }
    }

    /// Whether that's what `r` was about, under another name. (A number is given out again as soon as its file is deleted.)
    pub fn still(&self, r: &Stat, at: &Path) -> bool {
        let Ok(m) = fs::symlink_metadata(self.full(at)) else {
            return false;
        };
        let is = Stat::of(&m);
        if self.mark(&is) != self.mark(r) {
            return false;
        }
        // (made after the other was last seen: it's a new one)
        let born = m.created().ok();
        let born = born.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        match born.filter(|_| self.steady && r.ctime > 0) {
            // (the clock was put back since: that tells nothing)
            Some(b) => b.as_nanos() as i64 <= r.ctime || b.as_nanos() as i64 > is.ctime,
            None => true,
        }
    }

    pub fn stat(&self, rel: &Path) -> io::Result<Stat> {
        fs::symlink_metadata(self.full(rel)).map(|m| Stat::of(&m))
    }

    /// Every folder on the way must be a real one: through a link, things would end up somewhere else.
    pub fn way(&self, rel: &Path) -> io::Result<()> {
        if !matches!(rel.components().next_back(), Some(Component::Normal(_))) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut at = self.root.clone();
        for c in rel.parent().into_iter().flat_map(Path::components) {
            let Component::Normal(n) = c else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            at.push(n);
            if !fs::symlink_metadata(&at)?.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
        }
        Ok(())
    }

    /// Reads a file and says what it is, if nobody wrote to it meanwhile.
    pub fn hash(&self, rel: &Path, stop: &dyn Fn() -> bool) -> io::Result<(Hash, Stat)> {
        let mut f = File::open(self.full(rel))?;
        let was = Stat::of(&f.metadata()?);
        let h = hash_of(&mut f, stop)?;
        match self.stat(rel)? == was {
            true => Ok((h, was)),
            false => Err(changing()),
        }
    }

    /// Bytes free for the user on the drive that holds `rel`.
    pub fn free(&self, rel: &Path) -> Option<u64> {
        let p = self.full(rel.parent().unwrap_or(Path::new("")));
        let c = CString::new(p.as_os_str().as_bytes()).ok()?;
        // SAFETY: c is a valid C string and st a writable statvfs for the call
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        (unsafe { libc::statvfs(c.as_ptr(), &mut st) } == 0)
            .then(|| (st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
    }

    pub fn make_dir(&self, rel: &Path) -> io::Result<Stat> {
        self.way(rel)?;
        fs::create_dir(self.full(rel))?;
        // (once it's remembered it must still be there after a power cut: one that's missing counts as deleted)
        sync_dir(&self.full(rel));
        self.stat(rel)
    }

    /// Never onto something else.
    pub fn rename(&self, from: &Path, to: &Path) -> io::Result<Stat> {
        self.way(from)?;
        self.way(to)?;
        noreplace(&self.full(from), &self.full(to))?;
        sync_dir(&self.full(from));
        sync_dir(&self.full(to));
        self.stat(to)
    }

    /// Whether something can have that name on this drive: known before it's downloaded for nothing.
    pub fn can_be(&self, rel: &Path) -> io::Result<()> {
        match fs::symlink_metadata(self.full(rel)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            Ok(_) => return Ok(()),
            _ => {}
        }
        let name = rel.file_name().unwrap_or_default().to_string_lossy();
        let odd = |c: &char| c.is_control() || "\"*:<>?|\\".contains(*c);
        let odd: String = name.chars().filter(odd).take(20).collect();
        if odd.is_empty() {
            return Ok(());
        }
        // (tried with one that nobody syncs)
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{PART}{}{n}{odd}.part", self.own);
        let at = self.full(&rel.with_file_name(name));
        match File::create_new(&at) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => Err(e),
            _ => match fs::remove_file(&at) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            },
        }
    }

    /// Where a download is written until it's whole: next to where it goes, as only that's sure to be the same drive.
    pub fn part(&self, rel: &Path, tag: &str) -> PathBuf {
        rel.with_file_name(format!("{PART}{}{tag}.part", self.own))
    }

    pub fn remove_part(&self, rel: &Path) -> io::Result<()> {
        self.way(rel)?;
        fs::remove_file(self.full(rel))
    }

    /// Puts a finished file in place. `known`: what may be replaced; anything else that turns out to be there is kept
    /// under another name. `old`: the replaced one goes to the trash instead of away for good.
    pub fn put(
        &self,
        part: &Path,
        rel: &Path,
        known: Option<Stat>,
        mtime: i64,
        old: bool,
    ) -> io::Result<Put> {
        self.way(rel)?;
        let (from, to) = (self.full(part), self.full(rel));
        let f = File::options().write(true).open(&from)?;
        let mut there = fs::symlink_metadata(&to).ok();
        if let Some(m) = there.as_ref().filter(|m| m.is_file()) {
            let _ = f.set_permissions(fs::Permissions::from_mode(m.permissions().mode() & 0o7777));
        }
        if there.is_some() {
            tags(&to, &f);
        }
        if mtime > 0 {
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime as u64);
            f.set_modified(t)?;
        }
        f.sync_all()?;
        // (asked by its open file, not by its name: somebody may put another one there right away)
        let is = || f.metadata().map(|m| Stat::of(&m));
        // (a folder by now, or one that doesn't sync)
        if there.as_ref().is_some_and(|m| m.is_dir()) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        // (from here on it may be the old one that has this name: should the power go, `leftover` finds it)
        let part = from;
        let from = part.with_extension("swap");
        if noreplace(&part, &from).is_err() {
            trash(&from, to.file_name().unwrap_or_default(), &to)?;
            noreplace(&part, &from)?;
        }
        // (nothing here was touched when it can't get its name: it's only a copy of what's online)
        let undone = |e: io::Error| {
            let _ = fs::remove_file(&from);
            Err(e)
        };
        if there.is_none() {
            match noreplace(&from, &to) {
                Ok(()) => {
                    sync_dir(&to);
                    return Ok(Put::Done(is()?));
                }
                // (somebody was quicker)
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return undone(e),
            }
        }
        let mut out = from.clone();
        // (making sure of the new one may have taken a while)
        there = fs::symlink_metadata(&to).ok();
        match exchange(&from, &to) {
            Ok(()) => {}
            Err(e) if unsupported(&e) => {
                // (this drive can't swap: the old one steps aside first)
                out = from.with_extension("old");
                if let Err(e) = noreplace(&to, &out) {
                    return undone(e);
                }
                if let Err(e) = noreplace(&from, &to) {
                    let _ = noreplace(&out, &to);
                    return undone(e);
                }
            }
            Err(e) => return undone(e),
        }
        sync_dir(&to);
        let now = is()?;
        let was = fs::symlink_metadata(&out)?;
        // (its change time is new since the swap, so that was looked at right before)
        let written = known.is_some_and(|k| {
            let was = there.as_ref().map(Stat::of);
            self.steady && was.is_none_or(|w| w.ctime != k.ctime)
        });
        let same = known.is_some_and(|k| {
            let w = Stat::of(&was);
            was.is_file()
                && !written
                && k.size == w.size
                && k.mtime == w.mtime
                && (!self.steady || k.ino == w.ino)
        });
        if !same {
            let copy = self.copy_name(rel, &out)?;
            return Ok(Put::Kept(now, copy));
        }
        // (whoever has it open goes on writing to it: `look_after` sees what comes of that)
        let open = in_use(&out);
        if open == Some(true) && self.steady {
            let was = Stat::of(&was);
            let stem = part.file_stem().unwrap_or_default().to_string_lossy();
            let name = format!("{stem}-{:x}-{:x}.open", was.mtime, was.size);
            if noreplace(&out, &out.with_file_name(&name)).is_ok() {
                let at = rel.with_file_name(name);
                let ctime = self.stat(&at).ok().map(|s| s.ctime);
                self.expect(at, rel.to_path_buf(), ctime);
                return Ok(Put::Done(now));
            }
        }
        let gone = trash_if(old || open != Some(false), &out, &to);
        if old && gone.is_err() {
            return Ok(Put::Kept(now, self.copy_name(rel, &out)?));
        }
        // (it's what was in sync before: there's nothing in it that's nowhere else)
        if gone.is_ok_and(|done| done) {
            return Ok(Put::Done(now));
        }
        fs::remove_file(&out)?;
        Ok(Put::Done(now))
    }

    /// A replaced file that a program may still write to (".open"), and the name it had.
    pub fn expect(&self, at: PathBuf, name: PathBuf, ctime: Option<i64>) {
        let mut all = self.open.lock().unwrap_or_else(|e| e.into_inner());
        if !all.iter().any(|o| o.at == at) {
            all.push(Open { at, name, ctime });
        }
    }

    /// Replaced files that were written to since then get a name of their own beside the new one; those that nobody has
    /// open any more go to the trash. Tells of the first ones, and in which folders something was done.
    pub fn look_after(&self) -> (Vec<(PathBuf, PathBuf)>, Vec<PathBuf>) {
        let (mut kept, mut done) = (Vec::new(), Vec::new());
        let mut all = self.open.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|Open { at, name, ctime }| {
            // (gone, or its folder has another name by now: then it's found when that's looked at)
            let (Ok(()), Ok(is)) = (self.way(at), self.stat(at)) else {
                return false;
            };
            let from = self.full(at);
            // (asked before the look at its date: nobody can open it again)
            let open = in_use(&from) == Some(true);
            let Ok(is) = (if open { Ok(is) } else { self.stat(at) }) else {
                return false;
            };
            let end = format!("-{:x}-{:x}.open", is.mtime, is.size);
            // (some programs put its date back)
            let same = at.to_string_lossy().ends_with(&end) && ctime.is_none_or(|c| c == is.ctime);
            let went = match (same, open) {
                (true, true) => return true,
                (true, false) => trash(
                    &from,
                    name.file_name().unwrap_or_default(),
                    &self.full(name),
                ),
                (false, _) => self
                    .copy_name(name, &from)
                    .map(|copy| kept.push((name.clone(), copy))),
            };
            if went.is_ok() {
                done.extend(at.parent().map(Path::to_path_buf));
            }
            went.is_err()
        });
        (kept, done)
    }

    /// What a power cut in the middle of `put` left behind: "ID-TAG.swap" or "ID-TAG.old", perhaps with something in it
    /// that's nowhere else. `was`: the file it belongs to, as far as that's known, and what was in it.
    pub fn leftover(&self, rel: &Path, was: Option<(&Path, Option<Hash>)>) -> io::Result<()> {
        self.way(rel)?;
        let from = self.full(rel);
        let Some((name, hash)) = was else {
            return self
                .copy_name(&rel.with_file_name("recovered"), &from)
                .map(drop);
        };
        match noreplace(&from, &self.full(name)) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            r => return r,
        }
        match hash.is_some() && Some(self.hash(rel, &|| false)?.0) == hash {
            true => trash(
                &from,
                name.file_name().unwrap_or_default(),
                &self.full(name),
            ),
            false => self.copy_name(name, &from).map(drop),
        }
    }

    /// Gives `from` the name of a kept copy of `rel`, the way the OneDrive client does: "a-pc-safeBackup-0001.txt".
    fn copy_name(&self, rel: &Path, from: &Path) -> io::Result<PathBuf> {
        let name = rel.file_name().unwrap_or_default().as_bytes();
        let dot = name.iter().rposition(|b| *b == b'.').filter(|at| *at > 0);
        let (stem, ext) = name.split_at(dot.unwrap_or(name.len()));
        for n in 1..10_000 {
            let mark = format!("-{}{COPY}{n:04}", self.host);
            let room = 255usize.saturating_sub(mark.len() + ext.len());
            let mut new = cut(stem, room).to_vec();
            new.extend(mark.as_bytes());
            new.extend(ext);
            let to = rel.with_file_name(OsStr::from_bytes(&new));
            match noreplace(from, &self.full(&to)) {
                Ok(()) => return Ok(to),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    /// Into the desktop's trash, a folder with all that's in it.
    pub fn trash(&self, rel: &Path) -> io::Result<()> {
        self.way(rel)?;
        let p = self.full(rel);
        trash(&p, p.file_name().unwrap_or_default(), &p)?;
        sync_dir(&p);
        Ok(())
    }

    /// Takes a folder away that's empty by now.
    pub fn remove_empty(&self, rel: &Path) -> io::Result<()> {
        self.way(rel)?;
        fs::remove_dir(self.full(rel))
    }
}

pub fn changing() -> io::Error {
    io::Error::new(io::ErrorKind::ResourceBusy, "it's being written to")
}

pub fn is_changing(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::ResourceBusy
}

pub fn hash_of(f: &mut dyn Read, stop: &dyn Fn() -> bool) -> io::Result<Hash> {
    let mut h = Sha1::new();
    let mut piece = vec![0; 256 << 10];
    loop {
        if stop() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match f.read(&mut piece) {
            Ok(0) => return Ok(h.finalize().into()),
            Ok(n) => h.update(&piece[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// The start of a name, never half a letter.
fn cut(name: &[u8], most: usize) -> &[u8] {
    if name.len() <= most {
        return name;
    }
    let mut at = most;
    while at > 0 && name[at] & 0xC0 == 0x80 {
        at -= 1;
    }
    &name[..at]
}

fn host() -> String {
    let name = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let name: String = name
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(40)
        .collect();
    match name.is_empty() {
        true => "pc".into(),
        false => name,
    }
}

/// Takes over what programs attached to a file: tags, ratings, comments. (As far as this drive does that.)
fn tags(from: &Path, to: &File) {
    use std::os::fd::AsRawFd;
    let Ok(c) = CString::new(from.as_os_str().as_bytes()) else {
        return;
    };
    let mut names = vec![0u8; 64 << 10];
    // SAFETY: a valid C string and a buffer as long as said
    let n = unsafe { libc::llistxattr(c.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    names.truncate(n.max(0) as usize);
    for name in names.split(|b| *b == 0).filter(|n| n.starts_with(b"user.")) {
        let Ok(name) = CString::new(name) else {
            continue;
        };
        let mut value = vec![0u8; 64 << 10];
        // SAFETY: valid C strings, and buffers as long as said
        unsafe {
            let (at, long) = (value.as_mut_ptr().cast(), value.len());
            let n = libc::lgetxattr(c.as_ptr(), name.as_ptr(), at, long);
            if n >= 0 {
                value.truncate(n as usize);
                let (at, long) = (value.as_ptr().cast(), value.len());
                libc::fsetxattr(to.as_raw_fd(), name.as_ptr(), at, long, 0);
            }
        }
    }
}

fn steady(p: &Path) -> bool {
    let at = p.ancestors().find(|p| p.exists()).unwrap_or(p);
    let Ok(c) = CString::new(at.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c is a valid C string and st a writable statfs for the call
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
        return false;
    }
    // ext4, btrfs, xfs, tmpfs, f2fs, zfs, bcachefs, overlayfs
    [
        0xEF53,
        0x9123_683E,
        0x5846_5342,
        0x0102_1994,
        0xF2F5_2010,
        0x2FC1_2FC1,
        0xCA45_1A4E,
        0x794C_7630u32,
    ]
    .contains(&(st.f_type as u32))
}

fn unsupported(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
    )
}

pub(crate) fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
    };
    let (a, b) = (c(a)?, c(b)?);
    // SAFETY: both paths are NUL-terminated and live for the call
    let rc = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_EXCHANGE,
        )
    };
    match rc {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// `rename_noreplace`, also on drives that don't know it (there with a look first).
pub(crate) fn noreplace(from: &Path, to: &Path) -> io::Result<()> {
    match rename_noreplace(from, to) {
        Err(e) if unsupported(&e) => match fs::symlink_metadata(to) {
            Ok(_) => Err(io::ErrorKind::AlreadyExists.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::rename(from, to),
            Err(e) => Err(e),
        },
        r => r,
    }
}

/// So that the name survives a power cut too.
/// Whether some program has it open. None: this drive can't tell, or the file is somebody else's.
fn in_use(p: &Path) -> Option<bool> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let mut how = File::options();
    let f = how.read(true).custom_flags(libc::O_NONBLOCK).open(p).ok()?;
    // (only given when nobody else has it open)
    // SAFETY: f is open, and the call takes plain numbers. (What it gives goes with `f`)
    match unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETLEASE, libc::F_WRLCK) } {
        0 => Some(false),
        _ => match io::Error::last_os_error().raw_os_error() {
            Some(libc::EAGAIN) => Some(true),
            _ => None,
        },
    }
}

/// Whether it was put there.
fn trash_if(yes: bool, p: &Path, was: &Path) -> io::Result<bool> {
    match yes {
        true => trash(p, was.file_name().unwrap_or_default(), was).map(|_| true),
        false => Ok(false),
    }
}

fn sync_dir(p: &Path) {
    if let Some(d) = p.parent().and_then(|d| File::open(d).ok()) {
        let _ = d.sync_all();
    }
}

/// The desktop's trash, by its own rules (freedesktop.org): the one at home, or the drive's own.
fn trash(p: &Path, name: &OsStr, was: &Path) -> io::Result<()> {
    let dev = fs::symlink_metadata(p)?.dev();
    let home = drivedeck_core::core::data_home().join("Trash");
    fs::create_dir_all(&home)?;
    if fs::metadata(&home)?.dev() == dev {
        return into(&home, p, name, was);
    }
    // the top of its drive
    let mut top = p
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .canonicalize()?;
    while let Some(up) = top.parent() {
        if fs::metadata(up)?.dev() != dev {
            break;
        }
        top = up.to_path_buf();
    }
    // SAFETY: getuid can't fail
    let uid = unsafe { libc::getuid() };
    let shared = top.join(".Trash");
    let shared_fine = fs::symlink_metadata(&shared)
        .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o1000 != 0);
    let own = match shared_fine {
        true => shared.join(uid.to_string()),
        false => top.join(format!(".Trash-{uid}")),
    };
    let tried =
        drivedeck_core::core::create_private_dir(&own).and_then(|_| into(&own, p, name, was));
    match tried {
        Ok(()) => Ok(()),
        // (a drive on which nothing can be made at the top: over to the one at home)
        Err(_) => across(&home, p, name, was),
    }
}

fn into(trash: &Path, p: &Path, name: &OsStr, was: &Path) -> io::Result<()> {
    let (to, info) = claim(trash, name, was)?;
    match noreplace(p, &to) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(info);
            Err(e)
        }
    }
}

/// Only single files are copied over: a folder is taken file by file then.
fn across(trash: &Path, p: &Path, name: &OsStr, was: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(p)?.is_file() {
        return Err(io::ErrorKind::CrossesDevices.into());
    }
    let before = Stat::of(&fs::symlink_metadata(p)?);
    let (to, info) = claim(trash, name, was)?;
    let done = (|| {
        fs::copy(p, &to)?;
        File::open(&to)?.sync_all()?;
        match Stat::of(&fs::symlink_metadata(p)?) == before {
            true => fs::remove_file(p),
            false => Err(changing()),
        }
    })();
    if done.is_err() {
        let _ = fs::remove_file(&to);
        let _ = fs::remove_file(info);
    }
    done
}

/// A free name in the trash, with the note that says where it came from.
fn claim(trash: &Path, name: &OsStr, was: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let (files, infos) = (trash.join("files"), trash.join("info"));
    fs::create_dir_all(&files)?;
    fs::create_dir_all(&infos)?;
    let from: String = was
        .as_os_str()
        .as_bytes()
        .iter()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                (*b as char).to_string()
            }
            b => format!("%{b:02X}"),
        })
        .collect();
    let base = cut(name.as_bytes(), 230);
    for n in 1..100_000 {
        let mut one = base.to_vec();
        if n > 1 {
            one.extend(format!(".{n}").as_bytes());
        }
        let to = files.join(OsStr::from_bytes(&one));
        one.extend(b".trashinfo");
        let info = infos.join(OsStr::from_bytes(&one));
        if fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        match File::options().write(true).create_new(true).open(&info) {
            Ok(mut f) => {
                write!(
                    f,
                    "[Trash Info]\nPath={from}\nDeletionDate={}\n",
                    now_text()
                )?;
                return Ok((to, info));
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// "2026-12-24T16:30:00", in the user's own time
pub fn now_text() -> String {
    // SAFETY: both are plain C calls that write into tm
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn folder(name: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let base = ["/dev/shm", "/tmp"]
            .iter()
            .find(|p| Path::new(p).is_dir())
            .unwrap();
        let d = PathBuf::from(base).join(format!("dd-sync-{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn never() -> bool {
        false
    }

    #[test]
    fn a_file_is_only_replaced_when_its_the_known_one() {
        let d = folder("put");
        let k = Disk::new(&d);
        let (a, part) = (Path::new("a.txt"), k.part(Path::new("a.txt"), "1"));
        let bring = |text: &str| fs::write(k.full(&part), text).unwrap();
        bring("one");
        let Put::Done(one) = k.put(&part, a, None, 1_000_000_000, false).unwrap() else {
            panic!()
        };
        assert_eq!((one.seconds(), one.size), (1_000_000_000, 3));
        bring("two");
        let Put::Done(two) = k.put(&part, a, Some(one), 5, false).unwrap() else {
            panic!()
        };
        assert_eq!(
            k.hash(a, &never).unwrap(),
            (hash_of(&mut &b"two"[..], &never).unwrap(), two)
        );
        // somebody writes to it meanwhile, or makes one where none was
        fs::write(d.join("a.txt"), "mine!").unwrap();
        for known in [Some(two), None] {
            bring("server");
            let Put::Kept(_, copy) = k.put(&part, a, known, 5, false).unwrap() else {
                panic!()
            };
            assert!(crate::scope::is_copy(copy.to_str().unwrap()));
            assert_eq!(fs::read(d.join("a.txt")).unwrap(), b"server");
            let was = if known.is_some() { "mine!" } else { "server" };
            assert_eq!(fs::read(d.join(copy)).unwrap(), was.as_bytes());
        }
        assert!(!k.full(&part).exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn nothing_goes_through_a_link() {
        let (d, out) = (folder("link"), folder("outside"));
        std::os::unix::fs::symlink(&out, d.join("l")).unwrap();
        let k = Disk::new(&d);
        assert!(k.make_dir(Path::new("l/x")).is_err());
        assert!(k.make_dir(Path::new("../x")).is_err());
        assert!(k.trash(Path::new("l/x")).is_err());
        assert_eq!(k.list(Path::new("")).unwrap()[0].what, What::Other);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        fs::remove_dir_all(d).unwrap();
        fs::remove_dir_all(out).unwrap();
    }

    #[test]
    fn long_names_are_cut_between_letters() {
        assert_eq!(cut("aé".as_bytes(), 2), b"a");
        let d = folder("long");
        let k = Disk::new(&d);
        let name = format!("{}.txt", "é".repeat(125));
        fs::write(d.join(&name), "x").unwrap();
        fs::write(d.join(".~dd-1.part"), "y").unwrap();
        let Put::Kept(_, copy) = k
            .put(Path::new(".~dd-1.part"), Path::new(&name), None, 0, false)
            .unwrap()
        else {
            panic!()
        };
        assert!(copy.to_str().unwrap().ends_with("-safeBackup-0001.txt"));
        fs::remove_dir_all(d).unwrap();
    }
}
