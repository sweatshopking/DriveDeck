//! Tells which folders something changed in, so that not everything has to be looked at each time. It may tell too much
//! or be told to look at everything, but never miss anything without knowing.

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// What happened since the last time.
#[derive(Debug, Default, PartialEq)]
pub struct News {
    pub dirs: HashSet<PathBuf>,
    /// Files that somebody wrote to: with the date put back, that's not to be seen everywhere
    pub files: HashSet<PathBuf>,
    /// Some of it got lost: everything has to be looked at
    pub all: bool,
}

#[derive(Default)]
struct Map {
    by_wd: HashMap<i32, PathBuf>,
    by_path: HashMap<PathBuf, i32>,
}

pub struct Watch {
    fd: OwnedFd,
    root: PathBuf,
    map: Mutex<Map>,
    /// Linux's limit of watched folders was reached
    full: Mutex<bool>,
    /// And so some folders are never heard of
    pub(crate) deaf: AtomicBool,
}

const MASK: u32 = libc::IN_CREATE
    | libc::IN_CLOSE_WRITE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_ONLYDIR
    | libc::IN_DONT_FOLLOW
    | libc::IN_EXCL_UNLINK;

impl Watch {
    pub fn new(root: &Path) -> io::Result<Self> {
        // SAFETY: no pointers; the answer is a new descriptor of our own or -1
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Watch {
            // SAFETY: just made, and nobody else has it
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
            root: root.to_path_buf(),
            map: Mutex::default(),
            full: Mutex::new(false),
            deaf: AtomicBool::new(false),
        })
    }

    fn map(&self) -> std::sync::MutexGuard<'_, Map> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether some folders can't be watched. (Asked once each time it happens.)
    pub fn full(&self) -> bool {
        std::mem::take(&mut self.full.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn ask(&self, rel: &Path) -> i32 {
        // (the synced folder itself may be a link: it's the folder to which that leads)
        let (full, mask) = match rel.as_os_str().is_empty() {
            true => (self.root.clone(), MASK & !libc::IN_DONT_FOLLOW),
            false => (self.root.join(rel), MASK),
        };
        let Ok(c) = CString::new(full.as_os_str().as_bytes()) else {
            return -1;
        };
        // SAFETY: a valid C string for the call
        unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c.as_ptr(), mask) }
    }

    /// Whether it's (still) that folder which is at that place.
    fn is_at(&self, wd: i32, rel: &Path) -> bool {
        self.ask(rel) == wd
    }

    /// Whether a folder that it doesn't know is at that place. (Not when it can't know them all.)
    pub fn is_new(&self, rel: &Path) -> bool {
        let known = self.map().by_path.get(rel).copied();
        !self.deaf.load(Ordering::Relaxed) && !known.is_some_and(|w| self.is_at(w, rel))
    }

    /// To be called before looking into the folder: then nothing falls in between.
    pub fn add(&self, rel: &Path) {
        let wd = self.ask(rel);
        if wd < 0 {
            if io::Error::last_os_error().raw_os_error() == Some(libc::ENOSPC) {
                *self.full.lock().unwrap_or_else(|e| e.into_inner()) = true;
                self.deaf.store(true, Ordering::Relaxed);
            }
            return;
        }
        let mut m = self.map();
        // (the same folder under another name has the same number)
        if let Some(was) = m.by_wd.insert(wd, rel.to_path_buf()).filter(|w| w != rel) {
            m.by_path.remove(&was);
        }
        if let Some(old) = m.by_path.insert(rel.to_path_buf(), wd).filter(|o| *o != wd) {
            m.by_wd.remove(&old);
        }
    }

    /// Waits until something happens, at most that long, and takes all that's there.
    pub fn wait(&self, limit: Duration) -> News {
        let mut p = libc::pollfd {
            fd: self.fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = limit.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid pollfd for the call
        let n = unsafe { libc::poll(&mut p, 1, ms) };
        let mut news = News::default();
        if n > 0 {
            self.take(&mut news);
        }
        news
    }

    fn take(&self, news: &mut News) {
        // (aligned for the event's numbers)
        let mut buf = [0u64; 8192];
        let mut from: HashMap<u32, PathBuf> = HashMap::new();
        let mut files: HashSet<u32> = HashSet::new();
        let mut own: HashSet<u32> = HashSet::new();
        loop {
            // SAFETY: the buffer is ours and as long as said
            let n = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    std::mem::size_of_val(&buf),
                )
            };
            if n <= 0 {
                break;
            }
            // SAFETY: the kernel wrote n bytes there
            let all = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
            let mut at = 0;
            while at + 16 <= all.len() {
                let num =
                    |o: usize| u32::from_ne_bytes(all[at + o..at + o + 4].try_into().unwrap());
                let (wd, mask, cookie, len) = (num(0) as i32, num(4), num(8), num(12) as usize);
                let name = &all[at + 16..(at + 16 + len).min(all.len())];
                let name = &name[..name.iter().position(|b| *b == 0).unwrap_or(name.len())];
                at += 16 + len;
                self.one(
                    wd,
                    mask,
                    cookie,
                    OsStr::from_bytes(name),
                    &mut from,
                    &mut files,
                    &mut own,
                    news,
                );
            }
        }
        // (into a folder that can't be watched, perhaps)
        news.all |= !files.is_empty() && self.deaf.load(Ordering::Relaxed);
        // what was moved away for good
        let mut m = self.map();
        for gone in from.into_values() {
            let wds: Vec<(PathBuf, i32)> = m
                .by_path
                .iter()
                .filter(|(p, _)| p.starts_with(&gone))
                .map(|(p, w)| (p.clone(), *w))
                .collect();
            for (p, w) in wds {
                // (another one may have its name by now, and be watched already)
                if self.is_at(w, &p) {
                    continue;
                }
                m.by_path.remove(&p);
                m.by_wd.remove(&w);
                // SAFETY: no pointers; a number that's unknown by now only fails
                unsafe { libc::inotify_rm_watch(self.fd.as_raw_fd(), w) };
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // (they all belong to the loop above)
    fn one(
        &self,
        wd: i32,
        mask: u32,
        cookie: u32,
        name: &OsStr,
        from: &mut HashMap<u32, PathBuf>,
        files: &mut HashSet<u32>,
        own: &mut HashSet<u32>,
        news: &mut News,
    ) {
        if mask & (libc::IN_Q_OVERFLOW | libc::IN_UNMOUNT) != 0 {
            news.all = true;
            return;
        }
        let mut m = self.map();
        if mask & libc::IN_IGNORED != 0 {
            if let Some(p) = m.by_wd.remove(&wd)
                && m.by_path.get(&p) == Some(&wd)
            {
                m.by_path.remove(&p);
            }
            return;
        }
        let Some(dir) = m.by_wd.get(&wd).cloned() else {
            return;
        };
        if mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 {
            // (the folder above tells of it, but nothing is above the top)
            news.all |= dir.as_os_str().is_empty();
            return;
        }
        if name.as_bytes().starts_with(crate::scope::PART.as_bytes()) {
            // (what this program puts in place nobody wrote to)
            if mask & libc::IN_MOVED_FROM != 0 {
                own.insert(cookie);
            }
            return;
        }
        if mask & libc::IN_ISDIR != 0 {
            if mask & libc::IN_MOVED_FROM != 0 {
                from.insert(cookie, dir.join(name));
            } else if mask & libc::IN_MOVED_TO != 0 {
                let Some(was) = from.remove(&cookie) else {
                    // (from outside: it may be one that just went out, which nobody watches any more)
                    news.all = true;
                    return;
                };
                let to = dir.join(name);
                let moved: Vec<(PathBuf, i32)> = m
                    .by_path
                    .iter()
                    .filter(|(p, _)| p.starts_with(&was))
                    .map(|(p, w)| (p.clone(), *w))
                    .collect();
                for (p, w) in moved {
                    // (a new one with the old name, known since before this was heard of)
                    if self.is_at(w, &p) {
                        continue;
                    }
                    let rest = p.strip_prefix(&was).unwrap_or(Path::new(""));
                    let new = match rest.as_os_str().is_empty() {
                        true => to.clone(),
                        false => to.join(rest),
                    };
                    m.by_path.remove(&p);
                    m.by_wd.insert(w, new.clone());
                    m.by_path.insert(new, w);
                }
                // (something may have changed in it before it was known by its new name)
                let dirty: Vec<PathBuf> = news
                    .dirs
                    .iter()
                    .filter(|d| d.starts_with(&was))
                    .cloned()
                    .collect();
                for d in dirty {
                    news.dirs
                        .insert(to.join(d.strip_prefix(&was).unwrap_or(Path::new(""))));
                }
            }
        } else if mask & libc::IN_MOVED_FROM != 0 {
            files.insert(cookie);
        } else if mask & libc::IN_MOVED_TO != 0 {
            files.remove(&cookie);
        }
        // (or put over another one, with that one's date perhaps)
        let written = match mask & libc::IN_MOVED_TO {
            0 => mask & libc::IN_CLOSE_WRITE != 0,
            _ => !own.remove(&cookie),
        };
        if written && mask & libc::IN_ISDIR == 0 {
            news.files.insert(dir.join(name));
        }
        news.dirs.insert(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn it_tells_where_something_changed() {
        let dir = crate::local::tests::folder("watch");
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::create_dir(dir.join("out")).unwrap();
        let w = Watch::new(&dir).unwrap();
        for d in ["", "a", "a/b"] {
            w.add(Path::new(d));
        }
        let wait = || {
            let mut n = w
                .wait(Duration::from_secs(2))
                .dirs
                .into_iter()
                .collect::<Vec<_>>();
            n.sort();
            n.iter()
                .map(|p| p.to_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(w.wait(Duration::ZERO), News::default());
        fs::write(dir.join("a/b/x"), "1").unwrap();
        assert_eq!(wait(), ["a/b"]);
        // our own half-finished files don't count
        fs::write(dir.join("a/.~dd-1.part"), "1").unwrap();
        assert_eq!(w.wait(Duration::from_millis(50)), News::default());
        // a folder that moves is still watched, by its new name
        fs::rename(dir.join("a"), dir.join("c")).unwrap();
        assert_eq!(wait(), [""]);
        fs::write(dir.join("c/b/y"), "1").unwrap();
        assert_eq!(wait(), ["c/b"]);
        // and not when it's outside
        let away = dir.with_extension("away");
        fs::rename(dir.join("c"), &away).unwrap();
        assert_eq!(wait(), [""]);
        fs::write(away.join("b/z"), "1").unwrap();
        assert_eq!(w.wait(Duration::from_millis(50)), News::default());
        fs::remove_dir_all(away).unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(w.wait(Duration::from_secs(2)).all);
    }
}
