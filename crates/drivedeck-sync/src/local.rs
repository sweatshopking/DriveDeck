//! The synced folder on this computer. Nothing in here unlinks a file that someone may still want: what's replaced
//! is looked at once it's out, and what's deleted goes to the desktop's trash.

use crate::gate::Fate;
use crate::names::{self, fold};
use crate::scope::{COPY, PART};
use drivedeck_core::core::rename_noreplace;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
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
            // (NTFS has 1601 for a file without a date: the first one that fits is 1677)
            mtime: m
                .mtime()
                .saturating_mul(1_000_000_000)
                .saturating_add(m.mtime_nsec()),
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
    /// It's there, and can't be looked at: a drive whose program crashed, say
    Dark,
}

/// Folders, and the names in them, both as one writes them and as the drive has them (None: it can't be read)
pub type Lists = HashMap<PathBuf, Option<HashMap<String, OsString>>>;

#[derive(Clone, Debug)]
pub struct Found {
    pub name: OsString,
    pub what: What,
    pub stat: Stat,
    pub dev: u64,
    /// Why it can't be looked at
    pub why: Option<io::ErrorKind>,
}

pub struct Disk {
    pub root: PathBuf,
    /// File numbers and change times mean something on this drive. (On FAT, NTFS, and network drives they can be
    /// others after every start.)
    pub steady: bool,
    /// What this account's half-finished files start with, after `PART`
    pub own: String,
    /// Nothing can be attached to a folder on this drive (exFAT; set by tests)
    pub plain: bool,
    /// What kind of drive that is
    kind: u32,
    host: String,
    /// Replaced files that some program still has open
    open: Mutex<Vec<Open>>,
    /// By drive: whether two files really change places there
    swaps: Mutex<HashMap<u64, bool>>,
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
            steady: steady(kind(root)),
            own: String::new(),
            plain: false,
            kind: kind(root),
            host: host(),
            open: Mutex::default(),
            swaps: Mutex::default(),
        }
    }

    /// Another drive is there by now, of another kind: what was found out about it isn't so any more.
    pub fn other_kind(&self) -> bool {
        self.kind != kind(&self.root)
    }

    pub fn full(&self, rel: &Path) -> PathBuf {
        match rel.as_os_str().is_empty() {
            true => self.root.clone(),
            false => self.root.join(rel),
        }
    }

    /// What's in a folder. (If nothing in it may be looked at, the whole folder is unknown: it isn't gone.)
    pub fn list(&self, rel: &Path) -> io::Result<Vec<Found>> {
        let mut out = Vec::new();
        for e in fs::read_dir(self.full(rel))? {
            let e = e?;
            let m = match e.path().symlink_metadata() {
                Ok(m) => m,
                // (deleted just now)
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Err(e),
                Err(why) => {
                    out.push(Found {
                        name: e.file_name(),
                        what: What::Dark,
                        stat: Stat::default(),
                        dev: 0,
                        why: Some(why.kind()),
                    });
                    continue;
                }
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
                why: None,
            });
        }
        Ok(out)
    }

    /// What tells this folder from another one at the same place: the drive that's meant to be there may be away.
    pub fn number(&self) -> io::Result<String> {
        self.number_of(Path::new(""))
    }

    /// The same for a drive that's mounted inside.
    pub fn number_of(&self, rel: &Path) -> io::Result<String> {
        let c = CString::new(self.full(rel).as_os_str().as_bytes())?;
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
        let mut of = format!("{:x}{:08x}", of[0], of[1]);
        // (where there's no such number: when the folder was made. Not the link that may lead to it)
        if of.bytes().all(|b| b == b'0')
            && let Ok(born) = fs::metadata(self.full(rel))?.created()
            && let Ok(t) = born.duration_since(std::time::UNIX_EPOCH)
        {
            of = format!("{:x}", t.as_nanos());
        }
        Ok(match steady(kind) {
            true => format!("{kind:x} {of} {}", self.stat(rel)?.ino),
            false => format!("{kind:x}"),
        })
    }

    /// A mark on the folder itself that changes with each sync: an older copy of the drive has an older one. None: it has
    /// none, or this drive can't have one.
    pub fn token(&self) -> Option<String> {
        let is = self.attached().or_else(|| self.written()?.ok())?;
        (!is.is_empty()).then_some(is)
    }

    /// Whether that mark is only there in part, after a power cut or on a stick that was pulled out: then it says nothing.
    pub(crate) fn half_marked(&self) -> bool {
        self.attached().is_none() && matches!(self.written(), Some(Err(())))
    }

    /// The mark in a file, if it's all there: it ends with the line.
    fn written(&self) -> Option<Result<String, ()>> {
        let is = fs::read(self.full(Path::new(&self.mark_file()))).ok()?;
        let is = String::from_utf8(is).ok();
        let is = is.and_then(|t| Some(t.strip_suffix('\n')?.to_string()));
        let whole = |t: &String| !t.is_empty() && t.bytes().all(|b| b.is_ascii_hexdigit());
        Some(is.filter(whole).ok_or(()))
    }

    fn attached(&self) -> Option<String> {
        let (at, name) = self.token_at()?;
        let mut is = [0u8; 64];
        // SAFETY: valid C strings, and a buffer as long as said
        let n = unsafe { libc::getxattr(at.as_ptr(), name.as_ptr(), is.as_mut_ptr().cast(), 64) };
        let is = is.get(..usize::try_from(n).ok()?)?;
        String::from_utf8(is.to_vec()).ok()
    }

    /// Where nothing can be attached to a folder: a small hidden file in it.
    pub(crate) fn mark_file(&self) -> String {
        format!("{PART}{}mark", self.on_this_computer())
    }

    pub fn set_token(&self, to: &str) -> bool {
        if let Some((at, name)) = self.token_at() {
            let (from, long) = (to.as_ptr().cast(), to.len());
            // SAFETY: as above
            if unsafe { libc::setxattr(at.as_ptr(), name.as_ptr(), from, long, 0) } == 0 {
                // (after a power cut it mustn't be an older one than the record knows of)
                let _ = File::open(&self.root).and_then(|d| d.sync_all());
                return true;
            }
        }
        let at = self.full(Path::new(&self.mark_file()));
        let there = fs::symlink_metadata(&at);
        if there.is_ok_and(|m| !m.is_file()) {
            return false;
        }
        // (beside it first, so that there's always a whole one)
        let new = at.with_file_name(format!("{}.new-mark", self.mark_file()));
        let put = || -> io::Result<()> {
            let mut f = File::create(&new)?;
            f.write_all(format!("{to}\n").as_bytes())?;
            f.sync_all()?;
            fs::rename(&new, &at)
        };
        let done = put();
        if done.is_err() {
            let _ = fs::remove_file(&new);
        }
        sync_dir(&at);
        done.is_ok()
    }

    /// Another system on this computer, or another computer with this drive, has its own.
    fn on_this_computer(&self) -> String {
        let id = fs::read("/etc/machine-id").unwrap_or_default();
        Sha1::digest(id)[..4]
            .iter()
            .fold(self.own.clone(), |a, b| format!("{a}{b:02x}"))
    }

    fn token_at(&self) -> Option<(CString, CString)> {
        if self.plain {
            return None;
        }
        let at = CString::new(self.root.as_os_str().as_bytes()).ok()?;
        let id = self.on_this_computer();
        let name = CString::new(format!("user.drivedeck.{id}")).ok()?;
        Some((at, name))
    }

    /// What tells a file from others on this drive: its number, or for want of one that lasts, what else is known of it.
    pub fn mark(&self, s: &Stat) -> u64 {
        match self.steady {
            true => s.ino,
            false => (s.mtime as u64).rotate_left(20) ^ s.size,
        }
    }

    /// That it's there is on the drive for good, too: on a stick that's pulled out it could be gone again, and it must not
    /// look as if somebody had deleted it.
    pub fn stays(&self, rel: &Path) {
        let mut at = self.full(rel);
        while at.starts_with(&self.root) && at != self.root {
            sync_dir(&at);
            at.pop();
        }
    }

    pub fn stat(&self, rel: &Path) -> io::Result<Stat> {
        // (the synced folder itself may be a link: it's the folder to which that leads)
        let m = match rel.as_os_str().is_empty() {
            true => fs::metadata(&self.root),
            false => fs::symlink_metadata(self.full(rel)),
        };
        m.map(|m| Stat::of(&m))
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

    /// Whether there's anything with this name, however that's written on the drive. When nobody can say, there is. `lists`:
    /// what's in the folders that were read for this already.
    pub fn is_there(&self, path: &str, lists: &mut Lists) -> bool {
        let mut at = self.root.clone();
        for name in path.split('/') {
            let next = at.join(name);
            match fs::symlink_metadata(&next) {
                Ok(_) => at = next,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let list = lists.entry(at.clone()).or_insert_with_key(|at| {
                        let all = fs::read_dir(at).ok()?;
                        let all = all.filter_map(|e| Some(e.ok()?.file_name()));
                        let all = all.map(|n| (names::composed(&n.to_string_lossy()), n));
                        Some(all.collect())
                    });
                    match list.as_ref().map(|l| l.get(name)) {
                        None => return true,
                        Some(Some(n)) => at.push(n),
                        Some(None) => return false,
                    }
                }
                Err(_) => return true,
            }
        }
        true
    }

    /// Reads a file and says what it is, if nobody wrote to it meanwhile.
    pub fn hash(&self, rel: &Path, stop: &dyn Fn() -> bool) -> io::Result<(Hash, Stat)> {
        let mut f = File::open(self.full(rel))?;
        // (what a program writes through a mapping only gives the file a new date after what's there went to the drive)
        // SAFETY: f is open, and the call takes plain numbers
        unsafe {
            let all = libc::SYNC_FILE_RANGE_WAIT_BEFORE
                | libc::SYNC_FILE_RANGE_WRITE
                | libc::SYNC_FILE_RANGE_WAIT_AFTER;
            libc::sync_file_range(f.as_raw_fd(), 0, 0, all)
        };
        let was = Stat::of(&f.metadata()?);
        let h = hash_of(&mut f, stop)?;
        match self.stat(rel)? == was {
            true => Ok((h, was)),
            false => Err(changing()),
        }
    }

    /// A number for the drive that holds `rel`.
    pub fn drive_of(&self, rel: &Path) -> u64 {
        let p = self.full(rel.parent().unwrap_or(Path::new("")));
        fs::metadata(p).map_or(0, |m| m.dev())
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

    /// Whether two names are the same thing, as they only differ in capital letters and this drive ignores that.
    pub fn one_thing(&self, a: &Path, b: &Path) -> bool {
        let low = |p: &Path| fold(&p.to_string_lossy());
        let ino = |p: &Path| self.stat(p).ok().map(|s| s.ino);
        // (some drives give each name a number of its own. There the list tells: one of the two isn't in it)
        let only = || {
            let all = fs::read_dir(self.full(b.parent()?)).ok()?;
            let is = |e: &fs::DirEntry| {
                let low = fold(&e.file_name().to_string_lossy());
                Some(low) == b.file_name().map(|n| fold(&n.to_string_lossy()))
            };
            Some(all.flatten().filter(is).count() == 1)
        };
        let both = ino(a).is_some() && ino(b).is_some();
        a != b && low(a) == low(b) && both && (ino(a) == ino(b) || only() == Some(true))
    }

    /// Whether something can have that name on this drive: known before it's downloaded for nothing.
    pub fn can_be(&self, rel: &Path) -> io::Result<()> {
        match fs::symlink_metadata(self.full(rel)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            Ok(_) => return Ok(()),
            _ => {}
        }
        let end = rel.file_name().is_some_and(crate::gate::loses_its_end);
        let name = rel.file_name().unwrap_or_default().to_string_lossy();
        let odd = |c: &char| c.is_control() || "\"*:<>?|\\".contains(*c);
        let odd: String = name.chars().filter(odd).take(20).collect();
        if odd.is_empty() && !end {
            return Ok(());
        }
        // (tried with one that nobody syncs)
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let end = &name[name.trim_end_matches(['.', ' ']).len()..];
        let own = format!("{PART}{}{n}{odd}.part{end}", self.own);
        let at = self.full(&rel.with_file_name(&own));
        match File::create_new(&at) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        // (FAT leaves dots and spaces off the end: it would be another name)
        let there = |d: fs::ReadDir| d.flatten().any(|e| e.file_name() == own[..]);
        let kept = end.is_empty() || at.parent().is_none_or(|d| fs::read_dir(d).is_ok_and(there));
        match fs::remove_file(&at) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ if !kept => Err(io::ErrorKind::InvalidFilename.into()),
            _ => Ok(()),
        }
    }

    /// Where a download is written until it's whole: next to where it goes, as only that's sure to be the same drive.
    pub fn part(&self, rel: &Path, tag: &str) -> PathBuf {
        rel.with_file_name(format!("{PART}{}{tag}.part", self.own))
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
        // (not to write to it: when that's closed, the watch would take it for somebody's edit)
        let f = File::open(&from)?;
        let mut there = fs::symlink_metadata(&to).ok();
        if there.is_some() {
            tags(&to, &f);
        }
        if mtime > 0 {
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime as u64);
            f.set_modified(t)?;
        }
        f.sync_all()?;
        // (asked by its open file, not by its name: somebody may put another one there right away. And as soon as it has
        // its name, some program may write to it: then it's not what came)
        let came = Stat::of(&f.metadata()?);
        let is = || {
            f.metadata().map(|m| match Stat::of(&m) {
                s if (s.size, s.mtime) == (came.size, came.mtime) => s,
                _ => came,
            })
        };
        // (a folder by now, or one that doesn't sync)
        if there.as_ref().is_some_and(|m| m.is_dir()) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        // (from here on it may be the old one that has this name: should the power go, `leftover` finds it. So it does with one
        // that's still there)
        let part = from;
        let from = part.with_extension("swap");
        noreplace(&part, &from).map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => changing(),
            _ => e,
        })?;
        // (only now: until it has its name somebody has to be able to go on with it)
        let rights = f.metadata()?.permissions();
        if let Some(m) = there.as_ref().filter(|m| m.is_file()) {
            let _ = f.set_permissions(fs::Permissions::from_mode(m.permissions().mode() & 0o7777));
        }
        // (nothing here was touched when it can't get its name: it's only a copy of what's online)
        let undone = |e: io::Error| {
            let _ = f.set_permissions(rights.clone());
            self.not_yet(&from, &part);
            Err(e)
        };
        if there.is_none() {
            match noreplace(&from, &to) {
                Ok(()) => {
                    let now = is()?;
                    sync_dir(&to);
                    return Ok(Put::Done(now));
                }
                // (somebody was quicker)
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return undone(e),
            }
        }
        let mut out = from.clone();
        // (making sure of the new one may have taken a while)
        there = fs::symlink_metadata(&to).ok();
        let swapped = match self.swaps(&from) {
            true => exchange(&from, &to),
            false => Err(io::Error::from_raw_os_error(libc::ENOSYS)),
        };
        match swapped {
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
        let now = is()?;
        sync_dir(&to);
        // (its change time is new since the swap, so that was looked at right before)
        let written = known.is_some_and(|k| {
            let was = there.as_ref().map(Stat::of);
            self.steady && was.is_none_or(|w| w.ctime != k.ctime)
        });
        Ok(
            match self.replaced(&out, rel, known.filter(|_| !written), old)? {
                Fate::Kept(copy) => Put::Kept(now, copy),
                Fate::Gone | Fate::Open => Put::Done(now),
            },
        )
    }

    /// Whether two files really change places on the drive that `beside` is on. (`exfat-fuse` says so, and only puts one
    /// over the other: the other one is nowhere then.) Tried once with two that nobody needs.
    fn swaps(&self, beside: &Path) -> bool {
        let Ok(dev) = fs::symlink_metadata(beside).map(|m| m.dev()) else {
            return false;
        };
        if self.steady && fs::metadata(&self.root).is_ok_and(|r| r.dev() == dev) {
            return true;
        }
        let mut all = self.swaps.lock().unwrap_or_else(|e| e.into_inner());
        *all.entry(dev).or_insert_with(|| {
            let [a, b] = ["a", "b"]
                .map(|n| beside.with_file_name(format!("{PART}{}swap {n}.part", self.own)));
            let made = [(&a, "a"), (&b, "b")].map(|(p, t)| fs::write(p, t).is_ok());
            let is = |p: &Path, t: &str| fs::read(p).is_ok_and(|x| x == t.as_bytes());
            let fine = made == [true; 2] && exchange(&a, &b).is_ok() && is(&a, "b") && is(&b, "a");
            let _ = (fs::remove_file(&a), fs::remove_file(&b));
            fine
        })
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
            let open = crate::gate::in_use(&from) == Some(true);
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
                )
                .map(drop),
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
    /// that's nowhere else. `was`: the file it belongs to, as far as that's known, and what was in it. Tells the name it was
    /// given when it had to be kept as a copy.
    pub fn leftover(
        &self,
        rel: &Path,
        was: Option<(&Path, Option<Hash>)>,
    ) -> io::Result<Option<PathBuf>> {
        self.way(rel)?;
        let from = self.full(rel);
        let Some((name, hash)) = was else {
            return self
                .copy_name(&rel.with_file_name("recovered"), &from)
                .map(Some);
        };
        match noreplace(&from, &self.full(name)) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            r => return r.map(|_| None),
        }
        let (is, was) = self.hash(rel, &|| false)?;
        // (whoever still has it open goes on writing to it)
        let open = crate::gate::in_use(&from) == Some(true);
        let same = Some(is) == hash && self.stat(rel)? == was;
        if same && open && self.wait_for(&from, name, &was) {
            return Ok(None);
        }
        match same {
            true => trash(
                &from,
                name.file_name().unwrap_or_default(),
                &self.full(name),
            )
            .map(|_| None),
            false => self.copy_name(name, &from).map(Some),
        }
    }

    /// Gives `from` the name of a kept copy of `rel`, the way the OneDrive client does: "a-pc-safeBackup-0001.txt".
    pub(crate) fn copy_name(&self, rel: &Path, from: &Path) -> io::Result<PathBuf> {
        let name = rel.file_name().unwrap_or_default();
        // (an encrypted folder may take less)
        let mut most = 250;
        for n in 1..10_000 {
            let mark = format!("-{}{COPY}{n:04}", self.host);
            let to = rel.with_file_name(names::marked_within(name, &mark, false, most));
            match noreplace(from, &self.full(&to)) {
                Ok(()) => return Ok(to),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) if e.kind() == io::ErrorKind::InvalidFilename && most > 140 => most = 140,
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }
}

