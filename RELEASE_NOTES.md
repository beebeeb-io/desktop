# Beebeeb Desktop 0.9.4 - changes arrive, or say why not

0.9.4 is the fourth alpha of the native Beebeeb Drive app. Most of it is about changes that did not arrive: files renamed or moved on another device, folders deleted in File Explorer, and changes the account could not take. What cannot be sent is now listed with its reason, and your version stays on your computer. Search needs much less memory. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

**Known limitations:**
- **New files in a folder somebody else shared (Windows):** new files and folders you add there stay on your PC for now. Beebeeb lists them as not sent. A change to a file that is already there can also stay on your PC, listed the same way, when Beebeeb cannot send it yet.
- **Moving or deleting what somebody shared with you:** only the owner can move or delete the shared file or folder itself for now.
- **New files in a folder you shared:** what you add from the app to a folder you already shared can be opened by the others only after you share it from the web.
- **Undo of a deleted folder (Windows):** Windows keeps only downloaded files in its Recycle Bin. Files that were online only do not come back with Undo there; they are in the Trash in Beebeeb, and you can restore them in the app or on the web.
- **Folders managed by OneDrive (Windows):** Desktop, Documents and Pictures that OneDrive has moved are not backed up yet.
- **Many small files:** they upload one at a time, and changes from your other devices wait until a long upload is done.
- **Folders shared with you (Mac):** Finder does not show them. Open them in the app or on the web.
- **Finder's Trash (Mac):** Put Back, or dragging an item out of the Trash, does nothing for files in Beebeeb. Restore them in the app or on the web.
- **Linux:** the Linux app cannot sign in yet.

### What's New

- **Shared folders open in the app.** A folder somebody shared with you opens in the Files window. In a folder you may only look at, the app offers no changes.
- **Available offline (Mac).** Beebeeb now downloads the files you mark and keeps them on this Mac, and says so only once they are there.
- **More than one account on a Mac.** Another account can now sync on the same Mac. Changes of the first account that were never sent are kept.
- **Keep both.** When a file was changed here and on another device, your version stays beside the other one.
- **What is not sent has its own place.** A file that could not be sent is listed with the reason in plain words, and with Try again where that can help. File Explorer and the sync notice say it too.

### Bug Fixes / Hardening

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

### Verification

- Tests: all existing tests of the engine, the app and the updater ran once, on a Mac, on Linux and for the engine on Windows. What was red was repaired and run again: mostly tests that asked for the behaviour of another system, one test that uses memory, and one list of photos that asked too often after a cut answer.
- By hand on Windows 11, with a second device on the same account: the update from 0.9.3 with 4,430 items (still signed in, nothing downloaded again, a change sent), and 64 steps with saves, renames, moves, deletes, undo, two devices at once, the app closed or stopped half way, no connection, a lost sync folder and a shared folder with "Can edit". Two faults were found in this version, repaired, and looked at again in the new build: the delete of one downloaded file was not sent, and a renamed file kept its "syncing" mark.
- By hand on a Mac: the finished build is tried once before it is published.
- Still not right, and no file is lost: a file with a name that Windows does not allow, moved to another folder on the PC, stays where it was in your account; a program that saves in a large file while it is still downloading has to wait for the download.
- Not verified: Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

## The version before: 0.9.3

0.9.3 was about not losing track of your files. What it could not do yet is on its own release page; what still applies is in the list above.

### What's New in 0.9.3

- **Names Windows does not allow (Windows).** A file with a name like `notes "final".txt` cannot exist in a Windows folder. Beebeeb now says so, and you can rename it in the app to use it on this PC.
- **Files show while they upload.** When you copy a folder into the sync folder, its files appear in the app while they upload.
- **Updates from inside the app (Mac).** From this version on, Beebeeb downloads, checks and installs a new version itself when you press Restart to update. Coming from 0.9.2, you still install this one by hand from the .dmg.
- **Dark, Light or System everywhere.** Your choice under Appearance now applies to every window, not only Settings.
- **Unsaved text is kept.** What you type in the text editor and have not saved is kept encrypted on your computer. If the app or the computer stops, Beebeeb offers it when you open the file again.
- **Cmd+Backspace moves to the Trash (Mac).** In Beebeeb's own lists, as in Finder.
- **Print your master key (Mac).** Sign-up has a Print button that opens your Mac's print window with a one-page sheet.

### Bug Fixes / Hardening in 0.9.3

