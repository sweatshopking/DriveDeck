//! Files inside a folder someone shared, against a made-up OneDrive: what's asked, and of which item.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::*;
use crate::cloud::tests::{answer, server};

const DRIVE: &str = "/me/drive/root:";
const THEIRS: &str = "/drives/them/items/T%211";
const FILE: &str = "Docs/Team/Plans/Report.docx";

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
            made.put(&format!("{DRIVE}{path}"), serde_json::json!({"id": id}));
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

/// Everything that finds an item by its path, and what's asked of the item when it does.
const BY_PATH: [(Act, &str, &str); 5] = [
    (
        |t, rel| item_web_url(t, None, rel).map(drop),
        "GET",
        "?$select=webUrl",
    ),
    (
        |t, rel| versions(t, None, rel).map(drop),
        "GET",
        "/versions?$select=id,lastModifiedDateTime,size,lastModifiedBy",
    ),
    (
        |t, rel| access(t, None, rel).map(drop),
        "GET",
        "/permissions",
    ),
    (
        |t, rel| invite(t, None, rel, &["a@example.com".into()], false, ""),
        "POST",
        "/invite",
    ),
    (
        |t, rel| create_link(t, None, rel, "business", false).map(drop),
        "POST",
        "/createLink",
    ),
];

fn not_found() -> String {
    request_problem(404)
}

#[test]
fn an_ordinary_file_is_asked_for_once_and_as_before() {
    let (made, t) = Made::new();
    for (act, method, what) in BY_PATH {
        act(&t, "Docs/Report.docx").unwrap();
        let own = format!("{DRIVE}/Docs/Report.docx:");
        assert_eq!(made.asked(), [format!("{method} {own}{what}")]);
    }
    let own = format!("{DRIVE}/Docs/Report.docx:");
    let (file, list) = versions(&t, None, "Docs/Report.docx").unwrap();
    assert!(!file.shared && list.len() == 2);
    let dest = std::env::temp_dir().join(format!("drivedeck-own-version-{}", std::process::id()));
    let _ = std::fs::remove_file(&dest);
    made.asked();
    download_version(&t, &file, "1.0", &dest).unwrap();
    restore_version(&t, &file, "1.0").unwrap();
    remove_access(&t, &file, "p1").unwrap();
    std::fs::remove_file(&dest).unwrap();
    assert_eq!(
        made.asked(),
        [
            format!("GET {own}/versions/1.0/content"),
            format!("POST {own}/versions/1.0/restoreVersion"),
            format!("DELETE {own}/permissions/p1"),
        ]
    );
}

#[test]
fn a_file_in_a_shared_folder_is_found_in_its_owners_drive() {
    let (made, t) = Made::new();
    for (act, method, what) in BY_PATH {
        act(&t, FILE).unwrap();
        assert_eq!(
            made.asked(),
            [
                format!("{method} {DRIVE}/{FILE}:{what}"),
                format!("GET {DRIVE}/Docs?$select=id,remoteItem"),
                format!("GET {DRIVE}/Docs/Team?$select=id,remoteItem"),
                format!("GET {THEIRS}:/Plans/Report.docx:?$select=id,remoteItem"),
                format!("{method} /drives/them/items/R%212{what}"),
            ]
        );
    }
    // (each answer is that file's, not one of the same name elsewhere)
    assert_eq!(item_web_url(&t, None, FILE).unwrap(), "https://made.up/R!2");
    let top = item_web_url(&t, None, "Docs/Team/Report.docx").unwrap();
    assert_eq!(top, "https://made.up/R!1");
    let link = create_link(&t, None, FILE, "business", false).unwrap();
    assert_eq!(link.0, "https://made.up/link/R!2");

    let (file, _) = versions(&t, None, FILE).unwrap();
    let (item, list) = access(&t, None, FILE).unwrap();
    assert!(file.shared && item.shared);
    let dest = std::env::temp_dir().join(format!("drivedeck-version-{}", std::process::id()));
    let _ = std::fs::remove_file(&dest);
    made.asked();
    download_version(&t, &file, "1.0", &dest).unwrap();
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "\"old R!2\"");
    std::fs::remove_file(&dest).unwrap();
    restore_version(&t, &file, "1.0").unwrap();
    remove_access(&t, &item, &list[0].id).unwrap();
    assert_eq!(
        made.asked(),
        [
            "GET /drives/them/items/R%212/versions/1.0/content",
            "POST /drives/them/items/R%212/versions/1.0/restoreVersion",
            "DELETE /drives/them/items/R%212/permissions/p1",
        ]
    );
}

