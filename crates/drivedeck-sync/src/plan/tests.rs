use super::*;

/// A small made-up chance machine: the same number gives the same story again.
pub struct Dice(pub u64);
impl Dice {
    pub fn roll(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % below.max(1)
    }
}

type Item = (Place, Option<u32>);
/// One side: what's where, and the files' content (None: a folder).
type Tree = HashMap<Id, Item>;

fn within(t: &Tree, id: Id, top: Id) -> bool {
    let mut at = id;
    while at != ROOT {
        if at == top {
            return true;
        }
        at = t[&at].0.parent;
    }
    top == ROOT
}

fn free(t: &Tree, p: &Place) -> bool {
    t.values().all(|(q, _)| q != p)
}

struct Story {
    dice: Dice,
    next: Id,
    fresh: u32,
}

impl Story {
    fn name(&mut self) -> String {
        ["a", "b", "c", "d.txt", "e.txt"][self.dice.roll(5)].to_string()
    }
    fn folder(&mut self, t: &Tree) -> Id {
        let mut all: Vec<Id> = t
            .iter()
            .filter(|(_, i)| i.1.is_none())
            .map(|(i, _)| *i)
            .collect();
        all.sort();
        all.push(ROOT);
        all[self.dice.roll(all.len())]
    }
    fn edit(&mut self, t: &mut Tree) {
        let mut ids: Vec<Id> = t.keys().copied().collect();
        ids.sort();
        let what = self.dice.roll(10);
        if ids.is_empty() || what < 4 {
            let p = Place {
                parent: self.folder(t),
                name: self.name(),
            };
            if free(t, &p) {
                self.fresh += 1;
                let c = what.is_multiple_of(2).then_some(self.fresh);
                t.insert(self.next, (p, c));
                self.next += 1;
            }
            return;
        }
        let id = ids[self.dice.roll(ids.len())];
        match what {
            4 | 5 => {
                let gone: Vec<Id> = ids.iter().copied().filter(|x| within(t, *x, id)).collect();
                gone.iter().for_each(|x| drop(t.remove(x)));
            }
            6..=8 => {
                let p = Place {
                    parent: self.folder(t),
                    name: self.name(),
                };
                if free(t, &p) && !within(t, p.parent, id) {
                    t.get_mut(&id).unwrap().0 = p;
                }
            }
            _ => {
                self.fresh += 1;
                if let Some(c) = &mut t.get_mut(&id).unwrap().1 {
                    *c = self.fresh;
                }
            }
        }
    }
}

/// As the real thing sees it: new things of the same kind at the same place are one node.
fn forest(
    base: &Tree,
    here: &Tree,
    there: &Tree,
    dice: Option<&mut Dice>,
) -> (Forest, Vec<[Option<Id>; 2]>) {
    let mut f = Forest::new();
    let mut who: Vec<[Option<Id>; 2]> = vec![[Some(ROOT), Some(ROOT)]];
    let mut of: [HashMap<Id, Id>; 2] =
        [HashMap::from([(ROOT, ROOT)]), HashMap::from([(ROOT, ROOT)])];
    let mut olds: Vec<Id> = base.keys().copied().collect();
    olds.sort();
    let node = |dir: bool| Node {
        dir,
        here: Seen::Gone,
        there: Seen::Gone,
        ..Forest::new().nodes[0].clone()
    };
    for id in &olds {
        of[0].insert(*id, f.nodes.len());
        of[1].insert(*id, f.nodes.len());
        who.push([Some(*id), Some(*id)]);
        f.nodes.push(node(base[id].1.is_none()));
    }
    // the new ones, from the top down
    for (s, t) in [here, there].into_iter().enumerate() {
        let mut news: Vec<Id> = t
            .keys()
            .copied()
            .filter(|i| !base.contains_key(i))
            .collect();
        news.sort();
        while !news.is_empty() {
            let n = news
                .iter()
                .position(|i| of[s].contains_key(&t[i].0.parent))
                .unwrap();
            let id = news.remove(n);
            let dir = t[&id].1.is_none();
            let p = Place {
                parent: of[s][&t[&id].0.parent],
                name: t[&id].0.name.clone(),
            };
            let same = (s == 1)
                .then(|| {
                    (1..f.nodes.len()).find(|x| {
                        f.nodes[*x].dir == dir
                            && f.nodes[*x].base.is_none()
                            && who[*x][1].is_none()
                            && f.nodes[*x].at(Side::Here) == Some(&p)
                    })
                })
                .flatten();
            let at = same.unwrap_or(f.nodes.len());
            if same.is_none() {
                f.nodes.push(node(dir));
                who.push([None, None]);
            }
            let seen = Seen::At {
                place: p,
                changed: !dir,
            };
            match s {
                0 => f.nodes[at].here = seen,
                _ => f.nodes[at].there = seen,
            }
            who[at][s] = Some(id);
            of[s].insert(id, at);
        }
    }
    for id in &olds {
        let at = of[0][id];
        let b = Place {
            parent: of[0][&base[id].0.parent],
            name: base[id].0.name.clone(),
        };
        for (s, t) in [here, there].into_iter().enumerate() {
            let seen = match t.get(id) {
                None => Seen::Gone,
                Some(i) => {
                    let place = Place {
                        parent: of[s][&i.0.parent],
                        name: i.0.name.clone(),
                    };
                    match (place == b, i.1 != base[id].1) {
                        (true, false) => Seen::Same,
                        (_, changed) => Seen::At { place, changed },
                    }
                }
            };
            match s {
                0 => f.nodes[at].here = seen,
                _ => f.nodes[at].there = seen,
            }
        }
        f.nodes[at].base = Some(b);
    }
    let mut roll = dice.map(|d| move || d.roll(3));
    for (at, who) in who.iter().enumerate().skip(1) {
        if let (Some(a), Some(b)) = (
            who[0].and_then(|i| here.get(&i)),
            who[1].and_then(|i| there.get(&i)),
        ) {
            let told = roll.as_mut().is_none_or(|r| r() != 0);
            f.nodes[at].alike = told.then_some(a.1 == b.1);
        }
    }
    (f, who)
}

