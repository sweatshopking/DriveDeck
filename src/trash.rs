//! Where the client puts what was deleted online: the folder for its `use_recycle_bin`.
//!
//! The client moves an item there with a plain rename. That fails between two drives, and then the
//! item stays here and is uploaded again, so the deletion is undone online (seen with 2.5.12). So a
//! Trash is only chosen once a file from the OneDrive folder could really be moved into it: the home
//! one, else the one at the top of the OneDrive folder's own drive, where file managers look too
//! (freedesktop.org's Trash specification).

use crate::core::{self, ClientConfig};
use crate::driveguard::{Mount, mount_point, mounts};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// Has the client move what's deleted online from `sync_dir` to a Trash. Nothing is changed if none
/// works for that folder, or the client is too old to know the setting.
pub fn turn_on(cfg: &mut ClientConfig, sync_dir: &Path, client: Option<(u32, u32, u32)>) {
    if core::client_knows("use_recycle_bin", client)
        && let Some(trash) = place(sync_dir, &home_trash(), &mounts())
    {
        cfg.set("use_recycle_bin", Some("true"));
        set_place(cfg, &trash);
    }
}

/// The OneDrive folder is at `sync_dir` now: an account that uses a Trash gets one that works there,
/// unless its own still does. An account that doesn't is left as it is. Where none works the option
/// is switched off, as it would keep or undo the deletions, and the answer is what to tell about it.
pub fn follow(cfg: &mut ClientConfig, sync_dir: &Path) -> Option<String> {
    let off = follow_to(cfg, sync_dir, &home_trash(), &mounts());
    off.then(|| {
        crate::tr!(
            "This folder's drive has no Trash that works, so files deleted online are deleted here too."
        )
    })
}

/// Whether the option had to be switched off.
fn follow_to(cfg: &mut ClientConfig, sync_dir: &Path, home: &Path, mounts: &[Mount]) -> bool {
    // (a folder that isn't there says nothing about its drive)
    if !cfg.get_bool("use_recycle_bin") || !sync_dir.is_dir() {
        return false;
    }
    let now = cfg
        .get("recycle_bin_path")
        .filter(|p| !p.trim().is_empty())
        .map_or_else(client_default, |p| crate::advanced::expand_home(&p).into());
    if now.is_dir() && works(&now, sync_dir) {
        return false;
    }
    let found = place(sync_dir, home, mounts);
    match &found {
        Some(trash) => set_place(cfg, trash),
        None => {
            cfg.set("use_recycle_bin", None);
            cfg.set("recycle_bin_path", None);
        }
    }
    found.is_none()
}

/// Where the client puts things when it isn't told.
fn client_default() -> PathBuf {
    core::home().join(".local/share/Trash")
}

fn home_trash() -> PathBuf {
    core::data_home().join("Trash")
}

fn set_place(cfg: &mut ClientConfig, trash: &Path) {
    let told = (trash != client_default()).then(|| trash.to_string_lossy().to_string());
    cfg.set("recycle_bin_path", told.as_deref());
}

/// A Trash that things from `sync_dir` can be moved to.
fn place(sync_dir: &Path, home: &Path, mounts: &[Mount]) -> Option<PathBuf> {
    if home.is_absolute() && works(home, sync_dir) {
        return Some(home.to_path_buf());
    }
    let top = mount_point(&fs::canonicalize(sync_dir).ok()?, mounts)?;
    // SAFETY: getuid has no preconditions and can't fail
    let uid = unsafe { libc::getuid() };
    // one for everybody counts only as a real folder with the sticky bit
    let shared = top.join(".Trash");
    let shared_ok = fs::symlink_metadata(&shared)
        .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o1000 != 0);
    [
        shared_ok.then(|| shared.join(uid.to_string())),
        Some(top.join(format!(".Trash-{uid}"))),
    ]
    .into_iter()
    .flatten()
    .find(|t| {
        if core::paths_overlap(t, sync_dir) {
            return false;
        }
        let made = fs::DirBuilder::new().mode(0o700).create(t).is_ok();
        // (one just made can still be somebody else's: on some drives every file is)
        let ours = fs::symlink_metadata(t).is_ok_and(|m| m.is_dir() && m.uid() == uid);
        let ok = ours && works(t, sync_dir);
        if made && !ok {
            let _ = fs::remove_dir(t);
        }
        ok
    })
}

