; Beebeeb's Windows installer for the native app (0.9.0 and later). Built with plain makensis by
; packaging/windows/build-installer.ps1: no Tauri CLI, no bundler.
;
; Provenance: this is the installer script `tauri build --bundles nsis` generated for Beebeeb 0.8.x (Tauri bundler's
; NSIS template, Copyright 2019-2024 Tauri Programme within The Commons Conservancy, MIT OR Apache-2.0), taken from
; a real build and changed in these places only, each marked "Beebeeb:" below or described here:
;   1. the identity values are passed in by the build script or fixed below, instead of being generated;
;   2. the WebView2 section is gone;
;   3. the file-association include is gone (Beebeeb registers none);
;   4. the hooks are Beebeeb's own (hooks.nsh), and deleting the app data keeps copies of a person's files
;      (keep-copies.nsh);
;   5. over another version the page starts at "Do not uninstall", and over an MSI install it only says what happens;
;   6. start at login goes on after an MSI install (section Install), and an MSI install is removed first or the
;      installer stops (RemoveWixInstall);
;   7. deleting the Beebeeb folder or the app data says it when files in it are not uploaded yet (un.ConfirmLeave);
;   8. over an install that stays there is no folder page (SkipFolderPage).
; Everything else is kept line for line on purpose: 0.8.x's updater starts this installer with `/P /R /UPDATE /ARGS`
; and expects what the old one did (close the running app, replace it in the same folder, start it again), and an
; install over 0.8.x must find the old install by the same registry keys. Do not "tidy" it.
; Spec: docs/superpowers/specs/2026-11-11-native-installer-updater.md.

Unicode true
ManifestDPIAware true
; Add in `dpiAwareness` `PerMonitorV2` to manifest for Windows 10 1607+ (note this should not affect lower versions since they should be able to ignore this and pick up `dpiAware` `true` set by `ManifestDPIAware true`)
; Currently undocumented on NSIS's website but is in the Docs folder of source tree, see
; https://github.com/kichik/nsis/blob/5fc0b87b819a9eec006df4967d08e522ddd651c9/Docs/src/attributes.but#L286-L300
; https://github.com/tauri-apps/tauri/pull/10106
ManifestDPIAwareness PerMonitorV2

!if "lzma" == "none"
  SetCompress off
!else
  ; Set the compression algorithm. We default to LZMA.
  SetCompressor /SOLID "lzma"
!endif

; Keep above !include to stay ahead of any plugin command
; see https://github.com/tauri-apps/tauri/pull/15422#discussion_r3289239624

!include MUI2.nsh
!include FileFunc.nsh
!include x64.nsh
!include WinVer.nsh
!include WordFunc.nsh
!include "utils.nsh"
!include "Win\COM.nsh"
!include "Win\Propkey.nsh"
!include "StrFunc.nsh"
${StrCase}
${StrLoc}

!include "hooks.nsh"

; ---- What the build script passes with /D (packaging/windows/build-installer.ps1). Nothing here has a default:
; ---- a missing value stops the build instead of producing an installer with a placeholder identity.
!macro RequireDefine name
  !ifndef ${name}
    !error "${name} is not defined: build with packaging/windows/build-installer.ps1"
  !endif
!macroend
!insertmacro RequireDefine PRODUCTNAME            ; "Beebeeb" (release) or "Beebeeb Test" (test)
!insertmacro RequireDefine BUNDLEID               ; "io.beebeeb.app" (release) or "io.beebeeb.app.test" (test)
!insertmacro RequireDefine VERSION                ; plain semver, 0.9.0
!insertmacro RequireDefine VERSIONWITHBUILD       ; 0.9.0.0
!insertmacro RequireDefine MAINBINARYNAME         ; "beebeeb-desktop" (release) or "beebeeb-desktop-test" (test)
!insertmacro RequireDefine MAINBINARYSRCPATH      ; the built native exe, already named ${MAINBINARYNAME}.exe
!insertmacro RequireDefine OFFICERENDERSRCPATH    ; beebeeb-office-render.exe, the Office viewer's helper (beside the app exe)
!insertmacro RequireDefine MEDIAHELPERSRCPATH     ; beebeeb-media-helper.exe, the video/audio helper (beside the app exe)
!insertmacro RequireDefine LICENSESRCPATH         ; THIRD-PARTY-LICENSES.md (packaging/licences), the notice installed beside the exes
!insertmacro RequireDefine INSTALLERICON          ; packaging/windows/icon.ico
!insertmacro RequireDefine OUTFILE
!insertmacro RequireDefine ADDITIONALPLUGINSPATH  ; the folder that holds nsis_tauri_utils.dll
!insertmacro RequireDefine ESTIMATEDSIZE          ; KiB
!define /ifndef UNINSTALLERSIGNCOMMAND ""         ; release only: signs the uninstaller before it is packed

; ---- The identity 0.8.x installed under. These stay byte-identical so an upgrade lands on the same install:
; ---- same folder, same uninstall entry, same shortcuts, same autostart entry (spec section 3).
!define MANUFACTURER "beebeeb"
; The oldest installed version this installer upgrades: the bridge release (utils.nsh, RefuseBelowBridge).
!define MINUPGRADEFROM "0.8.25"
; The oldest Windows build the app runs on (Windows 10 2004). The Cloud Files drive needs the progressive
; hydration policy; the engine tests pass on 11 23H2 (22631); older builds are untested. .onInit refuses below it.
!define MINWINBUILD 19041
!define INSTALLMODE "currentUser"
!define ARCH "x64"
!define ALLOWDOWNGRADES "true"
!define DISPLAYLANGUAGESELECTOR "false"
!define HOMEPAGE ""
!define LICENSE ""
!define SIDEBARIMAGE ""
!define HEADERIMAGE ""
!define UNINSTALLERICON ""
!define UNINSTALLERHEADERIMAGE ""
!define COPYRIGHT ""
!define STARTMENUFOLDER ""
!define UNINSTKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCTNAME}"
!define MANUKEY "Software\${MANUFACTURER}"
!define MANUPRODUCTKEY "${MANUKEY}\${PRODUCTNAME}"

Var PassiveMode
Var UpdateMode
Var NoShortcutMode
Var WixMode
Var OldMainBinaryName
Var WixProductCode ; Beebeeb: the MSI install's product code, the name of its uninstall key

Name "${PRODUCTNAME}"
BrandingText "${COPYRIGHT}"
OutFile "${OUTFILE}"

; We don't actually use this value as default install path,
; it's just for nsis to append the product name folder in the directory selector
; https://nsis.sourceforge.io/Reference/InstallDir
!define PLACEHOLDER_INSTALL_DIR "placeholder\${PRODUCTNAME}"
InstallDir "${PLACEHOLDER_INSTALL_DIR}"

