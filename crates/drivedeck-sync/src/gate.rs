//! The one way out: whatever this program takes away from the synced folder goes through here, and nothing else in it
//! removes, replaces, or trashes a file.
//!
//! Each way out needs to be told what is known of the file, looks for itself right before and right after, asks whether
//! a program has it open, and says what became of it. When it isn't sure, the file stays, or a copy of it does.

use crate::local::{Disk, Stat, changing, noreplace, trash};
use crate::scope::PART;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Whether something is what was known before, whatever its name is now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Is {
    Same,
    Another,
    /// Nobody can say: then nothing may be deleted for it
    Unsure,
}

/// What became of a file that had to make place.
#[must_use]
#[derive(Debug, PartialEq)]
pub enum Fate {
    /// It's in the trash, or nothing in it was only there
    Gone,
    /// A program has it open: it's kept, hidden, till that's done (see `Disk::look_after`)
    Open,
    /// It wasn't what was known: it has this name now
    Kept(PathBuf),
}

impl Disk {
    /// Is what's at `at` the thing that `was` tells of? (A number is given out again as soon as its file is deleted.)
    pub fn is(&self, was: &Stat, at: &Path) -> Is {
        let Ok(m) = fs::symlink_metadata(self.full(at)) else {
            return Is::Another;
        };
        let now = Stat::of(&m);
        if !self.steady {
            // (a folder has nothing that would tell)
            return match (m.is_dir(), now.size == was.size && now.mtime == was.mtime) {
                (true, _) => Is::Unsure,
                (_, true) => Is::Same,
                _ => Is::Another,
            };
        }
        if now.ino != was.ino {
            return Is::Another;
        }
        let born = m.created().ok();
        let born = born.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        match born.map(|b| b.as_nanos() as i64) {
            Some(b) if was.ctime > 0 && b <= was.ctime => Is::Same,
            // (made after the other was last seen. If its clock makes any sense, that is)
            Some(b) if was.ctime > 0 && b <= now.ctime => Is::Another,
            _ => Is::Unsure,
        }
    }

