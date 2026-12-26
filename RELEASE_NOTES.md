# Beebeeb Desktop 0.9.6 - what you change arrives sooner

0.9.6 is the sixth alpha of the native Beebeeb Drive app, and the biggest one so far. A change you make goes out within seconds, Undo of a deleted folder brings back all its files, small files no longer wait behind a large one when you set an upload limit, and a photo stands under the day it was taken. Much of the work went into speed, above all with very many files. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

**Known limitations:**
- **New files in a folder you shared:** what you add from the app to a folder you already shared can be opened by the others only after you share it from the web.
- **"Not now":** when Beebeeb asks whether others may open a file and you choose Not now, that counts for this computer only.
- **Moving or deleting what somebody shared with you:** only the owner can move or delete the shared file or folder itself for now. Moving items between your own folders and somebody else's folder is not possible yet either.
- **Files that are only online in OneDrive (Windows):** they are not backed up. The Backups page names what could not be backed up.
- **Names with an unfinished ending (Windows):** a file you rename to a name ending in `.tmp`, `.part` or `~` while Beebeeb is closed is listed as not sent. It keeps its old name in your account, and you can upload it as a new file from the list.
- **Folders shared with you (Mac):** Finder does not show them. Open them in the app or on the web.
- **Shared files (Mac):** a file somebody shared with you cannot be made available offline or edited in the app yet.
- **Linux:** the Linux app cannot sign in yet.

### What's New

- **Changes go out within seconds.** What you save, rename or add is sent a few seconds later, where it could take half a minute. What waited for a connection goes as soon as the connection is back.
- **Undo brings back the whole folder (Windows).** Undo in File Explorer after deleting a folder also brings back the files that were online only.
- **Photos stand under the day they were taken.** For photos you add from this computer, Beebeeb now keeps that day, encrypted, with the file. Photos sorts by it.
- **A photo opens at once.** You see the picture from the grid first, and it sharpens in place. On a Mac, HEIC photos and camera RAW files open the first time you try.
- **Photos keeps its place.** After you close a photo the grid stands where it was. On a Mac, Command-click selects photos.
- **Move to Trash works in Finder (Mac).** What you delete goes to Finder's Trash and to the Trash in Beebeeb. You can drag it back out, a folder too, or restore it in Beebeeb.
- **Large folders open much faster in Finder (Mac),** and files from your other devices show their own kind, icon and app.
- **A start at login is quiet (Mac).** Only the b in the menu bar shows, without a window.

### Bug Fixes / Hardening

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

### Verification

- Tests: all existing tests of the engine, the app and the updater ran on Linux, on a Mac and, for the engine and the updater, on Windows. What was red asked for something that 0.9.6 does differently on purpose; those tests were adapted.
- Tests on macOS, on the final code: sync engine 4264 pass / 0 fail (its library alone: `test result: ok. 4130 passed`), app 4484 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4309 pass / 0 fail, app 4252 pass / 0 fail. On Windows: sync engine 4186 pass / 0 fail.
- By hand on Windows 11, with a second device on the same account and a second person: the update from 0.9.5 with 4,828 files (still signed in, the same files, Photos in the same order, a change sent), moves and renames on two devices, a folder of 40 files deleted and undone, deletes and files out of the Recycle Bin, small files beside a large one with an upload limit, a photo of last year, and folders shared from both sides. One fault was found and repaired: two folders shared under the same name showed as one folder.
- By hand on a Mac: the update from 0.9.5 (still signed in, all items in Finder, Photos in the same order), signing out and in, Move to Trash for files and folders and dragging them back out, a full account, and a photo of last year. One fault was found and repaired: the folder in Finder stayed empty after signing in.
- Still not right, and no file is lost: a folder you put back from the Recycle Bin after its delete was sent is complete, but the files in it that were on your PC can stay without their green mark. A file you received through a file request cannot be edited in the app or in Finder yet. A large upload starts over when you quit Beebeeb or the computer sleeps for more than an hour. On a Mac, video and sound start only when the whole file is there.
- Not verified: Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

Coming from 0.8.25 on Windows:

- All your Windows PCs need this update, so update each one. A Windows PC that still has 0.8.25 can no longer send changes to files that this version saved.
- Was Beebeeb installed for all users of a PC? Windows asks for an administrator's permission, and this version is installed for you only. Other people on that PC no longer have Beebeeb until they install it themselves. Their files in Beebeeb stay.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.5

0.9.5 was about many small files, and about adding to folders others share with you. What it could not do yet is on its own release page; what still applies is in the list above.

### What's New in 0.9.5

- **Add to a folder somebody else shared.** With "Can edit", new files and folders you put there are sent, and the others can open them. New files and folders that 0.9.4 kept on your computer for this reason are tried again by themselves.
- **Files come back out of Finder's Trash (Mac).** Drag a file out of Finder's Trash into a Beebeeb folder and it comes back in your account too, in that folder. For a folder, use Restore in Beebeeb's own Trash.
- **Small files go side by side.** Many small files are sent a few at a time instead of one by one, and changes from your other devices come in while a long upload runs.
- **Backups of folders that were moved (Windows).** When OneDrive or you moved Desktop, Documents or Pictures, Beebeeb asks which copy to back up. The Backups page says what waits and names what could not be backed up.
- **A click on a notification opens what it is about (Mac).** That is Activity or Home.
- **An update tells you it is there.** You see it in the window, not only in Settings, and one press installs it.

