//! DriveDeck Photos, the optional companion app: offered with a ticked box while the first account
//! is set up, told about once to people who already use DriveDeck, installed and removed from App
//! settings. All of it only once a release of Photos that fits this computer is out; until then
//! nothing here shows.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::core::{self, AppSettings};
use crate::update::Outcome;

const API_URL: &str = "https://api.github.com/repos/sweatshopking/DriveDeck-Photos/releases/latest";
const PAGE: &str = "https://github.com/sweatshopking/DriveDeck-Photos/releases/latest";
const ICON: &str = include_str!("../assets/drivedeck-photos.svg");
const ID: &str = "drivedeck-photos";
/// (Not the app's own name: KDE cuts that short to "drivedeck" with some icon themes, and shows this
/// app's icon.)
pub const ICON_NAME: &str = "io.github.sweatshopking.DriveDeckPhotos";

fn api_url() -> String {
    #[cfg(feature = "test-driver")]
    let url = std::env::var("LODG_TEST_PHOTOS_RELEASES").unwrap_or_else(|_| API_URL.into());
    #[cfg(not(feature = "test-driver"))]
    let url = API_URL.to_string();
    url
}

/// Where Photos goes as an AppImage. No version in the name: it puts its own updates in this place.
fn appimage() -> PathBuf {
    core::home().join("Applications/DriveDeck-Photos.AppImage")
}

fn menu_entry() -> PathBuf {
    core::data_home().join(format!("applications/{ID}.desktop"))
}

fn menu_icon() -> PathBuf {
    core::data_home().join(format!("icons/hicolor/scalable/apps/{ICON_NAME}.svg"))
}

/// Whether to offer it: it isn't here, and a release that fits this computer is out. Asks GitHub,
/// so not on the event loop, and only if looking for new versions is allowed.
pub fn on_offer() -> bool {
    core::photos_app().is_none()
        && AppSettings::load().check_updates.unwrap_or(true)
        && matches!(crate::update::release_json(&api_url()),
            Ok(Some(r)) if crate::update::photos_fits(&r, &appimage()))
}

/// Tells people who already use DriveDeck that Photos is out: once ever, and not those who have it
/// or were asked while setting up.
pub fn tell_once() {
    let s = AppSettings::load();
    if s.photos_told || core::discover(&s).is_empty() || !on_offer() {
        return;
    }
    told();
    crate::share::notify(
        &crate::tr!("New: DriveDeck Photos"),
        &crate::tr!(
            "All the photos and videos in your OneDrive in one place, to look through, search and edit. To install it, open DriveDeck's App settings."
        ),
    );
}

/// The user knows about Photos now: no notification any more.
fn told() {
    let _ = AppSettings::update_if(|s| !std::mem::replace(&mut s.photos_told, true));
}

/// The user has seen what it does, or chose already: the window doesn't show it by itself again,
/// and no notification either.
pub fn shown() {
    let _ = AppSettings::update_if(|s| {
        let new = !(s.photos_told && s.photos_shown);
        (s.photos_told, s.photos_shown) = (true, true);
        new
    });
}

/// Whether the window should show what Photos does, by itself: once ever, to people who use
/// DriveDeck already. Not on the event loop, as `on_offer`.
pub fn to_show() -> bool {
    let s = AppSettings::load();
    !s.photos_shown && !core::discover(&s).is_empty() && on_offer()
}

static INSTALLING: AtomicBool = AtomicBool::new(false);

/// Held while Photos is being installed: taken before the thread that does it starts, so closing the
/// window right then waits for it too.
pub struct Installing(());

impl Installing {
    pub fn start() -> Option<Self> {
        (!INSTALLING.swap(true, Ordering::SeqCst)).then_some(Installing(()))
    }
}

impl Drop for Installing {
    fn drop(&mut self) {
        INSTALLING.store(false, Ordering::SeqCst);
    }
}

pub fn installing() -> bool {
    INSTALLING.load(Ordering::SeqCst)
}