/// Does what the plan says to the two trees, now by node, and checks that each step can be done.
struct Doing {
    side: [Tree; 2],
    copies: Vec<u32>,
    trash: Vec<u32>,
}

impl Doing {
    fn new(f: &Forest, who: &[[Option<Id>; 2]], here: &Tree, there: &Tree) -> Self {
        let get = |s: usize, side: Side, t: &Tree| {
            (1..f.nodes.len())
                .filter_map(|id| {
                    Some((id, (f.nodes[id].at(side)?.clone(), t.get(&who[id][s]?)?.1)))
                })
                .collect()
        };
        Doing {
            side: [get(0, Side::Here, here), get(1, Side::There, there)],
            copies: vec![],
            trash: vec![],
        }
    }
    fn put(&mut self, s: usize, id: Id, p: Place, c: Option<u32>) {
        assert!(
            p.parent == ROOT || self.side[s].get(&p.parent).is_some_and(|x| x.1.is_none()),
            "no folder for {id}"
        );
        let taken = self.side[s].iter().find(|(x, i)| **x != id && i.0 == p);
        assert!(taken.is_none(), "{id} would land on {taken:?}");
        assert!(
            !within(&self.side[s], p.parent, id) || p.parent == ROOT,
            "a ring"
        );
        self.side[s].insert(id, (p, c));
    }
    fn run(&mut self, f: &Forest, plan: &Plan) {
        for step in &plan.steps {
            let n = |s: &Side| *s as usize;
            match step {
                Step::MakeDir(s, id) => {
                    assert!(!self.side[n(s)].contains_key(id));
                    self.put(n(s), *id, plan.place[*id].clone().unwrap(), None)
                }
                Step::Move(s, id, p) => {
                    let c = self.side[n(s)][id].1;
                    self.put(n(s), *id, p.clone(), c)
                }
                Step::Aside(s, id) => {
                    let (p, c) = self.side[n(s)][id].clone();
                    self.put(
                        n(s),
                        *id,
                        Place {
                            name: format!("~{id}"),
                            ..p
                        },
                        c,
                    )
                }
                Step::Upload(id) => {
                    let c = self.side[0][id].1;
                    // (what it goes over is known)
                    assert!(!self.side[1].contains_key(id) || !f.nodes[*id].changed(Side::There));
                    self.put(1, *id, plan.place[*id].clone().unwrap(), c);
                }
                Step::Download(id) => {
                    let c = self.side[1][id].1;
                    assert!(!self.side[0].contains_key(id) || !f.nodes[*id].changed(Side::Here));
                    self.put(0, *id, plan.place[*id].clone().unwrap(), c);
                }
                Step::Compare(id) | Step::KeepBoth(id) => {
                    let (a, b) = (self.side[0][id].1, self.side[1][id].1);
                    if a != b {
                        self.copies.push(a.unwrap());
                        self.side[0].get_mut(id).unwrap().1 = b;
                    } else {
                        assert!(matches!(step, Step::Compare(_)));
                    }
                }
                Step::Same(id) => assert_eq!(self.side[0][id], self.side[1][id]),
                Step::Delete(s, id) => {
                    let gone: Vec<Id> = self.side[n(s)]
                        .keys()
                        .copied()
                        .filter(|x| within(&self.side[n(s)], *x, *id))
                        .collect();
                    for x in gone {
                        // never anything new, changed, or wanted
                        let m = &f.nodes[x];
                        assert!(
                            plan.place[x].is_none() && m.base.is_some() && !m.changed(*s),
                            "{x} must not go"
                        );
                        self.trash.extend(self.side[n(s)].remove(&x).unwrap().1);
                    }
                }
                Step::Forget(id) => assert!(self.side.iter().all(|t| !t.contains_key(id))),
                Step::Blocked(..) => panic!("nothing's in the way"),
            }
        }
    }
}

