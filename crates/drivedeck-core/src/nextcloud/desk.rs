//! What DriveDeck shows and does with files on a Nextcloud besides syncing them: how full it is, its folders, search,
//! sharing, and earlier versions. Told in the same words as OneDrive's (`graph`), so that an app needs only one way to
//! show either.

use super::*;
use crate::graph::{Access, Folder, Hit, LinkScope, Quota, Version};

const SHARES: &str = "apps/files_sharing/api/v1/shares";
/// What a share may allow, added up.
const LOOK: u64 = 1;
const CHANGE: u64 = 2;
const EDIT_FOLDER: u64 = 1 | 2 | 4 | 8;

/// Unix seconds, as "2026-12-24T03:04:05Z".
pub fn rfc3339(t: i64) -> String {
    let (days, s) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    // (counted in years from March, as in `http_date`)
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (
        doy - (153 * mp + 2) / 5 + 1,
        if mp < 10 { mp + 3 } else { mp - 9 },
    );
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

pub(super) fn id_of(v: &Value) -> Option<String> {
    let text = v.as_str().map(String::from);
    text.or(v.as_u64().map(|n| n.to_string()))
        .filter(|i| !i.is_empty() && i != "0")
}

fn rooted(path: &str) -> String {
    format!("/{}", path.trim_matches('/'))
}

/// Someone (or something) a share is with, from the server's word for what it is.
fn who(s: &Value) -> String {
    let name = s["share_with_displayname"]
        .as_str()
        .or(s["share_with"].as_str())
        .filter(|n| !n.is_empty())
        .map(String::from)
        .unwrap_or_else(|| tr!("Someone"));
    match s["share_type"].as_u64() {
        Some(3) if s["share_with"].as_str().is_some_and(|p| !p.is_empty()) => {
            tr!("Anyone with the link and its password")
        }
        Some(3) => tr!("Anyone with the link"),
        Some(1) => tr!("{} (group)", name),
        Some(7) => tr!("{} (team)", name),
        Some(10) => tr!("{} (conversation)", name),
        _ => name,
    }
}

fn access_from(s: &Value, inherited: bool) -> Option<Access> {
    Some(Access {
        id: id_of(&s["id"])?,
        who: who(s),
        can_edit: s["permissions"].as_u64().unwrap_or(LOOK) & (2 | 4 | 8) != 0,
        // ("2027-01-31 00:00:00": the day it ends)
        expires: s["expiration"]
            .as_str()
            .map(|t| format!("{}Z", t.trim().replacen(' ', "T", 1))),
        inherited,
    })
}

fn listed(v: Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a,
        _ => Vec::new(),
    }
}

/// Which kind of share it's found under (0 someone on this server, 4 an e-mail address, 6 someone on another
/// server), and what it's called there. An error: more than one person here goes by that name.
fn found_exactly(v: &Value, typed: &str) -> Result<Option<(u64, String)>, ()> {
    let same = |to: &str| to.eq_ignore_ascii_case(typed);
    for of in ["users", "emails", "remotes"] {
        let mut all: Vec<(u64, &str)> = v["exact"][of]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let to = p["value"]["shareWith"].as_str()?;
                // (anyone can call themselves "boss@example.com": an address has to be theirs)
                let theirs = |k: &str| p[k].as_str().is_none_or(same);
                let known = same(to) || theirs("shareWithDisplayNameUnique");
                (known || !typed.contains('@')).then_some(())?;
                Some((p["value"]["shareType"].as_u64()?, to))
            })
            // (an address that someone here has is theirs, whatever they're called)
            .filter(|(kind, to)| *kind == 0 || same(to))
            .collect();
        all.sort();
        all.dedup();
        // (what someone signs in with is theirs alone, and any number of people can be called Ben)
        let found = all.iter().find(|(_, to)| same(to)).or(all.first());
        match found {
            Some((_, to)) if all.len() > 1 && !same(to) => return Err(()),
            Some((kind, to)) => return Ok(Some((*kind, to.to_string()))),
            None => {}
        }
    }
    Ok(None)
}

