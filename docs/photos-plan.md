# DriveDeck Photos — plan (agreed 2026-12-22)

A photo library, viewer and editor for your cloud photos: its own optional app beside DriveDeck, in this repo.
The look is fixed by the approved Slint mockups (`~/Projects/drivedeck-photos-mock`, shots 1–5): build to match them.

## Shape
- **Cargo workspace.** The root package keeps building `drivedeck` exactly as now, and also exposes a library
  (`src/lib.rs`) with the parts that have nothing to do with DriveDeck's screens: `core` (accounts, config),
  `graph` (Microsoft Graph), `dbus`, `share`, `localfolders`, `i18n`, and what they need.
  `photos/` is a second package (`drivedeck-photos`) that uses that library; its heavy dependencies
  (video, maps, database) never reach DriveDeck's binary.
- **Packages:** `drivedeck-photos` for Arch, deb and rpm, plus its own AppImage (which bundles GStreamer).
  It is optional. DriveDeck offers it with a one-time "What's new" window (pictures, explainer,
  "Get DriveDeck Photos"), shown once per user and openable again from Help.
- **Linked into DriveDeck when installed:** DriveDeck spots it and swaps "Get DriveDeck Photos" for "Open Photos" in the
  panel, the window and the tray menu, and adds "Open in Photos" to picture files and folders. Accounts are shared.

## Storage: one layer, several services
A `Storage` trait: list + watch changes, thumbnails, metadata, move/rename, delete to the service's own bin, restore,
keep the original as a version, upload an edit. Every provider says which of these it supports (`caps()`); the screens
offer only what the current one can do.
- **OneDrive:** DriveDeck's sync folder for files; Graph for the recycle bin, versions and online-only items.
- **Nextcloud:** WebDAV for files; its trash bin and versions endpoints; the Nextcloud sync folder when present.
- **Google Photos:** only what Google still allows apps since 2025-03: upload/back up and manage what we uploaded, the
  Picker to choose photos and copy them in, and a one-time Google Takeout import (dates, places, albums kept).

## Library engine (from Fotema's `core/`, GPL-3.0-or-later like DriveDeck)
SQLite database (scanner, metadata, thumbnails cache), timeline queries, albums. Trimmed of its GTK pieces.
Metadata read on import: date and time taken (with time zone), GPS + place name, camera, lens, exposure, size, HDR kind.
They drive the timeline, search and the map.

## Screens (as in the mockups)
Library (justified rows by day, the time ribbon with month counts and a lens, the selection bar), Viewer (glass details,
real OpenStreetMap map, the film strip), Folders (the service's folders as photo stacks; any folder opens as its own
timeline), Albums, People (empty slot until faces), Recycle bin, Editor (crop + straighten dial, light/colour rulers,
filters, markup, numbered steps), the Delete question. Glass = a blurred copy of what's behind, made in Rust.
Animation: the selection bar growing out, view changes, the viewer opening from its tile.

## Editing, ready for AI
An edit is a list of steps (`crop`, `straighten`, `exposure +0.3`...), never baked in until Save; each can be taken
back. Save writes the result to the service and keeps the original as a version (OneDrive/Nextcloud). AI later = more
step kinds (object removal, sky, auto-enhance, smart crop) through a provider trait, and a background job queue.

## Formats
JPEG, PNG, WebP, GIF, TIFF, BMP (`image`), HEIC/AVIF through the system libheif (loaded at run time), RAW later.
**HDR:** Ultra HDR JPEG gain maps, HEIF/AVIF HDR (PQ/HLG): shown correctly toned on today's screens, and the HDR data
always kept when editing. Brighter-than-white display on HDR screens is a later step (its own GPU view).
**Video:** played in the app with GStreamer.

## Deleting
Many at once: one question that says where they go ("the OneDrive recycle bin and this PC's trash, on every device;
back for 30 days"), then an Undo bar. Nothing is ever removed for good by Photos itself.

## Later
Faces/People (local AI models, downloaded on first use), RAW, brighter-than-white HDR.

## Order
1. Workspace + library split (DriveDeck unchanged, its tests pass). 2. Storage trait + OneDrive provider + scanner/DB.
3. Library + timeline. 4. Viewer + map. 5. Folders. 6. Delete/move/rename with sync + Undo. 7. Editor + HDR kept.
8. Video. 9. Animation pass. 10. Nextcloud, Google Photos. 11. DriveDeck link + "What's new" + packages.