VIProductVersion "${VERSIONWITHBUILD}"
VIAddVersionKey "ProductName" "${PRODUCTNAME}"
VIAddVersionKey "FileDescription" "${PRODUCTNAME}"
VIAddVersionKey "LegalCopyright" "${COPYRIGHT}"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"

# additional plugins
!addplugindir "${ADDITIONALPLUGINSPATH}"

; Uninstaller signing command
!if "${UNINSTALLERSIGNCOMMAND}" != ""
  !uninstfinalize '${UNINSTALLERSIGNCOMMAND}'
!endif

; Handle install mode, `perUser`, `perMachine` or `both`
!if "${INSTALLMODE}" == "perMachine"
  RequestExecutionLevel admin
!endif

!if "${INSTALLMODE}" == "currentUser"
  RequestExecutionLevel user
!endif

!if "${INSTALLMODE}" == "both"
  !define MULTIUSER_MUI
  !define MULTIUSER_INSTALLMODE_INSTDIR "${PRODUCTNAME}"
  !define MULTIUSER_INSTALLMODE_COMMANDLINE
  !if "${ARCH}" == "x64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !else if "${ARCH}" == "arm64"
    !define MULTIUSER_USE_PROGRAMFILES64
  !endif
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_KEY "${UNINSTKEY}"
  !define MULTIUSER_INSTALLMODE_DEFAULT_REGISTRY_VALUENAME "CurrentUser"
  !define MULTIUSER_INSTALLMODEPAGE_SHOWUSERNAME
  !define MULTIUSER_INSTALLMODE_FUNCTION RestorePreviousInstallLocation
  !define MULTIUSER_EXECUTIONLEVEL Highest
  !include MultiUser.nsh
!endif

; Installer icon
!if "${INSTALLERICON}" != ""
  !define MUI_ICON "${INSTALLERICON}"
!endif

; Installer sidebar image
!if "${SIDEBARIMAGE}" != ""
  !define MUI_WELCOMEFINISHPAGE_BITMAP "${SIDEBARIMAGE}"
!endif

; Enable header images for installer and uninstaller pages when either image is configured.
!if "${HEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE
!else if "${UNINSTALLERHEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE
!endif

; Installer header image
!if "${HEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE_BITMAP "${HEADERIMAGE}"
!endif

; Uninstaller header image
!if "${UNINSTALLERHEADERIMAGE}" != ""
  !define MUI_HEADERIMAGE_UNBITMAP "${UNINSTALLERHEADERIMAGE}"
!endif

; Uninstaller icon
!if "${UNINSTALLERICON}" != ""
  !define MUI_UNICON "${UNINSTALLERICON}"
!endif

; Define registry key to store installer language
!define MUI_LANGDLL_REGISTRY_ROOT "HKCU"
!define MUI_LANGDLL_REGISTRY_KEY "${MANUPRODUCTKEY}"
!define MUI_LANGDLL_REGISTRY_VALUENAME "Installer Language"

; Installer pages, must be ordered as they appear
; 1. Welcome Page
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_WELCOME

; 2. License Page (if defined)
!if "${LICENSE}" != ""
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MUI_PAGE_LICENSE "${LICENSE}"
!endif

; 3. Install mode (if it is set to `both`)
!if "${INSTALLMODE}" == "both"
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !insertmacro MULTIUSER_PAGE_INSTALLMODE
!endif

; 4. Custom page to ask user if he wants to reinstall/uninstall
;    only if a previous installation was detected
Var ReinstallPageCheck
Page custom PageReinstall PageLeaveReinstall
;
; Beebeeb: looks for an MSI (WiX) install of this product. Sets $WixMode to 1 and $R6 to its uninstall key when
; there is one; leaves both alone otherwise. The loop is the template's own, moved out of PageReinstall unchanged.
Function FindWixInstall
  StrCpy $0 0
  wix_loop:
    EnumRegKey $1 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall" $0
    StrCmp $1 "" wix_loop_done ; Exit loop if there is no more keys to loop on
    IntOp $0 $0 + 1
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "DisplayName"
    ReadRegStr $R1 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "Publisher"
    StrCmp "$R0$R1" "${PRODUCTNAME}${MANUFACTURER}" 0 wix_loop
    ReadRegStr $R0 HKLM "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1" "UninstallString"
    ${StrCase} $R1 $R0 "L"
    ${StrLoc} $R0 $R1 "msiexec" ">"
    StrCmp $R0 0 0 wix_loop_done
    StrCpy $WixMode 1
    StrCpy $R6 "SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$1"
    StrCpy $WixProductCode $1
    Goto wix_loop_done
  wix_loop_done:
FunctionEnd

; Beebeeb: opens the app that was there, when an update stops without replacing it: it quit for this installer. The one
; in $INSTDIR, else the MSI install's (0.8.x's MSI wrote its folder in "InstallDir").
Function StartOldApp
  ${IfThen} $UpdateMode <> 1 ${|} Return ${|}
  StrCpy $R7 "$INSTDIR\${MAINBINARYNAME}.exe"
  ${If} $WixMode = 1
  ${AndIfNot} ${FileExists} "$R7"
    ReadRegStr $R7 HKCU "${MANUPRODUCTKEY}" "InstallDir"
    ${IfThen} $R7 == "" ${|} StrCpy $R7 "$PROGRAMFILES64\${PRODUCTNAME}" ${|}
    StrCpy $R7 "$R7\${MAINBINARYNAME}.exe"
  ${EndIf}
  ${If} ${FileExists} "$R7"
    Exec '"$R7"'
  ${EndIf}
FunctionEnd

; Beebeeb: 0.8.x told Explorer to start its program for thumbnails and for the folder's status. With a Beebeeb folder
; open Explorer did so again in the middle of the update. These two values go; the app writes them at its next start,
; the old one too. Only over 0.8.x, and only for the real app: a test build has other classes.
Function StopExplorerStartingOldApp
  !if "${BUNDLEID}" == "io.beebeeb.app"
    ReadRegStr $R7 SHCTX "${UNINSTKEY}" "DisplayVersion"
    ${If} $R7 == ""
    ${AndIf} $WixMode = 1
      ReadRegStr $R7 HKLM "$R6" "DisplayVersion"
    ${EndIf}
    ${IfThen} $R7 == "" ${|} Return ${|}
    nsis_tauri_utils::SemverCompare "$R7" "0.9.0"
    Pop $R7
    ${If} $R7 = -1
      DeleteRegKey HKCU "Software\Classes\CLSID\{B2E0A7D4-9C61-4F3A-8D2E-7A1C5E9B0F44}\LocalServer32"
      DeleteRegKey HKCU "Software\Classes\CLSID\{C0B33B33-5217-4C0A-9E3F-2F3B8D5E9FA1}\LocalServer32"
    ${EndIf}
  !endif
