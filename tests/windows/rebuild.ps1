<#
.SYNOPSIS
  Tests scripts/windows/rebuild.ps1 against a stand-in repository in a temporary
  folder, with stand-ins for the build and the database check. Never touches the
  real Meetily data, checkout or executable.

.EXAMPLE
  pwsh -File tests\windows\rebuild.ps1
#>
$ErrorActionPreference = 'Stop'
$source = Join-Path $PSScriptRoot '../../scripts/windows'
$root = Join-Path ([IO.Path]::GetTempPath()) "meetily rebuild test $PID"
$origin = Join-Path $root 'origin.git'
$dev = Join-Path $root 'dev'
$laptop = Join-Path $root 'laptop'
$exe = Join-Path $laptop 'target/release/meetily.exe'
$report = Join-Path $root 'vault/results.md'
$keep = Join-Path $root 'meetily-builds'
New-Item -ItemType Directory -Path $root | Out-Null

function Assert([bool]$ok, [string]$what) { if (-not $ok) { throw "FAILED: $what" }; Write-Host "OK: $what" }
function Run-Git { & git -c user.name=test -c user.email=test@example.com -c commit.gpgsign=false @args 2>&1 | Out-Null; if ($LASTEXITCODE -ne 0) { throw "git $args failed" } }
function Publish([string]$message) {
    Run-Git -C $dev add -A
    Run-Git -C $dev commit -m $message
    Run-Git -C $dev push origin main
}
# Runs the laptop's rebuild and returns the exit code and what it added to the report.
function Rebuild([string[]]$more) {
    Remove-Item -LiteralPath $report -ErrorAction SilentlyContinue
    & pwsh -NoProfile -File (Join-Path $laptop 'scripts/windows/rebuild.ps1') -ReportPath $report @more | Out-Host
    return [pscustomobject]@{ Exit = $LASTEXITCODE; Report = Get-Content -LiteralPath $report -Raw }
}
function Exe { (Get-Content -LiteralPath $exe -Raw).Trim() }

try {
    Run-Git init --bare -b main $origin
    Run-Git clone $origin $dev
    Run-Git -C $dev switch -C main
    $scripts = Join-Path $dev 'scripts/windows'
    New-Item -ItemType Directory -Path $scripts | Out-Null
    Copy-Item (Join-Path $source 'rebuild.ps1') $scripts
    Set-Content (Join-Path $dev '.gitignore') 'target/'
    Set-Content (Join-Path $dev 'app.txt') 'one'
    Set-Content (Join-Path $scripts 'meetily-check.ps1') @'
param($Mode, $Branch, [switch]$NoStop)
if (-not $NoStop) { exit 9 }
if ($env:TEST_CHECK) { 'VERDICT: STOP - test'; exit 2 }
'VERDICT: PASS'
'@
    Set-Content (Join-Path $scripts 'build-vulkan.ps1') @'
param([switch]$SkipGitSync, $ReportPath, $CMakeBin)
$root = Join-Path $PSScriptRoot '../..'
$out = Join-Path $root 'target/release'
New-Item -ItemType Directory -Force $out | Out-Null
if ($env:TEST_BUILD -eq 'early') { exit 1 }
if ($env:TEST_BUILD -eq 'broken') { Set-Content (Join-Path $out 'meetily.exe') 'broken'; exit 1 }
Copy-Item (Join-Path $root 'app.txt') (Join-Path $out 'meetily.exe')
Set-Content $ReportPath 'stand-in build report'
'@
    Publish 'one'
    Run-Git clone $origin $laptop

    $r = Rebuild
    Assert ($r.Exit -eq 0 -and (Exe) -eq 'one' -and $r.Report -match 'DONE') 'first build'
    Assert ($r.Report -match 'VERDICT: PASS' -and $r.Report -match 'stand-in build report') 'the report has the check and the build'

    $r = Rebuild
    Assert ($r.Exit -eq 0 -and $r.Report -match 'ALREADY UP TO DATE') 'nothing new, nothing built'

    # The new version brings its own actions and a changed rebuild script.
    $old = (& git -C $laptop rev-parse --short=7 HEAD)
    Set-Content (Join-Path $dev 'app.txt') 'two'
    Set-Content (Join-Path $scripts 'after-update.ps1') "param(`$RepoRoot) 'round action ran'; exit 1"
    (Get-Content (Join-Path $scripts 'rebuild.ps1') -Raw).Replace("'DONE. The", "'DONE (new script). The") | Set-Content (Join-Path $scripts 'rebuild.ps1')
    Publish 'two'
    $r = Rebuild
    Assert ($r.Exit -eq 0 -and (Exe) -eq 'two') 'an update is built, even if a round action fails'
    Assert ($r.Report -match 'round action ran') 'actions that came with the update run'
    Assert ($r.Report -match 'DONE \(new script\)') 'the updated script takes over in the same run'
    Assert (@(Get-ChildItem $keep -Filter "*-$old.exe").Count -eq 1) 'the previous version is kept, named after its commit'

    Set-Content (Join-Path $dev 'app.txt') 'three'
    Publish 'three'
    $env:TEST_CHECK = '1'
    $r = Rebuild
    Assert ($r.Exit -eq 1 -and (Exe) -eq 'two' -and $r.Report -match 'database check did not pass') 'a failed database check stops the build'
    $env:TEST_CHECK = ''
    $env:TEST_BUILD = 'early'
    $r = Rebuild
    Assert ($r.Exit -eq 1 -and (Exe) -eq 'two' -and $r.Report -match 'is unchanged') 'a build that fails early changes nothing'
    $env:TEST_BUILD = 'broken'
    $r = Rebuild
    Assert ($r.Exit -eq 1 -and (Exe) -eq 'two' -and $r.Report -match 'was put back') 'a build that fails late puts the previous version back'
    $env:TEST_BUILD = ''

    Set-Content (Join-Path $laptop 'app.txt') 'mine'
    $r = Rebuild
    Assert ($r.Exit -eq 1 -and $r.Report -match 'local changes' -and (Get-Content (Join-Path $laptop 'app.txt')) -eq 'mine') 'local changes are left alone'
    Run-Git -C $laptop commit -am 'mine'
    $mine = (& git -C $laptop rev-parse HEAD)
    $r = Rebuild
    Assert ($r.Exit -eq 1 -and $r.Report -match 'not on main' -and (& git -C $laptop rev-parse HEAD) -eq $mine) 'local commits are left alone'
    Write-Host 'All rebuild tests passed.'
}
finally {
    $env:TEST_CHECK = ''
    $env:TEST_BUILD = ''
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}
