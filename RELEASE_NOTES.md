# Beebeeb Desktop 0.9.11 - faster, even while a large file goes up

0.9.11 is the eleventh alpha of the native Beebeeb Drive app. Large files go up faster, and what your other devices add arrives while a large file goes up. A large file of a backup goes on after a restart, a text stands where you were after a lock, and a new document can be made in a folder you just made, also without a connection. A Mac in Low Power Mode pauses the sync, Account says when keys of other accounts are here, and a large account asks less of your computer. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

**Known limitations:**
- **Shared with me in Finder (Mac):** you can open and copy what is there, but not change it: no renaming, moving, deleting or adding in Finder yet. A copy you make in Finder is locked at first; turn that off under Get Info.
- **Shared files (Mac):** a file somebody shared with you cannot be edited in the app yet.
- **New files in a folder you shared:** what you add from the app to a folder you already shared can be opened by the others only after you share it from the web.
- **"Not now":** when Beebeeb asks whether others may open a file and you choose Not now, that counts for this computer only.
- **Moving or deleting what somebody shared with you:** only the owner can move or delete the shared file or folder itself for now. Moving items between your own folders and somebody else's folder is not possible yet either.
- **Files that are only online in OneDrive (Windows):** they are not backed up. The Backups page names what could not be backed up.
- **Names with an unfinished ending (Windows):** a file you rename to a name ending in `.tmp`, `.part` or `~` while Beebeeb is closed is listed as not sent. It keeps its old name in your account, and you can upload it as a new file from the list.
- **A copy with a time in its name (Windows):** when Beebeeb saves a copy beside a file that has the same name, the copy's name gets a time with a colon, which Windows does not allow. The copy is in Beebeeb and in your account, but not in File Explorer. Give it another name in Beebeeb and it appears there.
- **Linux:** the Linux app cannot sign in yet.

### What's New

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

### Bug Fixes / Hardening

- **A delete of a file you put back** waits while another program holds it open, so the file keeps its versions.
- **A folder deleted for good while a program is in it** is gone here and in the account.
- **What the app saved** is right in Finder while it waits and after it is sent, and a file saved while another program held it open is whole after a power cut.
- **A second Save of a file from an ended share** goes into the same file in Files.
- **Finder** never takes the place of an earlier list after one was made again, and on Windows a start after a damaged list shows its window at once.
- **A start at login on a Mac** says what is so, and is read again when the app comes to the front.
- **A log line for a start** stands as it was written.
- Repairs in keeping files, saving, signing in and sharing.

### Verification

- Tests on macOS, on the final code: the sync engine's library 4505 pass / 0 fail (`test result: ok. 4505 passed`), with its other tests 4639 pass / 0 fail, app 4721 pass / 0 fail, the Finder extension's part 146 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4694 pass / 0 fail, app 4469 pass / 0 fail. On Windows: sync engine 4584 pass / 0 fail.
- By hand on a Mac, with test accounts and a server that takes files straight to storage: a 3.2 GB upload over the update from 0.9.10, whole on the other side; 3.1 GB straight to storage with the app stopped on the way, and the same with that way switched off on the way; a text of an ended share saved twice; a small file from elsewhere while a large one went up; a 3.2 GB backup stopped on the way; the key of an earlier account shown and removed, with the account that is signed in untouched; a saved document that waits, opened from Finder without a connection; a new document in a folder just made, without a connection; a damaged list made again, with Finder after it; a login item removed in System Settings. Every step was right.
- By hand on Windows 11, with test accounts and the same kind of server: a 600 MB upload over the update from 0.9.10, whole on the other side; 300 MB straight to storage with the app stopped on the way, and the same with that way switched off on the way; a small file from elsewhere while a large one went up; a share that ended while the app was offline, with a changed file, a new folder and an open text saved twice; the key of an earlier account shown and removed; files and folders deleted, moved and put back from the Recycle Bin; a file put back and held open by a program, and a folder deleted for good while a program was in it; changes made while the app was closed, stopped or offline; a computer switched off hard right after a save in a program that kept the file open; a sheet saved, locked at once and saved again; signing out and in. Every step was right but one, which is under Known limitations.
- Read and compiled, not tried by hand: Low Power Mode on a Mac, and the other points under What's New and Bug Fixes / Hardening.
- Not measured yet: how much the app reads and how much memory it holds in a very large account.
- Not verified: Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.10

