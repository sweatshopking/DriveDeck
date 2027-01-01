//! Read-only Microsoft Graph calls for things the client has no command for: browsing online
//! folders (including ones not synced yet), finding SharePoint libraries and reading quota.
//!
//! We borrow the client's saved sign-in (refresh_token) to get a short-lived access token. The
//! refresh token file is only ever read, never rewritten, so the client's own sign-in is unaffected.

use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::core::ClientConfig;

#[cfg(test)]
mod shared_tests;

const DEFAULT_APP_ID: &str = "d50ca740-c83f-4d1b-b616-12c519384f0c";
const SCOPE: &str = "Files.ReadWrite Files.ReadWrite.All Sites.ReadWrite.All offline_access";
const GRAPH: &str = "https://graph.microsoft.com/v1.0";

#[derive(Clone)]
pub struct Token {
    pub access: String,
    pub expires: Instant,
    pub graph: String,
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into()
    })
}

/// Test builds can send Microsoft's requests to a local stand-in server instead
/// (`LODG_TEST_MICROSOFT=http://127.0.0.1:port`). Release builds always use the real addresses.
pub(crate) fn at(url: &str) -> String {
    #[cfg(feature = "test-driver")]
    if let Ok(fake) = std::env::var("LODG_TEST_MICROSOFT") {
        for real in [
            "https://graph.microsoft.com",
            "https://graph.microsoft.us",
            "https://dod-graph.microsoft.us",
            "https://microsoftgraph.chinacloudapi.cn",
            "https://login.microsoftonline.com",
            "https://login.microsoftonline.us",
            "https://login.partner.microsoftonline.cn",
        ] {
            if let Some(rest) = url.strip_prefix(real) {
                return format!("{fake}{rest}");
            }
        }
    }
    url.to_string()
}

fn unreachable(_: ureq::Error) -> String {
    not_reached()
}

/// Why a request came to nothing: what to tell the person, and Microsoft's code if it answered with one.
#[derive(Debug)]
struct Refusal {
    status: Option<u16>,
    said: String,
}

impl Refusal {
    fn not_found(&self) -> bool {
        self.status == Some(404)
    }
}

impl From<String> for Refusal {
    fn from(said: String) -> Self {
        Refusal { status: None, said }
    }
}

impl From<Refusal> for String {
    fn from(e: Refusal) -> Self {
        e.said
    }
}

/// What's said when there's no network. Any other problem isn't over by waiting for one.
pub fn not_reached() -> String {
    crate::tr!("Couldn't reach Microsoft. Check your internet connection and try again.")
}

/// The plain explanation, plus Microsoft's own reason when it sent one: for refusals such as
/// an organization's sharing policy, that reason is what tells the person what to do.
fn problem(status: u16, reply: &Value) -> Refusal {
    let base = request_problem(status);
    let said = match reply["error"]["message"].as_str().map(str::trim) {
        Some(m) if !m.is_empty() && m.len() <= 300 => {
            crate::tr!("{} (Microsoft says: {})", base, m)
        }
        _ => base,
    };
    Refusal {
        status: Some(status),
        said,
    }
}

/// Turns Microsoft's response codes into an explanation a person can act on.
pub(crate) fn request_problem(status: u16) -> String {
    match status {
        401 => {
            crate::tr!("Microsoft no longer accepts this sign-in. Open Settings and sign in again.")
        }
        403 => crate::tr!(
            "This account doesn't have permission to do that. Check that you have access to this file or site."
        ),
        404 => crate::tr!(
            "That item could not be found in OneDrive. It may have been moved or deleted."
        ),
        409 => crate::tr!("OneDrive changed while this was running. Refresh and try again."),
        423 => crate::tr!("That item is locked. Close it elsewhere or try again later."),
        429 => crate::tr!("Microsoft is busy right now. Try again in a minute."),
        507 => crate::tr!(
            "Your OneDrive storage is full. Free up space or get more storage, then try again."
        ),
        500..=599 => crate::tr!("Microsoft is having a problem right now. Try again later."),
        _ => crate::tr!("Microsoft couldn't complete that request. Try again later."),
    }
}

/// Reads a JSON reply, explaining replies that aren't JSON instead of passing on a parser error.
fn read_reply(resp: &mut ureq::http::Response<ureq::Body>) -> Result<Value, Refusal> {
    let status = resp.status();
    resp.body_mut().read_json().map_err(|_| {
        if status.as_u16() >= 400 {
            problem(status.as_u16(), &Value::Null)
        } else {
            crate::tr!(
                "Microsoft sent an unexpected reply ({}). Try again later.",
                status
            )
            .into()
        }
    })
}

fn endpoints(cfg: &ClientConfig) -> Result<(String, String, String), String> {
    let tenant = cfg
        .get("azure_tenant_id")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "common".into());
    let (host, graph) = match cfg.get("azure_ad_endpoint").unwrap_or_default().as_str() {
        "USL4" => (
            "https://login.microsoftonline.us",
            "https://graph.microsoft.us/v1.0",
        ),
        "USL5" => (
            "https://login.microsoftonline.us",
            "https://dod-graph.microsoft.us/v1.0",
        ),
        "DE" => {
            return Err(crate::tr!(
                "Azure Germany closed on October 29, 2021. Migrate this account to a supported Microsoft cloud and select that cloud here."
            ));
        }
        "CN" => (
            "https://login.partner.microsoftonline.cn",
            "https://microsoftgraph.chinacloudapi.cn/v1.0",
        ),
        _ => ("https://login.microsoftonline.com", GRAPH),
    };
    Ok((
        format!("{host}/{tenant}/oauth2/v2.0/token"),
        format!("{host}/common/oauth2/nativeclient"),
        graph.to_string(),
    ))
}

