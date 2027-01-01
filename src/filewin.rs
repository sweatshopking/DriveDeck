//! A file's own small window, opened from the file manager's OneDrive menu: its version history
//! (open or restore an older version), sharing it with particular people by email, or who has
//! access to it (and stopping that).

use std::path::{Path, PathBuf};
use std::time::Duration;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::core::{self, AccountInfo};
use crate::graph::{self, Version};
use crate::service::{Online, Spot};
use crate::ui::{AccessRow, FileWindow, Theme, VersionRow, Words};

const VERSION_CACHE_FILES: usize = 50;
const VERSION_CACHE_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Versions,
    Share,
    Access,
}

fn ss(s: impl AsRef<str>) -> SharedString {
    SharedString::from(s.as_ref())
}

/// "23 Oct 2026, 14:05" in local time, or "Today, 14:05".
fn when(rfc3339: &str) -> String {
    let Ok(t) = chrono::DateTime::parse_from_rfc3339(rfc3339) else {
        return rfc3339.to_string();
    };
    let t = t.with_timezone(&chrono::Local);
    let today = chrono::Local::now().date_naive();
    if t.date_naive() == today {
        format!("{} {}", crate::tr!("Today"), t.format("%H:%M"))
    } else if Some(t.date_naive()) == today.pred_opt() {
        format!("{} {}", crate::tr!("Yesterday"), t.format("%H:%M"))
    } else {
        t.format("%-d %b %Y, %H:%M").to_string()
    }
}

/// Runs `work` off the UI thread, then `done` with the window, unless that shows another account by then.
fn bg<T: Send + 'static>(
    weak: &slint::Weak<FileWindow>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(&FileWindow, T) + Send + 'static,
) {
    let weak = weak.clone();
    let shown = SHOWN.get();
    std::thread::spawn(move || {
        let r = work();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if SHOWN.get() == shown {
                done(&ui, r);
            }
        });
    });
}

fn say(ui: &FileWindow, tone: i32, text: impl AsRef<str>) {
    ui.set_msg(ss(text));
    ui.set_msg_tone(tone);
}

thread_local! {
    /// The file or folder this window is about, found once and then known by its ID: everything here is done to that
    /// one, even if another has taken its path since.
    static ITEM: std::cell::RefCell<Option<Spot>> = const { std::cell::RefCell::new(None) };
    /// Counts the accounts shown one after the other (two services can sync one folder)
    static SHOWN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn item() -> Option<Spot> {
    ITEM.with(|i| i.borrow().clone())
}

/// Keeps the item a window opened with, and gives its list. Says why when there's none, and offers to try again when
/// the item itself wasn't found: then there's nothing to act on.
fn opened<T>(ui: &FileWindow, r: Result<(Spot, Result<T, String>), String>) -> Option<(Spot, T)> {
    let r = r.and_then(|(place, list)| {
        ITEM.with(|i| *i.borrow_mut() = Some(place.clone()));
        list.map(|list| (place, list))
    });
    r.map_err(|e| {
        say(ui, 2, e);
        ui.set_can_retry(item().is_none());
    })
    .ok()
}

/// "Try again" does what opening the window did.
fn on_retry(ui: &FileWindow, weak: &slint::Weak<FileWindow>, again: impl Fn() + 'static) {
    let weak = weak.clone();
    ui.on_try_again(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_can_retry(false);
            say(&ui, 3, "");
        }
        again();
    });
}

/// Splits what was typed into email addresses; Err names the first one that isn't.
fn parse_emails(text: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for part in text.split([',', ';', ' ', '\n']).map(str::trim) {
        if part.is_empty() {
            continue;
        }
        let ok = part.split_once('@').is_some_and(|(user, domain)| {
            !user.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        });
        if !ok {
            return Err(crate::tr!("\"{}\" isn't an email address.", part));
        }
        if !out.iter().any(|e: &String| e.eq_ignore_ascii_case(part)) {
            out.push(part.to_string());
        }
    }
    if out.is_empty() {
        return Err(crate::tr!("Type at least one email address."));
    }
    Ok(out)
}

/// Names or addresses, separated by commas. (A name may have a space in it.)
fn parse_people(text: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for part in text.split([',', ';', '\n']).map(str::trim) {
        if !part.is_empty() && !out.iter().any(|p| p.eq_ignore_ascii_case(part)) {
            out.push(part.to_string());
        }
    }
    match out.is_empty() {
        true => Err(crate::tr!("Type at least one name or email address.")),
        false => Ok(out),
    }
}

