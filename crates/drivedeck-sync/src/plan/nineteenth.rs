//! What the nineteenth round of reading tried.
use super::*;

/// A folder "notes" was moved away here (nobody knows yet where to), and a file "Notes" was put where it was, on a drive that
/// takes both for one name. Nothing is wrong with that name: it only has to wait for the folder.
#[test]
fn what_takes_the_place_of_one_that_was_moved_waits_in_other_letters_too() {
    let at = |name: &str| Place {
        parent: ROOT,
        name: name.into(),
    };
    for (name, one_case) in [("notes", false), ("Notes", true)] {
        for unknown in [Side::Here, Side::There] {
            let mut f = Forest::new();
            let top = f.nodes[0].clone();
            f.nodes.push(Node {
                base: Some(at("notes")),
                here: Seen::Gone,
                ..top.clone()
            });
            *f.nodes[1].seen_mut(unknown) = Seen::Unknown;
            f.nodes.push(Node {
                dir: false,
                here: Seen::At {
                    place: at(name),
                    changed: true,
                },
                there: Seen::Gone,
                ..top
            });
            let rules = Rules {
                one_case,
                ..Rules::default()
            };
            let p = plan(&f, rules);
            let moved = p.steps.iter().any(|s| matches!(s, Step::Move(..)));
            assert!(!moved, "{name}, unknown {unknown:?}: {:?}", p.steps);
        }
    }
}
