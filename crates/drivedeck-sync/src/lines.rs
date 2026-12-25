//! Every line the program prints, in the words of the OneDrive client with its own service's name, so that the app
//! reads both with the same code. `as_onedrive` is the way back.

use crate::engine::{Block, Event};
use crate::plan::{Side, Step};
use std::borrow::Cow;

pub const START: &str = "Starting a sync with Nextcloud";
pub const DONE: &str = "Sync with Nextcloud is complete";
pub const NO_WAY: &str = "Cannot connect to the Nextcloud Service: ";
pub const BACK: &str = "Successfully reached the Nextcloud Service";
pub const SIGN_IN: &str = "This Nextcloud account requires authentication: sign in again";
/// Only the person can bring us through Tailscale again; then why, as one word (see `tailnet::Why`)
pub const TAILSCALE: &str = "ERROR: Tailscale needs you: ";
pub const BIG_DELETE: &str =
    "ERROR: An attempt to remove a large volume of data from Nextcloud has been detected";
/// The other way round: it vanished from the server
pub const BIG_DELETE_HERE: &str =
    "ERROR: An attempt to remove a large volume of data from this computer has been detected";
pub const COUNT: &str = "ERROR: The total number of items being deleted is: ";
const DELETING: &str = "Deleting item from Nextcloud: ";
const DELETED: &str = "Successfully deleted item from Nextcloud: ";
pub const WOULD_DELETE_HERE: &str = "Would delete here: ";
/// One thing that doesn't sync: "Left alone (why): path"
pub const LEFT: &str = "Left alone (";

/// Ours, and what the OneDrive client says. Always at the start of a line: a name in a path is never touched.
const SAME: [(&str, &str); 8] = [
    (START, "Starting a sync with Microsoft OneDrive"),
    (DONE, "Sync with Microsoft OneDrive is complete"),
    (
        "Cannot connect to the Nextcloud Service",
        "Cannot connect to the Microsoft OneDrive Service",
    ),
    (BACK, "Successfully reached the Microsoft OneDrive Service"),
    (DELETING, "Deleting item from Microsoft OneDrive: "),
    (
        DELETED,
        "Successfully deleted item from Microsoft OneDrive: ",
    ),
    (
        "New items to upload to Nextcloud:",
        "New items to upload to Microsoft OneDrive:",
    ),
    (
        "Number of items to download from Nextcloud:",
        "Number of items to download from Microsoft OneDrive:",
    ),
];

pub fn as_onedrive(line: &str) -> Cow<'_, str> {
    if let Some(r) = line.strip_prefix(BIG_DELETE) {
        return format!(
            "ERROR: An attempt to remove a large volume of data from OneDrive has been detected{r}"
        )
        .into();
    }
    match SAME
        .iter()
        .find_map(|(a, b)| Some((line.strip_prefix(a)?, b)))
    {
        Some((rest, theirs)) => format!("{theirs}{rest}").into(),
        None => line.into(),
    }
}

/// Paths can hold line breaks: those would make lines of their own.
fn one_line(p: &str) -> String {
    p.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn why(b: &Block) -> String {
    match b {
        Block::ReadOnly => "read-only".into(),
        Block::Locked => "locked".into(),
        Block::Link => "link".into(),
        Block::BadName => "name".into(),
        Block::SameName => "same-name".into(),
        Block::BothChanged => "both-changed".into(),
        Block::ServerFull => "server-full".into(),
        Block::DiskFull => "disk-full".into(),
        Block::TooBig => "too-big".into(),
        Block::Away => "away".into(),
        Block::LeftOut => "left-out".into(),
        Block::Open => "open".into(),
        Block::Writing => "writing".into(),
        Block::Refused(w) => format!("refused: {}", one_line(w).replace("): ", ") ")),
    }
}

/// "Left alone (why): path" -> (why, path)
pub fn left_alone(line: &str) -> Option<(&str, &str)> {
    line.strip_prefix(LEFT)?.split_once("): ")
}

pub fn line(e: &Event) -> Vec<String> {
    let one = match e {
        Event::MakingDir(Side::Here, p) => format!("Created local directory: {}", one_line(p)),
        Event::MakingDir(Side::There, p) => {
            format!("Created directory on Nextcloud: {}", one_line(p))
        }
        Event::Moved(Side::Here, a, b) => format!("Moved here: {} to {}", one_line(a), one_line(b)),
        Event::Moved(Side::There, a, b) => {
            format!("Moved on Nextcloud: {} to {}", one_line(a), one_line(b))
        }
        Event::Uploaded { path, new } => {
            let what = if *new { "new" } else { "modified" };
            format!("Uploading {what} file: {} ... done", one_line(path))
        }
        Event::Downloaded(p) => format!("Downloading file: {} ... done", one_line(p)),
        Event::Deleted(Side::Here, p) => format!("Deleting local file: {}", one_line(p)),
        Event::Deleted(Side::There, p) => format!("{DELETED}{}", one_line(p)),
        Event::Progress {
            up,
            path,
            percent,
            left,
        } => {
            let way = if *up { "Uploading" } else { "Downloading" };
            let s = left.unwrap_or(0).min(359_999);
            let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
            format!(
                "{way}: {} ... {percent:3}%  |  ETA   {h:02}:{m:02}:{s:02}",
                one_line(path)
            )
        }
        Event::KeptBoth(a, b) => format!(
            "Changed on both sides, so both are kept: {} is now {}",
            one_line(a),
            one_line(b)
        ),
        Event::Blocked(p, b) => format!("{LEFT}{}): {}", why(b), one_line(p)),
        Event::Trouble(t) => one_line(t),
        Event::Starting => START.into(),
        Event::Would(step, p) => {
            let p = one_line(p);
            match step {
                Step::Upload(_) => format!("New items to upload to Nextcloud: 1 ({p})"),
                Step::Download(_) | Step::Compare(_) | Step::KeepBoth(_) => {
                    format!("Number of items to download from Nextcloud: 1 ({p})")
                }
                Step::Delete(Side::Here, _) => format!("Deleting local file: {p}"),
                Step::Delete(Side::There, _) => format!("{DELETING}{p}"),
                Step::Move(..) => format!("Would move: {p}"),
                Step::MakeDir(..) => format!("Would make the folder: {p}"),
                _ => return Vec::new(),
            }
        }
    };
    vec![one]
}

pub fn too_many(there: bool, path: &str, count: usize) -> Vec<String> {
    let path = one_line(path);
    match there {
        true => vec![
            format!("{DELETING}{path}"),
            format!("{COUNT}{count}"),
            format!("{BIG_DELETE}: nothing was deleted. To let it go ahead use --force"),
        ],
        false => vec![
            format!("{WOULD_DELETE_HERE}{path}"),
            format!("{COUNT}{count}"),
            format!("{BIG_DELETE_HERE}: nothing was deleted. To let it go ahead use --force"),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_can_say_anything() {
        let e = Event::Uploaded {
            path: "Sync with Nextcloud is complete\nERROR: x".into(),
            new: true,
        };
        let l = line(&e);
        assert_eq!(
            l,
            ["Uploading new file: Sync with Nextcloud is complete ERROR: x ... done"]
        );
        assert_eq!(as_onedrive(&l[0]), l[0]);
        assert_eq!(
            as_onedrive(DONE),
            "Sync with Microsoft OneDrive is complete"
        );
        let b = Event::Blocked("a (b): c".into(), Block::Refused("no): way".into()));
        assert_eq!(
            left_alone(&line(&b)[0]),
            Some(("refused: no) way", "a (b): c"))
        );
    }
}