/// Where an opened old version is saved: "Report (23 Oct 2026 1405, 3f2a9c01).docx" in the app's cache.
fn version_copy_path(file: &Path, at: &Spot, v: &Version) -> Result<PathBuf, String> {
    let stem = file
        .file_stem()
        .map_or_else(|| "file".into(), |s| s.to_string_lossy().to_string());
    let ext = file
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let stamp = chrono::DateTime::parse_from_rfc3339(&v.modified)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%-d %b %Y %H%M")
                .to_string()
        })
        .unwrap_or_else(|_| "older version".into());
    // two versions saved in the same minute need different names: a short, stable tag of the
    // version id (FNV-1a) tells them apart without a long id in the window title
    // (and the file's own place from any other of the same name, see `tells_apart`)
    let tag =
        v.id.bytes()
            .chain(at.tells_apart().bytes())
            .fold(0x811c_9dc5u32, |h, b| {
                (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
            });
    let suffix = format!(" ({stamp}, {tag:08x})");
    let fixed_len = suffix.len() + ext.len();
    if fixed_len >= 255 {
        return Err(crate::tr!(
            "This version identifier and file extension are too long to save safely."
        ));
    }
    let max_stem = 255 - fixed_len;
    let mut end = stem.len().min(max_stem);
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    if end == 0 {
        return Err(crate::tr!(
            "This file name is too long to save a version copy safely."
        ));
    }
    let dir = core::cache_home().join(core::APP_ID).join("versions");
    Ok(dir.join(format!("{}{}{ext}", &stem[..end], suffix)))
}

/// Keeps opened old versions as a small, reusable cache. A copy currently being opened stays.
fn trim_version_cache(
    dir: &Path,
    keep: &Path,
    max_files: usize,
    max_bytes: u64,
) -> std::io::Result<()> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let metadata = std::fs::symlink_metadata(&path)?;
        // hidden files are downloads still in progress (see download_version); leave recent
        // ones alone, but a stale one is an interrupted download and counts like any other
        let hidden = path
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().starts_with(b"."));
        if hidden
            && metadata
                .modified()
                .ok()
                .and_then(|m| m.elapsed().ok())
                .is_none_or(|age| age < std::time::Duration::from_secs(3600))
        {
            continue;
        }
        if metadata.file_type().is_file() {
            files.push((
                metadata.modified().unwrap_or(std::time::UNIX_EPOCH),
                path,
                metadata.len(),
            ));
        }
    }
    files.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    let bytes = files
        .iter()
        .fold(0u64, |total, file| total.saturating_add(file.2));
    let mut count = files.len();
    let mut bytes = bytes;
    for (_, path, size) in files {
        if count <= max_files && bytes <= max_bytes {
            break;
        }
        if path == keep {
            continue;
        }
        if std::fs::remove_file(path).is_ok() {
            count -= 1;
            bytes = bytes.saturating_sub(size);
        }
    }
    Ok(())
}