FunctionEnd

; Beebeeb: removes the MSI install FindWixInstall found, before anything of this version is installed: beside each other
; the old one would go on starting at login, on data this version changed. $R8 is "" when it is gone, "running" when the
; app still runs, "space" when this version does not fit on the disk, else what msiexec said (1602: the person said No).
; /passive: Windows does not ask "Are you sure you want to uninstall this product?"; its administrator question comes.
; The product code and not the entry's own command: that may be written as /I, which would repair the old one.
Function RemoveWixInstall
  Call StopExplorerStartingOldApp
  StrCpy $R3 0
  wix_running:
  nsis_tauri_utils::FindProcessCurrentUser "${MAINBINARYNAME}.exe"
  Pop $0
  ${If} $0 = 0
    ; An update waits for the app, which is on its way out; a person at the page is told at once.
    ${If} $R3 >= 40
      StrCpy $R8 "running"
      Return
    ${EndIf}
    ${If} $PassiveMode <> 1
    ${AndIfNot} ${Silent}
      StrCpy $R8 "running"
      Return
    ${EndIf}
    Sleep 500
    IntOp $R3 $R3 + 1
    Goto wix_running
  ${EndIf}

  ; Before the old one goes: does this version fit? In MB; a disk that does not answer is not asked again. Twice its size:
  ; a solid installer unpacks to the temp folder first, mostly on the same disk, and copies from there.
  ${GetRoot} "$INSTDIR" $0
  ClearErrors
  ${DriveSpace} "$0\" "/D=F /S=M" $0
  ${IfNot} ${Errors}
    IntOp $1 ${ESTIMATEDSIZE} / 512
    IntOp $1 $1 + 50
    ${If} $0 < $1
      StrCpy $R8 "space"
      Return
    ${EndIf}
  ${EndIf}

  StrCpy $R1 "/passive"
  ${IfThen} ${Silent} ${|} StrCpy $R1 "/quiet" ${|}
  ClearErrors
  ExecWait '"$SYSDIR\msiexec.exe" /x $WixProductCode $R1 /norestart' $R8
  ${IfThen} ${Errors} ${|} StrCpy $R8 2 ${|} ; msiexec did not start
  ; It is gone when its entry is, also when Windows wants a restart (3010).
  ReadRegStr $0 HKLM "$R6" "UninstallString"
  ${If} $0 == ""
  ${OrIf} $R8 = 1605 ; an entry without a product: nothing is installed under it
    StrCpy $R8 ""
  ${ElseIf} $R8 = 0
    StrCpy $R8 2
  ${EndIf}
FunctionEnd

; Beebeeb: this version is installed already, beside the MSI install (the installers up to 0.9.4 went on after a No).
; $R8 becomes "": the update goes on without the MSI's removal, and section Install takes start at login over.
Function GoOnBesideOwnInstall
  ReadRegStr $0 SHCTX "${UNINSTKEY}" "DisplayVersion"
  ${IfThen} $0 == "" ${|} Return ${|}
  nsis_tauri_utils::SemverCompare "$0" "0.9.0"
  Pop $0
  ${If} $0 = 0
  ${OrIf} $0 = 1
    StrCpy $R8 ""
  ${EndIf}
FunctionEnd

; Beebeeb: the MSI install is still there and nobody is at a page: stop, with the old version as it was and running
; again. It returns only when the old version still runs and the person chose Retry; a second one is never started.
Function StopForKeptWixInstall
  StrCpy $R1 "$(msiKept)"
  ${If} $R8 == "space"
    StrCpy $R1 "$(msiNoRoom)"
  ${ElseIf} $R8 == "running"
    nsis_tauri_utils::StrReplace "$(appRunning)" "{{product_name}}" "${PRODUCTNAME}"
    Pop $R1
  ${EndIf}
  ${If} ${Silent}
    System::Call 'kernel32::AttachConsole(i -1)i.r0'
    ${If} $0 <> 0
      System::Call 'kernel32::GetStdHandle(i -11)i.r0'
      FileWrite $0 "$R1$\n"
    ${EndIf}
  ${ElseIf} $R8 == "running"
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION|MB_SETFOREGROUND "$R1" IDCANCEL kept_stop
    Return
  ${Else}
    MessageBox MB_OK|MB_ICONEXCLAMATION|MB_SETFOREGROUND "$R1"
  ${EndIf}
  kept_stop:
  ${If} $R8 != "running"
    Call StartOldApp
  ${EndIf}
  SetErrorLevel 4
  Quit
FunctionEnd