pub fn token(confdir: &Path) -> Result<Token, String> {
    let rt = std::fs::read_to_string(confdir.join("refresh_token"))
        .map_err(|_| crate::tr!("This account isn't signed in."))?;
    let cfg = ClientConfig::load(confdir);
    let app = cfg
        .get("application_id")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_APP_ID.into());
    let (url, redirect, graph) = endpoints(&cfg)?;
    let mut resp = agent()
        .post(at(&url))
        .send_form([
            ("client_id", app.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", rt.trim()),
            ("redirect_uri", redirect.as_str()),
            ("scope", SCOPE),
        ])
        .map_err(unreachable)?;
    let v = read_reply(&mut resp)?;
    match v["access_token"].as_str() {
        Some(a) => Ok(Token {
            access: a.to_string(),
            expires: Instant::now()
                + Duration::from_secs(v["expires_in"].as_u64().unwrap_or(3600).saturating_sub(120)),
            graph,
        }),
        None if v["error"].as_str() == Some("invalid_grant") => Err(crate::tr!(
            "Microsoft no longer accepts this sign-in. Open Settings and sign in again."
        )),
        None => Err(request_problem(resp.status().as_u16())),
    }
}

fn get(tok: &Token, url: &str) -> Result<Value, Refusal> {
    let mut resp = agent()
        .get(at(url))
        .header("Authorization", &format!("Bearer {}", tok.access))
        .call()
        .map_err(unreachable)?;
    let status = resp.status().as_u16();
    let v = read_reply(&mut resp)?;
    if status >= 400 {
        return Err(problem(status, &v));
    }
    Ok(v)
}

fn get_all(tok: &Token, mut url: String) -> Result<Vec<Value>, Refusal> {
    get_all_limited(tok, &mut url, None)
}

/// Reads a collection, optionally stopping once `limit` items have arrived (no further pages).
fn get_all_limited(
    tok: &Token,
    url: &mut String,
    limit: Option<usize>,
) -> Result<Vec<Value>, Refusal> {
    let mut out = Vec::new();
    for_each_page(tok, url, |items| {
        out.extend(items.iter().cloned());
        if let Some(max) = limit.filter(|&max| out.len() >= max) {
            out.truncate(max);
            true
        } else {
            false
        }
    })?;
    Ok(out)
}

fn for_each_page(
    tok: &Token,
    url: &mut String,
    mut consume: impl FnMut(&[Value]) -> bool,
) -> Result<(), Refusal> {
    // a server that keeps sending next links (or the same one again) mustn't hold us forever
    const MAX_PAGES: usize = 100;
    let mut seen = std::collections::HashSet::new();
    for _ in 0..MAX_PAGES {
        if !seen.insert(url.clone()) {
            return Err(crate::tr!(
                "Microsoft repeated a page while listing items. Try again later."
            )
            .into());
        }
        let v = get(tok, url)?;
        let items = v["value"].as_array().ok_or_else(|| {
            crate::tr!("Microsoft sent an unexpected reply. Try again later.").to_string()
        })?;
        if consume(items) {
            return Ok(());
        }
        match v["@odata.nextLink"].as_str() {
            // the next page carries the sign-in too, so it may only go to Microsoft Graph
            Some(next) if is_graph(next, &tok.graph) => *url = next.to_string(),
            Some(_) => {
                return Err(
                    crate::tr!("Microsoft sent an unexpected reply. Try again later.").into(),
                );
            }
            None => return Ok(()),
        }
    }
    Err(crate::tr!("Microsoft sent too many pages for this list. Try again later.").into())
}

pub(crate) fn is_graph(url: &str, graph: &str) -> bool {
    #[cfg(feature = "test-driver")]
    if let Ok(fake) = std::env::var("LODG_TEST_MICROSOFT")
        && url.starts_with(&fake)
    {
        return true;
    }
    url.starts_with(&format!("{}/", graph.trim_end_matches("/v1.0")))
        || url.starts_with(&format!("{graph}/"))
}

/// An address from Microsoft that is safe to hand to the browser: only https.
fn web_address(url: &str) -> Result<String, String> {
    if url.starts_with("https://") {
        Ok(url.to_string())
    } else {
        Err(crate::tr!("OneDrive didn't return a web address."))
    }
}

pub(crate) fn enc(seg: &str) -> String {
    let mut s = String::new();
    for b in seg.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

pub(crate) fn drive_base(tok: &Token, drive_id: Option<&str>) -> String {
    match drive_id {
        Some(d) => format!("{}/drives/{}", tok.graph, enc(d)),
        None => format!("{}/me/drive", tok.graph),
    }
}

/// One file or folder a search found
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub name: String,
    /// Where it opens on the OneDrive website
    pub web_url: String,
    pub folder: bool,
    /// Its place in the drive, "Documents/Travel/Trip budget.xlsx" (empty if Microsoft didn't say)
    pub path: String,
    /// The folder it sits in, "Documents/Travel" ("" at the top; None if Microsoft didn't say,
    /// which SharePoint libraries' search results often don't)
    pub parent: Option<String>,
}

/// Looks for `query` in the names and contents of everything in the drive (Microsoft's own
/// search), best matches first.
pub fn search(
    tok: &Token,
    drive_id: Option<&str>,
    query: &str,
    limit: usize,
) -> Result<Vec<Hit>, String> {
    let url = format!(
        "{}/root/search(q='{}')?$select=name,webUrl,folder,parentReference&$top={limit}",
        drive_base(tok, drive_id),
        // a quote inside the query is written twice
        enc(&query.replace('\'', "''"))
    );
    let v = get(tok, &url)?;
    Ok(v["value"]
        .as_array()
        .map(|items| items.iter().filter_map(hit_from_item).take(limit).collect())
        .unwrap_or_default())
}

fn hit_from_item(item: &Value) -> Option<Hit> {
    let name = item["name"].as_str().filter(|n| !n.is_empty())?.to_string();
    let web_url = item["webUrl"].as_str()?.to_string();
    // "/drive/root:/Documents/Travel" (or "/drives/<id>/root:/…"): what follows "root:" is the
    // folder's place in the drive, with spaces and the like written as %20 etc.
    let parent = item["parentReference"]["path"]
        .as_str()
        .and_then(|p| p.split_once("root:"))
        .map(|(_, rest)| percent_decode(rest.trim_matches('/')));
    let path = match parent.as_deref() {
        None => String::new(),
        Some("") => name.clone(),
        Some(p) => format!("{p}/{name}"),
    };
    Some(Hit {
        name,
        web_url,
        folder: item["folder"].is_object(),
        path,
        parent,
    })
}

