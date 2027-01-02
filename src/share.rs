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

/// Sends a desktop notification about something that went wrong, with the red cloud.
pub fn notify_problem(summary: &str, body: &str) {
    crate::dbus::notify(core::APP_NAME, "drivedeck-error", summary, body);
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
        Err(e) => notify_problem(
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
        Err(e) => notify_problem(&crate::tr!("Couldn't open it online"), &e),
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

/// The tray's status pictures, and the cloud for the file managers' menus. Plasma looks a tray icon's
/// name up in the icon theme before the folder the app points it to, and without a match falls back
/// to the plain app icon (no mark); packages install these system-wide, an AppImage keeps a copy in
/// the user's icons. Desktops give the ones called -symbolic the colour of the text around them; where
/// one doesn't, they are a grey that shows on light and dark.
const STATUS_ICONS: [(&str, &str); 5] = [
    (
        "status/drivedeck-ok-symbolic.svg",
        include_str!("../assets/icons/hicolor/scalable/status/drivedeck-ok-symbolic.svg"),
    ),
    (
        "status/drivedeck-sync-symbolic.svg",
        include_str!("../assets/icons/hicolor/scalable/status/drivedeck-sync-symbolic.svg"),
    ),
    (
        "status/drivedeck-error.svg",
        include_str!("../assets/icons/hicolor/scalable/status/drivedeck-error.svg"),
    ),
    (
        "status/drivedeck-off-symbolic.svg",
        include_str!("../assets/icons/hicolor/scalable/status/drivedeck-off-symbolic.svg"),
    ),
    (
        "apps/drivedeck-symbolic.svg",
        include_str!("../assets/drivedeck-symbolic.svg"),
    ),
];
/// What the tray's pictures were called up to 1.8.1.
const OLD_STATUS_ICONS: [&str; 3] = [
    "status/drivedeck-ok.svg",
    "status/drivedeck-sync.svg",
    "status/drivedeck-off.svg",
];
const APP_ICON: &str = include_str!("../assets/drivedeck.svg");

/// The colours of the icon in the app menu: the name in the settings file, and the colour. The first is
/// what the icon comes in.
pub const MENU_COLOURS: [(&str, &str); 4] = [
    ("teal", "#12a594"),
    ("grey", "#7d8590"),
    ("black", "#000000"),
    ("white", "#ffffff"),
];

/// Where in MENU_COLOURS the chosen colour is (the first for none, or one this version doesn't know).
pub fn menu_colour(chosen: Option<&str>) -> usize {
    MENU_COLOURS
        .iter()
        .position(|(name, _)| Some(*name) == chosen)
        .unwrap_or(0)
}

fn app_icon(colour: usize) -> String {
    APP_ICON.replace(MENU_COLOURS[0].1, MENU_COLOURS[colour].1)
}

fn user_icons() -> PathBuf {
    core::data_home().join("icons/hicolor/scalable")
}

fn menu_icon_file() -> PathBuf {
    user_icons().join(format!("apps/{}.svg", core::APP_ID))
}

/// The status icons an AppImage keeps in the user's icons (for uninstall; the menu icon is
/// removed with the menu entry).
pub fn user_icon_files() -> Vec<PathBuf> {
    let icons = user_icons();
    STATUS_ICONS
        .iter()
        .map(|(name, _)| *name)
        .chain(OLD_STATUS_ICONS)
        .map(|name| icons.join(name))
        .collect()
}

/// Brings the icons in the user's folder up to date with this version. An AppImage keeps the tray's there
/// (a package only freshens copies that an AppImage left, as they'd go before its own). The menu's gets the
/// chosen colour; a package leaves one alone that it didn't put there. Only writes what's missing or different.
pub fn refresh_user_icons() {
    let appimage = std::env::var_os("APPIMAGE").is_some();
    let icons = user_icons();
    let mut files: Vec<(PathBuf, String)> = STATUS_ICONS
        .iter()
        .map(|(name, body)| (icons.join(name), body.to_string()))
        .filter(|(path, _)| appimage || path.exists())
        .collect();
    if appimage {
        for old in OLD_STATUS_ICONS {
            let _ = fs::remove_file(icons.join(old));
        }
    }
    let menu = menu_icon_file();
    let chosen = AppSettings::load().menu_colour;
    if menu.exists() && (appimage || chosen.is_some()) {
        files.push((menu, app_icon(menu_colour(chosen.as_deref()))));
    }
    let mut changed = false;
    for (path, body) in files {
        if fs::read_to_string(&path).is_ok_and(|old| old == body) {
            continue;
        }
        match write_icon(&path, &body) {
            Ok(()) => changed = true,
            Err(e) => eprintln!("couldn't write {}: {e}", path.display()),
        }
    }
    if changed {
        icons_changed();
    }
}

/// Gives the icon in the app menu another colour. Icons in the user's folder go before the ones a package
/// installs, so that is where a coloured one goes, without a password; the colour it comes in needs none.
pub fn set_menu_colour(colour: usize) -> std::io::Result<()> {
    let file = menu_icon_file();
    if colour == 0 && std::env::var_os("APPIMAGE").is_none() {
        match fs::remove_file(&file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    } else {
        write_icon(&file, &app_icon(colour))?;
    }
    icons_changed();
    Ok(())
}

fn write_icon(path: &Path, body: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    core::atomic_write(path, body.as_bytes())
}

/// Desktops look at the time of an icon theme's folder to see whether its icons changed.
fn icons_changed() {
    let theme = core::data_home().join("icons/hicolor");
    if let Ok(dir) = fs::File::open(&theme) {
        let _ = dir.set_modified(std::time::SystemTime::now());
    }
    crate::dbus::icons_changed();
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
    let chosen = AppSettings::load().menu_colour;
    write_icon(&menu_icon_file(), &app_icon(menu_colour(chosen.as_deref())))?;
    icons_changed();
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
    fn the_menu_icon_comes_in_each_colour_on_offer() {
        let window = include_str!("../ui/app.slint");
        for (i, (name, colour)) in MENU_COLOURS.iter().enumerate() {
            assert_eq!(menu_colour(Some(name)), i);
            assert_eq!(app_icon(i).matches(colour).count(), 1);
            assert!(window.contains(&format!("colour: {colour} }}")), "{name}");
        }
        assert_eq!(app_icon(0), APP_ICON);
        assert_eq!(menu_colour(None), 0);
        assert_eq!(menu_colour(Some("a later version's")), 0);
    }

    #[test]
    fn every_tray_state_has_its_picture() {
        use crate::core::Phase;
        for phase in [
            Phase::UpToDate,
            Phase::Syncing,
            Phase::Paused,
            Phase::Offline,
            Phase::Error,
            Phase::SignedOut,
        ] {
            let file = format!("status/{}.svg", phase.icon());
            assert!(STATUS_ICONS.iter().any(|(n, _)| *n == file), "{file}");
        }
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
