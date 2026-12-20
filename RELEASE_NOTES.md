# Beebeeb Desktop 0.9.2 - safer saves on Windows, a new Settings, faster uploads

0.9.2 is the second alpha of the native Beebeeb Drive app for Windows and Mac. It fixes a Windows bug that could lose part of a Word file saved in the sync folder, redesigns Settings, and uploads large files faster. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

**Known limitations:**
- **Linux:** the Linux app cannot sign in yet, because it has no support for a system password store.
- **Dark theme:** Settings is drawn for light and dark; the other screens are not finished in dark yet.

### What's New

- **New Settings.** Every Settings page is redesigned, in light and dark.
- **Sign-up, master key first.** Setting up a new account shows your master key first, then asks for a password for this device. The screens that asked you to type words back are gone.
- **Faster uploads.** A large file is sent in up to four pieces at once. When the server asks the app to slow down, it pauses once for the whole account and then carries on, instead of retrying every file.
- **Office drafts.** Unsaved changes to an Office document survive a crash of the document helper or the app: the next time you open the file, Beebeeb offers to restore or discard them.
- **Sync progress.** The Sync card shows how many files and how much data are left.
- **A lost sync folder.** If your sync folder is moved or deleted, Beebeeb offers to make a new folder, choose another one, or try again, instead of stopping.

### Bug Fixes / Hardening

- **Word files saved in the sync folder (Windows):** saving a document over a file in the sync folder could leave its end filled with zeros. The app now updates the file in one step with its new size, and repairs affected files once when it starts. Verified by the Windows engine test suite and by saving documents in the Windows real-app check.
- **Explorer registration (Windows):** after an update the sync folder's Explorer registration is updated in place and never removed and added again, so Explorer keeps showing the folder. Verified on a Windows 11 test machine ("registration updated", then "kept").
- **Photo previews (Windows and Mac):** a slow photo list no longer makes the Photos page say you are offline. Verified by a test that fails without the fix.
- **App lock:** app lock is off until you turn it on. When you are offline, unlocking falls back to the check on this device, and a server that does not answer no longer holds the lock screen.
- **Lock and sign-out:** locking or signing out also clears the key and the document text the editor held.
- **Account deletion:** deleting your account works without two-factor authentication, and a pending deletion can be undone from the app.

### Verification

- Test suite, CI run 50551585673 on the merge of pull request #518 (0ed46d9cf):
  - Engine crate, Linux: 3661 passed; 0 failed; 9 ignored.
  - Engine crate, macOS: 3696 passed; 0 failed; 8 ignored.
  - Engine crate, Windows: 3567 passed; 1 failed, then passed on retry (a listed Cloud Files timing test); 13 ignored. The job is marked failed by the test-count guard, not by a test (fixed in pull request #519).
  - Native app, Linux: 4035 passed; 0 failed; 8 ignored.
  - Updater crate: 88 passed (Windows-only tests: 89 passed); 0 failed.
  - Media helper: 59 passed; Office renderer: 29 passed; 0 failed.
- Windows 11 test machine, on the integration branch at 150baae57 (before the last review fixes): engine crate 3768 passed, 0 failed, 14 ignored (all 52 test targets); native app 4057 passed, 0 failed, 11 ignored; release builds of the app and both helpers.
- Real hardware smoke test: a Windows test build of the integration branch (0.9.395, at 73cf20dbb) on a Windows 11 test machine, each flow once: sign-in, sync, Office drafts (restore after the helper and the app were killed), a lost sync folder, shared folders, the dark theme in Settings. The macOS release candidates were run on a Mac test machine.
- Not verified: the 0.9.2 installer itself and the in-app update to it on real hardware; Linux on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

macOS: not in this release; it follows in a later version.

The macOS `.dmg` is attached to this release page once it is notarised. For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

<!-- changelog
title: Desktop 0.9.2: safer saves on Windows, a new Settings, faster uploads
date: 2026-12-20
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.2
summary: The second alpha of the native app: a Windows fix for Word files in the sync folder, a redesigned Settings and faster uploads.
new:
- A redesigned Settings, in light and dark
- Unsaved Office changes survive a crash and can be restored
- A way out when the sync folder is moved or deleted
improved:
- Large files upload faster, and the app slows down once for the whole account when asked
- Sign-up shows your master key first
- The Sync card shows files and data left
fixed:
- Word files saved in the Windows sync folder could lose their end
- A slow photo list no longer shows the Photos page as offline
note: Alpha channel only.
-->
