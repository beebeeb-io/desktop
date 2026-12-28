# Beebeeb Desktop 0.9.9 - quieter

0.9.9 is the ninth alpha of the native Beebeeb Drive app. It makes the app quieter, above all in a very large account: it reads its own list less when nothing changes, and on Windows it holds less memory and a later start is ready sooner. It also puts right things you noticed in 0.9.8. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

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

- **In a very large account** the app is quiet: when nothing changes, it reads much less of its own list.
- **Less memory, and a later start is ready sooner (Windows).**
- **"Discard my changes" keeps your words** until you close the file, with Restore beside them.
- **After a lock,** a save you made just before it is known as yours: the next Save goes on without a question. Files shows the folder you were in.
- **A folder shared with you** stands under Shared when you open it.
- **Sync history** says "Put back from Trash" for what came back.

### Bug Fixes / Hardening

- **Messages at the bottom** such as "Saved as version 2" or "Copied" go by themselves.
- **A name typed at once** in New document or New text file is whole.
- **Green marks after the Recycle Bin (Windows):** a downloaded file you put back gets its mark again.
- **Sizes and dates (Mac)** are written the way of your region, and the shortcuts page shows the zoom keys as signs.
- Repairs in keeping files, saving, signing in and sharing.
- Behind the screen the app does less work at rest and after a change.

### Verification

- Tests on macOS, on the final code: the sync engine's library 4346 pass / 0 fail (`test result: ok. 4346 passed`), with its other tests 4480 pass / 0 fail, app 4633 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4530 pass / 0 fail, app 4385 pass / 0 fail. On Windows: sync engine 4392 pass / 0 fail, two of them at the second try.
- By hand on a Mac, with two test accounts: saving, locking and saving again; the last copy of a file the account does not have; an own folder named as the shared one after signing out and in; a change in a share that ended; a name typed at once. Every step was right, some after a repair that is in this version.

- By hand on Windows 11, with test accounts: a 600 MB upload over the update from 0.9.8, whole on the other side; a sheet saved, locked at once and saved again, also when it was closed and opened in between; words in an open cell and in a text over a lock; another device's version taken and the own words back with Restore; files and folders deleted, moved and put back from the Recycle Bin; changes made while the app was closed, stopped or offline; sharing from the app; a share that ended with a change not sent yet; signing out and in. Every step was right but the one below.
- Seen by hand and not repaired yet, on Windows: a file deleted without a connection and put back from the Recycle Bin more than a minute later goes up as a new file, and its earlier versions stay in Trash.
- Seen on a Mac and not repaired yet: a start at login opens the window too.
- Not measured yet: how much the app reads and how much memory it holds in a very large account.
- Read and compiled, not tried by hand: the other points under What's New and Bug Fixes / Hardening.
- Not verified: Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

Coming from 0.8.25 on Windows:

- All your Windows PCs need this update, so update each one. A Windows PC that still has 0.8.25 can no longer send changes to files that this version saved.
- Was Beebeeb installed for all users of a PC? Windows asks for an administrator's permission, and this version is installed for you only. Other people on that PC no longer have Beebeeb until they install it themselves. Their files in Beebeeb stay.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.8

0.9.8 made the slow moments shorter: changes from another device arrive within seconds, and Trash and large folders open sooner. What it could not do yet is on its own release page; what still applies is in the list above.

### What's New in 0.9.8

- **Changes from your other devices** are here within a few seconds.
- **A large upload goes on where it was** after a quit, an update or a restart, when Beebeeb is back within the hour.
- **Video and sound that are only online (Mac)** play while they still come in. If the connection goes, the page says why it stopped.
- **Arrow keys between photos.** With a photo open from a folder, Left and Right go to the previous and the next one, and the photos around it stand below it.
- **Rows to type in.** A new Excel file opens with a grid, and a sheet has room below and beside what is filled.
- **A folder of any size opens in Finder (Mac),** with all its files.
- **Trash opens at once** and the rest follows, also when it holds very many items.
- **The start says "Starting"** while sync gets ready (Mac).
- **One file that did not sync says so.** You see "Some items didn't sync" with the way to the list, and the rest goes on.
- **Green marks after the Recycle Bin (Windows).** Downloaded files you put back get their green mark again.

