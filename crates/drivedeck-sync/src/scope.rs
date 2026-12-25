//! What syncs and what's left out: the ticked folders (sync_list), and the settings that skip names, sizes, and
//! hidden files. The same rules hold for both sides, so what's left out is never taken for deleted.

use crate::names::composed;
use drivedeck_core::core::{ClientConfig, is_everything, read_sync_list, sync_list_exclusion};
use drivedeck_core::rules::{skip_dir_matches, wildcard};
use std::path::Path;

/// Our own half-finished files.
pub const PART: &str = ".~dd-";
/// Where deleted files go on a server without a trash.
pub const DELETED: &str = "Deleted (DriveDeck)";
/// What marks this computer's version of a file that changed on both sides (as the OneDrive client writes it).
pub const COPY: &str = "-safeBackup-";
/// Left out as long as nothing else is set (the OneDrive client's own list).
const SKIP_FILE: &str = "~*|.~*|*.tmp|*.swp|*.partial";

#[derive(Clone, Debug, Default)]
pub struct Scope {
    /// Ticked folders and the user's own patterns; None: everything
    picks: Option<Vec<String>>,
    out: Vec<String>,
    /// Files at the very top sync although only some folders are ticked
    top_files: bool,
    skip_dir: String,
    skip_dir_strict: bool,
    skip_file: String,
    skip_hidden: bool,
    pub nosync: bool,
    /// In bytes; 0: any size
    max_size: u64,
    /// Storages mounted on the server that sync although they're only connected there
    outside: Vec<String>,
    /// Another service syncs the folder, too: what its program is still fetching is left alone
    pub guest: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum In {
    Yes,
    No,
    /// Only as the way to a ticked folder inside
    Through,
}

/// A * or ? that's really in a name, as our rules have it here: one that stands for nothing else.
fn own(name: &str) -> String {
    name.replace('*', "\u{F02A}").replace('?', "\u{F03F}")
}

/// The same for a rule as it's written, where a \ marks them. (See `as_rule` in core.)
fn own_rule(rule: &str) -> String {
    let r = rule.replace("\\*", "\u{F02A}").replace("\\?", "\u{F03F}");
    r.replace("\\s", " ")
}

fn within(path: &str, folder: &str) -> bool {
    path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|r| r.starts_with('/'))
}

/// The programs' own things, by whatever setting.
pub fn never_syncs(name: &str) -> bool {
    let ours = name.starts_with(PART) || name.starts_with(".Trash-");
    // (what Nextcloud's and ownCloud's own programs keep in a folder they sync)
    let theirs = [
        ".sync_",
        "._sync_",
        ".csync_journal.db",
        ".owncloudsync.log",
        ".nextcloudsync.log",
    ]
    .iter()
    .any(|p| name.starts_with(p));
    ours || theirs
}

