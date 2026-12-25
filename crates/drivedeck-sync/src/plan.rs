//! Decides what syncing does: from what was last the same on both sides and what's there now, a list of steps.
//! Nothing here touches a disk or a network, or knows the time, so all of it can be tried with made-up trees.
//!
//! Files and folders are nodes, not paths: a renamed folder is the same node in another place, and what's in it
//! hasn't moved at all.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

/// A node's number in a `Forest`.
pub type Id = usize;
/// The synced folder itself.
pub const ROOT: Id = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    /// This computer
    Here,
    /// The server
    There,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::Here => Side::There,
            Side::There => Side::Here,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Place {
    pub parent: Id,
    pub name: String,
}

/// What one side shows of a node now.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum Seen {
    /// Where it last was, and with the same content
    #[default]
    Same,
    /// Not there (any more)
    Gone,
    /// Couldn't be looked at: nothing may be done about it
    Unknown,
    At {
        place: Place,
        /// Its content isn't what it last was (always false for a folder)
        changed: bool,
    },
}

/// What the server allows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Can {
    pub delete: bool,
    /// Rename or move
    pub rename: bool,
    /// Write over a file
    pub write: bool,
    /// Put new things into a folder
    pub add: bool,
}

impl Can {
    pub const ALL: Can = Can {
        delete: true,
        rename: true,
        write: true,
        add: true,
    };
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub dir: bool,
    /// Where it was when both sides were last the same; None: never yet
    pub base: Option<Place>,
    pub here: Seen,
    pub there: Seen,
    /// Both sides have new content: is it the same? None: only comparing the files can tell.
    pub alike: Option<bool>,
    pub can: Can,
    /// A folder with things online that don't sync (left out by a rule, encrypted): it isn't deleted there
    pub extra: bool,
    /// Another drive, storage, or person's folder is mounted here: when it's empty all at once, it's more likely away
    pub mount: bool,
    /// Another folder is here where it was, by its number: when it's empty all at once, a drive may be away
    pub other: bool,
    /// Here a drive of its own is mounted at it
    pub drive: bool,
    /// And it's another drive than the one that was there
    pub swapped: bool,
    /// That drive takes names that differ only in capital letters for the same
    pub blind: bool,
    /// Here, and there: it only has the name it has for a moment, as this program was interrupted, and belongs there
    pub meant: [Option<Place>; 2],
    /// Its name, when it's remembered without one, as another one has taken it
    pub right: Option<String>,
}

impl Node {
    pub fn seen(&self, side: Side) -> &Seen {
        match side {
            Side::Here => &self.here,
            Side::There => &self.there,
        }
    }

    pub fn seen_mut(&mut self, side: Side) -> &mut Seen {
        match side {
            Side::Here => &mut self.here,
            Side::There => &mut self.there,
        }
    }

    /// Where a side has it now.
    pub fn at(&self, side: Side) -> Option<&Place> {
        match self.seen(side) {
            Seen::Same => self.base.as_ref(),
            Seen::At { place, .. } => Some(place),
            // (where it was: that's where it still is, if it is)
            Seen::Unknown => self.base.as_ref(),
            Seen::Gone => None,
        }
    }

    /// The same, but where somebody wanted it: not the name this program gave it for a moment.
    pub fn wanted_at(&self, side: Side) -> Option<&Place> {
        let is = self.at(side)?;
        Some(
            self.meant[(side == Side::There) as usize]
                .as_ref()
                .unwrap_or(is),
        )
    }

    pub fn moved(&self, side: Side) -> bool {
        match (self.seen(side), &self.base) {
            (Seen::At { .. }, Some(b)) => self.wanted_at(side) != Some(b),
            _ => false,
        }
    }

    /// Whether somebody did something to it there that isn't a delete.
    fn alive_on(&self, side: Side) -> bool {
        self.changed(side) || self.moved(side)
    }

    pub fn changed(&self, side: Side) -> bool {
        matches!(self.seen(side), Seen::At { changed: true, .. })
    }