pub fn changing() -> io::Error {
    io::Error::new(io::ErrorKind::ResourceBusy, "it's being written to")
}

pub fn is_changing(e: &io::Error) -> bool {
    // (not when the system says so: then something holds it, like a program on another computer)
    e.kind() == io::ErrorKind::ResourceBusy && e.raw_os_error().is_none()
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

/// This computer's name, as it stands in the name of a kept copy
pub fn host() -> String {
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

fn steady(kind: u32) -> bool {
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
    .contains(&kind)
}

/// The kind of file system that's there, by its number; 0: that can't be told.
fn kind(p: &Path) -> u32 {
    let at = p.ancestors().find(|p| p.exists()).unwrap_or(p);
    let Ok(c) = CString::new(at.as_os_str().as_bytes()) else {
        return 0;
    };
    // SAFETY: c is a valid C string and st a writable statfs for the call
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    match unsafe { libc::statfs(c.as_ptr(), &mut st) } {
        0 => st.f_type as u32,
        _ => 0,
    }
}

fn unsupported(e: &io::Error) -> bool {
    matches!(
        e.raw_os_error(),
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
    )
}

/// Two files take each other's place.
pub fn exchange(a: &Path, b: &Path) -> io::Result<()> {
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
            // (a second name first, if it can have one: that's never put over something that came there just now)
            Err(e) if e.kind() == io::ErrorKind::NotFound => match second_name(from, to) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
                Err(_) => fs::rename(from, to),
                Ok(()) => Disk::drop_second(from, to),
            },
            Err(e) => Err(e),
        },
        r => r,
    }
}