impl Scope {
    pub fn load(confdir: &Path) -> std::io::Result<Self> {
        let cfg = ClientConfig::load(confdir);
        let mut s = Scope {
            top_files: cfg.get_bool("sync_root_files"),
            skip_dir: composed(&cfg.get_joined("skip_dir").unwrap_or_default()),
            skip_dir_strict: cfg.get_bool("skip_dir_strict_match"),
            skip_file: composed(&cfg.get_joined("skip_file").unwrap_or(SKIP_FILE.into())),
            skip_hidden: cfg.get_bool("skip_dotfiles"),
            nosync: cfg.get_bool("check_nosync"),
            max_size: cfg
                .get("skip_size")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0)
                .saturating_mul(1 << 20),
            outside: cfg
                .get("sync_external")
                .map(|v| {
                    v.split('|')
                        .map(|x| composed(x.trim().trim_matches('/')))
                        .collect()
                })
                .unwrap_or_default(),
            ..Scope::default()
        };
        s.outside.retain(|o| !o.is_empty());
        s.set_list(&read_sync_list(confdir)?);
        Ok(s)
    }

    #[cfg(test)]
    pub fn set_size(&mut self, n: u64) {
        self.max_size = n;
    }

    /// Everything that decides what syncs, as one text: when that's another one, what's remembered isn't the whole truth.
    pub fn text(&self) -> String {
        // (another service in the folder comes and goes: `Engine::load` sees to the few names that's about)
        let of = Scope {
            guest: false,
            ..self.clone()
        };
        format!("{of:?}")
    }

    /// Takes over a sync_list.
    pub fn set_list(&mut self, rules: &[String]) {
        (self.picks, self.out) = (None, Vec::new());
        let mut picks = Vec::new();
        // (a name that came from a Mac may have é as two letters: here, as on the server, it's always one)
        let rules: Vec<String> = rules.iter().map(|r| composed(r)).collect();
        for r in &rules {
            if let Some(out) = sync_list_exclusion(r) {
                self.out.push(own(out.trim_matches('/')));
            } else if let Some(p) = r.strip_prefix(['!', '-']) {
                self.out.push(own_rule(p.trim_end_matches('/')));
            } else {
                picks.push(match is_everything(r) {
                    true => "*".to_string(),
                    false => own_rule(r.trim_end_matches("/*").trim_end_matches('/')),
                });
            }
        }
        if !rules.is_empty() {
            self.picks = Some(picks);
        }
    }

    fn matches(rule: &str, path: &str) -> bool {
        if rule == "*" {
            return true;
        }
        if rule.contains(['*', '?']) {
            // (from the top with a slash, else any one name on the way)
            return match rule.strip_prefix('/') {
                Some(r) => {
                    let mut up = path;
                    loop {
                        if wildcard(r, up) {
                            return true;
                        }
                        match up.rsplit_once('/') {
                            Some((u, _)) => up = u,
                            None => return false,
                        }
                    }
                }
                None => path.split('/').any(|n| wildcard(rule, n)),
            };
        }
        match rule.strip_prefix('/') {
            Some(r) => within(path, r),
            None => within(path, rule) || path.split('/').any(|n| n == rule),
        }
    }

    fn left_out_name(&self, name: &str) -> bool {
        never_syncs(name) || self.skip_hidden && name.starts_with('.')
    }

    /// Whether a folder ("a/b") syncs. What's above it is taken to sync.
    pub fn folder(&self, path: &str) -> In {
        let name = path.rsplit('/').next().unwrap_or(path);
        if path == DELETED
            || self.left_out_name(name)
            || skip_dir_matches(&self.skip_dir, self.skip_dir_strict, path)
        {
            return In::No;
        }
        let path = &own(path)[..];
        if self
            .out
            .iter()
            .any(|r| match r.contains(['*', '?']) || r.starts_with('/') {
                true => Self::matches(r, path),
                false => within(path, r),
            })
        {
            return In::No;
        }
        let Some(picks) = &self.picks else {
            return In::Yes;
        };
        if picks.iter().any(|r| Self::matches(r, path)) {
            return In::Yes;
        }
        let on_the_way = picks
            .iter()
            .any(|r| r.strip_prefix('/').is_some_and(|r| within(r, path)));
        // (a pattern or a bare name can be anywhere below)
        let maybe = picks
            .iter()
            .any(|r| !r.starts_with('/') && r != "*" && !r.is_empty());
        match on_the_way || maybe {
            true => In::Through,
            false => In::No,
        }
    }

    /// Whether a file syncs whose folder is `folder`.
    pub fn file(&self, path: &str, size: u64, folder: In) -> bool {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        if is_copy(name)
            || self.guest && half_there(name)
            || self.left_out_name(name)
            || self.max_size > 0 && size > self.max_size
            || self
                .skip_file
                .split('|')
                .filter(|p| !p.trim().is_empty())
                .any(|p| {
                    wildcard(p, name)
                        || wildcard(p, path)
                        || p.strip_prefix('/').is_some_and(|p| wildcard(p, path))
                })
        {
            return false;
        }
        let path = &own(path)[..];
        if self
            .out
            .iter()
            .any(|r| r.contains(['*', '?']) && Self::matches(r, path))
        {
            return false;
        }
        match (folder, &self.picks) {
            (In::Yes, _) => !dir.is_empty() || self.picks.is_none() || self.top_files || self.all(),
            (In::Through, Some(picks)) => picks.iter().any(|r| r != "*" && Self::matches(r, path)),
            _ => false,
        }
    }

    fn all(&self) -> bool {
        self.picks.iter().flatten().any(|r| r == "*")
    }

    /// The synced folder itself.
    pub fn top(&self) -> In {
        match self.picks.is_none() || self.all() || self.top_files {
            true => In::Yes,
            false => In::Through,
        }
    }

    /// Whether the settings name such a storage, whatever is ticked.
    pub fn names_storage(&self, path: &str) -> bool {
        self.outside.iter().any(|o| within(path, o))
    }

    /// Whether a storage that's only connected to the server syncs: when it's named in the settings, or when it or
    /// something in it is ticked.
    pub fn storage(&self, path: &str) -> bool {
        let mine = own(path);
        self.outside
            .iter()
            .any(|o| within(path, o) || within(o, path))
            || self
                .picks
                .iter()
                .flatten()
                .filter_map(|r| r.strip_prefix('/'))
                .any(|r| within(r, &mine) && !r.contains(['*', '?']))
    }
}