    fn unknown(&self) -> bool {
        self.here == Seen::Unknown || self.there == Seen::Unknown
    }
}

/// All nodes; the first is the synced folder.
#[derive(Clone, Debug, Default)]
pub struct Forest {
    pub nodes: Vec<Node>,
}

impl Forest {
    pub fn new() -> Self {
        Forest {
            nodes: vec![Node {
                dir: true,
                base: None,
                here: Seen::Same,
                there: Seen::Same,
                alike: None,
                can: Can::ALL,
                extra: false,
                mount: false,
                other: false,
                drive: false,
                swapped: false,
                blind: false,
                meant: [None, None],
                right: None,
            }],
        }
    }

    /// The path a side has it at now, "" for the synced folder itself.
    pub fn path(&self, side: Side, id: Id) -> Option<String> {
        let mut names = Vec::new();
        let mut at = id;
        while at != ROOT {
            let p = self.nodes[at].at(side)?;
            names.push(p.name.as_str());
            at = p.parent;
            if names.len() > self.nodes.len() {
                return None;
            }
        }
        names.reverse();
        Some(names.join("/"))
    }

    /// Folders that seem to be inside each other on that side: one of them was moved, and where the other one is by now
    /// nobody could see. Then nobody can say anything about any of them. true: that was so.
    pub fn untie(&mut self, side: Side) -> bool {
        // (0: not looked at, 1: on this way, 2: it leads to the top)
        let mut seen = vec![0u8; self.nodes.len()];
        seen[ROOT] = 2;
        let mut any = false;
        for id in 1..self.nodes.len() {
            let (mut way, mut at) = (Vec::new(), id);
            while seen[at] == 0 {
                seen[at] = 1;
                way.push(at);
                at = self.nodes[at].at(side).map_or(ROOT, |p| p.parent);
            }
            if seen[at] == 1 {
                any = true;
                let ring = way.iter().position(|x| *x == at).unwrap_or(0);
                for x in &way[ring..] {
                    let n = &mut self.nodes[*x];
                    match side {
                        Side::Here => n.here = Seen::Unknown,
                        Side::There => n.there = Seen::Unknown,
                    }
                }
            }
            way.into_iter().for_each(|x| seen[x] = 2);
        }
        any
    }

    /// In a drive of its own that ignores capital letters.
    pub fn on_a_blind_one(&self, mut id: Id) -> bool {
        for _ in 0..self.nodes.len() {
            let n = &self.nodes[id];
            if n.blind || id == ROOT {
                return n.blind;
            }
            let up = n.at(Side::Here).or(n.at(Side::There)).or(n.base.as_ref());
            id = up.map_or(ROOT, |p| p.parent);
        }
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Why {
    /// The server doesn't let this account change it
    ReadOnly,
    /// Two names that are one and the same on this drive
    SameName,
    /// Changed on both sides, and the settings don't let this computer's copy be put aside
    BothChanged,
    /// What had its name before isn't here, and nobody can say yet where it went
    Wait,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    MakeDir(Side, Id),
    Move(Side, Id, Place),
    /// Out of the way for now, under a passing name: another one takes its place first
    Aside(Side, Id),
    /// The file goes to the server, new or over the known version
    Upload(Id),
    /// The file comes here, new or over the known version
    Download(Id),
    /// New content on both sides: compare, then as `Same` or `KeepBoth`
    Compare(Id),
    /// Changed on both sides: this computer's version gets another name, and the server's comes here
    KeepBoth(Id),
    /// Both sides have it, and it's the same: only to be remembered
    Same(Id),
    /// With all that's in it
    Delete(Side, Id),
    /// Gone from both sides: only to be forgotten
    Forget(Id),
    Blocked(Id, Why),
}

/// What the settings allow.
#[derive(Clone, Copy, Debug)]
pub struct Rules {
    /// Changes here go to the server
    pub up: bool,
    /// Changes there come here
    pub down: bool,
    pub delete_there: bool,
    /// The drive here takes "A" and "a" for one name
    pub one_case: bool,
    /// Another program syncs this folder with another service: a change here may be one that only came here sooner
    pub guest: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            up: true,
            down: true,
            delete_there: true,
            one_case: false,
            guest: false,
        }
    }
}