Function PageReinstall
  ; Uninstall previous WiX installation if exists.
  ;
  ; A WiX installer stores the installation info in registry
  ; using a UUID and so we have to loop through all keys under
  ; `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall`
  ; and check if `DisplayName` and `Publisher` keys match ${PRODUCTNAME} and ${MANUFACTURER}
  ;
  ; This has a potential issue that there maybe another installation that matches
  ; our ${PRODUCTNAME} and ${MANUFACTURER} but wasn't installed by our WiX installer,
  ; however, this should be fine since the user will have to confirm the uninstallation
  ; and they can chose to abort it if doesn't make sense.
  ; Beebeeb: the scan is a function, because .onInit runs it too (a silent /S install shows no page, and must
  ; still refuse an MSI install older than the bridge release).
  Call FindWixInstall
  ${If} $WixMode = 1
    ; Beebeeb: Back to this page after the MSI was removed: nothing left to compare or remove, so skip the page.
    ; $WixMode stays 1: the install section still brings the shortcuts and start at login over.
    ReadRegStr $R0 HKLM "$R6" "UninstallString"
    ${IfThen} $R0 == "" ${|} Abort ${|}
    Goto compare_version
  ${EndIf}

  ; Check if there is an existing installation, if not, abort the reinstall page
  ReadRegStr $R0 SHCTX "${UNINSTKEY}" ""
  ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
  ${IfThen} "$R0$R1" == "" ${|} Abort ${|}

  ; Compare this installar version with the existing installation
  ; and modify the messages presented to the user accordingly
  compare_version:
  StrCpy $R4 "$(older)"
  ${If} $WixMode = 1
    ReadRegStr $R0 HKLM "$R6" "DisplayVersion"
  ${Else}
    ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"
  ${EndIf}
  ${IfThen} $R0 == "" ${|} StrCpy $R4 "$(unknown)" ${|}

  ; Beebeeb: an MSI install is held to the same rule as an NSIS one (.onInit checks the NSIS entry).
  ${If} $WixMode = 1
    !insertmacro RefuseBelowBridge "$R0"
  ${EndIf}

  nsis_tauri_utils::SemverCompare "${VERSION}" $R0
  Pop $R0
  ; Reinstalling the same version
  ${If} $R0 = 0
    StrCpy $R1 "$(alreadyInstalledLong)"
    StrCpy $R2 "$(addOrReinstall)"
    StrCpy $R3 "$(uninstallApp)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(chooseMaintenanceOption)"
  ; Upgrading
  ${ElseIf} $R0 = 1
    StrCpy $R1 "$(olderOrUnknownVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    StrCpy $R3 "$(dontUninstall)"
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
  ; Downgrading
  ${ElseIf} $R0 = -1
    StrCpy $R1 "$(newerVersionInstalled)"
    StrCpy $R2 "$(uninstallBeforeInstalling)"
    !if "${ALLOWDOWNGRADES}" == "true"
      StrCpy $R3 "$(dontUninstall)"
    !else
      StrCpy $R3 "$(dontUninstallDowngrade)"
    !endif
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(choowHowToInstall)"
  ${Else}
    Abort
  ${EndIf}

  ; Skip showing the page if passive
  ;
  ; Note that we don't call this earlier at the begining
  ; of this function because we need to populate some variables
  ; related to current installed version if detected and whether
  ; we are downgrading or not.
  ${If} $PassiveMode = 1
    Call PageLeaveReinstall
  ; Beebeeb: over an MSI install there is nothing to choose, PageLeaveReinstall always removes it first: say that.
  ${ElseIf} $WixMode = 1
    !insertmacro MUI_HEADER_TEXT "$(alreadyInstalled)" "$(msiIsReplaced)"
    nsDialogs::Create 1018
    Pop $R4
    ${IfThen} $(^RTL) = 1 ${|} nsDialogs::SetRTL $(^RTL) ${|}
    ${NSD_CreateLabel} 0 0 100% 120u "$(msiIsReplacedLong)"
    Pop $R1
    nsDialogs::Show
  ${Else}
    nsDialogs::Create 1018
    Pop $R4
    ${IfThen} $(^RTL) = 1 ${|} nsDialogs::SetRTL $(^RTL) ${|}

    ${NSD_CreateLabel} 0 0 100% 40u $R1
    Pop $R1

    ${NSD_CreateRadioButton} 30u 50u -30u 8u $R2
    Pop $R2
    ${NSD_OnClick} $R2 PageReinstallUpdateSelection

    ${NSD_CreateRadioButton} 30u 70u -30u 8u $R3
    Pop $R3
    ; Disable this radio button if downgrading and downgrades are disabled
    !if "${ALLOWDOWNGRADES}" == "false"
      ${IfThen} $R0 = -1 ${|} EnableWindow $R3 0 ${|}
    !endif
    ${NSD_OnClick} $R3 PageReinstallUpdateSelection

    ; Beebeeb: the first time on this page, over another version, the second button is checked: "Do not uninstall".
    ; An uninstall takes the online-only files out of the folder and unregisters it; installing over it keeps
    ; everything. The same version starts at the first button, "Add/Reinstall components". Later the last choice stays.
    ${If} $ReinstallPageCheck == ""
      StrCpy $ReinstallPageCheck 1
      ${IfThen} $R0 <> 0 ${|} StrCpy $ReinstallPageCheck 2 ${|}
    ${EndIf}
    ; The focus goes to the checked button: a radio button that gets the focus can check itself.
    ${If} $ReinstallPageCheck <> 2
      SendMessage $R2 ${BM_SETCHECK} ${BST_CHECKED} 0
      ${NSD_SetFocus} $R2
    ${Else}
      SendMessage $R3 ${BM_SETCHECK} ${BST_CHECKED} 0
      ${NSD_SetFocus} $R3
    ${EndIf}

    nsDialogs::Show
  ${EndIf}
FunctionEnd
Function PageReinstallUpdateSelection
  ${NSD_GetState} $R2 $R1
  ${If} $R1 == ${BST_CHECKED}
    StrCpy $ReinstallPageCheck 1
  ${Else}
    StrCpy $ReinstallPageCheck 2
  ${EndIf}
FunctionEnd
Function PageLeaveReinstall
  ; If migrating from Wix, always uninstall
  ; Beebeeb: before the buttons are read, that page has none. Not removed: an update stops; a person stays on the page.
  ${If} $WixMode = 1
    remove_wix:
    HideWindow
    Call RemoveWixInstall
    BringToFront
    ${If} $R8 != ""
    ${AndIf} $PassiveMode = 1
      Call GoOnBesideOwnInstall
    ${EndIf}
    ${IfThen} $R8 == "" ${|} Return ${|}
    ${If} $PassiveMode = 1
      Call StopForKeptWixInstall
      Goto remove_wix
    ${EndIf}
    ${If} $R8 == "running"
      nsis_tauri_utils::StrReplace "$(appRunningNext)" "{{product_name}}" "${PRODUCTNAME}"
      Pop $R1
      MessageBox MB_OK|MB_ICONEXCLAMATION "$R1"
    ${ElseIf} $R8 == "space"
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(msiNoRoom)"
    ${ElseIf} $R8 <> 1602
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(unableToUninstall)"
    ${EndIf}
    Abort
  ${EndIf}

  ${NSD_GetState} $R2 $R1

  ; In update mode, always proceeds without uninstalling
  ${If} $UpdateMode = 1
    Goto reinst_done
  ${EndIf}

  ; $R0 holds whether same(0)/upgrading(1)/downgrading(-1) version
  ; $R1 holds the radio buttons state:
  ;   1 => first choice was selected
  ;   0 => second choice was selected
  ${If} $R0 = 0 ; Same version, proceed
    ${If} $R1 = 1              ; User chose to add/reinstall
      Goto reinst_done
    ${Else}                    ; User chose to uninstall
      Goto reinst_uninstall
    ${EndIf}
  ${ElseIf} $R0 = 1 ; Upgrading
    ${If} $R1 = 1              ; User chose to uninstall
      Goto reinst_uninstall
    ${Else}
      Goto reinst_done         ; User chose NOT to uninstall
    ${EndIf}
  ${ElseIf} $R0 = -1 ; Downgrading
    ${If} $R1 = 1              ; User chose to uninstall
      Goto reinst_uninstall
    ${Else}
      Goto reinst_done         ; User chose NOT to uninstall
    ${EndIf}
  ${EndIf}

  reinst_uninstall:
    HideWindow
    ClearErrors

    ReadRegStr $4 SHCTX "${MANUPRODUCTKEY}" ""
    ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
    ${IfThen} $UpdateMode = 1 ${|} StrCpy $R1 "$R1 /UPDATE" ${|} ; append /UPDATE
    ${IfThen} $PassiveMode = 1 ${|} StrCpy $R1 "$R1 /P" ${|} ; append /P
    StrCpy $R1 "$R1 _?=$4" ; append uninstall directory
    ExecWait '$R1' $0

    BringToFront

    ${IfThen} ${Errors} ${|} StrCpy $0 2 ${|} ; ExecWait failed, set fake exit code

    ${If} $0 <> 0
    ${OrIf} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
      ; User cancelled NSIS uninstaller? return to select un/reinstall page
      ${If} $0 = 1
        Abort
      ${EndIf}

      ; Other erros? show generic error message and return to select un/reinstall page
      MessageBox MB_ICONEXCLAMATION "$(unableToUninstall)"
      Abort
    ${EndIf}
  reinst_done:
