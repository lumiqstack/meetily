<#
.SYNOPSIS
  Tests meetily-check.ps1 -Mode Restore against synthetic databases in a
  temporary folder. Never touches the real Meetily data folder. Needs Python 3.

.EXAMPLE
  pwsh -File tests\windows\meetily-check-restore.ps1
#>
$ErrorActionPreference = 'Stop'
$script = Join-Path $PSScriptRoot '../../scripts/windows/meetily-check.ps1'
$python = (Get-Command python, python3 -ErrorAction SilentlyContinue | Select-Object -First 1).Source
$root = Join-Path ([IO.Path]::GetTempPath()) "meetily-restore-test '#$PID"
New-Item -ItemType Directory -Path $root | Out-Null
$dbName = 'meeting_minutes.sqlite'
$migrations = Join-Path $root 'migrations'
New-Item -ItemType Directory -Path $migrations | Out-Null
'1_first.sql', '2_second.sql' | ForEach-Object { Set-Content -Path (Join-Path $migrations $_) -Value '' }

# Runs SQL in WAL mode and exits without closing the connection, so the last
# commits stay in the -wal file, as when Meetily is stopped.
$dbTool = Join-Path $root 'db.py'
Set-Content -Path $dbTool -Value @'
import os, sqlite3, sys
c = sqlite3.connect(sys.argv[1])
c.execute("PRAGMA journal_mode=WAL")
c.execute("PRAGMA wal_autocheckpoint=0")
for sql in sys.argv[2:]:
    c.execute(sql)
    c.commit()
os._exit(0)
'@
$readTool = Join-Path $root 'read.py'
Set-Content -Path $readTool -Value @'
import sqlite3, sys
c = sqlite3.connect(sys.argv[1])
ids = ",".join(r[0] for r in c.execute("SELECT id FROM meetings ORDER BY id"))
top = c.execute("SELECT MAX(version) FROM _sqlx_migrations").fetchone()[0]
print(f"{ids}|{top}|{c.execute('PRAGMA integrity_check').fetchone()[0]}")
'@

function Invoke-Sql([string]$dir, [string[]]$sql) {
    & $python $dbTool (Join-Path $dir $dbName) @sql
    if ($LASTEXITCODE -ne 0) { throw 'could not write the test database' }
}
function Assert([bool]$ok, [string]$what) { if (-not $ok) { throw "FAILED: $what" } }
function Assert-Content([string]$dir, [string]$expected, [string]$what) {
    # Reads a copy: opening the original would fold its -wal into the database.
    $copy = Join-Path $root "read-$([guid]::NewGuid())"
    New-Item -ItemType Directory -Path $copy | Out-Null
    Get-ChildItem -LiteralPath $dir -Filter "$dbName*" -File | Copy-Item -Destination $copy
    $actual = & $python $readTool (Join-Path $copy $dbName)
    Assert ($actual -eq $expected) "${what}: expected $expected, got $actual"
}
function Get-State([string]$dir) {
    # -shm is an index SQLite may rewrite on any read; everything else must hold still.
    (Get-ChildItem -LiteralPath $dir -Recurse -Force | Where-Object { $_.Name -ne "$dbName-shm" } | Sort-Object FullName |
        ForEach-Object { if ($_.PSIsContainer) { $_.FullName } else { "$($_.FullName) $((Get-FileHash -LiteralPath $_.FullName).Hash)" } }) -join "`n"
}
function Invoke-Check([int]$expected, [string]$pattern, [string[]]$arguments) {
    $global:LASTEXITCODE = 0
    $script:output = (& pwsh -NoProfile -File $script @arguments *>&1 | Out-String)
    Assert ($LASTEXITCODE -eq $expected) "expected exit $expected, got ${LASTEXITCODE}:`n$output"
    Assert ($output -match $pattern) "expected '$pattern' in:`n$output"
}

