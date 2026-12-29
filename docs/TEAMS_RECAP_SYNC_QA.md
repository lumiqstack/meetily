# Teams Recap Sync Manual QA

Use this checklist on Windows, signed in to Teams in Meetily's recap window (the same WebView2 profile as the recap link import).

## Setup

- Build and launch as `docs/windows/DATABASE_UPGRADE_CHECK.md` describes.
- Set an Obsidian vault in Meetily preferences. Use an empty test vault for the first-sync scenarios.
- Have Copilot recaps for meetings in the last 14 days, including two occurrences of one recurring meeting and, if possible, one meeting whose recap is not ready yet.
- Note how many meetings Meeting Recaps (the Teams Recap app on the app bar) shows on its Home tab for the week. The list check below is compared against this number.
- Find the `Teams recaps` card on the home screen, above `Recent meetings`. It shows the last sync date and the known recap count.

## Availability

- No vault saved: `Sync Teams recaps` and `Check recap list` are disabled, with the note `Set an Obsidian vault first.`
- macOS or Linux build: both buttons are disabled, with the note `Available on Windows.`
- Until the first sync completes, the date field reads `Start from`, and leaving it empty means the last 30 days. After it, the field reads `Look back to` and is empty.

## List Check

- `Check recap list` imports nothing: no new meeting, no new note, last sync date unchanged, known recap count unchanged.
- The line beside the buttons shows the check's result. It is still there after a restart.
- After `Sync Teams recaps`, the line shows the sync's own listing and the synced recaps count as already synced.
- With a sync running, `Check recap list` shows `Check failed: A Teams recap sync is already running.` on the line.
- The counts match the Home list for the scan window, including rows in collapsed groups and rows further down that only load on scrolling. A meeting listed twice, once for its transcript and once for its recording, counts once.
- Quit Meetily, start it again and press `Check recap list` within a minute: the counts match a check made a few minutes later. The log may show `[recap-list] state: reloading` once, when the list showed only its newest rows at first.
- The Teams window stays hidden when the session is still signed in, and closes itself when the list has been read.
- Signed out: the window appears titled `Teams recaps — sign in, then open Meeting Recaps`. After signing in, the list is read and the window closes.
- The Teams desktop app does not open at any point.
- Closing the window early puts `the list was not read. The Teams window was closed before the recap list was read.` on the line, and changes nothing else: last sync date and known recap count stay as they were.
- A page with no recognisable list ends in `Teams did not show the Meeting Recaps list`, never in a short list reported as complete.
- `teams_recap_list_probe.json` appears in the app data folder. It holds the candidates (titles, times and recap links, whose file paths name the OneDrive each file sits in) and the listing's counts and timings, and no token, summary or transcript.

## First Sync

- Set `Start from` to 14 days back and press `Sync Teams recaps`. Progress shows done and total counts with the current title.
- One Teams window reads the list and then every recap. If Teams asks you to pick your account in it, pick yours. Nothing else in the window needs a click. While it reads recaps its title is `Teams recaps — Meetily is reading them. Leave this window open.` The log has a line for each recap read: `Teams recap extracted after N s: notes=N, tasks=N, gaps=N, N steps down N px in a N px pane`. Most take well under 60 s, and a long one a minute or more for every 40 steps. `gaps` counts the views it scrolled on from although they had not filled with notes. Above 0, compare the recap with Teams: something else may stand there, or notes may be missing.
- With the Teams desktop app running, no recap opens in it. The log has `Blocked Teams desktop-app handoff during recap import (web+msteams)`, or `(msteams)`, for the recaps read. A line `The Teams window opened another app` names a link kind that was not blocked.
- When the sync ends, also when it fails, its Teams window closes, and so does every window Teams opened from it. If there were any, the log has `Closing N window(s) that Teams opened`.
- A recap Teams does not open in time logs `Teams recap: not open within N s, last waiting on <host and path>, <visible or hidden>, <focused or not focused>, N frames`. When the page says why, `shows:` names it in fixed words, such as `no access`, `not available` or `other organization`. A hidden window in which no recap has opened shows itself 25 s into a read, with `Teams recap: showing the window`.
- The vault holds one note per meeting in `Meetings`, with `meeting_id` in its front matter and an `Open original Teams recap` link at the end of the summary. Each note is named `YYYY-MM-DD Title.md` by the day the meeting took place, including recaps whose link names no recording. No note carries the sync's own date unless a meeting took place that day.
- Each new meeting appears in Meetily without a restart, with the recap as its summary and no transcript.
- Two occurrences of a recurring meeting are two meetings and two notes, each with its own date.
- A row with no recap link counts as not ready and creates nothing.
- Sync within the hour after a meeting. Teams may list the meeting without naming its recording file yet, or twice, with and without it. One meeting and one note come of it: at once if a row names the file, else on a later sync, and it counts as not ready until then.
- The last sync date updates, and `Start from` becomes an empty `Look back to`.
- A sync that reads no recap at all (every row not ready or failed) leaves the last sync date and `Start from` as they were.