impl Rules {
    fn may(&self, side: Side) -> bool {
        match side {
            Side::Here => self.down,
            Side::There => self.up,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// To be done in this order
    pub steps: Vec<Step>,
    /// Where each node belongs in the end; None: it goes
    pub place: Vec<Option<Place>>,
}

/// More would be deleted than looks right.
#[derive(Clone, Debug, PartialEq)]
pub struct TooMany {
    /// Where it would be deleted
    pub side: Side,
    pub count: usize,
    /// The first of them
    pub first: Id,
    /// Everything of this folder vanished from the other side at once
    pub emptied: Option<Id>,
}

struct Work<'a> {
    f: &'a Forest,
    rules: Rules,
    /// Some drive in it ignores capital letters
    blind: bool,
    alive: Vec<bool>,
    place: Vec<Option<Place>>,
    blocked: Vec<Option<Why>>,
}

pub fn plan(f: &Forest, rules: Rules) -> Plan {
    let n = f.nodes.len();
    let mut w = Work {
        f,
        rules,
        blind: f.nodes.iter().any(|n| n.blind),
        alive: vec![false; n],
        place: vec![None; n],
        blocked: vec![None; n],
    };
    w.choose();
    w.unring();
    w.revive();
    w.unclash();
    w.steps()
}

impl Work<'_> {
    /// Which files live on, and where everything would be.
    fn choose(&mut self) {
        self.alive[ROOT] = true;
        let cut = self.cut_off();
        for (id, cut) in cut.into_iter().enumerate().skip(1) {
            let n = &self.f.nodes[id];
            self.place[id] = self.wanted(id);
            self.alive[id] = if n.unknown() || n.base.is_none() || cut {
                true
            } else {
                match (&n.here, &n.there) {
                    (Seen::Gone, Seen::Gone) => false,
                    // A delete needs a reason: that this very thing was deleted on one side, and nothing else was done to
                    // it on the other, nor to a folder that went with it
                    (Seen::Gone, _) => {
                        self.went_along(id, Side::There) || !self.may_delete(Side::There, id)
                    }
                    (_, Seen::Gone) => {
                        self.went_along(id, Side::Here) || !self.may_delete(Side::Here, id)
                    }
                    _ => true,
                }
            };
        }
    }

    /// Whether something was done on that side to it, or to a folder it's in that the other side deleted with it. (An edit
    /// of a file, or a move: of a folder that's as much a wish to keep what's in it. What a folder gets put into it speaks
    /// for the folder by itself: see `revive`.)
    fn went_along(&self, id: Id, side: Side) -> bool {
        let f = self.f;
        let mut at = id;
        for _ in 0..f.nodes.len() {
            let n = &f.nodes[at];
            if at == ROOT || n.seen(side.other()) != &Seen::Gone {
                return false;
            }
            if n.alive_on(side) {
                return true;
            }
            match &n.base {
                Some(b) => at = b.parent,
                None => return false,
            }
        }
        false
    }

    /// What was in a mounted folder that's gone here as a whole. Deleting such a folder means "not on this computer",
    /// never "delete what's in there for everybody".
    fn cut_off(&self) -> Vec<bool> {
        let f = self.f;
        (0..f.nodes.len())
            .map(|id| {
                let mut at = id;
                for _ in 0..f.nodes.len() {
                    let n = &f.nodes[at];
                    if n.mount && n.here == Seen::Gone && n.there != Seen::Gone {
                        return n.base.is_some();
                    }
                    match &n.base {
                        Some(p) => at = p.parent,
                        None => return false,
                    }
                }
                false
            })
            .collect()
    }

    /// Whether the settings and the server let it be deleted there. (What may not be deleted lives on, and comes
    /// back where it's missing.)
    fn may_delete(&self, side: Side, id: Id) -> bool {
        let n = &self.f.nodes[id];
        match side {
            Side::Here => true,
            // (a folder someone shared, or a storage: deleting it would only cut this account off from it)
            Side::There => n.can.delete && !n.mount,
        }
    }

