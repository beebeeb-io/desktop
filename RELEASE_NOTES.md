# Beebeeb Desktop 0.9.10 - your place is kept

0.9.10 is the tenth alpha of the native Beebeeb Drive app. When a folder is not shared with you any more, what you had not sent yet is in Files. A sheet, a document and a presentation stand where you were after a lock, and the list shows your photos themselves. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

**Known limitations:**
- **Shared with me in Finder (Mac):** you can open and copy what is there, but not change it: no renaming, moving, deleting or adding in Finder yet. A copy you make in Finder is locked at first; turn that off under Get Info.
- **Shared files (Mac):** a file somebody shared with you cannot be edited in the app yet.
- **New files in a folder you shared:** what you add from the app to a folder you already shared can be opened by the others only after you share it from the web.
- **"Not now":** when Beebeeb asks whether others may open a file and you choose Not now, that counts for this computer only.
- **Moving or deleting what somebody shared with you:** only the owner can move or delete the shared file or folder itself for now. Moving items between your own folders and somebody else's folder is not possible yet either.
- **Files that are only online in OneDrive (Windows):** they are not backed up. The Backups page names what could not be backed up.
- **Names with an unfinished ending (Windows):** a file you rename to a name ending in `.tmp`, `.part` or `~` while Beebeeb is closed is listed as not sent. It keeps its old name in your account, and you can upload it as a new file from the list.
- **Linux:** the Linux app cannot sign in yet.

### What's New

- **A folder that is not shared with you any more:** what you changed or made there and had not sent yet is in Files. A notice says so, and Sync history has a line for each.
- **After a lock,** a sheet, a document and a presentation stand where you were: the same sheet and cell, the same page, the same slide.
- **The list and the details show the photo itself.** A video has its first picture.
- **What another device adds to a folder you shared** is asked about after about ten minutes.
- **Beebeeb doesn't open when you log in?** Files says so once, with "Turn on".
- **A tool that can't be done in a document** says so.
- **A start at login (Mac)** shows only the b, and "Immediately" locks Beebeeb with the screen.
- **Folders with kept files** are listed in Settings, on Windows and on a Mac.

### Bug Fixes / Hardening

- **The sidebar (Mac)** marks the page that is open.
- **Version history** of a file in a backup has no Restore, wherever you open it.
- **A photo's picture** that could not be taken at that moment is sent once more.
- **Two questions,** after a Restore and before signing out on a Mac, say what is so.
- Repairs in keeping files, saving, signing in and sharing.
- Behind the screen the hourly check of your folder stays short while one file waits for its name.

### Verification

- Tests on macOS, on the final code: the sync engine's library 4433 pass / 0 fail (`test result: ok. 4433 passed`), with its other tests 4567 pass / 0 fail, app 4688 pass / 0 fail, the Finder extension's part 146 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4623 pass / 0 fail, app 4438 pass / 0 fail. On Windows: sync engine 4493 pass / 0 fail.
- By hand on a Mac, with two test accounts: a 3.1 GB upload over the update from 0.9.9, whole on the other side; a share that ended while the app was offline or stopped, with a changed sheet, a new document, new folders and a document open with words not saved; saving, locking and saving again; the cell you were in after a lock; words offered again after another program had saved the file; a start at login; "Immediately" and a locked screen; a file added elsewhere while the app restarted, in Finder; the folder with kept files in Settings, for its own account only. Every step was right.

- By hand on Windows 11, with test accounts: a 600 MB upload over the update from 0.9.9, whole on the other side; a share that ended while the app was offline or closed, with a changed file, a new folder and a text open with words not saved; a sheet saved, locked at once and saved again; the cell you were in after a lock; words typed before the app stopped, offered again after another program had saved the file; files and folders deleted, moved and put back from the Recycle Bin; changes made while the app was closed, stopped or offline; a computer switched off hard right after a save; what another device adds to a folder you shared; signing out and in. Every step was right, one of them after a repair that is in this version.
- Read and compiled, not tried by hand: the other points under What's New and Bug Fixes / Hardening.
- Not measured yet: how much the app reads and how much memory it holds in a very large account.
- Not verified: Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