## Repeat Sync

- Press `Sync Teams recaps` again straight away: every recap counts as unchanged, no note's `exported` time moves, and the meeting count stays the same.
- The log's `Sign-in window open after N ms` line says how much of that time went to waiting for the last sync's browser to exit. A browser that still runs after 15 s is ended, and the log has `The last sign-in browser still runs`.
- A second press while a sync runs is not possible: the buttons are disabled. A second call reports `A Teams recap sync is already running.`
- Quit Meetily in the middle of a sync, relaunch and sync again: no duplicates, and the recaps not reached the first time are imported.
- Let the laptop sleep in the middle of a sync, for longer than a minute, and wake it. The sync goes on by itself: the log has `Teams recap: the computer slept, so this recap starts over`, and that recap is read, not failed.
- A recap that took more than a minute to read in an older build counted as not ready on every sync. It is now read. If its notes are still not all read 10 minutes after they show, or nothing new was read for 2 minutes, it counts as failed, and the log says how far the reading got: `Teams recap: notes shown after N s, but not all read within N s`.
- A recap-only meeting that an older build dated by its import moves to the meeting's date on the next sync. It counts as updated, the log has `Recap meeting <id> moved from <old> to its listed start <new>`, and its note is renamed with no copy left under the old name. The sync after that counts it as unchanged.

## Look Back

- Set `Look back to` to a date 4 weeks ago and press `Check recap list`: the line counts the recaps since that date, most of them already synced.
- Press `Sync Teams recaps`: recaps that earlier syncs missed since that date are imported, and the ones already synced are not opened again. The field is empty afterwards.
- A date inside the usual window (7 days before the last sync) changes nothing.

## Meetings Without A Recap

- Have a meeting that was transcribed and took place more than a day ago, and whose recap shows no AI summary. Sync: the toast counts it as `from its transcript`. The meeting appears with the speakers' names, under the date it took place, and `transcript.vtt` or `teams-transcript.json` in its folder. The log has `no recap, transcript imported`.
- The pipeline summarizes it like any other meeting, so a paused pipeline leaves it without a summary. Its note appears in the vault once it is summarized, with `import_source: teams-transcript`.
- A recap Teams does not open, also on its second read, is replaced the same way.
- A meeting less than a day old still counts as not ready, and nothing is imported for it.
- A meeting without a recap that Meetily recorded live or imported from SharePoint gets no second meeting. It counts as unchanged.
- Sync again: it counts as unchanged, and `Check recap list` counts it as already synced. Delete the meeting and sync: it does not come back, also when Teams writes its recap later.
- When Teams writes the recap later, the next sync attaches it to the same meeting: one note, transcript kept, recap as the summary. A sync stops looking for it once it has looked a week after the meeting.
- A meeting with neither recap nor transcript stays not ready. One whose transcript you may not open counts as failed, with both reasons, and later syncs try it again until 30 days after the meeting.
- A recap Teams says you have no access to, such as one of a meeting another organization held: its read ends about 10 s after the page says so, and it is not read a second time. If the link names a file you can open, its transcript is imported. Otherwise the toast counts it under `you have no access to`, not as failed, and the log has `no access`.
- Sync again: such a recap is not opened, and `Check recap list` does not count it as pending. Set `Look back to` before its meeting and sync: Teams is asked again.
- After the sync, a SharePoint scan does not import the recording of a meeting made from its transcript.
- SharePoint may ask you to sign in, in its own window, after the Teams window has closed.

## Recap Changed In Teams

- Edit a recap in Teams and sync: one updated, the note is overwritten at the same file name.
- Tags added in Meetily survive the overwrite. Edits made to the note in Obsidian do not, as the spec decides.
- Rename the meeting in Meetily and sync after a recap change: the note keeps following the meeting, with no second file.

## Existing Meetings

- Import a meeting's recording through SharePoint sync, then sync recaps: its recap attaches to that meeting. One meeting, one note, transcript and title kept, recap as the summary.
- Paste a recap link the sync already imported into the import dialog: the toast says `Copilot recap attached to` the meeting, and no second meeting or note appears.
- Paste the same link twice: the second import attaches to the first.

## Failures

