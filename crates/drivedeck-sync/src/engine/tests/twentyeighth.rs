//! The OneDrive client is the other service in the folder, and it hasn't heard of the newest version yet: what it finds here
//! it doesn't know. So it gives that another name ("-safeBackup-"), and puts the older version that is online there in place
//! (`downloadFileItem` and `applyPotentiallyNewLocalItem` in its sync.d). Nobody wished to go back.
use super::*;

fn put(at: &Path, text: &str, date: u64) {
    fs::write(at, text).unwrap();
    let f = fs::File::options().write(true).open(at).unwrap();
    let date = std::time::UNIX_EPOCH + Duration::from_secs(date);
    f.set_modified(date).unwrap();
}

/// As the client does it: under a name of its own first. (Its date comes last: `its_date_comes_last`.)
fn bring(at: &Path, text: &str, date: u64) {
    let half = PathBuf::from(format!("{}.partial", at.display()));
    put(&half, text, date);
    fs::rename(half, at).unwrap();
}

fn rest(e: &mut Engine) {
    for _ in 0..3 {
        e.dirty = None;
        settle(e);
    }
}

/// Nothing more comes for as long as it waits for that.
fn in_the_end(e: &mut Engine) {
    rest(e);
    let long = std::mem::replace(&mut e.set.patience, Duration::ZERO);
    rest(e);
    e.set.patience = long;
}

/// Version 5 came from Nextcloud: it's here and online, and the other service knows nothing of it.
fn newest(root: &Path, s: &Made0, e: &mut Engine) -> PathBuf {
    e.guest(true);
    e.set.patience = Duration::from_secs(3600);
    let at = root.join("a.txt");
    put(&at, "version 1", 1_700_000_000);
    rest(e);
    {
        let mut on = s.on();
        let id = on.find("a.txt").unwrap();
        on.write(id, b"version 5".to_vec(), 1_700_000_500, true);
    }
    rest(e);
    assert_eq!(fs::read_to_string(&at).unwrap(), "version 5");
    at
}

fn copies(root: &Path) -> Vec<String> {
    let all = local(root).into_iter().filter(|f| is_copy(&f.0));
    let mut all: Vec<_> = all
        .map(|f| String::from_utf8(f.1.unwrap()).unwrap())
        .collect();
    all.sort();
    all
}

fn both_are(root: &Path, s: &Made0, want: &str) {
    assert_eq!(fs::read_to_string(root.join("a.txt")).unwrap(), want);
    assert_eq!(show(s.on().files()), format!("a.txt={want}  x=x"));
}

#[test]
fn an_older_version_from_the_other_service_doesnt_win() {
    with(&["x"], |root, s, e, _| {
        let at = newest(root, s, e);
        fs::rename(&at, root.join("a-pc-safeBackup-0001.txt")).unwrap();
        bring(&at, "version 4", 1_700_000_400);
        in_the_end(e);
        both_are(root, s, "version 5");
        // (nothing is lost)
        assert_eq!(copies(root), ["version 4", "version 5"]);
    });
}

/// The download may take a while, and there's a look at the folder in the middle of it.
#[test]
fn nor_when_it_takes_a_while_to_come() {
    with(&["x"], |root, s, e, _| {
        let at = newest(root, s, e);
        fs::rename(&at, root.join("a-pc-safeBackup-0001.txt")).unwrap();
        rest(e);
        assert_eq!(show(s.on().files()), "a.txt=version 5  x=x");
        bring(&at, "version 4", 1_700_000_400);
        in_the_end(e);
        both_are(root, s, "version 5");
        assert_eq!(copies(root), ["version 4", "version 5"]);
    });
}

/// A newer one that the other service brings is the newest, as before.
#[test]
fn a_newer_version_from_the_other_service_wins() {
    with(&["x"], |root, s, e, _| {
        let at = newest(root, s, e);
        fs::rename(&at, root.join("a-pc-safeBackup-0001.txt")).unwrap();
        bring(&at, "version 6", 1_700_000_600);
        in_the_end(e);
        both_are(root, s, "version 6");
        assert_eq!(copies(root), ["version 5"]);
    });
}