Coming from 0.8.25 on Windows:

- All your Windows PCs need this update, so update each one. A Windows PC that still has 0.8.25 can no longer send changes to files that this version saved.
- Was Beebeeb installed for all users of a PC? Windows asks for an administrator's permission, and this version is installed for you only. Other people on that PC no longer have Beebeeb until they install it themselves. Their files in Beebeeb stay.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.9

0.9.9 made the app quieter, above all in a very large account. What it could not do yet is on its own release page; what still applies is in the list above.

### What's New in 0.9.9

- **In a very large account** the app is quiet: when nothing changes, it reads much less of its own list.
- **Less memory, and a later start is ready sooner (Windows).**
- **"Discard my changes" keeps your words** until you close the file, with Restore beside them.
- **After a lock,** a save you made just before it is known as yours: the next Save goes on without a question. Files shows the folder you were in.
- **A folder shared with you** stands under Shared when you open it.
- **Sync history** says "Put back from Trash" for what came back.

### Bug Fixes / Hardening in 0.9.9

- **Messages at the bottom** such as "Saved as version 2" or "Copied" go by themselves.
- **A name typed at once** in New document or New text file is whole.
- **Green marks after the Recycle Bin (Windows):** a downloaded file you put back gets its mark again.
- **Sizes and dates (Mac)** are written the way of your region, and the shortcuts page shows the zoom keys as signs.
- Repairs in keeping files, saving, signing in and sharing.
- Behind the screen the app does less work at rest and after a change.

### Verification in 0.9.9

- Tests on macOS, on the final code: the sync engine's library 4346 pass / 0 fail (`test result: ok. 4346 passed`), with its other tests 4480 pass / 0 fail, app 4633 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4530 pass / 0 fail, app 4385 pass / 0 fail. On Windows: sync engine 4392 pass / 0 fail, two of them at the second try.
- By hand on a Mac, with two test accounts: saving, locking and saving again; the last copy of a file the account does not have; an own folder named as the shared one after signing out and in; a change in a share that ended; a name typed at once. Every step was right, some after a repair that is in this version.

- By hand on Windows 11, with test accounts: a 600 MB upload over the update from 0.9.8, whole on the other side; a sheet saved, locked at once and saved again, also when it was closed and opened in between; words in an open cell and in a text over a lock; another device's version taken and the own words back with Restore; files and folders deleted, moved and put back from the Recycle Bin; changes made while the app was closed, stopped or offline; sharing from the app; a share that ended with a change not sent yet; signing out and in.
- Not measured yet: how much the app reads and how much memory it holds in a very large account.
- Read and compiled, not tried by hand: the other points under What's New and Bug Fixes / Hardening.
- Not verified: Linux on real hardware.

<!-- app-notes 0.9.10
- All your PCs need this update: update each one.
- A folder no longer shared with you: what you had not sent is in Files.
- After a lock, sheets, documents and presentations keep your place.
- The list and the details show the photo itself.
- What another device adds to a shared folder is asked about after ten minutes.
- Files says once when Beebeeb does not open at login.
- A tool that can't be done in a document says so.
- Mac: a start at login shows only the b.
- Mac: "Immediately" locks with the screen.
- Folders with kept files are listed in Settings.
- Repairs in keeping files, saving, signing in and sharing.
-->

<!-- changelog
title: Desktop 0.9.10: your place is kept
date: 2026-12-29
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.10
summary: The tenth alpha of the native app: your place is kept over a lock, the list shows your photos, and what you had not sent to a folder no longer shared with you is in Files.
new:
- What you had not sent to a folder that is no longer shared with you is in Files
- The list and the details panel show the photo itself
- Files says once when Beebeeb does not open at login
- A tool that can't be done in a document says so
improved:
- Sheets, documents and presentations stand where you were after a lock
- What another device adds to a shared folder is asked about after ten minutes
- On a Mac, a start at login shows only the b, and "Immediately" locks with the screen
note: Alpha channel only.
-->