#[test]
fn only_not_found_leads_to_a_second_look() {
    let (made, t) = Made::new();
    for status in [400, 401, 403, 409, 423, 429, 500, 503, 507] {
        made.refuse(&format!("{DRIVE}/{FILE}"), status);
        for (act, _, _) in BY_PATH {
            assert_eq!(act(&t, FILE), Err(request_problem(status)));
            assert_eq!(made.asked().len(), 1, "{status}");
        }
    }
    // hung up on, or answered with something unreadable: it may have been done, so it's never asked twice
    for reply in [String::new(), answer("200 OK", "<html>")] {
        let count = Arc::new(Mutex::new(0));
        let seen = count.clone();
        let t = server(move |_, _| {
            *seen.lock().unwrap() += 1;
            (reply.clone(), false)
        });
        for (n, (act, _, _)) in BY_PATH.into_iter().enumerate() {
            // (an invitation's own reply isn't needed)
            let _ = act(&t, FILE);
            assert_eq!(*count.lock().unwrap(), n + 1);
        }
    }
    // nobody answers at all
    let gone = Token {
        graph: "http://127.0.0.1:1/v1.0".into(),
        ..t
    };
    for (act, _, _) in BY_PATH {
        assert_eq!(act(&gone, FILE), Err(not_reached()));
    }
}

