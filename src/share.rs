//! File-manager actions: copy a sharing link for a synced file, or open it online.
//! Also desktop notifications and clipboard helpers shared with the tray.

use std::cmp::Reverse;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::core::{self, AppSettings};
use crate::graph;
use crate::service::Online;

/// Sends a desktop notification.
pub fn notify(summary: &str, body: &str) {
    crate::dbus::notify(core::APP_NAME, core::APP_ID, summary, body);
}

/// Puts text on the clipboard: KDE's Klipper first, then the usual command-line tools.
pub fn copy_to_clipboard(text: &str) -> bool {
    let klipper = crate::dbus::klipper_set(text);
    if klipper {
        return true;
    }
    for (prog, args) in [
        ("wl-copy", vec![]),
        ("xclip", vec!["-selection", "clipboard"]),
        ("xsel", vec!["--clipboard", "--input"]),
    ] {
        if core::which(prog).is_none() {
            continue;
        }
        if let Ok(mut c) = Command::new(prog)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            use std::io::Write;
            let Some(mut i) = c.stdin.take() else {
                let _ = c.kill();
                continue;
            };
            if i.write_all(text.as_bytes()).is_err() {
                let _ = c.kill();
                continue;
            }
            drop(i);
            match c.try_wait() {
                Ok(Some(status)) if !status.success() => continue,
                Err(_) => continue,
                _ => {}
            }
            // wl-copy and xclip keep running to serve the clipboard, so don't wait for them
            return true;
        }
    }
    false
}

/// Finds which account a local path belongs to, and its path inside that account.
pub(crate) fn locate(path: &Path) -> Result<(core::AccountInfo, String), String> {
    let first = locate_all(path)?.into_iter().next();
    first.ok_or_else(|| crate::tr!("That isn't inside any of your OneDrive folders."))
}

/// Whether the settings of that account surely leave this out.
fn leaves_out(a: &core::AccountInfo, rel: &str, dir: bool) -> bool {
    let folder = match (dir, rel.rsplit_once('/')) {
        (true, _) => rel,
        (false, Some((up, _))) => up,
        (false, None) => "",
    };
    if folder.is_empty() {
        return false;
    }
    if a.is_nextcloud() {
        let scope = drivedeck_sync::scope::Scope::load(&a.confdir);
        return scope.is_ok_and(|s| s.folder(folder) == drivedeck_sync::scope::In::No);
    }
    let rules = core::read_sync_list(&a.confdir).unwrap_or_default();
    !rules.is_empty() && core::folder_syncs(&rules, &format!("/{folder}")) == Some(false)
}

/// Every account that a local path belongs to: of nested ones the innermost first, and of two services in one folder
/// the one that syncs it, or else OneDrive.
pub(crate) fn locate_all(path: &Path) -> Result<Vec<(core::AccountInfo, String)>, String> {
    let path = path
        .canonicalize()
        .map_err(|_| crate::tr!("{} doesn't exist.", path.display()))?;
    let mut all = Vec::new();
    for a in core::discover(&AppSettings::load()) {
        let root = a
            .sync_dir
            .canonicalize()
            .unwrap_or_else(|_| a.sync_dir.clone());
        if let Ok(rel) = path.strip_prefix(&root) {
            // (one that is signed out can neither share nor show anything)
            let rel = rel.to_string_lossy().to_string();
            // (nor one that doesn't sync this at all, when another one does)
            let order = (
                Reverse(root.components().count()),
                !a.signed_in,
                leaves_out(&a, &rel, path.is_dir()),
                a.is_nextcloud(),
            );
            all.push((order, a, rel));
        }
    }
    all.sort_by_key(|x| x.0);
    Ok(all.into_iter().map(|(_, a, rel)| (a, rel)).collect())
}

/// Copies a sharing link to `path`: view-only, or one that lets people edit (change, add or
/// delete what's in a folder).
pub fn share_link(path: &Path, edit: bool) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    match create_share_link(path, edit) {
        Ok((link, scope)) => {
            let who = match scope {
                graph::LinkScope::Anyone => crate::tr!("Anyone with the link"),
                graph::LinkScope::AnyoneUntil(day) => {
                    crate::tr!("Until {}, anyone with the link", day)
                }
                graph::LinkScope::Organization => {
                    crate::tr!("People in your organization with the link")
                }
            };
            let title = if copy_to_clipboard(&link) {
                crate::tr!("Link copied")
            } else {
                crate::tr!("Sharing link")
            };
            let can = match (edit, path.is_dir()) {
                (false, _) => crate::tr!("can view"),
                (true, false) => crate::tr!("can edit"),
                (true, true) => crate::tr!("can change, add and delete files in"),
            };
            notify(
                &title,
                &crate::tr!("{} {} \"{}\".\n{}", who, can, name, link),
            );
        }
        Err(e) => notify(
            &crate::tr!("Couldn't create a link"),
            &crate::tr!("{}: {}", name, e),
        ),
    }
}