    /// (one that's only left on one side can't go without a name)
    fn wanted(&self, id: Id) -> Option<Place> {
        let mut to = self.wants(id)?;
        let n = &self.f.nodes[id];
        if to.name.starts_with('/')
            && n.there == Seen::Gone
            && let Some(name) = &n.right
        {
            to.name.clone_from(name);
        }
        Some(to)
    }

    fn wants(&self, id: Id) -> Option<Place> {
        let n = &self.f.nodes[id];
        if n.there == Seen::Unknown || n.here == Seen::Unknown {
            return n.base.clone();
        }
        if n.base.is_none() {
            // (their names may differ in capital letters. What only goes up is as it is here)
            if let (false, Some(at)) = (self.rules.down, n.wanted_at(Side::Here)) {
                return Some(at.clone());
            }
            return n
                .wanted_at(Side::There)
                .or(n.wanted_at(Side::Here))
                .cloned();
        }
        if n.moved(Side::There) {
            return n.wanted_at(Side::There).cloned();
        }
        if n.moved(Side::Here) && (n.can.rename || n.there == Seen::Gone) {
            return n.wanted_at(Side::Here).cloned();
        }
        n.base.clone()
    }

    /// "A into B" here and "B into A" there: each is fine, both together are a ring. The server's places have none.
    fn unring(&mut self) {
        for round in 0.. {
            let mut ring = None;
            let mut fine = vec![false; self.f.nodes.len()];
            fine[ROOT] = true;
            for id in 1..self.f.nodes.len() {
                let (mut at, mut way) = (id, Vec::new());
                let mut on = HashSet::new();
                while !fine[at] {
                    if !on.insert(at) {
                        let from = way.iter().position(|x| *x == at).unwrap_or(0);
                        ring = Some(way[from..].to_vec());
                        break;
                    }
                    way.push(at);
                    match &self.place[at] {
                        Some(p) => at = p.parent,
                        None => break,
                    }
                }
                if ring.is_some() {
                    break;
                }
                for x in way {
                    fine[x] = true;
                }
            }
            let Some(ring) = ring else { return };
            // (where one of them can't be looked at on the server: then they stay where they were, and there are no rings in
            // that)
            if round > self.f.nodes.len() {
                for id in 1..self.f.nodes.len() {
                    if let Some(b) = &self.f.nodes[id].base {
                        self.place[id] = Some(b.clone());
                    }
                }
                ring.iter()
                    .for_each(|id| self.blocked[*id] = Some(Why::SameName));
                return;
            }
            for id in ring {
                // (one that isn't there stays where it is: what's there never leads into it)
                if let Some(p) = self.f.nodes[id].at(Side::There) {
                    self.place[id] = Some(p.clone());
                }
            }
        }
    }

    /// A folder lives on when anything in it does.
    fn revive(&mut self) {
        for id in 1..self.f.nodes.len() {
            let n = &self.f.nodes[id];
            let kept = n.extra && n.there != Seen::Gone;
            if self.alive[id] || kept {
                let mut at = id;
                self.alive[at] = true;
                while let Some(p) = &self.place[at] {
                    at = p.parent;
                    if at == ROOT || self.alive[at] && at != id {
                        break;
                    }
                    self.alive[at] = true;
                }
            }
        }
    }

    fn key(&self, p: &Place) -> (Id, String) {
        let name = match self.rules.one_case || self.blind && self.f.on_a_blind_one(p.parent) {
            true => crate::names::fold(&p.name),
            false => p.name.clone(),
        };
        (p.parent, name)
    }