#[test]
fn a_second_look_that_fails_says_why() {
    let (made, t) = Made::new();
    for part in [
        format!("{DRIVE}/Docs/Team?"),
        format!("{THEIRS}:/Plans/Report.docx:?"),
        "/drives/them/items/R%212".into(),
    ] {
        made.refuse(&part, 429);
        for (act, _, _) in BY_PATH {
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
        for (act, _, _) in BY_PATH {
            assert_eq!(act(&t, gone), Err(not_found()), "{gone}");
        }
        // the one try at the ordinary address is the only thing that could have changed anything
        for line in made.asked() {
            assert!(
                line.starts_with("GET ") || line.contains(&format!("{gone}:/").replace(' ', "%20"))
            );
        }
    }
    // the shared folder's owner stopped sharing it: the shortcut leads nowhere
    made.items
        .lock()
        .unwrap()
        .retain(|a, _| !a.starts_with("/drives/them"));
    for (act, _, _) in BY_PATH {
        assert_eq!(act(&t, FILE), Err(not_found()));
    }
    // the top of a drive is never inside a shared folder
    made.asked();
    made.items.lock().unwrap().clear();
    assert_eq!(web_url(&t, None), Err(not_found()));
    assert_eq!(made.asked().len(), 1);
}

#[test]
fn what_was_listed_is_what_gets_changed() {
    let (made, t) = Made::new();
    let (file, _) = versions(&t, None, FILE).unwrap();
    let (item, list) = access(&t, None, FILE).unwrap();
    let changes = |file: &Place, item: &Place| {
        made.asked();
        (
            restore_version(&t, file, "1.0"),
            remove_access(&t, item, &list[0].id),
            made.asked(),
        )
    };
    let theirs = [
        "POST /drives/them/items/R%212/versions/1.0/restoreVersion",
        "DELETE /drives/them/items/R%212/permissions/p1",
    ];
    // another file takes the path, then the shortcut goes to another folder, then I get a file of my own there
    made.shared("Plans/Report.docx", "OTHER");
    assert_eq!(changes(&file, &item).2, theirs);
    made.shortcut("/Docs/Team", "ELSEWHERE");
    assert_eq!(changes(&file, &item).2, theirs);
    made.put(
        &format!("{DRIVE}/{FILE}"),
        serde_json::json!({"id": "MINE"}),
    );
    assert_eq!(changes(&file, &item).2, theirs);
    // and once it's deleted, nothing else is touched
    made.items
        .lock()
        .unwrap()
        .remove("/drives/them/items/R%212");
    let (restored, removed, asked) = changes(&file, &item);
    assert_eq!((restored, removed), (Err(not_found()), Err(not_found())));
    assert_eq!(asked, theirs);
}

#[test]
fn my_own_file_that_went_missing_isnt_looked_for_in_a_shared_folder() {
    let (made, t) = Made::new();
    // listed as my own, but by the time it's changed that path leads into a shared folder
    made.put(
        &format!("{DRIVE}/{FILE}"),
        serde_json::json!({"id": "MINE"}),
    );
    let (file, _) = versions(&t, None, FILE).unwrap();
    assert!(!file.shared);
    made.items
        .lock()
        .unwrap()
        .remove(&format!("{DRIVE}/{FILE}"));
    made.asked();
    assert_eq!(restore_version(&t, &file, "1.0"), Err(not_found()));
    assert_eq!(remove_access(&t, &file, "p1"), Err(not_found()));
    assert_eq!(made.asked().len(), 2);
}

#[test]
fn a_shortcut_inside_the_shared_folder_isnt_followed() {
    let (made, t) = Made::new();
    let nested = serde_json::json!({"id": "N!1", "remoteItem": {
        "id": "FAR!1", "folder": {}, "parentReference": {"driveId": "far"}}});
    made.put(&format!("{THEIRS}:/Nested"), nested);
    for (act, _, _) in BY_PATH {
        assert_eq!(act(&t, "Docs/Team/Nested"), Err(not_found()));
        assert_eq!(act(&t, "Docs/Team/Nested/a.txt"), Err(not_found()));
    }
    assert!(
        !made
            .asked()
            .iter()
            .any(|l| l.contains("N%211") || l.contains("far"))
    );
}

#[test]
fn the_shared_folder_itself_is_the_one_the_shortcut_points_at() {
    let (made, t) = Made::new();
    // (when OneDrive doesn't share by the shortcut's own address)
    made.refuse(&format!("{DRIVE}/Docs/Team:/invite"), 404);
    invite(&t, None, "Docs/Team", &["a@example.com".into()], true, "").unwrap();
    let asked = made.asked();
    assert_eq!(
        asked.last().unwrap(),
        "POST /drives/them/items/T%211/invite"
    );
}

#[test]
fn a_history_that_isnt_open_to_this_person_is_said_plainly() {
    let (made, t) = Made::new();
    let hidden = "This file is shared with you, but you can't see its version history. Ask its owner for an older version.";
    for status in [403, 404] {
        made.refuse("/drives/them/items/R%212/versions", status);
        assert_eq!(versions(&t, None, FILE).unwrap_err(), hidden);
    }
    // anything else keeps its own reason, and so does a file of my own
    made.refuse("/drives/them/items/R%212/versions", 500);
    assert_eq!(versions(&t, None, FILE).unwrap_err(), request_problem(500));
    made.refuse(&format!("{DRIVE}/Docs/Report.docx:/versions"), 403);
    let own = versions(&t, None, "Docs/Report.docx").unwrap_err();
    assert_eq!(own, request_problem(403));
}

#[test]
fn a_library_is_looked_through_in_its_own_drive() {
    let (made, t) = Made::new();
    let about = serde_json::json!({"id": "S", "remoteItem": {
        "id": "T!1", "folder": {}, "parentReference": {"driveId": "them"}}});
    made.put("/drives/lib/root:/Team", about);
    let url = item_web_url(&t, Some("lib"), "Team/Report.docx").unwrap();
    assert_eq!(url, "https://made.up/R!1");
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
