# Beebeeb Desktop 0.9.1 - the native app, now for Mac as well

0.9.1 is the first alpha of the native Beebeeb Drive app on macOS, and it carries the fixes made to the native Windows app since 0.9.0. It is released to the alpha channel only. This is an early build: expect rough edges, and do not rely on it as your only copy of anything.

**Known limitations:**
- **Linux:** the Linux app cannot sign in yet, because it has no support for a system password store.
- **Office files:** you can open and view Word, Excel and PowerPoint files. Editing them follows in a later version.
- **macOS:** the device checks of the Finder integration (sign-out with saves still waiting, the menu-bar popover, the main window follow-ups) were waived for this alpha and have not been run on a signed build.

### What's New

- **Beebeeb for Mac (native, alpha).** The same native app as on Windows, with a Finder integration through File Provider. It is signed with a Developer ID and notarised by Apple.
- **Folder digests.** Backups find changed folders from a digest of each folder, and check for drift from the top down, instead of listing everything again.
- **Photos and video.** RAW photo types are recognised, and the tray shows a photo and video tile.

### Bug Fixes / Hardening

- **Real-account fixes:** fixes found by signing in with real accounts, including a request flood and first-load behaviour.
- **Video:** playback fixes.
- **Settings, Trash, thumbnails and search:** retry and display fixes.
- **Windows Hello:** a race in the Hello prompt is fixed.

### Verification

- Test suite, CI run 46117032610 on pull request #489 (head 1586980), all jobs green:
  - Engine crate, Linux: test result: ok. 3375 passed; 0 failed; 8 ignored (3375 pass / 0 fail).
  - Engine crate, Windows: test result: ok. 3272 passed; 0 failed; 12 ignored (3272 pass / 0 fail).
  - Engine crate, macOS: test result: ok. 3397 passed; 0 failed; 7 ignored (3397 pass / 0 fail).
  - Native app, Linux: test result: ok. 3663 passed; 0 failed; 7 ignored (3663 pass / 0 fail).
  - Native app, macOS: test result: ok. 3850 passed; 0 failed; 7 ignored (3850 pass / 0 fail).
  - Updater crate: 88 passed (Windows-only tests: 89 passed); 0 failed.
  - Media helper: 58 passed; Office renderer: 28 passed; 0 failed.
- Real hardware smoke test: the macOS build was run by the team on a Mac (0.9.0-mac.21); the 0.9.1 build itself has not been run on a clean machine yet.
- Not verified: Linux on real hardware; the Windows 0.9.1 installer on real hardware.

### Install / Update

This release is published to the alpha channel first. Windows installs following that channel receive it through the in-app updater; stable installs receive it only once it is promoted to stable.

macOS: not in this release; it follows in a later version.

The macOS `.dmg` and update archive are attached to this release page once they are notarised; install the Mac build from there. For a fresh Windows install, download the NSIS `setup.exe` from the GitHub release assets.

<!-- changelog
title: Desktop 0.9.1: the native app, now for Mac as well
date: 2026-11-28
tags: desktop
release: https://github.com/beebeeb-io/desktop/releases/tag/desktop-v0.9.1
summary: The first alpha of the native Beebeeb app for Mac, plus fixes to the native Windows app.
new:
- Beebeeb for Mac (alpha): the native app with Finder integration
- Backups find changed folders faster
improved:
- RAW photos are recognised and the tray shows photo and video tiles
fixed:
- Fixes to sign-in, first load, video, Settings, Trash, thumbnails and search
note: Alpha channel only.
-->
