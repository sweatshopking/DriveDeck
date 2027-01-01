//! An account's files online, whichever service keeps them: what the windows, the tray, and the search ask for, told in the
//! same words for both.

use crate::core::{AccountInfo, Nextcloud};
use drivedeck_core::graph::{
    self, Access, Folder, Hit, LinkScope, Place, Quota, Token, Version, WebPage,
};
use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub enum Online {
    Microsoft {
        token: Token,
        drive: Option<String>,
        kind: String,
    },
    Nextcloud(Nextcloud),
}
use Online::{Microsoft, Nextcloud as Cloud};

/// The one file or folder that something is done to.
#[derive(Clone, Debug, PartialEq)]
pub enum Spot {
    /// By its ID, so that nothing is done to another one that took its path since
    Microsoft(Place),
    /// By its path in the account's folder
    Nextcloud(String),
}

impl Spot {
    /// Somebody else's, and only they know all of who has access.
    pub fn shared(&self) -> bool {
        matches!(self, Spot::Microsoft(p) if p.shared)
    }

    /// Tells a file's old versions from those of another one with the same name: a OneDrive numbers them "1.0", "2.0",
    /// and so on in every file (that's known of the shared ones only, so that the copies of all others keep the names
    /// they have had), and a Nextcloud names them by their date alone.
    pub fn tells_apart(&self) -> &str {
        match self {
            Spot::Microsoft(p) if p.shared => &p.address,
            Spot::Microsoft(_) => "",
            Spot::Nextcloud(rel) => rel,
        }
    }
}

/// (It can't happen: a spot is only used with the account that it's from.)
fn elsewhere() -> String {
    crate::tr!("This file was replaced or deleted. Close this window and open it again.")
}

type Got<T> = Result<T, String>;

fn words(e: drivedeck_core::cloud::No) -> String {
    e.words
}

impl Online {
    pub fn of(acc: &AccountInfo) -> Got<Self> {
        if acc.is_nextcloud() {
            return acc.nextcloud().map(Cloud);
        }
        Ok(Microsoft {
            token: graph::token(&acc.confdir)?,
            drive: acc.drive_id.clone(),
            kind: acc.kind.clone(),
        })
    }

    /// Whether it can still be used, or has to be made again.
    pub fn fresh(&self) -> bool {
        match self {
            Microsoft { token, .. } => token.expires > Instant::now() + Duration::from_secs(30),
            // (DriveDeck Photos may have signed in again: reading it costs nothing)
            Cloud(_) => false,
        }
    }

    /// For what only Microsoft has.
    pub fn microsoft(&self) -> Got<&Token> {
        match self {
            Microsoft { token, .. } => Ok(token),
            Cloud(_) => Err(crate::tr!("Nextcloud doesn't have that.")),
        }
    }

    pub fn quota(&self) -> Got<Quota> {
        match self {
            Microsoft { token, drive, .. } => graph::quota(token, drive.as_deref()),
            Cloud(a) => a.quota().map_err(words),
        }
    }

    /// "personal", "business", or "nextcloud".
    pub fn kind(&self) -> Got<String> {
        match self {
            Microsoft { token, .. } => graph::account_kind(token),
            Cloud(_) => Ok("nextcloud".into()),
        }
    }

    /// The folders right in one ("/" for the top).
    pub fn folders(&self, path: &str) -> Got<Vec<Folder>> {
        match self {
            Microsoft { token, drive, .. } => graph::list_folders(token, drive.as_deref(), path),
            Cloud(a) => {
                let all = a.folders(path.trim_matches('/')).map_err(words)?;
                Ok(all.into_iter().map(|(f, _)| f).collect())
            }
        }
    }

    pub fn search(&self, query: &str, most: usize) -> Got<Vec<Hit>> {
        match self {
            Microsoft { token, drive, .. } => graph::search(token, drive.as_deref(), query, most),
            Cloud(a) => a.search(query, most).map_err(words),
        }
    }

    /// Where a file or folder is in a browser (`rel` in the account's folder, "" for the top).
    pub fn item_page(&self, rel: &str) -> Got<String> {
        match self {
            Microsoft { token, drive, .. } => graph::item_web_url(token, drive.as_deref(), rel),
            Cloud(a) if rel.is_empty() => Ok(a.home_page()),
            Cloud(a) => a.one(rel).map(|e| a.page_of(&e.id)).map_err(words),
        }
    }

    pub fn page(&self, page: WebPage) -> Got<String> {
        match self {
            Microsoft { token, drive, .. } => graph::web_page(token, drive.as_deref(), page),
            Cloud(a) => Ok(match page {
                WebPage::RecycleBin => a.bin_page(),
                WebPage::Home | WebPage::Restore => a.home_page(),
            }),
        }
    }

    // ---- one file or folder ----

    pub fn link(&self, rel: &str, edit: bool) -> Got<(String, LinkScope)> {
        match self {
            Microsoft { token, drive, kind } => {
                graph::create_link(token, drive.as_deref(), rel, kind, edit)
            }
            Cloud(a) => a.shared_link(rel, edit).map_err(words),
        }
    }