#[derive(Clone, Debug)]
pub struct Folder {
    pub name: String,
    pub has_children: bool,
    /// Everything inside it, in bytes, when OneDrive says
    pub size: Option<u64>,
    /// Another storage that's only connected to a Nextcloud server: it only syncs when it's ticked itself
    pub apart: bool,
    /// Somebody else's, added to "My files"
    pub shared: bool,
}

/// Lists the sub-folders of `path` ("/" for the top). A folder shared by someone else is in "My files" as a
/// shortcut: what's inside it is in the owner's drive, so when the path itself gives nothing it's read from there.
pub fn list_folders(
    tok: &Token,
    drive_id: Option<&str>,
    path: &str,
) -> Result<Vec<Folder>, String> {
    let base = drive_base(tok, drive_id);
    let p = path.trim_matches('/');
    let item = if p.is_empty() {
        format!("{base}/root")
    } else {
        format!(
            "{base}/root:/{}:",
            p.split('/').map(enc).collect::<Vec<_>>().join("/")
        )
    };
    let listed = folders_in(tok, &item);
    if p.is_empty() || listed.as_ref().is_ok_and(|f| !f.is_empty()) {
        return listed;
    }
    match shared_target(tok, &base, p) {
        Ok(Some(there)) => folders_in(tok, &there),
        _ => listed,
    }
}

/// Where a path at or inside a shortcut to a shared folder really is, as an address; None when it isn't in one.
fn shared_target(tok: &Token, base: &str, path: &str) -> Result<Option<String>, Refusal> {
    let parts: Vec<String> = path.split('/').map(enc).collect();
    for n in 1..=parts.len() {
        let above = parts[..n].join("/");
        // (from the top down, so a shortcut is met before anything inside it: an answer that fails ends the search)
        let item = match get(tok, &format!("{base}/root:/{above}?$select=id,remoteItem")) {
            Err(e) if e.not_found() => return Ok(None),
            other => other?,
        };
        if let Some(there) = remote_address(&tok.graph, &item, &parts[n..]) {
            return Ok(Some(there));
        }
    }
    Ok(None)
}

/// The item at a path at or inside a shortcut to a shared folder, by its ID in the owner's drive: whatever takes that
/// path later, this address stays the same item's. None when nothing is there.
fn shared_item(tok: &Token, base: &str, path: &str) -> Result<Option<String>, Refusal> {
    // (the top of a drive isn't inside anything)
    if path.is_empty() {
        return Ok(None);
    }
    let Some(there) = shared_target(tok, base, path)? else {
        return Ok(None);
    };
    let item = match get(tok, &format!("{there}?$select=id,remoteItem")) {
        Err(e) if e.not_found() => return Ok(None),
        other => other?,
    };
    let (Some(id), Some((drive, _))) = (item["id"].as_str(), there.split_once("/items/")) else {
        return Err(crate::tr!("Microsoft sent an unexpected reply. Try again later.").into());
    };
    // (the owner's own shortcut to yet another folder isn't the item it points at)
    if is_shortcut(&item) {
        return Ok(None);
    }
    Ok(Some(format!("{drive}/items/{}", enc(id))))
}

/// An item that only points at another one, in someone else's drive.
fn is_shortcut(item: &Value) -> bool {
    item["remoteItem"].is_object() && item["remoteItem"]["id"] != item["id"]
}

/// The address of `rest` inside the folder a shortcut points at.
fn remote_address(graph: &str, item: &Value, rest: &[String]) -> Option<String> {
    let remote = &item["remoteItem"];
    let drive = enc(remote["parentReference"]["driveId"].as_str()?);
    let id = enc(remote["id"].as_str()?);
    let there = format!("{graph}/drives/{drive}/items/{id}");
    Some(if rest.is_empty() {
        there
    } else {
        format!("{there}:/{}:", rest.join("/"))
    })
}

/// The folders directly inside the item at this address.
fn folders_in(tok: &Token, item: &str) -> Result<Vec<Folder>, String> {
    let mut url = format!("{item}/children?$select=name,folder,size,remoteItem&$top=999");
    let mut out = Vec::new();
    for_each_page(tok, &mut url, |items| {
        out.extend(items.iter().filter_map(folder_from_item));
        false
    })?;
    out.sort_by_key(|f| f.name.to_lowercase());
    Ok(out)
}

/// An item's folder details and size. A shortcut to a shared folder has them in `remoteItem`. None for a file.
pub fn folder_details(item: &Value) -> Option<(&Value, Option<u64>)> {
    let own = item.get("folder").filter(|f| f.is_object());
    let remote = &item["remoteItem"];
    let folder = own.or_else(|| remote.get("folder").filter(|f| f.is_object()))?;
    // (a shortcut's own size can be 0: the shared folder's is the real one)
    let size = remote["size"].as_u64().or(item["size"].as_u64());
    Some((folder, size))
}

/// Whether an item in "My files" is somebody else's: a shortcut to where it really is.
pub fn is_shared(item: &Value) -> bool {
    item["remoteItem"].is_object()
}

fn folder_from_item(item: &Value) -> Option<Folder> {
    let (folder, size) = folder_details(item)?;
    Some(Folder {
        name: item["name"].as_str().unwrap_or("").to_string(),
        has_children: folder["childCount"].as_u64().unwrap_or(1) > 0,
        size,
        shared: is_shared(item),
        apart: false,
    })
}

pub struct Quota {
    pub used: u64,
    pub total: u64,
    pub owner: String,
}

pub fn quota(tok: &Token, drive_id: Option<&str>) -> Result<Quota, String> {
    let v = get(
        tok,
        &format!(
            "{}?$select=quota,owner,driveType",
            drive_base(tok, drive_id)
        ),
    )?;
    let owner = v["owner"]["user"]["email"]
        .as_str()
        .or(v["owner"]["user"]["displayName"].as_str())
        .or(v["owner"]["group"]["displayName"].as_str())
        .unwrap_or("")
        .to_string();
    Ok(Quota {
        used: v["quota"]["used"].as_u64().unwrap_or(0),
        total: v["quota"]["total"].as_u64().unwrap_or(0),
        owner,
    })
}