# A data folder backed up at migration 2 with meetings a and b (b only in the
# -wal), then upgraded to migration 3 with a meeting c.
function New-Case([string]$name, [switch]$Linked) {
    $case = Join-Path $root $name
    $real = Join-Path $case 'data'
    New-Item -ItemType Directory -Path $real | Out-Null
    Set-Content -Path (Join-Path $real 'settings.json') -Value '{"v":"old"}'
    $data = $real
    if ($Linked) {
        $data = Join-Path $root "$name-link"
        New-Item -ItemType $(if ($IsWindows) { 'Junction' } else { 'SymbolicLink' }) -Path $data -Target $real | Out-Null
    }
    & $python -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.executescript('''CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY, success BOOLEAN); INSERT INTO _sqlx_migrations VALUES (1,1),(2,1); CREATE TABLE meetings (id TEXT PRIMARY KEY); INSERT INTO meetings VALUES ('a');''')" (Join-Path $real $dbName)
    Assert ($LASTEXITCODE -eq 0) 'create test database'
    Invoke-Sql $real "INSERT INTO meetings VALUES ('b')"
    Assert ((Get-Item (Join-Path $real "$dbName-wal")).Length -gt 0) 'the test backup has data in its -wal'

    $common = @('-DataDir', $data, '-LogFile', (Join-Path $case 'none.log'))
    if (-not $Linked) { $common += '-BackupRoot', (Join-Path $case 'meetily-backups') }
    Invoke-Check 0 'VERDICT: PASS' (@('-Mode', 'Before', '-NoStop', '-MigrationsDir', $migrations) + $common)
    $backup = (Get-ChildItem -LiteralPath (Join-Path $case 'meetily-backups') -Directory).FullName
    Invoke-Sql $real "INSERT INTO _sqlx_migrations VALUES (3,1)", "INSERT INTO meetings VALUES ('c')"
    Set-Content -Path (Join-Path $real 'settings.json') -Value '{"v":"new"}'
    [pscustomobject]@{
        real = $real; data = $data; backup = $backup; roots = Join-Path $case 'meetily-backups'
        printed = @([regex]::Matches($output, 'sqlite(-wal)?  \d+ bytes  ([0-9A-F]{16})') | ForEach-Object { $_.Groups[2].Value }) -join ','
        restore = @('-Mode', 'Restore') + $common; full = @('-Mode', 'Restore', '-Backup', $backup) + $common
    }
}
# A refusal must leave the data folder and the backups exactly as they were.
function Assert-Refused($case, [int]$exit, [string]$pattern, [string[]]$arguments, [string]$what) {
    $before = (Get-State $case.real) + (Get-State $case.roots)
    Invoke-Check $exit $pattern $arguments
    Assert ((Get-State $case.real) + (Get-State $case.roots) -eq $before) "${what}: files changed"
    Write-Host "OK: $what"
}

