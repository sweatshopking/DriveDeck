//! An account's files online, whichever service keeps them: what the windows, the tray, and the search ask for, told in the
//! same words for both.

use crate::core::{AccountInfo, Nextcloud};
use drivedeck_core::graph::{self, Access, Folder, Hit, LinkScope, Quota, Token, Version, WebPage};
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

    pub fn access(&self, rel: &str) -> Got<Vec<Access>> {
        match self {
            Microsoft { token, drive, .. } => graph::access(token, drive.as_deref(), rel),
            Cloud(a) => a.access(rel).map_err(words),
        }
    }

    pub fn remove_access(&self, rel: &str, id: &str) -> Got<()> {
        match self {
            Microsoft { token, drive, .. } => {
                graph::remove_access(token, drive.as_deref(), rel, id)
            }
            Cloud(a) => a.unshare(id).map_err(words),
        }
    }

    /// What went wrong, and who it isn't shared with yet.
    pub fn invite(
        &self,
        rel: &str,
        people: &[String],
        edit: bool,
        message: &str,
    ) -> Result<(), (String, Vec<String>)> {
        match self {
            Microsoft { token, drive, .. } => {
                graph::invite(token, drive.as_deref(), rel, people, edit, message)
                    .map_err(|e| (e, people.to_vec()))
            }
            Cloud(a) => each(people, |p| {
                a.share_with(rel, p, edit, message).map_err(words)
            }),
        }
    }

    /// The newest first; the first is the file as it is now.
    pub fn versions(&self, rel: &str) -> Got<Vec<Version>> {
        match self {
            Microsoft { token, drive, .. } => graph::versions(token, drive.as_deref(), rel),
            Cloud(a) => a.versions(rel).map_err(words),
        }
    }

    pub fn download_version(&self, rel: &str, id: &str, dest: &Path) -> Got<()> {
        match self {
            Microsoft { token, drive, .. } => {
                graph::download_version(token, drive.as_deref(), rel, id, dest)
            }
            Cloud(a) => a.save_version(rel, id, dest).map_err(words),
        }
    }

    pub fn restore_version(&self, rel: &str, id: &str) -> Got<()> {
        match self {
            Microsoft { token, drive, .. } => {
                graph::restore_version(token, drive.as_deref(), rel, id)
            }
            Cloud(a) => a
                .one(rel)
                .and_then(|e| a.restore_version(&e, id))
                .map_err(words),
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