FunctionEnd

; 5. Choose install directory page
; Beebeeb: not over an install that stays: it is replaced where it is. In another folder the old program would stay, and
; go on starting at login.
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipFolderPage
!insertmacro MUI_PAGE_DIRECTORY

; 6. Start menu shortcut page
Var AppStartMenuFolder
!if "${STARTMENUFOLDER}" != ""
  !define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
  !define MUI_STARTMENUPAGE_DEFAULTFOLDER "${STARTMENUFOLDER}"
!else
  !define MUI_PAGE_CUSTOMFUNCTION_PRE Skip
!endif
!insertmacro MUI_PAGE_STARTMENU Application $AppStartMenuFolder

; 7. Installation page
!insertmacro MUI_PAGE_INSTFILES

; 8. Finish page
;
; Don't auto jump to finish page after installation page,
; because the installation page has useful info that can be used debug any issues with the installer.
!define MUI_FINISHPAGE_NOAUTOCLOSE
; Use show readme button in the finish page as a button create a desktop shortcut
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(createDesktop)"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateOrUpdateDesktopShortcut
; Show run app after installation.
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_FUNCTION RunMainBinary
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfPassive
!insertmacro MUI_PAGE_FINISH

Function RunMainBinary
  nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" ""
FunctionEnd

; Uninstaller Pages
; 1. Confirm uninstall page
Var DeleteAppDataCheckbox
Var DeleteAppDataCheckboxState
; Beebeeb (drive-complete-006b): "Keep downloaded files", ticked by default. Silent uninstall keeps them (never 0).
Var KeepFilesCheckbox
Var KeepFilesCheckboxState
!define /ifndef WS_EX_LAYOUTRTL         0x00400000
!define MUI_PAGE_CUSTOMFUNCTION_SHOW un.ConfirmShow
Function un.ConfirmShow ; Add add a `Delete app data` check box
  ; $1 inner dialog HWND
  ; $2 window DPI
  ; $3 style
  ; $4 x
  ; $5 y
  ; $6 width
  ; $7 height
  FindWindow $1 "#32770" "" $HWNDPARENT ; Find inner dialog
  System::Call "user32::GetDpiForWindow(p r1) i .r2"
  ${If} $(^RTL) = 1
    StrCpy $3 "${__NSD_CheckBox_EXSTYLE} | ${WS_EX_LAYOUTRTL}"
    IntOp $4 50 * $2
  ${Else}
    StrCpy $3 "${__NSD_CheckBox_EXSTYLE}"
    IntOp $4 0 * $2
  ${EndIf}
  IntOp $5 95 * $2
  IntOp $6 400 * $2
  IntOp $7 45 * $2
  IntOp $4 $4 / 96
  IntOp $5 $5 / 96
  IntOp $6 $6 / 96
  IntOp $7 $7 / 96
  System::Call 'user32::CreateWindowEx(i r3, w "${__NSD_CheckBox_CLASS}", w "$(deleteAppData)", i ${__NSD_CheckBox_STYLE}, i r4, i r5, i r6, i r7, p r1, i0, i0, i0) i .s'
  Pop $DeleteAppDataCheckbox
  SendMessage $HWNDPARENT ${WM_GETFONT} 0 0 $8
  SendMessage $DeleteAppDataCheckbox ${WM_SETFONT} $8 1
  ; Beebeeb (drive-complete-006b): the sync folder's choice, below the app-data box, ticked by default.
  IntOp $5 145 * $2
  IntOp $5 $5 / 96
  System::Call 'user32::CreateWindowEx(i r3, w "${__NSD_CheckBox_CLASS}", w "$(keepDownloadedFiles)", i ${__NSD_CheckBox_STYLE}, i r4, i r5, i r6, i r7, p r1, i0, i0, i0) i .s'
  Pop $KeepFilesCheckbox
  SendMessage $KeepFilesCheckbox ${WM_SETFONT} $8 1
  SendMessage $KeepFilesCheckbox ${BM_SETCHECK} ${BST_CHECKED} 0
FunctionEnd
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE un.ConfirmLeave
; Beebeeb: asks the app what deleting would lose (uninstall_hook.rs); $0 is its answer: 0 nothing, 3 maybe a file that is
; not uploaded, anything else not known. The window stands still meanwhile, so the header says why.
!macro BB_UNINSTALL_CHECK words
  StrCpy $0 "missing"
  ${If} ${FileExists} "$INSTDIR\${MAINBINARYNAME}.exe"
    !insertmacro MUI_HEADER_TEXT "$(MUI_UNTEXT_CONFIRM_TITLE)" "$(checkingUploads)"
    nsExec::Exec /TIMEOUT=30000 '"$INSTDIR\${MAINBINARYNAME}.exe" ${words}'
    Pop $0
    !insertmacro MUI_HEADER_TEXT "$(MUI_UNTEXT_CONFIRM_TITLE)" "$(MUI_UNTEXT_CONFIRM_SUBTITLE)"
  ${EndIf}