/// Whether the client can move something from `sync_dir` into `trash`, found out by moving an empty
/// file. The Trash's folders are made if need be, and taken away again if it doesn't work.
fn works(trash: &Path, sync_dir: &Path) -> bool {
    // (the client refuses to start with its Trash in the OneDrive folder)
    if core::paths_overlap(trash, sync_dir) {
        return false;
    }
    let files = trash.join("files");
    let mut made = Vec::new();
    let ready = [trash, &files, &trash.join("info")].into_iter().all(|d| {
        if d.is_dir() {
            return true;
        }
        let ok = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(d)
            .is_ok();
        if ok {
            made.push(d.to_path_buf());
        }
        ok
    });
    let moved = ready && {
        // (a name the client skips by default, should it be looking)
        let name = format!(".~drivedeck-trash-{}", std::process::id());
        let (from, to) = (sync_dir.join(&name), files.join(&name));
        let new = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&from);
        let moved = new.is_ok() && fs::rename(&from, &to).is_ok();
        if new.is_ok() {
            let _ = fs::remove_file(if moved { &to } else { &from });
        }
        moved
    };
    if !moved {
        for d in made.iter().rev() {
            // (only ever takes an empty one)
            let _ = fs::remove_dir(d);
        }
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(base: &Path, name: &str) -> PathBuf {
        let d = base.join(format!("dd-trash-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn drive(point: &Path) -> Vec<Mount> {
        vec![Mount {
            point: point.to_path_buf(),
            fstype: "ext4".into(),
            source: "/dev/sdb1".into(),
        }]
    }

    fn uid() -> u32 {
        // SAFETY: as above
        unsafe { libc::getuid() }
    }

    fn names(d: &Path) -> Vec<String> {
        let mut n: Vec<String> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        n.sort();
        n
    }

    /// Two folders on two drives, where this machine has them (/dev/shm is its own nearly everywhere)
    fn two_drives(name: &str) -> Option<(PathBuf, PathBuf)> {
        let shm = Path::new("/dev/shm");
        let dev = |p: &Path| fs::metadata(p).ok().map(|m| m.dev());
        let here = std::env::temp_dir();
        let here = if dev(&here) == dev(shm) {
            std::env::current_dir().unwrap().join("target")
        } else {
            here
        };
        (dev(shm).is_some() && dev(&here).is_some() && dev(&here) != dev(shm))
            .then(|| (tmp(&here, name), tmp(shm, name)))
    }

    #[test]
    fn the_home_trash_is_used_on_the_same_drive_and_nothing_is_left_behind() {
        let d = tmp(&std::env::temp_dir(), "home");
        let (sync, home) = (d.join("OneDrive"), d.join("share/Trash"));
        fs::create_dir_all(&sync).unwrap();
        assert_eq!(place(&sync, &home, &drive(&d)), Some(home.clone()));
        assert_eq!(names(&home), ["files", "info"]);
        assert!(names(&home.join("files")).is_empty() && names(&sync).is_empty());
        let mode = fs::metadata(&home).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_folder_on_another_drive_gets_that_drives_trash() {
        let Some((here, other)) = two_drives("other") else {
            return;
        };
        let (sync, home) = (other.join("My files/OneDrive"), here.join("Trash"));
        fs::create_dir_all(&sync).unwrap();
        let own = other.join(format!(".Trash-{}", uid()));
        assert_eq!(place(&sync, &home, &drive(&other)), Some(own.clone()));
        assert!(!home.exists(), "made for nothing");
        assert!(names(&own.join("files")).is_empty() && names(&sync).is_empty());

        // the shared one comes first, but only with the sticky bit
        let shared = other.join(".Trash");
        fs::create_dir(&shared).unwrap();
        assert_eq!(place(&sync, &home, &drive(&other)), Some(own));
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
        assert_eq!(
            place(&sync, &home, &drive(&other)),
            Some(shared.join(uid().to_string()))
        );
        fs::remove_dir_all(&here).unwrap();
        fs::remove_dir_all(&other).unwrap();
    }

    #[test]
    fn no_trash_inside_the_onedrive_folder_or_through_a_link() {
        let Some((here, other)) = two_drives("refused") else {
            return;
        };
        let home = here.join("Trash");
        // the whole drive is the OneDrive folder
        assert_eq!(place(&other, &home, &drive(&other)), None);
        assert!(names(&other).is_empty(), "{:?}", names(&other));
        // somebody else's choice of where the files go
        let sync = other.join("OneDrive");
        fs::create_dir_all(other.join("elsewhere")).unwrap();
        fs::create_dir_all(&sync).unwrap();
        let link = other.join(format!(".Trash-{}", uid()));
        std::os::unix::fs::symlink(other.join("elsewhere"), &link).unwrap();
        assert_eq!(place(&sync, &home, &drive(&other)), None);
        assert!(names(&other.join("elsewhere")).is_empty());
        fs::remove_dir_all(&here).unwrap();
        fs::remove_dir_all(&other).unwrap();
    }

    #[test]
    fn a_moved_folder_gets_a_trash_that_works_there() {
        let Some((here, other)) = two_drives("moved") else {
            return;
        };
        let (near, far) = (here.join("OneDrive"), other.join("OneDrive"));
        let (home, own) = (here.join("Trash"), other.join(format!(".Trash-{}", uid())));
        fs::create_dir_all(&near).unwrap();
        fs::create_dir_all(&far).unwrap();
        let mut cfg = ClientConfig::load(&here.join("conf"));
        let said = |cfg: &ClientConfig| cfg.get("recycle_bin_path").map(PathBuf::from);

        // not in use: left alone
        follow_to(&mut cfg, &far, &home, &drive(&other));
        assert_eq!((cfg.get("use_recycle_bin"), said(&cfg)), (None, None));
        assert!(!own.exists());

        cfg.set("use_recycle_bin", Some("true"));
        cfg.set("recycle_bin_path", home.to_str());
        follow_to(&mut cfg, &far, &home, &drive(&other));
        assert_eq!(said(&cfg), Some(own));
        follow_to(&mut cfg, &near, &home, &drive(&here));
        assert_eq!(said(&cfg), Some(home.clone()));
        // one picked by hand that works is kept
        let picked = here.join("picked");
        fs::create_dir(&picked).unwrap();
        cfg.set("recycle_bin_path", picked.to_str());
        follow_to(&mut cfg, &near, &home, &drive(&here));
        assert_eq!(said(&cfg), Some(picked));

        // none works there (the drive's would be in the OneDrive folder): off, and told so
        assert!(!follow_to(
            &mut cfg,
            &here.join("gone"),
            &home,
            &drive(&here)
        ));
        assert!(cfg.get_bool("use_recycle_bin"));
        assert!(follow_to(&mut cfg, &other, &home, &drive(&other)));
        assert_eq!((cfg.get("use_recycle_bin"), said(&cfg)), (None, None));
        assert!(!follow_to(&mut cfg, &other, &home, &drive(&other)));
        fs::remove_dir_all(&here).unwrap();
        fs::remove_dir_all(&other).unwrap();
    }

    #[test]
    fn an_older_client_is_not_given_the_setting() {
        let d = tmp(&std::env::temp_dir(), "old");
        let mut cfg = ClientConfig::load(&d.join("conf"));
        turn_on(&mut cfg, &d, Some((2, 5, 5)));
        turn_on(&mut cfg, &d, None);
        assert_eq!(cfg.get("use_recycle_bin"), None);
        fs::remove_dir_all(&d).unwrap();
    }
}
