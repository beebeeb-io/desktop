<p align="center">
  <a href="https://beebeeb.io"><img src="https://beebeeb.io/assets/beebeeb-icon.png" alt="beebeeb" width="72" height="72" /></a>
</p>
<h1 align="center">beebeeb desktop</h1>
<p align="center">Beebeeb Drive for Windows and Mac. Your files in File Explorer and Finder, encrypted before they leave your computer.</p>
<p align="center"><strong>We can't recover your data. Not even if we wanted to.</strong> That's the point.</p>
<p align="center">
  <a href="https://github.com/beebeeb-io/desktop/releases/latest"><img src="https://img.shields.io/github/v/release/beebeeb-io/desktop?label=release" alt="Release" /></a> &nbsp;
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-555.svg" alt="License" /></a> &nbsp;
  <a href="SECURITY.md"><img src="https://img.shields.io/badge/security-policy-555.svg" alt="Security" /></a>
</p>
<p align="center"><a href="https://beebeeb.io">Website</a> &nbsp;·&nbsp; <a href="https://beebeeb.io/security">How it works</a> &nbsp;·&nbsp; <a href="SECURITY.md">Report a vulnerability</a></p>
<p align="center"><sub>End-to-end encrypted cloud storage, built in Europe. Operated by Initlabs B.V., Wijchen, Netherlands.</sub></p>

<p align="center"><img src="docs/images/drive.png" alt="Beebeeb Drive on a Mac with the photos grid, in front of the Windows app with a document open. Demo data." width="880" /></p>

---

This is a native app, written in Rust. There is no browser inside it. The part that puts your files in Finder is a File
Provider extension in Swift; on Windows the app uses the Cloud Files API, so your files are in File Explorer.

## What it does

- **Files where you expect them.** Your drive is a folder in File Explorer and a location in Finder. A file is
  downloaded when you open it, and you choose what stays on the computer.
- **Encrypted on your computer.** Contents and names are encrypted before they are sent. The server stores what it can't read.
- **A window of its own** for files, photos, search, sharing and the trash.
- **Opens what you keep:** documents, spreadsheets, slides, PDFs, pictures and video, without sending them anywhere else.
  Word, Excel and PowerPoint files can also be edited.
- **Backs up folders** of this computer, such as Desktop, Documents and Pictures.
- **Keeps both versions** when a file changed in two places. You choose which one stays, or both. After 24 hours without a choice the app does Keep Both.

## Install

You need a Beebeeb account. A new account can start a free trial in the app, without a card.

| | Needs | Download |
|---|---|---|
| **Windows** | Windows 11, or Windows 10 version 2004 or newer, 64-bit | `Beebeeb_<version>_x64-setup.exe` |
| **Mac** | macOS 14 or newer, Apple silicon | `Beebeeb_<version>_aarch64.dmg` |

