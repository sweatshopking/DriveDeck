//! Carries out a plan, step by step. Whatever turns out to be different from what the plan was made for is left for
//! the next pass.

use super::*;
use crate::local::{Put, What, changing, hash_of, is_changing};
use crate::plan::{Place, Plan, Why};
use crate::server::Upload;
use crate::store::NEW;
use sha1::{Digest, Sha1};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::Mutex;
use std::sync::mpsc;

/// From this size on, a transfer says how far it is.
const BIG: u64 = 8 << 20;

/// How long nothing is said at most while something big is at work.
const QUIET: Duration = Duration::from_secs(600);

/// After a path in what failed: it's its name that it can't have.
const NAME: &str = "\0";

enum Job {
    Up {
        /// The number of what's remembered of it
        key: i64,
        /// The folder it goes to, and how big it is
        folder: String,
        size: u64,
        id: Id,
        rel: PathBuf,
        path: String,
        over: Option<String>,
        known: Option<Hash>,
        /// As it was looked at
        was: Option<Stat>,
    },
    Down {
        id: Id,
        rel: PathBuf,
        path: String,
        item: Item,
        /// What may be replaced, and what's in it
        known: Option<Stat>,
        sum: Option<Hash>,
        /// Both sides have new content
        both: bool,
        /// The replaced one goes to the trash
        old: bool,
    },
}

/// What the threads that move files tell the one that has the record.
enum Told {
    /// Something is about to be sent. It's only sent once that's answered.
    Sending(Id, i64, String, Sent, mpsc::Sender<i64>),
    Done(Box<Job>, Got<Done>, bool),
}

enum Done {
    Up(Stat, Hash, crate::server::Made),
    Down(Stat, Hash, Option<PathBuf>),
}

impl Now {
    fn of(p: &Pass) -> Now {
        let n = p.f.nodes.len();
        Now {
            here: (0..n)
                .map(|id| {
                    let at = p.f.nodes[id].at(Side::Here)?;
                    Some((at.parent, p.disk_name(id, &at.name)))
                })
                .collect(),
            there: (0..n)
                .map(|id| {
                    p.f.nodes[id]
                        .at(Side::There)
                        .map(|at| (at.parent, at.name.clone()))
                })
                .collect(),
        }
    }

    /// None: it isn't there, or a folder above it isn't.
    fn here(&self, id: Id) -> Option<PathBuf> {
        let (mut names, mut at) = (Vec::new(), id);
        while at != ROOT {
            let (up, name) = self.here[at].as_ref()?;
            names.push(name);
            at = *up;
            if names.len() > self.here.len() {
                return None;
            }
        }
        Some(names.into_iter().rev().collect())
    }

    fn there(&self, id: Id) -> Option<String> {
        let (mut names, mut at) = (Vec::new(), id);
        while at != ROOT {
            let (up, name) = self.there[at].as_ref()?;
            names.push(name.as_str());
            at = *up;
            if names.len() > self.there.len() {
                return None;
            }
        }
        names.reverse();
        Some(names.join("/"))
    }

    fn same_place(&self, id: Id) -> bool {
        match (&self.here[id], &self.there[id]) {
            (Some((a, disk)), Some((b, name))) => {
                a == b && disk.to_str().is_some_and(|d| nfc(d) == *name)
            }
            _ => false,
        }
    }
}