impl Account {
    /// Where its files are in a browser.
    pub fn home_page(&self) -> String {
        format!("{}/index.php/apps/files/", self.server)
    }

    pub fn quota(&self) -> Got<Quota> {
        let what = format!(
            r#"<?xml version="1.0"?><d:propfind {SPACES}><d:prop><d:quota-available-bytes/><d:quota-used-bytes/></d:prop></d:propfind>"#
        );
        let (mut used, mut left) = (0, None);
        self.list_at("PROPFIND", &self.at(""), "0", &what, &mut |(_, s)| {
            let number = |k: &str| s.get(k).and_then(|n| n.trim().parse::<i64>().ok());
            used = number("quota-used-bytes")
                .and_then(|n| u64::try_from(n).ok())
                .unwrap_or(0);
            // (below 0: there's no limit, or it isn't known)
            left = number("quota-available-bytes").and_then(|n| u64::try_from(n).ok());
        })?;
        Ok(Quota {
            used,
            total: left.map_or(0, |l| used + l),
            owner: format!("{} ({})", self.name, self.host()),
        })
    }

    /// The folders right in one ("" for the top), with what they hold. Encrypted ones are left out: nothing here can
    /// read them.
    pub fn folders(&self, path: &str) -> Got<Vec<(Folder, Kind)>> {
        let what = format!(
            r#"<?xml version="1.0"?><d:propfind {SPACES}><d:prop><d:resourcetype/><oc:size/><nc:contained-folder-count/><nc:is-encrypted/><nc:mount-type/></d:prop></d:propfind>"#
        );
        let (mut out, mut first, mut inside_one) = (Vec::new(), true, false);
        self.list_at("PROPFIND", &self.at(path), "1", &what, &mut |(href, s)| {
            let text = |k: &str| s.get(k).map_or("", |t| t.trim());
            if std::mem::take(&mut first) {
                inside_one = kind_of(text("mount-type")) == Kind::Shared;
                return;
            }
            if !s.contains_key("resourcetype/collection") {
                return;
            }
            if matches!(text("is-encrypted"), "1" | "true") {
                return;
            }
            let name = decoded(href.trim().trim_end_matches('/'));
            let name = name.rsplit('/').next().unwrap_or_default().to_string();
            if name.is_empty() || name == "." || name == ".." {
                return;
            }
            let inside = text("contained-folder-count").parse::<u64>();
            let kind = kind_of(text("mount-type"));
            out.push((
                Folder {
                    name,
                    has_children: inside.map_or(true, |n| n > 0),
                    size: text("size").parse().ok(),
                    apart: kind == Kind::External,
                    // (all that's in a shared one says so, too)
                    shared: kind == Kind::Shared && !inside_one,
                },
                kind,
            ));
        })?;
        out.sort_by_key(|(f, _)| f.name.to_lowercase());
        Ok(out)
    }

    /// The storage that a folder is in, if that's only connected to the server: the folder that it's connected at. Of one that
    /// isn't there (yet) it's the one that it would be in.
    pub fn storage_of(&self, path: &str) -> Got<Option<String>> {
        let what = format!(
            r#"<?xml version="1.0"?><d:propfind {SPACES}><d:prop><nc:mount-type/></d:prop></d:propfind>"#
        );
        let (mut at, mut top) = (path.trim_matches('/'), None);
        while !at.is_empty() {
            let mut kind = None;
            let r = self.list_at("PROPFIND", &self.at(at), "0", &what, &mut |(_, s)| {
                kind = Some(kind_of(s.get("mount-type").map_or("", |t| t.trim())));
            });
            match r {
                Ok(_) if kind == Some(Kind::External) => top = Some(at.to_string()),
                Ok(_) => break,
                Err(e) if e.status == 404 && top.is_none() => {}
                Err(e) => return Err(e),
            }
            at = at.rsplit_once('/').map_or("", |a| a.0);
        }
        Ok(top)
    }

