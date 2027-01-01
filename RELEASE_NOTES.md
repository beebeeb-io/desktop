# Beebeeb Desktop 0.9.12 - the free trial in the app, and fewer false alarms

0.9.12 is the twelfth alpha of the native Beebeeb Drive app. A new account can start the free trial in the app, without a card. A file that a power cut left empty is not sent as a new version, a folder deleted while a program is in it is gone here and in the account, and after a lock an open text is as you left it. The app no longer says that something is wrong when nothing is. It goes to the alpha channel first and then to the beta channel. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

**Known limitations:**
- **Shared with me in Finder (Mac):** you can open and copy what is there, but not change it: no renaming, moving, deleting or adding in Finder yet. A copy you make in Finder is locked at first; turn that off under Get Info.
- **Shared files (Mac):** a file somebody shared with you cannot be edited in the app yet.
- **New files in a folder you shared:** what you add from the app to a folder you already shared can be opened by the others only after you share it from the web.
- **"Not now":** when Beebeeb asks whether others may open a file and you choose Not now, that counts for this computer only.
- **Moving or deleting what somebody shared with you:** only the owner can move or delete the shared file or folder itself for now. Moving items between your own folders and somebody else's folder is not possible yet either.
- **Files that are only online in OneDrive (Windows):** they are not backed up. The Backups page names what could not be backed up.
- **Names with an unfinished ending (Windows):** a file you rename to a name ending in `.tmp`, `.part` or `~` while Beebeeb is closed is listed as not sent. It keeps its old name in your account, and you can upload it as a new file from the list.
- **A copy with a colon in its name (Windows):** a copy made before with a colon in its name needs another name once.
- **While "Preparing your files" shows (Mac):** a link to Beebeeb opens Files and not its own page, and a Quit from outside the app is not followed. Both work once Files is open.
- **Linux:** the Linux app cannot sign in yet.

### What's New

- **A new account can start the free trial in the app, without a card.**
- **After a lock,** an open text is as you left it, without a question.
- **A document made and saved without a connection** is sent as one file, with your last words.
- **Changes in shared folders** arrive while a large file goes up.
- **"Sync anyway"** stays on after a restart.
- **The status line** says Offline when the server cannot be reached; "Sync stopped" only when the sync stopped.
- **Backups of a phone or another computer** are shown with their folders, also when that device left no status.
- **An open window on a file that somebody stopped sharing** saves into the file in your own Files.
- **Mac: a start that has to read the list of files again** shows a window while you wait.
- **Mac: a save** is in Finder at once.
- **"Make missing thumbnails"** counts every file.

### Bug Fixes / Hardening

- **After a power cut (Windows),** a file that was left empty or filled with zeros is not sent as a new version.
- **A folder deleted while a program is in it (Windows)** is gone here and in the account, and a folder moved into your Desktop, Documents or Pictures is a move, not a delete.
- **The copy made when two devices change one file** has a name every system allows, so it is also in File Explorer.
- **A folder renamed on another device** no longer makes this computer look at all folders again.
- **A notice about a list that was made again** belongs to one account, and a damaged list is put aside once.
- **Mac: copies handed to other apps** are removed when Beebeeb's Finder part stops.
- **Mac: "Keep on this computer"** waits while the folder is being changed, and a folder moved out of a kept shared folder is not kept any more.
- Repairs in keeping files, saving, signing in and sharing.

### Verification

- Tests on macOS, on the final code: the sync engine's library 4566 pass / 0 fail (`test result: ok. 4566 passed`), with its other tests 4700 pass / 0 fail, app 4738 pass / 0 fail, the Finder extension's part 146 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4754 pass / 0 fail, app 4486 pass / 0 fail. On Windows: sync engine 4654 pass / 0 fail.
- By hand on a Mac, with test accounts: a 3 GB upload over the update from 0.9.11, whole on the other side; the server away for a minute; a save in the app, seen in Finder; words not saved over a lock; a new document made and saved twice without a connection; a file of an ended share saved twice; a change by somebody else in a shared folder while a large file went up; signing out while a large file was being opened; a damaged list made again. Every step was right but one, which is under Known limitations: a link or a Quit while "Preparing your files" shows.
- By hand on Windows 11, with test accounts: a large upload over the update from 0.9.11, whole on the other side; a computer switched off hard right after a save, also in a program that kept the file open; a file whose end was left as zeros, held open by a program at the next start; a new sheet, a text and a document made and saved twice without a connection; words not saved over a lock; a file of an ended share saved twice; a change by another device and by somebody else in a shared folder while 300 MB went up; the server away for a minute, and answering with errors for a minute; a folder renamed elsewhere, and two folders that swapped names; a folder deleted while a program was in it; "Keep both" after two devices changed one file, in File Explorer and in the account; files and folders deleted, moved and put back from the Recycle Bin; changes made while the app was closed, stopped or offline; the key of an earlier account shown and removed; signing out and in. Every step was right.
- Read and compiled, not tried by hand when these notes were written: the update from 0.8.25, and the other points under What's New and Bug Fixes / Hardening.
- Not measured yet: how much the app reads and how much memory it holds in a very large account.
- Not verified: Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.11