    /// Only a download of our own that isn't finished: there's never anything of a person's in it.
    pub fn drop_half(&self, rel: &Path) -> io::Result<()> {
        let name = rel.file_name().unwrap_or_default().to_string_lossy();
        if !name.starts_with(&format!("{PART}{}", self.own)) || !name.ends_with(".part") {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.way(rel)?;
        fs::remove_file(self.full(rel))
    }

    /// The same for one that's whole and couldn't get its name: it's still only a copy of what's online. It waits as `part`.
    pub(crate) fn not_yet(&self, full: &Path, part: &Path) {
        if noreplace(full, part).is_err() {
            let _ = fs::remove_file(full);
        }
    }

    /// `from` is the second name of a file that just got another one. On a drive that knows no "only if": something else may
    /// have been put there right now.
    pub(crate) fn drop_second(from: &Path, to: &Path) -> io::Result<()> {
        let is = fs::symlink_metadata(to)?;
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mid = from.with_file_name(format!("{PART}{}-{n}.swap", std::process::id()));
        // (not every network drive gives both names one number)
        let like = |m: &fs::Metadata| (m.len(), m.modified().ok());
        let same = |p: &Path| {
            let m = fs::symlink_metadata(p);
            m.is_ok_and(|m| (m.dev(), m.ino()) == (is.dev(), is.ino()) || like(&m) == like(&is))
        };
        if let Err(e) = fs::rename(from, &mid) {
            // (never one file under two names: what's written to one of them would be in the other one, too)
            let gone = same(from) && fs::remove_file(from).is_ok();
            if !gone && same(to) {
                fs::remove_file(to)?;
                return Err(e);
            }
            return Ok(());
        }
        if same(&mid) {
            return fs::remove_file(&mid).or(Ok(()));
        }
        // (then it's as if that had come right after)
        noreplace(&mid, from)
    }

    /// `out` was at `rel` until a newer one took its place just now. `known`: what it has to be to count as in sync;
    /// None: it's kept in any case. `bin`: it goes to the trash even so.
    pub(crate) fn replaced(
        &self,
        out: &Path,
        rel: &Path,
        known: Option<Stat>,
        bin: bool,
    ) -> io::Result<Fate> {
        let m = fs::symlink_metadata(out)?;
        let was = Stat::of(&m);
        let same = known.is_some_and(|k| {
            m.is_file()
                && k.size == was.size
                && k.mtime == was.mtime
                && (!self.steady || k.ino == was.ino)
        });
        if !same {
            return self.copy_name(rel, out).map(Fate::Kept);
        }
        // (whoever has it open goes on writing to it: `look_after` sees what comes of that. And whoever closed it since the
        // look has perhaps written to it before)
        let open = in_use(out);
        if open != Some(true) && Stat::of(&fs::symlink_metadata(out)?) != was {
            return self.copy_name(rel, out).map(Fate::Kept);
        }
        if open == Some(true) {
            return match self.wait_for(out, rel, &was) {
                true => Ok(Fate::Open),
                // (better one copy too many than what's yet to be written in the trash)
                false => self.copy_name(rel, out).map(Fate::Kept),
            };
        }
        if bin || open != Some(false) {
            let to = self.full(rel);
            match trash(out, to.file_name().unwrap_or_default(), &to) {
                Ok(_) => return Ok(Fate::Gone),
                Err(_) if bin => return self.copy_name(rel, out).map(Fate::Kept),
                Err(_) => {}
            }
        }
        // (it's what was in sync before: the server has it as an earlier version)
        fs::remove_file(out)?;
        Ok(Fate::Gone)
    }

    /// A program has `out` open, which was `rel`: it's kept, hidden, till that's done.
    pub(crate) fn wait_for(&self, out: &Path, rel: &Path, was: &Stat) -> bool {
        let stem = out.file_stem().unwrap_or_default().to_string_lossy();
        let name = format!("{stem}-{:x}-{:x}.open", was.mtime, was.size);
        let done = noreplace(out, &out.with_file_name(&name)).is_ok();
        if done {
            let at = rel.with_file_name(name);
            let ctime = self.stat(&at).ok().filter(|_| self.steady);
            let ctime = ctime.map(|s| s.ctime);
            self.expect(at, rel.to_path_buf(), ctime);
        }
        done
    }

    /// Deletes a file here, into the trash, if it's still just what `was` tells of and nobody has it open.
    pub fn delete_file(&self, rel: &Path, was: &Stat) -> io::Result<()> {
        self.way(rel)?;
        if !was.like(&self.stat(rel)?, self.steady) {
            return Err(changing());
        }
        self.out(rel, &|at| {
            // (asked before the look at its date: whoever closes it in between has written by then)
            let used = in_use(at) == Some(true);
            let m = fs::symlink_metadata(at)?;
            let is = Stat::of(&m);
            // (copied over to another drive, whose dates may be less exact: that was looked at right there)
            let far = fs::metadata(&self.root).is_ok_and(|r| r.dev() != m.dev());
            match is.size == was.size && (is.mtime == was.mtime || far && at != self.full(rel)) {
                _ if used => Err(open()),
                same => Ok(same),
            }
        })
    }

    /// The same for a folder with all that's in it. `fine` looks through all of it, wherever it is: before, and once
    /// more when it's in the trash, as somebody may have been quicker.
    pub fn delete_dir(
        &self,
        rel: &Path,
        fine: &dyn Fn(&Path) -> io::Result<bool>,
    ) -> io::Result<()> {
        self.way(rel)?;
        self.out(rel, fine)
    }

    fn out(&self, rel: &Path, fine: &dyn Fn(&Path) -> io::Result<bool>) -> io::Result<()> {
        let p = self.full(rel);
        if !fine(&p)? {
            return Err(changing());
        }
        let (at, info) = trash(&p, p.file_name().unwrap_or_default(), &p)?;
        let why = match fine(&at) {
            Ok(true) => {
                crate::local::sync_dir(&p);
                return Ok(());
            }
            Ok(false) => changing(),
            Err(e) => e,
        };
        if noreplace(&at, &p).is_err() {
            self.copy_name(rel, &at)?;
        }
        let _ = fs::remove_file(info);
        Err(why)
    }

    /// One of our own hidden files that some program has open, or had, when its folder goes.
    pub fn drop_open(&self, rel: &Path) -> io::Result<()> {
        self.way(rel)?;
        let p = self.full(rel);
        trash(&p, p.file_name().unwrap_or_default(), &p).map(drop)
    }

    /// Takes a folder away that's empty by now.
    pub fn remove_empty(&self, rel: &Path) -> io::Result<()> {
        self.way(rel)?;
        fs::remove_dir(self.full(rel))
    }
}

/// A program has it open: it's no time to delete it.
fn open() -> io::Error {
    io::Error::new(io::ErrorKind::ExecutableFileBusy, "a program has it open")
}

/// (Linux's own number, which the library doesn't have)
const F_SETSIG: libc::c_int = 10;

/// Whether some program has it open. None: this drive can't tell, or the file is somebody else's.
pub fn in_use(p: &Path) -> Option<bool> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    let mut how = File::options();
    let Ok(f) = how.read(true).custom_flags(libc::O_NONBLOCK).open(p) else {
        // (one that nobody may read any more can still be open)
        return is_open(p).then_some(true);
    };
    // (should anybody open it meanwhile, a signal tells: one that's ignored, as the usual one would end the program)
    // SAFETY: f is open, and the call takes plain numbers
    unsafe { libc::fcntl(f.as_raw_fd(), F_SETSIG, libc::SIGURG) };
    // (only given when nobody else has it open)
    // SAFETY: f is open, and the call takes plain numbers. (What it gives goes with `f`)
    match unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETLEASE, libc::F_WRLCK) } {
        0 => Some(false),
        _ => match io::Error::last_os_error().raw_os_error() {
            Some(libc::EAGAIN) if !far(&f) => Some(true),
            // (this drive doesn't know of that: then what the person's own programs have open tells, if only one way)
            _ => {
                drop(f);
                is_open(p).then_some(true)
            }
        },
    }
}