    /// What one folder holds, all in all.
    pub fn folder_size(&self, path: &str) -> Got<u64> {
        let what = format!(
            r#"<?xml version="1.0"?><d:propfind {SPACES}><d:prop><d:resourcetype/><oc:size/></d:prop></d:propfind>"#
        );
        let mut size = None;
        self.list_at("PROPFIND", &self.at(path), "0", &what, &mut |(_, s)| {
            if s.contains_key("resourcetype/collection") {
                size = s.get("size").and_then(|n| n.trim().parse().ok());
            }
        })?;
        size.ok_or_else(strange)
    }

    /// Files and folders with all of these words in their name, the newest first.
    pub fn search(&self, query: &str, most: usize) -> Got<Vec<Hit>> {
        let each: String = query
            .split_whitespace()
            .map(|w| {
                // (in the server's search these two stand for other letters)
                let w: String = w.chars().filter(|c| !matches!(c, '%' | '\\')).collect();
                format!(
                    "<d:like><d:prop><d:displayname/></d:prop><d:literal>%{}%</d:literal></d:like>",
                    xml(&w)
                )
            })
            .collect();
        if each.is_empty() {
            return Ok(Vec::new());
        }
        let each = match query.split_whitespace().count() {
            1 => each,
            _ => format!("<d:and>{each}</d:and>"),
        };
        let what = format!(
            r#"<?xml version="1.0"?><d:searchrequest {SPACES}><d:basicsearch><d:select><d:prop><oc:fileid/><d:resourcetype/></d:prop></d:select><d:from><d:scope><d:href>/files/{}</d:href><d:depth>infinity</d:depth></d:scope></d:from><d:where>{each}</d:where><d:orderby><d:order><d:prop><d:getlastmodified/></d:prop><d:descending/></d:order></d:orderby><d:limit><d:nresults>{most}</d:nresults></d:limit></d:basicsearch></d:searchrequest>"#,
            xml(&enc(&self.user))
        );
        let url = format!("{}/remote.php/dav/", self.server);
        let mut out = Vec::new();
        self.list_at("SEARCH", &url, "infinity", &what, &mut |(href, s)| {
            let (Some(id), Some(path)) = (s.get("fileid"), path_in(&href, &self.user)) else {
                return;
            };
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", &path));
            out.push(Hit {
                name: name.to_string(),
                web_url: self.page_of(id.trim()),
                folder: s.contains_key("resourcetype/collection"),
                parent: Some(parent.to_string()),
                path,
            });
        })?;
        Ok(out)
    }

    // ---- sharing ----