/// The signed-in user's account type: "personal" or "business".
pub fn account_kind(tok: &Token) -> Result<String, String> {
    let v = get(tok, &format!("{}/me/drive?$select=driveType", tok.graph))?;
    Ok(if v["driveType"].as_str() == Some("personal") {
        "personal"
    } else {
        "business"
    }
    .into())
}

#[derive(Clone, Debug)]
pub struct Library {
    pub site: String,
    pub name: String,
    pub drive_id: String,
    pub web_url: String,
}

/// Finds document libraries on SharePoint sites matching `query` ("*" lists every site you can see).
/// Microsoft only returns sites the signed-in account is allowed to open.
pub fn find_libraries(tok: &Token, query: &str) -> Result<Vec<Library>, String> {
    let q = if query.trim().is_empty() {
        "*"
    } else {
        query.trim()
    };
    let mut url = format!(
        "{}/sites?search={}&$select=id,displayName&$top=50",
        tok.graph,
        enc(q)
    );
    // the best 30 matches are plenty to pick from; more would only slow the search down
    let sites = get_all_limited(tok, &mut url, Some(30))?;
    let mut out = Vec::new();
    let mut failed = None;
    for s in &sites {
        let Some(id) = s["id"].as_str() else { continue };
        let name = s["displayName"].as_str().unwrap_or("");
        match site_libraries(tok, id, name) {
            Ok(libs) => out.extend(libs),
            // a site can show up in search although the user can't open its libraries
            Err(e) if e.starts_with(&request_problem(403)) => {}
            // one broken site shouldn't hide the others; say why only if nothing worked
            Err(e) => failed = Some(crate::tr!("Couldn't check libraries on {}: {}", name, e)),
        }
    }
    if out.is_empty()
        && let Some(e) = failed
    {
        return Err(e);
    }
    Ok(out)
}

fn site_libraries(tok: &Token, site_id: &str, site_name: &str) -> Result<Vec<Library>, String> {
    let drives = get_all(
        tok,
        format!(
            "{}/sites/{}/drives?$select=id,name,webUrl",
            tok.graph,
            enc(site_id)
        ),
    )?;
    drives
        .iter()
        .map(|d| {
            Ok(Library {
                site: site_name.to_string(),
                name: d["name"].as_str().unwrap_or("").to_string(),
                drive_id: d["id"]
                    .as_str()
                    .ok_or_else(|| {
                        crate::tr!("Microsoft returned a library without an ID.").to_string()
                    })?
                    .to_string(),
                web_url: d["webUrl"].as_str().unwrap_or("").to_string(),
            })
        })
        .collect()
}

/// Splits a SharePoint address into (host, site path), e.g.
/// `https://contoso.sharepoint.com/sites/Team/Shared%20Documents/x` -> ("contoso.sharepoint.com", "/sites/Team").
/// The site path is empty for the root site.
pub fn parse_site_url(url: &str) -> Option<(String, String)> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if !host.contains('.') {
        return None;
    }
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let site = match segs.as_slice() {
        [kind, name, ..]
            if ["sites", "teams", "personal"].contains(&kind.to_lowercase().as_str()) =>
        {
            format!("/{kind}/{name}")
        }
        _ => String::new(),
    };
    Some((host.to_lowercase(), site))
}

/// Libraries of the site at a pasted address, plus the index of the library the address points
/// into, if it points into one.
pub fn libraries_at_url(tok: &Token, url: &str) -> Result<(Vec<Library>, Option<usize>), String> {
    let (host, path) = parse_site_url(url)
        .ok_or_else(|| {
            crate::tr!(
                "That doesn't look like a SharePoint address. Copy it from your browser's address bar — it starts with https://"
            )
            .to_string()
        })?;
    let site_url = if path.is_empty() {
        format!("{}/sites/{host}", tok.graph)
    } else {
        format!("{}/sites/{host}:{path}", tok.graph)
    };
    let site = get(tok, &format!("{site_url}?$select=id,displayName"))
        .map_err(|e| crate::tr!("Couldn't open that site with this account: {}", e.said))?;
    let id = site["id"]
        .as_str()
        .ok_or_else(|| crate::tr!("Microsoft didn't return the site.").to_string())?;
    let libs = site_libraries(tok, id, site["displayName"].as_str().unwrap_or(""))?;
    let wanted = percent_decode(url).to_lowercase();
    let pick = libs.iter().position(|l| {
        !l.web_url.is_empty() && url_within(&wanted, &percent_decode(&l.web_url).to_lowercase())
    });
    Ok((libs, pick))
}

/// True when `url` is `base` or somewhere below it (whole path segments, so /Model isn't /Models).
fn url_within(url: &str, base: &str) -> bool {
    let base = base.trim_end_matches('/');
    url.strip_prefix(base)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
}