/// The other service may be set to only download, and puts it there again and again: that ends, and nothing piles up.
#[test]
fn it_isnt_put_back_over_and_over() {
    with(&["x"], |root, s, e, _| {
        let at = newest(root, s, e);
        for n in 1..6 {
            if fs::read_to_string(&at).unwrap() == "version 4" {
                break;
            }
            fs::rename(&at, root.join(format!("a-pc-safeBackup-01{n:02}.txt"))).unwrap();
            bring(&at, "version 4", 1_700_000_400);
            in_the_end(e);
        }
        both_are(root, s, "version 4");
        assert_eq!(copies(root), ["version 4", "version 5", "version 5"]);
    });
}

/// Somebody puts an older one in its place, by hand or in the app's list of copies: that's what they want.
#[test]
fn an_older_version_that_somebody_puts_there_stays() {
    for guest in [false, true] {
        with(&["x"], |root, s, e, _| {
            let at = newest(root, s, e);
            e.guest(guest);
            // (kept since some earlier time, with what's there now in it, too)
            put(
                &root.join("a-pc-safeBackup-0001.txt"),
                "version 5",
                1_700_000_500,
            );
            let mine = root.join("a-pc-safeBackup-0002.txt");
            put(&mine, "version 4", 1_700_000_400);
            in_the_end(e);
            fs::rename(&mine, &at).unwrap();
            in_the_end(e);
            both_are(root, s, "version 4");
            assert_eq!(copies(root), ["version 5"]);
        });
    }
}

/// And after the newest was put back, somebody may still want the older one.
#[test]
fn and_it_stays_after_the_newest_was_put_back() {
    with(&["x"], |root, s, e, _| {
        let at = newest(root, s, e);
        fs::rename(&at, root.join("a-pc-safeBackup-0001.txt")).unwrap();
        bring(&at, "version 4", 1_700_000_400);
        in_the_end(e);
        both_are(root, s, "version 5");
        let mine = fs::read_dir(root).unwrap().map(|f| f.unwrap().path());
        let mine = mine
            .filter(|f| fs::read(f).unwrap() == b"version 4")
            .next()
            .unwrap();
        fs::rename(mine, &at).unwrap();
        in_the_end(e);
        both_are(root, s, "version 4");
    });
}

/// Deleted here, after it got the name of a kept copy: nothing comes in its place, and it goes online, too.
#[test]
fn one_that_only_got_the_name_of_a_copy_goes_online() {
    with(&["x"], |root, s, e, _| {
        let at = newest(root, s, e);
        fs::rename(&at, root.join("a-pc-safeBackup-0001.txt")).unwrap();
        in_the_end(e);
        assert_eq!(show(s.on().files()), "x=x");
        assert_eq!(copies(root), ["version 5"]);
    });
}

/// The client reads the whole file once more before it gives it its date: until then it looks as if it were the newest.
#[test]
fn its_date_comes_last() {
    with(&["x"], |root, s, e, _| {
        let at = newest(root, s, e);
        fs::rename(&at, root.join("a-pc-safeBackup-0001.txt")).unwrap();
        fs::write(root.join("a.txt.partial"), "version 4").unwrap();
        fs::rename(root.join("a.txt.partial"), &at).unwrap();
        rest(e);
        assert_eq!(show(s.on().files()), "a.txt=version 5  x=x");
        put(&at, "version 4", 1_700_000_400);
        in_the_end(e);
        both_are(root, s, "version 5");
        assert_eq!(copies(root), ["version 4", "version 5"]);
    });
}

/// It may only come with the client's next round, and DriveDeck may have been started anew since.
#[test]
fn it_waits_for_longer_than_a_round_of_the_client() {
    with(&["x"], |root, s, e, _| {
        let at = newest(root, s, e);
        fs::rename(&at, root.join("a-pc-safeBackup-0001.txt")).unwrap();
        e.set.patience = Duration::from_secs(1);
        rest(e);
        std::thread::sleep(Duration::from_millis(2100));
        e.clash.clear();
        rest(e);
        assert_eq!(show(s.on().files()), "a.txt=version 5  x=x");
        bring(&at, "version 4", 1_700_000_400);
        in_the_end(e);
        both_are(root, s, "version 5");
    });
}
