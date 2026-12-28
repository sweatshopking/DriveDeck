# DriveDeck for OneDrive

### OneDrive on Linux that just works, in your language.

**The easiest install. The lightest app. And the first OneDrive app for Linux that speaks 16 languages.**

[**⬇ Download the latest version**](https://github.com/sweatshopking/DriveDeck/releases/latest)
· one file, double-click, done · `.deb` · `.rpm` · AppImage · x86-64 and ARM

Free, always. If you'd like to say thanks, you can [buy me a coffee](https://buymeacoffee.com/sweatshopking).

**Entirely unofficial, and not endorsed by Microsoft at all.**

![Status page](docs/screenshots/status-light.png)

## New: DriveDeck Photos

All the photos and videos in your cloud and on your computer in one timeline, to look through, search, and edit. It's a free
app of its own, and optional: DriveDeck can install it for you, in its App settings.
[**See what it does**](https://github.com/sweatshopking/DriveDeck-Photos)

[![All your photos by month in DriveDeck Photos](https://raw.githubusercontent.com/sweatshopking/DriveDeck-Photos/main/docs/screenshots/months.jpg)](https://github.com/sweatshopking/DriveDeck-Photos)

## OneDrive shouldn't need English, a terminal or a config file

Most Linux tools for OneDrive assume you read English and enjoy editing text files. DriveDeck
doesn't. Every window, button, warning and notification is translated, and the app picks your
language from your system by itself. Nothing to download, nothing to switch on.

| | | | |
|---|---|---|---|
| 🇩🇪 Deutsch | 🇪🇸 Español | 🇫🇷 Français | 🇮🇹 Italiano |
| 🇧🇷 Português (Brasil) | 🇳🇱 Nederlands | 🇯🇵 日本語 | 🇨🇳 简体中文 |
| 🇷🇺 Русский | 🇹🇷 Türkçe | 🇰🇷 한국어 | 🇵🇱 Polski |
| 🇨🇿 Čeština | 🇺🇦 Українська | 🇸🇪 Svenska | 🇬🇧 English |

- **The whole app, not just the menus.** Settings, tray panel, notifications, error explanations, the
  folder picker, the sharing and version-history windows and the Dolphin right-click actions are all
  translated, with proper plural forms for each language ("1 file" / "2 files" the way your language
  says it).
- **Built in, nothing extra to install.** Translations travel inside the `.deb`, `.rpm` and AppImage.
  They work the moment you open the app, offline, on every distribution.
- **Even the menu entry is translated**, so the app is called something you can read in your launcher.
- **I looked: as far as I can find, no other OneDrive GUI for Linux comes close.** The few that
  translate anything cover one or two languages; most are English-only. If you know of one that does
  more, tell me and I'll fix this sentence.
- **Honest about quality.** The translations were drafted by machine and checked by script (every
  placeholder and plural form is tested), not yet by a native speaker for every language. If a phrase
  reads oddly in your language, a fix is one small text-file edit, and corrections are very welcome.
  See [po/README.md](po/README.md); adding a whole new language takes minutes.

## Why DriveDeck is the better way to use OneDrive on Linux

- **The easiest install, full stop.** Download one file for your system and open it. If the OneDrive
  sync client isn't installed yet, the app installs it for you on most distributions. Sign in with your
  browser, tick your folders, done. I built it so my mom could set up OneDrive on Linux without calling me.
- **Quick and light.** A small native Rust program: no Python, no Java, no built-in web browser to
  load. The tray icon sits at about 10 MB of memory, the panel opens in about half a second, and the
  settings window closes completely when you're done with it.
- **Syncing that never depends on the window.** Each account is a proper background service, so files
  keep syncing with the app closed, after a restart, and even if you never open it again.
- **It looks after you, not just your files.** It tells you when syncing has quietly stopped, warns
  about Git repositories and Windows drives before they bite, takes an instant safety copy before a
  full resync, shows a dry run before any big change, and stops instead of deleting a pile of files online.
- **Everything Windows' OneDrive does, plus more.** Sync badges in Dolphin, Nemo and Caja, version
  history, sharing by link or email, *Who has access* (and *Stop sharing*), Edit in Word/Excel/PowerPoint
  on the web, folder backup, a tray panel, and search straight from KRunner or the GNOME overview.
- **Updates itself in one click.** *Update now* downloads the new version, checks it against the
  release checksums and swaps it in. It even keeps the sync engine itself up to date.
- **Yours to control.** Every setting of the sync client in plain words, with a `--status --json` mode
  for scripts, and a built-in *Report a bug* that shows you everything before anything leaves your computer.

**Sync OneDrive and SharePoint on Linux without the command line.** DriveDeck is the window and tray
icon for the excellent [OneDrive Client for Linux](https://github.com/abraunegg/onedrive) by abraunegg,
which does the actual syncing. Install the app (it sets up the client for you), sign in, pick your
folders. The goal was a full-featured program anyone can install and use without the CLI or deep
knowledge of Linux, in whatever language they think in.

I make ZERO, NONE, ABSOLUTELY NO SUGGESTION OR GUARANTEE this code is safe, does what it says, or won't harm
your PC in some way. You are welcome and encouraged to review the source code 
prior to installing. Again, to be clear, this app is not endorsed by Microsoft
and I'm not affiliated with Microsoft in any way. Since it's a Rust GUI for the existing OneDrive
sync client, syncing issues should go to the original app, which is linked above.



![Status page](docs/screenshots/status-light.png)

<table>
  <tr>
    <td><img src="docs/screenshots/folders-dark.png" alt="Choosing folders"></td>
    <td><img src="docs/screenshots/activity-light.png" alt="Recent activity"></td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/panel-light.png" alt="The panel a click on the tray icon opens" width="380"></td>
    <td><img src="docs/screenshots/panel-dark.png" alt="The panel in dark mode" width="380"></td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/versions-light.png" alt="Version history of a file"></td>
    <td><img src="docs/screenshots/share-dark.png" alt="Sharing a file with people"></td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/access-light.png" alt="Who has access to a file, with Stop sharing"></td>
    <td></td>
  </tr>
</table>

## New in 1.8.1

- **Folders shared with you.** A folder someone shared, added to *My files*, is now in the Folders list like
  any other, to tick or open ([#12](https://github.com/sweatshopking/DriveDeck/issues/12)).

## New in 1.8.0

- **Drives that come and go.** Unplug the drive with your OneDrive folder and plug it back in, and syncing
  carries on by itself, even if your system gives the drive a new place.
- **Bigger or smaller, just in DriveDeck.** *App settings > Appearance* has an *Interface size*, up to 300%,
  for the window and the tray's panel. *Automatic* follows your desktop as before
  ([#10](https://github.com/sweatshopking/DriveDeck/issues/10)).
- **Help after a system upgrade.** On Ubuntu, Linux Mint, and Debian, DriveDeck notices when the sync
  engine's package source is still the one for your old version, and offers to switch it
  ([#9](https://github.com/sweatshopking/DriveDeck/issues/9)).
- **Updates say what went wrong,** in *Details*, ready to copy into a bug report. They also finish when you
  close the window halfway.
- **"Waiting for the network" ends sooner:** as soon as OneDrive answers again.
- **Four more languages:** Polish, Czech, Ukrainian, and Swedish. That makes 16, with English.
- **Ready for DriveDeck Photos,** a new app to see, find, and edit the photos and videos in your cloud. It's
  optional: DriveDeck shows you what it does, once, and can install it for you.
- **Next:** Nextcloud syncing for DriveDeck itself is being built. I hope to bring it in 2.0, before too long.
- **For scripts:** `--add-folder` adds one more online folder to what syncs to this computer.

## New in 1.7.7

This release is mostly about keeping your files safe in rare situations.

- **A slow drive is waited for.** If the drive with your OneDrive folder is slow to answer (a USB
  drive spinning up, a network drive reconnecting), DriveDeck says so and waits, instead of
  getting stuck.
- **Clearer messages.** When you add a folder whose size isn't known yet, DriveDeck says why it
  shows you a preview first. When Cancel is greyed out during a safety copy, it says why.
- **Safer if the window closes unexpectedly.** If DriveDeck's window crashes during a preview,
  the tray now puts your previous settings back before any syncing can start.
- **Only one sync at a time.** *Sync now*, resuming, and turning background sync on now wait
  while a one-time sync is still running, so two syncs never work on the same account at once.
- **Backups follow your sync rules.** A folder your sync rules leave out can't be backed up into
  OneDrive, because it would never upload.
- **Settings changes aren't lost.** When the tray and the window change settings at the same
  moment, both changes are kept.
- **Small fixes** for accounts whose folders share a name, hidden accounts, and a preview that
  couldn't start.

## New in 1.7.6

- **Adding folders is quicker.** When your changes in the *Folders* tab only add folders, syncing
  starts straight away instead of first doing a dry run that scans your whole OneDrive. The safety
  copy and the other safety steps are the same. If you untick a folder or change anything else,
  you still see what would happen first.
- **The tray panel fits small screens.** On a short screen, or with a large display scale, the
  panel now fits on the screen instead of running off the bottom.

## New in 1.7.5

- **New folders on this computer can be ticked.** The *Folders* tab now also lists folders that are
  only on this computer, inside your OneDrive folder, so a folder you just made can be chosen and
  uploaded like any other. Folders the sync engine would never upload (hidden ones, names you've
  told it to skip, names OneDrive doesn't allow) are shown greyed out, with the reason.
- **Back up any folder**, not just Desktop, Documents, Pictures, Music and Videos: pick another
  folder in your home folder, or choose one. It works the same way: your apps keep finding it in
  the same place, and nothing is ever deleted.
- **Safe with USB drives and network shares.** If your OneDrive folder is on another drive and that
  drive isn't there (unplugged, or a share that didn't connect), syncing stops at once and waits,
  showing *Waiting for the drive*, instead of seeing an empty folder and deleting your files online.
  It carries on by itself when the drive is back.
- **Waiting for the network** is shown when the sync engine can't reach Microsoft (after waking up,
  say), instead of an error.
- **Keep my file dates** is on from the start for new accounts, so LibreOffice no longer warns that
  someone else changed your document after it uploads.
- **Check for problems** warns before a big first sync if the sync engine's own notifications are
  on (stopped partway, it could show thousands of them), and gives the right advice for each
  version of the sync engine.
- **Fedora Atomic (Silverblue, Kinoite)**: folders under `/var/mnt` are accepted.

## New in 1.6.0

- **Report a bug, built in.** *App settings → Something not right? → Report a bug…* collects what
  a fix needs (versions, how it was installed, your distribution, desktop and kernel, the sync
  engine's recent status lines) and shows you the whole report before anything leaves your
  computer. File names, your email address, user and computer names and sign-in details are left
  out, and you can edit or delete anything in it. Then open a pre-filled GitHub issue, copy it or
  save it as a file. Nothing is sent by the app itself. From a terminal: `drivedeck --report-bug`.
- **Search OneDrive from the GNOME overview** (deb and rpm packages). Off by default; switch it on
  in *App settings*. What you type is sent to Microsoft only while it's on.
- **The tray hears about updates sooner.** When the window finds a new version, the tray menu
  offers *Update to version X now* straight away, and drops the offer again if the release is
  withdrawn.

## New in 1.5.1

- **KRunner search finds files by name straight away.** Microsoft's search can miss files it
  hasn't indexed yet; names in your synced folders are now searched on this computer too, first,
  with Microsoft's results (contents, files that aren't on this computer) after them.

## New in 1.5.0

A big update: new ways to keep syncing healthy, new things you can do from your file manager, and
the app in your own language.

- **Tells you when syncing has quietly stopped.** If the sync engine keeps running but goes silent
  for more than half an hour (a stuck network call, say), the app restarts it once by itself. If
  that doesn't help, the account shows *Not responding* in red and you get a notification, instead
  of looking "up to date" for days.
- **Fixes a hidden limit on big folders.** Linux limits how many folders can be watched for changes,
  and when it runs out, changes in some folders are missed without any error. The app notices,
  explains, and offers to raise the limit (one password prompt).
- **Folder sizes, and a free-space check.** The folder list shows how big each folder is, and says
  whether what you've just ticked will fit on the drive before you apply it.
- **Warnings that save you trouble.** Git repositories inside OneDrive (syncing their `.git` folders
  can damage them) and OneDrive folders on a Windows drive that Windows' own OneDrive app may also
  use. *Add developer folders…* in Options skips `.git`, `node_modules` and the like in two clicks.
- **Check for problems** in *App settings* (or `drivedeck --doctor`): the sync engine, the tray, each
  account, free disk space, the folder-watch limit and services set up elsewhere, in one list.
  *Make a problem report* writes a file for a bug report with your file names, email address, user
  and computer names and sign-in details left out.
- **See who can open a file, and stop it.** Right-click a file or folder, *OneDrive*, *Who has
  access…* lists every link and person, and *Stop sharing* ends one.
- **Edit Word, Excel and PowerPoint files on the web** from the same menu (no Office needed).
- **A safety copy before a full resync.** On btrfs and XFS the app first copies your OneDrive folder
  in an instant (no extra space until files change), and says where.
- **Keeps the sync engine up to date,** not just installed. It notices new releases from the
  client's own authors, not only the AUR, and shows their important note (for example "the first
  sync will take a long time") before you update.
- **Search OneDrive from KRunner** (Plasma's Alt+Space). Finds files by name (on this computer first)
  or content, including ones that aren't on this computer. Off until you switch it on, because what
  you type is sent to Microsoft.
- **Screenshots saved straight to OneDrive.** A switch in *App settings* points Spectacle or
  Flameshot at a folder in your OneDrive, and puts their setting back when you switch it off.
- **Updates in one click.** When a new version is out, *Update now* (in the tray menu or the window)
  downloads it, checks it against the release's checksums and puts it in place; the tray restarts on
  it by itself. AppImages update without a password; .deb and .rpm installs ask once. AUR users
  update through the AUR as before.
- **Errors in plain words.** When Microsoft can't be reached or reports a problem, the status says
  so in a sentence instead of showing the sync engine's raw error.
- **From the terminal:** `drivedeck --status` (with `--json` for scripts and status bars),
  `--sync-now`, `--print-link <file>` and `--update`.
- **In your language:** German, Spanish, French, Italian, Portuguese (Brazil), Dutch, Japanese,
  Chinese (Simplified), Russian, Turkish, Korean, Polish, Czech, Ukrainian, and Swedish, picked from
  your system's language. The translations are machine-drafted; corrections are welcome (see
  `po/README.md`).
- **Smaller improvements:** the big-delete notification names the folder and how many items; more of
  the client's own "needs a full resync" wording is recognised; uninstalling on Arch removes the
  right package; a custom service that would restart the client in a loop is pointed out.

## New in 1.0.0

- **A new name: DriveDeck for OneDrive.** Upgrading carries everything over by itself: your
  settings, accounts, autostart, menu entry and Dolphin actions. The old package is replaced, and
  old login entries still start the app.
- **Sync badges on your files** in Dolphin, Nemo and Caja: a tick when a file is synced, arrows while
  it's syncing, a warning sign when it couldn't sync, a pause sign while paused. You can switch them
  off in *App settings*.
- **Tells you about syncing started outside the app** (for example a service that starts for every
  user at login) and switches it off only if you ask.
- **Microsoft's errors in plain words**, with Microsoft's own reason kept after the explanation.
- **Faster and smoother**: the settings window and tray stay responsive while they check things,
  big folder lists load quickly, and the app does less work while the settings window is closed.
- **Easier with a keyboard and screen reader**: every control can be reached with the keyboard and
  has a clear name.
- **Fixes**: the tray icon no longer stops answering clicks after a minute, and *Sync now* in the
  settings window now lifts a pause like it does in the tray.
- **Even more careful with your system**: rewritten files keep their permissions, and existing
  client setup files are never overwritten.

## New in 0.4.0

The biggest update before 1.0. Everything below was new since 0.3.5:

- **A tray panel like the one on Windows.** Click the icon for every account's status, the files
  syncing right now with their progress, and recent files with their icons. Click one to open it.
- **Back up this computer's folders** (Desktop, Documents, Pictures, Music, Videos) into OneDrive.
- **Version history** from Dolphin: see a file's earlier versions, open one, or restore it.
- **Share with people** from Dolphin: invite people by email to view or edit, with a message.
- **Editing links** as well as view-only links, from Dolphin's right-click menu.
- **Files changed in two places** are listed, and you choose which version to keep, or both.
- **Says which files didn't sync, and why**, in plain words, with what to do about them.
- **Protection against big deletions**: syncing stops and asks before deleting lots of files online.
- **Choose the direction**: both ways, download only or upload only.
- **Skip what you don't want synced**: hidden files, names, symbolic links, `.nosync` folders, and
  shared folders for work and school accounts.
- **Every client setting, in plain words**, in a new *Advanced* section, with *Show all settings in use*.
- **Government and national clouds** (US GCC High and DoD, Germany, China).
- **Storage warnings** when an account is almost full, and when it's full.
- **Pauses on a metered connection or in power saver**, and carries on by itself afterwards.
- **Quick links** to the OneDrive website, its recycle bin and *Restore your OneDrive*.
- **Stop syncing on Quit**, if you'd like the tray's *Quit* to stop everything.
- **Tells you when a new version is out** (once a day; you can switch it off), and from 1.5.0 on
  installs it when you press *Update now*.
- **A new look**: a new icon, and tray icons that show a green check when everything is synced.
- **Even more careful with your files**: nothing is ever overwritten while moving or backing up
  folders, two sync engines never run on one account, and settings files that can't be read are never
  replaced.

## What it does

It covers what the OneDrive app on Windows does, and then some. In short:

| | |
|---|---|
| **Accounts** | Personal, work or school, SharePoint libraries, government and national clouds, as many as you like |
| **What syncs** | Pick folders, skip by name or type, both ways or one way, schedules, speed limits |
| **Safety** | Dry runs before big changes, big-delete protection, conflicts you settle, nothing overwritten |
| **Everyday use** | Tray panel, notifications, storage warnings, pauses on metered networks and power saver |
| **Windows features** | Folder backup, version history, sharing links and invitations, recycle bin and *Restore your OneDrive* |
| **Control** | Every client setting in plain words, move the OneDrive folder, works alongside the command line |

### Accounts and signing in

- **Personal, work/school and SharePoint.** Add as many accounts and document libraries as you like. For
  SharePoint, paste the site or library address from your browser, or pick from the sites your work
  account belongs to (only sites that account can already open ever appear).
- **Government and national clouds** (US GCC High and DoD, Germany, China) can be chosen when adding
  an account.
- **Signing in and out.** Your browser opens, you log in, and the app picks it up by itself. If Microsoft
  stops accepting a saved sign-in (after a password change, say), the app says so and lets you sign in again.
- **Plays well with an existing setup.** Accounts you already set up for the OneDrive client (including
  `onedrive*.service` units, and config folders kept in a dotfiles manager) show up automatically, and
  everything the app sets up keeps working from the command line.

### Choosing what syncs, and when

- **Choosing folders.** Browse everything in your OneDrive, including folders that aren't on this computer
  yet, and folders that so far are only on this computer, and tick the ones you want. Rules you've written
  into `sync_list` yourself are kept.
- **Choose the direction.** Sync both ways, download only (keep this computer a copy of what's online),
  or upload only (back this computer up to OneDrive).
- **Skip what you don't want synced:** hidden files, files and folders by name, symbolic links, and
  folders holding a `.nosync` file. Work and school accounts can also sync shared folders you've added
  to *My files*.
- **Sync schedules** (for example only overnight, 23:00 to 07:00) and a **speed limit**.
- **Pauses on a metered connection and in power saver** (both can be switched off), then carries on by
  itself. *Sync now* always gets past a pause for an hour.
- **Your choice of when it syncs.** Syncing normally runs all the time; in *App settings* you can make
  *Quit* in the tray icon's menu stop it too, until the app next starts.

### Careful with your files

- **Safe changes.** Anything that makes the client rebuild its view (a "full resync") first runs a dry run
  showing exactly what would be downloaded, uploaded or deleted. Nothing changes until you press Apply,
  and you can switch full resyncs off per account. If the app is closed mid-preview, your settings are
  put back the next time it starts.
- **Protection against big deletions.** If a lot of files are deleted on this computer at once, syncing
  stops before deleting them online too, and asks: delete them online as well, or download them again?
  Either way you see a dry run first. (Put them back from the Trash and press *Sync now* if it was a
  mistake.) You choose how many deleted items count as "a lot".
- **Files changed in two places** are listed with *Compare*, and you choose: keep this computer's
  version, OneDrive's (the other copy goes to the Trash, never deleted outright), or both.
- **Says which files didn't sync, and why.** A file open for editing in SharePoint or Office, one shared
  with you as read-only, and the like are named in plain words, with what to do about them.
- **Never overwrites.** Moving folders, backing them up and settling conflicts never replace a file that
  is already there, even one that appears while the app is working. Copies to another drive are only
  put in place once they're complete.
- **One thing at a time.** While the app is changing an account (signing in, a preview, moving its
  folder, a backup), nothing else can start syncing it, so two sync engines never touch one account.
- **Safe with USB drives and network shares.** When your OneDrive folder is on another drive, syncing
  stops the moment that drive goes and doesn't start while it's away, so the sync engine never mistakes
  an unplugged drive for an empty folder and deletes your files online. It carries on when it's back.
- **Won't sync the wrong folder.** Your home folder, system folders, the app's own settings and other
  accounts' folders are refused, even when reached through a link or on an unplugged drive.
- **Settings are never lost.** A settings file that can't be read is never written over, and a damaged
  one is kept aside before the app starts fresh.

### Tray icon and notifications

- **Tray icon and panel.** Click the icon for a panel like the one on Windows: every account's status,
  the files syncing right now with their progress, and recent files with their icons, each in its own
  scrolling list. Click a file to open it, or show it in its folder. Right-click for a short menu:
  *Sync now*, *Pause for 1 hour / 4 hours / until tomorrow*, *Open folder* and *Settings*.
- **Notifications** when something needs your attention: an error, a resync, signing in again.
- **Storage warnings** when an account is almost full, and again when it's full.
- **Activity view** of what was uploaded, downloaded or deleted, with *Show in folder*.

### The extras from Windows

- **Back up this computer's folders.** Keep Desktop, Documents, Pictures, Music and Videos in OneDrive,
  as on Windows, or any other folder in your home folder. They stay where your apps expect them, and
  nothing is ever deleted: stopping leaves the files in OneDrive.
- **Sync badges on your files**, as in Windows File Explorer: a tick when a file is synced, arrows
  while it's syncing, a warning sign when it couldn't sync, a pause sign while syncing is paused.
  They show in Dolphin (Plasma 6), Nemo and Caja, and can be switched off in *App settings*. The
  .deb and .rpm include the Dolphin part; with the AppImage, *App settings → Add badges to
  Dolphin* installs it with one password prompt. Nemo and Caja need their nemo-python or
  caja-python add-on (from your system's software store) to show them. GNOME Files has no way to
  show them.
- **Version history and sharing from Dolphin.** Right-click a file to see its earlier versions, open
  one or restore it, or invite people by email to view or edit it.
- **Sharing links from Dolphin**: *Copy view-only link*, *Copy editing link* and *View on the OneDrive
  website*. For a personal account, anyone with the link can use it; for a work or school account, only
  people in your organization can, never a public link. The notification says plainly what the link
  allows.
- **Quick links** to the OneDrive website, its recycle bin and *Restore your OneDrive*.

- **Search from KRunner** (Plasma's Alt+Space search): finds files in your OneDrive by name or
  content, including ones that aren't on this computer, and opens the synced copy, or the file
  on the OneDrive website. Off until you turn it on in *App settings*, because what you type
  there is sent to Microsoft.
- **GNOME overview search** works with the deb/rpm packages once switched on in *App settings*.
### Settings and control

- **Every client setting, in plain words.** An *Advanced* section covers the rest of the client's
  options: transfer threads and order, timeouts, HTTP/1.1, file size limits, permissions, local-first
  syncing, webhooks, log files and more. Each one is checked before it's saved, the ones that can lose
  data are marked, and *Show all settings in use* shows exactly what the client is running with.
- **Move the OneDrive folder** to another place or drive, without downloading everything again.
- **Fits your desktop**: light and dark mode, your file manager and your browser.
- **Updates itself in place.** After you install a new version, the tray and an open window switch to it
  on their own. Once a day it looks for a new version and tells you when one is out (you can switch
  that off).
- **Light on your computer.** It's written in Rust, a language that compiles to a small, fast native
  program: no built-in web browser engine, and no Python or Java needed. The download is 10–14 MB.

### From the terminal

You can check syncing, start a sync, or print a sharing link without opening the app:

```sh
drivedeck --status
drivedeck --status --json
drivedeck --status --json --files 20      # also files syncing now and the 20 most recent per account
drivedeck --sync-now
drivedeck --sync-now --account "Personal"
drivedeck --pause 60                      # minutes; or "morning", or "resume"
drivedeck --pause resume --account "Personal"
drivedeck --print-link "/path/to/OneDrive/report.docx"
drivedeck --print-link "/path/to/OneDrive/report.docx" --edit
```

### How much memory and CPU it uses

Measured on a desktop PC with three accounts syncing:

| Part | When it runs | Memory | CPU |
|---|---|---|---|
| Tray icon | All the time | About 10 MB | Practically none: about 1 second of CPU time per 40 minutes |
| Panel (a click on the icon) | Only while it's open; it fully exits when it closes | About 45 MB | A little while open, to keep the lists up to date |
| Log reader, one per account | While the tray runs | 4–5 MB each | Practically none |
| Settings window | Only while it's open; it fully exits when you close it | About 60 MB (up to 140 MB counting graphics libraries shared with other programs) | Near zero once it's drawn |
| AppImage helper (AppImage only, not the .deb or .rpm) | While the app runs | About 16 MB | None |

The OneDrive client, the separate program that does the actual syncing, uses more: from about 15 MB to
several hundred MB per account, depending on how many files that account has.

## Install

### 1. Install DriveDeck

Download it from the [latest release](https://github.com/sweatshopking/DriveDeck/releases/latest):

| Your system | File | How to install |
|---|---|---|
| Ubuntu 22.04+, Linux Mint 21+, Debian 12+, Pop!_OS, Zorin | `drivedeck_…_amd64.deb` | Double-click it, or `sudo apt install ./drivedeck_*.deb` |
| Fedora 41+, openSUSE | `drivedeck-….x86_64.rpm` | Double-click it, or `sudo dnf install ./drivedeck-*.rpm` (openSUSE: `sudo zypper install ./drivedeck-*.rpm`) |
| Anything else, or no admin rights | `DriveDeck-…-x86_64.AppImage` | Right-click → Properties → allow executing, then double-click it. In the app, *App settings → Add to my applications menu*. |

Those are for ordinary PCs. For ARM computers (Raspberry Pi 4/5, ARM laptops) pick the same kind of file
ending in `arm64` / `aarch64`.

Then open **DriveDeck for OneDrive** from your applications menu and follow
the steps. To update, install the newer file the same way.

DriveDeck used to be called "A GUI that works with OneDrive on Linux (unofficial)". Installing
DriveDeck replaces it, and your accounts and settings carry over by themselves. With the AppImage,
start the new file once; you can then delete the old one.

On first start, DriveDeck checks for the OneDrive sync engine and, if it's missing or too old,
installs it for you (see below). That's the only step most people need.

### 2. Optional: installing the sync engine yourself

DriveDeck is the window and tray icon for the free
[OneDrive Client for Linux](https://github.com/abraunegg/onedrive) (version 2.5 or newer), the
separate program that does the actual syncing. **You don't have to install it yourself.** If it's
missing or too old, DriveDeck says so and its **Install it for me** button installs it after asking
for your password. The app notices the client within a few seconds of it being installed, wherever
it came from, Homebrew (`brew install onedrive-cli`) included. A client somewhere unusual can be
picked by hand in *About > Choose the client…*, and changed again at any time.

**Prefer to install it yourself?** Choose *I'll install it myself* in the app, or follow the table
below. The client is a separate program, so it gets its own updates.

| Your system | What *Install it for me* does (or what to do by hand) |
|---|---|
| Fedora | `dnf install onedrive` (the app's .rpm already pulls it in) |
| openSUSE Tumbleweed, Leap 16 | `zypper install onedrive` (Leap 15 only has an old client, so there the app shows the instructions instead) |
| Ubuntu 22.04+, Linux Mint, Debian 11+, Pop!_OS, Zorin, Raspberry Pi OS | These come with an old version of the client that its author no longer supports. So the app adds the place the author recommends getting it from to your computer's list of software sources (like adding a trusted app store), then installs the current version from there. Your normal software updates keep it up to date after that. This is the same setup as the client's [Ubuntu / Debian installation guide](https://github.com/abraunegg/onedrive/blob/master/docs/ubuntu-package-install.md). |
| Arch, Manjaro, EndeavourOS, CachyOS | Arch doesn't include the client, but the AUR (install recipes shared by Arch users) does. The app builds it from there, which takes a few minutes. Normal software updates don't cover the AUR, so the app tells you when a newer client is out and updates it for you. |
| Fedora Silverblue/Kinoite, SteamOS, anything else | No button; the app links to the client's [installation instructions](https://github.com/abraunegg/onedrive/blob/master/docs/install.md). Homebrew's `onedrive-cli` works too, with no system changes: the app finds it by itself |

**Homebrew users:** the `onedrive-cli` formula also offers `brew services start onedrive-cli`. If
DriveDeck runs your syncing, leave that off, or the same account is synced by two copies of the
client at once. DriveDeck warns you if it finds it switched on, and can turn it off for you
(`brew services start onedrive-cli` turns it back on).

### If LibreOffice says someone else changed your file

If you edit documents in your OneDrive folder with LibreOffice, it may warn when you save that the
file was changed by someone else since you opened it, even though nobody else touched it. That
comes from the sync client: after it uploads a file, it sets the file's date on your computer to
the upload time, so LibreOffice thinks the file changed under it. To fix it:

1. Open DriveDeck and choose your account.
2. In its **Advanced** section, under *Transfers*, switch on **Keep my file dates**, then **Save**.

Or, in *App settings > Something not right?*, press **Check for problems**: if LibreOffice is
installed, it lists the accounts that have this off and offers a **Keep my file dates** button that
turns it on for all of them. Syncing restarts by itself. Uploads then go up in pieces, which can be a little slower for many small
files; nothing else changes. Accounts added with DriveDeck 1.7.5 or later have it on from the start
(it needs version 2.5.6 or newer of the sync engine).

### Requirements

- 64-bit Linux with systemd (almost every desktop distribution)
- The OneDrive Client for Linux 2.5 or newer (DriveDeck installs it for you; see "Optional" below)
- For the tray icon, a system tray: built into KDE Plasma, Cinnamon, XFCE, MATE and Budgie. On GNOME, add
  the *AppIndicator and KStatusNotifierItem Support* extension (Ubuntu has it already). Without one,
  syncing, schedules and pauses still work; you just don't see the icon.

## Uninstalling

Use **App settings → Uninstall…**. It asks what should happen to your OneDrive setup:

- **Keep my OneDrive setup** — only the app goes. Your accounts keep syncing in the background with the
  OneDrive Client for Linux, and you can keep using it from the command line.
- **Remove everything** — also stops all background syncing, signs out and deletes every OneDrive sync
  configuration on this computer.

Your synced files stay on the computer either way. Then it removes the app itself (for a .deb or .rpm it
asks for your password). Uninstalling with your package manager instead is the same as *Keep my OneDrive
setup*.

## Where to report problems

- Problems with **syncing itself** (files not syncing, errors from the client): the
  [OneDrive Client for Linux](https://github.com/abraunegg/onedrive/issues).
- Problems with **this app** (a button that doesn't work, something confusing, ideas):
  [this project's issues](https://github.com/sweatshopking/DriveDeck/issues).

## How it works

Each account is a configuration folder for the OneDrive client (`~/.config/onedrive`,
`~/.config/onedrive-work`, …) and a systemd user service that runs `onedrive --monitor` for it, so it keeps
syncing in the background, after a restart, and when the app is closed. The app only writes the client's
normal configuration files.

- Status and activity come from each service's log; controls go through `systemctl --user`.
- Browsing online folders, finding SharePoint libraries, storage use and sharing links use Microsoft Graph
  with the client's saved sign-in, which the app only reads.
- The app's own settings (names, schedules, pauses) live in `~/.config/drivedeck/settings.json`.
- Every week, an automated check makes sure the newest client release still has everything this app
  relies on ([`packaging/check-client-compat.sh`](packaging/check-client-compat.sh)), and opens an issue if not.

## Building from source

You need Rust (via [rustup](https://rustup.rs)) and the development packages for fontconfig, freetype,
xkbcommon and wayland. Then:

```sh
cargo build --release
./target/release/drivedeck
```

To build the release packages the way the GitHub workflow does (needs podman or docker):

```sh
packaging/build-in-containers.sh   # .deb + AppImage on Ubuntu 22.04, .rpm on Fedora 41
```

Tests: `cargo test`. The window can also be driven by a script for end-to-end tests (see
`src/testdrive.rs`, built with `--features test-driver`), and `packaging/smoke-test.sh` installs a built
package on a fresh system and checks that it opens.

## License and credits

GPL-3.0-or-later; see [LICENSE](LICENSE).

- Syncing is done by the [OneDrive Client for Linux](https://github.com/abraunegg/onedrive) by abraunegg
  (GPL-3.0), which you install separately; this app runs it. See
  [packaging/THIRD-PARTY.md](packaging/THIRD-PARTY.md).
- The interface uses [Slint](https://slint.dev) (under its GPL-3.0 license) and
  [ksni](https://github.com/iovxw/ksni) for the tray icon.

This project is not made by or affiliated with Microsoft. OneDrive and SharePoint are trademarks of Microsoft.