0.9.10 kept your place over a lock and showed your photos in the list. What it could not do yet is on its own release page; what still applies is in the list above.

### What's New in 0.9.10

- **A folder that is not shared with you any more:** what you changed or made there and had not sent yet is in Files. A notice says so, and Sync history has a line for each.
- **After a lock,** a sheet, a document and a presentation stand where you were: the same sheet and cell, the same page, the same slide.
- **The list and the details show the photo itself.** A video has its first picture.
- **What another device adds to a folder you shared** is asked about after about ten minutes.
- **Beebeeb doesn't open when you log in?** Files says so once, with "Turn on".
- **A tool that can't be done in a document** says so.
- **A start at login (Mac)** shows only the b, and "Immediately" locks Beebeeb with the screen.
- **Folders with kept files** are listed in Settings, on Windows and on a Mac.

### Bug Fixes / Hardening in 0.9.10

- **The sidebar (Mac)** marks the page that is open.
- **Version history** of a file in a backup has no Restore, wherever you open it.
- **A photo's picture** that could not be taken at that moment is sent once more.
- **Two questions,** after a Restore and before signing out on a Mac, say what is so.
- Repairs in keeping files, saving, signing in and sharing.
- Behind the screen the hourly check of your folder stays short while one file waits for its name.

### Verification in 0.9.10

- Tests on macOS, on the final code: the sync engine's library 4433 pass / 0 fail (`test result: ok. 4433 passed`), with its other tests 4567 pass / 0 fail, app 4688 pass / 0 fail, the Finder extension's part 146 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4623 pass / 0 fail, app 4438 pass / 0 fail. On Windows: sync engine 4493 pass / 0 fail.
- By hand on a Mac, with two test accounts: a 3.1 GB upload over the update from 0.9.9, whole on the other side; a share that ended while the app was offline or stopped, with a changed sheet, a new document, new folders and a document open with words not saved; saving, locking and saving again; the cell you were in after a lock; words offered again after another program had saved the file; a start at login; "Immediately" and a locked screen; a file added elsewhere while the app restarted, in Finder; the folder with kept files in Settings, for its own account only. Every step was right.

- By hand on Windows 11, with test accounts: a 600 MB upload over the update from 0.9.9, whole on the other side; a share that ended while the app was offline or closed, with a changed file, a new folder and a text open with words not saved; a sheet saved, locked at once and saved again; the cell you were in after a lock; words typed before the app stopped, offered again after another program had saved the file; files and folders deleted, moved and put back from the Recycle Bin; changes made while the app was closed, stopped or offline; a computer switched off hard right after a save; what another device adds to a folder you shared; signing out and in. Every step was right, one of them after a repair that is in this version.
- Read and compiled, not tried by hand: the other points under What's New and Bug Fixes / Hardening.
- Not measured yet: how much the app reads and how much memory it holds in a very large account.
- Not verified: Linux on real hardware.

<!-- app-notes 0.9.11
- Large files go up faster, straight to storage where it is offered.
- While a large file goes up, what your other devices add arrives.
- A large file of a backup goes on where it was after a restart.
- After a lock, a text stands where you were.
- A new document can be made in a folder you just made, also offline.
- Mac: Low Power Mode pauses the sync, with "Sync anyway".
- Account says when keys of other accounts are here, with Remove.
- A large account asks less of your computer.
- A delete waits while another program holds a file you put back.
- Finder shows a saved file right, also after a list was made again.
- A start at login on a Mac says what is so.
- Repairs in keeping files, saving, signing in and sharing.
-->

<!-- changelog
title: Desktop 0.9.11: faster, even while a large file goes up
date: 2026-12-30
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.11
summary: The eleventh alpha of the native app: large files go up faster, what your other devices add arrives while one goes up, and a large account asks less of your computer.
new:
- A new document can be made in a folder you just made, also offline
- Account says when keys of other accounts are here, with Remove
- On a Mac, Low Power Mode pauses the sync, with "Sync anyway"
- A slide tool that the editor cannot do leaves the strip as it was
improved:
- Large files go up faster, straight to storage where it is offered
- While a large file goes up, what your other devices add arrives
- A large file of a backup goes on where it was after a restart
- After a lock, a text stands where you were, in the editor or the reader
- A large account asks less of your computer
note: Alpha channel only.
-->
