//! Against a real server with made-up accounts (scripts/nextcloud-server.sh):
//! DDC_NEXTCLOUD="http://127.0.0.1:8034 anna made-up-anna" cargo test -p drivedeck-core --test nextcloud_desk -- --ignored

use drivedeck_core::graph::LinkScope;
use drivedeck_core::nextcloud::{self, Account, Kind, Over};

/// (Written as the app keeps it: nothing else may make one up.)
fn account() -> Account {
    let all = std::env::var("DDC_NEXTCLOUD").expect("DDC_NEXTCLOUD");
    let w: Vec<&str> = all.split_whitespace().collect();
    let home = std::env::temp_dir().join(format!("ddc-desk-{}", std::process::id()));
    let dir = home.join("drivedeck/nextcloud/made-up");
    std::fs::create_dir_all(&dir).unwrap();
    let text = format!(
        r#"{{"server":"{}","login":"{1}","user":"{1}","name":"{1}","password":"{2}"}}"#,
        w[0], w[1], w[2]
    );
    std::fs::write(dir.join("account.json"), text).unwrap();
    // SAFETY: this is the only test here, and it hasn't started anything yet.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &home) };
    let a = nextcloud::accounts().remove(0);
    std::fs::remove_dir_all(&home).unwrap();
    a
}

#[test]
#[ignore = "needs a server"]
fn what_the_app_shows_and_does() {
    let a = account();
    let top = format!("Desk {}", std::process::id());
    a.make_folder(&top).unwrap();
    let (sub, file) = (format!("{top}/Ünder & <over>"), format!("{top}/50% #1.txt"));
    a.make_folder(&sub).unwrap();
    a.put(&file, b"one", Over::Nothing, 1_700_000_000).unwrap();
    a.put(
        &format!("{sub}/budget trip.txt"),
        b"seven b",
        Over::Nothing,
        1_700_000_000,
    )
    .unwrap();

    // folders and room
    let q = a.quota().unwrap();
    assert!(
        q.used > 0 && (q.total == 0 || q.total > q.used),
        "{}",
        q.owner
    );
    let in_top = a.folders(&top).unwrap();
    assert_eq!(in_top.len(), 1);
    assert_eq!(in_top[0].0.name, "Ünder & <over>");
    assert!(!in_top[0].0.has_children);
    assert_eq!(in_top[0].0.size, Some(7));
    assert_eq!(a.folder_size(&top).unwrap(), 10);
    assert_eq!(a.folder_size(&file).unwrap_err().status, 1);
    assert_eq!(a.folder_size("not there").unwrap_err().status, 404);
    let all = a.folders("").unwrap();
    assert!(all.iter().any(|(f, _)| f.name == top && f.has_children));
    assert!(all.iter().any(|(_, k)| *k == Kind::External));

    // search: every word, in any order and any letters
    let hits = a.search("TRIP budget", 20).unwrap();
    let mine = hits.iter().find(|h| h.path.starts_with(&top)).unwrap();
    assert_eq!(mine.name, "budget trip.txt");
    assert_eq!(mine.parent.as_deref(), Some(sub.as_str()));
    assert!(mine.web_url.starts_with(&a.server) && !mine.folder);
    assert!(a.search("100%nothing_like_it", 20).unwrap().is_empty());
    assert!(a.search("  ", 20).unwrap().is_empty());
    assert!(a.search("t", 1).unwrap().len() <= 1);

    // links: one for looking, one for changing, and no second one
    let (look, scope) = a.shared_link(&file, false).unwrap();
    assert_eq!(scope, LinkScope::Anyone);
    assert_eq!(a.shared_link(&file, false).unwrap().0, look);
    let (edit, _) = a.shared_link(&file, true).unwrap();
    assert_ne!(edit, look);
    a.shared_link(&sub, true).unwrap();
    // people
    a.share_with(&top, "ben", false, "have a look").unwrap();
    assert_eq!(
        a.share_with(&top, "nobody-1", false, "")
            .unwrap_err()
            .status,
        404
    );
    let on_file = a.access(&file).unwrap();
    assert_eq!(
        on_file.iter().filter(|x| !x.inherited).count(),
        2,
        "{on_file:?}"
    );
    assert_eq!(on_file.iter().filter(|x| x.can_edit).count(), 1);
    assert!(
        on_file
            .iter()
            .any(|x| x.inherited && x.who == "ben" && !x.can_edit),
        "{on_file:?}"
    );
    for x in on_file.iter().filter(|x| !x.inherited) {
        a.unshare(&x.id).unwrap();
    }
    assert_eq!(a.access(&file).unwrap().len(), 1);

    // versions
    let e = a.one(&file).unwrap();
    a.put(&file, b"three", Over::This(&e.etag), 1_700_000_500)
        .unwrap();
    let vs = a.versions(&file).unwrap();
    assert_eq!(vs.len(), 2, "{vs:?}");
    assert_eq!((vs[0].size, vs[1].size), (5, 3));
    assert_eq!(vs[1].modified, "2023-11-14T22:13:20Z");
    let dest = std::env::temp_dir().join(&top);
    let _ = std::fs::remove_file(&dest);
    a.save_version(&file, &vs[1].id, &dest).unwrap();
    a.save_version(&file, &vs[1].id, &dest).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"one");
    std::fs::remove_file(&dest).unwrap();
    a.save_version(&file, &vs[0].id, &dest).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"three");
    std::fs::remove_file(&dest).unwrap();
    a.restore_version(&a.one(&file).unwrap(), &vs[1].id)
        .unwrap();
    a.save(&file, &dest, &mut |_| true).unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"one");
    std::fs::remove_file(&dest).unwrap();
    let vs = a.versions(&file).unwrap();
    assert_eq!((vs[0].size, vs[1].size), (3, 5), "{vs:?}");
    // the recycle bin keeps things of one name, though they were deleted at once
    let same: Vec<String> = ["x", "y", "z", "w"]
        .iter()
        .map(|d| {
            a.make_folder(&format!("{top}/{d}")).unwrap();
            let p = format!("{top}/{d}/same {top}.txt");
            a.put(&p, d.as_bytes(), Over::Nothing, 1_700_000_000)
                .unwrap();
            p
        })
        .collect();
    std::thread::scope(|s| {
        for p in &same {
            s.spawn(|| a.delete(p, "").unwrap());
        }
    });
    let bin = a.in_bin().unwrap();
    for p in &same {
        assert!(bin.iter().any(|b| b.from.trim_matches('/') == p), "{p}");
    }
    a.delete(&top, "").unwrap();
}