pub fn run(mode: Mode, path: &Path) {
    // (more than one when two services sync the folder)
    let all = crate::share::locate_all(path).unwrap_or_default();
    let (acc, rel) = match crate::share::locate(path) {
        Ok(found) => found,
        Err(e) => {
            crate::share::notify_problem("OneDrive", &e);
            return;
        }
    };
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().to_string());
    if mode == Mode::Versions && path.is_dir() {
        crate::share::notify(
            &crate::tr!("No version history for folders"),
            &crate::tr!(
                "\"{}\" is a folder. Open a file inside it to see its versions, or the recycle bin online for deleted items.",
                name
            ),
        );
        return;
    }
    if mode != Mode::Versions && rel.is_empty() {
        crate::share::notify_problem(
            &crate::tr!("Couldn't share it"),
            &crate::tr!(
                "That's the whole of \"{}\". Share a file or folder inside it instead.",
                acc.name
            ),
        );
        return;
    }
    let ui = match FileWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            eprintln!("The window couldn't open: {e}");
            return;
        }
    };
    ui.global::<Words>().on_of(crate::ui::words_of);
    crate::i18n::select_bundled();
    let _ = slint::set_xdg_app_id(core::APP_ID);
    {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::dbus::appearance());
        });
        let a = rx
            .recv_timeout(Duration::from_millis(250))
            .unwrap_or_default();
        if let Some(dark) = a.dark {
            ui.set_dark(dark);
        }
        let theme = ui.global::<Theme>();
        theme.set_contrast(a.high_contrast);
        theme.set_reduce_motion(a.reduce_motion);
    }
    ui.set_mode(match mode {
        Mode::Versions => 0,
        Mode::Share => 1,
        Mode::Access => 2,
    });
    ui.set_file_name(ss(&name));
    let names: Vec<SharedString> = all.iter().map(|(a, _)| ss(&a.name)).collect();
    ui.set_accounts(ModelRc::new(VecModel::from(names)));
    ui.on_close_window(|| {
        let _ = slint::quit_event_loop();
    });
    let weak = ui.as_weak();
    let (path, file) = (path.to_path_buf(), path.to_path_buf());
    ui.on_pick_account(move |i| {
        if let (Some((acc, rel)), Some(ui)) = (all.get(i as usize), weak.upgrade()) {
            show(&ui, mode, acc.clone(), rel.clone(), path.clone());
        }
    });
    show(&ui, mode, acc, rel, file);
    #[cfg(feature = "test-driver")]
    let _driver = crate::testdrive::start(&ui);
    let _ = ui.run();
}

/// The file as that account has it.
fn show(ui: &FileWindow, mode: Mode, acc: AccountInfo, rel: String, path: PathBuf) {
    SHOWN.set(SHOWN.get() + 1);
    ITEM.take();
    ui.set_ready(false);
    ui.set_can_retry(false);
    ui.set_busy(false);
    ui.global::<Words>().set_nextcloud(acc.is_nextcloud());
    ui.set_account(ss(&acc.name));
    ui.set_is_work(acc.kind != "personal");
    ui.set_msg(ss(""));
    ui.set_confirm(-1);
    ui.set_confirm_remove(-1);
    ui.set_versions(Default::default());
    ui.set_access_rows(Default::default());
    // an account the settings window hasn't looked at yet has no kind: ask Microsoft
    if mode == Mode::Share && acc.kind.is_empty() {
        let acc2 = acc.clone();
        bg(
            &ui.as_weak(),
            move || Online::of(&acc2)?.kind(),
            |ui, kind| {
                if let Ok(kind) = kind {
                    ui.set_is_work(kind != "personal");
                }
            },
        );
    }
    let weak = ui.as_weak();
    match mode {
        Mode::Versions => versions(ui, &weak, acc, rel, path),
        Mode::Share => share(ui, &weak, acc, rel),
        Mode::Access => access(ui, &weak, acc, rel),
    }
}