try {
    $c = New-Case 'plain'
    Assert-Refused $c 2 ([regex]::Escape($c.backup)) $c.restore 'without -Backup, lists the backups'
    Assert-Refused $c 2 'no meeting_minutes.sqlite in backup' ($c.restore + '-Backup', $root) 'folder without a database is refused'
    Assert-Refused $c 3 '(?s)MISSING.*1 of 3 current meeting.*VERDICT: READY' $c.full 'without -ConfirmRestore, only reports'
    Assert-Content $c.real 'a,b,c|3|ok' 'before restore'

    Invoke-Check 0 '(?s)MISSING.*VERDICT: PASS' ($c.full + '-ConfirmRestore')
    Assert-Content $c.real 'a,b|2|ok' 'restored database, including its -wal'
    Assert (-not (Test-Path (Join-Path $c.real "$dbName-shm"))) 'stale -shm is gone'
    Assert ((Get-Content (Join-Path $c.real 'settings.json')) -match 'new') 'settings are left alone'
    Assert (-not (Get-ChildItem -LiteralPath $c.real -Directory)) 'no work folder is left behind'
    $saved = (Get-ChildItem -LiteralPath $c.roots -Directory -Filter '*-before-restore').FullName
    Assert-Content $saved 'a,b,c|3|ok' 'copy of the replaced database'
    Write-Host 'OK: restore'

    # Run exactly what was printed.
    Assert ($output -match '(?m)^  (-Mode Restore -Backup .*)$') 'the undo command is printed'
    $undo = @([regex]::Matches($Matches[1].Trim(), "'((?:[^']|'')*)'|\S+") | ForEach-Object { if ($_.Value[0] -eq "'") { $_.Groups[1].Value.Replace("''", "'") } else { $_.Value } })
    Invoke-Check 0 'newest migration is 3 ' $undo
    Assert-Content $c.real 'a,b,c|3|ok' 'restore undone'
    Write-Host 'OK: a restore can be undone'

    # The backup was checkpointed, so it has no -wal: the current one must go.
    $c = New-Case 'no-wal'
    & $python -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute('PRAGMA wal_checkpoint(TRUNCATE)'); c.execute('PRAGMA journal_mode=DELETE')" (Join-Path $c.backup $dbName)
    Assert (-not (Test-Path (Join-Path $c.backup "$dbName-wal"))) 'test backup has no -wal'
    $hash = (Get-FileHash (Join-Path $c.backup $dbName)).Hash
    Set-Content -Path (Join-Path $c.backup 'SHA256SUMS.txt') -Value "$hash  $dbName"
    Invoke-Check 0 'VERDICT: PASS' ($c.full + '-ConfirmRestore')
    Assert (-not (Test-Path (Join-Path $c.real "$dbName-wal"))) 'stale -wal is gone'
    Assert-Content $c.real 'a,b|2|ok' 'restored without a -wal'
    Write-Host 'OK: backup without a -wal'

    $c = New-Case 'linked' -Linked
    Invoke-Check 0 'VERDICT: PASS' ($c.full + '-ConfirmRestore')
    Assert ([bool](Get-Item -LiteralPath $c.data -Force).LinkType) 'the data folder is still a link'
    Assert-Content $c.real 'a,b|2|ok' 'restored behind the link'
    Assert ([bool](Get-ChildItem -LiteralPath $c.roots -Directory -Filter '*-before-restore')) 'copy kept beside the link target'
    Write-Host 'OK: linked data folder'

    $c = New-Case 'old-backup'
    Remove-Item -LiteralPath (Join-Path $c.backup 'SHA256SUMS.txt')
    Assert-Refused $c 2 'has no SHA256SUMS.txt' ($c.full + '-ConfirmRestore') 'backup without recorded hashes is refused'
    Assert-Refused $c 2 'no database file in the backup matches' ($c.full + '-ConfirmRestore', '-BackupHash', ('0' * 16)) 'wrong -BackupHash is refused'
    Assert-Refused $c 2 '-wal does not match -BackupHash' ($c.full + '-ConfirmRestore', '-BackupHash', $c.printed.Split(',')[0]) '-BackupHash without the -wal hash is refused'
    Invoke-Check 0 'VERDICT: PASS' ($c.full + '-ConfirmRestore', '-BackupHash', $c.printed)
    Assert-Content $c.real 'a,b|2|ok' 'restored with typed hashes'
    Write-Host 'OK: backup without recorded hashes restores with -BackupHash'

    $c = New-Case 'damaged'
    $wal = Join-Path $c.backup "$dbName-wal"
    Move-Item -LiteralPath $wal -Destination "$root/wal"
    Assert-Refused $c 2 '-wal is missing from the backup' ($c.full + '-ConfirmRestore') 'backup missing its -wal is refused'
    Move-Item -LiteralPath "$root/wal" -Destination $wal
    $bytes = [IO.File]::ReadAllBytes($wal); $bytes[-1] = $bytes[-1] -bxor 1; [IO.File]::WriteAllBytes($wal, $bytes)
    Assert-Refused $c 2 '-wal does not match its hash' ($c.full + '-ConfirmRestore') 'changed backup is refused'

    # The current database being unreadable is a reason to restore, not to refuse.
    $c = New-Case 'broken-current'
    Set-Content -Path (Join-Path $c.real $dbName) -Value 'not a database'
    Invoke-Check 0 '(?s)current\): could not be read.*VERDICT: PASS' ($c.full + '-ConfirmRestore')
    Assert-Content $c.real 'a,b|2|ok' 'restored over a broken database'
    Write-Host 'OK: broken current database'

    # A closed database has no -wal or -shm, and checking it must not add them.
    $c = New-Case 'closed'
    & $python $readTool (Join-Path $c.real $dbName) | Out-Null
    Invoke-Check 3 'VERDICT: READY' $c.full
    $left = (Get-ChildItem -LiteralPath $c.real -Force | Sort-Object Name).Name -join ','
    Assert ($left -eq "$dbName,settings.json") "checking adds no files, got $left"
    Write-Host 'OK: checking a closed database adds no files'

    $c = New-Case 'not-meetily'
    Get-ChildItem -LiteralPath $c.backup | Remove-Item
    & $python -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute('CREATE TABLE _sqlx_migrations (version, success)')" (Join-Path $c.backup $dbName)
    $hash = (Get-FileHash (Join-Path $c.backup $dbName)).Hash
    Assert-Refused $c 2 'has no migrations' ($c.full + '-ConfirmRestore', '-BackupHash', $hash) 'backup without migrations is refused'

    & $python -c "import sqlite3,sys; c=sqlite3.connect(sys.argv[1]); c.execute('INSERT INTO _sqlx_migrations VALUES (1,1)'); c.commit()" (Join-Path $c.backup $dbName)
    $hash = (Get-FileHash (Join-Path $c.backup $dbName)).Hash
    Assert-Refused $c 2 'meetings could not be read' ($c.full + '-ConfirmRestore', '-BackupHash', $hash) 'backup without a meetings table is refused'

    $c = New-Case 'locked'
    $lock = [IO.File]::Open((Join-Path $c.real 'restore.lock'), 'Create', 'ReadWrite', 'None')
    try { Invoke-Check 2 'another restore is running' ($c.full + '-ConfirmRestore') } finally { $lock.Dispose() }
    Assert-Content $c.real 'a,b,c|3|ok' 'second restore'
    Write-Host 'OK: a second restore at the same time is refused'

    # Without -DataDir, a default folder that Meetily has moved out of is not used.
    $c = New-Case 'moved'
    $default = Join-Path $root 'appdata/com.meetily.ai'
    New-Item -ItemType Directory -Path $default | Out-Null
    Copy-Item -Path (Join-Path $c.real "$dbName*") -Destination $default
    @{ data_root = $c.real } | ConvertTo-Json | Set-Content -Path (Join-Path $default 'storage.json')
    $appData = $env:APPDATA
    $env:APPDATA = Join-Path $root 'appdata'
    $moved = @('-Mode', 'Restore', '-Backup', $c.backup, '-BackupRoot', $c.roots, '-LogFile', "$root/none.log", '-ConfirmRestore')
    $pattern = [regex]::Escape("-DataDir '$($c.real.Replace("'", "''"))'")
    try {
        Assert-Refused $c 2 $pattern $moved 'relocated data folder is named, not guessed'
        Assert-Content $default 'a,b,c|3|ok' 'unused default database'
        Get-ChildItem -LiteralPath $default -Filter "$dbName*" | Remove-Item
        Assert-Refused $c 2 $pattern $moved 'relocated data folder is named when the default has no database'
    } finally { $env:APPDATA = $appData }

    # A copy of the script whose check after the swap always fails.
    $c = New-Case 'failed-swap'
    $original = Get-Content -LiteralPath $script -Raw
    $check = 'if ((Get-Sha (Join-Path $DataDir $name)) -ne $restored[$name])'
    Assert ($original.Contains($check)) 'the check after the swap was found'
    New-Item -ItemType Directory -Path "$root/scripts/windows" | Out-Null
    Set-Content -Path "$root/scripts/windows/broken.ps1" -Value $original.Replace($check, 'if ($true)')
    $before = Get-State $c.real
    $good = $script
    $script = "$root/scripts/windows/broken.ps1"
    try { Invoke-Check 1 'the current database was put back' ($c.full + '-ConfirmRestore') } finally { $script = $good }
    Assert ((Get-State $c.real) -eq $before) 'a failed swap leaves the data folder as it was'
    Write-Host 'OK: a failed swap puts the current database back'

    # The same, with putting the files back failing too.
    $putBack = 'Move-Item -LiteralPath $original -Destination $path'
    Assert ($original.Contains($putBack)) 'the rollback was found'
    Set-Content -Path "$root/scripts/windows/broken.ps1" -Value $original.Replace($check, 'if ($true)').Replace($putBack, 'throw "injected"')
    $script = "$root/scripts/windows/broken.ps1"
    try { Invoke-Check 1 '(?s)DO NOT START MEETILY.*injected.*Original database files are in.*does not match the backup' ($c.full + '-ConfirmRestore') } finally { $script = $good }
    $saved = Get-ChildItem -LiteralPath $c.roots -Directory -Filter '*-before-restore' | Sort-Object Name | Select-Object -Last 1
    Assert-Content $saved.FullName 'a,b,c|3|ok' 'complete copy after a failed rollback'
    Write-Host 'OK: a failed rollback is reported'

    # The way out of that: restore the complete copy, with no database in place.
    Get-ChildItem -LiteralPath $c.real -Filter "$dbName*" -File | Remove-Item
    Invoke-Check 0 '(?s)no current database.*VERDICT: PASS' ($c.restore + '-Backup', $saved.FullName, '-ConfirmRestore')
    Assert ($output -notmatch 'To undo this restore') 'nothing to undo to'
    Assert-Content $c.real 'a,b,c|3|ok' 'restored without a current database'
    Write-Host 'OK: missing current database'

    if ($IsWindows) {
        $c = New-Case 'open'
        $handle = [IO.File]::Open((Join-Path $c.real $dbName), 'Open', 'Read', 'ReadWrite')
        try { Invoke-Check 2 'in use by another program' ($c.full + '-ConfirmRestore') } finally { $handle.Dispose() }
        Assert-Content $c.real 'a,b,c|3|ok' 'database open elsewhere is untouched'
        Write-Host 'OK: database open in another program is refused'

        # Any process with Meetily's name will do.
        $exe = Join-Path $root 'meetily.exe'
        Copy-Item -LiteralPath $env:ComSpec -Destination $exe
        $app = Start-Process -FilePath $exe -ArgumentList '/c', 'ping -n 300 127.0.0.1 >nul' -PassThru -WindowStyle Hidden
        try {
            Assert-Refused $c 2 'Meetily is open' ($c.full + '-ConfirmRestore', '-NoStop') 'refused while Meetily is open'
            Assert (-not $app.HasExited) 'Restore does not close Meetily'
        } finally { & taskkill.exe /T /F /PID $app.Id | Out-Null }
    }
    Write-Host 'All restore checks passed'
    exit 0
}
finally { Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue }
