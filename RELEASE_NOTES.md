# Beebeeb Desktop 0.9.3 - your files stay where they belong

0.9.3 is the third alpha of the native Beebeeb Drive app. Most of it is about not losing track of your files: items with the name of something in the Trash, documents that someone else saved first, and backups on a computer with more than one account. On Windows the app also stops working in the background when there is nothing to do. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

**Known limitations:**
- **Renamed on another device (Windows):** a file you downloaded here keeps its old name on this PC when it is renamed or moved on another device, and changes you make to it here are not sent. Rename it here too, or change it on the other device. The next version fixes this.
- **Deleting a folder in File Explorer (Windows):** the files in it go to the Trash, but the empty folder can come back. Delete folders in the app for now.
- **Folders managed by OneDrive (Windows):** Desktop, Documents and Pictures that OneDrive has moved are not backed up yet.
- **Many small files:** they upload one at a time, and changes from your other devices wait until a long upload is done.
- **Dragging between Beebeeb folders in Finder (Mac):** this makes a copy instead of moving the item. Move it in the app for now. The next version fixes this.
- **Files with an unfinished name (Mac):** a file whose name ends in `.tmp`, `.part`, `.crdownload` or `~` stays on your Mac and is not sent until it gets another name.
- **Finder's Trash (Mac):** Put Back, or dragging an item out of the Trash, does nothing for files in Beebeeb. Restore them in the app or on the web.
- **Folders shared with you:** they don't open in the app's own window yet. Open them on the web, or on Windows in File Explorer.
- **Changing something another person shared with you:** don't do that in the app or in the Beebeeb folder yet. Send your version to the owner. The next version handles these changes.
- **A second account on the same Mac:** once an account has synced on a Mac, another account can sign in there but does not sync. The first account keeps working as before.
- **Going back:** if you go back to 0.9.2, turn the backup of your folders on again in Backups, and once more after you update.
- **Linux:** the Linux app cannot sign in yet.

### What's New

- **Names Windows does not allow (Windows).** A file with a name like `notes "final".txt` cannot exist in a Windows folder. Beebeeb now says so, and you can rename it in the app to use it on this PC.
- **Files show while they upload.** When you copy a folder into the sync folder, its files appear in the app while they upload.
- **Updates from inside the app (Mac).** From this version on, Beebeeb downloads, checks and installs a new version itself when you press Restart to update. Coming from 0.9.2, you still install this one by hand from the .dmg.
- **Dark, Light or System everywhere.** Your choice under Appearance now applies to every window, not only Settings.
- **Unsaved text is kept.** What you type in the text editor and have not saved is kept encrypted on your computer. If the app or the computer stops, Beebeeb offers it when you open the file again.
- **Cmd+Backspace moves to the Trash (Mac).** In Beebeeb's own lists, as in Finder.
- **Print your master key (Mac).** Sign-up has a Print button that opens your Mac's print window with a one-page sheet.

### Bug Fixes / Hardening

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

### Verification

- Tests on macOS, on the final code: sync engine 3929 pass / 0 fail (its library alone: `test result: ok. 3799 passed`), app 4333 pass / 0 fail, updater 104 pass / 0 fail, install service 23 pass / 0 fail, Finder extension 119 pass / 0 fail. Seven of these failed in the first run because of the tests themselves; those tests were corrected and run again.
- Tests on Linux, before the last small Mac changes: sync engine 3981 pass / 0 fail, app 4093 pass / 0 fail, updater 105 pass / 0 fail. Six outdated tests were corrected and run again. The final code was compiled again for Linux and Windows.
- By hand on a Mac: one run on a test Mac (a virtual machine), installed over an earlier build. Sign-up with the master key saved and printed, sign-in and sign-out, unsaved text after the app was killed, saving, restoring an older version, renaming, moving, the Trash and undo, quitting with unsaved text, and light and dark in every window.
- By hand on Windows: one run on a Windows 11 test machine, installed over an earlier build. Saving the way Word, Excel and Notepad do, deleting with the Delete key, Undo, renaming, moving and using the name of a deleted item again all reached the server with the right content.
- Known on that machine, which has no graphics card: the open window uses about a fifth of one processor core while nothing happens, and the Storage page takes 1.9 seconds to open.
- Not verified: the in-app update on a Mac from start to end. The part that replaces and restarts the app was proven on a test Mac with two test versions; pressing the button in 0.9.3 itself waits for the next version. Linux on real hardware. Memory use with a large library.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

For Macs that still have Beebeeb 0.9.2 or older:

On macOS the in-app update cannot install: download the `.dmg` from this release and drag Beebeeb into Applications to replace the installed version.

For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

<!-- app-notes 0.9.3
### What's new
- Files whose names Windows does not allow say so, and can be renamed in the app.
- Files show in the app while they upload.
- The Mac app installs its own updates from this version on.
- Unsaved text in the editor is kept, also after a crash.
### Fixed
- A new file with the name of one in the Trash is a new file.
- A document someone else saved first is kept until you choose.
- Backup switches belong to the account that turned them on.
-->

<!-- changelog
title: Desktop 0.9.3: your files stay where they belong
date: 2026-12-23
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.3
summary: The third alpha of the native app: safer around the Trash, documents saved by two people and computers with more than one account.
new:
- Files whose names Windows does not allow say so, and can be renamed in the app
- Files show in the app while they upload
- Your Dark, Light or System choice applies to every window
- The Mac app installs its own updates from this version on
fixed:
- A new file with the name of one in the Trash is a new file
- A document someone else saved first is kept until you choose
- Text you have not saved survives a crash
- Backup switches belong to the account that turned them on
note: Alpha channel only.
-->