    /// Two nodes that would get one and the same name.
    fn unclash(&mut self) {
        let mut taken: HashMap<(Id, String), Id> = HashMap::new();
        // the server's keep their names, then those already here
        let rank = |n: &Node, want: &Place| {
            if n.wanted_at(Side::There) == Some(want) {
                0
            } else if n.wanted_at(Side::Here) == Some(want) {
                1
            } else {
                2
            }
        };
        let mut order: Vec<(u8, Id)> = (1..self.f.nodes.len())
            .filter(|id| self.alive[*id])
            .filter_map(|id| {
                let want = self.place[id].as_ref()?;
                Some((rank(&self.f.nodes[id], want), id))
            })
            .collect();
        order.sort_unstable();
        for (_, id) in order {
            let want = self.place[id].clone().expect("alive ones have a place");
            let other = match taken.entry(self.key(&want)) {
                Entry::Vacant(free) => {
                    free.insert(id);
                    continue;
                }
                Entry::Occupied(other) => *other.get(),
            };
            let n = &self.f.nodes[id];
            if n.at(Side::There) == Some(&want) {
                // (the server has both "A" and "a": only one of them can be on this drive)
                self.blocked[id] = Some(Why::SameName);
                continue;
            }
            // (it was put where the other one was, which will turn up elsewhere, or is gone: then it can keep its name)
            let o = &self.f.nodes[other];
            let there = o.wanted_at(Side::There);
            let there = there.is_some_and(|p| self.key(p) == self.key(&want));
            let came = n.base.is_none() || n.moved(Side::Here) && !n.moved(Side::There);
            if came && n.at(Side::Here) == Some(&want) && there && o.unknown() {
                self.blocked[id] = Some(Why::Wait);
                continue;
            }
            if self.rules.guest {
                // (another name would be news to the other service, and what it makes of it news to this one: that need
                // not end. So both wait for the person.)
                let o = &self.f.nodes[other];
                let settled = o.at(Side::Here) == Some(&want) && o.at(Side::There) == Some(&want);
                for (x, wait) in [(id, true), (other, !settled)] {
                    if wait {
                        self.blocked[x] = Some(Why::SameName);
                    }
                }
                continue;
            }
            for k in 2.. {
                let place = Place {
                    parent: want.parent,
                    name: crate::names::marked_text(&want.name, &format!(" ({k})"), n.dir),
                };
                if let Entry::Vacant(free) = taken.entry(self.key(&place)) {
                    free.insert(id);
                    self.place[id] = Some(place);
                    break;
                }
            }
        }
        // (nothing goes into a folder that can't be here)
        for id in 1..self.f.nodes.len() {
            let mut at = id;
            while at != ROOT && self.alive[at] {
                if self.blocked[at].is_some() {
                    self.blocked[id] = self.blocked[at];
                    break;
                }
                match &self.place[at] {
                    Some(p) => at = p.parent,
                    None => break,
                }
            }
        }
    }

    fn steps(&self) -> Plan {
        let f = self.f;
        let mut children: HashMap<Id, Vec<Id>> = HashMap::new();
        for id in 1..f.nodes.len() {
            if self.alive[id]
                && let Some(p) = &self.place[id]
            {
                children.entry(p.parent).or_default().push(id);
            }
        }
        // from the top down
        let mut order = Vec::new();
        let mut todo = vec![ROOT];
        while let Some(at) = todo.pop() {
            if at != ROOT {
                order.push(at);
            }
            if let Some(c) = children.get(&at) {
                todo.extend(c.iter().rev());
            }
        }
        let mut out = Vec::new();
        for id in 1..f.nodes.len() {
            if !self.alive[id] && f.nodes[id].here == Seen::Gone && f.nodes[id].there == Seen::Gone
            {
                out.push(Step::Forget(id));
            }
        }
        // (what can't get there, by side, and so nothing in it either)
        let mut cut: HashSet<Id> = HashSet::new();
        for side in [Side::Here, Side::There] {
            if self.rules.may(side) {
                cut.extend(self.arrange(side, &order, &mut out));
            }
        }
        for id in &order {
            let up = self.place[*id].as_ref().map_or(ROOT, |p| p.parent);
            if cut.contains(id) || cut.contains(&up) {
                cut.insert(*id);
                continue;
            }
            if let Some(s) = self.content(*id) {
                out.push(s);
            }
        }
        for side in [Side::Here, Side::There] {
            if self.rules.may(side) && (side == Side::Here || self.rules.delete_there) {
                self.deletes(side, &mut out);
            }
        }
        let place = (0..f.nodes.len())
            .map(|id| self.place[id].clone().filter(|_| self.alive[id]))
            .collect();
        Plan { steps: out, place }
    }