impl Engine<'_> {
    pub(super) fn carry(&mut self, p: &mut Pass, plan: &Plan) -> Got<End> {
        let mut now = Now::of(p);
        self.refresh(p)?;
        let mut jobs = VecDeque::new();
        let mut ran = false;
        let mut held = self.held(p, plan);
        // (without an answer nobody knows where it is: nothing more is done to it in this pass)
        let mut vague: HashSet<Id> = HashSet::new();
        for step in &plan.steps {
            if self.stopped() {
                return Err(No::Stopped);
            }
            let to = match step {
                Step::Move(_, _, to) => to.parent,
                _ => ROOT,
            };
            let in_vague = |id| Self::in_any(&vague, &now, plan, id);
            if !vague.is_empty() && (in_vague(id_of(step)) || in_vague(to)) {
                p.again = true;
                self.look_again(p, &now, id_of(step));
                continue;
            }
            if matches!(step, Step::Delete(..)) && !ran {
                ran = true;
                self.sweep(p, &now, &jobs);
                self.transfer(p, &mut now, std::mem::take(&mut jobs))?;
                if self.more {
                    break;
                }
            }
            if let Step::Delete(Side::Here, id) = step
                && !Self::brought_over(p, &Self::all_in(p, &now, Side::Here, *id))
            {
                continue;
            }
            // (nor does anything take the place of one that stays until its twin got through: that's nobody's trouble)
            if let Step::MakeDir(Side::Here, id) | Step::Move(Side::Here, id, _) = step
                && self.in_the_way(p, &now, plan, step).is_some_and(|w| w.0)
            {
                match step {
                    Step::Move(..) => p.stayed.push((Side::Here, *id, true)),
                    _ => drop(held.insert((Side::Here, *id))),
                }
                self.look_again(p, &now, *id);
                continue;
            }
            if !self.may_try(p, plan, step, &held) {
                if let Some(w) = self.waits_for(p, step) {
                    self.waits.still(&w);
                }
                if let Step::Upload(id) | Step::Compare(id) | Step::KeepBoth(id) = step
                    && let (Some(at), Some(is)) = (now.here(*id), p.stat(*id))
                    && !self.may_read(&at, &is)
                {
                    self.writing(&at, false);
                }
                p.again = true;
                match step {
                    Step::MakeDir(side, id) => drop(held.insert((*side, *id))),
                    Step::Move(side, id, _) => {
                        let long = self
                            .waits_for(p, step)
                            .is_some_and(|w| !self.waits.may_try(&w));
                        p.stayed.push((*side, *id, long));
                    }
                    _ => {}
                }
                if let Step::Download(id) | Step::Compare(id) | Step::KeepBoth(id) = step
                    && let Some(i) = wanted(p, *id)
                {
                    p.keep.insert(part_name(&i));
                }
                self.look_again(p, &now, id_of(step));
                continue;
            }
            let r = match step {
                Step::Upload(_) | Step::Download(_) | Step::Compare(_) | Step::KeepBoth(_) => {
                    jobs.extend(self.job(p, &now, plan, step));
                    Ok(())
                }
                Step::MakeDir(side, id) => self.make_dir(p, &mut now, plan, *side, *id),
                Step::Move(side, id, to) => self.move_it(p, &mut now, *side, *id, to),
                // (it's to be deleted, but only once another one that has the same in it got through. Until then it stays: with a
                // new name each time, another service would bring it back by each of them)
                Step::Aside(Side::Here, id)
                    if plan.place[*id].is_none()
                        && !Self::brought_over(p, &Self::all_in(p, &now, Side::Here, *id)) =>
                {
                    p.stayed.push((Side::Here, *id, true));
                    continue;
                }
                Step::Aside(side, id) => {
                    let to = match side {
                        Side::Here => now.here[*id]
                            .as_ref()
                            .map(|(up, n)| (*up, nfc(&n.to_string_lossy()))),
                        Side::There => now.there[*id].clone(),
                    };
                    let Some((parent, name)) = to else { continue };
                    let odd = aside(&name, p.f.nodes[*id].dir);
                    // (should this be interrupted, the next pass has to know)
                    let right = p.odd.get(&name).unwrap_or(&name).clone();
                    let key = p.facts[*id].row.as_ref().map_or(0, |r| r.key);
                    self.store.set_odd(&odd, &right, key).map_err(broken)?;
                    let name = odd;
                    self.move_it(p, &mut now, *side, *id, &Place { parent, name })
                }
                Step::Same(id) => {
                    self.settle(p, &now, *id)?;
                    Ok(())
                }
                Step::Delete(Side::Here, id) => self.delete_here(p, &now, plan, *id),
                Step::Delete(Side::There, id) => self.delete_there(p, &now, plan, *id),
                Step::Forget(id) => match &p.facts[*id].row {
                    Some(r) => self.store.forget(r.key).map_err(broken),
                    None => Ok(()),
                },
                Step::Blocked(id, why) => {
                    let path = now.here(*id).map(|h| h.to_string_lossy().into_owned());
                    let path = path.or(now.there(*id)).unwrap_or_default();
                    let why = match why {
                        // (when nobody finds out, it's told)
                        Why::Wait if p.held => {
                            p.again = true;
                            self.look_again(p, &now, *id);
                            continue;
                        }
                        Why::Wait => Block::SameName,
                        Why::ReadOnly => Block::ReadOnly,
                        Why::SameName => Block::SameName,
                        Why::BothChanged => Block::BothChanged,
                    };
                    self.blocked(&path, why);
                    Ok(())
                }
            };
            // (without an answer nobody knows: it's asked for before the next pass)
            match r.as_ref().is_err_and(|e| e.unsure() || *e == No::SignIn) {
                true => {
                    self.doing = None;
                    vague.insert(id_of(step));
                }
                false => self.ended()?,
            }
            match r {
                Err(e) => {
                    self.failed_step(p, &now, step, e)?;
                    match step {
                        Step::MakeDir(side, id) => drop(held.insert((*side, *id))),
                        Step::Move(side, id, _) => p.stayed.push((*side, *id, true)),
                        _ => {}
                    }
                }
                // (transfers are only lined up)
                Ok(())
                    if !matches!(
                        step,
                        Step::Upload(_) | Step::Download(_) | Step::Compare(_) | Step::KeepBoth(_)
                    ) =>
                {
                    if let Some(w) = self.waits_for(p, step) {
                        self.waits.done(&w);
                    }
                    // (should it be held back again some day, or something in it, that's told again: the app takes it for done)
                    if let Step::Move(side, id, _) | Step::MakeDir(side, id) = step
                        && !self.said.is_empty()
                        && let Some(was) =
                            p.f.path(*side, *id).or_else(|| p.f.path(side.other(), *id))
                    {
                        let moves = matches!(step, Step::Move(..));
                        let to = p.f.path(side.other(), *id).filter(|_| moves);
                        self.said.retain(|path, _| {
                            let rest = path.strip_prefix(&was[..]);
                            let gone =
                                rest.is_some_and(|r| r.is_empty() || moves && r.starts_with('/'));
                            !gone && to.as_ref() != Some(path)
                        });
                    }
                    // (something may have waited for its place)
                    if let Step::Delete(Side::Here, id) = step {
                        p.again |= p.stayed.iter().any(|s| s.0 == Side::Here && s.1 == *id);
                    }
                }
                Ok(()) => {}
            }
        }
        self.sweep(p, &now, &jobs);
        self.transfer(p, &mut now, jobs)?;
        self.finish(p, &now)?;
        Ok(End::Done(p.again))
    }

    /// Whether another one still is where a step brings something, as it couldn't be moved away. The first: it's only there
    /// until its twin got through, and then goes. The second: it stays for long, and nothing has to ask all the time.
    fn in_the_way(&self, p: &Pass, now: &Now, plan: &Plan, step: &Step) -> Option<(bool, bool)> {
        let id = id_of(step);
        let to = match step {
            Step::Move(_, _, to) => to,
            _ => plan.place[id].as_ref()?,
        };
        let moves = matches!(step, Step::Move(..));
        let (rel, path) = (
            now.here(to.parent).map(|up| up.join(&to.name)),
            now.there(to.parent).map(|up| join(&up, &to.name)),
        );
        let is = |side: &Side, x: Id| match side {
            Side::Here => (moves || now.here[id].is_none()) && rel.is_some() && now.here(x) == rel,
            Side::There => {
                (moves || now.there[id].is_none()) && path.is_some() && now.there(x) == path
            }
        };
        let mut all = p.stayed.iter();
        let (side, x, long) = all.find(|(side, x, _)| *x != id && is(side, *x))?;
        Some((*side == Side::Here && plan.place[*x].is_none(), *long))
    }

    /// Whether it's one of these, or inside one of them online (or will be).
    fn in_any(these: &HashSet<Id>, now: &Now, plan: &Plan, mut id: Id) -> bool {
        for _ in 0..now.there.len() {
            if these.contains(&id) {
                return true;
            }
            let to = || plan.place[id].as_ref().map(|t| t.parent);
            match now.there[id].as_ref().map(|t| t.0).or_else(to) {
                Some(up) if up != ROOT && id != ROOT => id = up,
                _ => break,
            }
        }
        false
    }

    /// Parts of versions that nobody wants any more, or not there.
    fn sweep(&mut self, p: &mut Pass, now: &Now, jobs: &VecDeque<Job>) {
        // (what's in a folder that couldn't be asked for may still be wanted)
        let short = self.dark.is_none_or(|d| super::now() - d < 86_400);
        if p.dark && short {
            for (dir, _) in std::mem::take(&mut p.parts) {
                self.look_again(p, now, dir);
            }
            return;
        }
        let wanted: HashSet<PathBuf> = jobs
            .iter()
            .filter_map(|j| match j {
                Job::Down { rel, item, .. } => Some(self.disk.part(rel, &part_name(item))),
                Job::Up { .. } => None,
            })
            .collect();
        for (dir, was) in std::mem::take(&mut p.parts) {
            let name = was.file_name().unwrap_or_default();
            // (its folder may have moved)
            let at = now.here(dir).map_or(was.clone(), |d| d.join(name));
            let waits = |k: &String| self.disk.part(&at, k) == at;
            if !wanted.contains(&at) && !p.keep.iter().any(waits) {
                let _ = self.disk.drop_half(&at);
            } else if let (Some(d), Some(up)) = (&mut self.dirty, at.parent()) {
                // (nobody may want it any more by the next time)
                d.insert(up.to_path_buf());
            }
        }
    }

    fn failed_step(&mut self, p: &mut Pass, now: &Now, step: &Step, e: No) -> Got<()> {
        if whole(self.server, &e)
            || matches!(&e, No::Local(ErrorKind::Other, w) if w.starts_with("the record"))
        {
            return Err(e);
        }
        self.stale |= not_as_listed(&e);
        // (something here that doesn't sync has the name: it's tried again when something changes there)
        p.again |= !matches!(e, No::Local(ErrorKind::AlreadyExists, _));
        let id = id_of(step);
        self.look_again(p, now, id);
        // (something that the settings leave out has its name there)
        let taken = e == No::Changed
            && match step {
                Step::MakeDir(Side::There, _) => true,
                Step::Move(Side::There, _, to) => {
                    !now.there.contains(&Some((to.parent, to.name.clone())))
                        && now
                            .there(to.parent)
                            .is_some_and(|up| self.server.look(&join(&up, &to.name)).is_ok())
                }
                _ => false,
            };
        let path = now
            .there(id)
            .or(now.here(id).map(|h| h.to_string_lossy().into_owned()))
            .or(p.f.path(Side::Here, id));
        if let Some(what) = self.waits_for(p, step) {
            self.couldnt(what, &path.unwrap_or_default(), &e, taken);
        }
        Ok(())
    }

    fn couldnt(&mut self, what: waits::What, shown: &str, e: &No, taken: bool) {
        let why = match taken {
            true => self.waits.taken(what, shown),
            false => self.waits.failed(what, shown, e),
        };
        if let Some(why) = why {
            self.blocked(shown, why);
        }
    }

    /// Folders that can't be made for now, on either side.
    fn held(&self, p: &Pass, plan: &Plan) -> HashSet<(Side, Id)> {
        let all = plan.steps.iter().filter_map(|s| match s {
            Step::MakeDir(side, id) => {
                let w = self.waits_for(p, s)?;
                (!self.waits.may_try(&w)).then_some((*side, *id))
            }
            _ => None,
        });
        all.collect()
    }

    /// Whether a step may be tried now: it doesn't wait itself, nor does a folder that it needs.
    fn may_try(&self, p: &Pass, plan: &Plan, step: &Step, held: &HashSet<(Side, Id)>) -> bool {
        // (where somebody is just writing a new file here nothing else goes. Once it's whole, it's known what it is)
        let to = match step {
            Step::MakeDir(Side::Here, id) | Step::Download(id) => {
                let gone = p.f.nodes[*id].here == Seen::Gone;
                plan.place[*id].as_ref().filter(|_| gone)
            }
            Step::Move(Side::Here, _, to) => Some(to),
            _ => None,
        };
        if to.is_some_and(|to| p.wet.contains(&(to.parent, fold(&to.name)))) {
            return false;
        }
        let (side, mut at) = match step {
            Step::MakeDir(side, id) => (*side, plan.place[*id].as_ref().map(|x| x.parent)),
            Step::Move(side, _, to) => (*side, Some(to.parent)),
            Step::Upload(id) => (Side::There, plan.place[*id].as_ref().map(|x| x.parent)),
            Step::Download(id) | Step::Compare(id) | Step::KeepBoth(id) => {
                (Side::Here, plan.place[*id].as_ref().map(|x| x.parent))
            }
            _ => (Side::Here, None),
        };
        while let Some(up) = at.filter(|up| *up != ROOT && !held.is_empty()) {
            if held.contains(&(side, up)) {
                return false;
            }
            at = plan.place[up].as_ref().map(|x| x.parent);
        }
        if let Step::Upload(id) | Step::Compare(id) | Step::KeepBoth(id) = step
            && let Some(is) = p.stat(*id)
            && !self.may_read(&p.disk_path(*id), &is)
        {
            return false;
        }
        self.waits_for(p, step)
            .is_none_or(|w| self.waits.may_try(&w))
    }

    /// By what it's known when it fails: the side, and the path there before anything is carried out.
    fn waits_for(&self, p: &Pass, step: &Step) -> Option<(bool, String)> {
        let (side, id) = match step {
            Step::MakeDir(s, i) | Step::Move(s, i, _) | Step::Delete(s, i) => (*s, *i),
            Step::Upload(i) => (Side::There, *i),
            Step::Download(i) | Step::Compare(i) | Step::KeepBoth(i) => (Side::Here, *i),
            _ => return None,
        };
        p.f.path(side, id).or_else(|| p.f.path(side.other(), id))?;
        let mut path = self.waits_as(p, id, side == Side::There);
        // (that it can't have its new name doesn't hold back what's in it)
        if matches!(step, Step::Move(..)) {
            path.push_str(NAME);
        }
        Some((side == Side::There, path))
    }

    fn waits_as(&self, p: &Pass, id: Id, there: bool) -> String {
        let side = if there { Side::There } else { Side::Here };
        let path = p.f.path(side, id).or_else(|| p.f.path(side.other(), id));
        path.unwrap_or_default()
    }

    /// Whether a plan has anything that may be tried now.
    pub(super) fn has_work(&self, p: &Pass, plan: &Plan) -> bool {
        let new = std::cell::OnceCell::new();
        let mut held = self.held(p, plan);
        // (where one is that doesn't go yet: see `Step::Aside` in `carry`)
        let stays: Vec<&Place> = plan
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Aside(Side::Here, x)
                    if plan.place[*x].is_none() && !Self::brought_over(p, &[*x]) =>
                {
                    p.f.nodes[*x].at(Side::Here)
                }
                _ => None,
            })
            .collect();
        for s in &plan.steps {
            if let Step::MakeDir(Side::Here, id) = s
                && plan.place[*id].as_ref().is_some_and(|t| stays.contains(&t))
            {
                held.insert((Side::Here, *id));
            }
        }
        plan.steps.iter().any(|s| {
            // (one that's still to arrive elsewhere isn't deleted yet, nor the folder that it was in)
            let waits = match s {
                Step::Delete(Side::There, id) => {
                    let (new, now) = new.get_or_init(|| (self.arriving(p), Now::of(p)));
                    let all = match p.f.nodes[*id].dir && !new.is_empty() {
                        true => Self::all_in(p, now, Side::There, *id),
                        false => vec![*id],
                    };
                    !Self::brought_over(p, &all) || self.still_to_arrive(p, now, new, &all)
                }
                Step::Delete(_, id) => !Self::brought_over(p, &[*id]),
                Step::Download(id) | Step::MakeDir(Side::Here, id) => {
                    plan.place[*id].as_ref().is_some_and(|t| stays.contains(&t))
                }
                Step::Move(Side::Here, _, to) => stays.contains(&to),
                _ => false,
            };
            !waits && self.waits_for(p, s).is_some() && self.may_try(p, plan, s, &held)
        })
    }

    fn look_again(&mut self, p: &Pass, now: &Now, id: Id) {
        // (where it is, or else what's left of the way to where it was)
        let mut at = id;
        let up = loop {
            let base = p.f.nodes[at].base.as_ref().map(|b| b.parent);
            let there = now.there[at].as_ref().map(|t| t.0);
            at = match now.here[at].as_ref().map(|h| h.0).or(base).or(there) {
                Some(up) => up,
                None => ROOT,
            };
            if let Some(h) = now.here(at) {
                break h;
            }
        };
        let was = Self::left_from(p, now, id);
        if let Some(d) = &mut self.dirty {
            d.insert(up);
            d.extend(was);
        }
    }

    /// The folder it was in, if it's elsewhere now. (Without a look there, too, it wouldn't be seen that it moved: it would
    /// seem to be in both places.)
    fn left_from(p: &Pass, now: &Now, id: Id) -> Option<PathBuf> {
        let up = p.f.nodes[id].base.as_ref()?.parent;
        let is = now.here[id].as_ref().map(|h| h.0);
        (is != Some(up)).then(|| now.here(up)).flatten()
    }

    // ---------------------------------------------------------------- what's remembered

    /// Only things about them changed (what's allowed, an ETag with the same content): to be remembered first.
    fn refresh(&mut self, p: &mut Pass) -> Got<()> {
        for id in 1..p.f.nodes.len() {
            let n = &p.f.nodes[id];
            let Some(r) = &p.facts[id].row else { continue };
            let mut new = Row {
                can: n.can,
                extra: n.extra,
                // (a folder's, that is: what tells it from another one that takes its place)
                // (and as it was before it was looked into: what came later is still to be seen)
                stat: match (n.dir, n.other) {
                    (true, true) => p.facts[id].stat.or(p.looked.get(&id).copied()),
                    (true, _) => p.looked.get(&id).copied(),
                    _ => None,
                }
                .unwrap_or(r.stat),
                drive: p.facts[id].drive.unwrap_or(r.drive),
                ..r.clone()
            };
            let changed = matches!(
                n.there,
                Seen::At { changed: true, .. } | Seen::Gone | Seen::Unknown
            );
            if let Some(i) = p.facts[id].item.as_ref().filter(|_| !changed) {
                new.mount.clone_from(&i.mount);
                new.top = n.mount;
                new.id = i.id;
                if !n.dir {
                    new.etag.clone_from(&i.etag);
                    new.mtime = i.mtime;
                    new.sum = i.hash;
                }
            }
            if new != *r {
                self.keep(p, &new)?;
                p.facts[id].row = Some(new);
            }
        }
        Ok(())
    }

    /// Both sides have it at the same place, with the same content: that's the new last common state. false: not so (yet).
    fn settle(&mut self, p: &mut Pass, now: &Now, id: Id) -> Got<bool> {
        if id == ROOT {
            return Ok(true);
        }
        if !now.same_place(id) {
            return Ok(false);
        }
        let (parent, name) = now.there[id].clone().expect("it's there");
        if !self.may_be_in(p, now, id, parent)? {
            return Ok(false);
        }
        let up = p.facts[parent].row.as_ref().map_or(TOP, |r| r.key);
        let f = &p.facts[id];
        let (Some(stat), n) = (p.stat(id), &p.f.nodes[id]) else {
            return Ok(false);
        };
        let old = f.row.clone();
        let Some(mut r) = old.clone().or_else(|| {
            let i = f.item.as_ref()?;
            Some(Row {
                key: 0,
                parent: up,
                name: String::new(),
                disk: None,
                dir: n.dir,
                stat,
                hash: None,
                sum: None,
                drive: false,
                id: i.id,
                size: 0,
                etag: String::new(),
                mtime: 0,
                can: i.can,
                extra: false,
                mount: String::new(),
                top: false,
            })
        }) else {
            return Ok(false);
        };
        let disk = now.here[id].clone().expect("it's here").1;
        (r.parent, r.name, r.stat) = (up, name.clone(), stat);
        r.disk = (disk.to_str() != Some(&name)).then_some(disk);
        (r.can, r.extra) = (n.can, n.extra);
        r.drive = f.drive.unwrap_or(r.drive);
        if let Some(i) = &f.item {
            (r.id, r.mtime, r.mount) = (i.id, i.mtime, i.mount.clone());
            r.top = n.mount;
            if !n.dir {
                r.etag.clone_from(&i.etag);
                (r.sum, r.size) = (i.hash, i.size);
            }
        }
        if !n.dir {
            r.hash = f.hash.or(match &old {
                Some(o) if o.stat.size == stat.size && o.stat.mtime == stat.mtime => o.hash,
                _ => None,
            });
        }
        r.key = self.keep(p, &r)?;
        p.key.insert(r.key, id);
        let path = now.there(id).unwrap_or_default();
        if !p.f.nodes[id].dir {
            self.store.arrived(r.key, &path).map_err(broken)?;
        }
        if old.is_none() {
            // (new on both sides at once, or made on one of them just now)
            let side = match p.f.nodes[id].there {
                Seen::Gone => Side::Here,
                _ => Side::There,
            };
            self.note(
                Kind::Add,
                side,
                &r,
                &now.there(id).unwrap_or_default(),
                None,
            );
        }
        p.facts[id].row = Some(r);
        Ok(true)
    }

    /// Whether `id` can be remembered in that folder: it has to be remembered itself, and not (still) inside `id`.
    fn may_be_in(&mut self, p: &mut Pass, now: &Now, id: Id, folder: Id) -> Got<bool> {
        if folder == ROOT {
            return Ok(true);
        }
        let stale = p.facts[folder].row.as_ref().is_none_or(|r| {
            let at = now.there[folder].as_ref();
            at.is_none_or(|(up, name)| (Some(r.parent), &r.name) != (p.row_key(*up), name))
        });
        if stale && now.same_place(folder) && !self.settle(p, now, folder)? {
            return Ok(false);
        }
        let mut at = folder;
        for _ in 0..p.facts.len() {
            let Some(r) = p.facts[at].row.as_ref() else {
                break;
            };
            match p.key.get(&r.parent) {
                Some(up) if *up == id => return Ok(false),
                Some(up) if *up != ROOT => at = *up,
                _ => return Ok(true),
            }
        }
        Ok(false)
    }

    /// Folders in which everything is the same on both sides needn't be listed again until their ETag changes.
    fn finish(&mut self, p: &mut Pass, now: &Now) -> Got<()> {
        // (by place: what's shared twice has one number in two places)
        let of: HashMap<(i64, &str), Id> = (1..p.f.nodes.len())
            .filter_map(|id| {
                let r = p.facts[id].row.as_ref()?;
                Some(((r.parent, &r.name[..]), id))
            })
            .collect();
        let mut news: Vec<(Id, String)> = Vec::new();
        // (from the bottom up: ids of folders found later are higher, but moved ones aren't)
        let mut order: Vec<Id> = Vec::new();
        let mut done: HashSet<Id> = HashSet::new();
        let mut todo = vec![(ROOT, false)];
        while let Some((id, after)) = todo.pop() {
            if after {
                order.push(id);
                continue;
            }
            if !done.insert(id) {
                continue;
            }
            todo.push((id, true));
            let Some(key) = p.row_key(id) else { continue };
            for (name, ..) in p.listed.get(&id).into_iter().flat_map(|l| &l.1) {
                let kid = of.get(&(key, &name[..]));
                if let Some(k) = kid.filter(|k| p.listed.contains_key(k)) {
                    todo.push((*k, false));
                }
            }
        }
        // (one that's remembered but wasn't in the list: a delete that has still to be carried out. By name, too: what was
        // taken `apart` is remembered twice for a while)
        let mut left: HashSet<i64> = HashSet::new();
        {
            let mut rows: HashMap<i64, Vec<(i64, &str)>> = HashMap::new();
            for r in p.facts.iter().filter_map(|f| f.row.as_ref()) {
                rows.entry(r.parent).or_default().push((r.id, &r.name));
            }
            for (id, (_, inside)) in &p.listed {
                let Some(key) = p.row_key(*id) else {
                    continue;
                };
                let is: HashSet<(i64, &str)> = inside.iter().map(|x| (x.1, &x.0[..])).collect();
                if rows
                    .get(&key)
                    .into_iter()
                    .flatten()
                    .any(|r| !is.contains(r))
                {
                    left.insert(key);
                }
            }
        }
        let mut etags: HashMap<Id, String> = HashMap::new();
        let mut top = None;
        self.lists = match std::mem::take(&mut self.stale) {
            true => HashMap::new(),
            false => std::mem::take(&mut p.lists),
        };
        for id in order {
            let Some((etag, inside)) = p.listed.get(&id) else {
                continue;
            };
            let Some(key) = p.row_key(id) else {
                continue;
            };
            let whole = !left.contains(&key)
                && inside.iter().all(|(name, i, e, sum)| {
                    let r = of.get(&(key, &name[..])).copied();
                    let etag = r.and_then(|k| etags.get(&k)).cloned();
                    let r = r.and_then(|k| p.facts[k].row.as_ref());
                    r.is_some_and(|r| {
                        let same = r.dir || sum.is_none() || r.sum == *sum;
                        r.id == *i && etag.as_ref().unwrap_or(&r.etag) == e && !e.is_empty() && same
                    })
                });
            if whole && let Some(path) = now.there(id) {
                self.lists.remove(&path);
            }
            let etag = if whole { etag.clone() } else { String::new() };
            if id == ROOT {
                top = Some(etag);
            } else if p.facts[id].row.as_ref().is_some_and(|r| r.etag != etag) {
                etags.insert(id, etag.clone());
                news.push((id, etag));
            }
        }
        for (id, etag) in news {
            if let Some(mut r) = p.facts[id].row.clone() {
                r.etag = etag;
                self.keep(p, &r)?;
                p.facts[id].row = Some(r);
            }
        }
        // (last of all: should the power go before that, all of it is asked for again)
        if let Some(etag) = top {
            self.store.set_about("top", &etag).map_err(broken)?;
        }
        // (one that's gone here and is still remembered has to be seen to be gone again, and one that nobody can say
        // anything about would seem to be there)
        let gone = (1..p.f.nodes.len()).filter_map(|id| {
            let n = &p.f.nodes[id];
            let up = n.base.as_ref()?.parent;
            let waits = match n.here {
                Seen::Gone => now.here[id].is_none(),
                Seen::Unknown => p.f.nodes[up].here != Seen::Unknown,
                _ => false,
            };
            now.here(up).filter(|_| waits && p.facts[id].row.is_some())
        });
        let mut gone: Vec<PathBuf> = gone.collect();
        // (and into one that couldn't be looked into: it may not say by itself that it can be by now)
        let dark = (1..p.f.nodes.len()).filter(|id| {
            let n = &p.f.nodes[*id];
            n.dir && n.here == Seen::Unknown
        });
        gone.extend(dark.filter_map(|id| now.here(id)));
        self.unfinished = (1..p.f.nodes.len())
            .filter(|id| {
                let Seen::At { .. } = p.f.nodes[*id].here else {
                    return false;
                };
                let done = p.facts[*id].row.as_ref().is_some_and(|r| {
                    let at = now.here[*id].as_ref();
                    at.is_some_and(|(up, name)| {
                        p.row_key(*up) == Some(r.parent)
                            && name.to_str().is_some_and(|n| nfc(n) == r.name)
                            && (r.dir || Some(r.stat) == p.stat(*id))
                    })
                });
                !done && now.here[*id].is_some()
            })
            .flat_map(|id| {
                let is = now.here[id].as_ref().and_then(|h| now.here(h.0));
                is.into_iter().chain(Self::left_from(p, now, id))
            })
            .chain(gone)
            .collect();
        // (a folder that couldn't be listed at all has to be listed again, and so have those above it)
        Ok(())
    }

    // ---------------------------------------------------------------- folders and names

    fn make_dir(
        &mut self,
        p: &mut Pass,
        now: &mut Now,
        plan: &Plan,
        side: Side,
        id: Id,
    ) -> Got<()> {
        let Some(place) = plan.place[id].clone() else {
            return Ok(());
        };
        match side {
            Side::Here => {
                let Some(up) = now.here(place.parent) else {
                    return Err(No::Changed);
                };
                let at = up.join(&place.name);
                self.disk.can_be(&at)?;
                p.facts[id].stat = Some(self.disk.make_dir(&at)?);
                now.here[id] = Some((place.parent, place.name.clone().into()));
            }
            Side::There => {
                let Some(up) = now.there(place.parent) else {
                    return Err(No::Changed);
                };
                let path = join(&up, &place.name);
                // (should the answer never come, that's how it's known again, whatever its name here is by then)
                let what = p.stat(id).map(|stat| Sent {
                    hash: [0; 20],
                    stat,
                    at: mark(self.server),
                    till: 0,
                    new: true,
                });
                if let Some(s) = &what {
                    self.store.sending(NEW, &path, s).map_err(broken)?;
                }
                let made = self.server.make_dir(&path);
                if what.is_some() && !made.as_ref().is_err_and(No::unsure) {
                    self.store.arrived(NEW, &path).map_err(broken)?;
                }
                let made = made?;
                (self.say)(Event::MakingDir(side, path));
                p.facts[id].item = Some(Item {
                    name: place.name.clone(),
                    dir: true,
                    id: made.id,
                    etag: String::new(),
                    size: 0,
                    mtime: 0,
                    hash: None,
                    can: plan::Can::ALL,
                    mount: Self::mount_of(p, place.parent).to_string(),
                    away: false,
                    sealed: false,
                    made: 0,
                    came: 0,
                });
                p.f.nodes[id].can = plan::Can::ALL;
                now.there[id] = Some((place.parent, place.name));
            }
        }
        if side == Side::Here
            && let Some(h) = now.here(id)
        {
            (self.say)(Event::MakingDir(side, h.to_string_lossy().into_owned()));
            // (what's put into it from now on has to be noticed)
            if let Some(d) = &mut self.dirty {
                d.insert(h);
            }
        }
        self.settle(p, now, id).map(|_| ())
    }

    /// Something is about to be done to these on that side: see `Doing`.
    fn begin(
        &mut self,
        p: &Pass,
        side: Side,
        path: &str,
        ids: &[Id],
        to: Option<&Place>,
    ) -> Got<()> {
        self.ended()?;
        let key = |id: &Id| Some(p.facts[*id].row.as_ref()?.key);
        let keys: Vec<i64> = ids.iter().filter_map(key).collect();
        let to = match to {
            None => None,
            // (a folder that isn't known yet: then nobody can say later on where it was to go)
            Some(t) => match (t.parent, key(&t.parent)) {
                (ROOT, _) => Some((TOP, &t.name[..])),
                (_, Some(k)) => Some((k, &t.name[..])),
                _ => return Ok(()),
            },
        };
        if !keys.is_empty() {
            let n = self.store.doing(side == Side::There, path, &keys, to);
            self.doing = Some(n.map_err(broken)?);
        }
        Ok(())
    }

    /// It was done, or it certainly wasn't.
    fn ended(&mut self) -> Got<()> {
        match self.doing.take() {
            Some(n) => self.store.did(n).map_err(broken),
            None => Ok(()),
        }
    }

    /// What was moved online is on the storage that it was moved to, with all that's in it.
    fn mounted_there(&self, p: &mut Pass, now: &Now, id: Id, parent: Id) -> Got<()> {
        let mount = Self::mount_of(p, parent).to_string();
        let all = match p.f.nodes[id].dir {
            true => Self::all_in(p, now, Side::There, id),
            false => vec![id],
        };
        // (what's connected somewhere stays what it is, with all that's in it)
        let (mut rows, mut kept) = (Vec::new(), HashSet::new());
        for x in all {
            let up = now.there[x].as_ref().map(|t| t.0);
            if p.f.nodes[x].mount || x != id && up.is_some_and(|up| kept.contains(&up)) {
                kept.insert(x);
                continue;
            }
            let f = &mut p.facts[x];
            if let Some(i) = &mut f.item {
                i.mount.clone_from(&mount);
            }
            if let Some(r) = f.row.as_mut().filter(|r| r.mount != mount) {
                r.mount.clone_from(&mount);
                rows.push(r.clone());
            }
        }
        let all = || rows.iter().try_for_each(|r| self.store.put(r).map(drop));
        self.store.together(all).map_err(broken)
    }

    fn move_it(&mut self, p: &mut Pass, now: &mut Now, side: Side, id: Id, to: &Place) -> Got<()> {
        let (from, at) = match side {
            Side::Here => {
                let (Some(from), Some(up)) = (now.here(id), now.here(to.parent)) else {
                    return Err(No::Changed);
                };
                let old = &now.here[id].as_ref().expect("it's here").1;
                // (its own way of writing the name stays, if it's the same name)
                let name = match old.to_str().is_some_and(|o| nfc(o) == to.name) {
                    true => old.clone(),
                    false => to.name.clone().into(),
                };
                let at = up.join(&name);
                self.disk.can_be(&at)?;
                let dir = p.f.nodes[id].dir;
                if !dir {
                    self.untouched(p, id, &self.disk.stat(&from)?)?;
                }
                // (elsewhere its number tells where it went)
                if !self.disk.steady {
                    self.begin(p, side, &from.to_string_lossy(), &[id], Some(to))?;
                }
                let stat = match self.disk.rename(&from, &at) {
                    // (only its capital letters change, which this drive takes for the same name: by way of another one)
                    Err(e)
                        if e.kind() == ErrorKind::AlreadyExists
                            && self.disk.one_thing(&from, &at) =>
                    {
                        let right = nfc(&old.to_string_lossy());
                        let odd = aside(&right, dir);
                        let key = p.facts[id].row.as_ref().map_or(0, |r| r.key);
                        self.store.set_odd(&odd, &right, key).map_err(broken)?;
                        let mid = from.with_file_name(&odd);
                        self.disk.rename(&from, &mid)?;
                        self.disk.rename(&mid, &at).inspect_err(|_| {
                            let _ = self.disk.rename(&mid, &from);
                        })?
                    }
                    // (into a folder that's a drive of its own here: nothing moves there)
                    Err(e) if e.kind() == ErrorKind::CrossesDevices => {
                        return self.bring_anew(p, now, id, to);
                    }
                    r => r?,
                };
                // (changed just now: it has moved, but what's known of it isn't what it is)
                if dir || self.still(p, id, &stat).is_ok() {
                    p.facts[id].stat = Some(stat);
                } else {
                    p.again = true;
                    if let Some(d) = &mut self.dirty {
                        d.insert(up.clone());
                    }
                }
                now.here[id] = Some((to.parent, name));
                // (into a folder that isn't watched yet, perhaps: that would look as if it had gone away)
                if let (true, Some(w)) = (dir, &self.watch) {
                    let all = Self::all_in(p, now, Side::Here, id).into_iter();
                    all.filter(|x| p.f.nodes[*x].dir)
                        .filter_map(|x| now.here(x))
                        .for_each(|x| w.add(&x));
                }
                if let Some(d) = &mut self.dirty {
                    // (what was to be looked at in it moved along)
                    let old: Vec<PathBuf> =
                        d.iter().filter(|p| p.starts_with(&from)).cloned().collect();
                    for p in old {
                        d.remove(&p);
                        d.insert(at.join(p.strip_prefix(&from).unwrap_or(Path::new(""))));
                    }
                    // (where it was, another one of the same name may have waited)
                    d.insert(from.parent().map(Path::to_path_buf).unwrap_or_default());
                    if p.f.nodes[id].dir {
                        d.insert(at.clone());
                    }
                }
                (
                    from.to_string_lossy().into_owned(),
                    at.to_string_lossy().into_owned(),
                )
            }
            Side::There => {
                let (Some(from), Some(up)) = (now.there(id), now.there(to.parent)) else {
                    return Err(No::Changed);
                };
                let etag = (!p.f.nodes[id].dir).then(|| there_etag(p, id)).flatten();
                let at = join(&up, &to.name);
                self.begin(p, side, &from, &[id], Some(to))?;
                self.server.rename(&from, &at, etag.as_deref())?;
                now.there[id] = Some((to.parent, to.name.clone()));
                self.mounted_there(p, now, id, to.parent)?;
                (from, at)
            }
        };
        (self.say)(Event::Moved(side, from.clone(), at.clone()));
        // the last common state moves along, with the content it had
        if now.same_place(id)
            && let Some(mut r) = p.facts[id].row.clone()
        {
            let was = p.f.nodes[id].base.clone();
            let up = match to.parent {
                _ if !self.may_be_in(p, now, id, to.parent)? => None,
                ROOT => Some(TOP),
                x => p.facts[x].row.as_ref().map(|r| r.key),
            };
            if let Some(up) = up {
                let disk = &now.here[id].as_ref().expect("it's here").1;
                r.disk = (disk.to_str() != Some(&to.name)).then(|| disk.clone());
                (r.parent, r.name) = (up, to.name.clone());
                self.keep(p, &r)?;
                if was.as_ref() != Some(to) {
                    self.left(Some(&from), r.hash);
                    self.note(Kind::Move, side.other(), &r, &at, Some(from));
                }
                p.facts[id].row = Some(r);
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------- files

    fn job(&mut self, p: &mut Pass, now: &Now, plan: &Plan, step: &Step) -> Option<Job> {
        let (Step::Upload(id) | Step::Download(id) | Step::Compare(id) | Step::KeepBoth(id)) =
            *step
        else {
            return None;
        };
        let up = matches!(step, Step::Upload(_));
        let place = plan.place[id].as_ref()?;
        if matches!(step, Step::Compare(_) | Step::KeepBoth(_)) && self.still_coming(p, id) {
            p.again = true;
            self.look_again(p, now, id);
            return None;
        }
        // (a folder above it couldn't be made: the next pass tries again)
        let rel = now
            .here(id)
            .or_else(|| Some(now.here(place.parent)?.join(&place.name)));
        let path = now
            .there(id)
            .or_else(|| Some(join(&now.there(place.parent)?, &place.name)));
        // (nor does it go where another one still is that couldn't be moved away)
        let taken = self.in_the_way(p, now, plan, step);
        if let (Some((false, true)), Some(what)) = (taken, self.waits_for(p, step)) {
            let shown = path.clone().unwrap_or_default();
            self.couldnt(what, &shown, &No::Changed, true);
        }
        // (one that stays for long is waited for without asking all the time)
        let long = taken.is_some_and(|t| t.1);
        let (Some(rel), Some(path), None) = (rel, path, taken) else {
            p.again |= !long;
            self.look_again(p, now, id);
            return None;
        };
        let r = p.facts[id].row.as_ref();
        if up {
            let over = now.there[id].as_ref().and_then(|_| there_etag(p, id));
            if now.there[id].is_some() && over.is_none() {
                p.again = true;
                return None;
            }
            let known = r.filter(|_| over.is_some() && !p.facts[id].cut);
            let known = known.and_then(|r| r.hash);
            let folder = path.rsplit_once('/').map_or(String::new(), |p| p.0.into());
            return Some(Job::Up {
                key: r.map_or(NEW, |r| r.key),
                folder,
                size: p.stat(id).map_or(0, |s| s.size),
                id,
                rel,
                path,
                over,
                known,
                was: p.stat(id),
            });
        }
        let item = wanted(p, id)?;
        let known = now.here[id].as_ref().and_then(|_| p.stat(id));
        // (an older one comes instead of a newer one: perhaps the server was put back to an old state. Or nobody ever
        // looked whether what's here was the same as there, for want of a sum. Or it's another file, of which the server has no
        // earlier version)
        let another = |r: &Row| r.id != item.id && r.id > 0;
        let old = r.is_some_and(|r| {
            // (or its first answer never came)
            let first = r.etag.is_empty();
            item.mtime < r.mtime || r.hash.is_none() || r.etag == item.etag || another(r) || first
        }) || p.careful.contains(&id);
        let sum = p.facts[id].hash.or(r.and_then(|r| r.hash));
        let both = !matches!(step, Step::Download(_));
        Some(Job::Down {
            id,
            rel,
            path,
            item,
            known,
            sum,
            both,
            old,
        })
    }

    /// Changed on both sides, which with a `guest` may only mean that the other service was faster: a copy waits until
    /// neither side has changed for a while.
    pub(super) fn still_coming(&mut self, p: &Pass, id: Id) -> bool {
        if !self.set.rules.guest {
            return false;
        }
        let (Some(etag), Some(stat)) = (there_etag(p, id), p.stat(id)) else {
            return false;
        };
        let now = Instant::now();
        self.clash
            .retain(|_, (_, t)| now - *t < self.set.patience * 4 + Duration::from_secs(3600));
        let path = p.f.path(Side::Here, id).unwrap_or_default();
        let is = (etag, stat.size, stat.mtime);
        let c = self.clash.entry(path).or_insert((is.clone(), now));
        if c.0 != is {
            *c = (is, now);
        }
        let waits = now - c.1 < self.set.patience;
        if waits {
            let path = p.f.path(Side::Here, id).unwrap_or_default();
            self.coming.insert(path);
        }
        waits
    }

    fn transfer(&mut self, p: &mut Pass, now: &mut Now, jobs: VecDeque<Job>) -> Got<()> {
        if jobs.is_empty() {
            return Ok(());
        }
        if jobs.len() > 1 {
            (self.say)(Event::Transfers(jobs.len()));
        }
        let threads = self.set.threads.clamp(1, 16).min(jobs.len());
        let queue = Mutex::new(jobs);
        let (disk, server, stop, say, reserve) = (
            self.disk.clone(),
            self.server,
            self.stop,
            self.say,
            self.set.reserve,
        );
        // (a first sync can take days: what changes meanwhile shouldn't have to wait for its end)
        let (begin, slice) = (Instant::now(), self.set.slice.max(self.looked * 10));
        let late = AtomicBool::new(false);
        let over = AtomicBool::new(false);
        // (where there's no room, and for how much. Smaller ones may still fit, and
        // other folders may be on another storage)
        let full: Mutex<Vec<(String, u64)>> = Mutex::default();
        // asked to come back later
        let slow: Mutex<Option<No>> = Mutex::default();
        let rests = Rests::default();
        let mut end = Ok(());
        let touched = self.touched.len();
        std::thread::scope(|s| {
            let (tx, rx) = mpsc::channel();
            for _ in 0..threads {
                let (tx, disk, queue, over, full) = (tx.clone(), &disk, &queue, &over, &full);
                let (late, slow, rests) = (&late, &slow, &rests);
                s.spawn(move || {
                    // (one at least, or a slow computer would never get anywhere)
                    let mut any = false;
                    loop {
                        let job = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                        let Some(job) = job else { return };
                        if std::mem::replace(&mut any, true) && begin.elapsed() > slice {
                            late.store(true, Ordering::Relaxed);
                            return;
                        }
                        let room = |f: &Vec<(String, u64)>| match &job {
                            Job::Up { folder, size, .. } => {
                                !f.iter().any(|f| f.0 == *folder && *size >= f.1)
                            }
                            Job::Down { .. } => true,
                        };
                        let room = room(&full.lock().unwrap_or_else(|e| e.into_inner()));
                        let mut r = if over.load(Ordering::Relaxed) || stop.load(Ordering::Relaxed)
                        {
                            Err(No::Stopped)
                        } else if !room {
                            Err(No::Changed)
                        } else {
                            let w = Worker {
                                disk,
                                server,
                                stop,
                                say,
                                reserve,
                                rests,
                                tell: &tx,
                            };
                            // (one file that never gets through isn't a server that's away)
                            w.run(&job).map_err(|e| match e {
                                No::Offline(w) if server.look("").is_ok() => No::Refused(0, w),
                                e => e,
                            })
                        };
                        match &r {
                            Err(e) if e.everything() => over.store(true, Ordering::Relaxed),
                            // (asked to come back later)
                            Err(e @ No::Busy(..)) if whole(server, e) => {
                                over.store(true, Ordering::Relaxed);
                                let mut s = slow.lock().unwrap_or_else(|e| e.into_inner());
                                s.get_or_insert(e.clone());
                                r = Err(No::Stopped);
                            }
                            Err(No::Full) => {
                                if let Job::Up { folder, size, .. } = &job {
                                    let mut f = full.lock().unwrap_or_else(|e| e.into_inner());
                                    f.push((folder.clone(), *size));
                                }
                            }
                            _ => {}
                        }
                        if tx.send(Told::Done(Box::new(job), r, !room)).is_err() {
                            return;
                        }
                    }
                });
            }
            drop(tx);
            let mut sent: HashSet<Id> = HashSet::new();
            for told in rx {
                let (job, r, skipped) = match told {
                    Told::Done(job, r, skipped) => (*job, r, skipped),
                    Told::Sending(id, key, path, what, go) => {
                        match self.store.sending(key, &path, &what) {
                            Ok(at) => {
                                sent.insert(id);
                                let _ = go.send(at);
                            }
                            Err(e) => end = Err(broken(e)),
                        }
                        continue;
                    }
                };
                let went = matches!(&job, Job::Up { id, .. } if sent.remove(id));
                let r = self.transferred(p, now, job, r, (skipped, went));
                if let Err(e) = r {
                    over.store(true, Ordering::Relaxed);
                    // (what went wrong first, not what stopped because of it)
                    if end.is_ok() || end == Err(No::Stopped) {
                        end = Err(e);
                    }
                }
            }
        });
        if self.touched.len() != touched {
            self.note_touched();
        }
        if let Some(e) = slow.into_inner().unwrap_or_else(|e| e.into_inner()) {
            return Err(e);
        }
        if late.into_inner() {
            self.more = true;
            p.again = true;
        }
        end
    }

    /// `skipped`: it wasn't even tried. `sent`: at least some of it went out, as is remembered.
    fn transferred(
        &mut self,
        p: &mut Pass,
        now: &mut Now,
        job: Job,
        r: Got<Done>,
        (skipped, sent): (bool, bool),
    ) -> Got<()> {
        let (id, rel, path, up) = match &job {
            Job::Up { id, rel, path, .. } => (*id, rel, path, true),
            Job::Down { id, rel, path, .. } => (*id, rel, path, false),
        };
        let done = match r {
            Ok(d) => d,
            Err(e) => {
                // (what stopped it before anything was sent says nothing about the last time)
                if let (Job::Up { key, .. }, true) = (&job, sent) {
                    let no = matches!(
                        &e,
                        No::Denied(_) | No::TooBig | No::Full | No::Refused(400..500, _)
                    );
                    let s = &self.store;
                    match no {
                        true if *key == NEW => s.not_sent(NEW, path),
                        true => s.no_answer(*key, path, -1),
                        false => s.no_answer(*key, path, self.server.clock()),
                    }
                    .map_err(broken)?;
                }
                if e.everything() {
                    return Err(e);
                }
                self.stale |= not_as_listed(&e);
                p.again |= !matches!(e, No::Local(ErrorKind::AlreadyExists, _));
                self.look_again(p, now, id);
                // (what's left of it there may not be wanted any more by then)
                if let (false, Some(up), Some(d)) = (up, rel.parent(), &mut self.dirty) {
                    d.insert(up.to_path_buf());
                }
                if skipped {
                    return Ok(());
                }
                if matches!(e, No::Local(ErrorKind::ResourceBusy, _)) {
                    self.writing(rel, true);
                    return Ok(());
                }
                // (nothing was to be seen there, and yet it's taken: by something that the settings leave out)
                let taken = matches!((&job, &e), (Job::Up { over: None, .. }, No::Changed));
                self.couldnt((up, self.waits_as(p, id, up)), path, &e, taken);
                if taken {
                    // (what's there is asked for again, whatever was heard of it)
                    let up = p.f.nodes[id].at(Side::Here).map_or(ROOT, |a| a.parent);
                    if let Some(mut r) = p.facts[up].row.clone().filter(|r| !r.etag.is_empty()) {
                        r.etag.clear();
                        self.keep(p, &r)?;
                        p.facts[up].row = Some(r);
                        self.store.set_about("top", "").map_err(broken)?;
                    }
                }
                return Ok(());
            }
        };
        self.said.remove(path);
        for up in [true, false] {
            self.waits.done(&(up, self.waits_as(p, id, up)));
        }
        // (what was heard of it came before this pass, and it was read since. What somebody writes from here on is heard again)
        self.touched.remove(rel);
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let (new, side) = match done {
            Done::Up(stat, hash, made) => {
                if p.facts[id].cut {
                    self.waits.sent_again(path);
                }
                let new = now.there[id].is_none();
                let old = p.facts[id].item.take();
                let can = old
                    .as_ref()
                    .map(|i| i.can)
                    .or(p.facts[id].row.as_ref().map(|r| r.can));
                if new {
                    let up = p.f.nodes[id].at(Side::Here).map(|a| a.parent);
                    let up = now.here[id].as_ref().map(|h| h.0).or(up).unwrap_or(ROOT);
                    now.there[id] = Some((up, name.clone()));
                }
                let parent = now.there[id].as_ref().expect("just put there").0;
                let f = &mut p.facts[id];
                (f.stat, f.hash) = (Some(stat), Some(hash));
                let item = Item {
                    name,
                    dir: false,
                    id: made.id,
                    etag: made.etag,
                    size: stat.size,
                    mtime: stat.seconds(),
                    hash: Some(hash),
                    can: can.unwrap_or(plan::Can {
                        add: false,
                        ..plan::Can::ALL
                    }),
                    mount: Self::mount_of(p, parent).to_string(),
                    away: false,
                    sealed: false,
                    made: 0,
                    came: 0,
                };
                p.f.nodes[id].can = item.can;
                p.facts[id].item = Some(item);
                (self.say)(Event::Uploaded {
                    path: path.clone(),
                    new,
                });
                (new, Side::Here)
            }
            Done::Down(stat, hash, copy) => {
                let new = now.here[id].is_none();
                if new {
                    let up = now.there[id].as_ref().map_or(ROOT, |t| t.0);
                    now.here[id] = Some((up, rel.file_name().unwrap_or_default().to_owned()));
                }
                let f = &mut p.facts[id];
                (f.stat, f.hash) = (Some(stat), Some(hash));
                if let Some(c) = copy {
                    (self.say)(Event::KeptBoth(
                        nfc(&rel.to_string_lossy()),
                        c.to_string_lossy().into_owned(),
                    ));
                }
                (self.say)(Event::Downloaded(path.clone()));
                if f.item.is_none()
                    && let Job::Down { item, .. } = job
                {
                    p.facts[id].item = Some(item);
                }
                (new, Side::There)
            }
        };
        let was = p.facts[id].row.as_ref().map(|r| r.hash);
        let had = was.is_some();
        if !self.settle(p, now, id)? {
            // (one side has another name for it that the other can't have yet: what's in it is the same all the same)
            let f = &p.facts[id];
            if let (Some(r), Some(stat), Some(i)) = (&f.row, f.stat, &f.item) {
                let r = Row {
                    stat,
                    hash: f.hash,
                    id: i.id,
                    size: i.size,
                    etag: i.etag.clone(),
                    mtime: i.mtime,
                    sum: i.hash,
                    ..r.clone()
                };
                self.keep(p, &r)?;
                self.store.arrived(r.key, "").map_err(broken)?;
                p.facts[id].row = Some(r);
            }
        }
        if let Some(h) = was {
            self.left(now.there(id).as_deref(), h);
        }
        if had && let Some(r) = p.facts[id].row.clone() {
            let kind = if new { Kind::Add } else { Kind::Edit };
            self.note(kind, side, &r, &now.there(id).unwrap_or_default(), None);
        }
        Ok(())
    }

    // ---------------------------------------------------------------- deletes

    fn is_part(&self, name: &std::ffi::OsStr) -> bool {
        self.is_half(name, ".part")
    }

    /// One of this account's own hidden files.
    fn is_half(&self, name: &std::ffi::OsStr, kind: &str) -> bool {
        let n = name.to_string_lossy();
        let own = n.strip_prefix(crate::scope::PART);
        own.is_some_and(|n| n.starts_with(&self.disk.own)) && n.ends_with(kind)
    }

    /// All of `top` that's on that side now, itself first.
    fn all_in(p: &Pass, now: &Now, side: Side, top: Id) -> Vec<Id> {
        let mut kids: HashMap<Id, Vec<Id>> = HashMap::new();
        for id in 1..p.f.nodes.len() {
            let up = match side {
                Side::Here => now.here[id].as_ref().map(|h| h.0),
                Side::There => now.there[id].as_ref().map(|t| t.0),
            };
            if let Some(up) = up {
                kids.entry(up).or_default().push(id);
            }
        }
        let (mut out, mut at) = (vec![top], 0);
        while at < out.len() {
            out.extend(kids.get(&out[at]).into_iter().flatten());
            at += 1;
        }
        out
    }

    /// Something isn't at that place any more (see `calm`).
    fn left(&mut self, path: Option<&str>, hash: Option<Hash>) {
        if let Some(at) = path.filter(|_| self.set.rules.guest) {
            let w = self.went.entry((at.to_string(), hash));
            let w = w.or_insert((0, Instant::now()));
            *w = (w.0 + 1, Instant::now());
        }
    }

    fn forget_all(
        &mut self,
        p: &mut Pass,
        now: &Now,
        side: Side,
        ids: &[Id],
        moved: bool,
    ) -> Got<()> {
        let old = |id: &&Id| {
            let r = p.facts[**id].row.as_ref();
            r.is_some_and(|r| r.key <= self.ages.0 && !self.agreed.contains(&r.key))
        };
        let count = ids.iter().filter(old).count();
        if count > 0 && !moved {
            self.deleted[(side == Side::There) as usize].push((Instant::now(), count));
        }
        for id in ids {
            if let Some(r) = p.facts[*id].row.take() {
                let path_there = now.there(*id).or_else(|| p.f.path(Side::There, *id));
                let path = match side {
                    Side::Here => now.here(*id).map(|h| h.to_string_lossy().into_owned()),
                    Side::There => now.there(*id),
                };
                // (not the name it may have had for the last moment)
                let was = p.f.path(Side::Here, *id).or(p.f.path(Side::There, *id));
                self.left(was.as_deref(), r.hash);
                self.note(
                    Kind::Delete,
                    side.other(),
                    &r,
                    &path.unwrap_or_default(),
                    None,
                );
                // (whoever puts it back online later on means it)
                let sent = path_there.unwrap_or_default();
                self.store.arrived(r.key, &sent).map_err(broken)?;
                self.store.forget(r.key).map_err(broken)?;
            }
        }
        Ok(())
    }

    /// Whether all of these that were taken for something new elsewhere have arrived there.
    fn brought_over(p: &Pass, ids: &[Id]) -> bool {
        let waits = |id| p.twins.get(id).is_some_and(|t| p.facts[*t].row.is_none());
        !ids.iter().any(waits)
    }

    fn delete_here(&mut self, p: &mut Pass, now: &Now, plan: &Plan, top: Id) -> Got<()> {
        let all = Self::all_in(p, now, Side::Here, top);
        if !Self::brought_over(p, &all) {
            // (the server is asked for it again each time: it's still remembered)
            return Ok(());
        }
        // (something that lives on couldn't be moved out of it)
        if all.iter().any(|id| plan.place[*id].is_some()) {
            return Err(No::Changed);
        }
        let Some(rel) = now.here(top) else {
            return Ok(());
        };
        // (what a program wrote to a replaced file gets its own name first)
        if p.f.nodes[top].dir && self.look_after().iter().any(|c| c.starts_with(&rel)) {
            return Err(No::Changed);
        }
        // (another one of the same name may have waited for it to go)
        if let Some(d) = &mut self.dirty {
            d.insert(rel.parent().map(Path::to_path_buf).unwrap_or_default());
        }
        self.take_away(p, now, top, &all, false)
    }

    /// The server has it at another place, to which it can't be moved here: it's fetched there, and this one goes to the
    /// trash.
    fn bring_anew(&mut self, p: &mut Pass, now: &mut Now, top: Id, to: &Place) -> Got<()> {
        let all = Self::all_in(p, now, Side::Here, top);
        // (what's new here goes online first, and what's only here stays. So does what was moved into it, till it's in there
        // online, too)
        let same = |id: &Id| {
            let (n, f) = (&p.f.nodes[*id], &p.facts[*id]);
            let new = matches!(n.here, Seen::Unknown | Seen::At { changed: true, .. });
            let along = *id == top || !n.moved(Side::Here) || now.same_place(*id);
            f.row.is_some() && now.there[*id].is_some() && along && (n.dir || !new)
        };
        if !all.iter().all(same) {
            return Err(No::Changed);
        }
        self.take_away(p, now, top, &all, true)?;
        // (whatever else was to be done with it is done at the new place)
        all.iter().for_each(|id| now.here[*id] = None);
        // (nothing changed there, so only the whole list tells of it. One that was in it here may be anywhere there)
        let mut ups: HashSet<Id> = HashSet::from([to.parent]);
        ups.extend(all.iter().filter_map(|id| Some(now.there[*id].as_ref()?.0)));
        for up in ups.into_iter().filter(|up| !all.contains(up)) {
            if let Some(mut r) = p.facts[up].row.clone().filter(|r| !r.etag.is_empty()) {
                r.etag.clear();
                self.keep(p, &r)?;
                p.facts[up].row = Some(r);
            }
        }
        self.store.set_about("top", "").map_err(broken)?;
        p.again = true;
        Ok(())
    }

    /// Everything of it goes to the trash. Whatever isn't just as it was known stays, and the folders around it.
    /// `moved`: it only makes room for itself at another place.
    fn take_away(&mut self, p: &mut Pass, now: &Now, top: Id, all: &[Id], moved: bool) -> Got<()> {
        let rel = now.here(top).ok_or(No::Changed)?;
        let known: HashMap<PathBuf, Id> = all
            .iter()
            .filter_map(|id| Some((now.here(*id)?, *id)))
            .collect();
        let mut clean = true;
        let mut todo = vec![top];
        while let Some(id) = todo.pop() {
            let at = now.here(id).ok_or(No::Changed)?;
            if !p.f.nodes[id].dir {
                self.untouched(p, id, &self.disk.stat(&at)?)?;
                continue;
            }
            for f in self.disk.list(&at)? {
                match known.get(&at.join(&f.name)) {
                    Some(k) if (f.what == What::Dir) == p.f.nodes[*k].dir => todo.push(*k),
                    None if self.is_part(&f.name) => self.disk.drop_half(&at.join(&f.name))?,
                    // (a replaced one that a program has open, or had)
                    None if self.is_half(&f.name, ".open") => {
                        self.disk.drop_open(&at.join(&f.name))?
                    }
                    // (a leftover that never syncs, or something new: it stays, and so does the folder)
                    _ => clean = false,
                }
            }
        }
        if clean {
            self.begin(p, Side::Here, &rel.to_string_lossy(), all, None)?;
            let gone = match p.f.nodes[top].dir {
                true => {
                    let known: HashMap<PathBuf, Option<Stat>> = known
                        .iter()
                        .filter_map(|(at, id)| {
                            let stat = p.stat(*id).filter(|_| !p.f.nodes[*id].dir);
                            Some((at.strip_prefix(&rel).ok()?.to_path_buf(), stat))
                        })
                        .collect();
                    let fine = |at: &Path| self.all_known(at, &known);
                    self.disk.delete_dir(&rel, &fine)
                }
                false => {
                    let was = p.stat(top).ok_or(No::Changed)?;
                    self.disk.delete_file(&rel, &was)
                }
            };
            match gone {
                Ok(()) => {
                    (self.say)(Event::Deleted(
                        Side::Here,
                        rel.to_string_lossy().into_owned(),
                    ));
                    return self.forget_all(p, now, Side::Here, all, moved);
                }
                // (only single files can go to a trash on another drive)
                Err(e) if e.kind() == ErrorKind::CrossesDevices => {}
                Err(e) => return Err(e.into()),
            }
        }
        for id in all.iter().rev().copied() {
            let Some(at) = now.here(id) else { continue };
            if p.f.nodes[id].dir {
                // (stays when something's in it)
                if self.disk.remove_empty(&at).is_err()
                    && let Some(d) = &mut self.dirty
                {
                    d.insert(at.parent().map(Path::to_path_buf).unwrap_or_default());
                }
            } else {
                let was = p.stat(id).ok_or(No::Changed)?;
                self.begin(p, Side::Here, &at.to_string_lossy(), &[id], None)?;
                self.disk.delete_file(&at, &was)?;
                (self.say)(Event::Deleted(
                    Side::Here,
                    at.to_string_lossy().into_owned(),
                ));
            }
            self.forget_all(p, now, Side::Here, &[id], moved)?;
        }
        Ok(())
    }

    /// Whether there's nothing in the folder at `top` but what was to be deleted, just as it was, and open in no program.
    /// (None: a folder)
    fn all_known(
        &self,
        top: &Path,
        known: &HashMap<PathBuf, Option<Stat>>,
    ) -> std::io::Result<bool> {
        let mut todo = vec![PathBuf::new()];
        while let Some(dir) = todo.pop() {
            for e in std::fs::read_dir(top.join(&dir))? {
                let e = e?;
                let (rel, m) = (dir.join(e.file_name()), e.metadata()?);
                match known.get(&rel) {
                    Some(None) if m.is_dir() => todo.push(rel),
                    Some(Some(was)) if m.is_file() => {
                        // (asked before the look at its date: whoever closes it in between has written by then)
                        let open = crate::gate::in_use(&e.path()) == Some(true);
                        if !was.like(&Stat::of(&e.metadata()?), self.disk.steady) {
                            return Ok(false);
                        }
                        if open {
                            return Err(ErrorKind::ExecutableFileBusy.into());
                        }
                    }
                    _ => return Ok(false),
                }
            }
        }
        Ok(true)
    }

    /// As `still`, and nobody did anything to it since. (Its change time is new after a rename, too: this is for before.)
    fn untouched(&self, p: &Pass, id: Id, is: &Stat) -> Got<()> {
        let was = p.stat(id).ok_or(No::Changed)?;
        match was.like(is, self.disk.steady) {
            true => Ok(()),
            false => Err(No::Changed),
        }
    }

    /// Whether something is where this one was here, that nobody has looked at. (Many programs rename the old file and
    /// write a new one: in between, there's none.)
    fn back_again(&self, p: &Pass, now: &Now, id: Id) -> bool {
        let Some(at) = p.f.nodes[id].base.as_ref() else {
            return false;
        };
        let own = p.facts[id].row.as_ref().and_then(|r| r.disk.clone());
        let name = own.unwrap_or_else(|| at.name.clone().into());
        let Some(up) = now.here(at.parent) else {
            return false;
        };
        let full = up.join(&name);
        // (a folder that's left out may have the name of a file that's gone: that's not the file)
        let is = std::fs::symlink_metadata(self.disk.full(&full));
        is.is_ok_and(|m| p.f.nodes[id].dir || !m.is_dir())
            && !now.here.iter().flatten().any(|h| {
                h.0 == at.parent && (h.1 == name || self.disk.one_thing(&up.join(&h.1), &full))
            })
    }

    /// Is it still the file that the plan was made for?
    fn still(&self, p: &Pass, id: Id, is: &Stat) -> Got<()> {
        let was = p.stat(id).ok_or(No::Changed)?;
        let ino = !self.disk.steady || was.ino == is.ino;
        match was.size == is.size && was.mtime == is.mtime && ino {
            true => Ok(()),
            false => Err(No::Changed),
        }
    }

    /// What's here and not on the server yet, new or with other content: no room there, or it may not go where it is now.
    fn arriving(&self, p: &Pass) -> Vec<Id> {
        let waits = |id: &Id| {
            let n = &p.f.nodes[*id];
            let Seen::At { changed, .. } = n.here else {
                return false;
            };
            !n.dir
                && match &p.facts[*id].row {
                    None => n.base.is_none(),
                    // (another one was put in its place)
                    Some(r) => {
                        let is = p.stat(*id).map(|s| self.disk.mark(&s));
                        changed && is.is_some_and(|m| m != self.disk.mark(&r.stat))
                    }
                }
        };
        (1..p.f.nodes.len()).filter(waits).collect()
    }

    /// Whether one of those may be one of these, moved and changed. Until it's there the old one is all there is.
    fn still_to_arrive(&self, p: &Pass, now: &Now, new: &[Id], ids: &[Id]) -> bool {
        if new.is_empty() {
            return false;
        }
        let steady = self.disk.steady;
        let mut marks: HashMap<u64, Vec<Id>> = HashMap::new();
        // (where that's its size and date, an edit changes it: then the same name in another folder is enough)
        let mut names: HashSet<&str> = HashSet::new();
        for id in new {
            if let Some(s) = p.stat(*id) {
                marks.entry(self.disk.mark(&s)).or_default().push(*id);
            }
            if !steady && p.facts[*id].row.is_none() {
                names.extend(p.f.nodes[*id].at(Side::Here).map(|a| &a.name[..]));
            }
        }
        // (a new one may have been given the number of one that's deleted, or have it on another drive)
        let same = |r: &Row, was: Id, id: Id| {
            let at = now.here(id).unwrap_or_default();
            !steady
                || self.disk.stat(&at).is_err()
                || self.one_drive(p, &Self::was_at(p, was), &at)
                    && self.disk.is(&r.stat, &at) != crate::gate::Is::Another
        };
        ids.iter().any(|id| {
            let r = p.facts[*id].row.as_ref().filter(|r| !r.dir);
            r.is_some_and(|r| {
                let mut all = marks.get(&self.disk.mark(&r.stat)).into_iter().flatten();
                all.any(|n| n != id && same(r, *id, *n))
                    || names.contains(&r.name[..])
                    // (its last upload never got through: it was edited, and what it is by now nobody knows)
                    || !steady
                        && !names.is_empty()
                        && !self.store.sent(r.key, "").is_ok_and(|s| s.is_empty())
            })
        })
    }

    fn delete_there(&mut self, p: &mut Pass, now: &Now, plan: &Plan, top: Id) -> Got<()> {
        let all = Self::all_in(p, now, Side::There, top);
        if !Self::brought_over(p, &all) {
            // (the server is asked for it again each time: it's still remembered)
            return Ok(());
        }
        if all.iter().any(|id| plan.place[*id].is_some()) {
            return Err(No::Changed);
        }
        let Some(path) = now.there(top) else {
            return Ok(());
        };
        if self.still_to_arrive(p, now, &self.arriving(p), &all) {
            // (it's told of why it doesn't)
            self.look_again(p, now, top);
            return Ok(());
        }
        if self.back_again(p, now, top) {
            return Err(No::Changed);
        }
        // (first of all: it takes a moment, in which nobody looks at what's there)
        self.begin(p, Side::There, &path, &all, None)?;
        let etag = match p.f.nodes[top].dir {
            true => {
                // (the server can't be told "only this version" of a folder: it's asked right before. With things in it
                // that aren't known it isn't deleted at all)
                let known = p
                    .listed
                    .get(&top)
                    .map(|l| l.0.clone())
                    .or(p.facts[top].row.as_ref().map(|r| r.etag.clone()));
                let is = self.server.look(&path)?.etag;
                if known.is_none_or(|k| k.is_empty() || k != is) {
                    return Err(No::Changed);
                }
                None
            }
            false => Some(there_etag(p, top).ok_or(No::Changed)?),
        };
        let gone = match p.about.trash {
            true => self.server.delete(&path, etag.as_deref()),
            false => self.set_aside(&path, etag.as_deref()),
        };
        // (not found: somebody else deleted it, too, or it's somewhere else now. The next pass sees which)
        gone?;
        self.began = true;
        (self.say)(Event::Deleted(Side::There, path));
        self.forget_all(p, now, Side::There, &all, false)
    }

    /// A server without a trash would delete for good: there it goes into a folder of its own.
    fn set_aside(&self, path: &str, etag: Option<&str>) -> Got<()> {
        let day = crate::local::now_text();
        let (day, time) = day.split_once('T').unwrap_or((&day, ""));
        let mut to = String::new();
        for part in [crate::scope::DELETED, day] {
            to = join(&to, part);
            match self.server.make_dir(&to) {
                Ok(_) | Err(No::Changed) => {}
                Err(e) => return Err(e),
            }
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        for n in 0..100 {
            let name = match n {
                0 => name.to_string(),
                1 => format!("{} {name}", time.replace(':', "-")),
                n => format!("{} {n} {name}", time.replace(':', "-")),
            };
            match self.server.rename(path, &join(&to, &name), etag) {
                // (taken there, or another version by now)
                Err(No::Changed)
                    if self
                        .server
                        .look(path)
                        .is_ok_and(|i| etag.is_none_or(|e| e == i.etag)) => {}
                r => return r,
            }
        }
        Err(No::Changed)
    }
}

fn id_of(step: &Step) -> Id {
    match step {
        Step::MakeDir(_, i) | Step::Move(_, i, _) | Step::Aside(_, i) | Step::Delete(_, i) => *i,
        Step::Upload(i) | Step::Download(i) | Step::Compare(i) | Step::KeepBoth(i) => *i,
        Step::Same(i) | Step::Forget(i) | Step::Blocked(i, _) => *i,
    }
}

/// The version there that's to be fetched.
pub(super) fn wanted(p: &Pass, id: Id) -> Option<Item> {
    p.facts[id].item.clone().or_else(|| {
        let r = p.facts[id].row.as_ref()?;
        Some(Item {
            name: r.name.clone(),
            dir: false,
            id: r.id,
            etag: r.etag.clone(),
            size: r.size,
            mtime: r.mtime,
            hash: r.hash,
            can: r.can,
            mount: r.mount.clone(),
            away: false,
            sealed: false,
            made: 0,
            came: 0,
        })
    })
}

/// The mark for something new, by which it's known again: when it's sent, by the server's clock, but for a few minutes.
/// (Two computers may make a file of the same name in the very same second, as at midnight.)
fn mark(server: &dyn Server) -> i64 {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    server.clock() - n.map_or(0, |d| d.subsec_micros() % 600) as i64
}

/// What was listed isn't what's there.
fn not_as_listed(e: &No) -> bool {
    matches!(
        e,
        No::Changed | No::NotFound | No::Denied(_) | No::Refused(..)
    )
}

/// One name for each version, so a later run can go on with it.
fn part_name(i: &Item) -> String {
    let tag = &Sha1::digest(i.etag.as_bytes())[..6];
    let tag: String = tag.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{tag}", i.id)
}

/// The version there that's known.
fn there_etag(p: &Pass, id: Id) -> Option<String> {
    let f = &p.facts[id];
    let e = f
        .item
        .as_ref()
        .map(|i| &i.etag)
        .or(f.row.as_ref().map(|r| &r.etag))?;
    (!e.is_empty()).then(|| e.clone())
}

/// "a.txt" -> "a (moving 3f2a).txt": a name for a moment, and one that can be understood if it stays
fn aside(name: &str, dir: bool) -> String {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    crate::names::marked_text(name, &format!(" (moving {n:x})"), dir)
}

fn before_boot(m: &std::fs::Metadata) -> bool {
    let up = std::fs::read_to_string("/proc/uptime").ok();
    let up = up.and_then(|u| u.split(' ').next()?.parse::<f64>().ok());
    let age = m.modified().ok().and_then(|t| t.elapsed().ok());
    match (up, age) {
        (Some(up), Some(age)) => age.as_secs_f64() >= up,
        _ => true,
    }
}

/// Moves one file, on a thread of its own.
struct Worker<'a> {
    disk: &'a Disk,
    server: &'a dyn Server,
    stop: &'a AtomicBool,
    say: &'a (dyn Fn(Event) + Sync),
    reserve: u64,
    rests: &'a Rests,
    tell: &'a mpsc::Sender<Told>,
}

/// What the downloads that are at it still need, and on which drive: several at once could fill it, each with room for
/// itself.
#[derive(Default)]
struct Rests(Mutex<HashMap<u64, (u64, u64)>>);

struct Rest<'a> {
    all: &'a Rests,
    n: u64,
    drive: u64,
}

impl Rests {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<u64, (u64, u64)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn one(&self, drive: u64) -> Rest<'_> {
        let mut map = self.map();
        let n = (0..).find(|n| !map.contains_key(n)).unwrap_or(0);
        map.insert(n, (drive, 0));
        Rest {
            all: self,
            n,
            drive,
        }
    }
}

