# Beebeeb Desktop 0.9.13 - Beebeeb for Macs with an Intel processor

0.9.13 is the thirteenth alpha of the native Beebeeb Drive app. There is now one Mac app for every Mac with macOS 14 or newer, with Apple silicon or with an Intel processor. For Windows it is the same app as 0.9.12. It goes to the alpha channel first and then to the beta channel. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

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

- **Macs with an Intel processor.** The download for the Mac and its updates are one file for both kinds of Mac. You don't have to choose.
- **The download for the Mac is larger,** because both kinds are in it.

### Bug Fixes / Hardening

- The Mac app is not packed when one of its programs misses a kind of Mac, or cannot find a library there.

### Verification

- Tests on a real Mac with an Intel processor (macOS 26), on the code of the app as it ships: the sync engine with its other tests 4699 pass / 1 fail, app 4737 pass / 1 fail, Office helper's sandbox 89 pass / 2 fail, updater 106 pass / 0 fail, install service 23 pass / 0 fail. The four that failed counted on a Mac with Apple silicon or on a faster machine; the tests are repaired, and no code of the app changed for it. On Apple silicon: Office sandbox 91 pass / 0 fail, updater 106 pass / 0 fail. The code of the app is that of 0.9.12, but for how it is packed and which update file a Mac takes; the counts of 0.9.12 are below.
- By hand on a Mac with Apple silicon, with test accounts: a signed test build over the published 0.9.12. It started signed in with its files; a file read in Finder was the same as on the server; a file written in Finder went up; a document was opened, changed and saved, and the change was in Finder and on the server; signing out and in. Every step was right.
- Not seen on a real Mac with an Intel processor: signing in, Finder with files in it, a document in the signed app, Touch ID, and how fast it is.
- Windows: built from the same code as 0.9.12, not tried again by hand.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.12

0.9.12 brought the free trial into the app and took away false alarms. What still applies of its limits is in the list above.

### What's New in 0.9.12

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

### Bug Fixes / Hardening in 0.9.12

- **After a power cut (Windows),** a file that was left empty or filled with zeros is not sent as a new version.
- **A folder deleted while a program is in it (Windows)** is gone here and in the account, and a folder moved into your Desktop, Documents or Pictures is a move, not a delete.
- **The copy made when two devices change one file** has a name every system allows, so it is also in File Explorer.
- **A folder renamed on another device** no longer makes this computer look at all folders again.
- **A notice about a list that was made again** belongs to one account, and a damaged list is put aside once.
- **Mac: copies handed to other apps** are removed when Beebeeb's Finder part stops.
- **Mac: "Keep on this computer"** waits while the folder is being changed, and a folder moved out of a kept shared folder is not kept any more.
- Repairs in keeping files, saving, signing in and sharing.

### Verification in 0.9.12

- Tests on macOS, on the final code: the sync engine's library 4566 pass / 0 fail (`test result: ok. 4566 passed`), with its other tests 4700 pass / 0 fail, app 4738 pass / 0 fail, the Finder extension's part 146 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4754 pass / 0 fail, app 4486 pass / 0 fail. On Windows: sync engine 4654 pass / 0 fail.
- By hand on a Mac, with test accounts: a 3 GB upload over the update from 0.9.11, whole on the other side; the server away for a minute; a save in the app, seen in Finder; words not saved over a lock; a new document made and saved twice without a connection; a file of an ended share saved twice; a change by somebody else in a shared folder while a large file went up; signing out while a large file was being opened; a damaged list made again. Every step was right but one, which is under Known limitations: a link or a Quit while "Preparing your files" shows.
- By hand on Windows 11, with test accounts: a large upload over the update from 0.9.11, whole on the other side; a computer switched off hard right after a save, also in a program that kept the file open; a file whose end was left as zeros, held open by a program at the next start; a new sheet, a text and a document made and saved twice without a connection; words not saved over a lock; a file of an ended share saved twice; a change by another device and by somebody else in a shared folder while 300 MB went up; the server away for a minute, and answering with errors for a minute; a folder renamed elsewhere, and two folders that swapped names; a folder deleted while a program was in it; "Keep both" after two devices changed one file, in File Explorer and in the account; files and folders deleted, moved and put back from the Recycle Bin; changes made while the app was closed, stopped or offline; the key of an earlier account shown and removed; signing out and in. Every step was right.
- Read and compiled, not tried by hand when these notes were written: the update from 0.8.25, and the other points under What's New and Bug Fixes / Hardening.
- Not measured yet: how much the app reads and how much memory it holds in a very large account.
- Not verified: Linux on real hardware.

<!-- app-notes 0.9.13
- Beebeeb now also runs on Macs with an Intel processor.
- On a Mac with Apple silicon and on Windows nothing else changes.
-->

<!-- changelog
title: Desktop 0.9.13: Beebeeb for Macs with an Intel processor
date: 2027-01-02
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.13
summary: There is now one Mac app for every Mac with macOS 14 or newer, with Apple silicon or with an Intel processor.
new:
- Beebeeb runs on Macs with an Intel processor
improved:
- One download for every Mac
note: Alpha and beta channels.
-->
