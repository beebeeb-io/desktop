# Beebeeb Desktop 0.9.8 - less waiting

0.9.8 is the eighth alpha of the native Beebeeb Drive app. It makes the slow moments shorter: a change from another device is here within seconds, Trash and very large folders open sooner, and a large upload goes on after a quit. It also repairs places where a press gave no answer or where something you typed or changed could get lost. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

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

### Bug Fixes / Hardening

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

### Verification

- Tests on macOS, on the final code: the sync engine's library 4285 pass / 0 fail (`test result: ok. 4285 passed`), with its other tests 4419 pass / 0 fail, app 4584 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4469 pass / 0 fail, app 4341 pass / 0 fail. On Windows: sync engine 4321 pass / 0 fail, two of them at the second try.
- By hand on a Mac, with two test accounts: a new document typed in and saved, also with a lock of the app before the first save, and the rest of the list for a Mac. Every step was right.
- By hand on Windows 11, with test accounts: a 600 MB upload over the update from 0.9.7 and over a quit, whole on the other side both times; a sheet and a received text changed and saved; text typed while the app locked, back after a quit and an unlock; files and folders deleted, moved and put back from the Recycle Bin; sharing from the app; a start with a damaged list on the PC; signing out and in.
- Seen by hand and not repaired yet, on Windows: a folder you empty and delete at once can come back empty, one of nine downloaded files that came back from the Recycle Bin had no green mark, and Beebeeb can ask a few minutes later than before whether to share a folder you moved into a shared one.
- Read and compiled, not tried by hand: the other points under What's New and Bug Fixes.

- Not verified: Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

Coming from 0.8.25 on Windows:

- All your Windows PCs need this update, so update each one. A Windows PC that still has 0.8.25 can no longer send changes to files that this version saved.
- Was Beebeeb installed for all users of a PC? Windows asks for an administrator's permission, and this version is installed for you only. Other people on that PC no longer have Beebeeb until they install it themselves. Their files in Beebeeb stay.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.7

0.9.7 put what others share with you in Finder on a Mac, and let Drive sign in with another Beebeeb app on that Mac. What it could not do yet is on its own release page; what still applies is in the list above.

### What's New in 0.9.7

- **Shared with me in Finder (Mac).** Files and folders others share with you stand in a folder "Shared with me" in Beebeeb. A new version, another name or a deleted file from the owner shows there by itself, and a share that ends goes away. If you have a folder with that name yourself, it stays beside it with a few characters after its name, on this Mac only.
- **Shared files offline (Mac).** Make available offline works for files and folders others share with you.
- **Continue as (Mac).** When another Beebeeb app on your Mac is signed in, Drive's sign-in page shows that account. One press and Touch ID, or your Mac's password, signs you in, without your Beebeeb password or your 12 words. It never happens by itself, and signing out of one app leaves the other signed in. It works with versions of our other apps that have it too.

### Bug Fixes / Hardening in 0.9.7

**Your account**

- **Signing out:** it ends the session on our servers first, and when your computer's password store does not answer, Beebeeb says so and finishes at the next start.
- **Signing out (Mac):** the Beebeeb folder leaves Finder also when Beebeeb was stopped halfway.
- **Cancelling the deletion of your account:** it goes on when you leave the page, and says so when it did not work.

**Files and sync**

- **A folder whose list could not be read:** it is tried again. It never counts as an empty folder.
- **"Back this up anyway":** your choice is kept from the moment you press.
- **A new file you throw away before it was sent:** it no longer counts as waiting.
- **What did not sync:** the number goes down as soon as nothing is left of a change.
- **Open in another app (Mac):** it works from the preview too, and says what became of it.

**Shared folders (Windows)**

- **Folders shared with you under the same name:** the ones that showed as one folder in File Explorer get a place each. Did you add something there that was not sent yet? Then Beebeeb lists it: take it out of the folder, and each of them gets its own place.
- **A share that ended:** what you added there and was not sent yet stays in that folder on your PC. A new share with that name gets a folder of its own.

**Documents and sheets**

- **Leaving a sheet right after Enter:** Beebeeb asks about the change you just typed.
- **Sum, Average and Count:** they show once every selected cell is read.

### Verification in 0.9.7

- Tests on macOS, on the final code: the sync engine's library 4211 pass / 0 fail (`test result: ok. 4211 passed`), app 4490 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4394 pass / 0 fail, app 4257 pass / 0 fail. On Windows: sync engine 4253 pass / 0 fail, two of them at the second try.
- By hand on a Mac, with two test accounts: the update from 0.9.6, signing out and in, and 18 shared files and folders in Finder: opening and copying them, every way to change them refused, a rename, a new version and a delete by the owner, a share that ends and one that is left, offline without a connection, and an own folder with the same name. Continue as in both directions with Beebeeb Pass: the right address, cancelling signs nothing in, and signing out of one leaves the other signed in.
- By hand on Windows 11, with two test accounts: the update from 0.9.5, folders shared under the same name that stood in one place, a new file among them, a share that ended and another with its name, a start with the list on the PC made anew, a file sent and one opened that was online only, signing out and in, and deleting an account asked for and cancelled. Every step was right.
- Read and compiled, not tried by hand: the other repairs under Bug Fixes.
- Not verified: Linux on real hardware.

<!-- app-notes 0.9.8
- All your PCs need this update: update each one.
- Changes from your other devices are here within seconds.
- A large upload goes on after a quit or restart, within the hour.
- Mac: video and sound that are only online play while they come in.
- Arrow keys go from photo to photo.
- A new Excel file has a grid to type in.
- Mac: Finder opens folders of any size, and says why a file is not sent.
- Trash opens at once.
- One file that did not sync says so, and the rest goes on.
- Windows: files put back from the Recycle Bin get their green mark again.
- Repairs in signing in and sharing.
-->

<!-- changelog
title: Desktop 0.9.8: less waiting
date: 2026-12-28
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.8
summary: The eighth alpha of the native app: changes from other devices arrive within seconds, large uploads go on after a restart, and large folders and Trash open sooner.
new:
- A large upload goes on where it was after a quit, an update or a restart
- Video and sound that are only online play while they come in on a Mac
- Arrow keys go from photo to photo
improved:
- Changes from your other devices arrive within seconds
- Trash and very large folders open sooner
- A new Excel file has a grid to type in
note: Alpha channel only.
-->