    pub fn find(&self, rel: &str) -> Got<Spot> {
        match self {
            Microsoft { token, drive, .. } => {
                graph::find(token, drive.as_deref(), rel).map(Spot::Microsoft)
            }
            Cloud(_) => Ok(Spot::Nextcloud(rel.into())),
        }
    }

    /// Lists something of what's already known, or of what's at `rel` when nothing is yet. Once found, it stays known
    /// even if the list can't be read.
    pub fn listed<T>(
        &self,
        rel: &str,
        known: Option<Spot>,
        list: impl Fn(&Self, &Spot) -> Got<T>,
    ) -> Got<(Spot, Got<T>)> {
        let spot = match known {
            Some(spot) => spot,
            None => self.find(rel)?,
        };
        let list = list(self, &spot);
        Ok((spot, list))
    }

    pub fn access(&self, of: &Spot) -> Got<Vec<Access>> {
        match (self, of) {
            (Microsoft { token, .. }, Spot::Microsoft(p)) => graph::access(token, p),
            (Cloud(a), Spot::Nextcloud(rel)) => a.access(rel).map_err(words),
            _ => Err(elsewhere()),
        }
    }

    pub fn remove_access(&self, of: &Spot, id: &str) -> Got<()> {
        match (self, of) {
            (Microsoft { token, .. }, Spot::Microsoft(p)) => graph::remove_access(token, p, id),
            (Cloud(a), Spot::Nextcloud(_)) => a.unshare(id).map_err(words),
            _ => Err(elsewhere()),
        }
    }

    /// What went wrong, and who it isn't shared with yet.
    pub fn invite(
        &self,
        to: &Spot,
        people: &[String],
        edit: bool,
        message: &str,
    ) -> Result<(), (String, Vec<String>)> {
        match (self, to) {
            (Microsoft { token, .. }, Spot::Microsoft(p)) => {
                graph::invite(token, p, people, edit, message).map_err(|e| (e, people.to_vec()))
            }
            (Cloud(a), Spot::Nextcloud(rel)) => each(people, |p| {
                a.share_with(rel, p, edit, message).map_err(words)
            }),
            _ => Err((elsewhere(), people.to_vec())),
        }
    }

    /// The newest first; the first is the file as it is now.
    pub fn versions(&self, of: &Spot) -> Got<Vec<Version>> {
        match (self, of) {
            (Microsoft { token, .. }, Spot::Microsoft(p)) => graph::versions(token, p),
            (Cloud(a), Spot::Nextcloud(rel)) => a.versions(rel).map_err(words),
            _ => Err(elsewhere()),
        }
    }

    pub fn download_version(&self, of: &Spot, id: &str, dest: &Path) -> Got<()> {
        match (self, of) {
            (Microsoft { token, .. }, Spot::Microsoft(p)) => {
                graph::download_version(token, p, id, dest)
            }
            (Cloud(a), Spot::Nextcloud(rel)) => a.save_version(rel, id, dest).map_err(words),
            _ => Err(elsewhere()),
        }
    }

    pub fn restore_version(&self, of: &Spot, id: &str) -> Got<()> {
        match (self, of) {
            (Microsoft { token, .. }, Spot::Microsoft(p)) => graph::restore_version(token, p, id),
            (Cloud(a), Spot::Nextcloud(rel)) => a
                .one(rel)
                .and_then(|e| a.restore_version(&e, id))
                .map_err(words),
            _ => Err(elsewhere()),
        }
    }
}

/// One after the other, all of them.
fn each(
    people: &[String],
    mut share: impl FnMut(&str) -> Got<()>,
) -> Result<(), (String, Vec<String>)> {
    let (mut done, mut left, mut why) = (Vec::new(), Vec::new(), Vec::<String>::new());
    for p in people {
        match share(p) {
            Ok(()) => done.push(p.clone()),
            Err(e) => {
                left.push(p.clone());
                if !why.contains(&e) {
                    why.push(e);
                }
            }
        }
    }
    let why = why.join(" ");
    match (left.is_empty(), done.is_empty()) {
        (true, _) => Ok(()),
        (_, true) => Err((why, left)),
        _ => {
            let text = crate::tr!(
                "Shared with {}, but not with {}: {}",
                done.join(", "),
                left.join(", "),
                why
            );
            Err((text, left))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_that_fails_doesnt_stop_the_others() {
        let all = ["a", "b", "c", "d"].map(String::from);
        let mut asked = Vec::new();
        let r = each(&all, |p| {
            asked.push(p.to_string());
            match p {
                "b" | "c" => Err("Nobody.".into()),
                _ => Ok(()),
            }
        });
        let (text, left) = r.unwrap_err();
        assert_eq!(asked, all);
        assert_eq!(left, ["b", "c"]);
        assert_eq!(text, "Shared with a, d, but not with b, c: Nobody.");
        assert!(each(&all, |_| Ok(())).is_ok());
    }
}