- **Sign-out (Windows):** signing out removes your key from this PC, but files you downloaded or opened stay on it and can be opened without signing in.
- **Names of items in the Trash:** a new file or folder with the name of one in the Trash is a new item. Before, it could stay on this computer without being sent, and deleting or renaming it could change the old one.
- **Documents someone else saved first:** your version is kept until you choose what happens with it, also after a restart.
- **Backups with more than one account:** the switch for Desktop, Documents and Pictures belongs to the account that turned it on. If Beebeeb cannot tell which account that was, the backup is off and its row says why: turn it on again.
- **Restore:** something you restore in the app comes back on this PC too.
- **Unsaved changes:** quitting, signing out and updating ask first when a document has changes that aren't saved. On the Mac that includes Cmd+Q, the Dock, and logging out or restarting the Mac.
- **Typing while a save is running:** what you type after pressing Save stays in the editor. Before, it could be dropped when the save finished.
- **Dropping a change you don't want:** Beebeeb removes only the save it asked you about. An earlier save that is still waiting stays.
- **Quitting while Beebeeb is locked:** your unsaved changes are kept, and offered when you open the file again.
- **Files Beebeeb does not send (Mac):** a file such as `notes.tmp` that you put in the Beebeeb folder stays on your Mac. Before, macOS removed it.
- **Version history:** a long list scrolls, so every Restore button can be reached, and the list shows as soon as it is loaded.
- **Signing out right after creating an account:** you get the sign-in form again. Before, the window stayed on "Your account is ready".
- **Text editor:** the overview beside a short text is as tall as the text. The Mac's app menu says Beebeeb.
- **A file's date:** Free up space and the storage limit no longer change it.
- **Background work:** one file with a name Windows does not allow made the app go through all your files every 30 seconds. It no longer does. The app also no longer reads your whole file list every 20 seconds.
- **Large libraries:** a file moved to the Trash on another device no longer makes the app read all your other files.

### Verification in 0.9.3

- Tests on macOS, on the final code: sync engine 3929 pass / 0 fail (its library alone: `test result: ok. 3799 passed`), app 4333 pass / 0 fail, updater 104 pass / 0 fail, install service 23 pass / 0 fail, Finder extension 119 pass / 0 fail. Seven of these failed in the first run because of the tests themselves; those tests were corrected and run again.
- Tests on Linux, before the last small Mac changes: sync engine 3981 pass / 0 fail, app 4093 pass / 0 fail, updater 105 pass / 0 fail. Six outdated tests were corrected and run again. The final code was compiled again for Linux and Windows.
- By hand on a Mac: one run on a test Mac (a virtual machine), installed over an earlier build. Sign-up with the master key saved and printed, sign-in and sign-out, unsaved text after the app was killed, saving, restoring an older version, renaming, moving, the Trash and undo, quitting with unsaved text, and light and dark in every window.
- By hand on Windows: one run on a Windows 11 test machine, installed over an earlier build. Saving the way Word, Excel and Notepad do, deleting with the Delete key, Undo, renaming, moving and using the name of a deleted item again all reached the server with the right content.
- By hand on Windows, a second run with a test build of the same app code: unsaved text after the app was killed (kept, not readable on the disk, put back with Restore), text typed during a save, quitting with unsaved text (Save, Cancel, Discard), signing out, a second account on the same PC that sees nothing of the first, and an update from 0.9.2 that keeps the account signed in and the files in place. Not shown: getting unsaved text back after unlocking with the password.
- Known on that machine, which has no graphics card: the open window uses about a fifth of one processor core while nothing happens, and the Storage page takes 1.9 seconds to open.
- Not verified: the in-app update on a Mac from start to end. The part that replaces and restarts the app was proven on a test Mac with two test versions; pressing the button in 0.9.3 itself waits for the next version. Linux on real hardware. Memory use with a large library.

<!-- app-notes 0.9.4
- Files renamed or moved on another device follow on this PC.
- What cannot be sent is listed with its reason, and stays on your computer.
- A folder deleted in File Explorer goes to the Trash as one item.
- Folders shared with you open in the app.
- New files you add to a folder somebody else shared stay on your PC for now.
- Available offline really keeps files on this Mac.
- Another account can sync on the same Mac.
- Changing accounts keeps changes that were never sent.
- Search uses much less of your computer.
- Deleting an account says that a plan bought through Apple goes on.
-->

<!-- changelog
title: Desktop 0.9.4: changes arrive, or say why not
date: 2026-12-24
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.4
summary: The fourth alpha of the native app: renames from other devices arrive, what cannot be sent says so, and search needs much less memory.
new:
- Folders shared with you open in the app
- Available offline downloads the files and keeps them on your Mac
- A second account can sync on the same Mac
fixed:
- Files renamed or moved on another device follow on a Windows PC
- A folder deleted in File Explorer goes to the Trash as one item
- A change that cannot be sent is listed with its reason
- Search uses much less memory
note: Alpha channel only.
-->
