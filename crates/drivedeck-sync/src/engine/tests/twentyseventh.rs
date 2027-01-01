//! One computer with two services in one folder, and somebody who does the same thing over and over: that's their wish, and
//! not two services that chase each other.
use super::*;

/// The other service does nothing at all here. `act` is what somebody does the n-th time, `want` how it is then.
fn over_and_over(act: impl Fn(&Path, usize), want: impl Fn(usize) -> &'static str) {
    with(&["other"], |root, s, e, said| {
        e.guest(true);
        for n in 0..9 {
            act(root, n);
            for _ in 0..3 {
                e.waits.all_now();
                e.dirty = None;
                e.pass(false, false).unwrap();
            }
            for (side, files) in [("here", local(root)), ("online", s.on().files())] {
                let is = show(files.into_iter().filter(|f| f.0 != "other").collect());
                assert_eq!(is, want(n), "{side}, time {n}: {:?}", said.lock().unwrap());
            }
        }
    });
}

#[test]
fn switched_off_and_on_by_its_name() {
    over_and_over(
        |root, n| {
            let (on, off) = (root.join("mod.jar"), root.join("mod.jar.disabled"));
            match n {
                0 => fs::write(on, "mod").unwrap(),
                n if n % 2 == 1 => fs::rename(on, off).unwrap(),
                _ => fs::rename(off, on).unwrap(),
            }
        },
        |n| ["mod.jar=mod", "mod.jar.disabled=mod"][n % 2],
    );
}

/// Each with its own date, as a file manager copies them.
#[test]
fn two_versions_in_turn() {
    over_and_over(
        |root, n| {
            fs::write(root.join("f"), ["old", "newer"][n % 2]).unwrap();
            let f = fs::File::options().write(true).open(root.join("f"));
            let date = Duration::from_secs([1_600_000_000, 1_700_000_000][n % 2]);
            f.unwrap()
                .set_modified(std::time::UNIX_EPOCH + date)
                .unwrap();
        },
        |n| ["f=old", "f=newer"][n % 2],
    );
}

#[test]
fn deleted_and_taken_back() {
    over_and_over(
        |root, n| match n % 2 {
            0 => fs::write(root.join("f"), "text").unwrap(),
            _ => fs::remove_file(root.join("f")).unwrap(),
        },
        |n| ["f=text", ""][n % 2],
    );
}