/// A new sharing link for `path`, and who it actually lets in (the service may narrow it).
pub fn create_share_link(path: &Path, edit: bool) -> Result<(String, graph::LinkScope), String> {
    let (acc, rel) = locate(path)?;
    // a link to the top of an account would expose everything in it
    if rel.is_empty() {
        return Err(crate::tr!(
            "That's the whole of \"{}\". Share a file or folder inside it instead.",
            acc.name
        ));
    }
    Online::of(&acc)?.link(&rel, edit)
}

pub fn print_share_link(path: &Path, edit: bool) -> i32 {
    match create_share_link(path, edit) {
        Ok((link, _)) => {
            println!("{link}");
            0
        }
        Err(e) => {
            eprintln!("{}", crate::tr!("Couldn't create a link: {}", e));
            1
        }
    }
}

pub fn view_online(path: &Path) {
    let result = locate(path).and_then(|(acc, rel)| Online::of(&acc)?.item_page(&rel));
    match result {
        Ok(url) => crate::webwindow::open(&url),
        Err(e) => notify(&crate::tr!("Couldn't open it online"), &e),
    }
}

fn service_menu_body() -> String {
    menu_body(include_str!("../packaging/drivedeck-servicemenu.desktop"))
}

fn office_service_menu_body() -> String {
    menu_body(include_str!(
        "../packaging/drivedeck-servicemenu-office.desktop"
    ))
}

fn menu_body(template: &str) -> String {
    template.replace("Exec=drivedeck", &format!("Exec={}", core::desktop_exec()))
}

/// The tray's status pictures. Plasma looks a tray icon's name up in the icon theme before the
/// folder the app points it to, and without a match falls back to the plain app icon (no badge);
/// packages install these system-wide, an AppImage keeps a copy in the user's icons.
const STATUS_ICONS: [(&str, &str); 4] = [
    (
        "drivedeck-ok.svg",
        include_str!("../assets/icons/hicolor/scalable/status/drivedeck-ok.svg"),
    ),
    (
        "drivedeck-sync.svg",
        include_str!("../assets/icons/hicolor/scalable/status/drivedeck-sync.svg"),
    ),
    (
        "drivedeck-error.svg",
        include_str!("../assets/icons/hicolor/scalable/status/drivedeck-error.svg"),
    ),
    (
        "drivedeck-off.svg",
        include_str!("../assets/icons/hicolor/scalable/status/drivedeck-off.svg"),
    ),
];
const APP_ICON: &str = include_str!("../assets/drivedeck.svg");

/// The status icons an AppImage keeps in the user's icons (for uninstall; the menu icon is
/// removed with the menu entry).
pub fn user_icon_files() -> Vec<PathBuf> {
    let status = core::data_home().join("icons/hicolor/scalable/status");
    STATUS_ICONS
        .iter()
        .map(|(name, _)| status.join(name))
        .collect()
}

/// For an AppImage: writes the tray's status icons, and updates the menu icon if the user added
/// one, so both match this version. Only writes what's missing or different.
pub fn refresh_user_icons() {
    if std::env::var_os("APPIMAGE").is_none() {
        return;
    }
    let icons = core::data_home().join("icons/hicolor/scalable");
    let app = icons.join("apps").join(format!("{}.svg", core::APP_ID));
    let mut files: Vec<(PathBuf, &str)> = STATUS_ICONS
        .iter()
        .map(|(name, body)| (icons.join("status").join(name), *body))
        .collect();
    if app.exists() {
        files.push((app, APP_ICON));
    }
    for (path, body) in files {
        if fs::read_to_string(&path).ok().as_deref() == Some(body) {
            continue;
        }
        let r = path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| core::atomic_write(&path, body.as_bytes()));
        if let Err(e) = r {
            eprintln!("couldn't write {}: {e}", path.display());
        }
    }
}

/// Brings a user's own copy of the Dolphin actions (added from an AppImage) up to date with this
/// version. Does nothing if there's no copy, or it's current.
pub fn refresh_service_menu() {
    let data = core::data_home();
    let dir = data.join("kio/servicemenus");
    // only a copy the user's app put there itself (an AppImage's); packages ship their own in
    // /usr/share, and a second one in the home folder would show every entry twice
    if !dir.join(format!("{}.desktop", core::APP_ID)).is_file() {
        return;
    }
    let menus = [
        (format!("{}.desktop", core::APP_ID), service_menu_body()),
        (
            format!("{}-office.desktop", core::APP_ID),
            office_service_menu_body(),
        ),
    ];
    if menus.iter().any(|(name, body)| {
        fs::read_to_string(dir.join(name))
            .map(|old| old != *body)
            .unwrap_or(true)
    }) {
        let _ = install_service_menu(&data);
    }
}

