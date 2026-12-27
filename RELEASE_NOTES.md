# Beebeeb Desktop 0.9.7 - what others share with you, in Finder

0.9.7 is the seventh alpha of the native Beebeeb Drive app. On a Mac, the files and folders others share with you now stand in Finder, and if another Beebeeb app on that Mac is signed in, Drive can sign in with it. On a Mac and on Windows, some things that could go wrong when signing out, in a spreadsheet and in the list of what waits are repaired. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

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

- **Shared with me in Finder (Mac).** Files and folders others share with you stand in a folder "Shared with me" in Beebeeb. A new version, another name or a deleted file from the owner shows there by itself, and a share that ends goes away. If you have a folder with that name yourself, it stays beside it with a few characters after its name, on this Mac only.
- **Shared files offline (Mac).** Make available offline works for files and folders others share with you.
- **Continue as (Mac).** When another Beebeeb app on your Mac is signed in, Drive's sign-in page shows that account. One press and Touch ID, or your Mac's password, signs you in, without your Beebeeb password or your 12 words. It never happens by itself, and signing out of one app leaves the other signed in. It works with versions of our other apps that have it too.

### Bug Fixes / Hardening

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

### Verification

- Tests on macOS, on the final code: the sync engine's library 4211 pass / 0 fail (`test result: ok. 4211 passed`), app 4490 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4394 pass / 0 fail, app 4257 pass / 0 fail. On Windows: sync engine 4253 pass / 0 fail, two of them at the second try.
- By hand on a Mac, with two test accounts: the update from 0.9.6, signing out and in, and 18 shared files and folders in Finder: opening and copying them, every way to change them refused, a rename, a new version and a delete by the owner, a share that ends and one that is left, offline without a connection, and an own folder with the same name. Continue as in both directions with Beebeeb Pass: the right address, cancelling signs nothing in, and signing out of one leaves the other signed in.
- By hand on Windows 11, with two test accounts: the update from 0.9.5, folders shared under the same name that stood in one place, a new file among them, a share that ended and another with its name, a start with the list on the PC made anew, a file sent and one opened that was online only, signing out and in, and deleting an account asked for and cancelled. Every step was right.
- Read and compiled, not tried by hand: the other repairs under Bug Fixes.
- Not verified: Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

Coming from 0.8.25 on Windows:

- All your Windows PCs need this update, so update each one. A Windows PC that still has 0.8.25 can no longer send changes to files that this version saved.
- Was Beebeeb installed for all users of a PC? Windows asks for an administrator's permission, and this version is installed for you only. Other people on that PC no longer have Beebeeb until they install it themselves. Their files in Beebeeb stay.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.6

0.9.6 was the biggest alpha so far: changes go out within seconds, and much of the work went into speed with very many files. What it could not do yet is on its own release page; what still applies is in the list above.

### What's New in 0.9.6

- **Changes go out within seconds.** What you save, rename or add is sent a few seconds later, where it could take half a minute. What waited for a connection goes as soon as the connection is back.
- **Undo brings back the whole folder (Windows).** Undo in File Explorer after deleting a folder also brings back the files that were online only.
- **Photos stand under the day they were taken.** For photos you add from this computer, Beebeeb now keeps that day, encrypted, with the file. Photos sorts by it.
- **A photo opens at once.** You see the picture from the grid first, and it sharpens in place. On a Mac, HEIC photos and camera RAW files open the first time you try.
- **Photos keeps its place.** After you close a photo the grid stands where it was. On a Mac, Command-click selects photos.
- **Move to Trash works in Finder (Mac).** What you delete goes to Finder's Trash and to the Trash in Beebeeb. You can drag it back out, a folder too, or restore it in Beebeeb.
- **Large folders open much faster in Finder (Mac),** and files from your other devices show their own kind, icon and app.
- **A start at login is quiet (Mac).** Only the b in the menu bar shows, without a window.

### Bug Fixes / Hardening in 0.9.6

**Sending and receiving**

- **With an upload limit:** a small file is sent beside a large one instead of after it, and all uploads together keep to the limit.
- **Large uploads:** when the connection drops for a moment, a large upload waits and goes on where it was. The window says that you are offline meanwhile.
- **An upload of the same file that is still open somewhere else:** the list says so, and Beebeeb keeps trying.
- **One change that cannot be taken in:** it no longer holds up changes to other files.
- **Moving a file:** a name it got on another device stays. On Windows, a file whose name Windows does not allow can now be moved to another folder too.
- **New files from other devices (Windows):** they show in File Explorer sooner when another file keeps failing.
- **A very large save in Finder (Mac):** other renames, moves and saves no longer wait for it.
- **Available offline (Mac):** a file you mark no longer waits behind a large folder.
- **After Beebeeb was stopped unexpectedly:** sync starts again by itself.
- **A cancelled shutdown (Windows):** sync goes on.

**Deleting and the Trash**

