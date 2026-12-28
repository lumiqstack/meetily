# Windows: build, check, first launch

**For the coding agent on the Windows laptop.** Follow these steps in order.
Keep your replies short. Paste script output as-is; do not summarize it.

## Rules

1. Never run `git reset --hard`, `git clean`, `git checkout -- .`,
   `git push --force`, or `git stash drop`. Never delete files.
2. Never open or edit the database yourself. Only the scripts below touch it.
3. Never run `pnpm tauri build` or create MSI/NSIS installers.
4. Never print meeting titles, transcript text, or summaries.
5. **When a step says STOP: write the report (step 6), tell the user, and end.
   Do not try to fix it.** The user will take the report to another assistant.

Why the order matters: building does not touch the user's data. **The first
launch of a new build upgrades the database, and older builds cannot open it
afterwards.** So step 2 runs between building and launching.

## Step 0: Local changes

```powershell
cd <repo root>      # e.g. D:\codex\meetily-0.4.0
git status --short
git branch --show-current
```

If the branch is not `main`, run `git switch main`. If git refuses, STOP.

## Step 1: Build (do not launch)

Run the build exactly as before, with the same paths, but **without
`-Launch`**:

```powershell
pwsh -File scripts\windows\build-vulkan.ps1 -Branch main -VulkanSdk <same as before> -LlamaHelper <same as before> -ReportPath <report file>
```

The values used last time are in `Start-Meetily-Vulkan.local.cmd`. If you
cannot find them, ask the user. If the build fails, STOP.

## Step 2: Check before launching

```powershell
pwsh -File scripts\windows\meetily-check.ps1 -Mode Before -Branch main
```

It stops Meetily, backs up the data, and checks that the new build can open
the database.

- `VERDICT: STOP` or `SCRIPT ERROR`: STOP.
- `VERDICT: PASS`: show the user the summary and ask: **"Backup done and the
  check passed. OK to launch the new build?"** Wait for a yes.

## Step 3: First launch and test (the user does this)

Note the current time, then run `Start-Meetily-Vulkan.cmd`. Ask the user to:

1. confirm the existing meetings are listed,
2. add a tag to a meeting and click **Obsidian**,
3. transcribe something short (record or import ~1 minute) to exercise
   Whisper on the GPU,
4. close Meetily and tell you when done.

## Step 4: Check after

```powershell
pwsh -File scripts\windows\meetily-check.ps1 -Mode After -Since '<time noted in step 3>'
```

## Step 5: Ask the user what they saw

Ask, and record the answers in the report:

- Did the meetings, tags and Obsidian export work?
- Did the transcription finish? Roughly how long did it take?
- Any crash, freeze or error message?

## Step 6: Report

Write this to the report file the user names. If its first line is a path
header, keep it.

```markdown
## Meetily Windows run <date>
- Step 0: branch <name>, <n> local changes
- Step 1 build: PASS/FAIL <one line from build report>
- Step 2 check: <paste the meetily-check Before summary>
- Step 3/5 user test: meetings ok? tags/Obsidian ok? transcription finished? time? crashes?
- Step 4 check: <paste the meetily-check After summary>
- Stopped at: <step and exact error text, or "completed">
```

## Undoing the upgrade (only if the user asks)

The previous build cannot open the upgraded database. To go back to it, first
restore the backup made in step 2.

**Meetings added after that backup will be missing from the restored database,
and later changes to older meetings (titles, tags, summaries) are undone.**
Tell the user this before you start.

Run these from an up-to-date `main` checkout: older copies of the script have
no `Restore` mode. Close Meetily first; the script refuses to run while it is
open.

If Meetily's data was moved in its storage settings (or with
`MEETILY_DATA_DIR`), add `-DataDir "<that folder>"` to both commands. The
script stops and prints the folder if it is needed.

1. Check the backup. This changes nothing:

   ```powershell
   pwsh -File scripts\windows\meetily-check.ps1 -Mode Restore -Backup "<backup folder printed in step 2>"
   ```

   Without `-Backup` it lists the backup folders and stops.

   - `VERDICT: READY`: show the user the summary, including how many meetings
     will be missing, and ask: **"OK to restore this backup?"** Wait for a yes.
   - `VERDICT: STOP` or `SCRIPT ERROR`: STOP. The database was not replaced.

2. Restore it:

   ```powershell
   pwsh -File scripts\windows\meetily-check.ps1 -Mode Restore -Backup "<backup folder printed in step 2>" -ConfirmRestore
   ```

   `VERDICT: PASS` means the old database is back. The database it replaced is
   kept in a `...-before-restore` folder beside the other backups, and the
   summary prints the options that put it back. After undoing a restore, start
   the newer build instead.

   `SCRIPT ERROR` with `DO NOT START MEETILY`: leave Meetily closed and STOP.
   The summary names the folder that holds the complete current database.

3. Start the **older** build. The new build would upgrade the database again.

**Backups made before the script saved `SHA256SUMS.txt`:** the check stops and
asks for `-BackupHash`. Copy the 16-character codes that step 2 printed after
`meeting_minutes.sqlite` and, if it is listed, `meeting_minutes.sqlite-wal`
(not `-shm`), and add them to both commands:

```powershell
-BackupHash "<.sqlite code>,<.sqlite-wal code>"
```

Only the database is restored. Settings files stay as they are; the old ones
are in the backup folder. Recordings are not touched, so the audio of the
missing meetings is still on disk, but Meetily no longer links it to a meeting.
Do not remove "Leftover folders from deleted meetings" in Meetily's storage
settings while the user may still want those meetings back.