/// For AppImages: a menu entry, icon and Dolphin actions for the current user.
pub fn install_menu_entry() -> std::io::Result<()> {
    let data = core::data_home();
    let icon_dir = data.join("icons/hicolor/scalable/apps");
    fs::create_dir_all(&icon_dir)?;
    core::atomic_write(
        &icon_dir.join(format!("{}.svg", core::APP_ID)),
        APP_ICON.as_bytes(),
    )?;
    let apps = data.join("applications");
    fs::create_dir_all(&apps)?;
    let desktop = include_str!("../packaging/drivedeck.desktop")
        .replace("Exec=drivedeck", &format!("Exec={}", core::desktop_exec()));
    core::atomic_write(
        &apps.join(format!("{}.desktop", core::APP_ID)),
        desktop.as_bytes(),
    )?;
    install_service_menu(&data)?;
    Ok(())
}

/// Installs the Dolphin right-click actions for this user (packages ship their own copy).
pub fn install_service_menu(data_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = data_dir.join("kio/servicemenus");
    fs::create_dir_all(&dir)?;
    let file = dir.join(format!("{}.desktop", core::APP_ID));
    install_service_menu_file(&file, &service_menu_body())?;
    install_service_menu_file(
        &dir.join(format!("{}-office.desktop", core::APP_ID)),
        &office_service_menu_body(),
    )?;
    Ok(file)
}

fn install_service_menu_file(file: &Path, body: &str) -> std::io::Result<()> {
    core::atomic_write(file, body.as_bytes())?;
    // KDE only runs user service menus that are marked executable
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(file, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn office_service_menu_is_limited_to_supported_document_types() {
        let menu = include_str!("../packaging/drivedeck-servicemenu-office.desktop");
        let mime_types = [
            "application/msword",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "application/vnd.ms-word.document.macroEnabled.12",
            "application/vnd.ms-excel",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "application/vnd.ms-excel.sheet.macroEnabled.12",
            "application/vnd.ms-powerpoint",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "application/vnd.ms-powerpoint.presentation.macroEnabled.12",
            "application/vnd.oasis.opendocument.text",
            "application/vnd.oasis.opendocument.spreadsheet",
            "application/vnd.oasis.opendocument.presentation",
        ];
        let mime_line = menu
            .lines()
            .find_map(|line| line.strip_prefix("MimeType="))
            .expect("Office service menu has a MIME type line");
        assert_eq!(
            mime_line
                .split(';')
                .filter(|mime| !mime.is_empty())
                .collect::<Vec<_>>(),
            mime_types
        );
        assert!(menu.contains("Name=Edit in Office on the web"));
        assert!(menu.contains("Exec=drivedeck --office-online %f"));
        assert!(menu.contains("X-KDE-Submenu=OneDrive"));
    }

    #[test]
    fn service_menu_bodies_use_the_installed_command() {
        for body in [service_menu_body(), office_service_menu_body()] {
            assert!(!body.contains("Exec=drivedeck"));
            assert!(body.contains(&format!("Exec={}", core::desktop_exec())));
        }
    }
}

#[cfg(test)]
mod reader8 {
    use super::*;

    /// OneDrive and a Nextcloud sync the same folder ("Sync it with both"). OneDrive only has "Work" ticked, the Nextcloud
    /// has all of it. "Copy link" (or "Open online") on a file in "Family" in the file manager, where nobody is asked which.
    #[test]
    fn a_file_that_only_the_nextcloud_syncs_is_the_nextclouds() {
        let me = format!("reader8share-{}", std::process::id());
        let root = std::env::temp_dir().join(&me);
        fs::create_dir_all(root.join("Family")).unwrap();
        fs::write(root.join("Family/a.txt"), "a").unwrap();
        let one = core::config_home().join(format!("onedrive-{me}"));
        let next = drivedeck_core::nextcloud::dir().join(&me);
        for d in [&one, &next] {
            fs::create_dir_all(d).unwrap();
            fs::write(
                d.join("config"),
                format!("sync_dir = \"{}\"\n", root.display()),
            )
            .unwrap();
        }
        fs::write(one.join("refresh_token"), "x").unwrap();
        core::write_sync_list(&one, &["/Work".into()]).unwrap();
        fs::write(next.join("account.json"), "{}").unwrap();
        fs::write(next.join(format!("used-by-{}", core::APP_ID)), "").unwrap();
        let found = locate(&root.join("Family/a.txt"));
        for d in [&root, &one, &next] {
            let _ = fs::remove_dir_all(d);
        }
        let (acc, rel) = found.unwrap();
        println!("{} {rel}", acc.service());
        assert_eq!(rel, "Family/a.txt");
        assert_eq!(acc.service(), "Nextcloud");
    }
}
