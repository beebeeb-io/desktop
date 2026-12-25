# Beebeeb Desktop 0.9.5 - small files go side by side

0.9.5 is the fifth alpha of the native Beebeeb Drive app, and a big one. Many small files no longer wait for each other, new files you put in a folder somebody else shared with you are sent, and a file dragged out of Finder's Trash comes back. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

**Known limitations:**
- **New files in a folder you shared:** what you add from the app to a folder you already shared can be opened by the others only after you share it from the web.
- **Moving or deleting what somebody shared with you:** only the owner can move or delete the shared file or folder itself for now. Moving items between your own folders and somebody else's folder is not possible yet either.
- **New folders you move into or out of a shared folder:** when such a folder was not sent yet, it stays on your computer, with the reason beside it.
- **Undo of a deleted folder (Windows):** Windows keeps only downloaded files in its Recycle Bin. Files that were online only do not come back with Undo there; they are in the Trash in Beebeeb, and you can restore them in the app or on the web.
- **Files that are only online in OneDrive (Windows):** a folder that OneDrive has moved can be backed up now, but files in it that are only online in OneDrive are not.
- **With an upload limit set:** a small file still waits until the large one before it is done.
- **Folders shared with you (Mac):** Finder does not show them. Open them in the app or on the web.
- **Deleting in Finder (Mac):** Finder says an item is deleted immediately. It goes to the Trash in Beebeeb, where you can restore it.
- **Linux:** the Linux app cannot sign in yet.

### What's New

- **Add to a folder somebody else shared.** With "Can edit", new files and folders you put there are sent, and the others can open them. New files and folders that 0.9.4 kept on your computer for this reason are tried again by themselves.
- **Files come back out of Finder's Trash (Mac).** Drag a file out of Finder's Trash into a Beebeeb folder and it comes back in your account too, in that folder. For a folder, use Restore in Beebeeb's own Trash.
- **Small files go side by side.** Many small files are sent a few at a time instead of one by one, and changes from your other devices come in while a long upload runs.
- **Backups of folders that were moved (Windows).** When OneDrive or you moved Desktop, Documents or Pictures, Beebeeb asks which copy to back up. The Backups page says what waits and names what could not be backed up.
- **A click on a notification opens what it is about (Mac).** That is Activity or Home.
- **An update tells you it is there.** You see it in the window, not only in Settings, and one press installs it.

### Bug Fixes / Hardening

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

### Verification

- Tests: all existing tests of the engine, the app and the updater ran on Linux, on a Mac and for the engine on Windows. They stopped one serious fault: an app without any data counted as holding the data of another account, so signing in on a new computer was refused. It is repaired. Most of the other red ones asked for older words and rules.
- Tests on macOS, on the final code: sync engine 4186 pass / 0 fail (its library alone: `test result: ok. 4052 passed`), app 4455 pass / 0 fail, install service 23 pass / 0 fail. On Linux: sync engine 4229 pass / 0 fail, app 4212 pass / 0 fail. On Windows: sync engine 4108 pass / 0 fail.
- By hand on Windows 11, with a second device on the same account: the update from 0.9.4 with 4,898 files and folders (still signed in, the same files, a change sent), and 62 steps with saves, renames, moves, deletes, undo, two devices at once, the app closed or stopped half way, no connection, a lost sync folder and a shared folder with "Can edit". 57 were right. One was repaired after it: a file that is only online, renamed on another device, was downloaded.
- By hand on a Mac: the update from 0.9.4, signing out and in with another account, a new install, a file out of Finder's Trash, a full account and a click on a notification. No file, key or sign-in was lost. Finder has no Put Back for files from Beebeeb, and a folder can't be dragged out of its Trash. Adding files to a folder somebody else shared was tried by hand on Windows only.
- Still not right, and no file is lost: Undo of a folder, as above. A file with a name that Windows does not allow, moved to another folder on the PC, stays where it was in your account. On Windows, a file you rename to a name ending in `.tmp`, `.part` or `~` while Beebeeb is closed keeps its old name in your account.
- Not verified: Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.4

0.9.4 was about changes that did not arrive. What it could not do yet is on its own release page; what still applies is in the list above.

### What's New in 0.9.4