impl Rest<'_> {
    /// Takes that much, if it's there beside what the others need.
    fn takes(&self, bytes: u64, free: impl Fn() -> Option<u64>) -> Got<()> {
        let mut map = self.all.map();
        let others = map
            .iter()
            .filter(|(n, r)| **n != self.n && r.0 == self.drive);
        let others: u64 = others.map(|(_, r)| r.1).sum();
        if free().is_some_and(|f| bytes.saturating_add(others) > f) {
            return Err(No::Local(ErrorKind::StorageFull, String::new()));
        }
        map.insert(self.n, (self.drive, bytes));
        Ok(())
    }

    fn left(&self, bytes: u64) {
        self.all.map().insert(self.n, (self.drive, bytes));
    }
}

impl Drop for Rest<'_> {
    fn drop(&mut self) {
        self.all.map().remove(&self.n);
    }
}

impl Worker<'_> {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn run(&self, job: &Job) -> Got<Done> {
        match job {
            Job::Up {
                id,
                key,
                rel,
                path,
                over,
                known,
                was,
                ..
            } => self.up((*id, *key), rel, path, over.as_deref(), *known, *was),
            Job::Down {
                rel,
                path,
                item,
                known,
                sum,
                both,
                old,
                ..
            } => self.down(rel, path, item, (*known, *sum), *both, *old),
        }
    }

    /// Whether to stop, asked all the time while a file is read. Who says nothing for half an hour is taken for stuck.
    fn still(&self) -> impl Fn() -> bool + '_ {
        let last = std::cell::Cell::new(Instant::now());
        move || {
            if last.get().elapsed() > QUIET {
                last.set(Instant::now());
                (self.say)(Event::Trouble(super::STILL.into()));
            }
            self.stopped()
        }
    }

    /// Says how far a big one is, every few percent, and when that takes long.
    fn far<'b>(&'b self, up: bool, path: &'b str, size: u64) -> impl Fn(u64) -> bool + Sync + 'b {
        // (when it began, and with how much: some of it may be there from the last time. And what was said last, and when)
        let first: Mutex<Option<(Instant, u64, u64, Instant)>> = Mutex::new(None);
        let still = Mutex::new(self.still());
        move |n| {
            // (nothing goes yet, or all of it went: it's being read, or the server puts it together)
            if n == 0 {
                return !still.lock().unwrap_or_else(|e| e.into_inner())();
            }
            let percent = (n * 100).checked_div(size).unwrap_or(100).min(100);
            let mut first = first.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let (from, had, last, said) = first.get_or_insert((now, n, percent, now));
            let due = percent >= *last + 5 || said.elapsed() > QUIET;
            if size >= BIG && due && percent < 100 {
                (*last, *said) = (percent, now);
                let each = from.elapsed().as_secs_f64() / n.saturating_sub(*had).max(1) as f64;
                let left = each * (size - n.min(size)) as f64;
                (self.say)(Event::Progress {
                    up,
                    path: path.into(),
                    percent: percent as u8,
                    left: Some(left as u64),
                });
            }
            !self.stopped()
        }
    }

    fn up(
        &self,
        (id, key): (Id, i64),
        rel: &Path,
        path: &str,
        over: Option<&str>,
        known: Option<Hash>,
        was: Option<Stat>,
    ) -> Got<Done> {
        self.disk.way(rel)?;
        // (written to since the look, and perhaps right now: the next look tells whether it's whole)
        let same = |s: &Stat| was.is_none_or(|w| (w.size, w.mtime) == (s.size, s.mtime));
        if !same(&self.disk.stat(rel)?) {
            return Err(changing().into());
        }
        let (hash, stat) = self.disk.hash(rel, &self.still())?;
        if !same(&stat) {
            return Err(changing().into());
        }
        if let Some(over) = over.filter(|_| known == Some(hash)) {
            // (written over with the very same: the server has that already)
            let i = self.server.look(path)?;
            return match i.etag == over {
                true => Ok(Done::Up(
                    stat,
                    hash,
                    crate::server::Made {
                        id: i.id,
                        etag: i.etag,
                    },
                )),
                false => Err(No::Changed),
            };
        }
        let file = File::open(self.disk.full(rel))?;
        if Stat::of(&file.metadata()?) != stat {
            return Err(changing().into());
        }
        // (after a power cut it must not be an empty one here that's taken for the newer one)
        let _ = file.sync_all();
        if !self.disk.steady {
            self.disk.stays(rel);
        }
        // (should the answer never come, that's how it's known again)
        let (go, may) = mpsc::channel();
        let what = Sent {
            hash,
            stat,
            at: match over {
                None => mark(self.server),
                Some(_) => self.server.clock(),
            },
            till: 0,
            new: over.is_none(),
        };
        let _ = self
            .tell
            .send(Told::Sending(id, key, path.into(), what, go));
        let at = may.recv().map_err(|_| No::Stopped)?;
        let far = self.far(true, path, stat.size);
        let made = self.server.put(Upload {
            path,
            over,
            file,
            size: stat.size,
            mtime: stat.seconds(),
            hash,
            far: &far,
            mark: over.is_none().then_some(at),
        })?;
        Ok(Done::Up(stat, hash, made))
    }

    fn down(
        &self,
        rel: &Path,
        path: &str,
        item: &Item,
        (mut known, sum): (Option<Stat>, Option<Hash>),
        both: bool,
        old: bool,
    ) -> Got<Done> {
        self.disk.way(rel)?;
        self.disk.can_be(rel)?;
        let part = self.disk.part(rel, &part_name(item));
        let full = self.disk.full(&part);
        let far = self.far(false, path, item.size);
        let rest = self.rests.one(self.disk.drive_of(rel));
        let mut tries = 0;
        let hash = loop {
            let had = std::fs::symlink_metadata(&full)
                .ok()
                // (after a power cut its end may be nothing but zeros. With a sum that would show)
                .filter(|m| m.is_file() && (item.hash.is_some() || !before_boot(m)))
                .map_or(0, |m| m.len());
            rest.takes(item.size.saturating_sub(had), || {
                self.disk.free(rel).map(|f| f.saturating_sub(self.reserve))
            })?;
            let had = if had <= item.size && !item.etag.is_empty() {
                had
            } else {
                0
            };
            let open = || File::options().create(true).append(true).open(&full);
            let mut f = match open() {
                // (it had the rights of the one that it replaces when the power went: nobody can go on with it)
                Err(e) if e.kind() == ErrorKind::PermissionDenied && had > 0 => {
                    self.disk.drop_half(&part)?;
                    continue;
                }
                f => f?,
            };
            f.set_len(had)?;
            if had < item.size || item.size == 0 {
                let far = |n| {
                    rest.left(item.size.saturating_sub(n));
                    // (a server that doesn't come to an end would fill the drive)
                    n <= item.size && far(n)
                };
                let got = self.server.get(path, &item.etag, had, &mut f, &far);
                match got {
                    Err(No::Stopped) if !self.stopped() => {
                        let why = "more came than was promised";
                        return Err(No::Refused(0, why.into()));
                    }
                    // (this one can't go on in the middle, or the piece is of no use)
                    Err(No::Refused(..)) if had > 0 && tries == 0 => {
                        tries += 1;
                        f.set_len(0)?;
                        continue;
                    }
                    Err(e @ (No::Changed | No::NotFound | No::Denied(_))) => {
                        let _ = self.disk.drop_half(&part);
                        return Err(e);
                    }
                    r => r?,
                }
            }
            f.flush()?;
            drop(f);
            let hash = hash_of(&mut File::open(&full)?, &self.still())?;
            let long = std::fs::symlink_metadata(&full)?.len();
            // (a sum that some program told the server wrongly would be wrong forever: the second time it counts as it is)
            if long == item.size && (item.hash.is_none_or(|h| h == hash) || tries >= 2) {
                break hash;
            }
            self.disk.drop_half(&part)?;
            tries += 1;
            if tries > 2 {
                return Err(No::Offline("a download came out wrong".into()));
            }
        };
        // (the very same may be there already: new or changed on both sides alike, or brought by another service meanwhile)
        let is = std::fs::symlink_metadata(self.disk.full(rel)).ok();
        let is = is.filter(|m| m.is_file()).map(|m| Stat::of(&m));
        if is.is_some_and(|s| s.size == item.size) && (both || is != known) {
            // (when it can't be read just now, what came is kept for the next time)
            let (h, mine) = self.disk.hash(rel, &self.still())?;
            if h == hash {
                let _ = self.disk.drop_half(&part);
                return Ok(Done::Down(mine, hash, None));
            }
        }
        // (touched since the look, given another date, or written to with its date kept: only what's in it tells whether it's
        // still known.
        // `put` sees whether anything happens to it from here on. A simple drive doesn't tell of a touch at all)
        if let (Some(k), Some(s), false) = (known, is, both)
            && (s != k || !self.disk.steady)
            && k.size == s.size
        {
            known = match self.disk.hash(rel, &self.still()) {
                Ok((h, s)) if sum == Some(h) || sum.is_none() && s == k => Some(s),
                Err(e) if e.kind() == ErrorKind::Interrupted => return Err(No::Stopped),
                _ => None,
            };
        }
        // (the good one may be the only one, when what comes is empty or not what the server says it is)
        let old = old || item.size == 0 || item.hash.is_some_and(|h| h != hash);
        // (nothing known may be replaced when both changed: what's there gets another name)
        let known = known.filter(|_| !both);
        match self.disk.put(&part, rel, known, item.mtime, old) {
            Ok(Put::Done(s)) => Ok(Done::Down(s, hash, None)),
            Ok(Put::Kept(s, copy)) => Ok(Done::Down(s, hash, Some(copy))),
            Err(e) if is_changing(&e) => Err(No::Changed),
            Err(e) => Err(e.into()),
        }
    }
}
