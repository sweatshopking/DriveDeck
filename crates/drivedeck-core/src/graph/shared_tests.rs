//! Files inside a folder someone shared, against a made-up OneDrive: what's asked, and of which item.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::*;
use crate::cloud::tests::{answer, server};

const DRIVE: &str = "/me/drive/root:";
const THEIRS: &str = "/drives/them/items/T%211";
const FILE: &str = "Docs/Team/Plans/Report.docx";
const MINE: &str = "Docs/Report.docx";
const GONE: &str = "This file was replaced or deleted. Close this window and open it again.";

/// A made-up OneDrive: the items by address, answers other than the usual ones, and everything it was asked.
#[derive(Clone, Default)]
struct Made {
    items: Arc<Mutex<HashMap<String, Value>>>,
    refusals: Arc<Mutex<HashMap<String, u16>>>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Made {
    /// My own "Report.docx" at the top and in Docs, and in Docs the shortcut "Team" to someone's folder, which has
    /// "Report.docx" at its top and in Plans.
    fn new() -> (Made, Token) {
        let made = Made::default();
        for (path, id) in [
            ("/Report.docx", "MINE-TOP"),
            ("/Docs", "DOCS"),
            ("/Docs/Report.docx", "MINE-DOCS"),
        ] {
            made.mine(path, id);
        }
        made.shortcut("/Docs/Team", "T!1");
        made.put(THEIRS, serde_json::json!({"id": "T!1"}));
        made.shared("Report.docx", "R!1");
        made.shared("Plans/Report.docx", "R!2");
        let there = made.clone();
        let t = server(move |line, _| (there.reply(line), false));
        (made, t)
    }

    fn put(&self, address: &str, item: Value) {
        self.items.lock().unwrap().insert(address.into(), item);
    }

    /// A file or folder of my own: found by its path and by its ID.
    fn mine(&self, path: &str, id: &str) {
        let item = serde_json::json!({"id": id});
        self.put(&format!("{DRIVE}{path}"), item.clone());
        self.put(&format!("/me/drive/items/{id}"), item);
    }

    fn remove(&self, address: &str) {
        self.items.lock().unwrap().remove(address).unwrap();
    }

    fn shortcut(&self, path: &str, to: &str) {
        let about = serde_json::json!({"id": "SHORTCUT", "remoteItem": {
            "id": to, "folder": {}, "parentReference": {"driveId": "them"}}});
        self.put(&format!("{DRIVE}{path}"), about);
    }

    /// A file in the shared folder: found by its path there and by its ID.
    fn shared(&self, path: &str, id: &str) {
        let item = serde_json::json!({"id": id});
        self.put(&format!("{THEIRS}:/{path}"), item.clone());
        self.put(&format!("/drives/them/items/{}", enc(id)), item);
    }

    /// Answers with `status` whenever a request contains this.
    fn refuse(&self, part: &str, status: u16) {
        self.refusals.lock().unwrap().insert(part.into(), status);
    }

    /// What was asked since last time.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }

    fn reply(&self, line: &str) -> String {
        let line = line.trim_end_matches(" HTTP/1.1").replacen("/v1.0", "", 1);
        self.asked.lock().unwrap().push(line.clone());
        let refused = self.refusals.lock().unwrap();
        if let Some((_, status)) = refused.iter().find(|(part, _)| line.contains(*part)) {
            return answer(&format!("{status} No"), "{}");
        }
        let (method, target) = line.split_once(' ').unwrap();
        let path = target.split('?').next().unwrap();
        // (what's done with the item comes after its address)
        let at = [
            "/versions",
            "/permissions",
            "/invite",
            "/createLink",
            "/children",
        ]
        .iter()
        .find_map(|what| path.rfind(what))
        .unwrap_or(path.len());
        let (address, what) = path.split_at(at);
        let items = self.items.lock().unwrap();
        let Some(item) = items.get(address.trim_end_matches(':')) else {
            return answer("404 Not Found", r#"{"error": {"code": "itemNotFound"}}"#);
        };
        let id = item["id"].as_str().unwrap();
        let body = match what {
            "" => {
                let mut v = item.clone();
                v["webUrl"] = format!("https://made.up/{id}").into();
                v
            }
            "/versions" => serde_json::json!({"value": [
                {"id": "2.0", "lastModifiedDateTime": "2026-12-02T00:00:00Z"},
                {"id": "1.0", "lastModifiedDateTime": "2026-12-01T00:00:00Z"}]}),
            "/permissions" if method == "GET" => serde_json::json!({"value": [
                {"id": "p1", "roles": ["read"], "grantedToV2": {"user": {"displayName": "Ann"}}}]}),
            "/createLink" => serde_json::json!({"link": {
                "webUrl": format!("https://made.up/link/{id}"), "scope": "organization"}}),
            // (a shortcut has nothing in it itself)
            "/children" if item["remoteItem"].is_object() => {
                return answer("404 Not Found", r#"{"error": {"code": "itemNotFound"}}"#);
            }
            "/children" => serde_json::json!({"value": [
                {"name": format!("In {id}"), "folder": {"childCount": 1}}]}),
            "/versions/1.0/content" => serde_json::json!(format!("old {id}")),
            _ => serde_json::json!({}),
        };
        answer("200 OK", &body.to_string())
    }
}

type Act = fn(&Token, &str) -> Result<(), String>;

/// What finds an item by its path and is done at once.
const AT_ONCE: [(Act, &str, &str); 2] = [
    (
        |t, rel| item_web_url(t, None, rel).map(drop),
        "GET",
        "?$select=webUrl",
    ),
    (
        |t, rel| create_link(t, None, rel, "business", false).map(drop),
        "POST",
        "/createLink",
    ),
];

/// Those two, and what a window does as it opens.
fn by_path() -> [Act; 3] {
    [AT_ONCE[0].0, AT_ONCE[1].0, |t, rel| {
        find(t, None, rel).map(drop)
    }]
}

fn not_found() -> String {
    request_problem(404)
}

fn send(t: &Token, item: &Place) -> Result<(), String> {
    invite(t, item, &["a@example.com".into()], false, "")
}

/// Everything a window does with the item it opened with: what each says, and all that was asked.
fn in_a_window(made: &Made, t: &Token, item: &Place) -> (Vec<Result<(), String>>, Vec<String>) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dest = std::env::temp_dir().join(format!("drivedeck-version-{}-{n}", std::process::id()));
    made.asked();
    let said = vec![
        versions(t, item).map(drop),
        download_version(t, item, "1.0", &dest),
        restore_version(t, item, "1.0"),
        access(t, item).map(drop),
        remove_access(t, item, "p1"),
        send(t, item),
    ];
    let _ = std::fs::remove_file(&dest);
    (said, made.asked())
}

/// What those ask when it all goes to the item at this address.
fn all_at(address: &str) -> Vec<String> {
    vec![
        format!("GET {address}/versions?$select=id,lastModifiedDateTime,size,lastModifiedBy"),
        format!("GET {address}/versions/1.0/content"),
        format!("POST {address}/versions/1.0/restoreVersion"),
        format!("GET {address}/permissions"),
        format!("DELETE {address}/permissions/p1"),
        format!("POST {address}/invite"),
    ]
}

#[test]
fn an_ordinary_file_is_asked_for_once_and_as_before() {
    let (made, t) = Made::new();
    for (act, method, what) in AT_ONCE {
        act(&t, MINE).unwrap();
        assert_eq!(made.asked(), [format!("{method} {DRIVE}/{MINE}:{what}")]);
    }
}

#[test]
fn a_window_asks_once_which_file_it_is_and_keeps_to_it() {
    let (made, t) = Made::new();
    let file = find(&t, None, MINE).unwrap();
    assert_eq!(
        made.asked(),
        [format!("GET {DRIVE}/{MINE}:?$select=id,remoteItem")]
    );
    // (my own isn't "shared", whatever the reply has about other drives)
    assert!(!file.shared);
    let (said, asked) = in_a_window(&made, &t, &file);
    assert!(said.iter().all(Result::is_ok));
    assert_eq!(asked, all_at("/me/drive/items/MINE-DOCS"));

    let itself = serde_json::json!({"id": "MINE-DOCS", "remoteItem": {
        "id": "MINE-DOCS", "parentReference": {"driveId": "me"}}});
    made.put(&format!("{DRIVE}/{MINE}"), itself);
    assert_eq!(find(&t, None, MINE).unwrap(), file);
}

#[test]
fn a_file_in_a_shared_folder_is_found_in_its_owners_drive() {
    let (made, t) = Made::new();
    let way = [
        format!("GET {DRIVE}/Docs?$select=id,remoteItem"),
        format!("GET {DRIVE}/Docs/Team?$select=id,remoteItem"),
        format!("GET {THEIRS}:/Plans/Report.docx:?$select=id,remoteItem"),
    ];
    for (act, method, what) in AT_ONCE {
        act(&t, FILE).unwrap();
        let asked = made.asked();
        assert_eq!(asked[0], format!("{method} {DRIVE}/{FILE}:{what}"));
        assert_eq!(asked[1..4], way);
        assert_eq!(
            asked[4..],
            [format!("{method} /drives/them/items/R%212{what}")]
        );
    }
    // (each answer is that file's, not one of the same name elsewhere)
    assert_eq!(item_web_url(&t, None, FILE).unwrap(), "https://made.up/R!2");
    let top = item_web_url(&t, None, "Docs/Team/Report.docx").unwrap();
    assert_eq!(top, "https://made.up/R!1");
    let link = create_link(&t, None, FILE, "business", false).unwrap();
    assert_eq!(link.0, "https://made.up/link/R!2");

    made.asked();
    let file = find(&t, None, FILE).unwrap();
    assert_eq!(made.asked()[1..], way);
    assert!(file.shared);
    let (said, asked) = in_a_window(&made, &t, &file);
    assert!(said.iter().all(Result::is_ok));
    assert_eq!(asked, all_at("/drives/them/items/R%212"));
}

#[test]
fn a_shared_folders_shortcut_stands_for_the_folder() {
    let (made, t) = Made::new();
    let folder = find(&t, None, "Docs/Team").unwrap();
    assert_eq!(
        made.asked(),
        [format!("GET {DRIVE}/Docs/Team:?$select=id,remoteItem")]
    );
    assert!(folder.shared);
    assert_eq!(in_a_window(&made, &t, &folder).1, all_at(THEIRS));
    // one that doesn't say where it points is no folder to act on
    for remote in [
        serde_json::json!({}),
        serde_json::json!({"id": "T!1"}),
        serde_json::json!({"parentReference": {"driveId": "them"}}),
    ] {
        let half = serde_json::json!({"id": "SHORTCUT", "remoteItem": remote});
        made.put(&format!("{DRIVE}/Docs/Team"), half);
        assert!(find(&t, None, "Docs/Team").is_err(), "{remote}");
    }
}

#[test]
fn a_file_replaced_after_the_window_opened_isnt_touched() {
    let (made, t) = Made::new();
    type Replace = fn(&Made);
    let replacements: [(&str, &str, Replace); 4] = [
        (MINE, "/me/drive/items/MINE-DOCS", |m| {
            m.mine("/Docs/Report.docx", "OTHER")
        }),
        (FILE, "/drives/them/items/R%212", |m| {
            m.shared("Plans/Report.docx", "OTHER")
        }),
        // (the shortcut goes to another folder, or I get a file of my own there)
        ("Docs/Team/Report.docx", "/drives/them/items/R%211", |m| {
            m.shortcut("/Docs/Team", "ELSEWHERE")
        }),
        ("Report.docx", "/me/drive/items/MINE-TOP", |m| {
            m.shortcut("/Report.docx", "ELSEWHERE")
        }),
    ];
    for (rel, address, replace) in replacements {
        let file = find(&t, None, rel).unwrap();
        replace(&made);
        // moved or renamed: it's still that one
        let (said, asked) = in_a_window(&made, &t, &file);
        assert!(said.iter().all(Result::is_ok), "{rel}");
        assert_eq!(asked, all_at(address));
        // deleted: nothing else is touched, looked for, or listed, however often it's tried
        made.remove(address);
        for _ in 0..2 {
            let (said, asked) = in_a_window(&made, &t, &file);
            assert_eq!(asked, all_at(address));
            for (n, r) in said.into_iter().enumerate() {
                // (a shared file's history has words of its own)
                if n > 0 || !file.shared {
                    assert_eq!(r, Err(GONE.into()), "{rel} {n}");
                } else {
                    assert!(r.is_err());
                }
            }
        }
    }
}

#[test]
fn a_list_read_again_is_of_the_same_file() {
    let (made, t) = Made::new();
    for (rel, address) in [
        (MINE, "/me/drive/items/MINE-DOCS"),
        (FILE, "/drives/them/items/R%212"),
    ] {
        // the file is found but its first list isn't read: it's known all the same
        made.refuse(&format!("{address}/versions"), 503);
        let (file, list) = listed(&t, None, rel, None, versions).unwrap();
        assert_eq!(list.unwrap_err(), request_problem(503));
        made.refusals.lock().unwrap().clear();
        if file.shared {
            made.shared("Plans/Report.docx", "OTHER");
        } else {
            made.mine("/Docs/Report.docx", "OTHER");
        }
        made.asked();
        let (again, list) = listed(&t, None, rel, Some(file.clone()), versions).unwrap();
        assert!(again == file && list.is_ok());
        assert_eq!(made.asked(), all_at(address)[..1]);
    }
    // when the file isn't found, no list is asked for
    made.refuse(DRIVE, 503);
    assert!(listed(&t, None, MINE, None, versions).is_err());
    assert_eq!(made.asked().len(), 1);
}

#[test]
fn only_not_found_leads_to_a_second_look() {
    let (made, t) = Made::new();
    for status in [400, 401, 403, 409, 423, 429, 500, 503, 507] {
        made.refuse(&format!("{DRIVE}/{FILE}"), status);
        for act in by_path() {
            assert_eq!(act(&t, FILE), Err(request_problem(status)));
            assert_eq!(made.asked().len(), 1, "{status}");
        }
    }
    // hung up on, or answered with something unreadable: it may have been done, so it's never asked twice
    let item = Place {
        address: String::new(),
        shared: true,
    };
    for reply in [String::new(), answer("200 OK", "<html>")] {
        let count = Arc::new(Mutex::new(0));
        let seen = count.clone();
        let t = server(move |_, _| {
            *seen.lock().unwrap() += 1;
            (reply.clone(), false)
        });
        for act in by_path() {
            assert!(act(&t, FILE).is_err());
            assert_eq!(std::mem::take(&mut *count.lock().unwrap()), 1);
        }
        // (an invitation's own reply isn't needed)
        let address = format!("{}/a", t.graph);
        let _ = send(
            &t,
            &Place {
                address,
                ..item.clone()
            },
        );
        assert_eq!(*count.lock().unwrap(), 1);
    }
    // nobody answers at all
    let gone = Token {
        graph: "http://127.0.0.1:1/v1.0".into(),
        ..t
    };
    for act in by_path() {
        assert_eq!(act(&gone, FILE), Err(not_reached()));
    }
}

#[test]
fn a_second_look_that_fails_says_why() {
    let (made, t) = Made::new();
    for part in [
        format!("{DRIVE}/Docs/Team?"),
        format!("{THEIRS}:/Plans/Report.docx:?"),
    ] {
        made.refuse(&part, 429);
        for act in by_path() {
            assert_eq!(act(&t, FILE), Err(request_problem(429)), "{part}");
        }
        made.refusals.lock().unwrap().clear();
    }
}

#[test]
fn whats_really_gone_is_still_not_found() {
    let (made, t) = Made::new();
    for gone in [
        "Gone.docx",
        "Docs/Gone.docx",
        "Docs/Team/Gone.docx",
        "Docs/Team/Plans/Gone.docx",
        // the whole shared folder, and one that's called almost the same
        "Team/Report.docx",
        "Docs/Team 1/Report.docx",
    ] {
        for act in by_path() {
            assert_eq!(act(&t, gone), Err(not_found()), "{gone}");
        }
        // the one try at the ordinary address is the only thing that could have changed anything
        for line in made.asked() {
            let own = format!("{gone}:/").replace(' ', "%20");
            assert!(line.starts_with("GET ") || line.contains(&own));
        }
    }
    // the shared folder's owner stopped sharing it: the shortcut leads nowhere
    made.items
        .lock()
        .unwrap()
        .retain(|a, _| !a.starts_with("/drives/them"));
    for act in by_path() {
        assert_eq!(act(&t, FILE), Err(not_found()));
    }
    // the top of a drive is never inside a shared folder
    made.asked();
    made.items.lock().unwrap().clear();
    assert_eq!(web_url(&t, None), Err(not_found()));
    assert_eq!(made.asked().len(), 1);
}

#[test]
fn a_shortcut_inside_the_shared_folder_isnt_followed() {
    let (made, t) = Made::new();
    let nested = serde_json::json!({"id": "N!1", "remoteItem": {
        "id": "FAR!1", "folder": {}, "parentReference": {"driveId": "far"}}});
    made.put(&format!("{THEIRS}:/Nested"), nested);
    for act in by_path() {
        assert_eq!(act(&t, "Docs/Team/Nested"), Err(not_found()));
        assert_eq!(act(&t, "Docs/Team/Nested/a.txt"), Err(not_found()));
    }
    let asked = made.asked();
    assert!(
        !asked
            .iter()
            .any(|l| l.contains("N%211") || l.contains("far"))
    );
}

#[test]
fn a_history_that_isnt_open_to_this_person_is_said_plainly() {
    let (made, t) = Made::new();
    let hidden = "This file is shared with you, but you can't see its version history. Ask its owner for an older version.";
    let theirs = find(&t, None, FILE).unwrap();
    for status in [403, 404] {
        made.refuse("/drives/them/items/R%212/versions", status);
        assert_eq!(versions(&t, &theirs).unwrap_err(), hidden);
    }
    // anything else keeps its own reason, and so does a file of my own
    made.refuse("/drives/them/items/R%212/versions", 500);
    assert_eq!(versions(&t, &theirs).unwrap_err(), request_problem(500));
    let mine = find(&t, None, MINE).unwrap();
    made.refuse("/me/drive/items/MINE-DOCS", 403);
    for r in in_a_window(&made, &t, &mine).0 {
        assert_eq!(r, Err(request_problem(403)));
    }
}

#[test]
fn a_library_is_looked_through_in_its_own_drive() {
    let (made, t) = Made::new();
    let about = serde_json::json!({"id": "S", "remoteItem": {
        "id": "T!1", "folder": {}, "parentReference": {"driveId": "them"}}});
    made.put("/drives/lib/root:/Team", about);
    made.put(
        "/drives/lib/root:/Plan.docx",
        serde_json::json!({"id": "P"}),
    );
    let url = item_web_url(&t, Some("lib"), "Team/Report.docx").unwrap();
    assert_eq!(url, "https://made.up/R!1");
    let plan = find(&t, Some("lib"), "Plan.docx").unwrap();
    assert!(plan.address.ends_with("/drives/lib/items/P") && !plan.shared);
    assert!(!made.asked().iter().any(|l| l.contains("/me/")));
}

#[test]
fn folders_are_listed_through_the_shortcut_and_keep_their_first_reason() {
    let (made, t) = Made::new();
    let names = |r: Result<Vec<Folder>, String>| {
        r.map(|f| f.into_iter().map(|f| f.name).collect::<Vec<_>>())
    };
    assert_eq!(
        names(list_folders(&t, None, "Docs/Team")),
        Ok(vec!["In T!1".into()])
    );
    assert_eq!(
        names(list_folders(&t, None, "Docs")),
        Ok(vec!["In DOCS".into()])
    );
    assert_eq!(names(list_folders(&t, None, "Docs/Gone")), Err(not_found()));
    made.refuse(&format!("{DRIVE}/Docs/Team?"), 429);
    assert_eq!(names(list_folders(&t, None, "Docs/Team")), Err(not_found()));
}