    fn stays_away(&self, id: Id) -> bool {
        self.blocked[id].is_some() || self.f.nodes[id].unknown()
    }

    /// Folders made and things moved on one side, so that everything there is where it belongs.
    /// Answers which can't be made there.
    fn arrange(&self, side: Side, order: &[Id], out: &mut Vec<Step>) -> Vec<Id> {
        let mut cut = Vec::new();
        let f = self.f;
        let mut now: HashMap<(Id, String), Id> = HashMap::new();
        let mut at: HashMap<Id, Place> = HashMap::new();
        let key = |p: &Place| match side {
            Side::Here => self.key(p),
            Side::There => (p.parent, p.name.clone()),
        };
        for id in 1..f.nodes.len() {
            if let Some(p) = f.nodes[id].at(side) {
                now.insert(key(p), id);
                at.insert(id, p.clone());
            }
        }
        let mut aside: HashSet<Id> = HashSet::new();
        // (nothing goes into a folder that nobody can say anything about there: it may be away, or have another name. Nor
        // into one that can't be made)
        let mut dark: HashSet<Id> = HashSet::new();
        for &id in order {
            let up = self.place[id].as_ref().map_or(ROOT, |p| p.parent);
            if dark.contains(&up) || f.nodes[id].seen(side) == &Seen::Unknown {
                dark.insert(id);
            }
            if self.stays_away(id) {
                continue;
            }
            let n = &f.nodes[id];
            let want = self.place[id].as_ref().expect("alive ones have a place");
            let is = at.get(&id).cloned();
            if is.as_ref() == Some(want) && !aside.contains(&id) {
                continue;
            }
            if dark.contains(&id) {
                if is.is_none() {
                    cut.push(id);
                    dark.insert(id);
                }
                continue;
            }
            // (a folder that somebody shared, or a storage: gone there, it isn't made anew as a plain one)
            let lost = n.mount && n.base.is_some() && n.there == Seen::Gone;
            if side == Side::There && (lost || !self.allowed_there(id, want)) {
                out.push(Step::Blocked(id, Why::ReadOnly));
                if is.is_none() {
                    cut.push(id);
                    dark.insert(id);
                }
                continue;
            }
            // (who's there now goes first; where it goes is seen to when it's its turn, or it's deleted)
            if let Some(&who) = now.get(&key(want))
                && who != id
                && !aside.contains(&who)
            {
                if f.nodes[who].unknown() {
                    if is.is_none() {
                        cut.push(id);
                        dark.insert(id);
                    }
                    continue;
                }
                // (else it would stay there under a name that was only meant for a moment)
                if !self.can_go(side, who, &now, &key) {
                    out.push(Step::Blocked(id, Why::SameName));
                    // (what's put into it where it is now would be news to another service, which brings it on from there)
                    if is.is_none() || self.rules.guest {
                        cut.push(id);
                        dark.insert(id);
                    }
                    continue;
                }
                out.push(Step::Aside(side, who));
                aside.insert(who);
                now.remove(&key(want));
            }
            match is {
                Some(old) => {
                    out.push(Step::Move(side, id, want.clone()));
                    if now.get(&key(&old)) == Some(&id) {
                        now.remove(&key(&old));
                    }
                    aside.remove(&id);
                }
                None if n.dir => out.push(Step::MakeDir(side, id)),
                // (a file comes with its content)
                None => {}
            }
            now.insert(key(want), id);
            at.insert(id, want.clone());
        }
        cut
    }