Both are on the [download page](https://beebeeb.io/download) and with the [latest release](https://github.com/beebeeb-io/desktop/releases/latest).

**Windows.** Run the setup. It installs for you alone and needs no administrator. The setup is Authenticode-signed by **Initlabs B.V.**
For a new release SmartScreen can still say "Windows protected your PC". Click **More info**, check that the publisher is
Initlabs B.V., then click **Run anyway**. Another name, or an unknown publisher: don't run it.

**Mac.** Open the `.dmg` and drag Beebeeb into Applications. The app is signed with our Developer ID and notarized by Apple.

## Verify your download

**Windows.** In PowerShell this prints `Valid` and our name:

```powershell
Get-AuthenticodeSignature .\Beebeeb_<version>_x64-setup.exe | Format-List Status, SignerCertificate
```

Beside the setup is a `.sig` file, a [minisign](https://jedisct1.github.io/minisign/) signature in base64. Decode it, then check it with our key, `FED25848C41F2348`:

```powershell
[IO.File]::WriteAllBytes("$PWD\beebeeb.minisig", [Convert]::FromBase64String((Get-Content .\Beebeeb_<version>_x64-setup.exe.sig -Raw)))
minisign -Vm Beebeeb_<version>_x64-setup.exe -P RWRIIx/ESFjS/o2dkz19OnVabNYL7Uhrx1dQ7kkaPSJn+jdJWtjiLBVJ -x beebeeb.minisig
```

A good file prints `Signature and comment signature verified`. The key is the one the app uses for its own updates:
[`updater-v2.pub`](crates/beebeeb-updater/keys/updater-v2.pub). It signs 0.9.0 and newer.

**Mac.** The `.dmg` has no `.sig`; macOS checks Apple's notarization when you open the app. To see it yourself:

```sh
spctl --assess --type execute --verbose /Applications/Beebeeb.app
```

Is something not right? Don't install it, and tell us at security@beebeeb.io.

## Updating

The app finds updates by itself and installs them when you choose "Restart to update". It takes only updates signed with the key above.

- Windows: from 0.8.25 on. Is yours older, run the newest setup over it.
- Mac: from 0.9.3 on. Is yours older, quit Beebeeb and drag the app from the newest `.dmg` into Applications, over the old one. Don't sign out or delete the old app first.

## What it can't do yet

- **Selective sync** is not available. Files you don't open take no space, because they stay online until you open them.
- Intel Macs are not supported yet.
- What others share with you is read-only in Finder, and can't be edited in the Mac app.
- Only the owner can move or delete a shared file or folder itself.
- Files that are only online in OneDrive are not in a backup of this computer.

The full list is with [each release](https://github.com/beebeeb-io/desktop/releases/latest). There has been no outside security audit.

## Layout

| Path | What it is |
|---|---|
| `native/beebeeb-drive-rune/` | the app: windows, tray and menu bar, on the [Rune](https://github.com/anomalyco/rune) UI toolkit |
| `crates/beebeeb-engine/` | the sync engine: what to send and fetch, the local database, Windows Cloud Files, sign-in |
| `crates/beebeeb-updater/` | finds, checks and installs updates |
| `native/beebeeb-office-render/`, `native/beebeeb-media-helper/` | open Office documents, and on Windows media, in a process closed off from the rest |
| `BeebeebFileProvider/` | the Finder extension (Swift) |
| `packaging/`, `scripts/` | installers, signing and releases |
| `docs/` | [releasing](docs/RELEASING.md), the [protocol between app and Finder extension](docs/IPC_PROTOCOL.md), [design documents](docs/specs/README.md) |

```mermaid
flowchart LR
    app["the app<br/>native/beebeeb-drive-rune"] --> engine["sync engine<br/>crates/beebeeb-engine"]
    finder["Finder extension<br/>BeebeebFileProvider"] --> engine
    engine --> core["beebeeb-io/core<br/>encryption, keys, shared rules"]
    engine --> server["beebeeb server<br/>encrypted files (not public)"]
```

Encryption, keys and the rules all our apps share are in [beebeeb core](https://github.com/beebeeb-io/core), not here.

## Build from source

You need [Rust](https://rustup.rs/) 1.99.1 or newer. On Windows also the Visual Studio C++ build tools, on a Mac Xcode.

```sh
git clone https://github.com/beebeeb-io/desktop.git
cd desktop/native/beebeeb-drive-rune
cargo run --locked
```

- **Windows setup:** [packaging/windows/README.md](packaging/windows/README.md)
- **Mac app with the Finder extension:** [packaging-signing-update.md](native/beebeeb-drive-rune/docs/macos/packaging-signing-update.md). The Finder part needs your own Apple developer account.

A build talks to our live server unless you give it another address. The tests, and how to send a change: [CONTRIBUTING.md](CONTRIBUTING.md).

The app before 0.9.0 was a different program, made with Tauri. Its code is at tag
[`desktop-v0.8.25`](https://github.com/beebeeb-io/desktop/tree/desktop-v0.8.25).

## Security

To report a vulnerability, read [SECURITY.md](SECURITY.md); do not open a public issue.

## License

[AGPL-3.0-or-later](LICENSE). Copyright (C) 2026 Initlabs B.V.
