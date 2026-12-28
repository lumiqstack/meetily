<#
.SYNOPSIS
  The actions for this round. rebuild.ps1 runs this right after it has updated
  the source from GitHub and Meetily is closed, before anything is built.

.DESCRIPTION
  Edit this file to have the laptop do something on the next rebuild; it arrives
  with the update. Everything it prints is added to the rebuild report. If it
  fails, the rebuild still goes on.

  This file is public: no personal paths, names or meeting titles. Only read
  the user's data here, never change it.

  Now: reports what the version being replaced logged since it was built, as
  the log is only read from the newest build on once a new one is in place.
#>
param([Parameter(Mandatory)][string]$RepoRoot)

$ErrorActionPreference = 'Stop'
$root = Join-Path $env:APPDATA 'com.meetily.ai'
$storage = Join-Path $root 'storage.json'
if (Test-Path -LiteralPath $storage) {
    $moved = (Get-Content -LiteralPath $storage -Raw | ConvertFrom-Json).data_root
    if ($moved) { $root = $moved }
}
$exe = Join-Path $RepoRoot 'target/release/meetily.exe'
if (-not (Test-Path -LiteralPath $exe)) { 'No earlier version, so no log to read.'; exit 0 }
$since = (Get-Item -LiteralPath $exe).LastWriteTimeUtc.ToString('yyyy-MM-ddTHH:mm:ssZ')

$lines = @(foreach ($name in 'meetily.log.old', 'meetily.log') {
    $log = Join-Path $root "logs/$name"
    if (Test-Path -LiteralPath $log) {
        Get-Content -LiteralPath $log | Where-Object {
            $_ -match '^\[(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ)' -and [string]::CompareOrdinal($Matches[1], $since) -ge 0
        }
    }
})
$errors = @($lines | Where-Object { $_ -match ' ERROR |PANIC' })
$recaps = @($lines | Where-Object { $_ -match 'teams_recap|audio::sharepoint|\[recap-sync\]' })
"Log since ${since}: $($lines.Count) lines, $($errors.Count) errors"
"#### Last 20 errors"
$errors | Select-Object -Last 20
"#### Teams recap lines ($($recaps.Count), last 500)"
$recaps | Select-Object -Last 500
exit 0