!macroend
Function un.ConfirmLeave
  SendMessage $DeleteAppDataCheckbox ${BM_GETCHECK} 0 0 $DeleteAppDataCheckboxState
  SendMessage $KeepFilesCheckbox ${BM_GETCHECK} 0 0 $KeepFilesCheckboxState
  StrCpy $2 "" ; "yes": the person already said that files may be lost
  ; Beebeeb: unticked deletes the folder. Say it when a file in it may not be uploaded. No ticks the box again and stays
  ; on this page.
  ${If} $KeepFilesCheckboxState <> ${BST_CHECKED}
    !insertmacro BB_UNINSTALL_CHECK "--uninstall-check"
    ${If} $0 != "0"
      StrCpy $1 "$(deleteFolderNotKnown)"
      ${IfThen} $0 == "3" ${|} StrCpy $1 "$(deleteFolderNotUploaded)" ${|}
      ${If} ${Cmd} `MessageBox MB_YESNO|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "$1$\n$\n$(deleteFolderAnyway)" IDNO`
        SendMessage $KeepFilesCheckbox ${BM_SETCHECK} ${BST_CHECKED} 0
        StrCpy $KeepFilesCheckboxState ${BST_CHECKED}
        Abort
      ${EndIf}
      StrCpy $2 "yes"
    ${EndIf}
  ${EndIf}
  ; Beebeeb: the app data holds files saved in the app until they are uploaded, also when the folder stays. No unticks the
  ; box and stays on this page.
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $2 == ""
    !insertmacro BB_UNINSTALL_CHECK "--uninstall-check data"
    ${If} $0 != "0"
      StrCpy $1 "$(deleteDataNotKnown)"
      ${IfThen} $0 == "3" ${|} StrCpy $1 "$(deleteDataNotUploaded)" ${|}
      ${If} ${Cmd} `MessageBox MB_YESNO|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "$1$\n$\n$(deleteDataAnyway)" IDNO`
        SendMessage $DeleteAppDataCheckbox ${BM_SETCHECK} ${BST_UNCHECKED} 0
        StrCpy $DeleteAppDataCheckboxState 0
        Abort
      ${EndIf}
    ${EndIf}
  ${EndIf}
FunctionEnd
!define MUI_PAGE_CUSTOMFUNCTION_PRE un.SkipIfPassive
!insertmacro MUI_UNPAGE_CONFIRM

; 2. Uninstalling Page
!insertmacro MUI_UNPAGE_INSTFILES

;Languages
!insertmacro MUI_LANGUAGE "English"
!insertmacro MUI_RESERVEFILE_LANGDLL
!include "English.nsh"

Function .onInit
  ${GetOptions} $CMDLINE "/P" $PassiveMode
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}

  ${GetOptions} $CMDLINE "/NS" $NoShortcutMode
  ${IfNot} ${Errors}
    StrCpy $NoShortcutMode 1
  ${EndIf}

  ${GetOptions} $CMDLINE "/UPDATE" $UpdateMode
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}

  !if "${DISPLAYLANGUAGESELECTOR}" == "true"
    !insertmacro MUI_LANGDLL_DISPLAY
  !endif

  !insertmacro SetContext

  ${If} $INSTDIR == "${PLACEHOLDER_INSTALL_DIR}"
    ; Set default install location
    !if "${INSTALLMODE}" == "perMachine"
      ${If} ${RunningX64}
        !if "${ARCH}" == "x64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else if "${ARCH}" == "arm64"
          StrCpy $INSTDIR "$PROGRAMFILES64\${PRODUCTNAME}"
        !else
          StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
        !endif
      ${Else}
        StrCpy $INSTDIR "$PROGRAMFILES\${PRODUCTNAME}"
      ${EndIf}
    !else if "${INSTALLMODE}" == "currentUser"
      StrCpy $INSTDIR "$LOCALAPPDATA\${PRODUCTNAME}"
    !endif

    Call RestorePreviousInstallLocation
  ${EndIf}


  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_INIT
  !endif

  ; Beebeeb: an MSI install has no NSIS entry; found by the scan the reinstall page uses.
  Call FindWixInstall

  ; Beebeeb: a Windows this version does not run on. An updater that started this installer has already closed the app:
  ; the one that was there opens again. That is why the command line and the folder are read first.
  ${IfNot} ${AtLeastBuild} ${MINWINBUILD}
    ${If} $UpdateMode = 1
      MessageBox MB_OK|MB_ICONSTOP "$(windowsTooOldUpdate)" /SD IDOK
      Call StartOldApp
    ${Else}
      MessageBox MB_OK|MB_ICONSTOP "$(windowsTooOld)" /SD IDOK
    ${EndIf}
    SetErrorLevel 1
    Abort
  ${EndIf}

  ; Beebeeb: refuse to run over an install older than the bridge release, in every mode (interactive, /P, /S),
  ; before a page is shown or a file is touched. No uninstall entry: a first install, nothing to refuse.
  ReadRegStr $R0 SHCTX "${UNINSTKEY}" "DisplayVersion"
  ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
  ${If} "$R0$R1" != ""
    !insertmacro RefuseBelowBridge "$R0"
  ${EndIf}
  ; The same for an MSI install.
  ${If} $WixMode = 1
    ReadRegStr $R0 HKLM "$R6" "DisplayVersion"
    !insertmacro RefuseBelowBridge "$R0"
  ${EndIf}

  ; Beebeeb: as early as it can be, while the old app is still on its way out.
  ${If} $UpdateMode = 1
    Call StopExplorerStartingOldApp
  ${EndIf}

  ; Beebeeb: a silent install shows no page, so the MSI install is removed here, or nothing is installed.
  ${If} ${Silent}
  ${AndIf} $WixMode = 1
    Call RemoveWixInstall
    ${If} $R8 != ""
      Call GoOnBesideOwnInstall
    ${EndIf}
    ${If} $R8 != ""
      Call StopForKeptWixInstall
    ${EndIf}
  ${EndIf}
FunctionEnd


Section EarlyChecks
  ; Abort silent installer if downgrades is disabled
  !if "${ALLOWDOWNGRADES}" == "false"
  ${If} ${Silent}
    ; If downgrading
    ${If} $R0 = -1
      System::Call 'kernel32::AttachConsole(i -1)i.r0'
      ${If} $0 <> 0
        System::Call 'kernel32::GetStdHandle(i -11)i.r0'
        System::call 'kernel32::SetConsoleTextAttribute(i r0, i 0x0004)' ; set red color
        FileWrite $0 "$(silentDowngrades)"
      ${EndIf}
      Abort
    ${EndIf}
  ${EndIf}
  !endif

SectionEnd

; No WebView2 section: the native app has no web view, so the installer neither checks for the WebView2 runtime
; nor downloads its bootstrapper (the 0.8.x installer fetched it from go.microsoft.com on a PC without it).