    /// Whether the one that's in the way gets to where it belongs, or is deleted.
    fn can_go(
        &self,
        side: Side,
        who: Id,
        now: &HashMap<(Id, String), Id>,
        key: &dyn Fn(&Place) -> (Id, String),
    ) -> bool {
        let (mut at, mut seen) = (who, HashSet::new());
        // (round in a circle is fine: one of them steps aside)
        while seen.insert(at) {
            if !self.alive[at] {
                return side == Side::Here || self.rules.delete_there;
            }
            let Some(want) = &self.place[at] else {
                return false;
            };
            if self.stays_away(at) || side == Side::There && !self.allowed_there(at, want) {
                return false;
            }
            match now.get(&key(want)) {
                Some(next) if *next != at => at = *next,
                _ => return true,
            }
        }
        true
    }

    fn allowed_there(&self, id: Id, want: &Place) -> bool {
        let n = &self.f.nodes[id];
        let known = |p: Id| p == ROOT || self.f.nodes[p].there != Seen::Gone;
        let into = !known(want.parent) || self.f.nodes[want.parent].can.add;
        match n.at(Side::There) {
            Some(old) => n.can.rename && (old.parent == want.parent || into),
            None => into,
        }
    }

    fn content(&self, id: Id) -> Option<Step> {
        let n = &self.f.nodes[id];
        if let Some(why) = self.blocked[id] {
            return Some(Step::Blocked(id, why));
        }
        if n.unknown() {
            return None;
        }
        let (here, there) = (n.here != Seen::Gone, n.there != Seen::Gone);
        if n.dir {
            // (both have it and it's new to us, or was made just now)
            let known = n.base.as_ref() == self.place[id].as_ref() && here && there;
            let both = (here || self.rules.down) && (there || self.rules.up);
            return (!known && both).then_some(Step::Same(id));
        }
        let want = self.place[id].as_ref().expect("alive ones have a place");
        let up = |s: Step| {
            if !self.rules.up {
                None
            } else if there && !n.can.write || !there && !self.allowed_there(id, want) {
                Some(Step::Blocked(id, Why::ReadOnly))
            } else {
                Some(s)
            }
        };
        let down = |s: Step| self.rules.down.then_some(s);
        match (here, there) {
            (true, false) => up(Step::Upload(id)),
            (false, true) => down(Step::Download(id)),
            (false, false) => None,
            (true, true) => {
                let new = n.base.is_none();
                match (new || n.changed(Side::Here), new || n.changed(Side::There)) {
                    (true, false) => up(Step::Upload(id)),
                    (false, true) => down(Step::Download(id)),
                    (false, false) => (n.base.as_ref() != Some(want)).then_some(Step::Same(id)),
                    (true, true) => match n.alike {
                        Some(true) => Some(Step::Same(id)),
                        _ if !self.rules.down => Some(Step::Blocked(id, Why::BothChanged)),
                        Some(false) => Some(Step::KeepBoth(id)),
                        None => Some(Step::Compare(id)),
                    },
                }
            }
        }
    }

    /// The topmost of what goes: a folder goes with all that's in it.
    fn deletes(&self, side: Side, out: &mut Vec<Step>) {
        // (not one with something in it that can't leave it for now)
        let mut held = HashSet::new();
        let waits = |s: &Step| match s {
            Step::Blocked(id, _) => Some(*id),
            _ => None,
        };
        let waits: Vec<Id> = out.iter().filter_map(waits).collect();
        let away = (1..self.f.nodes.len()).filter(|id| self.stays_away(*id));
        for id in away.chain(waits) {
            let mut at = id;
            while let Some(up) = self.f.nodes[at].at(side).map(|p| p.parent) {
                if up == ROOT || !held.insert(up) {
                    break;
                }
                at = up;
            }
        }
        for id in 1..self.f.nodes.len() {
            if self.goes(side, id) && !held.contains(&id) {
                let p = self.f.nodes[id].at(side).expect("it's there").parent;
                if p == ROOT || !self.goes(side, p) || held.contains(&p) {
                    out.push(Step::Delete(side, id));
                }
            }
        }
    }