- **Shared folders open in the app.** A folder somebody shared with you opens in the Files window. In a folder you may only look at, the app offers no changes.
- **Available offline (Mac).** Beebeeb now downloads the files you mark and keeps them on this Mac, and says so only once they are there.
- **More than one account on a Mac.** Another account can now sync on the same Mac. Changes of the first account that were never sent are kept.
- **Keep both.** When a file was changed here and on another device, your version stays beside the other one.
- **What is not sent has its own place.** A file that could not be sent is listed with the reason in plain words, and with Try again where that can help. File Explorer and the sync notice say it too.

### Bug Fixes / Hardening in 0.9.4

- **Renamed or moved on another device (Windows):** a file or folder on this PC now follows, and changes you make to it arrive.
- **Renamed on another device while your edit was waiting:** the new name stays.
- **Renamed or moved here (Windows):** a file no longer keeps the mark of a file that waits to be sent until the app starts again.
- **Deleting a folder in File Explorer (Windows):** the folder goes to the Trash as one item and does not come back empty. Undo in File Explorer takes the delete back while it has not been sent.
- **A delete that is refused:** the item comes back on this computer, and the app says why.
- **Shared with me (Windows):** this folder only shows what others share with you. A folder of your own with that name gets its own place beside it on your PC, and keeps its name in Beebeeb.
- **A new file in a folder that goes to the Trash:** when it was never sent, a copy stays on your computer, also after the Trash is emptied.
- **Waiting without a connection or space:** changes keep waiting and are sent when it is possible again.
- **Dragging between Beebeeb folders in Finder (Mac):** this moves the item now, instead of making a copy.
- **Files with an unfinished name (Mac):** a file whose name ends in `.tmp`, `.part`, `.crdownload` or `~` is sent like any other file, once it has not changed for a minute.
- **Search:** it uses much less of your computer's memory, on Windows and on a Mac, also with very many files.
- **Starting with very many files:** after a start or an update the app is done much sooner, and it reads much less from your disk when nothing changes.
- **Changing accounts:** changes that were never sent are kept, and Beebeeb asks what to do with them.
- **Deleting your account:** the app says that a plan bought through Apple goes on until you cancel it with Apple.
- **After a lost connection:** lists that could not load are asked for again by themselves.
- **Enter in a dialog:** it presses the button that has the focus. On Cancel it cancels.
- **Print your master key:** the button is only there where the app can print. That is on a Mac.
- **Installer (Windows):** installing over an existing version keeps your settings by default. Uninstalling warns when files were not uploaded yet.
- **App icon (Mac):** it has the size of the other icons in the Dock.

### Verification in 0.9.4

- Tests: all existing tests of the engine, the app and the updater ran once, on a Mac, on Linux and for the engine on Windows. What was red was repaired and run again: mostly tests that asked for the behaviour of another system, one test that uses memory, and one list of photos that asked too often after a cut answer.
- By hand on Windows 11, with a second device on the same account: the update from 0.9.3 with 4,430 items (still signed in, nothing downloaded again, a change sent), and 64 steps with saves, renames, moves, deletes, undo, two devices at once, the app closed or stopped half way, no connection, a lost sync folder and a shared folder with "Can edit". Two faults were found in this version, repaired, and looked at again in the new build: the delete of one downloaded file was not sent, and a renamed file kept its "syncing" mark.
- By hand on a Mac: the finished build is tried once before it is published.
- Still not right, and no file is lost: a file with a name that Windows does not allow, moved to another folder on the PC, stays where it was in your account; a program that saves in a large file while it is still downloading has to wait for the download.
- Not verified: Linux on real hardware.

<!-- app-notes 0.9.5
- New files and folders you add to a folder somebody else shared are sent.
- Mac: a file you drag out of Finder's Trash comes back in your account.
- Many small files are sent side by side.
- Changes from other devices come in during a long upload.
- Windows: folders that OneDrive moved can be backed up.
- A partly downloaded file on Windows can be downloaded again.
- Mac: a click on a notification opens what it is about.
- Mac: a new file you throw away before it was sent stays away.
- Mac: menus show the keys of a Mac.
- Less work for your computer with very many files.
-->

<!-- changelog
title: Desktop 0.9.5: small files go side by side
date: 2026-12-25
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.5
summary: The fifth alpha of the native app: many small files are sent side by side, and you can add files to folders others share with you.
new:
- New files and folders in a folder somebody else shared are sent
- A file dragged out of Finder's Trash comes back
- Folders that OneDrive moved can be backed up
improved:
- Many small files are sent side by side
- Changes from other devices come in during a long upload
- Less work for your computer with very many files
note: Alpha channel only.
-->