/// What the OneDrive client ("a.txt.partial") or Nextcloud's own app (".a.txt.~1f2e") is still fetching.
fn half_there(name: &str) -> bool {
    name.ends_with(".partial") || name.starts_with('.') && name.contains(".~")
}

/// "name-host-safeBackup-0001.ext"
pub fn is_copy(name: &str) -> bool {
    name.rfind(COPY).is_some_and(|at| {
        let after = &name[at + COPY.len()..];
        let rest = after.trim_start_matches(|c: char| c.is_ascii_digit());
        rest.len() < after.len() && (rest.is_empty() || rest.starts_with('.'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_another_program_is_still_fetching() {
        let mut s = Scope::default();
        for name in ["a.txt.partial", ".a.txt.~1f2e"] {
            s.guest = false;
            assert!(s.file(name, 1, In::Yes), "{name}");
            s.guest = true;
            assert!(!s.file(name, 1, In::Yes), "{name}");
        }
        assert!(s.file("a.partial.txt", 1, In::Yes));
    }

    fn list(rules: &[&str]) -> Scope {
        let mut s = Scope {
            skip_file: SKIP_FILE.into(),
            ..Scope::default()
        };
        s.set_list(&rules.iter().map(|r| r.to_string()).collect::<Vec<_>>());
        s
    }

    #[test]
    fn everything_syncs_but_leftovers() {
        let s = list(&[]);
        assert_eq!((s.top(), s.folder("a/b")), (In::Yes, In::Yes));
        assert!(s.file("a.txt", 1, In::Yes) && s.file("a/.hidden", 1, In::Yes));
        for n in [
            "a/x.tmp",
            "~lock",
            ".~dd-1.part",
            "a-pc-safeBackup-0001.txt",
            ".sync_1f.db-wal",
        ] {
            assert!(!s.file(n, 1, In::Yes), "{n}");
        }
        assert!(s.file("my-safeBackup-notes.txt", 1, In::Yes));
        assert_eq!(s.folder(DELETED), In::No);
    }

    #[test]
    fn ticked_folders_and_the_way_to_them() {
        let mut s = list(&["!/A/B/C/*", "/A/B/*", "/D"]);
        assert_eq!(s.top(), In::Through);
        assert_eq!(
            ["A", "A/B", "A/B/x", "A/B/C", "A/B/C/d", "A/x", "D", "Dx"].map(|p| s.folder(p)),
            [
                In::Through,
                In::Yes,
                In::Yes,
                In::No,
                In::No,
                In::No,
                In::Yes,
                In::No
            ]
        );
        assert!(!s.file("top.txt", 1, In::Through) && !s.file("A/no.txt", 1, In::Through));
        assert!(s.file("A/B/yes.txt", 1, In::Yes));
        s.top_files = true;
        assert!(s.file("top.txt", 1, s.top()));
        assert_eq!(s.folder("E"), In::No);
    }

    #[test]
    fn a_connected_storage_waits_to_be_named() {
        let s = list(&[]);
        assert!(!s.storage("OneDrive"));
        assert!(list(&["/OneDrive/Work"]).storage("OneDrive"));
        assert!(!list(&["/OneDrive2"]).storage("OneDrive"));
        let s = Scope {
            outside: vec!["OneDrive".into()],
            ..list(&[])
        };
        assert!(s.storage("OneDrive") && !s.storage("Other"));
    }

    #[test]
    fn sizes_names_and_hidden_ones() {
        let s = Scope {
            max_size: 10,
            skip_hidden: true,
            skip_dir: "node_modules|/Old".into(),
            ..list(&[])
        };
        assert!(s.file("a", 10, In::Yes) && !s.file("a", 11, In::Yes) && !s.file(".a", 1, In::Yes));
        assert_eq!(
            ["x/node_modules", "Old", "x/Old", ".git"].map(|p| s.folder(p)),
            [In::No, In::No, In::Yes, In::No]
        );
    }
}