- Turn off the network during a sync for 4 minutes, then turn it on: the sync waits on the recap it had reached, loading its link again every 10 seconds, and then goes on. Only the recap that was open when the network went may count as not ready or failed, and the next sync reads it.
- A recap without a connection for 5 minutes logs `no connection`, and is tried once more after the others. After 3 of them in a row the sync ends with `Teams recap sync stopped: no connection to Teams` and says how many recaps were not read. The last sync date stays as it was. Sync again with the network back: they import, and the others stay unchanged.
- A Teams window that does not open is tried 3 times. Each failed try logs `The sign-in window did not open (try N of 3)` with the reason. When all 3 fail, the toast includes `Meetily could not open its sign-in window` and nothing is imported. When the cause is gone, the next sync works without a restart.
- Point the vault at a missing folder and press `Sync Teams recaps`: the sync refuses before reading Teams, with the same message as the link import.
- A recap with no AI notes yet counts as not ready until Teams finishes it, then counts as new. After a day its meeting's transcript is imported instead. No window appears for it. It takes about 2 minutes, or 3 if it is the sync's first recap, and the log shows `Teams recap: open after N s, but no AI summary within N s`, with what is missing, such as `no AI summary tab`.
- Delete an imported meeting in Meetily and sync: an unchanged recap stays skipped and does not bring the meeting back.

## Privacy And Diagnostics

- The log's `[recap-list]` and `[recap-sync]` lines hold states, counts, and meeting titles or error messages on failures. They never hold recap text or recap links. A `Teams recap state: waiting on …` line holds a page's host and path with ids masked, never its query.
- `teams_recap_sync.json` holds the since date, the last sync date, and for each recap its key, meeting id, time and content hash. Under `withoutRecap` it holds the key and meeting id of each meeting Teams had no recap for. It holds no recap text and no transcript.

## Live Recordings

Record these from the calendar prompt with classic Outlook running, so the meeting stores its calendar event. Wait for Teams to publish each recap before syncing.

- Record a Teams meeting live, let Meetily summarize it, then sync recaps: its recap attaches. One meeting, one note at the same file name, transcript, title and tags kept, recap as the summary, and the sync counts it as updated, not new.
- The note's front matter now has `import_source: live-recording` and `recorded_at`.
- Sync again: unchanged. Edit the recap in Teams and sync: updated, on the same meeting.
- Record a meeting live and paste its recap link into the import dialog instead: the toast says `Copilot recap attached to` the meeting.
- Record two occurrences of a recurring meeting live, then sync: each recap attaches to its own occurrence.
- A recap whose meeting was recorded live under a different title (rename it in Meetily first) still attaches when the calendar event's join link and the recap share a thread id.
- A `/meet/<code>` invitation or an Outlook event with no join link attaches when the recap's title agrees with the event's subject, also after the summary has renamed the meeting.
- The log's line for a possible duplicate holds meeting ids only.

## Recordings Of Live Meetings

The build that brings this adds a migration, so follow `docs/windows/DATABASE_UPGRADE_CHECK.md` before its first launch. Set the SharePoint hub and leave automatic processing on, so a scan runs every 30 minutes. Record these from the calendar prompt with classic Outlook running, and have Teams record the same call. Wait for the file to appear on SharePoint before judging a scan.

### Linking

- Record a Teams meeting live, let Meetily summarize it so that its title changes, and wait for a scan. Nothing downloads, no new meeting appears, and the log says `linked a recording to live meeting`. The meeting keeps its title, date, tags, transcript and summary.
- `sharepoint_sync.json` lists the file under `imported`. Later scans leave it alone, and the last sync date moves past it.
- Scan in the import dialog's SharePoint tab: the file shows `Recorded live` and starts unticked.
- Sync recaps, or paste the recap link: the recap attaches to the live meeting. Its note has `import_source: live-recording`, `recorded_at`, and the file's name and URL.
- Have a colleague in another time zone record the Teams side, so that the stamp in the file name is not your local time. The file still links.
- Record a meeting of more than 4 hours, so that Teams writes `…-Meeting Recording.mp4` and `…-Meeting Recording 2.mp4`. Neither downloads, and there is one meeting. Paste a recap that names the second part: it attaches to that meeting.

### The Other Order

- Record a meeting live and sync its recap before the file appears, so that the recap attaches first. When the file appears, a scan imports nothing and the file shows `Recorded live`.

### Staying Apart

- Be double-booked: record meeting A live while someone records meeting B in the same slot. The log's `may duplicate live meetings` line names A's id and no titles.
- Record a Teams call that has no calendar event. Its file imports as its own meeting, with no such log line.
- Upload a video to a team site, titled like the subject of a meeting you recorded live, with a creation time in that slot. It imports as before, because its file name is not a Teams recording's.
- Paste the link of a recording you recorded live into the import dialog. It imports as its own meeting: a pasted link is a request to import that file.

### Undoing

- Tick a `Recorded live` file in the dialog and import it. It becomes its own meeting with its own transcript, and the live meeting keeps everything it had. Paste that meeting's recap link: the toast names the new meeting, not the live one.

### Timing

- Choose a remote transcription provider, start a recording, and let a scan run while a new file waits on SharePoint. The scan imports nothing. After the recording is saved, the next scan links or imports the file.