    /// A link for anyone who has it: to look, or to change what's there as well. One that's there already is told again,
    /// so that asking twice doesn't leave two.
    pub fn shared_link(&self, path: &str, edit: bool) -> Got<(String, LinkScope)> {
        let folder = self.one(path)?.folder;
        let may = match (edit, folder) {
            (false, _) => LOOK,
            (true, false) => LOOK | CHANGE,
            (true, true) => EDIT_FOLDER,
        };
        // (16: to share it on, which some servers add by themselves)
        let as_asked = |s: &Value| s["permissions"].as_u64().map(|m| m & !16) == Some(may);
        let plain = |s: &Value| {
            let none = |k: &str| s[k].as_str().is_none_or(str::is_empty);
            s["share_type"].as_u64() == Some(3) && none("share_with") && none("password")
        };
        let last_day = |s: &Value| {
            let t = s["expiration"].as_str().unwrap_or_default();
            t.get(..10).unwrap_or_default().to_string()
        };
        let there = self.shares_of(path)?;
        let there: Vec<Value> = there
            .into_iter()
            .filter(|s| plain(s) && as_asked(s))
            .collect();
        let (made, s) = match there.iter().find(|s| last_day(s).is_empty()) {
            Some(s) => (false, s.clone()),
            None => {
                let (path, may) = (rooted(path), may.to_string());
                let form = [
                    ("path", path.as_str()),
                    ("shareType", "3"),
                    ("permissions", may.as_str()),
                ];
                let s = self.ocs(Method::POST, SHARES, &form)?;
                // (some servers give every link a last day: then one with the same is as good)
                let old = there.iter().find(|x| last_day(x) == last_day(&s));
                match old.filter(|x| x["id"] != s["id"]) {
                    Some(old) => {
                        if let Some(id) = id_of(&s["id"]) {
                            let _ = self.unshare(&id);
                        }
                        (false, old.clone())
                    }
                    None => (true, s),
                }
            }
        };
        // (never one that lets people do more than was said to the person)
        if made && !edit && s["permissions"].as_u64().unwrap_or(LOOK) & (2 | 4 | 8) != 0 {
            if let Some(id) = id_of(&s["id"]) {
                let _ = self.unshare(&id);
            }
            return Err(No {
                status: 1,
                wait: None,
                words: tr!("The server would have let people change it, so no link was made."),
            });
        }
        let url = s["url"].as_str().ok_or_else(strange)?;
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return Err(strange());
        }
        Ok((
            kept_private(url.to_string(), &self.server),
            match last_day(&s) {
                none if none.is_empty() => LinkScope::Anyone,
                day => LinkScope::AnyoneUntil(day),
            },
        ))
    }

    fn shares_of(&self, path: &str) -> Got<Vec<Value>> {
        let of = format!("{SHARES}?reshares=true&path={}", enc(&rooted(path)));
        self.ocs(Method::GET, &of, &[]).map(listed)
    }

    /// Everyone and every link that can open it, and what comes from a folder above.
    pub fn access(&self, path: &str) -> Got<Vec<Access>> {
        let own = self.shares_of(path)?;
        let of = format!("{SHARES}/inherited?path={}", enc(&rooted(path)));
        let above = match self.ocs(Method::GET, &of, &[]) {
            Ok(v) => listed(v),
            // (something shared with this account has its folders above in another one)
            Err(e) if matches!(e.status, 403 | 404) => Vec::new(),
            Err(e) => return Err(e),
        };
        let mut out: Vec<Access> = own.iter().filter_map(|s| access_from(s, false)).collect();
        for a in above.iter().filter_map(|s| access_from(s, true)) {
            if !out.iter().any(|o| o.id == a.id) {
                out.push(a);
            }
        }
        // (the server only tells of what this person shared: whoever it belongs to may have shared it with many)
        if out.is_empty() && self.one(path)?.kind != Kind::Own {
            return Err(No {
                status: 1,
                wait: None,
                words: tr!(
                    "It isn't yours alone: someone shares it with you, or it's in a team folder or a connected storage. The server doesn't tell you who else can open it."
                ),
            });
        }
        Ok(out)
    }

    /// Ends one share (`Access::id`).
    pub fn unshare(&self, id: &str) -> Got<()> {
        let what = format!("{SHARES}/{}", enc(id));
        self.ocs(Method::DELETE, &what, &[]).map(|_| ())
    }

    /// Shares it with one person: by name or address with someone on the server, or by e-mail with anyone else, where the
    /// server sends mail.
    pub fn share_with(&self, path: &str, typed: &str, edit: bool, message: &str) -> Got<()> {
        let folder = self.one(path)?.folder;
        let look = format!(
            "apps/files_sharing/api/v1/sharees?itemType={}&perPage=20&lookup=false&search={}",
            if folder { "folder" } else { "file" },
            enc(typed)
        );
        let found = found_exactly(&self.ocs(Method::GET, &look, &[])?, typed);
        let found = found.map_err(|_| No {
            status: 409,
            wait: None,
            words: tr!(
                "More than one person on the server is called \"{}\". Type the name they sign in with, or their e-mail address.",
                typed
            ),
        })?;
        let (kind, to) = match found {
            Some(f) => f,
            None if typed.contains('@') => (4, typed.to_string()),
            None => {
                return Err(No {
                    status: 404,
                    wait: None,
                    words: tr!("Nobody on the server is called \"{}\".", typed),
                });
            }
        };
        let may = match (edit, folder) {
            (false, _) => LOOK,
            (true, false) => LOOK | CHANGE,
            (true, true) => EDIT_FOLDER,
        };
        let (path, kind, may) = (rooted(path), kind.to_string(), may.to_string());
        let mut form = vec![
            ("path", path.as_str()),
            ("shareType", kind.as_str()),
            ("shareWith", to.as_str()),
            ("permissions", may.as_str()),
            ("sendMail", "true"),
        ];
        let message: String = message.trim().chars().take(1000).collect();
        if !message.is_empty() {
            form.push(("note", message.as_str()));
        }
        self.ocs(Method::POST, SHARES, &form).map(|_| ())
    }

    // ---- earlier versions ----

    fn versions_at(&self, id: &str) -> String {
        format!(
            "{}/remote.php/dav/versions/{}/versions/{}",
            self.server,
            enc(&self.user),
            enc(id)
        )
    }

    /// What the server kept of a file, the newest first, but before them all the file as it is now (which is an older
    /// one when that was brought back).
    pub fn versions(&self, path: &str) -> Got<Vec<Version>> {
        let now = self.one(path)?;
        // (the file is there: so what's missing is the server's app for that)
        let mut all = self.versions_of(&now.id).map_err(|e| match e.status {
            404 | 405 | 501 => No {
                words: tr!("This server doesn't keep earlier versions of files."),
                ..e
            },
            _ => e,
        })?;
        let listed = all.iter().position(|(t, _)| *t == now.modified);
        let present = match listed {
            Some(i) => all.remove(i),
            None => (
                now.modified,
                Version {
                    id: now.modified.to_string(),
                    modified: rfc3339(now.modified),
                    size: now.size,
                    by: String::new(),
                },
            ),
        };
        all.insert(0, present);
        Ok(all.into_iter().map(|(_, v)| v).collect())
    }

    /// Those of a file by its id, the newest first, with the date each file had (which is all a version is known by).
    pub fn versions_of(&self, id: &str) -> Got<Vec<(i64, Version)>> {
        let what = format!(
            r#"<?xml version="1.0"?><d:propfind {SPACES}><d:prop><d:getlastmodified/><d:getcontentlength/><nc:version-author/></d:prop></d:propfind>"#
        );
        let (mut out, mut first) = (Vec::new(), true);
        let url = self.versions_at(id);
        self.list_at("PROPFIND", &url, "1", &what, &mut |(href, s)| {
            if std::mem::take(&mut first) {
                return;
            }
            let id = decoded(href.trim().trim_end_matches('/'));
            let id = id.rsplit('/').next().unwrap_or_default().to_string();
            let text = |k: &str| s.get(k).map_or("", |t| t.trim());
            let Some(t) = id.parse().ok().or(http_date(text("getlastmodified"))) else {
                return;
            };
            let by = text("version-author");
            out.push((
                t,
                Version {
                    id,
                    modified: rfc3339(t),
                    size: text("getcontentlength").parse().unwrap_or(0),
                    by: if by == self.user { &self.name } else { by }.to_string(),
                },
            ));
        })?;
        out.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        Ok(out)
    }

    /// Saves an earlier version as `dest`. One that's there already is the same.
    pub fn save_version(&self, path: &str, version: &str, dest: &Path) -> Got<()> {
        let failed = |e: std::io::Error| No {
            status: 1,
            wait: None,
            words: tr!("Couldn't save it: {}", e),
        };
        if std::fs::symlink_metadata(dest).is_ok_and(|m| m.is_file()) {
            return Ok(());
        }
        let now = self.one(path)?;
        let url = match version.parse() == Ok(now.modified) {
            // (it may not be listed, and it's the file itself)
            true => self.at(path),
            false => format!("{}/{}", self.versions_at(&now.id), enc(version)),
        };
        let mut part = dest.as_os_str().to_owned();
        part.push(format!(".{}.tmp", std::process::id()));
        let part = PathBuf::from(part);
        let _ = std::fs::remove_file(&part);
        self.save_at(&url, &part, &mut |_| true)?;
        let placed = match crate::core::rename_noreplace(&part, dest) {
            // (asked for twice at once)
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            r => r,
        };
        let _ = std::fs::remove_file(&part);
        placed.map_err(failed)
    }

    /// Makes a version the file again. As it is now, it becomes a version itself.
    pub fn restore_version(&self, e: &Entry, version: &str) -> Got<()> {
        self.to_version(e, version, self.ahead()?)
    }

    pub(super) fn to_version(&self, e: &Entry, version: &str, ahead: i64) -> Got<()> {
        self.goes_back(e, version, ahead);
        let to = format!(
            "{}/remote.php/dav/versions/{}/restore/target",
            self.server,
            enc(&self.user)
        );
        let ask = self
            .dav(
                "MOVE",
                &format!("{}/{}", self.versions_at(&e.id), enc(version)),
            )?
            .header("Destination", to);
        send(ask, &[]).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(-86_400), "1969-12-31T00:00:00Z");
    }

    #[test]
    fn whose_share_it_is() {
        let v = json!({"exact": {
            "users": [{"value": {"shareType": 0, "shareWith": "ben"}}],
            "emails": [{"value": {"shareType": 4, "shareWith": "ben@example.com"}}],
        }});
        assert_eq!(
            found_exactly(&v, "ben@example.com"),
            Ok(Some((0, "ben".into())))
        );
        let v = json!({"exact": {"users": [], "remotes": [{"value": {"shareType": 6, "shareWith": "x@other.example"}}]}});
        assert_eq!(found_exactly(&v, "y@other.example"), Ok(None));
        assert_eq!(
            found_exactly(&v, "X@other.example"),
            Ok(Some((6, "x@other.example".into())))
        );
        // (two people with the same name: nobody is picked by chance)
        let v = json!({"exact": {"users": [
            {"value": {"shareType": 0, "shareWith": "ben2"}}, {"value": {"shareType": 0, "shareWith": "ben"}}]}});
        assert_eq!(found_exactly(&v, "Ben K"), Err(()));
        assert_eq!(found_exactly(&v, "Ben2"), Ok(Some((0, "ben2".into()))));
    }

    #[test]
    fn who_can_open_it() {
        let link = json!({"id": "4", "share_type": 3, "permissions": 17, "expiration": "2027-01-31 00:00:00"});
        let a = access_from(&link, false).unwrap();
        assert_eq!(
            (a.id.as_str(), a.can_edit, a.expires.as_deref()),
            ("4", false, Some("2027-01-31T00:00:00Z"))
        );
        let group = json!({"id": 5, "share_type": 1, "permissions": 15, "share_with_displayname": "Friends"});
        let a = access_from(&group, true).unwrap();
        assert!(a.can_edit && a.inherited && a.who.starts_with("Friends"));
    }
}