fn percent_decode(s: &str) -> String {
    String::from_utf8_lossy(&crate::core::percent_decode(s)).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn microsoft_errors_are_actionable_and_do_not_expose_http_details() {
        assert!(request_problem(401).contains("sign in again"));
        assert!(request_problem(403).contains("doesn't have permission"));
        assert!(request_problem(404).contains("moved or deleted"));
        assert!(request_problem(429).contains("Try again in a minute"));
        assert!(request_problem(507).contains("storage is full"));
        assert!(!request_problem(401).contains("401"));
        let reply =
            serde_json::json!({"error": {"message": "Sharing is turned off for this site."}});
        assert_eq!(
            problem(403, &reply).said,
            format!(
                "{} (Microsoft says: Sharing is turned off for this site.)",
                request_problem(403)
            )
        );
        assert_eq!(problem(404, &Value::Null).said, request_problem(404));
    }

    #[test]
    fn site_urls() {
        let p = |u: &str| parse_site_url(u);
        assert_eq!(
            p(
                "https://Contoso.sharepoint.com/sites/Team/Shared%20Documents/Forms/AllItems.aspx?id=1"
            ),
            Some(("contoso.sharepoint.com".into(), "/sites/Team".into()))
        );
        assert_eq!(
            p("https://contoso.sharepoint.com/teams/x"),
            Some(("contoso.sharepoint.com".into(), "/teams/x".into()))
        );
        assert_eq!(
            p("https://contoso.sharepoint.com/"),
            Some(("contoso.sharepoint.com".into(), String::new()))
        );
        assert_eq!(p("contoso"), None);
        assert_eq!(p("Marketing"), None);
    }

    #[test]
    fn library_matching() {
        assert!(url_within(
            "https://x/sites/a/model/forms/allitems.aspx",
            "https://x/sites/a/model"
        ));
        assert!(url_within(
            "https://x/sites/a/model",
            "https://x/sites/a/model/"
        ));
        assert!(!url_within(
            "https://x/sites/a/models/forms",
            "https://x/sites/a/model"
        ));
    }

    #[test]
    fn a_shortcut_to_a_shared_folder_is_a_folder() {
        let shared = serde_json::json!({"name": "Shared Folder", "size": 0, "remoteItem": {
            "id": "ABC!12", "size": 500, "folder": {"childCount": 2}, "parentReference": {"driveId": "abc"}}});
        let f = folder_from_item(&shared).unwrap();
        assert!(f.shared);
        assert_eq!(
            (f.name.as_str(), f.has_children, f.size),
            ("Shared Folder", true, Some(500))
        );
        let own = serde_json::json!({"name": "Docs", "size": 5, "folder": {"childCount": 0}});
        assert!(!folder_from_item(&own).unwrap().shared);
        // a shared file isn't one
        let file = serde_json::json!({"name": "a.txt", "remoteItem": {"id": "x", "file": {}}});
        assert!(folder_from_item(&file).is_none());

        let top = format!("https://g/drives/abc/items/{}", enc("ABC!12"));
        assert_eq!(remote_address("https://g", &shared, &[]), Some(top.clone()));
        assert_eq!(
            remote_address("https://g", &shared, &["A".into(), "B%20C".into()]),
            Some(format!("{top}:/A/B%20C:"))
        );
        let own = serde_json::json!({"name": "Docs", "folder": {}});
        assert_eq!(remote_address("https://g", &own, &[]), None);
    }

    #[test]
    fn folder_pages_keep_only_folder_metadata() {
        let items = [
            serde_json::json!({"name": "notes.txt", "file": {"size": 8}}),
            serde_json::json!({"name": "Team", "folder": {"childCount": 3}}),
            serde_json::json!({"name": "Empty", "folder": {"childCount": 0}}),
        ];
        let folders: Vec<_> = items.iter().filter_map(folder_from_item).collect();
        assert_eq!(
            folders
                .iter()
                .map(|folder| (folder.name.as_str(), folder.has_children))
                .collect::<Vec<_>>(),
            [("Team", true), ("Empty", false)]
        );
    }

    #[test]
    fn decoding() {
        assert_eq!(percent_decode("Shared%20Documents%2"), "Shared Documents%2");
        assert_eq!(percent_decode("caf%C3%A9"), "café");
    }
}

pub fn human_size(b: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", units[i])
    }
}

fn item_url(tok: &Token, drive_id: Option<&str>, rel: &str) -> String {
    let p = rel.trim_matches('/');
    let base = drive_base(tok, drive_id);
    if p.is_empty() {
        format!("{base}/root")
    } else {
        format!(
            "{base}/root:/{}:",
            p.split('/').map(enc).collect::<Vec<_>>().join("/")
        )
    }
}

/// An item by its ID, as `find` found it: what's done to it can't reach another one that took its path since.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub address: String,
    /// It's someone else's, shared with me
    pub shared: bool,
}

/// The item at `rel` as it is now. A shortcut to a shared folder stands for that folder, and what's inside one is in
/// its owner's drive.
pub fn find(tok: &Token, drive_id: Option<&str>, rel: &str) -> Result<Place, String> {
    let base = drive_base(tok, drive_id);
    let url = format!("{}?$select=id,remoteItem", item_url(tok, drive_id, rel));
    let item = match get(tok, &url) {
        Err(e) if e.not_found() => {
            let address = shared_item(tok, &base, rel.trim_matches('/'))?.ok_or(e.said)?;
            return Ok(Place {
                address,
                shared: true,
            });
        }
        other => other?,
    };
    let shared = is_shortcut(&item);
    let address = if shared {
        remote_address(&tok.graph, &item, &[])
    } else {
        item["id"]
            .as_str()
            .map(|id| format!("{base}/items/{}", enc(id)))
    };
    Ok(Place {
        address: address
            .ok_or_else(|| crate::tr!("Microsoft sent an unexpected reply. Try again later."))?,
        shared,
    })
}

/// Lists something of the item that's already known, or of the one at `rel` when none is yet. Once found, it stays
/// known even if the list can't be read.
pub fn listed<T>(
    tok: &Token,
    drive_id: Option<&str>,
    rel: &str,
    known: Option<Place>,
    list: impl Fn(&Token, &Place) -> Result<T, String>,
) -> Result<(Place, Result<T, String>), String> {
    let place = match known {
        Some(place) => place,
        None => find(tok, drive_id, rel)?,
    };
    let list = list(tok, &place);
    Ok((place, list))
}

/// What to say when something couldn't be done to an item that `find` found. Gone is gone: it isn't looked for again.
fn undone(e: Refusal) -> String {
    if e.not_found() {
        crate::tr!("This file was replaced or deleted. Close this window and open it again.")
    } else {
        e.said
    }
}

/// Does `act` with the address of the item at `rel`. When OneDrive has nothing there and the path leads into a folder
/// someone shared, it's done with the item in the owner's drive instead. Any other refusal is final.
fn at_item<T>(
    tok: &Token,
    drive_id: Option<&str>,
    rel: &str,
    act: impl Fn(&str) -> Result<T, Refusal>,
) -> Result<T, String> {
    let missing = match act(&item_url(tok, drive_id, rel)) {
        Err(e) if e.not_found() => e,
        other => return Ok(other?),
    };
    match shared_item(tok, &drive_base(tok, drive_id), rel.trim_matches('/'))? {
        Some(theirs) => Ok(act(&theirs)?),
        None => Err(missing.said),
    }
}

/// The OneDrive website address for a file or folder (`rel` relative to the account's folder).
pub fn item_web_url(tok: &Token, drive_id: Option<&str>, rel: &str) -> Result<String, String> {
    at_item(tok, drive_id, rel, |item| {
        let v = get(tok, &format!("{item}?$select=webUrl"))?;
        Ok(web_address(v["webUrl"].as_str().unwrap_or(""))?)
    })
}