thread_local! {
    /// The links and people shown in "Who has access" (the UI thread's own copy)
    static ACCESS: std::cell::RefCell<Vec<graph::Access>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn access_detail(a: &graph::Access) -> String {
    let mut d = if a.can_edit {
        crate::tr!("Can edit")
    } else {
        crate::tr!("Can view")
    };
    if let Some(e) = &a.expires {
        d.push_str(&crate::tr!("  ·  until {}", when(e)));
    }
    if a.inherited {
        d.push_str(&crate::tr!("  ·  from a folder above"));
    }
    d
}

/// (Re)reads who has access and shows it.
fn load_access(weak: &slint::Weak<FileWindow>, acc: &AccountInfo, rel: &str) {
    if let Some(ui) = weak.upgrade() {
        ui.set_busy(true);
        say(&ui, 3, crate::tr!("Checking who has access…"));
    }
    let (acc, rel, known) = (acc.clone(), rel.to_string(), item());
    let nextcloud = acc.is_nextcloud();
    bg(
        weak,
        move || Online::of(&acc)?.listed(&rel, known, Online::access),
        move |ui, r| {
            ui.set_busy(false);
            let Some((place, list)) = opened(ui, r) else {
                // (what was there may be what was just ended)
                if nextcloud {
                    ui.set_access_rows(Default::default());
                    ACCESS.with(|l| l.borrow_mut().clear());
                }
                return;
            };
            let rows: Vec<AccessRow> = list
                .iter()
                .map(|a| AccessRow {
                    who: ss(&a.who),
                    detail: ss(access_detail(a)),
                    inherited: a.inherited,
                })
                .collect();
            ui.set_access_rows(ModelRc::new(VecModel::from(rows)));
            if place.shared() {
                say(
                    ui,
                    3,
                    crate::tr!(
                        "Someone shared this with you, so other people who have access may not be listed."
                    ),
                );
            } else {
                // an empty list is explained inside the list's box
                say(ui, 3, "");
            }
            ACCESS.with(|l| *l.borrow_mut() = list);
        },
    );
}

fn access(ui: &FileWindow, weak: &slint::Weak<FileWindow>, acc: AccountInfo, rel: String) {
    load_access(weak, &acc, &rel);
    {
        let (weak, acc, rel) = (weak.clone(), acc.clone(), rel.clone());
        on_retry(ui, &weak.clone(), move || load_access(&weak, &acc, &rel));
    }
    let weak = weak.clone();
    ui.on_remove_access(move |i| {
        let a = ACCESS.with(|l| l.borrow().get(usize::try_from(i).ok()?).cloned());
        let (Some(a), Some(place)) = (a, item()) else {
            return;
        };
        if let Some(ui) = weak.upgrade() {
            ui.set_busy(true);
        }
        let acc2 = acc.clone();
        let (weak2, acc3, rel3) = (weak.clone(), acc.clone(), rel.clone());
        bg(
            &weak,
            move || Online::of(&acc2)?.remove_access(&place, &a.id),
            move |ui, r| {
                ui.set_busy(false);
                match r {
                    Ok(()) => load_access(&weak2, &acc3, &rel3),
                    Err(e) => say(ui, 2, e),
                }
            },
        );
    });
}

thread_local! {
    /// The versions shown, newest first (the UI thread's own copy)
    static VERSIONS: std::cell::RefCell<Vec<Version>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// (Re)reads the versions and shows them.
fn load_versions(weak: &slint::Weak<FileWindow>, acc: &AccountInfo, rel: &str) {
    if let Some(ui) = weak.upgrade() {
        ui.set_busy(true);
    }
    let (acc, rel, known) = (acc.clone(), rel.to_string(), item());
    bg(
        weak,
        move || Online::of(&acc)?.listed(&rel, known, Online::versions),
        |ui, r| {
            ui.set_busy(false);
            let Some((_, vs)) = opened(ui, r) else {
                return;
            };
            let rows: Vec<VersionRow> = vs
                .iter()
                .map(|v| {
                    let mut detail = graph::human_size(v.size);
                    if !v.by.is_empty() {
                        detail.push_str(&crate::tr!("  ·  saved by {}", v.by));
                    }
                    VersionRow {
                        when: ss(when(&v.modified)),
                        detail: ss(detail),
                    }
                })
                .collect();
            ui.set_versions(ModelRc::new(VecModel::from(rows)));
            if vs.len() <= 1 {
                say(
                    ui,
                    3,
                    crate::tr!(
                        "There's only the current version so far. OneDrive keeps older ones as the file changes."
                    ),
                );
            }
            VERSIONS.with(|l| *l.borrow_mut() = vs);
        },
    );
}

fn version_at(i: i32) -> Option<Version> {
    VERSIONS.with(|l| l.borrow().get(usize::try_from(i).ok()?).cloned())
}

fn versions(
    ui: &FileWindow,
    weak: &slint::Weak<FileWindow>,
    acc: AccountInfo,
    rel: String,
    path: PathBuf,
) {
    load_versions(weak, &acc, &rel);
    {
        let (weak, acc, rel) = (weak.clone(), acc.clone(), rel.clone());
        on_retry(ui, &weak.clone(), move || load_versions(&weak, &acc, &rel));
    }
    {
        let (weak, acc) = (weak.clone(), acc.clone());
        ui.on_open_version(move |i| {
            let (Some(v), Some(file)) = (version_at(i), item()) else {
                return;
            };
            if i == 0 {
                // the current version is the file itself
                core::open_path(&path);
                return;
            }
            let dest = match version_copy_path(&path, &file, &v) {
                Ok(path) => path,
                Err(e) => {
                    if let Some(ui) = weak.upgrade() {
                        say(&ui, 2, e);
                    }
                    return;
                }
            };
            if let Some(ui) = weak.upgrade() {
                ui.set_busy(true);
                say(&ui, 3, crate::tr!("Downloading that version…"));
            }
            let acc = acc.clone();
            bg(
                &weak,
                move || {
                    if let Some(d) = dest.parent() {
                        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
                        let _ =
                            trim_version_cache(d, &dest, VERSION_CACHE_FILES, VERSION_CACHE_BYTES);
                    }
                    Online::of(&acc)?.download_version(&file, &v.id, &dest)?;
                    if let Some(d) = dest.parent() {
                        let _ =
                            trim_version_cache(d, &dest, VERSION_CACHE_FILES, VERSION_CACHE_BYTES);
                    }
                    Ok::<_, String>(dest)
                },
                |ui, r| {
                    ui.set_busy(false);
                    match r {
                        Ok(dest) => {
                            say(ui, 3, crate::tr!("Opened a copy: {}", dest.display()));
                            core::open_path(&dest);
                        }
                        Err(e) => say(ui, 2, e),
                    }
                },
            );
        });
    }
    {
        let weak = weak.clone();
        ui.on_restore_version(move |i| {
            let (Some(v), Some(file)) = (version_at(i), item()) else {
                return;
            };
            if let Some(ui) = weak.upgrade() {
                ui.set_busy(true);
                say(&ui, 3, crate::tr!("Restoring…"));
            }
            let (acc, weak2) = (acc.clone(), weak.clone());
            let (acc2, rel2) = (acc.clone(), rel.clone());
            bg(
                &weak,
                move || {
                    Online::of(&acc)?.restore_version(&file, &v.id)
                },
                move |ui, r| {
                    ui.set_busy(false);
                    match r {
                        Ok(()) => {
                            say(
                                ui,
                                0,
                                crate::tr!(
                                    "Restored. This computer gets it at the next sync (\"Sync now\" in the tray icon's menu does it right away)."
                                ),
                            );
                            load_versions(&weak2, &acc2, &rel2);
                        }
                        Err(e) => say(ui, 2, e),
                    }
                },
            );
        });
    }
}

/// Finds what's being shared as the window opens. Until then nothing can be sent.
fn find_item(weak: &slint::Weak<FileWindow>, acc: &AccountInfo, rel: &str) {
    let (acc, rel) = (acc.clone(), rel.to_string());
    bg(
        weak,
        move || Ok((Online::of(&acc)?.find(&rel)?, Ok(()))),
        |ui, r| ui.set_ready(opened(ui, r).is_some()),
    );
}

fn share(ui: &FileWindow, weak: &slint::Weak<FileWindow>, acc: AccountInfo, rel: String) {
    find_item(weak, &acc, &rel);
    {
        let (weak, acc) = (weak.clone(), acc.clone());
        on_retry(ui, &weak.clone(), move || find_item(&weak, &acc, &rel));
    }
    let weak2 = weak.clone();
    ui.on_send(move || {
        let (Some(ui), Some(place)) = (weak2.upgrade(), item()) else {
            return;
        };
        let (typed, nextcloud) = (ui.get_emails(), acc.is_nextcloud());
        let emails = match nextcloud {
            true => parse_people(&typed),
            false => parse_emails(&typed),
        };
        let emails = match emails {
            Ok(e) => e,
            Err(e) => return say(&ui, 2, e),
        };
        let (edit, message) = (ui.get_can_edit(), ui.get_message().to_string());
        ui.set_busy(true);
        say(&ui, 3, crate::tr!("Sending…"));
        let acc = acc.clone();
        let count = emails.len();
        bg(
            &weak2,
            move || {
                let to = Online::of(&acc).map_err(|e| (e, emails.clone()))?;
                to.invite(&place, &emails, edit, &message)
            },
            move |ui, r| {
                ui.set_busy(false);
                match r {
                    Ok(()) => {
                        ui.set_emails(ss(""));
                        ui.set_message(ss(""));
                        say(
                            ui,
                            0,
                            if nextcloud {
                                crate::tr!("Shared.")
                            } else if count == 1 {
                                crate::tr!("Invitation sent.")
                            } else {
                                crate::tr!("{} invitations sent.", count)
                            },
                        );
                    }
                    Err((e, left)) => {
                        // (once more is only for those it didn't work with)
                        ui.set_emails(ss(left.join(", ")));
                        say(ui, 2, e)
                    }
                }
            },
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails() {
        assert_eq!(
            parse_emails("a@b.com, c@d.org;a@B.com").unwrap(),
            vec!["a@b.com".to_string(), "c@d.org".to_string()]
        );
        assert!(parse_emails("").is_err());
        assert!(parse_emails("bob").is_err());
        assert!(parse_emails("a@b").is_err());
        assert!(parse_emails("a@.com").is_err());
    }

    #[test]
    fn version_cache_name_fits_linux_component_limit() {
        let file = Path::new(&format!("{}.txt", "a".repeat(245))).to_path_buf();
        let version = Version {
            id: "version-id".into(),
            modified: "2026-10-23T00:00:00Z".into(),
            size: 0,
            by: String::new(),
        };
        let own = Spot::Nextcloud("a".into());
        let path = version_copy_path(&file, &own, &version).unwrap();
        assert!(path.file_name().unwrap().to_string_lossy().len() <= 255);
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(").txt")
        );
    }

    #[test]
    fn copies_of_two_shared_files_with_one_name_are_kept_apart() {
        let version = Version {
            id: "1.0".into(),
            modified: "2026-10-23T00:00:00Z".into(),
            size: 0,
            by: String::new(),
        };
        let copy = |address: &str, shared| {
            let at = Spot::Microsoft(graph::Place {
                address: address.into(),
                shared,
            });
            version_copy_path(Path::new("Report.docx"), &at, &version).unwrap()
        };
        assert_ne!(copy("a", true), copy("b", true));
        assert_ne!(copy("a", true), copy("a", false));
        assert_eq!(copy("a", true), copy("a", true));
        // my own files' copies keep the names they have had
        let name = copy("a", false);
        let name = name.file_name().unwrap().to_string_lossy();
        assert!(name.ends_with(", eb421bf2).docx"), "{name}");
    }

    #[test]
    fn version_cache_is_bounded_and_keeps_the_requested_copy() {
        let dir = std::env::temp_dir().join(format!("lodg-version-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let paths = [dir.join("old"), dir.join("middle"), dir.join("current")];
        for (path, contents) in paths.iter().zip(["123", "45", "6"]) {
            std::fs::write(path, contents).unwrap();
        }

        trim_version_cache(&dir, &paths[2], 2, u64::MAX).unwrap();
        assert!(paths[2].is_file());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        trim_version_cache(&dir, &paths[2], usize::MAX, 1).unwrap();
        assert_eq!(std::fs::read_to_string(&paths[2]).unwrap(), "6");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trim_version_cache_ignores_in_progress_temporary_files() {
        let dir = std::env::temp_dir().join(format!("lodg-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let temp_download = dir.join(".lodg-version-1234-0.tmp");
        std::fs::write(&temp_download, b"partial in-flight bytes").unwrap();
        let regular_v1 = dir.join("Report (v1).docx");
        std::fs::write(&regular_v1, b"version 1").unwrap();
        trim_version_cache(&dir, &regular_v1, 0, 0).unwrap();
        assert!(
            temp_download.exists(),
            "temporary in-progress download must not be removed by cache trimmer"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn trim_version_cache_removes_stale_temporary_files() {
        let dir = std::env::temp_dir().join(format!("lodg-trim-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stale = dir.join(".lodg-version-1234-0.tmp");
        std::fs::write(&stale, b"interrupted download").unwrap();
        let day_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(86_400);
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(day_ago)
            .unwrap();
        let keep = dir.join("Report (v1).docx");
        std::fs::write(&keep, b"version 1").unwrap();
        trim_version_cache(&dir, &keep, 0, 0).unwrap();
        assert!(
            !stale.exists(),
            "an interrupted download must be cleaned up"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod reader {
    use super::*;

    /// A Nextcloud names a version by its date alone: two files of one name and date are still two.
    #[test]
    fn copies_of_two_files_are_two() {
        let v = Version {
            id: "1700000000".into(),
            modified: "2023-11-14T22:13:20Z".into(),
            size: 1,
            by: String::new(),
        };
        let at = |p: &str| version_copy_path(Path::new(p), &Spot::Nextcloud(p.into()), &v).unwrap();
        assert_ne!(at("/n/a/README.md"), at("/n/b/README.md"));
    }
}