Section Install
  SetOutPath $INSTDIR

  !ifmacrodef NSIS_HOOK_PREINSTALL
    !insertmacro NSIS_HOOK_PREINSTALL
  !endif

  Call StopExplorerStartingOldApp
  !insertmacro CheckIfAppIsRunning "${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  ; Copy main executable
  File "${MAINBINARYSRCPATH}"

  ; Copy resources

  ; Copy external binaries
  ; Beebeeb: the two helpers the app starts confined; it looks for each beside its own exe (office_host::helper_exe,
  ; media::transport::HELPER_NAME). Like the app exe they carry the Visual C++ runtime inside (build-installer.ps1 checks it).
  File "${OFFICERENDERSRCPATH}"
  File "${MEDIAHELPERSRCPATH}"

  ; Beebeeb: the third-party licence notice, beside the app exe (Settings > About > Open-source licences opens this
  ; file by this name, frames/settings/about.rs LICENCES_FILE) and a Start Menu entry for it. Written on every install,
  ; an update too, so the file always matches the exes.
  File "${LICENSESRCPATH}"
  ${If} $NoShortcutMode = 0
    CreateShortcut "$SMPROGRAMS\${PRODUCTNAME} licences.lnk" "$INSTDIR\THIRD-PARTY-LICENSES.md"
  ${EndIf}

  ; Create file associations

  ; Register deep links

  ; Create uninstaller
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ; Save $INSTDIR in registry for future installations
  WriteRegStr SHCTX "${MANUPRODUCTKEY}" "" $INSTDIR

  !if "${INSTALLMODE}" == "both"
    ; Save install mode to be selected by default for the next installation such as updating
    ; or when uninstalling
    WriteRegStr SHCTX "${UNINSTKEY}" $MultiUser.InstallMode 1
  !endif

  ; Remove old main binary if it doesn't match new main binary name
  ReadRegStr $OldMainBinaryName SHCTX "${UNINSTKEY}" "MainBinaryName"
  ${If} $OldMainBinaryName != ""
  ${AndIf} $OldMainBinaryName != "${MAINBINARYNAME}.exe"
    Delete "$INSTDIR\$OldMainBinaryName"
  ${EndIf}

  ; Save current MAINBINARYNAME for future updates
  WriteRegStr SHCTX "${UNINSTKEY}" "MainBinaryName" "${MAINBINARYNAME}.exe"

  ; Registry information for add/remove programs
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayName" "${PRODUCTNAME}"
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayIcon" "$\"$INSTDIR\${MAINBINARYNAME}.exe$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr SHCTX "${UNINSTKEY}" "Publisher" "${MANUFACTURER}"
  WriteRegStr SHCTX "${UNINSTKEY}" "InstallLocation" "$\"$INSTDIR$\""
  WriteRegStr SHCTX "${UNINSTKEY}" "UninstallString" "$\"$INSTDIR\uninstall.exe$\""
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoModify" "1"
  WriteRegDWORD SHCTX "${UNINSTKEY}" "NoRepair" "1"

  ${GetSize} "$INSTDIR" "/M=uninstall.exe /S=0K /G=0" $0 $1 $2
  IntOp $0 $0 + ${ESTIMATEDSIZE}
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD SHCTX "${UNINSTKEY}" "EstimatedSize" "$0"

  !if "${HOMEPAGE}" != ""
    WriteRegStr SHCTX "${UNINSTKEY}" "URLInfoAbout" "${HOMEPAGE}"
    WriteRegStr SHCTX "${UNINSTKEY}" "URLUpdateInfo" "${HOMEPAGE}"
    WriteRegStr SHCTX "${UNINSTKEY}" "HelpLink" "${HOMEPAGE}"
  !endif

  ; Beebeeb: this install took the place of an MSI install, whose uninstall leaves the start-at-login value behind,
  ; naming a program that is gone; or it stands beside one that stays (GoOnBesideOwnInstall), and only this one may
  ; start at login. On stays on: it now starts this app, in the app's own form (shell/autostart.rs,
  ; command_line). Off (no value) stays off.
  ${If} $WixMode = 1
    ReadRegStr $R1 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
    ${If} $R1 != ""
      ${StrLoc} $R2 $R1 "\${MAINBINARYNAME}.exe" ">"
      ${If} $R2 != ""
        WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}" '"$INSTDIR\${MAINBINARYNAME}.exe" --autostart'
      ${EndIf}
    ${EndIf}
  ${EndIf}

  ; Create start menu shortcut
  !insertmacro MUI_STARTMENU_WRITE_BEGIN Application
    Call CreateOrUpdateStartMenuShortcut
  !insertmacro MUI_STARTMENU_WRITE_END

  ; Create desktop shortcut for silent and passive installers
  ; because finish page will be skipped
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    Call CreateOrUpdateDesktopShortcut
  ${EndIf}

  !ifmacrodef NSIS_HOOK_POSTINSTALL
    !insertmacro NSIS_HOOK_POSTINSTALL
  !endif

  ; Auto close this page for passive mode
  ${If} $PassiveMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd

Function .onInstSuccess
  ; Check for `/R` flag only in silent and passive installers because
  ; GUI installer has a toggle for the user to (re)start the app
  ${If} $PassiveMode = 1
  ${OrIf} ${Silent}
    ${GetOptions} $CMDLINE "/R" $R0
    ${IfNot} ${Errors}
      ${GetOptions} $CMDLINE "/ARGS" $R0
      nsis_tauri_utils::RunAsUser "$INSTDIR\${MAINBINARYNAME}.exe" "$R0"
    ${EndIf}
  ${EndIf}
FunctionEnd

Function un.onInit
  !insertmacro SetContext

  !if "${INSTALLMODE}" == "both"
    !insertmacro MULTIUSER_UNINIT
  !endif

  !insertmacro MUI_UNGETLANGUAGE

  ${GetOptions} $CMDLINE "/P" $PassiveMode
  ${IfNot} ${Errors}
    StrCpy $PassiveMode 1
  ${EndIf}

  ${GetOptions} $CMDLINE "/UPDATE" $UpdateMode
  ${IfNot} ${Errors}
    StrCpy $UpdateMode 1
  ${EndIf}

  ; Beebeeb: keep downloaded files unless the person unticks the box (a silent or passive uninstall never shows it).
  StrCpy $KeepFilesCheckboxState ${BST_CHECKED}
FunctionEnd