fn contents(t: &Tree) -> HashSet<u32> {
    t.values().filter_map(|i| i.1).collect()
}

#[test]
fn any_two_stories_end_as_one_and_nothing_is_lost() {
    for seed in 1..60_000u64 {
        let mut s = Story {
            dice: Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
            next: 1,
            fresh: 0,
        };
        let mut base = Tree::new();
        for _ in 0..s.dice.roll(12) {
            s.edit(&mut base);
        }
        let (mut here, mut there) = (base.clone(), base.clone());
        for _ in 0..s.dice.roll(7) {
            s.edit(&mut here);
        }
        for _ in 0..s.dice.roll(7) {
            s.edit(&mut there);
        }
        let (f, who) = forest(&base, &here, &there, Some(&mut s.dice));
        let p = plan(&f, Rules::default());
        let mut d = Doing::new(&f, &who, &here, &there);
        d.run(&f, &p);
        assert_eq!(d.side[0], d.side[1], "seed {seed}: {f:#?} {p:#?}");
        // everything new on either side is still somewhere in sight
        let mut left = contents(&d.side[0]);
        left.extend(&d.copies);
        let old = contents(&base);
        for t in [&here, &there] {
            for c in contents(t).difference(&old) {
                assert!(left.contains(c), "seed {seed}: {c} is lost");
            }
        }
        // and there's nothing left to do
        let (f, _) = forest(&d.side[0], &d.side[0], &d.side[1], None);
        assert_eq!(plan(&f, Rules::default()).steps, vec![], "seed {seed}");
    }
}

fn node(dir: bool, base: Option<(Id, &str)>, here: Seen, there: Seen) -> Node {
    let base = base.map(|(parent, name)| Place {
        parent,
        name: name.into(),
    });
    Node {
        dir,
        base,
        here,
        there,
        ..Forest::new().nodes[0].clone()
    }
}

fn with(nodes: Vec<Node>) -> Forest {
    let mut f = Forest::new();
    f.nodes.extend(nodes);
    f
}

#[test]
fn what_couldnt_be_looked_at_is_left_alone() {
    let f = with(vec![
        node(true, Some((0, "d")), Seen::Gone, Seen::Same),
        node(false, Some((1, "f")), Seen::Gone, Seen::Unknown),
        node(false, Some((1, "g")), Seen::Gone, Seen::Same),
    ]);
    let p = plan(&f, Rules::default());
    assert_eq!(
        p.steps,
        [
            Step::MakeDir(Side::Here, 1),
            Step::Same(1),
            Step::Delete(Side::There, 3)
        ]
    );
}

#[test]
fn a_shared_folder_thats_gone_here_isnt_emptied_for_the_others() {
    let mut f = with(vec![
        node(true, Some((0, "Team")), Seen::Gone, Seen::Same),
        node(true, Some((1, "d")), Seen::Gone, Seen::Same),
        node(false, Some((2, "f")), Seen::Gone, Seen::Same),
    ]);
    f.nodes[1].mount = true;
    let p = plan(&f, Rules::default());
    assert!(
        !p.steps.iter().any(|s| matches!(s, Step::Delete(..))),
        "{p:?}"
    );
    // a single file in it can be deleted as ever
    f.nodes[1].here = Seen::Same;
    f.nodes[2].here = Seen::Same;
    assert_eq!(
        plan(&f, Rules::default()).steps,
        [Step::Delete(Side::There, 3)]
    );
}

#[test]
fn a_folder_with_left_out_things_online_stays_there() {
    let mut f = with(vec![
        node(true, Some((0, "d")), Seen::Gone, Seen::Same),
        node(false, Some((1, "f")), Seen::Gone, Seen::Same),
    ]);
    f.nodes[1].extra = true;
    let p = plan(&f, Rules::default());
    assert_eq!(
        p.steps,
        [
            Step::MakeDir(Side::Here, 1),
            Step::Same(1),
            Step::Delete(Side::There, 2)
        ]
    );
}