    fn goes(&self, side: Side, id: Id) -> bool {
        !self.alive[id] && self.f.nodes[id].at(side).is_some()
    }
}

/// Whether the plan deletes more than looks right: `limit` things or more, half of all there is, or all that was in
/// the synced folder or in something mounted in it. `lately`: how many went on each side within the hour. `other`: the
/// synced folder isn't the one it was. `agreed`: the person was asked about that one, and said that it's fine.
pub fn too_many(
    f: &Forest,
    plan: &Plan,
    limit: usize,
    lately: [usize; 2],
    other: bool,
    agreed: &dyn Fn(Id) -> bool,
) -> Option<TooMany> {
    for side in [Side::Here, Side::There] {
        let tops: HashSet<Id> = plan
            .steps
            .iter()
            .filter_map(|s| match s {
                Step::Delete(on, id) if *on == side => Some(*id),
                _ => None,
            })
            .collect();
        // (all that's in the folders that go, too)
        let mut goes: Vec<Option<bool>> = vec![None; f.nodes.len()];
        goes[ROOT] = Some(false);
        for id in 1..f.nodes.len() {
            let (mut at, mut way) = (id, Vec::new());
            let is = loop {
                if tops.contains(&at) {
                    break true;
                }
                if let Some(is) = goes[at] {
                    break is;
                }
                way.push(at);
                match f.nodes[at].at(side) {
                    Some(p) => at = p.parent,
                    None => break false,
                }
            };
            for x in way {
                goes[x] = Some(is);
            }
            goes[id] = Some(is);
        }
        let mut new = (1..f.nodes.len()).filter(|id| goes[*id] == Some(true) && !agreed(*id));
        let Some(first) = new.next() else {
            continue;
        };
        let count = new.count() + 1;
        let all = f.nodes.iter().filter(|n| n.base.is_some()).count();
        let (lately, there) = (lately[(side == Side::There) as usize], side == Side::There);
        let (sum, all) = (count + lately, all + lately);
        if other && there {
            return Some(TooMany {
                side,
                count,
                first,
                emptied: Some(ROOT),
            });
        }
        let emptied = emptied(f, side.other()).into_iter().find(|e| {
            // (only when it's why something is deleted)
            tops.iter().any(|t| under(f, side, *t, *e))
        });
        if sum >= limit || sum >= 50 && sum * 2 >= all || emptied.is_some() {
            return Some(TooMany {
                side,
                count,
                first,
                emptied,
            });
        }
    }
    None
}

fn under(f: &Forest, side: Side, id: Id, top: Id) -> bool {
    let mut at = id;
    for _ in 0..=f.nodes.len() {
        if at == top {
            return true;
        }
        match f.nodes[at].at(side) {
            Some(p) if at != ROOT => at = p.parent,
            _ => return false,
        }
    }
    false
}

/// The synced folder, or something mounted in it, that had files and now shows nothing at all on that side.
fn emptied(f: &Forest, side: Side) -> Vec<Id> {
    let mut had: HashMap<Id, usize> = HashMap::new();
    let mut has: HashSet<Id> = HashSet::new();
    for id in 1..f.nodes.len() {
        let n = &f.nodes[id];
        if let Some(b) = &n.base {
            *had.entry(b.parent).or_default() += 1;
        }
        if let Some(p) = n.at(side) {
            has.insert(p.parent);
        }
    }
    let gone = |id: &Id| {
        let n = &f.nodes[*id];
        let there = !matches!(n.seen(side), Seen::Gone | Seen::Unknown);
        let drive = n.other && had.get(id).is_some_and(|n| *n >= 50) || n.drive;
        let drive = drive && side == Side::Here && there;
        (*id == ROOT || n.mount || drive) && had.contains_key(id) && !has.contains(id)
            // (or another drive altogether)
            || n.swapped && side == Side::Here && there && had.contains_key(id)
    };
    (0..f.nodes.len()).filter(gone).collect()
}

#[cfg(test)]
mod nineteenth;
#[cfg(test)]
pub mod tests;
