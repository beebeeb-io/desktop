<# Self test of pe-imports.ps1 (plain PowerShell, no Pester): small made-up exes with a known import table, and one of
   Windows' own files. Exits 1 on any miss. #>
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'pe-imports.ps1')

# A 64-bit program file with one section (address 0x1000, at 0x200 in the file) that holds the two import tables.
function New-Pe([string]$Path, [string[]]$AtStart, [string[]]$Delayed) {
  $b = New-Object byte[] 0x1200
  $w16 = { param($at, $v) [BitConverter]::GetBytes([uint16]$v).CopyTo($b, $at) }
  $w32 = { param($at, $v) [BitConverter]::GetBytes([uint32]$v).CopyTo($b, $at) }
  & $w16 0 0x5A4D; & $w32 0x3C 0x40; & $w32 0x40 0x4550
  & $w16 0x46 1; & $w16 0x54 240                                  # one section; the optional header's size
  & $w16 0x58 0x20B; & $w32 (0x58 + 108) 16                       # PE32+, 16 data directories
  $s = 0x58 + 240
  & $w32 ($s + 8) 0x1000; & $w32 ($s + 12) 0x1000; & $w32 ($s + 16) 0x1000; & $w32 ($s + 20) 0x200
  $script:text = 0x800
  $table = {
    param($directory, $at, $size, $nameAt, $names)
    if ($names.Count -eq 0) { return }
    & $w32 (0x58 + 112 + 8 * $directory) (0x1000 + $at)
    foreach ($n in $names) {
      & $w32 (0x200 + $at + $nameAt) (0x1000 + $script:text)
      [Text.Encoding]::ASCII.GetBytes($n).CopyTo($b, 0x200 + $script:text)
      $script:text += $n.Length + 1; $at += $size
    }
  }
  & $table 1 0 20 12 $AtStart
  & $table 13 0x400 32 4 $Delayed
  [IO.File]::WriteAllBytes($Path, $b)
}

$root = Join-Path $env:TEMP ('bb-pe-selftest-' + [guid]::NewGuid().ToString('N'))
$script:bad = 0; $script:good = 0
function Expect([string]$Name, [string]$Got, [string]$Want) {
  if ($Got -ceq $Want) { $script:good++; "ok    $Name" } else { $script:bad++; "FAIL  $Name  got: '$Got' wanted: '$Want'" }
}
function Reading([scriptblock]$Read) { try { (& $Read) -join ',' } catch { 'refused' } }
try {
  New-Item -ItemType Directory -Force $root | Out-Null
  $exe = Join-Path $root 'a.exe'
  New-Pe $exe @('KERNEL32.dll', 'VCRUNTIME140.dll', 'VCRUNTIME140_1.dll', 'MSVCP140.dll') @()
  Expect 'every library is read' (Reading { Get-PeImports $exe }) 'kernel32.dll,msvcp140.dll,vcruntime140.dll,vcruntime140_1.dll'
  Expect 'the Visual C++ runtime is found' (Reading { Get-VcRuntimeImports $exe }) 'msvcp140.dll,vcruntime140.dll,vcruntime140_1.dll'
  New-Pe $exe @('KERNEL32.dll') @('ole32.dll', 'VCRUNTIME140.dll')
  Expect 'also when it is delay-loaded' (Reading { Get-VcRuntimeImports $exe }) 'vcruntime140.dll'
  New-Pe $exe @('KERNEL32.dll', 'msvcrt.dll', 'msvcp_win.dll', 'ucrtbase.dll', 'api-ms-win-crt-heap-l1-1-0.dll', 'MFPlat.DLL') @()
  Expect "Windows' own libraries are fine" (Reading { Get-VcRuntimeImports $exe }) ''
  New-Pe $exe @() @()
  Expect 'a program with no import table is refused' (Reading { Get-VcRuntimeImports $exe }) 'refused'
  [IO.File]::WriteAllText($exe, 'x' * 100)
  Expect 'a file that is no program is refused' (Reading { Get-VcRuntimeImports $exe }) 'refused'
  $real = Get-PeImports (Join-Path $env:SystemRoot 'System32\kernel32.dll')
  Expect "a real file of Windows is read" ([string]($real -contains 'ntdll.dll')) 'True'
} finally {
  if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
"SELFTEST pe-imports: $script:good passed, $script:bad failed"
if ($script:bad -ne 0 -or $script:good -ne 7) { exit 1 }