/// Whether it's on another computer's drive. (There "no" may only mean that the server didn't lend it to this one.)
fn far(f: &File) -> bool {
    use std::os::fd::AsRawFd;
    // SAFETY: all zeros is a valid one, which the call fills in
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: f is open, and s is ours
    let r = unsafe { libc::fstatfs(f.as_raw_fd(), &mut s) };
    // (NFS, CIFS, and SMB 2 and 3)
    r == 0 && [0x6969, 0xFF53_4D42, 0xFE53_4D42].contains(&(s.f_type as u32))
}

/// Whether one of the person's own programs has it open, by the system's list of what each of them has.
fn is_open(p: &Path) -> bool {
    let (Some(up), Some(name)) = (p.parent(), p.file_name()) else {
        return false;
    };
    let Ok(at) = fs::canonicalize(up).map(|d| d.join(name)) else {
        return false;
    };
    // (reading it takes some milliseconds, which for a folder of thousands of files would be minutes. So when many are asked
    // for in a row, it's only read a few times a second)
    static LIST: Mutex<Option<List>> = Mutex::new(None);
    let mut list = LIST.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let ago = |t: Instant, ms| now.duration_since(t) < Duration::from_millis(ms);
    if let Some(l) = list.as_mut().filter(|l| ago(l.asked, 100)) {
        (l.asked, l.many) = (now, l.many + 1);
        if l.many > 20 && ago(l.read, 200) {
            return l.open.contains(&at);
        }
    }
    let many = list
        .take()
        .filter(|l| ago(l.asked, 100))
        .map_or(1, |l| l.many);
    let all = |d: PathBuf| fs::read_dir(d).into_iter().flatten().flatten();
    let open: HashSet<PathBuf> = all("/proc".into())
        .filter(|e| e.file_name().to_string_lossy().parse::<u32>().is_ok())
        .flat_map(|e| all(e.path().join("fd")))
        .filter_map(|fd| fs::read_link(fd.path()).ok())
        .collect();
    let is = open.contains(&at);
    let read = Instant::now();
    *list = Some(List {
        open,
        read,
        asked: read,
        many,
    });
    is
}

/// What the person's programs had open at that time.
struct List {
    open: HashSet<PathBuf>,
    read: Instant,
    asked: Instant,
    /// How often it was asked for without a pause
    many: usize,
}

/// Whether a name could be another one on this drive: FAT leaves dots and spaces off the end.
pub(crate) fn loses_its_end(name: &OsStr) -> bool {
    name.to_string_lossy().ends_with(['.', ' '])
}