### Bug Fixes / Hardening in 0.9.5

**Shared folders**

- **Names:** a folder shared with you shows its real name in Shared.
- **Links:** Copy link never makes a new link, a link to a folder made on the web is listed, and Stop sharing says so when a link could not be ended.
- **Who can open it:** the details say how an item is shared only when Beebeeb knows it.
- **A newer version you cannot open:** a shared file says so, instead of showing the older version as if it were the latest.
- **Deleting in somebody else's folder:** when Undo in the app could not bring the item back, Beebeeb asks the first time, because it goes for everybody.

**Deleting, moving and renaming**

- **Deletes (Windows):** a delete in File Explorer that Windows did not report is noticed at the next check.
- **Putting back (Windows):** when a folder you put back was deleted for good on another device, its files stay on your PC and are sent as new.
- **Put back after a rename elsewhere (Windows):** the renamed file arrives at once, and the one you put back is sent as a new file.
- **Programs that save through a backup copy (Windows):** such a save no longer renames the file in your account or moves it to the Trash.
- **Names such as `.tmp` and `.part`:** renaming or moving a file that is in your account already is sent, also when its name ends like that.
- **A new file you throw away before it was sent (Mac):** it stays thrown away, also when your storage is full.
- **A file sent into a folder that is in the Trash (Mac):** it says why it waits, and goes on when the folder is back.
- **A move into a folder your account refuses (Mac):** it is no longer undone after some hours.

**Everything else**

- **Partly downloaded files (Windows):** a file that does not open because part of it is missing is listed under This PC, with Download again.
- **Very many files:** Settings, Photos and the sidebar read much less, renaming a large folder on another device takes less work here, and a window in which nothing happens draws only what changed.
- **Coming from 0.8.25 (Windows):** the first start shows a window while your list of files gets its new form, folder backups stay on, and changes the older version could not send are sent or listed with their reason.
- **Sync notice:** it no longer says "Up to date" while changes found during a pause still wait for you.
- **Dark mode, dates and sizes:** the same greys as the other Beebeeb apps, and one way of writing dates and sizes on every page.
- **Clearer words:** about your master key, encryption and signing in a new device.
- **Menus and names (Mac):** menus show the keys as they are on a Mac, and a new sign-in carries the name of this Mac instead of "This computer".

### Verification in 0.9.5

- Tests: all existing tests of the engine, the app and the updater ran on Linux, on a Mac and for the engine on Windows. They stopped one serious fault: an app without any data counted as holding the data of another account, so signing in on a new computer was refused. It is repaired. Most of the other red ones asked for older words and rules.
- Tests on macOS, on the final code: sync engine 4186 pass / 0 fail (its library alone: `test result: ok. 4052 passed`), app 4455 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4229 pass / 0 fail, app 4212 pass / 0 fail. On Windows: sync engine 4108 pass / 0 fail.
- By hand on Windows 11, with a second device on the same account: the update from 0.9.4 with 4,898 files and folders (still signed in, the same files, a change sent), and 62 steps with saves, renames, moves, deletes, undo, two devices at once, the app closed or stopped half way, no connection, a lost sync folder and a shared folder with "Can edit". 57 were right. One was repaired after it: a file that is only online, renamed on another device, was downloaded.
- By hand on a Mac: the update from 0.9.4, signing out and in with another account, a new install, a file out of Finder's Trash, a full account and a click on a notification. No file, key or sign-in was lost. Finder has no Put Back for files from Beebeeb, and a folder can't be dragged out of its Trash. Adding files to a folder somebody else shared was tried by hand on Windows only.
- Not right in 0.9.5, and no file was lost: Undo of a deleted folder on Windows did not bring back files that were online only, and a file with a name that Windows does not allow, moved to another folder on the PC, stayed where it was in your account.
- Not verified: Linux on real hardware.

<!-- app-notes 0.9.6
- All your PCs need this update: update each one.
- Was Beebeeb installed for all users of a PC? Windows asks for an administrator's permission, and other people on that PC install Beebeeb themselves.
- Changes you make are sent within seconds.
- Windows: Undo of a deleted folder brings back all its files.
- With an upload limit, small files go beside a large one.
- Photos you add stand under the day they were taken.
- A photo opens at once and then sharpens.
- Mac: large folders open much faster in Finder.
- Mac: a start at login shows only the b in the menu bar.
- New folders you move into a shared folder are sent.
- Signing in again asks for your password once.
- Less work for your computer with very many files.
-->

<!-- changelog
title: Desktop 0.9.6: what you change arrives sooner
date: 2026-12-26
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.6
summary: The sixth alpha of the native app: changes are sent within seconds, Undo brings back a whole folder, and photos stand under the day they were taken.
new:
- Photos you add stand under the day they were taken
- Undo in File Explorer brings back all files of a deleted folder
improved:
- Changes you make are sent within seconds
- With an upload limit, small files go beside a large one
- Photos open at once, and large folders open faster in Finder
- Less work for your computer with very many files
note: Alpha channel only.
-->
