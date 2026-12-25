//! Finds out what changed on each side since both were last the same.

use super::*;
use crate::gate::Is;
use crate::local::{Found, What, is_changing};
use crate::plan::Place;
use crate::scope::PART;
use crate::server::Listing;
use std::collections::VecDeque;
use std::path::Path;

/// Something that wasn't there before, or not here: it may have come from somewhere else.
struct New<T> {
    parent: Id,
    name: String,
    dir: bool,
    what: T,
    /// On another drive than the folder it's in
    drive: bool,
}

/// This many things in folders on the server are remembered from one pass to the next, for what waits.
const MOST: usize = 200_000;

/// In billionths of a second.
const DAY: i64 = 86_400 * 1_000_000_000;

impl Engine<'_> {
    // ---------------------------------------------------------------- this computer

    pub(super) fn look_here(&mut self, p: &mut Pass, dirty: Option<HashSet<PathBuf>>) -> Got<()> {
        if !self.disk.root.is_dir() {
            // (made only when nothing was ever in it: otherwise something's wrong with the drive)
            if p.f.nodes.len() > 1 {
                return Err(No::Local(
                    std::io::ErrorKind::NotFound,
                    format!("{} isn't there", self.disk.root.display()),
                ));
            }
            if p.dry {
                return Ok(());
            }
            std::fs::create_dir_all(&self.disk.root)?;
            // (nobody could tell before)
            self.set.rules.one_case |= crate::run::one_case(&self.disk.root);
        }
        let before = self.touched.len();
        let kids = p.kids();
        let mut missing: HashSet<Id> = HashSet::new();
        let mut news: Vec<New<(OsString, Stat)>> = Vec::new();
        // (folder, and whether those in it are to be looked at as well)
        let mut todo: VecDeque<(Id, bool)> = VecDeque::new();
        p.all_here = dirty.is_none();
        match &dirty {
            None => todo.push_back((ROOT, true)),
            Some(some) => {
                let by_path: HashMap<PathBuf, Id> = (0..p.f.nodes.len())
                    .filter(|i| p.f.nodes[*i].dir)
                    .map(|i| (p.disk_path(i), i))
                    .collect();
                let mut ids: Vec<Id> = some
                    .iter()
                    // (one that isn't known, for having had nothing in it to sync, say, is found from the one it's in)
                    .filter_map(|d| d.ancestors().find_map(|d| by_path.get(d).copied()))
                    .collect();
                ids.sort_unstable();
                ids.dedup();
                // (a folder that had another name when something in it was written: whichever it is, it was moved since)
                let passing = |d: &PathBuf| !by_path.contains_key(d) && !self.disk.full(d).is_dir();
                if some.iter().any(passing) {
                    for (at, id) in &by_path {
                        let was = p.facts[*id].row.as_ref().map(|r| r.stat);
                        let is = self.disk.stat(at).ok();
                        if *id != ROOT
                            && let (Some(was), Some(is)) = (was, is)
                            && (!self.disk.steady || was.ctime != is.ctime)
                        {
                            todo.push_back((*id, true));
                        }
                    }
                }
                todo.extend(ids.into_iter().map(|i| (i, false)));
            }
        }
        let mut seen: HashSet<Id> = HashSet::new();
        loop {
            while let Some((id, deep)) = todo.pop_front() {
                if self.stopped() {
                    return Err(No::Stopped);
                }
                // (one that's gone was dirty for that)
                if matches!(p.f.nodes[id].here, Seen::Gone | Seen::Unknown) || !seen.insert(id) {
                    continue;
                }
                self.look_in(p, &kids, id, deep, &mut todo, &mut missing, &mut news);
                if p.anew == Some(id) {
                    p.anew = None;
                    seen.remove(&id);
                }
            }
            // what's new may be what's missing elsewhere
            let mut found = false;
            // (more than one may have that number: each drive has numbers of its own)
            let mut by_ino: HashMap<u64, Vec<Id>> = HashMap::new();
            for i in missing.iter().filter(|_| self.disk.steady) {
                if let Some(r) = &p.facts[*i].row {
                    by_ino.entry(r.stat.ino).or_default().push(*i);
                }
            }
            // (on a drive that takes a and A for the same there can't be another one with that name)
            let mut by_low: HashMap<(Id, String, bool), Id> = HashMap::new();
            for id in missing.iter().filter(|_| self.set.rules.one_case) {
                let n = &p.f.nodes[*id];
                if let Some(b) = &n.base {
                    by_low.insert((b.parent, fold(&b.name), n.dir), *id);
                }
            }
            for n in std::mem::take(&mut news) {
                let (disk, stat) = &n.what;
                let mut all = by_ino.get(&stat.ino).into_iter().flatten().copied();
                let was = all.find(|i| {
                    let r = p.facts[*i].row.as_ref().expect("missing ones have a row");
                    let at = p.disk_path(n.parent).join(disk);
                    missing.contains(i)
                        && r.dir == n.dir
                        && (n.dir && n.drive || self.one_drive(p, &Self::was_at(p, *i), &at))
                        && match n.dir {
                            // (a new one is given the number of a deleted one right away)
                            true => match self.disk.is(&r.stat, &at) {
                                Is::Unsure => self.same_inside(p, &kids, *i, &at),
                                is => is == Is::Same,
                            },
                            // (or edited, too)
                            false => {
                                r.stat.size == stat.size && r.stat.mtime == stat.mtime
                                    || self.disk.is(&r.stat, &at) == Is::Same
                            }
                        }
                });
                // (one that made room for another, when its number says nothing)
                let was = was.or_else(|| {
                    let key = p.whose.get(&n.name).filter(|_| !self.disk.steady)?;
                    let (id, at) = (*p.key.get(key)?, p.disk_path(n.parent).join(disk));
                    let r = p.facts[id].row.as_ref()?;
                    let is = missing.contains(&id) && r.dir == n.dir;
                    (is && self.disk.is(&r.stat, &at) != Is::Another).then_some(id)
                });
                let was = was.or_else(|| {
                    let id = by_low.get(&(n.parent, fold(&n.name), n.dir))?;
                    missing.contains(id).then_some(*id)
                });
                let Some(id) = was else {
                    news.push(n);
                    continue;
                };
                let mut changed = false;
                if !n.dir {
                    // (its times say nothing: a rename is a change too, and another file may have the number of one that's
                    // gone. Only the content tells.)
                    let r = p.facts[id].row.as_ref().expect("missing ones have a row");
                    let (row, rel) = (r.hash, p.disk_path(n.parent).join(disk));
                    match self.disk.hash(&rel, &|| self.stopped()) {
                        Ok((h, s)) if s == *stat => {
                            changed = row != Some(h);
                            p.facts[id].hash = Some(h);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                            return Err(No::Stopped);
                        }
                        // (it's this one, and nobody can say what's in it: online it stays as it is for now)
                        r => {
                            missing.remove(&id);
                            p.f.nodes[id].here = Seen::Unknown;
                            p.again = true;
                            let path = rel.to_string_lossy().into_owned();
                            if let Err(e) = r
                                && !is_changing(&e)
                            {
                                self.blocked(&path, Block::Refused(e.to_string()));
                            }
                            if let Some(d) = &mut self.dirty {
                                d.insert(p.disk_path(n.parent));
                            }
                            continue;
                        }
                    }
                }
                found = true;
                missing.remove(&id);
                if n.dir {
                    for x in came_along(&kids, id, |x| missing.remove(&x)) {
                        p.f.nodes[x].here = Seen::Same;
                    }
                    todo.push_back((id, true));
                }
                p.facts[id].disk = Some(disk.clone());
                p.facts[id].stat = Some(*stat);
                p.facts[id].drive = Some(n.drive);
                p.f.nodes[id].here = Seen::At {
                    place: Place {
                        parent: n.parent,
                        name: n.name,
                    },
                    changed,
                };
            }
            if found || !todo.is_empty() {
                continue;
            }
            // (what's missing may be in a folder that nobody told of, like one that can't be watched: those that aren't as
            // they were are looked at, too)
            if !p.all_here && !missing.is_empty() {
                p.all_here = true;
                for id in 0..p.f.nodes.len() {
                    let n = &p.f.nodes[id];
                    if !n.dir || n.here != Seen::Same || seen.contains(&id) {
                        continue;
                    }
                    let was = p.facts[id]
                        .row
                        .as_ref()
                        .map(|r| (r.stat.ctime, r.stat.mtime));
                    let is = self.disk.stat(&p.disk_path(id)).ok();
                    if was != is.map(|s| (s.ctime, s.mtime)) {
                        todo.push_back((id, false));
                    }
                }
                if !todo.is_empty() {
                    continue;
                }
            }
            if news.is_empty() {
                break;
            }
            for n in std::mem::take(&mut news) {
                let (disk, stat) = n.what;
                let id = p.add(n.dir);
                p.facts[id].disk = Some(disk);
                p.facts[id].stat = Some(stat);
                p.facts[id].drive = Some(n.drive);
                p.f.nodes[id].here = Seen::At {
                    place: Place {
                        parent: n.parent,
                        name: n.name,
                    },
                    changed: !n.dir,
                };
                if n.dir {
                    todo.push_back((id, true));
                }
            }
        }
        // a new folder with nothing in it that syncs, however deep: it isn't made on the server, either
        let mut live = vec![0usize; p.f.nodes.len()];
        for n in &p.f.nodes[1..] {
            if let (true, Some(at)) = (n.here != Seen::Gone, n.at(Side::Here)) {
                live[at.parent] += 1;
            }
        }
        // (new ones have higher numbers than the folder they're in)
        for id in (1..p.f.nodes.len()).rev() {
            let n = &p.f.nodes[id];
            let (Seen::At { place, .. }, None, true) = (n.here.clone(), &n.base, n.dir) else {
                continue;
            };
            if p.bare.contains(&id) && live[id] == 0 {
                p.f.nodes[id].here = Seen::Unknown;
                p.bare.insert(place.parent);
                live[place.parent] -= 1;
                p.left.insert((place.parent, place.name), id);
            }
        }
        for id in 1..p.f.nodes.len() {
            let n = &p.f.nodes[id];
            let drive = n.dir && p.facts[id].row.as_ref().is_some_and(|r| r.drive);
            // (a drive that went away, and the place where it was with it)
            if drive && n.here == Seen::Gone {
                let path = p.f.path(Side::There, id).unwrap_or_default();
                self.blocked(&path, Block::Away);
                for x in Pass::below(&kids, id) {
                    if p.f.nodes[x].here == Seen::Gone {
                        p.f.nodes[x].here = Seen::Unknown;
                    }
                }
            }
            if p.f.nodes[id].dir && !self.blind.is_empty() {
                let path = p.f.path(Side::Here, id);
                p.f.nodes[id].blind = path.is_some_and(|x| self.blind.get(&x) == Some(&true));
            }
        }
        self.search_skipped(p, &kids)?;
        if before > 0 {
            let disk = self.disk.clone();
            // (one that's gone. That a folder can't be looked into says nothing about it)
            let gone = |at: &Path| {
                let up = at.parent().unwrap_or(Path::new(""));
                disk.stat(at).is_err() && disk.stat(up).is_ok() && disk.list(up).is_ok()
            };
            let all: Vec<PathBuf> = self.touched.iter().filter(|t| gone(t)).cloned().collect();
            for t in &all {
                self.touched.remove(t);
            }
            if self.touched.len() != before && !p.dry {
                self.note_touched();
            }
        }
        // renamed to something that can't sync: online it stays as it was
        let disk = self.disk.clone();
        self.stuck
            .retain(|(_, mark), at| disk.stat(at).is_ok_and(|s| disk.mark(&s) == *mark));
        let marks: HashSet<u64> = self.stuck.keys().map(|k| k.1).collect();
        for id in 1..p.f.nodes.len() {
            let mark = p.facts[id].row.as_ref().map(|r| disk.mark(&r.stat));
            let mark = mark.filter(|m| marks.contains(m));
            if mark.is_none() || !matches!(p.f.nodes[id].here, Seen::Same | Seen::Gone) {
                continue;
            }
            let key = (self.drive_of(p, Self::was_at(p, id).parent()), mark);
            // (a second name of the same file, a hard link, doesn't matter as long as the first is there)
            let own = p.disk_path(id);
            let stuck = key.1.and_then(|m| self.stuck.get(&(key.0, m)));
            if let (Some(at), Some(r)) = (stuck, &p.facts[id].row)
                && *at != own
                && self.is_this(p, &kids, id, r, at)
                && (p.f.nodes[id].here == Seen::Gone
                    || !disk.stat(&own).is_ok_and(|s| Some(disk.mark(&s)) == mark))
            {
                for x in Pass::below(&kids, id) {
                    // (one that was moved out of it is where it is)
                    if matches!(p.f.nodes[x].here, Seen::Same | Seen::Gone) {
                        p.f.nodes[x].here = Seen::Unknown;
                        p.stuck.push(x);
                    }
                }
            }
        }
        Ok(())
    }

    /// What's gone may have been moved into a folder that doesn't sync: that's no wish to delete it online, either.
    fn search_skipped(&mut self, p: &Pass, kids: &HashMap<Id, HashMap<String, Id>>) -> Got<()> {
        let gone = |id: &Id| p.f.nodes[*id].here == Seen::Gone;
        let rows = (1..p.f.nodes.len())
            .filter(gone)
            .filter_map(|id| Some((id, p.facts[id].row.as_ref()?)));
        // (without lasting numbers there's nothing to know a folder by)
        let rows = rows.filter(|(_, r)| !r.dir || self.disk.steady);
        // (more than one may have that number: each drive has numbers of its own)
        let marks: HashSet<u64> = self.stuck.keys().map(|k| k.1).collect();
        let mut gone: HashMap<u64, Vec<(Id, &Row)>> = HashMap::new();
        for (id, r) in rows {
            let mark = self.disk.mark(&r.stat);
            let known = marks.contains(&mark) && {
                let drive = self.drive_of(p, Self::was_at(p, id).parent());
                self.stuck.contains_key(&(drive, mark))
            };
            if !known {
                gone.entry(mark).or_default().push((id, r));
            }
        }
        let mut todo: Vec<PathBuf> = match gone.is_empty() {
            true => Vec::new(),
            false => self.skipped.iter().cloned().collect(),
        };
        while let Some(dir) = todo.pop() {
            if self.stopped() {
                return Err(No::Stopped);
            }
            let Ok(all) = self.disk.list(&dir) else {
                continue;
            };
            // (what a drive that's mounted there has in its own trash was put there by this program, perhaps)
            let own = |f: &Found| crate::scope::never_syncs(&f.name.to_string_lossy());
            let real = |f: &Found| matches!(f.what, What::File | What::Dir);
            for f in all.into_iter().filter(|f| real(f) && !own(f)) {
                let (at, mark) = (dir.join(&f.name), self.disk.mark(&f.stat));
                if let Some(all) = gone.get_mut(&mark)
                    && let Some(n) = all
                        .iter()
                        .position(|(id, r)| self.is_this(p, kids, *id, r, &at))
                {
                    self.blocked(&nfc(&at.to_string_lossy()), Block::LeftOut);
                    let drive = self.drive_of(p, Some(&dir));
                    self.stuck.insert((drive, mark), at.clone());
                    all.remove(n);
                    if all.is_empty() {
                        gone.remove(&mark);
                    }
                }
                if f.what == What::Dir {
                    todo.push(at);
                }
            }
            if gone.is_empty() {
                break;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // (they all belong to the one loop above)
    fn look_in(
        &mut self,
        p: &mut Pass,
        kids: &HashMap<Id, HashMap<String, Id>>,
        id: Id,
        deep: bool,
        todo: &mut VecDeque<(Id, bool)>,
        missing: &mut HashSet<Id>,
        news: &mut Vec<New<(OsString, Stat)>>,
    ) {
        let was = (p.again, p.unsure[0]);
        (p.again, p.unsure[0]) = (false, false);
        self.look_inside(p, kids, id, deep, todo, missing, news);
        // (nothing else would make the next pass look here)
        if let (true, Some(d)) = (p.again || p.unsure[0], &mut self.dirty) {
            d.insert(p.disk_path(id));
        }
        p.again |= was.0;
        p.unsure[0] |= was.1;
    }

    #[allow(clippy::too_many_arguments)]
    fn look_inside(
        &mut self,
        p: &mut Pass,
        kids: &HashMap<Id, HashMap<String, Id>>,
        id: Id,
        deep: bool,
        todo: &mut VecDeque<(Id, bool)>,
        missing: &mut HashSet<Id>,
        news: &mut Vec<New<(OsString, Stat)>>,
    ) {
        let rel = p.disk_path(id);
        let path = p.f.path(Side::Here, id).unwrap_or_default();
        let (how, storage) = self.how(p, Side::Here, id, &path);
        let of = storage.as_deref();
        // (before the look: see `stirred_here`. And before it's watched: another one in its place by then has another number)
        let time = self.disk.stat(&rel).ok();
        if let Some(w) = &self.watch {
            w.add(&rel);
        }
        p.looked.extend(time.map(|t| (id, t)));
        p.times.extend(time.map(|t| (rel.clone(), t)));
        let leave = |p: &mut Pass, missing: &mut HashSet<Id>, id: Id| {
            for x in Pass::below(kids, id) {
                missing.remove(&x);
                p.f.nodes[x].here = Seen::Unknown;
            }
        };
        let list = self
            .disk
            .list(&rel)
            .and_then(|l| match self.leftovers(p, id, &rel, &l)? {
                true => self.disk.list(&rel),
                false => Ok(l),
            });
        let list = match list {
            Ok(l) => l,
            // (the folder around it may be another one by now, which is yet to be looked at: then this one is wherever that went)
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound && id != ROOT && p.twice.insert(id) =>
            {
                let up = p.f.nodes[id].at(Side::Here).map_or(ROOT, |x| x.parent);
                todo.push_back((up, false));
                todo.push_back((id, deep));
                p.anew = Some(id);
                return;
            }
            Err(e) => {
                leave(p, missing, id);
                // (it may be gone or away by now: the next look tells. One that may not be read stays as it is)
                p.unsure[0] |= e.kind() != std::io::ErrorKind::PermissionDenied;
                if e.kind() == std::io::ErrorKind::NotFound {
                    // (the one above it knows where it went)
                    if let (Some(d), Some(up)) = (&mut self.dirty, rel.parent()) {
                        d.insert(up.to_path_buf());
                    }
                } else {
                    self.unreadable(&path, UNREADABLE, &e);
                }
                return;
            }
        };
        self.readable(&path, UNREADABLE);
        if id != ROOT && self.scope.nosync && list.iter().any(|f| f.name == ".nosync") {
            return leave(p, missing, id);
        }
        let drive = std::fs::metadata(self.disk.full(&rel)).ok();
        let drive = drive.map(|m| std::os::unix::fs::MetadataExt::dev(&m));
        let disk = self.disk.clone();
        let mark = |s: &Stat| (drive.filter(|_| disk.steady).unwrap_or(0), disk.mark(s));
        let none = HashMap::new();
        let was = kids.get(&id).unwrap_or(&none);
        let (mut here, mut left_out) = (HashSet::new(), false);
        self.skipped.retain(|d| d.parent() != Some(&rel));
        // (the one that's known comes before another one with its name in the other spelling)
        let mut list: Vec<&Found> = list.iter().collect();
        list.sort_by_key(|f| {
            let known = f.name.to_str().and_then(|n| was.get(&nfc(n)));
            let r = known.and_then(|k| p.facts[*k].row.as_ref());
            r.is_none_or(|r| r.disk.as_deref().unwrap_or(r.name.as_ref()) != f.name)
        });
        for f in list {
            let Some(raw) = f.name.to_str() else {
                self.blocked(&join(&path, &f.name.to_string_lossy()), Block::BadName);
                self.stuck.insert(mark(&f.stat), rel.join(&f.name));
                if f.what == What::Dir {
                    self.skipped.insert(rel.join(&f.name));
                }
                left_out = true;
                continue;
            };
            let name = nfc(raw);
            if name.starts_with(PART) {
                continue;
            }
            let full = join(&path, &name);
            if let Some(why) = f.why {
                // (whatever it is, it's there. And something that's missing may be this, but for a drive whose program crashed:
                // that can last)
                if let Some(kid) = was.get(&name) {
                    leave(p, missing, *kid);
                } else {
                    p.unsure[0] |= why != std::io::ErrorKind::NotConnected;
                }
                if self.scope.folder_in(&full, of) != In::No {
                    self.unreadable(&full, DARK, &why);
                }
                here.insert(name);
                left_out = true;
                continue;
            }
            self.readable(&full, DARK);
            let dir = f.what == What::Dir;
            // (or it's a storage itself)
            let itself = (dir && of.is_none()).then(|| self.far_at(&full)).flatten();
            let of = of.or(itself.as_deref());
            if let (What::Other, Some(kid)) = (f.what, was.get(&name)) {
                // (moved to another drive with a link in its place, perhaps: that's no wish to delete it online)
                self.blocked(&full, Block::Link);
                here.insert(name);
                leave(p, missing, *kid);
                left_out = true;
                continue;
            }
            let inside = match f.what {
                What::Other | What::Dark => In::No,
                What::Dir => self.scope.folder_in(&full, of),
                What::File if self.scope.file_in(&full, f.stat.size, how, of) => In::Yes,
                What::File => In::No,
            };
            if inside == In::No {
                if dir && !crate::scope::never_syncs(&name) {
                    self.skipped.insert(rel.join(&f.name));
                }
                // (it did sync, and has grown too big, say: it isn't gone)
                if let Some(kid) = was.get(&name).filter(|k| p.f.nodes[**k].dir == dir) {
                    self.blocked(&full, Block::LeftOut);
                    here.insert(name);
                    leave(p, missing, *kid);
                } else if itself.is_some() {
                    // (a folder with the name of a storage that isn't ticked: the server has no place for it)
                    self.blocked(&full, Block::LeftOut);
                } else if p.marks.contains(&self.disk.mark(&f.stat))
                    && !crate::scope::is_copy(&name)
                    && self.was_known(p, kids, &f.stat, &rel.join(&f.name))
                {
                    // (renamed to that, or moved there: that's no wish to delete it online)
                    self.blocked(&full, Block::LeftOut);
                    self.stuck.insert(mark(&f.stat), rel.join(&f.name));
                }
                left_out = true;
                continue;
            }
            if !here.insert(name.clone()) {
                // (é written as one letter and as two: on the server they're one name)
                self.blocked(&full, Block::SameName);
                self.stuck.insert(mark(&f.stat), rel.join(&f.name));
                left_out = true;
                continue;
            }
            let known = was.get(&name).copied().filter(|k| p.f.nodes[*k].dir == dir);
            // (already found somewhere else, moved: then this is another one)
            let known = known.filter(|k| p.f.nodes[*k].here == Seen::Same);
            let Some(kid) = known else {
                if was.contains_key(&name) {
                    here.remove(&name);
                }
                if !p.about.takes(&name) {
                    self.blocked(&full, Block::BadName);
                    if dir {
                        self.skipped.insert(rel.join(&f.name));
                    }
                    self.stuck.insert(mark(&f.stat), rel.join(&f.name));
                    left_out = true;
                    continue;
                }
                if !dir && self.settling(&f.stat) {
                    // (it may be one that's missing somewhere else: that one waits for it)
                    let at = rel.join(&f.name);
                    let n = self.writing(&at, false);
                    p.wet.insert((id, fold(&name)));
                    match self.disk.steady {
                        true => drop(self.stuck.insert(mark(&f.stat), at)),
                        // (which one, nobody can say: but not for ever)
                        false => p.unsure[0] |= n <= 10,
                    }
                    p.again = true;
                    if let Some(d) = &mut self.dirty {
                        d.insert(rel.clone());
                    }
                    // (the folders around it aren't deleted for now)
                    let mut at = id;
                    while at != ROOT && p.busy.insert(at) {
                        at = p.f.nodes[at].at(Side::Here).map_or(ROOT, |x| x.parent);
                    }
                    continue;
                }
                // (nothing waits for it any more)
                let (mark, at) = (mark(&f.stat), rel.join(&f.name));
                if self.stuck.get(&mark) == Some(&at) {
                    self.stuck.remove(&mark);
                }
                news.push(New {
                    parent: id,
                    name,
                    dir,
                    what: (f.name.clone(), f.stat),
                    drive: drive.is_some_and(|d| d != f.dev),
                });
                continue;
            };
            p.facts[kid].disk = Some(f.name.clone());
            let own = (raw != name).then(|| f.name.clone());
            let mut other_letters = false;
            if let Some(mut r) = p.facts[kid].row.clone().filter(|r| r.disk != own) {
                other_letters = true;
                r.disk = own;
                if !p.dry {
                    let _ = self.keep(p, &r);
                }
                p.facts[kid].row = Some(r);
            }
            if dir {
                p.facts[kid].stat = Some(f.stat);
                p.facts[kid].drive = drive.map(|d| d != f.dev);
                let was = p.facts[kid].row.as_ref().map(|r| r.stat);
                let is = was.map(|w| self.disk.is(&w, &rel.join(&f.name)));
                p.f.nodes[kid].other = self.disk.steady && is == Some(Is::Another);
                if drive == Some(f.dev) && p.facts[kid].row.as_ref().is_some_and(|r| r.drive) {
                    // (what's there is only the empty place where the drive goes)
                    self.blocked(&full, Block::Away);
                    leave(p, missing, kid);
                    p.facts[kid].drive = Some(true);
                    continue;
                }
                let own = drive.is_some_and(|d| d != f.dev);
                p.f.nodes[kid].drive = own;
                self.no_longer(&full, |b| *b == Block::Away);
                if own && let Ok(number) = self.disk.number_of(&rel.join(&f.name)) {
                    let was = self
                        .store
                        .about(&format!("drive:{full}"))
                        .unwrap_or_default();
                    // (or it's there for the first time, over what synced from the drive below)
                    let first = p.facts[kid].row.as_ref().is_some_and(|r| !r.drive);
                    p.f.nodes[kid].swapped = first || !was.is_empty() && was != number;
                    if !p.dry && (was != number || !self.blind.contains_key(&full)) {
                        let at = self.disk.full(&rel.join(&f.name));
                        self.blind.insert(full.clone(), crate::run::one_case(&at));
                    }
                    if was != number {
                        p.drives.push((full.clone(), number));
                    }
                }
                // (another folder in its place: nothing of what's in it was heard of. On a simple drive only the watch knows)
                let new = !self.disk.steady
                    && self
                        .watch
                        .as_ref()
                        .is_some_and(|w| w.is_new(&rel.join(&f.name)));
                if new || deep || other_letters || p.f.nodes[kid].other || p.f.nodes[kid].swapped {
                    todo.push_back((kid, true));
                }
                continue;
            }
            let r = p.facts[kid].row.clone().expect("it was there before");
            let touched = self.touched.contains(&rel.join(&f.name));
            if !touched && r.stat.like(&f.stat, self.disk.steady) {
                continue;
            }
            if self.settling(&f.stat) {
                self.writing(&rel.join(&f.name), false);
                p.f.nodes[kid].here = Seen::Unknown;
                p.again = true;
                continue;
            }
            let mut changed = true;
            if r.stat.size == f.stat.size && r.hash.is_some() {
                let at = rel.join(&f.name);
                if !self.may_read(&at, &f.stat) {
                    self.writing(&at, false);
                    p.f.nodes[kid].here = Seen::Unknown;
                    p.again = true;
                    if let Some(d) = &mut self.dirty {
                        d.insert(rel.clone());
                    }
                    continue;
                }
                // (only touched, or written over with the same)
                match self.disk.hash(&at, &|| self.stopped()) {
                    Ok((h, s)) => {
                        changed = Some(h) != r.hash;
                        p.facts[kid].hash = Some(h);
                        p.facts[kid].stat = Some(s);
                    }
                    Err(e) => {
                        p.f.nodes[kid].here = Seen::Unknown;
                        p.again |= is_changing(&e);
                        if is_changing(&e) {
                            self.writing(&at, true);
                            if let Some(d) = &mut self.dirty {
                                d.insert(rel.clone());
                            }
                        } else if e.kind() != std::io::ErrorKind::Interrupted {
                            self.blocked(&full, Block::Refused(e.to_string()));
                        }
                        continue;
                    }
                }
            } else {
                p.facts[kid].stat = Some(f.stat);
            }
            if changed {
                p.f.nodes[kid].here = Seen::At {
                    place: Place { parent: id, name },
                    changed: true,
                };
            } else if let Some(s) = p.facts[kid].stat {
                // (not before: this pass may fail yet, and nothing else tells of it)
                self.touched.remove(&rel.join(&f.name));
                let r = Row { stat: s, ..r };
                if !p.dry {
                    let _ = self.keep(p, &r);
                }
                p.facts[kid].row = Some(r);
            }
        }
        for (name, kid) in was {
            if !here.contains(name) && p.f.nodes[*kid].here == Seen::Same {
                for x in Pass::below(kids, *kid) {
                    if p.f.nodes[x].here == Seen::Same {
                        p.f.nodes[x].here = Seen::Gone;
                        missing.insert(x);
                    }
                }
            }
        }
        if left_out {
            p.bare.insert(id);
        }
    }

    /// Finds what an earlier run couldn't finish. true: some of it is back under its name.
    fn leftovers(
        &mut self,
        p: &mut Pass,
        dir: Id,
        rel: &Path,
        list: &[Found],
    ) -> std::io::Result<bool> {
        let mut any = false;
        for f in list.iter().filter(|f| f.what == What::File) {
            // (only this account's own: another one may sync the same folder)
            let Some(name) = f.name.to_str().and_then(|n| n.strip_prefix(PART)) else {
                continue;
            };
            // (this computer's mark on a simple drive, or another one's)
            if dir == ROOT && name.ends_with("mark") {
                continue;
            }
            let at = rel.join(&f.name);
            let Some(name) = name.strip_prefix(&self.disk.own) else {
                // (whoever it was hasn't come back for it in days: it may be the only one of an edit)
                let most = match name.rsplit_once('.').map_or("", |x| x.1) {
                    "swap" | "old" => 3 * DAY,
                    // (someone may have it open for long, and that account looks after it)
                    "open" => 90 * DAY,
                    _ => i64::MAX,
                };
                let age = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos() as i64)
                    .saturating_sub(f.stat.ctime);
                if age > most && !p.dry {
                    // (it may not be this person's to rename)
                    if let Ok(copy) = self.disk.leftover(&at, None) {
                        self.found_again(None, copy);
                        any = true;
                    }
                }
                continue;
            };
            if name.ends_with(".part") {
                p.parts.push((dir, at));
                continue;
            }
            if p.dry {
                continue;
            }
            let id = name.split('-').next().and_then(|n| n.parse::<i64>().ok());
            let was = p
                .facts
                .iter()
                .position(|f| f.row.as_ref().is_some_and(|r| Some(r.id) == id));
            let node = was;
            // (one whose place was taken by another has no name to go by)
            let named = |r: &&Row| !r.name.starts_with('/');
            let was = was.and_then(|i| {
                let r = p.facts[i].row.as_ref().filter(named)?;
                Some((p.disk_path(i), r.hash))
            });
            let was = was.filter(|w| w.0.parent() == Some(rel));
            if name.ends_with(".open") {
                let name = was.map_or(rel.join("recovered"), |w| w.0);
                self.disk.expect(at, name, None);
                continue;
            }
            match self
                .disk
                .leftover(&at, was.as_ref().map(|w| (w.0.as_path(), w.1)))
            {
                Ok(copy) => {
                    self.found_again(was.map(|w| w.0), copy);
                    any = true;
                }
                // (one of these must not hold back all that's beside it. But what it belongs to isn't gone)
                Err(e) => {
                    p.hidden.extend(node);
                    if let Some(d) = &mut self.dirty {
                        d.insert(rel.to_path_buf());
                    }
                    let was = was.map_or(at, |w| w.0);
                    let why = format!("{HIDDEN}{e}");
                    self.blocked(&was.to_string_lossy(), Block::Refused(why));
                }
            }
        }
        Ok(any)
    }

    /// A folder doesn't sync any more, so nobody looks into it from now on: what this account has hidden in there gets its name
    /// back, or goes. `files`: those that were there, by their numbers online.
    pub(super) fn last_look(&mut self, rel: &Path, files: &HashMap<i64, (PathBuf, Option<Hash>)>) {
        // (never through a link)
        let list = self
            .disk
            .way(&rel.join("x"))
            .and_then(|_| self.disk.list(rel));
        for f in list.unwrap_or_default() {
            let name = f.name.to_string_lossy();
            let own = name.strip_prefix(PART);
            let Some(own) = own.and_then(|n| n.strip_prefix(&self.disk.own)) else {
                continue;
            };
            let at = rel.join(&f.name);
            if f.what != What::File {
                continue;
            }
            if own.ends_with(".part") {
                let _ = self.disk.drop_half(&at);
                continue;
            }
            let id = own.split('-').next().and_then(|n| n.parse::<i64>().ok());
            let was = id.and_then(|id| files.get(&id));
            let was = was.filter(|w| w.0.parent() == Some(rel));
            if own.ends_with(".open") {
                let name = was.map_or(rel.join("recovered"), |w| w.0.clone());
                self.disk.expect(at, name, None);
                continue;
            }
            match self.disk.leftover(&at, was.map(|w| (w.0.as_path(), w.1))) {
                Ok(copy) => self.found_again(was.map(|w| w.0.clone()), copy),
                Err(e) => {
                    let was = was.map_or(at, |w| w.0.clone());
                    let why = format!("{HIDDEN}{e}");
                    self.blocked(&was.to_string_lossy(), Block::Refused(why));
                }
            }
        }
    }

    /// Something of a person's that a power cut had left hidden has a name again: that's told.
    fn found_again(&self, was: Option<PathBuf>, copy: Option<PathBuf>) {
        if let Some(c) = copy {
            let was = was.unwrap_or_else(|| c.clone());
            let text = |p: PathBuf| p.to_string_lossy().into_owned();
            (self.say)(Event::KeptBoth(text(was), text(c)));
        }
    }

    /// Whether anything that was in this folder is in the one at `at`.
    pub(super) fn same_inside(
        &self,
        p: &Pass,
        kids: &HashMap<Id, HashMap<String, Id>>,
        id: Id,
        at: &Path,
    ) -> bool {
        let steady = self.disk.steady;
        if !steady && kids.get(&id).is_none_or(HashMap::is_empty) {
            return true;
        }
        kids.get(&id).into_iter().flatten().any(|(name, kid)| {
            let Some(r) = &p.facts[*kid].row else {
                return false;
            };
            let name = r.disk.clone().unwrap_or_else(|| name.into());
            self.disk.stat(&at.join(name)).is_ok_and(|s| match r.dir {
                true => !steady || s.ino == r.stat.ino,
                false => s.like(&r.stat, steady),
            })
        })
    }

    /// Whether this is something that did sync, and not another one that only got its number.
    fn was_known(
        &self,
        p: &Pass,
        kids: &HashMap<Id, HashMap<String, Id>>,
        is: &Stat,
        at: &Path,
    ) -> bool {
        let mark = self.disk.mark(is);
        let rows = p.facts.iter().map(|f| f.row.as_ref()).enumerate();
        let mut rows = rows.filter_map(|(id, r)| Some((id, r?)));
        rows.any(|(id, r)| self.disk.mark(&r.stat) == mark && self.is_this(p, kids, id, r, at))
    }

    /// Whether what's at `at` by now is this one, as it has its number. Each drive has numbers of its own. And without lasting
    /// ones a folder only has its date, which many another has as well: then it has to be gone from where it was, and
    /// something that was in it has to be in there.
    fn is_this(
        &self,
        p: &Pass,
        kids: &HashMap<Id, HashMap<String, Id>>,
        id: Id,
        r: &Row,
        at: &Path,
    ) -> bool {
        if self.disk.is(&r.stat, at) == Is::Another {
            return false;
        }
        let was = Self::was_at(p, id);
        match self.disk.steady {
            true => self.one_drive(p, &was, at),
            false if r.dir => {
                let any = kids.get(&id).is_some_and(|k| !k.is_empty());
                let gone = self.disk.stat(&was).is_err() || self.disk.one_thing(&was, at);
                any && gone && self.same_inside(p, kids, id, at)
            }
            false => true,
        }
    }

    /// Where it is here, or was when it was last seen.
    pub(super) fn was_at(p: &Pass, id: Id) -> PathBuf {
        let (mut names, mut at) = (Vec::new(), id);
        while at != ROOT && names.len() <= p.f.nodes.len() {
            let n = &p.f.nodes[at];
            let Some(is) = n.at(Side::Here).or(n.base.as_ref()) else {
                break;
            };
            names.push(p.disk_name(at, &is.name));
            at = is.parent;
        }
        names.iter().rev().collect()
    }

    /// Whether the folders that these two are in are on the same drive.
    pub(super) fn one_drive(&self, p: &Pass, one: &Path, other: &Path) -> bool {
        self.drive_of(p, one.parent()) == self.drive_of(p, other.parent())
    }

    /// The number of the drive that a folder is on, or what's left of the way to it.
    fn drive_of(&self, p: &Pass, dir: Option<&Path>) -> u64 {
        let dir = dir.unwrap_or(Path::new(""));
        if let Some(d) = p.devs.borrow().get(dir) {
            return *d;
        }
        // (without lasting numbers it's gone by size and date, which are the same on every drive)
        if !self.disk.steady {
            return 0;
        }
        let up = dir.ancestors().map(|d| self.disk.full(d));
        let is = up.filter_map(|d| std::fs::metadata(d).ok()).next();
        let is = is.map_or(0, |m| std::os::unix::fs::MetadataExt::dev(&m));
        p.devs.borrow_mut().insert(dir.to_path_buf(), is);
        is
    }

    fn settling(&self, s: &Stat) -> bool {
        // (a date that's still to come says nothing)
        s.mtime <= now_exact() as i64 && age(s.mtime) < self.set.settle
    }

    /// Whether a folder syncs, and where the storage is that it's in, if that's only connected to the server.
    fn how(&self, p: &Pass, side: Side, id: Id, path: &str) -> (In, Option<String>) {
        if id == ROOT {
            return (self.scope.top(), None);
        }
        let storage = Self::storage_of(p, side, id).or_else(|| self.far_at(path));
        (self.scope.folder_in(path, storage.as_deref()), storage)
    }

    /// Something here can't be read, so nothing in it syncs: that's told until it can be.
    /// `what`: `UNREADABLE` for a folder's list, `DARK` for something in one.
    fn unreadable(&mut self, path: &str, what: &str, e: &dyn std::fmt::Display) {
        let why = Block::Refused(format!("{what}{e}"));
        match path.is_empty() {
            false => self.blocked(path, why),
            // (the synced folder itself)
            true if self.said.entry(String::new()).or_default().insert(why) => {
                (self.say)(Event::Trouble(format!("Unable to read the folder: {e}")));
            }
            true => {}
        }
    }

    fn readable(&mut self, path: &str, what: &str) {
        let is = |b: &Block| matches!(b, Block::Refused(w) if w.starts_with(what));
        self.no_longer(path, is);
    }

    /// That's no reason any more. (Should there be another one, it's told again.)
    fn no_longer(&mut self, path: &str, is: impl Fn(&Block) -> bool) {
        if self.said.get(path).is_some_and(|w| w.iter().any(is)) {
            self.said.remove(path);
            if !path.is_empty() {
                (self.say)(Event::Settled(path.to_string()));
            }
        }
    }

    /// Whether a file at this place wouldn't sync, going by the names alone.
    pub(super) fn left_out(&self, path: &str) -> bool {
        let mut how = self.scope.top();
        for (end, _) in path.match_indices('/') {
            let dir = &path[..end];
            how = self.scope.folder_in(dir, self.far_at(dir).as_deref());
            if how == In::No {
                return true;
            }
        }
        let storage = self.far_at(path);
        !self.scope.file_in(path, 0, how, storage.as_deref())
    }

    /// The storage that a place is in, as far as the server told of any. (What's here need not have been joined with it yet.)
    fn far_at(&self, path: &str) -> Option<String> {
        if self.far.is_empty() {
            return None;
        }
        let ends = path.match_indices('/').map(|(at, _)| at);
        let mut ups = ends.chain([path.len()]).map(|end| &path[..end]);
        ups.find(|up| self.far.contains(*up)).map(String::from)
    }

    /// (what was in one may be elsewhere by now, and says for a while that it's in there: only the folder that it's connected
    /// at counts)
    fn storage_of(p: &Pass, side: Side, id: Id) -> Option<String> {
        let mut at = id;
        for _ in 0..p.f.nodes.len() {
            if p.f.nodes[at].mount && Self::mount_of(p, at) == "external" {
                return p.f.path(side, at);
            }
            at = p.f.nodes[at].at(side).map(|x| x.parent)?;
        }
        None
    }

    // ---------------------------------------------------------------- the server

    pub(super) fn look_there(&mut self, p: &mut Pass, all: bool) -> Got<()> {
        // (since when there's been something that can't be looked into, without a break)
        self.dark = self.store.about("dark").map_err(broken)?.parse().ok();
        self.look_everywhere_there(p, all)?;
        let since = match (p.dark, self.dark) {
            (true, None) => now().to_string(),
            (false, Some(_)) => String::new(),
            _ => return Ok(()),
        };
        if !p.dry {
            self.store.set_about("dark", &since).map_err(broken)?;
        }
        Ok(())
    }

    fn look_everywhere_there(&mut self, p: &mut Pass, all: bool) -> Got<()> {
        p.all = all;
        let kids = p.kids();
        let mut missing: HashSet<Id> = HashSet::new();
        let mut kept = 0;
        let mut news: Vec<New<Item>> = Vec::new();
        let top = match self.fresh {
            true => String::new(),
            false => self.store.about("top").map_err(broken)?,
        };
        let mut todo: VecDeque<Id> = VecDeque::new();
        let waits = !all && self.lists.contains_key("");
        let is = match top.is_empty() && !waits {
            true => String::new(),
            false => self.server.look("")?.etag,
        };
        if all || top.is_empty() || is != top {
            todo.push_back(ROOT);
        }
        loop {
            while !todo.is_empty() {
                if self.stopped() {
                    return Err(No::Stopped);
                }
                // (several at a time: most of it is waiting for answers)
                let some: Vec<Id> = todo
                    .drain(..todo.len().min(self.set.threads.max(1)))
                    .collect();
                // (none: its folder is gone, or somewhere inside itself as far as that's known by now)
                let ways: Vec<Option<String>> =
                    some.iter().map(|id| p.f.path(Side::There, *id)).collect();
                let lost: Vec<bool> = ways.iter().map(Option::is_none).collect();
                let paths: Vec<String> = ways.into_iter().map(Option::unwrap_or_default).collect();
                let server = self.server;
                // (as it was listed before: with the same ETag it's still so)
                let known = |id: Id, path: &str| -> Option<Listing> {
                    let etag = match id {
                        ROOT => &is,
                        id => &p.facts[id].item.as_ref()?.etag,
                    };
                    let l = self.lists.get(path).filter(|_| !all && !etag.is_empty())?;
                    (l.me.etag == *etag).then(|| l.clone())
                };
                let mut lists: Vec<Option<Got<Listing>>> = some
                    .iter()
                    .zip(&paths)
                    .zip(&lost)
                    .map(|((id, path), lost)| match lost {
                        true => Some(Err(No::NotFound)),
                        false => known(*id, path).map(Ok),
                    })
                    .collect();
                let mut ask: Vec<(&String, &mut Option<Got<Listing>>)> = paths
                    .iter()
                    .zip(&mut lists)
                    .filter(|(_, l)| l.is_none())
                    .collect();
                match &mut ask[..] {
                    [] => {}
                    [(path, to)] => **to = Some(server.list(path)),
                    all => std::thread::scope(|s| {
                        for (path, to) in all {
                            s.spawn(|| **to = Some(server.list(path)));
                        }
                    }),
                }
                for (id, (path, list)) in some.into_iter().zip(paths.into_iter().zip(lists)) {
                    let list = list.expect("each was asked for");
                    // (a storage outside may change without another ETag)
                    let far = |i: &Item| i.away || i.mount == "external";
                    if let Ok(l) = &list
                        && !l.me.etag.is_empty()
                        && !far(&l.me)
                        && !l.items.iter().any(far)
                        && kept < MOST
                    {
                        kept += l.items.len() + 1;
                        p.lists.insert(path.clone(), l.clone());
                    }
                    self.list_there(p, &kids, id, path, list, &mut todo, &mut missing, &mut news)?;
                }
            }
            let mut found = false;
            let mut by_id: HashMap<i64, Vec<Id>> = HashMap::new();
            if !news.is_empty() {
                for i in 1..p.f.nodes.len() {
                    if let Some(r) = &p.facts[i].row {
                        by_id.entry(r.id).or_default().push(i);
                    }
                }
            }
            for n in std::mem::take(&mut news) {
                let all = by_id.get(&n.what.id).into_iter().flatten().copied();
                let all: Vec<Id> = all.filter(|i| p.f.nodes[*i].dir == n.dir).collect();
                let mut was = all.iter().copied().find(|i| missing.contains(i));
                was = was.or(all.iter().copied().find(|i| p.lost.contains(i)));
                if was.is_none() {
                    // (its folder looked unchanged. What's shared twice has the same number in both places: it only moved if
                    // it isn't there any more)
                    let unseen = all.into_iter().find(|i| {
                        let up = p.f.nodes[*i].base.as_ref().map(|b| b.parent);
                        p.f.nodes[*i].there == Seen::Same
                            && up.is_some_and(|u| !p.listed.contains_key(&u))
                    });
                    if let Some(i) = unseen {
                        let at = p.f.path(Side::There, i);
                        was = match at.map_or(Err(No::NotFound), |at| self.server.look(&at)) {
                            Err(No::NotFound) => Some(i),
                            Ok(now) if now.id != n.what.id => Some(i),
                            Err(e) if whole(self.server, &e) => return Err(e),
                            _ => None,
                        };
                    }
                }
                match was {
                    Some(id) => {
                        found = true;
                        self.found_there(p, &kids, id, n, &mut todo, &mut missing)?;
                    }
                    None => news.push(n),
                }
            }
            if found || !todo.is_empty() {
                continue;
            }
            // another one where one was before: deleted and made again, or put in place by some program
            for n in std::mem::take(&mut news) {
                let was = kids.get(&n.parent).and_then(|k| k.get(&n.name)).copied();
                match was.filter(|i| missing.contains(i) && p.f.nodes[*i].dir == n.dir) {
                    Some(id) => {
                        found = true;
                        self.found_there(p, &kids, id, n, &mut todo, &mut missing)?;
                    }
                    None => news.push(n),
                }
            }
            if found {
                continue;
            }
            if news.is_empty() {
                break;
            }
            let mut mine: HashMap<(Id, String, bool), Id> = HashMap::new();
            for (id, n) in p.f.nodes.iter().enumerate() {
                if let (None, Seen::At { place, .. }, Seen::Gone) = (&n.base, &n.here, &n.there) {
                    mine.insert((place.parent, place.name.clone(), n.dir), id);
                }
            }
            let news = std::mem::take(&mut news);
            // (or a name that this drive takes for the same. But if the server has both, only the one that's just the same)
            let blind = |up: Id| self.set.rules.one_case || p.f.on_a_blind_one(up);
            let both: HashSet<(Id, &str)> = news.iter().map(|n| (n.parent, &n.name[..])).collect();
            let mut low: HashMap<(Id, String, bool), (Id, String)> = HashMap::new();
            let left = p.left.iter().map(|((up, name), id)| (*up, name, true, *id));
            let mine_too = mine
                .iter()
                .map(|((up, name, dir), id)| (*up, name, *dir, *id));
            for (up, name, dir, id) in mine_too.chain(left) {
                if blind(up) && !both.contains(&(up, &name[..])) {
                    low.insert((up, fold(name), dir), (id, name.clone()));
                }
            }
            for n in news {
                // (new on both sides, with the same name: one node)
                let exact = mine.get(&(n.parent, n.name.clone(), n.dir)).copied();
                let mut own = n.name.clone();
                if exact.is_none()
                    && !p.left.contains_key(&(n.parent, n.name.clone()))
                    && let Some((_, name)) = low.remove(&(n.parent, fold(&n.name), n.dir))
                {
                    own = name;
                }
                let id = mine.get(&(n.parent, own.clone(), n.dir)).copied();
                let left = p.left.remove(&(n.parent, own.clone()));
                // (a file with its name can't come where it is: then it counts as what it is, a folder with that name)
                if let (None, Some(id)) = (id, left) {
                    p.f.nodes[id].here = Seen::At {
                        place: Place {
                            parent: n.parent,
                            name: own,
                        },
                        changed: false,
                    };
                }
                let id = id.or(left.filter(|_| n.dir));
                let id = id.unwrap_or_else(|| p.add(n.dir));
                p.f.nodes[id].there = Seen::At {
                    place: Place {
                        parent: n.parent,
                        name: n.name,
                    },
                    changed: !n.dir,
                };
                p.f.nodes[id].can = n.what.can;
                p.f.nodes[id].mount = Self::mounted(p, n.parent, &n.what);
                p.facts[id].item = Some(n.what);
                if n.dir {
                    todo.push_back(id);
                }
            }
        }
        // (moved to the name of a folder here that has nothing in it that syncs: the same)
        for id in 1..p.f.nodes.len() {
            let n = &p.f.nodes[id];
            let (Some(at), true) = (n.at(Side::There), n.moved(Side::There)) else {
                continue;
            };
            let place = at.clone();
            if let Some(left) = p.left.remove(&(place.parent, place.name.clone())) {
                let changed = false;
                p.f.nodes[left].here = Seen::At { place, changed };
            }
        }
        Ok(())
    }

    /// Whether it's the very folder at which something is mounted, not one inside.
    fn mounted(p: &Pass, parent: Id, i: &Item) -> bool {
        !i.mount.is_empty() && (parent == ROOT || Self::mount_of(p, parent) != i.mount)
    }

    pub(super) fn mount_of(p: &Pass, id: Id) -> &str {
        let f = &p.facts[id];
        let own = f.item.as_ref().map(|i| &i.mount[..]);
        own.or(f.row.as_ref().map(|r| &r.mount[..]))
            .unwrap_or_default()
    }

    /// A known one, at another place or with another number.
    fn found_there(
        &mut self,
        p: &mut Pass,
        kids: &HashMap<Id, HashMap<String, Id>>,
        id: Id,
        n: New<Item>,
        todo: &mut VecDeque<Id>,
        missing: &mut HashSet<Id>,
    ) -> Got<()> {
        self.arrived(p, id, &n.what)?;
        let r = p.facts[id].row.clone().expect("it was there before");
        missing.remove(&id);
        if p.lost.remove(&id)
            && let Some(up) = p.f.nodes[id].base.as_ref().map(|b| b.parent)
            && let Some(mut r) = p.facts[up].row.clone().filter(|r| !r.etag.is_empty())
        {
            // (nobody looked whether it's still there, too: that's to be done as soon as it can be)
            r.etag.clear();
            if !p.dry {
                self.keep(p, &r)?;
            }
            p.facts[up].row = Some(r);
        }
        if n.dir {
            self.other_rights(p, kids, id, &n.what)?;
            let r = p.facts[id].row.clone().expect("it was there before");
            let lost = &mut p.lost;
            for x in came_along(kids, id, |x| missing.remove(&x) | lost.remove(&x)) {
                p.f.nodes[x].there = Seen::Same;
            }
            // (the server gives a folder and the one that it's in the same ETag: that of another one says nothing)
            if p.all || r.etag.is_empty() || r.etag != n.what.etag || r.id != n.what.id {
                todo.push_back(id);
            }
        }
        let changed = !n.dir && !same_content(&r, &n.what);
        p.f.nodes[id].there = Seen::At {
            place: Place {
                parent: n.parent,
                name: n.name,
            },
            changed,
        };
        p.f.nodes[id].can = n.what.can;
        p.f.nodes[id].mount = Self::mounted(p, n.parent, &n.what);
        p.facts[id].item = Some(n.what);
        Ok(())
    }

    /// What may be done in a folder changed, or where it comes from. The server gives nothing in it another ETag for that:
    /// all that's in it has to be asked for anew.
    fn other_rights(
        &mut self,
        p: &mut Pass,
        kids: &HashMap<Id, HashMap<String, Id>>,
        id: Id,
        i: &Item,
    ) -> Got<()> {
        let was = p.facts[id].row.as_ref().map(|r| (r.can, &r.mount));
        if was.is_none_or(|w| w == (i.can, &i.mount)) {
            return Ok(());
        }
        for x in Pass::below(kids, id) {
            if let Some(path) = p.f.path(Side::There, x) {
                self.lists.remove(&path);
            }
            // (remembered at once: this pass may not get to all of them)
            if let Some(mut r) = p.facts[x]
                .row
                .clone()
                .filter(|r| !r.etag.is_empty() && r.dir)
            {
                r.etag.clear();
                if !p.dry {
                    self.keep(p, &r)?;
                }
                p.facts[x].row = Some(r);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)] // (as above)
    fn list_there(
        &mut self,
        p: &mut Pass,
        kids: &HashMap<Id, HashMap<String, Id>>,
        id: Id,
        path: String,
        list: Got<Listing>,
        todo: &mut VecDeque<Id>,
        missing: &mut HashSet<Id>,
        news: &mut Vec<New<Item>>,
    ) -> Got<()> {
        let (how, storage) = self.how(p, Side::There, id, &path);
        let list = match list {
            Ok(l) if !l.me.away => l,
            Err(e) if id == ROOT || whole(self.server, &e) => return Err(e),
            _ => {
                // (what's missing elsewhere may be in there, for as long as nobody can look)
                // (but not for ever: what's deleted here for it is in the trash, and comes back if it was in there)
                p.unsure[1] |= self.dark.is_none_or(|since| now() - since < 86_400);
                (p.dark, p.again) = (true, true);
                let mut at = id;
                while let Some(up) = p.f.nodes[at].at(Side::There).map(|x| x.parent)
                    && up != ROOT
                    && p.murky.insert(up)
                {
                    at = up;
                }
                for x in Pass::below(kids, id) {
                    // (one that turned up elsewhere is there)
                    if missing.remove(&x) || x == id || p.f.nodes[x].there == Seen::Same {
                        p.f.nodes[x].there = Seen::Unknown;
                        p.lost.insert(x);
                    }
                }
                if self.waits.dark(&path) {
                    (self.say)(Event::Trouble(format!(
                        "Unable to look into the folder {path} on the server for now"
                    )));
                }
                // (it's asked for again until it can be, though the server says that nothing changed in it)
                if let Some(mut r) = p.facts[id]
                    .row
                    .clone()
                    .filter(|r| !r.etag.is_empty() && !p.dry)
                {
                    r.etag.clear();
                    self.keep(p, &r)?;
                    p.facts[id].row = Some(r);
                }
                return Ok(());
            }
        };
        self.waits.not_dark(&path);
        let none = HashMap::new();
        let was = kids.get(&id).unwrap_or(&none);
        let (mut there, mut extra, mut all) = (HashSet::new(), false, Vec::new());
        for i in list.items {
            let full = join(&path, &i.name);
            let of = match i.mount == "external" {
                true => Some(storage.as_deref().unwrap_or(&full)),
                false => None,
            };
            if i.dir && of == Some(&full[..]) {
                // (until now what's here in it was looked at as in any other folder)
                let new = self.far.insert(full.clone()) && self.scope.only_ticked(of).is_some();
                p.far |= new && self.disk.stat(Path::new(&full)).is_ok();
            } else if i.dir {
                self.far.remove(&full);
            }
            let inside = match i.dir {
                _ if i.sealed => In::No,
                true => self.scope.folder_in(&full, of),
                false if self.scope.file_in(&full, i.size, how, of) => In::Yes,
                false => In::No,
            };
            if inside == In::No {
                // (as above: it isn't gone)
                let known = was.get(&i.name).filter(|k| p.f.nodes[**k].dir == i.dir);
                if let Some(kid) = known.filter(|k| p.f.nodes[**k].there == Seen::Same) {
                    self.blocked(&full, Block::LeftOut);
                    there.insert(i.name.clone());
                    for x in Pass::below(kids, *kid) {
                        p.f.nodes[x].there = Seen::Unknown;
                    }
                }
                extra = true;
                continue;
            }
            if i.name != nfc(&i.name) {
                // (some storages outside keep é as two letters: asked for as one, it isn't found)
                self.blocked(&full, Block::NameThere);
                extra = true;
                continue;
            }
            let known = was
                .get(&i.name)
                .copied()
                .filter(|k| p.f.nodes[*k].dir == i.dir && p.f.nodes[*k].there == Seen::Same);
            if i.away {
                // (a storage that isn't there right now: what was in it isn't gone)
                there.insert(i.name.clone());
                extra = true;
                p.away.extend(known);
                for x in known.into_iter().flat_map(|k| Pass::below(kids, k)) {
                    p.f.nodes[x].there = Seen::Unknown;
                }
                continue;
            }
            all.push((i.name.clone(), i.id, i.etag.clone(), i.hash));
            let same = known.filter(|k| p.facts[*k].row.as_ref().is_some_and(|r| r.id == i.id));
            let Some(kid) = same else {
                news.push(New {
                    parent: id,
                    name: i.name.clone(),
                    dir: i.dir,
                    what: i,
                    drive: false,
                });
                continue;
            };
            there.insert(i.name.clone());
            self.arrived(p, kid, &i)?;
            let r = p.facts[kid].row.as_ref().expect("it was there before");
            if !i.dir && r.size == i.size {
                self.waits.whole(&full);
            }
            if i.dir {
                self.other_rights(p, kids, kid, &i)?;
                let r = p.facts[kid].row.as_ref().expect("it was there before");
                if p.all || r.etag.is_empty() || r.etag != i.etag {
                    todo.push_back(kid);
                }
            } else if r.etag == i.etag
                && r.size != i.size
                && r.hash.is_some()
                && p.f.nodes[kid].here == Seen::Same
                && self.waits.never_whole(&full)
            {
                // (a storage that changes what it's given, or that counts in another way)
                let why = "the server says that it has another size than what was sent";
                self.blocked(&full, Block::Refused(why.into()));
            } else if r.etag == i.etag && r.size != i.size && r.hash.is_some() {
                // (nobody wrote another one there: ours arrived only in part. So it's sent again)
                p.facts[kid].cut = true;
                if p.f.nodes[kid].here == Seen::Same {
                    let place = p.f.nodes[kid].base.clone().expect("it was there before");
                    p.f.nodes[kid].here = Seen::At {
                        place,
                        changed: true,
                    };
                }
            } else if !same_content(r, &i) {
                p.f.nodes[kid].there = Seen::At {
                    place: Place {
                        parent: id,
                        name: i.name.clone(),
                    },
                    changed: true,
                };
            }
            p.f.nodes[kid].can = i.can;
            p.f.nodes[kid].mount = Self::mounted(p, id, &i);
            p.facts[kid].item = Some(i);
        }
        p.f.nodes[id].extra = extra;
        for (name, kid) in was {
            if !there.contains(name) && p.f.nodes[*kid].there == Seen::Same {
                for x in Pass::below(kids, *kid) {
                    if p.f.nodes[x].there == Seen::Same {
                        p.f.nodes[x].there = Seen::Gone;
                        missing.insert(x);
                    }
                }
            }
        }
        p.listed.insert(id, (list.me.etag, all));
        Ok(())
    }

    /// An upload that never got an answer arrived all the same: then that's what both sides were last, and nobody else wrote
    /// anything there. What's here may be another one again by now, even the one from before.
    fn arrived(&mut self, p: &mut Pass, id: Id, i: &Item) -> Got<()> {
        let Some(r) = p.facts[id].row.clone() else {
            return Ok(());
        };
        if i.dir || r.etag == i.etag || same_content(&r, i) {
            return Ok(());
        }
        let sent = self.store.sent(r.key, "").map_err(broken)?;
        let Some(s) = sent.into_iter().find(|s| is_sent(s, i)) else {
            return Ok(());
        };
        let is = p.stat(id);
        let mine = match (p.f.nodes[id].here.clone(), is) {
            (Seen::Gone | Seen::Unknown, _) => None,
            (_, Some(is)) if s.stat.like(&is, self.disk.steady) => Some(s.hash),
            (Seen::Same, _) if r.hash.is_some() => r.hash,
            _ => p.facts[id].hash.or_else(|| {
                let h = self.disk.hash(&p.disk_path(id), &|| self.stopped());
                h.ok().map(|h| h.0)
            }),
        };
        let new = Row {
            stat: match mine == Some(s.hash) {
                true => is.unwrap_or(s.stat),
                false => s.stat,
            },
            hash: Some(s.hash),
            size: i.size,
            sum: i.hash,
            etag: i.etag.clone(),
            mtime: i.mtime,
            ..r
        };
        let f = &mut p.facts[id];
        (f.stat, f.hash) = (is, mine);
        let n = &mut p.f.nodes[id];
        let place = n.at(Side::Here).cloned();
        if let (Seen::Same | Seen::At { .. }, Some(place)) = (&n.here, place) {
            let changed = mine != Some(s.hash);
            n.here = match !changed && n.base.as_ref() == Some(&place) {
                true => Seen::Same,
                false => Seen::At { place, changed },
            };
        }
        if !p.dry {
            // (one that isn't remembered would be asked about for ever)
            self.keep(p, &new)?;
            self.store.arrived(new.key, "").map_err(broken)?;
        }
        p.facts[id].row = Some(new);
        Ok(())
    }

    // ---------------------------------------------------------------- both

    /// Where both sides have new content, says whether it's the same, if that can be told without fetching it.
    pub(super) fn compare(&mut self, p: &mut Pass) -> Got<()> {
        for id in 1..p.f.nodes.len() {
            let n = &p.f.nodes[id];
            let new = |s: &Seen| matches!(s, Seen::At { changed: true, .. });
            if n.dir || !new(&n.here) || !new(&n.there) {
                continue;
            }
            let (Some(stat), Some(item)) = (p.stat(id), p.facts[id].item.clone()) else {
                continue;
            };
            let alike = if stat.size != item.size {
                Some(false)
            } else if stat.size == 0 {
                Some(true)
            } else if let Some(h) = item.hash {
                match self.disk.hash(&p.disk_path(id), &|| self.stopped()) {
                    Ok((mine, s)) => {
                        p.facts[id].hash = Some(mine);
                        p.facts[id].stat = Some(s);
                        Some(mine == h)
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {
                        return Err(No::Stopped);
                    }
                    Err(e) => {
                        p.f.nodes[id].here = Seen::Unknown;
                        p.again = true;
                        if !is_changing(&e) {
                            let path = p.f.path(Side::There, id).unwrap_or_default();
                            self.blocked(&path, Block::Refused(e.to_string()));
                        } else {
                            self.writing(&p.disk_path(id), true);
                        }
                        continue;
                    }
                }
            } else if stat.seconds() == item.mtime && item.mtime > 0 && n.base.is_none() {
                // (size and date: that's what Nextcloud's own program goes by, too. Without a sum there's no more)
                Some(true)
            } else {
                None
            };
            p.f.nodes[id].alike = alike;
            if alike != Some(true) {
                self.as_before(p, id, &item);
            }
        }
        Ok(())
    }

    /// New on both sides only because the two were joined anew, on the same server: the one that's as it was when they
    /// were last the same isn't news.
    fn as_before(&mut self, p: &mut Pass, id: Id, item: &Item) {
        let n = &p.f.nodes[id];
        if n.base.is_some() {
            return;
        }
        let (Some(at), Some(path)) = (n.at(Side::Here).cloned(), p.f.path(Side::Here, id)) else {
            return;
        };
        // (an upload that never got an answer arrived, and it was written to since. The other way round nobody knows: it may
        // never have arrived)
        let sent = [0, crate::store::NEW].map(|k| self.store.sent(k, &path).unwrap_or_default());
        let sent = sent.concat();
        if sent.iter().any(|s| is_sent(s, item)) {
            p.careful.insert(id);
            let n = &mut p.f.nodes[id];
            (n.base, n.there) = (Some(at), Seen::Same);
            return;
        }
        let Some((was, etag)) = self.old.get(&path) else {
            return;
        };
        let mine = p.facts[id].hash.or_else(|| {
            let h = self.disk.hash(&p.disk_path(id), &|| self.stopped());
            h.ok().map(|h| h.0)
        });
        let here = mine.is_some() && mine == *was;
        let there = item.etag == *etag || item.hash.is_some() && item.hash == *was;
        if here == there {
            return;
        }
        p.facts[id].hash = mine;
        // (nobody can be sure: what's replaced goes to the trash)
        p.careful.insert(id);
        let n = &mut p.f.nodes[id];
        n.base = Some(at);
        match here {
            true => n.here = Seen::Same,
            false => n.there = Seen::Same,
        }
    }
}

const UNREADABLE: &str = "it can't be read: ";
pub(super) const HIDDEN: &str = "an edit of it is still there under a hidden name: ";
const DARK: &str = "it can't be looked at: ";

/// What was missing in a folder that turned up somewhere else is in there with it. But not what turned up in a third place
/// itself, nor what's missing from that.
fn came_along(
    kids: &HashMap<Id, HashMap<String, Id>>,
    id: Id,
    mut missing: impl FnMut(Id) -> bool,
) -> Vec<Id> {
    let (mut out, mut todo) = (Vec::new(), vec![id]);
    while let Some(at) = todo.pop() {
        for kid in kids.get(&at).into_iter().flat_map(HashMap::values) {
            if missing(*kid) {
                out.push(*kid);
                todo.push(*kid);
            }
        }
    }
    out
}

/// Whether that's what was sent, and not the same thing that somebody else put there. (Without a sum, its size and date
/// tell. And without a word of the server on when it came, nobody can say: then it's taken for somebody else's.)
pub(super) fn is_sent(s: &Sent, i: &Item) -> bool {
    let same = i.hash.map_or(s.stat.seconds() == i.mtime, |h| h == s.hash);
    let ours = match (s.new, s.till) {
        (_, -1) => false,
        (true, _) => i.made == s.at,
        // (one that's put together may take the server long after nobody waits for it any more)
        (_, 0) => (s.at - 2..s.at + 86_400).contains(&i.came),
        (_, till) => (s.at - 2..till + 3600).contains(&i.came),
    };
    s.stat.size == i.size && same && ours
}

/// Another ETag with the same content: only something about the file changed, not the file.
/// (And the other way round, with the same size and date: there the sum tells.)
fn same_content(r: &Row, i: &Item) -> bool {
    let other = r.sum.is_some() && i.hash.is_some() && r.sum != i.hash;
    if r.etag == i.etag {
        return !other && r.size == i.size;
    }
    // (without a sum, size and date: a lock, a comment, or a look at a storage outside gives a file a new ETag, too)
    let same = match i.hash {
        // (it had one, which goes away only when some other program writes to it)
        None => r.sum.is_none() && r.mtime == i.mtime && i.mtime > 0,
        h => r.hash.is_some() && r.hash == h,
    };
    r.size == i.size && same
}