0.9.11 sent large files faster and kept what your other devices add arriving while one goes up. What it could not do yet is on its own release page; what still applies is in the list above.

### What's New in 0.9.11

- **Large files go up faster.** A file of 64 MB and more is sent straight to storage where the server offers it.
- **While a large file goes up,** what your other devices add, and what others add to a folder you shared, still arrives, also right after a start.
- **A large file of a backup** goes on where it was after a restart.
- **After a lock,** a text stands where you were, in the editor or the reader.
- **A new document** can be made in a folder you just made, also without a connection.
- **On a Mac in Low Power Mode,** the sync pauses, with "Sync anyway".
- **Account says when keys of other accounts are here,** with "Remove..." beside them.
- **A large account asks less of your computer:** keeping a large folder offline, a change in a large shared folder, and a change to a folder look at less of the account.
- **A folder another device made** costs a moment of work in a large account.
- **Small pictures:** an unlock with a large photo library reads less, and "Make missing thumbnails" without a connection stops and says so.
- **A slide tool that the editor cannot do** leaves the strip as it was, and says so.

### Bug Fixes / Hardening in 0.9.11

- **A delete of a file you put back** waits while another program holds it open, so the file keeps its versions.
- **A folder deleted for good while a program is in it** is gone here and in the account.
- **What the app saved** is right in Finder while it waits and after it is sent, and a file saved while another program held it open is whole after a power cut.
- **A second Save of a file from an ended share** goes into the same file in Files.
- **Finder** never takes the place of an earlier list after one was made again, and on Windows a start after a damaged list shows its window at once.
- **A start at login on a Mac** says what is so, and is read again when the app comes to the front.
- **A log line for a start** stands as it was written.
- Repairs in keeping files, saving, signing in and sharing.

### Verification in 0.9.11

- Tests on macOS, on the final code: the sync engine's library 4505 pass / 0 fail (`test result: ok. 4505 passed`), with its other tests 4639 pass / 0 fail, app 4721 pass / 0 fail, the Finder extension's part 146 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4694 pass / 0 fail, app 4469 pass / 0 fail. On Windows: sync engine 4584 pass / 0 fail.
- By hand on a Mac, with test accounts and a server that takes files straight to storage: a 3.2 GB upload over the update from 0.9.10, whole on the other side; 3.1 GB straight to storage with the app stopped on the way, and the same with that way switched off on the way; a text of an ended share saved twice; a small file from elsewhere while a large one went up; a 3.2 GB backup stopped on the way; the key of an earlier account shown and removed, with the account that is signed in untouched; a saved document that waits, opened from Finder without a connection; a new document in a folder just made, without a connection; a damaged list made again, with Finder after it; a login item removed in System Settings. Every step was right.
- By hand on Windows 11, with test accounts and the same kind of server: a 600 MB upload over the update from 0.9.10, whole on the other side; 300 MB straight to storage with the app stopped on the way, and the same with that way switched off on the way; a small file from elsewhere while a large one went up; a share that ended while the app was offline, with a changed file, a new folder and an open text saved twice; the key of an earlier account shown and removed; files and folders deleted, moved and put back from the Recycle Bin; a file put back and held open by a program, and a folder deleted for good while a program was in it; changes made while the app was closed, stopped or offline; a computer switched off hard right after a save in a program that kept the file open; a sheet saved, locked at once and saved again; signing out and in. Every step was right but one, which is under Known limitations.
- Read and compiled, not tried by hand: Low Power Mode on a Mac, and the other points under What's New and Bug Fixes / Hardening.
- Not measured yet: how much the app reads and how much memory it holds in a very large account.
- Not verified: Linux on real hardware.

<!-- app-notes 0.9.12
- Do you come from 0.8.25? All your PCs need this update: update each one.
- A new account can start the free trial in the app, without a card.
- After a power cut, a file that was left empty is not sent as a new version.
- A folder deleted while a program is in it is gone here and in your account.
- After a lock, an open text is as you left it, without a question.
- A document made and saved offline is sent as one file, with your last words.
- "Sync stopped" is only said when the sync stopped. Otherwise it says Offline.
- Changes in shared folders arrive while a large file goes up.
- Backups of your other devices are shown with their folders.
- On a Mac, a save is in Finder at once.
- The copy made when two devices change one file is in File Explorer too.
- Repairs in keeping files, saving, signing in and sharing.
-->

<!-- changelog
title: Desktop 0.9.12: the free trial in the app, and fewer false alarms
date: 2027-01-01
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.12
summary: A new account can start the free trial in the app, without a card. A file that a power cut left empty is not sent as a new version, and the app no longer says that something is wrong when nothing is.
new:
- A new account can start the free trial in the app, without a card
- Changes in shared folders arrive while a large file goes up
- "Sync anyway" stays on after a restart
- Backups of your other devices are shown with their folders
improved:
- After a power cut, a file that was left empty is not sent as a new version
- After a lock, an open text is as you left it, without a question
- A document made and saved offline is sent as one file, with your last words
- "Sync stopped" is only said when the sync stopped
- On a Mac, a save is in Finder at once
- The copy made when two devices change one file has a name every system allows
note: Alpha and beta channels.
-->