pub fn web_url(tok: &Token, drive_id: Option<&str>) -> Result<String, String> {
    item_web_url(tok, drive_id, "")
}

/// Pages of the OneDrive website the Windows app links to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WebPage {
    Home,
    RecycleBin,
    /// "Restore your OneDrive": roll everything back to an earlier time (personal accounts)
    Restore,
}

/// The SharePoint site a work, school or SharePoint library address belongs to: the address
/// without its last part (the library). None for a personal account's address.
fn sharepoint_site(library_url: &str) -> Option<String> {
    let rest = library_url.strip_prefix("https://")?;
    let host = rest.split('/').next()?;
    if !host.contains(".sharepoint.") {
        return None;
    }
    let trimmed = library_url.trim_end_matches('/');
    let (site, _library) = trimmed.rsplit_once('/')?;
    (site.len() > "https://".len() + host.len())
        .then(|| site.to_string())
        .or_else(|| Some(format!("https://{host}")))
}

/// The address of a page that is the same for every account of its kind, so no lookup is needed:
/// a personal account's recycle bin and restore page (its home page is its own address).
pub fn fixed_web_page(kind: &str, drive_id: Option<&str>, page: WebPage) -> Option<String> {
    if kind != "personal" || drive_id.is_some() || page == WebPage::Home {
        return None;
    }
    Some(web_page_for("", page))
}

/// The address of a page of the OneDrive website for an account.
pub fn web_page(tok: &Token, drive_id: Option<&str>, page: WebPage) -> Result<String, String> {
    let home = web_url(tok, drive_id)?;
    Ok(web_page_for(&home, page))
}

fn web_page_for(home: &str, page: WebPage) -> String {
    match (page, sharepoint_site(home)) {
        (WebPage::Home, _) => home.to_string(),
        (WebPage::RecycleBin, Some(site)) => format!("{site}/_layouts/15/RecycleBin.aspx"),
        // no restore page of its own for work or school: the recycle bin is where to start
        (WebPage::Restore, Some(site)) => format!("{site}/_layouts/15/RecycleBin.aspx"),
        (WebPage::RecycleBin, None) => "https://onedrive.live.com/?v=recyclebin".into(),
        (WebPage::Restore, None) => "https://onedrive.live.com/?v=restore".into(),
    }
}

#[cfg(test)]
mod page_tests {
    #[test]
    fn personal_recycle_bin_and_restore_need_no_lookup() {
        use super::{WebPage, fixed_web_page};
        assert_eq!(
            fixed_web_page("personal", None, WebPage::RecycleBin).as_deref(),
            Some("https://onedrive.live.com/?v=recyclebin")
        );
        assert_eq!(
            fixed_web_page("personal", None, WebPage::Restore).as_deref(),
            Some("https://onedrive.live.com/?v=restore")
        );
        // the home page is the account's own address
        assert_eq!(fixed_web_page("personal", None, WebPage::Home), None);
        // work, school and SharePoint addresses depend on the site
        assert_eq!(fixed_web_page("business", None, WebPage::RecycleBin), None);
        assert_eq!(
            fixed_web_page("sharepoint", Some("b!x"), WebPage::RecycleBin),
            None
        );
        assert_eq!(
            fixed_web_page("personal", Some("b!x"), WebPage::RecycleBin),
            None
        );
        // not known yet: look it up
        assert_eq!(fixed_web_page("", None, WebPage::RecycleBin), None);
    }

    #[test]
    fn search_results_read_the_way_microsoft_sends_them() {
        let personal = serde_json::json!({"name": "Trip budget.xlsx", "webUrl": "https://1drv.ms/x/abc",
            "parentReference": {"path": "/drive/root:/Documents/Travel%20plans"}});
        let h = hit_from_item(&personal).unwrap();
        assert_eq!(h.path, "Documents/Travel plans/Trip budget.xlsx");
        assert_eq!(h.parent.as_deref(), Some("Documents/Travel plans"));
        assert!(!h.folder);
        let business = serde_json::json!({"name": "Plans", "webUrl": "https://x.sharepoint.com/Plans", "folder": {"childCount": 2},
            "parentReference": {"path": "/drives/b!Ab12/root:"}});
        let h = hit_from_item(&business).unwrap();
        assert_eq!(
            (h.path.as_str(), h.parent.as_deref(), h.folder),
            ("Plans", Some(""), true)
        );
        // SharePoint often leaves the folder out: not known, so not "the top"
        let sharepoint = serde_json::json!({"name": "Minutes.docx", "webUrl": "https://x.sharepoint.com/m",
            "parentReference": {"driveId": "b!Ab12"}});
        let h = hit_from_item(&sharepoint).unwrap();
        assert_eq!((h.path.as_str(), h.parent), ("", None));
        // no web address or no name: nothing to open or show
        assert!(hit_from_item(&serde_json::json!({"name": "x"})).is_none());
        assert!(hit_from_item(&serde_json::json!({"webUrl": "https://x"})).is_none());
    }

    #[test]
    fn sharing_entries_read_the_way_microsoft_sends_them() {
        let list = serde_json::json!([
            {"id": "o", "roles": ["owner"], "grantedToV2": {"user": {"displayName": "Me"}}},
            {"id": "a", "roles": ["read"], "link": {"scope": "anonymous", "webUrl": "https://1drv.ms/x"},
             "expirationDateTime": "2026-12-01T00:00:00Z"},
            {"id": "b", "roles": ["write"], "grantedToV2": {"user": {"displayName": "Ann Lee", "email": "ann@example.com"}}},
            {"id": "c", "roles": ["read"], "grantedToIdentitiesV2": [{"siteUser": {"displayName": "Bo"}}],
             "inheritedFrom": {"path": "/drive/root:/Shared"}},
            {"id": "d", "roles": ["read"], "invitation": {"email": "cy@example.com"}},
            {"id": "", "roles": ["read"]}
        ]);
        let got: Vec<Access> = list
            .as_array()
            .unwrap()
            .iter()
            .filter_map(access_from)
            .collect();
        let who: Vec<&str> = got.iter().map(|a| a.who.as_str()).collect();
        assert_eq!(
            who,
            ["Anyone with the link", "Ann Lee", "Bo", "cy@example.com"]
        );
        assert!(!got[0].can_edit && got[1].can_edit);
        assert_eq!(got[0].expires.as_deref(), Some("2026-12-01T00:00:00Z"));
        assert!(got[2].inherited && !got[1].inherited);
    }

