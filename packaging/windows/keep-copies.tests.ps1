<# Self test of keep-copies.nsh (plain PowerShell, no Pester): what "Delete the application data" deletes and keeps. Builds
   a tiny silent program around the real NSIS function and runs it on made-up folders in $env:TEMP. Nothing is installed
   and no folder of Beebeeb is looked at. Needs NSIS: -NsisDir, BEEBEEB_NSIS_DIR or Program Files. Exits 1 on any miss.
   -Script: another keep-copies.nsh, to see the test fail. #>
param([string]$NsisDir = '', [string]$Script = '')
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if (!$Script) { $Script = Join-Path $PSScriptRoot 'keep-copies.nsh' }
$makensis = @($NsisDir, $env:BEEBEEB_NSIS_DIR, "${env:ProgramFiles(x86)}\NSIS", "$env:ProgramFiles\NSIS") |
  Where-Object { $_ } | ForEach-Object { Join-Path $_ 'makensis.exe' } | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (!$makensis) { Write-Host 'FAILED no NSIS found (-NsisDir or BEEBEEB_NSIS_DIR)'; exit 1 }

$root = Join-Path $env:TEMP ('bb-keep-selftest-' + [guid]::NewGuid().ToString('N'))
$script:good = 0; $script:bad = 0
function Expect([string]$Name, [bool]$Ok) { if ($Ok) { $script:good++; "ok    $Name" } else { $script:bad++; "FAIL  $Name" } }
function Put([string]$Path, [string]$Text = 'x') {
  New-Item -ItemType Directory -Force (Split-Path -Parent $Path) | Out-Null
  [IO.File]::WriteAllText($Path, $Text)
}
function Clean([string]$Folder) {
  $run = Start-Process -FilePath $program -ArgumentList "/FOLDER=$Folder" -Wait -PassThru
  if ($run.ExitCode -ne 0) { throw "the test program ended with $($run.ExitCode)" }
}
try {
  New-Item -ItemType Directory -Force $root | Out-Null
  $program = Join-Path $root 'clean.exe'
  $nsi = Join-Path $root 'clean.nsi'
  @"
Unicode true
Name "keep-copies test"
OutFile "$program"
RequestExecutionLevel user
SilentInstall silent
!include LogicLib.nsh
!include FileFunc.nsh
!include "$Script"
!insertmacro BB_DELETE_EXCEPT_COPIES ""
Section
  `${GetOptions} `$CMDLINE "/FOLDER=" `$R0
  StrCpy `$0 "kept"
  Push `$R0
  Call BbDeleteExceptCopies
  `${If} `$0 != "kept"
    SetErrorLevel 5
  `${EndIf}
SectionEnd
"@ | Set-Content -LiteralPath $nsi -Encoding utf8
  & $makensis /V2 $nsi | Out-Host
  if ($LASTEXITCODE -ne 0) { throw "makensis (exit $LASTEXITCODE)" }

  # The state folder as a used app leaves it, with both kinds of copies.
  $state = Join-Path $root 'io.example.state'
  Put "$state\state.db"; Put "$state\Logs\a.log"; Put "$state\Cache\deep\er\b.bin"
  Put "$state\Changes not sent\0a1b\2026-12-01 at 10.00.00\Budget.xlsx" 'only copy'
  Put "$state\Replaced on this PC\0a1b\c2d3\Plan.docx" 'this PC'
  Put "$state\read-only.txt"; Set-ItemProperty -LiteralPath "$state\read-only.txt" -Name IsReadOnly -Value $true
  Clean $state
  Expect 'changes that were not sent stay, byte for byte' ((Test-Path "$state\Changes not sent\0a1b\2026-12-01 at 10.00.00\Budget.xlsx") -and [IO.File]::ReadAllText("$state\Changes not sent\0a1b\2026-12-01 at 10.00.00\Budget.xlsx") -eq 'only copy')
  Expect 'replaced versions stay, byte for byte' ((Test-Path "$state\Replaced on this PC\0a1b\c2d3\Plan.docx") -and [IO.File]::ReadAllText("$state\Replaced on this PC\0a1b\c2d3\Plan.docx") -eq 'this PC')
  Expect 'everything else is gone' ((@(Get-ChildItem -LiteralPath $state -Force | ForEach-Object Name | Sort-Object) -join ',') -eq 'Changes not sent,Replaced on this PC')

  # No copies: the folder goes whole, also with the empty folders the app made for them.
  $none = Join-Path $root 'none'
  Put "$none\desktop.toml"; New-Item -ItemType Directory -Force "$none\Changes not sent", "$none\Replaced on this PC", "$none\empty" | Out-Null
  Clean $none
  Expect 'a folder without copies goes whole' (!(Test-Path -LiteralPath $none))

  # The test build keeps its state one folder down: named first, then its parent.
  $outer = Join-Path $root 'outer'
  Put "$outer\inner\Changes not sent\a.txt"; Put "$outer\inner\state.db"; Put "$outer\Logs\a.log"
  Clean "$outer\inner"; Clean $outer
  Expect 'copies one folder down stay' ((Test-Path "$outer\inner\Changes not sent\a.txt") -and !(Test-Path "$outer\inner\state.db") -and !(Test-Path "$outer\Logs"))

  # A file of that name is no folder of copies the app made, but it is not ours to judge either: it stays.
  $file = Join-Path $root 'file'; Put "$file\Changes not sent"; Put "$file\b"
  Clean $file
  Expect 'a file of that name stays too' ((Test-Path "$file\Changes not sent") -and !(Test-Path "$file\b"))

  # Only the folder it was given.
  Put "$root\beside\state.db"
  Clean (Join-Path $root 'not there')
  Expect 'a folder that is not there changes nothing' ((Test-Path "$root\beside\state.db") -and (Test-Path $program))
} finally {
  if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
"SELFTEST keep-copies: $script:good passed, $script:bad failed"
if ($script:bad -ne 0 -or $script:good -ne 7) { exit 1 }
