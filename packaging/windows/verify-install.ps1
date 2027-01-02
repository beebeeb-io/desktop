<#
.SYNOPSIS
  Checks an installed (or uninstalled) native Beebeeb against what the installer promises. Read-only.

.DESCRIPTION
  -Phase installed    files, uninstall entry (exactly one), install-location key, Start-menu and desktop shortcut,
                      and no WebView2: none in the binary, no EBWebView profile left. (That the installer itself
                      carries none is checked by build-installer.ps1 on the script: the built file is compressed.)
  -Phase uninstalled  the install folder, the uninstall entry, the shortcuts, the autostart entry and the right-click entries
                      are gone, and the app's data folder is still there if it was (a silent uninstall never deletes data).

  Ends with one count line, "VERIFY <phase>: N passed, M failed", and exits 1 unless M is 0 and N is the expected
  number of checks (a run that checked nothing is a failure).

.EXAMPLE
  .\verify-install.ps1 -Mode test -Version 0.9.0 -Phase installed
#>
[CmdletBinding()]
param(
  [ValidateSet('test', 'release')][string]$Mode = 'test',
  [Parameter(Mandatory = $true)][string]$Version,
  [ValidateSet('installed', 'uninstalled')][string]$Phase = 'installed',
  # Test hooks (verify-install.tests.ps1): check another folder, read another installer script.
  [string]$InstallDir = '',
  [string]$InstallerScript = ''
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Not a parameter default: under `powershell -File` $PSScriptRoot is still empty when the defaults are read.
if (!$InstallerScript) { $InstallerScript = Join-Path $PSScriptRoot 'installer.nsi' }

if ($Mode -eq 'release') { $product = 'Beebeeb'; $menuName = 'Beebeeb'; $bundleId = 'io.beebeeb.app'; $binary = 'beebeeb-desktop.exe' }
else { $product = 'Beebeeb Test'; $menuName = 'BeebeebTest'; $bundleId = 'io.beebeeb.app.test'; $binary = 'beebeeb-desktop-test.exe' }

$installDir = if ($InstallDir) { $InstallDir } else { Join-Path $env:LOCALAPPDATA $product }
$exe = Join-Path $installDir $binary
$uninstKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$product"
$manuKey = "HKCU:\Software\beebeeb\$product"
$startLnk = Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs\$product.lnk"
$desktopLnk = Join-Path ([Environment]::GetFolderPath('Desktop')) "$product.lnk"
$dataDir = Join-Path $env:LOCALAPPDATA $bundleId

$script:passed = 0; $script:failed = 0
function Check([string]$Name, [bool]$Ok, [string]$Detail = '') {
  if ($Ok) { $script:passed++; "ok    $Name" } else { $script:failed++; "FAIL  $Name  $Detail" }
}
function RegValue([string]$Key, [string]$Name) {
  $item = Get-ItemProperty -LiteralPath $Key -ErrorAction SilentlyContinue
  if ($null -eq $item) { return $null }
  $property = $item.PSObject.Properties[$Name]
  if ($null -eq $property) { return $null }
  return $property.Value
}
function ShortcutTarget([string]$Path) {
  if (!(Test-Path -LiteralPath $Path)) { return $null }
  return (New-Object -ComObject WScript.Shell).CreateShortcut($Path).TargetPath
}
# Every uninstall entry on this PC whose display name is exactly this product: per-user, per-machine, both views.
function UninstallEntries {
  $roots = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall',
           'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall',
           'HKLM:\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall'
  $found = @()
  foreach ($root in $roots) {
    if (!(Test-Path -LiteralPath $root)) { continue }
    foreach ($key in Get-ChildItem -LiteralPath $root) {
      $name = $key.GetValue('DisplayName')
      if ($name -eq $product) { $found += $key.Name }
    }
  }
  return ,$found
}
# True when the file holds the text, as ASCII or UTF-16LE. Reads the whole file (the app is tens of MiB).
function FileContains([string]$Path, [string]$Text) {
  $bytes = [IO.File]::ReadAllBytes($Path)
  $latin = [Text.Encoding]::GetEncoding(28591).GetString($bytes)
  $wide = [Text.Encoding]::GetEncoding(28591).GetString([Text.Encoding]::Unicode.GetBytes($Text))
  return ($latin.IndexOf($Text, [StringComparison]::OrdinalIgnoreCase) -ge 0) -or ($latin.IndexOf($wide, [StringComparison]::OrdinalIgnoreCase) -ge 0)
}

# The files the installer puts in the install folder: the `Delete "$INSTDIR\<name>"` lines of installer.nsi's
# uninstall section, the one list that names each file the installer writes (the binary as ${MAINBINARYNAME}.exe).
# Lines that name a variable other than the binary (the old binary of an update) are not part of it.
function InstalledFileList([string]$Script, [string]$Binary) {
  $names = @()
  foreach ($line in Get-Content -LiteralPath $Script) {
    if ($line -match '^\s*Delete\s+"\$INSTDIR\\([^"]+)"\s*$') {
      $name = $Matches[1].Replace('${MAINBINARYNAME}', [IO.Path]::GetFileNameWithoutExtension($Binary))
      if ($name -notmatch '[$]') { $names += $name }
    }
  }
  return @($names | Sort-Object -Unique)
}

if ($Phase -eq 'installed') {
  $expected = 14
  Check 'the app binary is installed' (Test-Path -LiteralPath $exe)
  Check 'the uninstaller is installed' (Test-Path -LiteralPath (Join-Path $installDir 'uninstall.exe'))
  $want = @(InstalledFileList $InstallerScript $binary)
  $files = @(Get-ChildItem -LiteralPath $installDir -Force -ErrorAction SilentlyContinue | ForEach-Object Name | Sort-Object)
  Check 'the install folder holds exactly the files the installer writes' ($want.Count -gt 0 -and ($files -join ',') -eq ($want -join ',')) "found: $($files -join ',') expected: $($want -join ',')"
  Check 'uninstall entry: DisplayName' ((RegValue $uninstKey 'DisplayName') -eq $product)
  Check 'uninstall entry: DisplayVersion' ((RegValue $uninstKey 'DisplayVersion') -eq $Version) "$(RegValue $uninstKey 'DisplayVersion')"
  Check 'uninstall entry: Publisher' ((RegValue $uninstKey 'Publisher') -eq 'beebeeb')
  Check 'uninstall entry: MainBinaryName' ((RegValue $uninstKey 'MainBinaryName') -eq $binary)
  Check 'uninstall entry: UninstallString' ((RegValue $uninstKey 'UninstallString') -eq "`"$installDir\uninstall.exe`"")
  $entries = UninstallEntries
  Check 'exactly one uninstall entry for this product' ($entries.Count -eq 1) ($entries -join ' | ')
  Check 'the install location is recorded' ((RegValue $manuKey '(default)') -eq $installDir) "$(RegValue $manuKey '(default)')"
  Check 'the Start-menu shortcut opens the binary' ((ShortcutTarget $startLnk) -eq $exe) "$(ShortcutTarget $startLnk)"
  Check 'the desktop shortcut opens the binary' ((ShortcutTarget $desktopLnk) -eq $exe) "$(ShortcutTarget $desktopLnk)"
  $webviewInBinary = (Test-Path -LiteralPath $exe) -and ((FileContains $exe 'WebView2Loader') -or (FileContains $exe 'EBWebView'))
  Check 'the binary does not load WebView2' (!$webviewInBinary)
  Check 'no WebView2 profile is left in the app data folder' (!(Test-Path -LiteralPath (Join-Path $dataDir 'EBWebView')))
} else {
  $expected = 7
  Check 'the install folder is gone' (!(Test-Path -LiteralPath $installDir))
  Check 'the uninstall entry is gone' (!(Test-Path -LiteralPath $uninstKey))
  $entries = UninstallEntries
  Check 'no uninstall entry for this product anywhere' ($entries.Count -eq 0) ($entries -join ' | ')
  Check 'the Start-menu shortcut is gone' (!(Test-Path -LiteralPath $startLnk))
  Check 'the desktop shortcut is gone' (!(Test-Path -LiteralPath $desktopLnk))
  Check 'the autostart entry is gone' ($null -eq (RegValue 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' $product))
  # LiteralPath: the key really is named "*" (every file's menu). The keys are "<name>.<place>.<verb>" (windows_verbs.rs).
  $menu = @(Get-ChildItem -LiteralPath 'HKCU:\Software\Classes\*\shell' -ErrorAction SilentlyContinue | Where-Object { $_.PSChildName -like "$menuName.*" })
  Check 'the right-click entries are gone' ($menu.Count -eq 0) "$($menu.Count) left"
  if (Test-Path -LiteralPath $dataDir) { "note  the data folder is kept: $dataDir" } else { "note  no data folder: $dataDir" }
}

"VERIFY ${Phase}: $script:passed passed, $script:failed failed"
if ($script:failed -ne 0 -or $script:passed -ne $expected) { "expected $expected checks to pass"; exit 1 }
