<#
.SYNOPSIS
  Mechanical safety checks around running a new Meetily build on Windows.
  Prints a short summary block meant to be pasted into a report as-is.

.DESCRIPTION
  -Mode Before  (run before building/launching a new build)
     1. Stops Meetily.
     2. Backs up the data folder's database (+ -wal/-shm) and JSON settings,
        with SHA-256 hashes (SHA256SUMS.txt), into -BackupRoot. By default that is beside the
        folder the data folder links to, so a data folder moved to another
        drive keeps its backups on that drive. For a regular data folder it
        is %USERPROFILE%\meetily-backups.
     3. Reads integrity and applied migration versions from the BACKUP copy.
     4. Compares them with the migrations of -Branch on origin.
     5. Records git branch/status/stash and saves a patch copy of local changes.
     Verdict PASS: safe to build -Branch. Verdict STOP: do not build; report.

  -Mode After   (run after the first launch, with Meetily closed again)
     1. Reads the LIVE database read-only: integrity + migration versions.
     2. Summarizes the app log since -Since: counts of key lines and the last
        few error lines. Never prints transcript text: only lines matching
        known diagnostic patterns.

  -Mode Restore (go back to an older build, with Meetily closed)
     Puts the database from a Before backup (-Backup) back in place.
     MEETINGS ADDED AFTER THAT BACKUP WILL BE MISSING, as will any later edits.
     1. Refuses to run while Meetily or anything else has the database open.
     2. Checks a copy of the backup: SHA-256 hashes, integrity, migrations.
     3. Without -ConfirmRestore, stops here: verdict READY, nothing changed.
     4. Saves the current database to <-BackupRoot>\<time>-before-restore,
        which can itself be restored with this mode.
     5. Swaps the database files. If that fails, the current ones are put back.
     Only the database is replaced, not the JSON settings or recordings.
     Backups made before SHA256SUMS.txt existed need -BackupHash.

  Needs Python 3 (its built-in sqlite3 module) or sqlite3.exe on PATH.
  Exit code: 0 = PASS, 2 = STOP, 3 = READY (Restore without -ConfirmRestore),
  1 = the script itself failed.

.EXAMPLE
  pwsh -File scripts\windows\meetily-check.ps1 -Mode Before -Branch main
  pwsh -File scripts\windows\meetily-check.ps1 -Mode After -Since '2026-10-05 09:00'
  pwsh -File scripts\windows\meetily-check.ps1 -Mode Restore -Backup <folder printed by Before>
  pwsh -File scripts\windows\meetily-check.ps1 -Mode Restore -Backup <folder printed by Before> -ConfirmRestore
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Before', 'After', 'Restore')][string]$Mode,
    # Branch whose migrations the database must be compatible with (Before).
    [string]$Branch = 'main',
    [string]$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path,
    # Overrides for testing; defaults are the real app locations.
    [string]$DataDir = (Join-Path $env:APPDATA 'com.meetily.ai'),
    [string]$LogFile = (Join-Path $env:LOCALAPPDATA 'com.meetily.ai\logs\meetily.log'),
    # Empty means: decided below, from where -DataDir really lives.
    [string]$BackupRoot,
    # After: only consider log lines from this time on (default: last 24h).
    [datetime]$Since = (Get-Date).AddDays(-1),
    # Testing only: compare against this migrations folder instead of git.
    [string]$MigrationsDir,
    [switch]$NoStop,
    # Restore: the backup folder to put back, as printed by Before.
    [string]$Backup,
    # Restore: the hash(es) Before printed for the .sqlite file and, if listed,
    # its -wal file (not -shm), comma-separated. Only needed when the backup
    # folder has no SHA256SUMS.txt.
    [string]$BackupHash,
    # Restore: actually replace the database. Without it, only checks.
    [switch]$ConfirmRestore
)