#[test]
fn read_only_things_come_back_and_changes_to_them_stay_here() {
    let mut f = with(vec![
        node(false, Some((0, "a")), Seen::Gone, Seen::Same),
        node(
            false,
            Some((0, "b")),
            Seen::At {
                place: Place {
                    parent: 0,
                    name: "b".into(),
                },
                changed: true,
            },
            Seen::Same,
        ),
        node(
            false,
            Some((0, "c")),
            Seen::At {
                place: Place {
                    parent: 0,
                    name: "x".into(),
                },
                changed: false,
            },
            Seen::Same,
        ),
    ]);
    for n in &mut f.nodes {
        n.can = Can {
            delete: false,
            rename: false,
            write: false,
            add: false,
        };
    }
    let p = plan(&f, Rules::default());
    let back = Place {
        parent: 0,
        name: "c".into(),
    };
    assert_eq!(
        p.steps,
        [
            Step::Move(Side::Here, 3, back),
            Step::Download(1),
            Step::Blocked(2, Why::ReadOnly)
        ]
    );
}

#[test]
fn an_empty_place_or_a_heap_of_deletes_stops_it() {
    let mut nodes = vec![node(true, Some((0, "Outside")), Seen::Same, Seen::Same)];
    nodes[0].mount = true;
    for n in 0..5 {
        nodes.push(node(
            false,
            Some((1, &format!("f{n}"))),
            Seen::Same,
            Seen::Gone,
        ));
    }
    nodes.push(node(false, Some((0, "own")), Seen::Same, Seen::Same));
    let mut f = with(nodes);
    let p = plan(&f, Rules::default());
    let t = too_many(&f, &p, 1000, [0, 0], false, &|_| false).unwrap();
    assert_eq!((t.side, t.count, t.emptied), (Side::Here, 5, Some(1)));
    // one of them is still there: somebody cleaned up
    f.nodes[2].there = Seen::Same;
    let p = plan(&f, Rules::default());
    assert_eq!(too_many(&f, &p, 1000, [0, 0], false, &|_| false), None);
    assert_eq!(
        too_many(&f, &p, 4, [0, 0], false, &|_| false)
            .unwrap()
            .count,
        4
    );
    // the whole folder is empty here
    let mut f = with(vec![node(false, Some((0, "a")), Seen::Gone, Seen::Same)]);
    let p = plan(&f, Rules::default());
    assert_eq!(
        too_many(&f, &p, 1000, [0, 0], false, &|_| false)
            .unwrap()
            .emptied,
        Some(ROOT)
    );
    f.nodes[0].mount = false;
    // half of everything
    let f = with(
        (0..120)
            .map(|n| {
                node(
                    false,
                    Some((0, &format!("{n}"))),
                    if n < 70 { Seen::Gone } else { Seen::Same },
                    Seen::Same,
                )
            })
            .collect(),
    );
    let p = plan(&f, Rules::default());
    assert_eq!(
        too_many(&f, &p, 1000, [0, 0], false, &|_| false)
            .unwrap()
            .count,
        70
    );
}

#[test]
fn one_way_only_goes_one_way() {
    let changed = |name: &str| Seen::At {
        place: Place {
            parent: 0,
            name: name.into(),
        },
        changed: true,
    };
    let f = with(vec![
        node(false, Some((0, "a")), changed("a"), Seen::Same),
        node(false, Some((0, "b")), Seen::Same, changed("b")),
        node(false, Some((0, "c")), Seen::Gone, Seen::Same),
        node(false, Some((0, "d")), Seen::Same, Seen::Gone),
        node(false, None, changed("new"), Seen::Gone),
    ]);
    let up = Rules {
        down: false,
        ..Rules::default()
    };
    assert_eq!(
        plan(&f, up).steps,
        [
            Step::Upload(1),
            Step::Upload(5),
            Step::Delete(Side::There, 3)
        ]
    );
    let keep = Rules {
        delete_there: false,
        ..up
    };
    assert_eq!(plan(&f, keep).steps, [Step::Upload(1), Step::Upload(5)]);
    let down = Rules {
        up: false,
        ..Rules::default()
    };
    assert_eq!(
        plan(&f, down).steps,
        [Step::Download(2), Step::Delete(Side::Here, 4)]
    );
}

#[test]
fn names_that_are_one_on_this_drive() {
    let new = |name: &str| Seen::At {
        place: Place {
            parent: 0,
            name: name.into(),
        },
        changed: true,
    };
    let f = with(vec![
        node(false, None, Seen::Gone, new("Read me")),
        node(false, None, Seen::Gone, new("READ ME")),
    ]);
    let one = Rules {
        one_case: true,
        ..Rules::default()
    };
    assert_eq!(
        plan(&f, one).steps,
        [Step::Download(1), Step::Blocked(2, Why::SameName)]
    );
    assert_eq!(
        plan(&f, Rules::default()).steps,
        [Step::Download(1), Step::Download(2)]
    );
}
