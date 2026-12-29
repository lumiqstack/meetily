<#
.SYNOPSIS
  Update this checkout to the latest main and rebuild Meetily, in one command.
  Normally started with Rebuild-Meetily.cmd in the repository root.

.DESCRIPTION
    1. Fetches main and switches to it, on the local branch laptop/build. Stops
       if there are local changes or commits that are not on main.
    2. Starts itself again from the updated source, so a change to this script
       or to after-update.ps1 counts from the same run.
    3. Waits until Meetily is closed. It never closes Meetily itself.
    4. Runs after-update.ps1, if there is one: the actions for this round.
    5. Backs up the database and checks that the new build can open it
       (meetily-check.ps1). If it can't, nothing is built.
    6. Keeps a copy of the current executable, then builds (build-vulkan.ps1).
       If the build fails, the current executable is put back if it changed.

  Results are added to the end of -ReportPath. Meetily is not started.
  Exit code: 0 = built, or already up to date; 1 = not built.

.EXAMPLE
  pwsh -File scripts\windows\rebuild.ps1
#>
[CmdletBinding()]
param(
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path,
    # Results are added to this file. Empty means target\rebuild-report.md.
    [string]$ReportPath = $env:MEETILY_REBUILD_REPORT,
    # Folder for copies of earlier executables. Empty means meetily-builds, beside the checkout.
    [string]$KeepDir,
    # Optional folder containing cmake.exe.
    [string]$CMakeBin = $env:MEETILY_CMAKE_BIN,
    # How long to wait for Meetily to be closed.
    [int]$WaitMinutes = 15,
    # Build even if the current executable already is the latest main.
    [switch]$Force,
    # Used by the script itself: the source is already up to date.
    [switch]$Updated
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false

$branch = 'laptop/build'
$target = Join-Path $RepoRoot 'target'
$exe = Join-Path $target 'release/meetily.exe'
# Which commit the executable was built from, with its hash to notice a swapped file.
$record = Join-Path $target 'release/meetily.build.json'
if (-not $ReportPath) { $ReportPath = Join-Path $target 'rebuild-report.md' }
if (-not $KeepDir) { $KeepDir = Join-Path (Split-Path -Parent $RepoRoot) 'meetily-builds' }

function Write-Report([string]$Text) { Add-Content -LiteralPath $ReportPath -Value $Text -Encoding utf8 }
function Say([string]$Text) {
    Write-Host "`n$Text" -ForegroundColor Yellow
    Write-Report $Text
}
# Not named Git: PowerShell ignores case, so it would call itself.
function Invoke-Git {
    $output = & git -C $RepoRoot @args
    if ($LASTEXITCODE -ne 0) { throw "git $($args -join ' ') failed (exit $LASTEXITCODE)." }
    return $output
}
function Test-OnMain([string]$Ref) {
    & git -C $RepoRoot merge-base --is-ancestor $Ref origin/main
    return $LASTEXITCODE -eq 0
}
function Test-Running { [bool](Get-Process -Name meetily -ErrorAction SilentlyContinue) }
function Get-ExeHash { if (Test-Path -LiteralPath $exe) { (Get-FileHash -LiteralPath $exe).Hash } }
# Runs another script, showing its output and adding it to the report.
function Invoke-Script([string]$Name, [string[]]$Arguments) {
    & pwsh -File (Join-Path $PSScriptRoot $Name) @Arguments 2>&1 | ForEach-Object { Write-Host $_; Write-Report "$_" }
}

function Update-Source {
    Say '1 of 3: getting the latest version from GitHub.'
    $changes = @(Invoke-Git status --porcelain --untracked-files=no)
    if ($changes.Count) { throw "the source folder has local changes: $($changes -join ', ')" }
    Invoke-Git fetch origin main | Out-Null
    & git -C $RepoRoot show-ref --verify --quiet "refs/heads/$branch"
    $refs = if ($LASTEXITCODE -eq 0) { 'HEAD', $branch } else { , 'HEAD' }
    foreach ($ref in $refs) {
        if (-not (Test-OnMain $ref)) { throw "$ref has commits that are not on main, and updating would leave them behind." }
    }
    Invoke-Git switch -C $branch origin/main | Out-Null
}

function Wait-ForMeetily {
    if (-not (Test-Running)) { return }
    Say 'Meetily is still running. Right-click its icon near the clock and choose Quit. If it is recording, let that finish first. This goes on by itself once Meetily is closed.'
    $until = (Get-Date).AddMinutes($WaitMinutes)
    while (Test-Running) {
        if ((Get-Date) -ge $until) { throw "Meetily was still running after $WaitMinutes minutes. Quit it and run this again." }
        Start-Sleep -Seconds 2
    }
}

# Keeps Windows from going to sleep until this process ends. The screen can still turn off.
function Disable-Sleep {
    if (-not $IsWindows) { return }
    try {
        $power = Add-Type -PassThru -Namespace Meetily -Name Power -MemberDefinition '[DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint flags);'
        $power::SetThreadExecutionState([uint32]2147483649) | Out-Null   # ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    }
    catch { Say "Could not turn off sleep, so keep the laptop awake yourself. ($($_.Exception.Message))" }
}

New-Item -ItemType Directory -Force -Path $target, (Split-Path -Parent $ReportPath) | Out-Null
$building = $false
$kept = $null
$before = $null

try {
    if (-not $Updated) {
        Write-Report "`n## Rebuild $(Get-Date -Format o)"
        Update-Source
        $again = @('-File', (Join-Path $RepoRoot 'scripts/windows/rebuild.ps1'), '-RepoRoot', $RepoRoot, '-ReportPath', $ReportPath,
            '-KeepDir', $KeepDir, '-WaitMinutes', $WaitMinutes, '-Updated')
        if ($CMakeBin) { $again += '-CMakeBin', $CMakeBin }
        if ($Force) { $again += '-Force' }
        & pwsh @again
        exit $LASTEXITCODE
    }

    $commit = Invoke-Git rev-parse HEAD
    Write-Report "Source: $(Invoke-Git log -1 '--format=%h %s')"
    $before = Get-ExeHash
    $built = if ($before -and (Test-Path -LiteralPath $record)) { Get-Content -LiteralPath $record -Raw | ConvertFrom-Json }
    if ($built -and $built.sha256 -ne $before) { $built = $null }
    Write-Report "Current executable: $(if ($built) { $built.commit } elseif ($before) { 'commit not recorded' } else { 'none' })"
    if ($built -and $built.commit -eq $commit -and -not $Force) {
        Say 'ALREADY UP TO DATE. There is nothing new to build.'
        exit 0
    }

    Wait-ForMeetily
    Disable-Sleep

    if (Test-Path -LiteralPath (Join-Path $PSScriptRoot 'after-update.ps1')) {
        Write-Report "`n### Actions for this round"
        Invoke-Script 'after-update.ps1' @('-RepoRoot', $RepoRoot)
        if ($LASTEXITCODE -ne 0) { Say "The actions for this round failed (exit $LASTEXITCODE). The rebuild goes on." }
    }

    Say '2 of 3: backing up and checking the database.'
    # -NoStop: Meetily may have been opened again, and may be recording.
    Wait-ForMeetily
    Invoke-Script 'meetily-check.ps1' @('-Mode', 'Before', '-Branch', 'main', '-NoStop')
    if ($LASTEXITCODE -ne 0) { throw "the database check did not pass (exit $LASTEXITCODE)." }

    if ($before) {
        $label = if ($built) { $built.commit.Substring(0, 7) } else { 'unrecorded' }
        New-Item -ItemType Directory -Force -Path $KeepDir | Out-Null
        $copy = Join-Path $KeepDir "meetily-$((Get-Item -LiteralPath $exe).LastWriteTime.ToString('yyyyMMdd-HHmmss'))-$label.exe"
        Copy-Item -LiteralPath $exe -Destination $copy -Force
        $kept = $copy
    }

    Say '3 of 3: building. This takes about 25 minutes. Leave the laptop open and plugged in.'
    $building = $true
    $buildReport = Join-Path $target 'build-report.md'
    $buildArgs = @('-SkipGitSync', '-ReportPath', $buildReport)
    if ($CMakeBin) { $buildArgs += '-CMakeBin', $CMakeBin }
    Remove-Item -LiteralPath $buildReport -Force -ErrorAction SilentlyContinue
    & pwsh -File (Join-Path $PSScriptRoot 'build-vulkan.ps1') @buildArgs
    $buildExit = $LASTEXITCODE
    if (Test-Path -LiteralPath $buildReport) { Get-Content -LiteralPath $buildReport | ForEach-Object { Write-Report $_ } }
    if ($buildExit -ne 0) {
        Write-Report "`n### Build log, last 80 lines"
        Get-Content -LiteralPath (Join-Path $target 'build-vulkan.log') -Tail 80 -ErrorAction SilentlyContinue | ForEach-Object { Write-Report $_ }
        throw "the build failed (exit $buildExit)."
    }

    @{ commit = $commit; sha256 = Get-ExeHash } | ConvertTo-Json | Set-Content -LiteralPath $record -Encoding utf8
    if ($kept) { Write-Report "Previous executable kept at: $kept" }
    Say 'DONE. The new version is ready. Start Meetily with Start-Meetily-Vulkan.cmd.'
    exit 0
}
catch {
    $reason = $_.Exception.Message
    $state = 'Your current Meetily is unchanged, and you can start it as usual.'
    if ($building -and (Get-ExeHash) -ne $before) {
        $state = "Don't start Meetily yet."
        if ($kept) {
            try {
                Copy-Item -LiteralPath $kept -Destination $exe -Force
                $state = 'Your previous Meetily was put back, and you can start it as usual.'
            }
            catch { $state = "Don't start Meetily yet: the previous version could not be put back. It is at $kept." }
        }
    }
    Say "NOTHING NEW WAS BUILT: $reason`n$state"
    exit 1
}
finally { Write-Host "`nResults: $ReportPath" }