#[cfg(test)]
mod reader2 {
    use super::*;

    /// Anyone on the server can call themselves "boss@example.com". That's not their address.
    #[test]
    fn a_name_that_looks_like_an_address_isnt_one() {
        let v = json!({"exact": {"users": [{
            "label": "boss@example.com", "shareWithDisplayNameUnique": "mallory@example.org",
            "value": {"shareType": 0, "shareWith": "mallory"}}]}});
        assert_eq!(found_exactly(&v, "boss@example.com"), Ok(None));
    }
}

#[cfg(test)]
mod reader5 {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::{Arc, Mutex};

    /// Many servers of a company or a school give every link a last day.
    #[test]
    fn asking_twice_where_links_end_leaves_one() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let at = format!("http://{}", l.local_addr().unwrap());
        let made: Arc<Mutex<Vec<String>>> = Arc::default();
        let m = made.clone();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let (mut first, mut long) = (String::new(), 0);
                r.read_line(&mut first).unwrap();
                loop {
                    let mut l = String::new();
                    r.read_line(&mut l).unwrap();
                    if l.trim().is_empty() {
                        break;
                    }
                    if let Some(n) = l.to_lowercase().strip_prefix("content-length:") {
                        long = n.trim().parse().unwrap()
                    }
                }
                let mut b = vec![0; long];
                r.read_exact(&mut b).unwrap();
                let (n, body) = if first.starts_with("PROPFIND") {
                    (207, r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o"><d:response><d:href>/remote.php/dav/files/x/a.txt</d:href><d:propstat><d:prop><d:resourcetype/><oc:fileid>7</oc:fileid></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#.to_string())
                } else {
                    let mut all = m.lock().unwrap();
                    if first.starts_with("DELETE") {
                        all.pop();
                        (200, r#"{"ocs":{"data":[]}}"#.into())
                    } else if first.starts_with("POST") {
                        let id = all.len() + 1;
                        all.push(format!(r#"{{"id":"{id}","share_type":3,"permissions":1,"share_with":null,"password":null,"expiration":"2027-01-31 00:00:00","url":"https://x/s/{id}"}}"#));
                        (
                            200,
                            format!(r#"{{"ocs":{{"data":{}}}}}"#, all.last().unwrap()),
                        )
                    } else {
                        (200, format!(r#"{{"ocs":{{"data":[{}]}}}}"#, all.join(",")))
                    }
                };
                let _ = write!(
                    c,
                    "HTTP/1.1 {n} X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let a = Account {
            server: at,
            login: "x".into(),
            user: "x".into(),
            name: String::new(),
            certificate: None,
            tailscale: false,
            password: String::new(),
        };
        let one = a.shared_link("a.txt", false).unwrap().0;
        let two = a.shared_link("a.txt", false).unwrap().0;
        println!("{one} {two}");
        assert_eq!(one, two);
    }
}

#[cfg(test)]
mod reader10 {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};

    /// A server that answers "METHOD address" with (status, body).
    fn account(name: &str, answer: impl Fn(&str) -> (u16, String) + Send + 'static) -> Account {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                let mut r = BufReader::new(c.try_clone().unwrap());
                let (mut first, mut long) = (String::new(), 0);
                r.read_line(&mut first).unwrap();
                loop {
                    let mut l = String::new();
                    r.read_line(&mut l).unwrap();
                    if l.trim().is_empty() {
                        break;
                    }
                    if let Some(n) = l.to_lowercase().strip_prefix("content-length:") {
                        long = n.trim().parse().unwrap()
                    }
                }
                r.read_exact(&mut vec![0; long]).unwrap();
                let q: Vec<&str> = first.split(' ').take(2).collect();
                let (n, body) = answer(&q.join(" "));
                let _ = write!(
                    c,
                    "HTTP/1.1 {n} X\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Account {
            server,
            login: "me".into(),
            user: "me".into(),
            name: format!("Me ({name})"),
            certificate: None,
            tailscale: false,
            password: String::new(),
        }
    }

    fn one(path: &str, mount: &str) -> (u16, String) {
        (
            207,
            format!(
                r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:" xmlns:oc="o" xmlns:nc="n"><d:response><d:href>/remote.php/dav/files/me/{path}</d:href><d:propstat><d:prop><d:resourcetype/><d:getlastmodified>Thu, 10 Dec 2026 00:00:00 GMT</d:getlastmodified><oc:fileid>7</oc:fileid><oc:permissions>SRGNVW</oc:permissions><nc:mount-type>{mount}</nc:mount-type></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response></d:multistatus>"#
            ),
        )
    }

    /// Ben shared "Salaries.xlsx" with this person. "Who has access" in the file manager: the server lists only what this
    /// person shared themself, which is nothing, and the window says of an empty list: "It isn't shared: only you can open it."
    #[test]
    fn a_file_that_somebody_else_shared_isnt_only_mine() {
        for (what, mount) in [("shared", "shared"), ("a team's", "group")] {
            let a = account("access", move |q| match q.starts_with("PROPFIND") {
                true => one("Salaries.xlsx", mount),
                false => (200, r#"{"ocs":{"meta":{"status":"ok"},"data":[]}}"#.into()),
            });
            let list = a.access("Salaries.xlsx");
            println!("{what}: {list:?}");
            // (an error would do, too: that's shown in its place)
            assert!(
                !list.is_ok_and(|l| l.is_empty()),
                "\"only you can open it\""
            );
        }
    }

    /// "Version history" on a server whose administrator turned the Versions app off (its address isn't there then).
    #[test]
    fn a_server_without_versions_doesnt_make_the_file_look_deleted() {
        let a = account("versions", |q| match q {
            "PROPFIND /remote.php/dav/files/me/a.txt" => one("a.txt", ""),
            _ => (404, String::new()),
        });
        let said = a.versions("a.txt").map_err(|e| e.words);
        println!("{said:?}");
        assert_ne!(said.err(), Some(words(404)), "it's still there");
    }
}