    use super::*;

    #[test]
    fn pages() {
        let b = "https://contoso-my.sharepoint.com/personal/jo_contoso_com/Documents";
        assert_eq!(
            web_page_for(b, WebPage::RecycleBin),
            "https://contoso-my.sharepoint.com/personal/jo_contoso_com/_layouts/15/RecycleBin.aspx"
        );
        let sp = "https://contoso.sharepoint.com/sites/Team/Shared%20Documents";
        assert_eq!(
            web_page_for(sp, WebPage::RecycleBin),
            "https://contoso.sharepoint.com/sites/Team/_layouts/15/RecycleBin.aspx"
        );
        let root = "https://contoso.sharepoint.com/Shared%20Documents";
        assert_eq!(
            web_page_for(root, WebPage::RecycleBin),
            "https://contoso.sharepoint.com/_layouts/15/RecycleBin.aspx"
        );
        let p = "https://onedrive.live.com/?cid=abc";
        assert!(web_page_for(p, WebPage::RecycleBin).starts_with("https://onedrive.live.com/"));
        assert_eq!(web_page_for(p, WebPage::Home), p);
    }
}

/// One saved version of a file, newest first in `versions`.
#[derive(Clone, Debug)]
pub struct Version {
    pub id: String,
    /// RFC 3339
    pub modified: String,
    pub size: u64,
    pub by: String,
}