Section Uninstall

  !ifmacrodef NSIS_HOOK_PREUNINSTALL
    !insertmacro NSIS_HOOK_PREUNINSTALL
  !endif

  !insertmacro CheckIfAppIsRunning "${MAINBINARYNAME}.exe" "${PRODUCTNAME}"

  ; Beebeeb (drive-complete-006b): the app has stopped and its exe is still here: unregister the sync folder.
  !insertmacro BB_UNINSTALL_SYNC_FOLDER "$INSTDIR\${MAINBINARYNAME}.exe"

  ; Delete the app directory and its content from disk
  ; Copy main executable
  Delete "$INSTDIR\${MAINBINARYNAME}.exe"

  ; Delete resources

  ; Delete external binaries
  Delete "$INSTDIR\beebeeb-office-render.exe"
  Delete "$INSTDIR\beebeeb-media-helper.exe"
  Delete "$INSTDIR\THIRD-PARTY-LICENSES.md"

  ; Delete app associations

  ; Delete deep links


  ; Delete uninstaller
  Delete "$INSTDIR\uninstall.exe"

  RMDir "$INSTDIR"

  ; Remove shortcuts if not updating
  ${If} $UpdateMode <> 1
    !insertmacro DeleteAppUserModelId

    ; Remove start menu shortcut
    !insertmacro MUI_STARTMENU_GETFOLDER Application $AppStartMenuFolder
    !insertmacro IsShortcutTarget "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $0
    ${If} $0 = 1
      !insertmacro UnpinShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
      Delete "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
      RMDir "$SMPROGRAMS\$AppStartMenuFolder"
    ${EndIf}
    !insertmacro IsShortcutTarget "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $0
    ${If} $0 = 1
      !insertmacro UnpinShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk"
      Delete "$SMPROGRAMS\${PRODUCTNAME}.lnk"
    ${EndIf}

    Delete "$SMPROGRAMS\${PRODUCTNAME} licences.lnk"

    ; Remove desktop shortcuts
    !insertmacro IsShortcutTarget "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Pop $0
    ${If} $0 = 1
      !insertmacro UnpinShortcut "$DESKTOP\${PRODUCTNAME}.lnk"
      Delete "$DESKTOP\${PRODUCTNAME}.lnk"
    ${EndIf}
  ${EndIf}

  ; Remove registry information for add/remove programs
  !if "${INSTALLMODE}" == "both"
    DeleteRegKey SHCTX "${UNINSTKEY}"
  !else if "${INSTALLMODE}" == "perMachine"
    DeleteRegKey HKLM "${UNINSTKEY}"
  !else
    DeleteRegKey HKCU "${UNINSTKEY}"
  !endif

  ; Removes the Autostart entry for ${PRODUCTNAME} from the HKCU Run key if it exists.
  ; This ensures the program does not launch automatically after uninstallation if it exists.
  ; If it doesn't exist, it does nothing.
  ; We do this when not updating (to preserve the registry value on updates)
  ${If} $UpdateMode <> 1
    DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"
  ${EndIf}

  ; Delete app data if the checkbox is selected
  ; and if not updating
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    ; Clear the install location $INSTDIR from registry
    DeleteRegKey SHCTX "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty SHCTX "${MANUKEY}"

    ; Clear the install language from registry
    DeleteRegValue HKCU "${MANUPRODUCTKEY}" "Installer Language"
    DeleteRegKey /ifempty HKCU "${MANUPRODUCTKEY}"
    DeleteRegKey /ifempty HKCU "${MANUKEY}"

    SetShellVarContext current
    RmDir /r "$APPDATA\${BUNDLEID}"
    ; Beebeeb: never the copies of a person's own files in it (keep-copies.nsh).
    !if "${BB_STATE_FOLDER}" != "$LOCALAPPDATA\${BUNDLEID}"
      Push "${BB_STATE_FOLDER}"
      Call un.BbDeleteExceptCopies
    !endif
    Push "$LOCALAPPDATA\${BUNDLEID}"
    Call un.BbDeleteExceptCopies
  ${EndIf}

  !ifmacrodef NSIS_HOOK_POSTUNINSTALL
    !insertmacro NSIS_HOOK_POSTUNINSTALL
  !endif

  ; Auto close if passive mode or updating
  ${If} $PassiveMode = 1
  ${OrIf} $UpdateMode = 1
    SetAutoClose true
  ${EndIf}
SectionEnd

Function RestorePreviousInstallLocation
  ReadRegStr $4 SHCTX "${MANUPRODUCTKEY}" ""
  StrCmp $4 "" +2 0
    StrCpy $INSTDIR $4
FunctionEnd

Function Skip
  Abort
FunctionEnd

Function SkipFolderPage
  ${IfThen} $PassiveMode = 1 ${|} Abort ${|}
  ReadRegStr $R1 SHCTX "${UNINSTKEY}" "UninstallString"
  ${If} $R1 != ""
  ${AndIf} ${FileExists} "$INSTDIR\uninstall.exe"
    Abort
  ${EndIf}
FunctionEnd

Function SkipIfPassive
  ${IfThen} $PassiveMode = 1  ${|} Abort ${|}
FunctionEnd
Function un.SkipIfPassive
  ${IfThen} $PassiveMode = 1  ${|} Abort ${|}
FunctionEnd

Function CreateOrUpdateStartMenuShortcut
  ; We used to use product name as MAINBINARYNAME
  ; migrate old shortcuts to target the new MAINBINARYNAME
  StrCpy $R0 0

  !insertmacro IsShortcutTarget "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\$OldMainBinaryName"
  Pop $0
  ${If} $0 = 1
    !insertmacro SetShortcutTarget "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    StrCpy $R0 1
  ${EndIf}

  !insertmacro IsShortcutTarget "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\$OldMainBinaryName"
  Pop $0
  ${If} $0 = 1
    !insertmacro SetShortcutTarget "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    StrCpy $R0 1
  ${EndIf}

  ${If} $R0 = 1
    Return
  ${EndIf}

  ; Skip creating shortcut if in update mode or no shortcut mode
  ; but always create if migrating from wix
  ${If} $WixMode = 0
    ${If} $UpdateMode = 1
    ${OrIf} $NoShortcutMode = 1
      Return
    ${EndIf}
  ${EndIf}

  !if "${STARTMENUFOLDER}" != ""
    CreateDirectory "$SMPROGRAMS\$AppStartMenuFolder"
    CreateShortcut "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    !insertmacro SetLnkAppUserModelId "$SMPROGRAMS\$AppStartMenuFolder\${PRODUCTNAME}.lnk"
  !else
    CreateShortcut "$SMPROGRAMS\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    !insertmacro SetLnkAppUserModelId "$SMPROGRAMS\${PRODUCTNAME}.lnk"
  !endif
FunctionEnd

Function CreateOrUpdateDesktopShortcut
  ; We used to use product name as MAINBINARYNAME
  ; migrate old shortcuts to target the new MAINBINARYNAME
  !insertmacro IsShortcutTarget "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\$OldMainBinaryName"
  Pop $0
  ${If} $0 = 1
    !insertmacro SetShortcutTarget "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
    Return
  ${EndIf}

  ; Skip creating shortcut if in update mode or no shortcut mode
  ; but always create if migrating from wix
  ${If} $WixMode = 0
    ${If} $UpdateMode = 1
    ${OrIf} $NoShortcutMode = 1
      Return
    ${EndIf}
  ${EndIf}

  CreateShortcut "$DESKTOP\${PRODUCTNAME}.lnk" "$INSTDIR\${MAINBINARYNAME}.exe"
  !insertmacro SetLnkAppUserModelId "$DESKTOP\${PRODUCTNAME}.lnk"
FunctionEnd