$ErrorActionPreference = 'Stop'
$dataDirGiven = $PSBoundParameters.ContainsKey('DataDir')
if (-not $BackupRoot) {
    # A data folder that links to another drive (a junction onto D:, say) keeps
    # its backups beside the folder it links to, not on the system drive.
    $dataLink = Get-Item -LiteralPath $DataDir -Force -ErrorAction SilentlyContinue
    $BackupRoot = if ($dataLink -and $dataLink.LinkType -and $dataLink.Target) {
        $target = (@($dataLink.Target)[0]).TrimEnd('\')
        if (-not [IO.Path]::IsPathRooted($target)) {
            $target = [IO.Path]::GetFullPath((Join-Path (Split-Path -Parent $DataDir) $target))
        }
        $parent = Split-Path -Parent $target
        Join-Path $(if ($parent) { $parent } else { $target }) 'meetily-backups'
    } else {
        Join-Path $env:USERPROFILE 'meetily-backups'
    }
}
$lines = [System.Collections.Generic.List[string]]::new()
function Say([string]$text) { $lines.Add($text); Write-Host $text }
function Finish([string]$verdict, [string]$reason) {
    Say "VERDICT: $verdict$(if ($reason) { " - $reason" })"
    Say '--- end of meetily-check summary ---'
    exit $(switch ($verdict) { 'PASS' { 0 } 'READY' { 3 } default { 2 } })
}

$dbName = 'meeting_minutes.sqlite'
$hashFile = 'SHA256SUMS.txt'
# The files that hold data. The -shm file is only an index that SQLite rebuilds
# from the -wal, and even a read-only open rewrites it, so it is never hashed
# or restored. A stale one must still be moved away with the database it indexes.
$dbDataFiles = @($dbName, "$dbName-wal", "$dbName-journal")
$dbAllFiles = $dbDataFiles + "$dbName-shm"
$dbLast = @($dbAllFiles | Where-Object { $_ -ne $dbName }) + $dbName

function Get-Sha([string]$path) { (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash }

function Save-Hashes([string]$folder) {
    # Records the hashes of a fresh backup, before anything opens it.
    Get-ChildItem -LiteralPath $folder -File |
        Where-Object { $_.Name -notin "$dbName-shm", $hashFile } |
        ForEach-Object { "$(Get-Sha $_.FullName)  $($_.Name)" } |
        Set-Content -LiteralPath (Join-Path $folder $hashFile) -Encoding utf8
}

function Test-BackupHashes([string]$folder, [string]$sums, [string]$typed) {
    # Returns what is wrong with the database files in $folder, or nothing.
    $actual = @{}
    foreach ($name in $dbDataFiles) {
        $path = Join-Path $folder $name
        if (Test-Path -LiteralPath $path) { $actual[$name] = Get-Sha $path }
    }
    # Reading a backup can leave an empty -wal behind; it holds no data.
    $holdsData = @($actual.Keys | Where-Object { (Get-Item -LiteralPath (Join-Path $folder $_) -Force).Length -gt 0 })
    if (Test-Path -LiteralPath $sums) {
        $expected = @{}
        foreach ($line in Get-Content -LiteralPath $sums) {
            if ($line -match '^([0-9A-Fa-f]{64})  (.+)$' -and $Matches[2] -in $dbDataFiles) { $expected[$Matches[2]] = $Matches[1] }
        }
        if (-not $expected[$dbName]) { return "$hashFile does not list $dbName" }
        foreach ($name in $expected.Keys) {
            if (-not $actual[$name]) { return "$name is missing from the backup" }
            if ($actual[$name] -ne $expected[$name]) { return "$name does not match its hash in $hashFile" }
        }
        foreach ($name in $holdsData) {
            if (-not $expected[$name]) { return "$name is not listed in $hashFile" }
        }
    } elseif (-not $typed) {
        return "the backup has no $hashFile; pass the hashes Before printed with -BackupHash"
    }
    if ($typed) {
        $prefixes = @($typed -split '[,\s]+' | Where-Object { $_ })
        foreach ($prefix in $prefixes) {
            if ($prefix -notmatch '^[0-9A-Fa-f]{16,64}$') { return "-BackupHash '$prefix' is not a hash of 16 or more characters" }
            if (-not @($actual.Values | Where-Object { $_ -like "$prefix*" })) { return "no database file in the backup matches -BackupHash $prefix" }
        }
        foreach ($name in $holdsData) {
            if (-not @($prefixes | Where-Object { $actual[$name] -like "$_*" })) { return "$name does not match -BackupHash" }
        }
    }
}

function Get-DataDirProblem {
    # Meetily can keep its data elsewhere, perhaps leaving an unused database in
    # the default folder. Returns what to pass instead, or nothing.
    if ($dataDirGiven) { return }
    $active = $env:MEETILY_DATA_DIR
    $pointer = Join-Path $DataDir 'storage.json'
    if (-not $active -and (Test-Path -LiteralPath $pointer)) {
        $active = (Get-Content -LiteralPath $pointer -Raw | ConvertFrom-Json).data_root
    }
    if ($active -and [IO.Path]::GetFullPath($active).TrimEnd('\', '/') -ne [IO.Path]::GetFullPath($DataDir).TrimEnd('\', '/')) {
        return "Meetily keeps its data in $active; rerun with -DataDir $(Quote $active)"
    }
}

# A path as a PowerShell argument the user can paste.
function Quote([string]$path) { "'$($path.Replace("'", "''"))'" }

function Get-DbUseProblem {
    # Returns why the live database must not be replaced now, or nothing.
    if (Get-Process meetily -ErrorAction SilentlyContinue) { return 'Meetily is open; close it and rerun' }
    foreach ($name in $dbAllFiles) {
        $file = Get-Item -LiteralPath (Join-Path $DataDir $name) -Force -ErrorAction SilentlyContinue
        if (-not $file) { continue }
        if ($file.LinkType -eq 'SymbolicLink') { return "$name is a link to another file; ask the user" }
        try { [IO.File]::Open($file.FullName, 'Open', 'ReadWrite', 'None').Dispose() }
        catch { return "$name is in use by another program or not writable; close it and rerun" }
    }
}

function Read-Db([string]$path) {
    # Returns @{ integrity = 'ok'|...; rows = @(@{version; success}) }
    $py = Get-Command python -ErrorAction SilentlyContinue
    if (-not $py) { $py = Get-Command python3 -ErrorAction SilentlyContinue }
    if ($py) {
        $code = @'
import json, sqlite3, sys
from urllib.parse import quote
c = sqlite3.connect("file:" + quote(sys.argv[1]) + "?mode=ro", uri=True)
integrity = c.execute("PRAGMA integrity_check").fetchone()[0]
rows = [{"version": str(v), "success": int(s)} for v, s in c.execute("SELECT version, success FROM _sqlx_migrations ORDER BY version")]
print(json.dumps({"integrity": integrity, "rows": rows}))
'@
        # The code goes in on stdin ("python -"), so no helper file lands in %TEMP%.
        $json = $code | & $py.Source - $path
        if ($LASTEXITCODE -ne 0) { throw "python could not read $path" }
        return $json | ConvertFrom-Json
    }
    $sqlite = Get-Command sqlite3 -ErrorAction SilentlyContinue
    if ($sqlite) {
        $integrity = (& $sqlite.Source -readonly $path 'PRAGMA integrity_check;' | Select-Object -First 1)
        $rows = & $sqlite.Source -readonly -separator '|' $path 'SELECT version, success FROM _sqlx_migrations ORDER BY version;' |
            ForEach-Object { $v, $s = $_ -split '\|'; [pscustomobject]@{ version = $v; success = [int]$s } }
        if ($LASTEXITCODE -ne 0) { throw "sqlite3 could not read the migrations in $path" }
        return [pscustomobject]@{ integrity = $integrity; rows = @($rows) }
    }
    return $null
}

function Read-MeetingIds([string]$path) {
    # Returns @{ ids = @(...) }, or nothing when they cannot be read. Never titles.
    $py = Get-Command python -ErrorAction SilentlyContinue
    if (-not $py) { $py = Get-Command python3 -ErrorAction SilentlyContinue }
    $sqlite = Get-Command sqlite3 -ErrorAction SilentlyContinue
    if ($py) {
        $code = @'
import sqlite3, sys
from urllib.parse import quote
try:
    c = sqlite3.connect("file:" + quote(sys.argv[1]) + "?mode=ro", uri=True)
    for (i,) in c.execute("SELECT id FROM meetings"): print(i)
except sqlite3.Error:
    sys.exit(1)
'@
        $ids = @($code | & $py.Source - $path)
    } elseif ($sqlite) {
        $ids = @(& $sqlite.Source -readonly $path 'SELECT id FROM meetings;' 2>$null)
    } else { return $null }
    if ($LASTEXITCODE -ne 0) { return $null }
    return [pscustomobject]@{ ids = $ids }
}

function Restore-Backup {
    if (-not $Backup) {
        Say "Backups in ${BackupRoot}:"
        $found = @(Get-ChildItem -LiteralPath $BackupRoot -Directory -ErrorAction SilentlyContinue |
            Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName $dbName) } | Sort-Object Name)
        if ($found) { $found | ForEach-Object { Say "  $($_.FullName)" } } else { Say '  none' }
        Finish 'STOP' 'choose a backup folder and pass it with -Backup'
    }
    if (-not (Test-Path -LiteralPath (Join-Path $Backup $dbName))) { Finish 'STOP' "no $dbName in backup folder: $Backup" }
    Say "Backup: $Backup"
    $problem = Get-DbUseProblem
    if ($problem) { Finish 'STOP' $problem }

    # Work on a copy inside the data folder: the backup is never opened, what is
    # checked is what goes live, and the final moves stay on one drive.
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
    $work = Join-Path $DataDir "restore-$stamp"
    $old = Join-Path $work 'old'
    $undone = Join-Path $work 'undone'
    # A missing database is a reason to restore too, for example after a failed rollback.
    $hadDb = Test-Path -LiteralPath $db
    $keepWork = $false
    $held = [System.Collections.Generic.List[IO.FileStream]]::new()
    try { $held.Add([IO.FileStream]::new((Join-Path $DataDir 'restore.lock'), 'OpenOrCreate', 'ReadWrite', 'None', 1, [IO.FileOptions]::DeleteOnClose)) }
    catch { Finish 'STOP' 'another restore is running, or the data folder is not writable; nothing was changed' }
    try {
        New-Item -ItemType Directory -Path $work, $old, $undone | Out-Null
        foreach ($name in $dbDataFiles) {
            $source = Join-Path $Backup $name
            if (Test-Path -LiteralPath $source) { Copy-Item -LiteralPath $source -Destination $work }
        }
        $problem = Test-BackupHashes $work (Join-Path $Backup $hashFile) $BackupHash
        if ($problem) { Finish 'STOP' "$problem; nothing was changed" }
        Say 'Backup hashes: match'
        $restored = @{}
        foreach ($name in $dbDataFiles) {
            $path = Join-Path $work $name
            if (Test-Path -LiteralPath $path) { $restored[$name] = Get-Sha $path }
        }

        $staged = Join-Path $work $dbName
        $read = Read-Db $staged
        if (-not $read) { Finish 'STOP' 'neither Python nor sqlite3 is available; nothing was changed' }
        Say "Integrity (backup): $($read.integrity)"
        if ($read.integrity -ne 'ok') { Finish 'STOP' 'backup integrity check failed; nothing was changed' }
        if (-not @($read.rows)) { Finish 'STOP' 'the backup has no migrations, so it is not a Meetily database; nothing was changed' }
        if (@($read.rows | Where-Object { $_.success -ne 1 })) { Finish 'STOP' 'the backup has a migration recorded as failed; nothing was changed' }
        Say "Applied migrations (backup): $(@($read.rows).Count), newest $(@($read.rows)[-1].version)"

        # Read a copy: even a read-only open can add -wal and -shm files. The current
        # database may be the broken one, so failing to read it is no reason to stop.
        $peek = Join-Path $work 'current'
        New-Item -ItemType Directory -Path $peek | Out-Null
        foreach ($name in $dbDataFiles) {
            $path = Join-Path $DataDir $name
            if (Test-Path -LiteralPath $path) { Copy-Item -LiteralPath $path -Destination $peek }
        }
        $now = $null
        try { $now = Read-Db (Join-Path $peek $dbName) } catch { }
        Say "Applied migrations (current): $(if (-not $hadDb) { 'no current database' } elseif ($now) { "$(@($now.rows).Count), newest $(@($now.rows)[-1].version)" } else { 'could not be read' })"
        $kept = Read-MeetingIds $staged
        if (-not $kept) { Finish 'STOP' "the backup's meetings could not be read; nothing was changed" }
        $current = Read-MeetingIds (Join-Path $peek $dbName)
        Remove-Item -LiteralPath $peek -Recurse -Force
        $missing = if ($current) {
            $keptIds = [System.Collections.Generic.HashSet[string]]::new([string[]]@($kept.ids))
            "$(@($current.ids | Where-Object { -not $keptIds.Contains($_) }).Count) of $(@($current.ids).Count) current meeting(s)"
        } else { 'could not be counted' }
        Say 'WARNING: meetings added after this backup will be MISSING from the restored database,'
        Say '  and later changes to older meetings are undone.'
        Say "  Meetings that will be missing: $missing"
        if (-not $ConfirmRestore) { Finish 'READY' 'nothing was changed; add -ConfirmRestore to restore this backup' }

        $problem = Get-DbUseProblem
        if ($problem) { Finish 'STOP' "$problem; nothing was changed" }
        # Held until the swap or its rollback is over: others may read these files
        # and this script may move them, but no program can write to them.
        foreach ($name in $dbAllFiles) {
            $path = Join-Path $DataDir $name
            if (-not (Test-Path -LiteralPath $path)) { continue }
            try { $held.Add([IO.File]::Open($path, 'Open', 'Read', 'Read, Delete')) }
            catch { Finish 'STOP' "$name is in use by another program; nothing was changed" }
        }
        foreach ($name in $restored.Keys) { $held.Add([IO.File]::Open((Join-Path $work $name), 'Open', 'Read', 'Read, Delete')) }
        $saved = Join-Path $BackupRoot "$stamp-before-restore"
        New-Item -ItemType Directory -Path $saved | Out-Null
        try {
            foreach ($name in $dbAllFiles) {
                $path = Join-Path $DataDir $name
                if (-not (Test-Path -LiteralPath $path)) { continue }
                Copy-Item -LiteralPath $path -Destination $saved
                if ((Get-Sha $path) -ne (Get-Sha (Join-Path $saved $name))) { throw "the copy of $name does not match it" }
            }
            Save-Hashes $saved
        } catch {
            # An incomplete copy must not be offered as a backup later.
            $reason = $_.Exception.Message
            Remove-Item -LiteralPath $saved -Recurse -Force -ErrorAction SilentlyContinue
            throw "could not save the current database, nothing was changed: $reason"
        }
        Say $(if ($hadDb) { "Current database saved to: $saved" } else { "There was no current database to save; any leftover files are in: $saved" })

        try {
            foreach ($name in $dbAllFiles) {
                $path = Join-Path $DataDir $name
                if (Test-Path -LiteralPath $path) { Move-Item -LiteralPath $path -Destination $old }
            }
            # The database itself goes last, so it is never there without its -wal.
            foreach ($name in $dbLast | Where-Object { $restored[$_] }) { Move-Item -LiteralPath (Join-Path $work $name) -Destination $DataDir }
            foreach ($name in $restored.Keys) {
                if ((Get-Sha (Join-Path $DataDir $name)) -ne $restored[$name]) { throw "restored $name does not match the backup" }
            }
        } catch {
            $reason = $_.Exception.Message
            $failed = @()
            $keepWork = $true # Until everything is back, $old may hold the only originals here.
            # Only files whose original is safely in $old, or that had no original, are ours to remove.
            foreach ($name in $dbLast) {
                $path = Join-Path $DataDir $name
                $original = Join-Path $old $name
                $hasOriginal = Test-Path -LiteralPath $original
                try {
                    # Held files can be moved but not overwritten, so move the restored one away first.
                    if ((Test-Path -LiteralPath $path) -and ($hasOriginal -or -not (Test-Path -LiteralPath (Join-Path $saved $name)))) {
                        Move-Item -LiteralPath $path -Destination $undone
                    }
                    if ($hasOriginal) { Move-Item -LiteralPath $original -Destination $path }
                } catch { $failed += "${name}: $($_.Exception.Message)" }
            }
            if ($failed) {
                Say 'DO NOT START MEETILY: the data folder now holds a mix of old and restored files.'
                $failed | ForEach-Object { Say "  Could not put back $_" }
                Say "  The complete current database is in: $saved"
                throw "restore failed ($reason) and the current database could not be fully put back"
            }
            $keepWork = $false
            throw "restore failed and the current database was put back: $reason"
        }
        $saved = (Get-Item -LiteralPath $saved -Force).FullName
        if ($hadDb) {
            Say 'To undo this restore, run this script with:'
            Say "  -Mode Restore -Backup $(Quote $saved) -DataDir $(Quote $item.FullName) -BackupRoot $(Quote (Split-Path -Parent $saved)) -ConfirmRestore"
        }
        Finish 'PASS' "backup restored; start a build whose newest migration is $(@($read.rows)[-1].version) (a newer build upgrades the database again, an older one cannot open it)"
    }
    finally {
        foreach ($handle in $held) { $handle.Dispose() }
        if ($keepWork) { Say "Original database files are in: $old" }
        else { Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue }
    }
}

function Branch-Versions {
    if ($MigrationsDir) {
        return @(Get-ChildItem -LiteralPath $MigrationsDir -Filter '*.sql' | ForEach-Object { $_.Name.Split('_')[0] })
    }
    & git -C $RepoRoot fetch --quiet origin $Branch
    if ($LASTEXITCODE -ne 0) { throw "git fetch origin $Branch failed" }
    $files = & git -C $RepoRoot ls-tree --name-only "origin/$Branch" frontend/src-tauri/migrations/
    if ($LASTEXITCODE -ne 0) { throw "could not list migrations on origin/$Branch" }
    return @($files | ForEach-Object { (Split-Path $_ -Leaf).Split('_')[0] })
}

try {
    Say "--- meetily-check $Mode ($(Get-Date -Format 'yyyy-MM-dd HH:mm')) ---"

    # Restore never closes Meetily: it may be recording. It refuses instead.
    if ($Mode -ne 'Restore' -and -not $NoStop) {
        Get-Process meetily -ErrorAction SilentlyContinue | Stop-Process
        Start-Sleep -Seconds 2
        if (Get-Process meetily -ErrorAction SilentlyContinue) { Finish 'STOP' 'Meetily is still running; close it and rerun' }
    }

    $item = Get-Item -LiteralPath $DataDir -Force -ErrorAction SilentlyContinue
    if (-not $item) { Finish 'STOP' "data folder not found: $DataDir" }
    $target = if ($item.LinkType) { "$($item.LinkType) -> $($item.Target)" } else { 'regular folder' }
    Say "Data folder: $DataDir ($target)"
    if ($Mode -eq 'Restore') {
        $problem = Get-DataDirProblem
        if ($problem) { Finish 'STOP' $problem }
    }
    $db = Join-Path $DataDir $dbName
    if ($Mode -ne 'Restore' -and -not (Test-Path -LiteralPath $db)) { Finish 'STOP' 'meeting_minutes.sqlite not found (storage may be relocated; ask the user)' }

    if ($Mode -eq 'Restore') { Restore-Backup }

    if ($Mode -eq 'Before') {
        $backup = Join-Path $BackupRoot (Get-Date -Format 'yyyyMMdd-HHmmss')
        New-Item -ItemType Directory -Force -Path $backup | Out-Null
        Get-ChildItem -LiteralPath $DataDir -File |
            Where-Object { $_.Name -like 'meeting_minutes.sqlite*' -or $_.Extension -eq '.json' } |
            Copy-Item -Destination $backup
        Save-Hashes $backup
        Say "Backup: $backup"
        Get-ChildItem -LiteralPath $backup -File | Where-Object { $_.Name -ne $hashFile } | ForEach-Object {
            Say ("  {0}  {1} bytes  {2}" -f $_.Name, $_.Length, (Get-Sha $_.FullName).Substring(0, 16))
        }

        $read = Read-Db (Join-Path $backup 'meeting_minutes.sqlite')
        if (-not $read) { Finish 'STOP' 'neither Python nor sqlite3 is available; ask the user before installing anything' }
        Say "Integrity (backup): $($read.integrity)"
        $applied = @($read.rows | ForEach-Object { $_.version })
        Say "Applied migrations: $($applied.Count), newest $($applied | Select-Object -Last 1)"
        if ($read.integrity -ne 'ok') { Finish 'STOP' 'database integrity check failed' }
        $failedRows = @($read.rows | Where-Object { $_.success -ne 1 })
        if ($failedRows) { Finish 'STOP' "migration(s) recorded as failed: $(($failedRows | ForEach-Object version) -join ', ')" }

        if (-not $MigrationsDir) {
            Say "Git branch: $(& git -C $RepoRoot branch --show-current)"
            $dirty = @(& git -C $RepoRoot status --porcelain)
            $stashes = @(& git -C $RepoRoot stash list)
            Say "Git local changes: $($dirty.Count) path(s); stashes: $($stashes.Count)"
            if ($dirty.Count -gt 0) {
                & git -C $RepoRoot diff --binary | Set-Content -Path (Join-Path $backup 'local-changes.patch') -Encoding utf8
                & git -C $RepoRoot ls-files --others --exclude-standard | Set-Content -Path (Join-Path $backup 'untracked-files.txt') -Encoding utf8
                Say "  saved local-changes.patch and untracked-files.txt in the backup folder"
            }
        }

        $known = Branch-Versions
        $unknown = @($applied | Where-Object { $_ -notin $known })
        $pending = @($known | Where-Object { $_ -notin $applied })
        Say "Branch '$Branch' migrations: $($known.Count); new for this database: $(if ($pending) { $pending -join ', ' } else { 'none' })"
        if ($unknown) { Finish 'STOP' "database has migration(s) this branch does not know: $($unknown -join ', ')" }
        Finish 'PASS' "safe to build '$Branch'"
    }

    # Mode After
    $read = Read-Db $db
    if (-not $read) { Finish 'STOP' 'neither Python nor sqlite3 is available' }
    $applied = @($read.rows | ForEach-Object { $_.version })
    Say "Integrity (live): $($read.integrity)"
    Say "Applied migrations: $($applied.Count), newest $($applied | Select-Object -Last 1)"
    $failedRows = @($read.rows | Where-Object { $_.success -ne 1 })

    $patterns = [ordered]@{
        'Startup'                  = 'Starting application'
        'ONNX Runtime bundled ok'  = 'Initialized bundled ONNX Runtime'
        'ONNX Runtime failure'     = 'Failed to (initialize|resolve) bundled ONNX Runtime'
        'COM keeper ready'         = 'WASAPI COM keeper ready'
        'Whisper state created'    = 'Creating reusable Whisper inference state'
        'Transcriptions'           = 'Transcription #\d+ result'
        'Native exceptions caught' = 'meetily_whisper_native_exception|NativeException'
        'Panics'                   = 'panicked'
        'Errors'                   = '\bERROR\b'
    }
    $logLines = @()
    if (Test-Path -LiteralPath $LogFile) {
        $logLines = @(Get-Content -LiteralPath $LogFile | Where-Object {
            # env_logger lines start with [YYYY-MM-DDTHH:MM:SSZ ...]; keep undated continuation lines.
            if ($_ -match '^\[(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2})') { [datetime]$Matches[1] -ge $Since.ToUniversalTime() } else { $true }
        })
        Say "Log: $LogFile ($($logLines.Count) lines since $($Since.ToString('yyyy-MM-dd HH:mm')))"
        foreach ($key in $patterns.Keys) {
            Say ("  {0}: {1}" -f $key, @($logLines | Where-Object { $_ -match $patterns[$key] }).Count)
        }
        $problems = @($logLines | Where-Object { $_ -match "$($patterns['Native exceptions caught'])|$($patterns['Panics'])|$($patterns['ONNX Runtime failure'])|\bERROR\b" } | Select-Object -Last 5)
        if ($problems) {
            Say '  Last problem lines (truncated to 200 chars):'
            $problems | ForEach-Object { Say ('    ' + $(if ($_.Length -gt 200) { $_.Substring(0, 200) + '...' } else { $_ })) }
        }
    } else {
        Say "Log: not found at $LogFile"
    }

    if ($read.integrity -ne 'ok') { Finish 'STOP' 'database integrity check failed' }
    if ($failedRows) { Finish 'STOP' "migration(s) recorded as failed: $(($failedRows | ForEach-Object version) -join ', ')" }
    Finish 'PASS' 'database upgraded cleanly; see log counts above'
}
catch {
    Say "SCRIPT ERROR: $($_.Exception.Message)"
    Say '--- end of meetily-check summary ---'
    exit 1
}