### Bug Fixes / Hardening in 0.9.8

**Files and sync**

- **Uploads:** the bar keeps moving, and when a connection hangs, sending goes on by itself after about a minute.
- **Changes made without a connection:** they go out right after Beebeeb starts with a connection.
- **Names:** a file or a new folder keeps the name you gave it.
- **A file your account's list does not name:** it keeps its copy on this computer, and Beebeeb's Free up space and the download limit leave it.
- **A file that can't be sent (Mac):** Finder says why.
- **A large file opened from Finder (Mac):** it is written to disk as it comes, and its bar keeps moving.

**Documents and sheets**

- **Large selections:** Sum, Average and Count come by themselves, and Delete empties all of it or says why not.
- **Leaving right after typing or pasting:** Beebeeb asks about the change. Words a cell does not accept come back in that cell.
- **When the app locks itself:** what you were typing is still there after you unlock.
- **Files from a file request:** Save keeps your version as a new file next to the one you received.
- **New documents** open right away, and after saving a copy the window shows the copy.

**Photos and large folders**

- **A new computer:** the newest photos are there when you open Photos, and the rest comes in faster.
- **Tiles** are sharp at three, four and five across, renamed or moved photos keep their pictures, and coming back to Photos the grid stands where it was.
- **Very large photos** open, also of 100 megapixels.
- **Photos in folders shared with you** stand under the day they were taken, where that is known.
- **Folders with tens of thousands of files** open in their order without a hitch.
- **Free up space on a folder (Windows)** is done right away in a large account.

**Everything else**

- **A video or a song that is only online** starts sooner and seeks faster.
- **Settings and Choose folders** answer at the press, also with thousands of folders.
- **A place that does not open** is said where you are.
- **Find in a long text** and **Open in another app** right after the start work without stalling.
- **Updates** that start before the network is back wait for it, and on a Mac the shortcuts window names a Mac's keys.
- Repairs in signing in and sharing.
- Behind the screen there is less waking and waiting: on Windows at rest, in a first backup and at presses that change something.

### Verification in 0.9.8

- Tests on macOS, on the final code: the sync engine's library 4285 pass / 0 fail (`test result: ok. 4285 passed`), with its other tests 4419 pass / 0 fail, app 4584 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4469 pass / 0 fail, app 4341 pass / 0 fail. On Windows: sync engine 4321 pass / 0 fail, two of them at the second try.
- By hand on a Mac, with two test accounts: a new document typed in and saved, also with a lock of the app before the first save, and the rest of the list for a Mac. Every step was right.
- By hand on Windows 11, with test accounts: a 600 MB upload over the update from 0.9.7 and over a quit, whole on the other side both times; a sheet and a received text changed and saved; text typed while the app locked, back after a quit and an unlock; files and folders deleted, moved and put back from the Recycle Bin; sharing from the app; a start with a damaged list on the PC; signing out and in.
- Read and compiled, not tried by hand: the other points under What's New and Bug Fixes.

- Not verified: Linux on real hardware.

<!-- app-notes 0.9.9
- All your PCs need this update: update each one.
- A very large account: the app is quiet and reads less.
- Windows: less memory, and a later start is ready sooner.
- "Discard my changes" keeps your words until you close the file.
- After an unlock, Files shows the folder you were in.
- A shared folder stands under Shared, and Sync history says "Put back from Trash".
- Messages at the bottom go by themselves.
- A name typed at once in a new document is whole.
- Windows: green marks after the Recycle Bin.
- Mac: sizes and dates the way of your region.
- Repairs in keeping files, saving, signing in and sharing.
-->

<!-- changelog
title: Desktop 0.9.9: quieter
date: 2026-12-28
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.9
summary: The ninth alpha of the native app: quieter in very large accounts, less memory and a sooner start on Windows, and small things put right.
new:
- "Discard my changes" keeps your words until you close the file
- Sync history says what was put back from Trash
improved:
- The app reads much less of its own list in a very large account
- Less memory and a sooner start on Windows
- A folder shared with you stands under Shared
note: Alpha channel only.
-->