/// A file's saved versions, newest (the current one) first.
pub fn versions(tok: &Token, file: &Place) -> Result<Vec<Version>, String> {
    let url = format!(
        "{}/versions?$select=id,lastModifiedDateTime,size,lastModifiedBy",
        file.address
    );
    let items = get_all(tok, url).map_err(|e| match e.status {
        // the file itself was just found, so it's its history that isn't open to this person
        Some(403 | 404) if file.shared => crate::tr!(
            "This file is shared with you, but you can't see its version history. Ask its owner for an older version."
        ),
        _ => undone(e),
    })?;
    let mut out: Vec<Version> = items
        .iter()
        .map(|v| Version {
            id: v["id"].as_str().unwrap_or("").to_string(),
            modified: v["lastModifiedDateTime"].as_str().unwrap_or("").to_string(),
            size: v["size"].as_u64().unwrap_or(0),
            by: v["lastModifiedBy"]["user"]["displayName"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        })
        .filter(|v| !v.id.is_empty())
        .collect();
    // RFC 3339 times in UTC sort as text
    out.sort_by(|a, b| b.modified.cmp(&a.modified));
    Ok(out)
}

fn version_url(file: &Place, id: &str) -> String {
    format!("{}/versions/{}", file.address, enc(id))
}

/// Saves an old version of a file to `dest`.
pub fn download_version(tok: &Token, file: &Place, id: &str, dest: &Path) -> Result<(), String> {
    if let Ok(meta) = std::fs::symlink_metadata(dest) {
        if meta.file_type().is_file() {
            return Ok(()); // a completed cached copy is safe to reuse
        }
        return Err(crate::tr!(
            "{} already exists and isn't a regular file.",
            dest.display()
        ));
    }
    let resp = agent()
        .get(at(&format!("{}/content", version_url(file, id))))
        .header("Authorization", &format!("Bearer {}", tok.access))
        .call()
        .map_err(unreachable)?;
    if resp.status().as_u16() >= 400 {
        return Err(undone(problem(resp.status().as_u16(), &Value::Null)));
    }
    static NEXT_DOWNLOAD: AtomicU64 = AtomicU64::new(0);
    let parent = dest
        .parent()
        .ok_or_else(|| crate::tr!("Couldn't find where to save that version."))?;
    let mut temp = None;
    for _ in 0..32 {
        let n = NEXT_DOWNLOAD.fetch_add(1, Ordering::Relaxed);
        // Keep the temporary component short even when the requested destination is at NAME_MAX.
        let path = parent.join(format!(".lodg-version-{}-{n}.tmp", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => {
                temp = Some((path, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(crate::tr!("Couldn't save it: {}", e)),
        }
    }
    let (temp_path, mut file) = temp.ok_or_else(|| {
        crate::tr!("Couldn't allocate a temporary file for that version download.").to_string()
    })?;
    let result = (|| {
        std::io::copy(&mut resp.into_body().into_reader(), &mut file)
            .map_err(|e| crate::tr!("The download stopped: {}", e))?;
        file.sync_all()
            .map_err(|e| crate::tr!("Couldn't finish saving that version: {}", e))?;
        drop(file);
        match crate::core::rename_noreplace(&temp_path, dest) {
            Ok(()) => Ok(()),
            // Another request completed this same version at the same time.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::symlink_metadata(dest).is_ok_and(|m| m.file_type().is_file()) {
                    Ok(())
                } else {
                    Err(crate::tr!(
                        "{} already exists and isn't a regular file.",
                        dest.display()
                    ))
                }
            }
            Err(e) => Err(crate::tr!("Couldn't finish saving that version: {}", e)),
        }
    })();
    let _ = std::fs::remove_file(&temp_path);
    result
}

/// Sends a POST and reads the reply; an empty reply (204) is fine.
fn post(tok: &Token, url: &str, body: Option<Value>) -> Result<Value, Refusal> {
    let req = agent()
        .post(at(url))
        .header("Authorization", &format!("Bearer {}", tok.access));
    let mut resp = match body {
        Some(b) => req.send_json(b),
        None => req.header("Content-Length", "0").send_empty(),
    }
    .map_err(unreachable)?;
    let status = resp.status().as_u16();
    if status == 204 {
        return Ok(Value::Null);
    }
    let v = read_reply(&mut resp).unwrap_or(Value::Null);
    if status >= 400 {
        return Err(problem(status, &v));
    }
    Ok(v)
}

/// Makes an old version the current one again (the current one becomes a version itself).
pub fn restore_version(tok: &Token, file: &Place, id: &str) -> Result<(), String> {
    post(
        tok,
        &format!("{}/restoreVersion", version_url(file, id)),
        None,
    )
    .map(|_| ())
    .map_err(undone)
}

/// One way a file or folder is shared: a link, or a person (or group) given access
#[derive(Clone, Debug, PartialEq)]
pub struct Access {
    pub id: String,
    /// "Anyone with the link", "People in your organization with the link", or who it is
    pub who: String,
    pub can_edit: bool,
    /// When it stops working (RFC 3339), if it does
    pub expires: Option<String>,
    /// Comes from a folder above: can only be removed there
    pub inherited: bool,
}

/// Everyone and every link that can open the item, except its owner. (Of someone else's item Microsoft may only list
/// the access that applies to this person.)
pub fn access(tok: &Token, item: &Place) -> Result<Vec<Access>, String> {
    let items = get_all(tok, format!("{}/permissions", item.address)).map_err(undone)?;
    Ok(items.iter().filter_map(access_from).collect())
}

fn access_from(p: &Value) -> Option<Access> {
    let roles: Vec<&str> = p["roles"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if roles.contains(&"owner") {
        return None;
    }
    let link = &p["link"];
    let who = if link.is_object() {
        match link["scope"].as_str() {
            Some("anonymous") => "Anyone with the link",
            Some("organization") => "People in your organization with the link",
            Some("users") => "Specific people with the link",
            _ => "A sharing link",
        }
        .to_string()
    } else {
        let named = |v: &Value| {
            ["user", "siteUser", "group", "siteGroup"]
                .iter()
                .find_map(|k| {
                    v[k]["displayName"]
                        .as_str()
                        .or(v[k]["email"].as_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                })
        };
        named(&p["grantedToV2"])
            .or_else(|| named(&p["grantedTo"]))
            .or_else(|| {
                p["grantedToIdentitiesV2"]
                    .as_array()
                    .and_then(|a| a.iter().find_map(named))
            })
            .or_else(|| p["invitation"]["email"].as_str().map(String::from))
            .unwrap_or_else(|| crate::tr!("Someone"))
    };
    Some(Access {
        id: p["id"].as_str().filter(|s| !s.is_empty())?.to_string(),
        who,
        can_edit: roles.contains(&"write"),
        expires: p["expirationDateTime"].as_str().map(String::from),
        inherited: p["inheritedFrom"].is_object(),
    })
}

/// Stops one link or person's access to the item.
pub fn remove_access(tok: &Token, item: &Place, id: &str) -> Result<(), String> {
    let url = format!("{}/permissions/{}", item.address, enc(id));
    let mut resp = agent()
        .delete(at(&url))
        .header("Authorization", &format!("Bearer {}", tok.access))
        .call()
        .map_err(unreachable)?;
    let status = resp.status().as_u16();
    if status < 400 {
        return Ok(());
    }
    let v = read_reply(&mut resp).unwrap_or(Value::Null);
    Err(undone(problem(status, &v)))
}

/// Shares a file or folder with particular people by email: they get an invitation and must
/// sign in to open it.
pub fn invite(
    tok: &Token,
    item: &Place,
    emails: &[String],
    edit: bool,
    message: &str,
) -> Result<(), String> {
    let recipients: Vec<Value> = emails
        .iter()
        .map(|e| serde_json::json!({ "email": e }))
        .collect();
    let mut body = serde_json::json!({
        "recipients": recipients,
        "requireSignIn": true,
        "sendInvitation": true,
        "roles": [if edit { "write" } else { "read" }],
    });
    if !message.trim().is_empty() {
        body["message"] = Value::String(message.trim().chars().take(2000).collect());
    }
    post(tok, &format!("{}/invite", item.address), Some(body))
        .map(|_| ())
        .map_err(undone)
}

/// Who a sharing link works for.
#[derive(Clone, Debug, PartialEq)]
pub enum LinkScope {
    Anyone,
    /// Until that day ("2027-01-31"), as the server gives every link a last one.
    AnyoneUntil(String),
    Organization,
}

/// Creates a sharing link, view-only or for editing. Personal accounts get "anyone with the
/// link"; work, school and SharePoint accounts only ever get "people in your organization".
/// When the account's kind isn't known yet it is looked up first: a failed organization link
/// doesn't prove an account is personal, so we never fall back to a public link.
pub fn create_link(
    tok: &Token,
    drive_id: Option<&str>,
    rel: &str,
    account_kind: &str,
    edit: bool,
) -> Result<(String, LinkScope), String> {
    let looked_up;
    let account_kind = match account_kind {
        "personal" | "business" | "sharepoint" => account_kind,
        _ => {
            looked_up = crate::graph::account_kind(tok).map_err(|e| {
                crate::tr!(
                    "Couldn't check what kind of account this is, so no link was made: {}",
                    e
                )
            })?;
            looked_up.as_str()
        }
    };
    let scopes: &[(&str, LinkScope)] = match account_kind {
        "personal" => &[("anonymous", LinkScope::Anyone)],
        _ => &[("organization", LinkScope::Organization)],
    };
    at_item(tok, drive_id, rel, |item| link_to(tok, item, scopes, edit))
}

fn link_to(
    tok: &Token,
    item: &str,
    scopes: &[(&str, LinkScope)],
    edit: bool,
) -> Result<(String, LinkScope), Refusal> {
    let url = format!("{item}/createLink");
    let mut last = Refusal::from(String::new());
    for (scope, kind) in scopes {
        let mut resp = agent()
            .post(at(&url))
            .header("Authorization", &format!("Bearer {}", tok.access))
            .send_json(serde_json::json!({
                "type": if edit { "edit" } else { "view" },
                "scope": scope
            }))
            .map_err(unreachable)?;
        let status = resp.status().as_u16();
        let v = read_reply(&mut resp)?;
        if status < 400
            && let Some(u) = v["link"]["webUrl"].as_str()
        {
            let u = web_address(u)?;
            // the service may quietly downgrade the scope, so trust what it reports
            let kind = match v["link"]["scope"].as_str() {
                Some("anonymous") => LinkScope::Anyone,
                Some(_) => LinkScope::Organization,
                None => kind.clone(),
            };
            return Ok((u, kind));
        }
        last = problem(status, &v);
    }
    Err(last)
}
