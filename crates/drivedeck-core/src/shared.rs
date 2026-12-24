//! One folder that more than one service syncs: who else keeps a folder on this computer in sync.

use crate::core::{ClientConfig, config_home};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    OneDrive,
    Nextcloud,
    /// Nextcloud's own app, with whatever account
    NextcloudApp,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Other {
    pub by: By,
    pub dir: PathBuf,
    /// Where its settings are
    pub confdir: PathBuf,
}

/// Everything else that syncs `dir`, a folder in it, or one that it's in. `me`: the settings folder of who asks.
pub fn others(dir: &Path, me: &Path) -> Vec<Other> {
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let dir = real(dir);
    let mut all = all();
    all.retain(|o| {
        let at = real(&o.dir);
        o.confdir != me && (at.starts_with(&dir) || dir.starts_with(&at))
    });
    all
}

fn all() -> Vec<Other> {
    let mut all = Vec::new();
    let mut add = |by, confdir: PathBuf| {
        let known = all.iter().any(|o: &Other| o.confdir == confdir);
        if !known && confdir.join("config").exists() {
            let dir = ClientConfig::load(&confdir).sync_dir();
            all.push(Other { by, dir, confdir });
        }
    };
    let inside = |d: &Path| {
        let found = std::fs::read_dir(d).into_iter().flatten().flatten();
        found.map(|e| e.path()).collect::<Vec<_>>()
    };
    let onedrive = |p: &Path| {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        name.starts_with("onedrive")
    };
    for d in inside(&config_home()).into_iter().filter(|d| onedrive(d)) {
        add(By::OneDrive, d);
    }
    for unit in inside(&config_home().join("systemd/user")) {
        let text = std::fs::read_to_string(&unit)
            .ok()
            .filter(|_| onedrive(&unit));
        if let Some(d) = text.as_deref().and_then(confdir_in) {
            add(By::OneDrive, d);
        }
    }
    for d in inside(&crate::nextcloud::dir()) {
        add(By::Nextcloud, d);
    }
    all.extend(
        crate::nextcloud::app_folders()
            .into_iter()
            .map(|dir| Other {
                by: By::NextcloudApp,
                confdir: PathBuf::new(),
                dir,
            }),
    );
    all
}

/// The settings folder that a systemd unit gives the OneDrive client.
fn confdir_in(unit: &str) -> Option<PathBuf> {
    let line = unit
        .lines()
        .find(|l| l.trim_start().starts_with("ExecStart="))?;
    let rest = line
        .split_once("--confdir")?
        .1
        .trim_start_matches(['=', ' ']);
    let end = match rest.chars().next()? {
        q @ ('"' | '\'') => return Some(home_in(rest[1..].split(q).next()?)),
        _ => rest.find(char::is_whitespace).unwrap_or(rest.len()),
    };
    Some(home_in(rest[..end].trim_end_matches(['"', '\''])))
}

fn home_in(p: &str) -> PathBuf {
    let home = crate::core::home();
    let p = p.replace("%h", &home.to_string_lossy()).replace("%%", "%");
    crate::core::expand_tilde(&p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_unit() {
        let of = |s: &str| confdir_in(&format!("[Service]\nExecStart={s}\n"));
        let at = |s: &str| Some(PathBuf::from(s));
        assert_eq!(
            of("/usr/bin/onedrive --monitor --confdir=/a/b -v"),
            at("/a/b")
        );
        assert_eq!(
            of("/usr/bin/onedrive --monitor --confdir \"/a/b c\""),
            at("/a/b c")
        );
        assert_eq!(
            of("/usr/bin/onedrive --monitor \"--confdir=/a/b\""),
            at("/a/b")
        );
        assert_eq!(of("/usr/bin/onedrive --monitor"), None);
        let h = crate::core::home().join(".config/onedrive-x");
        assert_eq!(of("onedrive --confdir=%h/.config/onedrive-x"), Some(h));
    }
}