fn second_name(from: &Path, to: &Path) -> io::Result<()> {
    match fs::symlink_metadata(from)?.is_file() {
        true => fs::hard_link(from, to),
        false => Err(io::ErrorKind::Unsupported.into()),
    }
}

/// So that the name survives a power cut too.
pub(crate) fn sync_dir(p: &Path) {
    if let Some(d) = p.parent().and_then(|d| File::open(d).ok()) {
        let _ = d.sync_all();
    }
}

/// The desktop's trash, by its own rules (freedesktop.org): the one at home, or the drive's own.
/// Tells where it is in there, and the note that goes with it.
pub(crate) fn trash(p: &Path, name: &OsStr, was: &Path) -> io::Result<(PathBuf, PathBuf)> {
    // (its own place, wherever it's a link to: a link isn't followed)
    let up = p.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let dev = (fs::symlink_metadata(p)?.dev(), mounted_at(up));
    let home = drivedeck_core::core::data_home().join("Trash");
    fs::create_dir_all(&home)?;
    if (fs::metadata(&home)?.dev(), mounted_at(&home)) == dev {
        return into(&home, p, name, was);
    }
    // the top of its drive
    let mut top = up.canonicalize()?;
    while let Some(up) = top.parent() {
        if (fs::metadata(up)?.dev(), mounted_at(up)) != dev {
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
        Ok(at) => Ok(at),
        // (a drive on which nothing can be made at the top: over to the one at home)
        Err(_) => across(&home, p, name, was),
    }
}

/// The number of the mount that a folder is in. A drive can be mounted in two places: nothing moves from one to the other
/// then. 0: this Linux doesn't tell.
fn mounted_at(dir: &Path) -> u64 {
    let Ok(c) = CString::new(dir.as_os_str().as_bytes()) else {
        return 0;
    };
    // SAFETY: c is a valid C string and st a writable statx for the call
    unsafe {
        let mut st: libc::statx = std::mem::zeroed();
        let rc = libc::statx(libc::AT_FDCWD, c.as_ptr(), 0, libc::STATX_MNT_ID, &mut st);
        match rc == 0 && st.stx_mask & libc::STATX_MNT_ID != 0 {
            true => st.stx_mnt_id,
            false => 0,
        }
    }
}

fn into(trash: &Path, p: &Path, name: &OsStr, was: &Path) -> io::Result<(PathBuf, PathBuf)> {
    let (to, info) = claim(trash, name, was)?;
    match noreplace(p, &to) {
        Ok(()) => Ok((to, info)),
        Err(e) => {
            let _ = fs::remove_file(info);
            Err(e)
        }
    }
}

/// Only single files are copied over: a folder is taken file by file then.
fn across(trash: &Path, p: &Path, name: &OsStr, was: &Path) -> io::Result<(PathBuf, PathBuf)> {
    if !fs::symlink_metadata(p)?.is_file() {
        return Err(io::ErrorKind::CrossesDevices.into());
    }
    let before = Stat::of(&fs::symlink_metadata(p)?);
    let (to, info) = claim(trash, name, was)?;
    let done = (|| {
        fs::copy(p, &to)?;
        let there = File::options().write(true).open(&to)?;
        // (with its date: that's what it's known by afterwards)
        there.set_modified(fs::symlink_metadata(p)?.modified()?)?;
        there.sync_all()?;
        match Stat::of(&fs::symlink_metadata(p)?) == before {
            true => fs::remove_file(p),
            false => Err(changing()),
        }
    })();
    if done.is_err() {
        let _ = fs::remove_file(&to);
        let _ = fs::remove_file(&info);
    }
    done.map(|_| (to, info))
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
    let base = names::cut(name.as_bytes(), 230);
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
        // (DD_ON: a drive of some other kind to try it all on)
        let on = std::env::var("DD_ON").ok();
        let some = ["/dev/shm", "/tmp"].map(String::from);
        let base = on.into_iter().chain(some).find(|p| Path::new(p).is_dir());
        let d =
            PathBuf::from(base.unwrap()).join(format!("dd-sync-{name}-{}-{n}", std::process::id()));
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
        assert!(k.drop_open(Path::new("l/x")).is_err());
        assert_eq!(k.list(Path::new("")).unwrap()[0].what, What::Other);
        assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        fs::remove_dir_all(d).unwrap();
        fs::remove_dir_all(out).unwrap();
    }

    #[test]
    fn long_names_are_cut_between_letters() {
        assert_eq!(names::cut("aé".as_bytes(), 2), b"a");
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