- **Deleting a folder in the window:** it is no longer refused for good after a new file in it could not be sent.
- **A deleted folder:** it is one row in the Trash, and "Where it was" is filled in.
- **A new file you throw away while your storage is full (Mac):** it is not sent later when there is room again. Uploads says that it is only on this Mac.

**Shared folders**

- **New folders you move into or out of a shared folder:** they are sent, also when they were not sent before the move.
- **What the owner deletes, and shares that ended (Windows):** the files leave your PC. A copy you changed stays, at the top of your Beebeeb folder.
- **Two folders shared with you under the same name (Windows):** each has its own place in File Explorer. They could show as one folder. Folders that already show as one stay that way: for those, add files on the web.
- **Who has access:** a change shows that it is on its way, and says when it failed.
- **A file that is not shared yet:** its details say so, and its menu offers only what works.
- **Files you cannot open yet:** two of them in one folder no longer have the same name.
- **Files from a file request:** they have their name. A change you make to one in File Explorer is sent as a new file beside it.

**Your account**

- **Signing in with an account this computer still has the key of:** Beebeeb asks for your password once, not twice. After you sign out it asks for your 12 words as well, as the question at signing out says.
- **Signing out:** when Beebeeb still keeps changes you did not save, it always says so first.
- **Creating an account:** the name you give the computer is used, and the fields stay in their place while you type.
- **Deleting your account and approving a sign-in:** the window no longer stands still while Beebeeb is asked.

**Everything else**

- **Very many files:** the app starts sooner, and opening folders, keeping files offline and emptying large folders take less work. Search reads less from your disk.
- **Documents, sheets and slides:** the page you look at is drawn first and no longer turns white while you type. Words in a cell are kept when you open another sheet or save.
- **Sizes:** a file shows its right size right after you save it, and in its version history.
- **Long texts:** the overview beside the text shows where you are.
- **Messages:** a message in Shared or Trash no longer covers the rows, and messages no longer stand over each other.
- **Settings:** search finds your master key by the words people use for it, and Return opens the first page found. Choose folders scrolls inside its own frame.
- **Backups:** Back up now, and a folder you add or switch on, start at once. A folder on a disk that is not connected no longer says that it is off.
- **Copies for other apps (Windows):** when you open a file in another app, Beebeeb makes a read-only copy for it. Those copies are removed after 7 days.

### Verification in 0.9.6

- Tests: all existing tests of the engine, the app and the updater ran on Linux, on a Mac and, for the engine and the updater, on Windows. What was red asked for something that 0.9.6 does differently on purpose; those tests were adapted.
- Tests on macOS, on the final code: sync engine 4264 pass / 0 fail (its library alone: `test result: ok. 4130 passed`), app 4484 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4309 pass / 0 fail, app 4252 pass / 0 fail. On Windows: sync engine 4186 pass / 0 fail.
- By hand on Windows 11, with a second device on the same account and a second person: the update from 0.9.5 with 4,828 files (still signed in, the same files, Photos in the same order, a change sent), moves and renames on two devices, a folder of 40 files deleted and undone, deletes and files out of the Recycle Bin, small files beside a large one with an upload limit, a photo of last year, and folders shared from both sides. One fault was found and repaired: two folders shared under the same name showed as one folder.
- By hand on a Mac: the update from 0.9.5 (still signed in, all items in Finder, Photos in the same order), signing out and in, Move to Trash for files and folders and dragging them back out, a full account, and a photo of last year. One fault was found and repaired: the folder in Finder stayed empty after signing in.
- Still not right, and no file is lost: a folder you put back from the Recycle Bin after its delete was sent is complete, but the files in it that were on your PC can stay without their green mark. A file you received through a file request cannot be edited in the app or in Finder yet. A large upload starts over when you quit Beebeeb or the computer sleeps for more than an hour. On a Mac, video and sound start only when the whole file is there.
- Not verified: Linux on real hardware.

<!-- app-notes 0.9.7
- All your PCs need this update: update each one.
- Was Beebeeb installed for all users of a PC? Windows asks for an administrator's permission, and other people on that PC install Beebeeb themselves.
- Mac: what others share with you stands in Finder, in "Shared with me". You can open and copy it there.
- Mac: shared files can be made available offline.
- Windows: folders shared with you under the same name get a place each.
- Mac: signed in to another Beebeeb app? Continue with that account, with Touch ID.
- Signing out ends your session on our servers first.
- Cancelling the deletion of your account goes on when you leave the page.
- A sheet asks about what you typed last when you leave it.
- What waits to be sent is counted right after you throw a new file away.
-->

<!-- changelog
title: Desktop 0.9.7: what others share with you, in Finder
date: 2026-12-27
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.7
summary: The seventh alpha of the native app: on a Mac, shared files and folders stand in Finder, and Drive can sign in with another Beebeeb app that is signed in.
new:
- Shared with me in Finder on a Mac, to open and copy
- Continue with the account of another Beebeeb app on your Mac
improved:
- Shared files can be made available offline on a Mac
- Signing out ends your session on our servers first
note: Alpha channel only.
-->
