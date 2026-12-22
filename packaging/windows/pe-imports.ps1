<#
.SYNOPSIS
  What an exe needs before it can start: the libraries in its import table. Dot-source it.

.DESCRIPTION
  A clean Windows has no Visual C++ runtime (VCRUNTIME140.dll, MSVCP140.dll). An exe that imports one does not start
  there, and Windows only says that a DLL is missing. The app and its helpers are linked with the runtime inside
  (CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS, see README.md); build-installer.ps1 refuses an exe that is not.

    Get-PeImports <exe>        the library names, lower case: loaded at start and delay-loaded
    Get-VcRuntimeImports <exe> only those that come with the Visual C++ runtime, not with Windows

  Both throw on a file whose import table cannot be read: "not read" is never "nothing needed".
#>

function Get-PeImports([string]$Path) {
  $b = [IO.File]::ReadAllBytes($Path)
  $u16 = { param($at) [int][BitConverter]::ToUInt16($b, $at) }
  $u32 = { param($at) [long][BitConverter]::ToUInt32($b, $at) }
  if ($b.Length -lt 0x40 -or (& $u16 0) -ne 0x5A4D) { throw "$Path is not a Windows program" }
  $pe = [int](& $u32 0x3C)
  if ((& $u32 $pe) -ne 0x4550) { throw "$Path is not a Windows program" }
  $optional = $pe + 24
  if ((& $u16 $optional) -ne 0x20B) { throw "$Path is not a 64-bit program" }
  $sections = $optional + (& $u16 ($pe + 20))
  $sectionCount = & $u16 ($pe + 6)
  $directories = & $u32 ($optional + 108)
  $offsetOf = {
    param([long]$Rva)
    for ($i = 0; $i -lt $sectionCount; $i++) {
      $s = $sections + 40 * $i
      $start = & $u32 ($s + 12)
      $rawSize = & $u32 ($s + 16)
      if ($Rva -ge $start -and $Rva -lt $start + $rawSize) { return [int]($Rva - $start + (& $u32 ($s + 20))) }
    }
    throw "$Path has an import table outside its sections"
  }
  $names = @()
  # Data directory 1: imports (20 bytes each, the name at +12). 13: delay-loaded imports (32 bytes each, the name at +4).
  foreach ($table in @(@(1, 20, 12), @(13, 32, 4))) {
    if ($directories -le $table[0]) { continue }
    $rva = & $u32 ($optional + 112 + 8 * $table[0])
    if ($rva -eq 0) { continue }
    for ($entry = & $offsetOf $rva; ; $entry += $table[1]) {
      $nameRva = & $u32 ($entry + $table[2])
      if ($nameRva -eq 0) { break }
      $at = & $offsetOf $nameRva
      $end = [Array]::IndexOf($b, [byte]0, $at)
      $names += [Text.Encoding]::ASCII.GetString($b, $at, $end - $at).ToLowerInvariant()
    }
  }
  if ($names.Count -eq 0) { throw "$Path has no import table to read" }
  return @($names | Sort-Object -Unique)
}

function Get-VcRuntimeImports([string]$Path) {
  # A digit after the name: msvcrt.dll and msvcp_win.dll are Windows' own.
  return @(Get-PeImports $Path | Where-Object { $_ -match '^(vcruntime|msvcp|msvcr|concrt|vccorlib|vcomp|mfc|atl)\d|^ucrtbased\.' })
}