/// Downloads and installs it, and says how that went in a notification; blocking. True when it's
/// there afterwards.
pub fn install(_held: Installing) -> bool {
    let outcome = install_quietly();
    let failed = |why: &str| {
        core::run_detached("xdg-open", &[PAGE]);
        crate::share::notify_problem(
            &crate::tr!("Couldn't install DriveDeck Photos"),
            &crate::tr!("{} The download page is open in your browser instead.", why),
        );
    };
    match outcome {
        Outcome::Updated(_) => crate::share::notify(
            &crate::tr!("DriveDeck Photos is installed"),
            &crate::tr!("Open it from your applications menu, or from DriveDeck's tray icon."),
        ),
        Outcome::Failed(e) => failed(&e.to_string()),
        Outcome::OpenedPage => failed(""),
        // the password prompt was closed: they changed their mind
        Outcome::Cancelled | Outcome::UpToDate => {}
    }
    core::photos_app().is_some()
}

fn install_quietly() -> Outcome {
    // (when another window was at it, it's there by now)
    let _turn = crate::update::turn();
    if core::photos_app().is_some() {
        return Outcome::UpToDate;
    }
    let Ok(Some(release)) = crate::update::release_json(&api_url()) else {
        return Outcome::Failed(crate::update::Failure::plain(crate::tr!(
            "Couldn't ask GitHub about the new version."
        )));
    };
    let target = appimage();
    if let Some(dir) = target.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let outcome = crate::update::install_photos(&release, &target);
    // a package brings its own menu entry
    if matches!(outcome, Outcome::Updated(_)) && target.is_file() {
        let _ = add_to_menu(&target, &menu_entry(), &menu_icon());
    }
    outcome
}

fn add_to_menu(program: &Path, entry: &Path, icon: &Path) -> std::io::Result<()> {
    for f in [entry, icon] {
        if let Some(d) = f.parent() {
            std::fs::create_dir_all(d)?;
        }
    }
    core::atomic_write(icon, ICON.as_bytes())?;
    let exec = core::desktop_exec_arg(&program.to_string_lossy());
    let text = include_str!("../packaging/drivedeck-photos.desktop")
        .replace(&format!("Exec={ID}"), &format!("Exec={exec}"));
    core::atomic_write(entry, text.as_bytes())
}

/// Whether the Photos on this computer is the AppImage this app put there (so it can take it away).
pub fn removable() -> bool {
    core::photos_app().is_some_and(|p| p == appimage())
}

/// Takes that AppImage and its menu entry away. The photos, and what Photos knows about them
/// (albums, names), stay.
pub fn remove() -> Result<(), String> {
    if !removable() {
        return Ok(());
    }
    std::fs::remove_file(appimage()).map_err(|e| e.to_string())?;
    let entry = menu_entry();
    // (only ours: one made by hand can start something else)
    let ours = core::desktop_exec_arg(&appimage().to_string_lossy());
    if std::fs::read_to_string(&entry).is_ok_and(|t| t.contains(&ours)) {
        let _ = std::fs::remove_file(entry);
        let _ = std::fs::remove_file(menu_icon());
    }
    Ok(())
}

/// Opens Photos, on a picture or a folder if one is given.
pub fn open(at: Option<&Path>) {
    let Some(app) = core::photos_app() else {
        return;
    };
    let at = at.map(|p| p.to_string_lossy().into_owned());
    core::run_detached(
        &app.to_string_lossy(),
        &at.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_entry_starts_the_appimage() {
        let d = std::env::temp_dir().join(format!("dd-photos-menu-{}", std::process::id()));
        let (entry, icon) = (d.join("a/p.desktop"), d.join("i/p.svg"));
        add_to_menu(Path::new("/home/a b/P.AppImage"), &entry, &icon).unwrap();
        let t = std::fs::read_to_string(&entry).unwrap();
        assert!(t.contains("Exec=\"/home/a b/P.AppImage\" %f\n"), "{t}");
        assert!(t.contains(&format!("Icon={ICON_NAME}\n")));
        assert!(std::fs::read_to_string(&icon).unwrap().contains("<svg"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
