# Teams recap sync to Obsidian (Windows)

One button reads the meeting list of the Teams Recap app, imports every Copilot recap it has not seen, attaches recaps and recordings to meetings Meetily already holds, and writes one vault note per meeting. Windows only.

The code and its tests say what the feature does. This document keeps the reasons, what was observed in Teams, and what is still open. The manual checklist is `docs/TEAMS_RECAP_SYNC_QA.md`.

## Decisions and reasons

- **No Microsoft Graph.** It needs an Entra app registration and admin consent. The sync reads the Recap app ("Meeting Recaps" on the Teams app bar) in the WebView2 profile the recap link import already uses.
- **Identity first.** A recap is keyed on the recording file its link names, normalised as the SharePoint sync normalises file URLs, so both sources meet on one meeting. It is exact, so it runs before any matching rule.
- **Never guess, never import on ambiguity.** A wrong attach is the expensive mistake: it replaces the meeting's summary, overwrites its note with another meeting's recap, and leaves the recap's key there so later syncs keep landing on it. A missed attach costs one extra note the user can delete. An ambiguous recap or recording becomes its own meeting and is reported as a possible duplicate.
- **A replaced summary is kept** in `summary_processes.result_backup`, so a wrong attach can be recovered by hand. Nothing in the UI shows it, and regenerating the summary overwrites it.
- **A changed recap overwrites the note.** Tags survive because they come from the meeting record. Other Obsidian edits do not.
- **A recap read a day or more after its meeting is not opened again.** Opening one takes about 33 s. On 2026-11-07 a sync reopened all 23 recaps it held, 13 of its 18 minutes, and none had changed in the 13 hours since the last sync. That evening's sync kept 21 of 22 unopened and took 2 minutes.
- **Each sync lists part of the previous window again.** A recap appears hours after a meeting and Teams may finish one days later.
- **A sync that read no recap leaves the scan date alone.** It may have misread the list. Kept recaps do not count as read: they say nothing about whether Teams still opens recaps.
- **One shown window for the whole sync.** See the three syncs under "Observed in the field".
- **Start at `teams.cloud.microsoft`.** `teams.microsoft.com` costs about 40 seconds on a redirect page (`?ocdiRedirect=index`).
- **`about:blank` between recaps.** Otherwise a poll could read the previous recap in place of the next.
- **A listed recap is dated by its row.** Many recaps have no recording in their link, so no stamp.

The values (tolerance, overlap, waits, row cap, prefix lengths) are constants in the files listed at the end.

## Matching a recap to a live recording

A meeting recorded live has no file URL for identity to find. A recording started from the calendar prompt stores its event, and the recap is compared with that.

- The tolerance around the slot covers a recording started while people gather and a call that runs over. It is not wider because the next meeting is often that close.
- Time alone never attaches: double-booked meetings overlap. A thread id or the title must confirm. A recurring series shares one thread id, and the window tells its occurrences apart.
- The title is compared with `meetings.calendar_title`, the event's subject, because generating a summary replaces `meetings.title`. Teams drops punctuation from file names and truncates long titles.
- A closer slot never outranks better evidence, so "Weekly sync" cannot take the recap of "Weekly sync with vendors".

Not covered: a live meeting with no calendar match, and meetings duplicated before the rule existed. A meeting saved before `calendar_title` existed falls back to its own title, which usually stops agreeing once it is summarized.

## Matching a recording to a live recording

The automatic SharePoint scan links a recording to the live meeting instead of downloading and transcribing it. The cost: Teams' own transcript of that meeting is never imported, and a wrong match leaves a recording unimported.

- A recording has less evidence than a recap: no thread id in any field Meetily reads, and tenant-wide search surfaces other people's recordings. So only files named like Teams recordings qualify, and the title must equal the subject. A very long file title may be the start of the subject, because Teams cuts titles at about 160 characters.
- SharePoint's `created` is tried before an unmarked file stamp, because most recordings sit in colleagues' OneDrives, stamped in their zones.
- A live meeting with no transcript does not take the recording, which may be the only record of what was said.
- A pasted link is an explicit request to import that file, so it imports.
- A recap that finds its file on a live meeting takes the key back if the thread ids differ. Otherwise one wrong title match could replace the meeting's summary.
- The scan imports nothing while a recording is in progress: that meeting has no row to match until it is saved.

Not covered: two meetings with one subject in one slot cannot be told apart. A second recording in one call stays its own meeting. A recording that arrives after a recap-only meeting creates a second meeting, because dropping it would lose the transcript.

## Observed in the field

Windows machine, November 2026.

- The Recap app has id `981bbfd0-5eb8-4393-8158-bfff69d2d6b5` and two tabs, Home and Audio recaps. Home is an accordion of groups ("This week", "Last week", ...) of `li[data-tid="podcast-meeting-item"]` rows, newest slot first. A recap left open hides the list behind a "Go to Meeting Recaps" button. An open recap shows `data-tid="recap-share-button"`.
- A row's markup holds no link. Its React component gets the meeting as a prop (`memoizedProps.meeting`, a few fiber levels up) with `subject`, `start`, `end`, `threadId`, `iCalUid`, `organizerId`, `transcripts[]` (`callId`, `startDateTime`, drive item), `recordings[]`, and `recommendationData` (`driveId`, `driveItemId`, `url`). The same object holds the AI summary and action items; the script reads neither.
- The Share button's link carries those keys, `fileUrl` as the file's path with `?web=1`, and `masterICalUid` for an occurrence of a series.
- Every row seen names its file, even when it lists no recording. A meeting can have two rows, one for its transcript and one for its recording.
- A row's time is when it was recorded, not the slot it shows. A recurring row can show the series' next slot beside an earlier occurrence's recap.
- The first listing after Meetily starts can stop at the newest rows. Twice, a check within a minute of the start showed 7 and 6 recaps; later checks in the same session read 28 and 29. So the list waits and reloads once before it counts as stopped.
- The list includes recordings in other people's OneDrives: one week named files in 16.
- Teams cuts a recording at 4 hours into `…-Meeting Recording.mp4` and `…-Meeting Recording 2.mp4`. A recap may name either part.
- A Spanish Teams writes `…-Grabación de la reunión.mp4`.
- Of 23 files the list named, 11 carry a `UTC` stamp equal to the recorded time. Of the 12 unmarked stamps, 6 are this machine's zone (UTC−6) and 6 are an hour or two later (UTC−5, UTC−4), presumably the recorder's zone.

Three syncs led to one shown window:

- 2026-11-06: a fresh hidden window per recap. All 30 ran out of time while Teams started.
- 2026-11-07: one hidden window, opened after the list's window closed. The first 7 recaps did not open in 10 minutes; the next 23 opened 7 to 18 s after their links. The user's session had locked by then.
- 2026-11-07, later: list and recaps in one window, shown while the list was read, where Teams asked the user to pick their account. All 30 opened 6 to 16 s after their links.

Teams can render hidden (the 23 recaps above), but the list has never been read while hidden.

## Open questions

- What the hidden window waited on in the second sync. The log now names the page a read waits on.
- "Still generating" and "no AI notes for this meeting" look the same. Both count as not ready and retry until the scan window passes them.
- Whether Teams changes a recap more than a day after its meeting. Microsoft documents no time by which a recap is final. A sync would miss such a change; the link import would not.
- How to tell the recorder's zone from an unmarked stamp. Where the stamp is the only time, as with a pasted link, it can read an hour or two off, miss the live meeting's window and cost a second meeting.
- How a Spanish Teams names a transcript-only file and the later parts of a long recording. Neither has been seen.
- What SharePoint's `created` means for a recording. Code comments call it the end. In the one case that can be read back it equals the file's UTC stamp, so it may be the start. An end time can land in the next slot when two meetings with one subject run back to back.
- How many rows the Recap app keeps. Microsoft's admin documentation says 30 days. The end of the list has not been seen.

## Out of scope

Scheduled or background syncs. macOS and Linux. Pulling the Teams transcript when there are no AI notes (the SharePoint transcript import covers it). Microsoft Graph. A sync log note in the vault. Merging Obsidian edits back into Meetily.

## Rules not yet covered by a test

- Logs hold keys, counts, and titles or error messages on failures. They hold no recap text and no recap links. A possible-duplicate line holds meeting ids only.
- `teams_recap_sync.json` holds dates, keys, meeting ids, hashes and listing counts. It holds no recap text and no titles.
- No Tauri IPC is exposed to the Teams page. Recap text is never written to a URL, the clipboard or an external service.
- An attach writes the meeting's source row before it replaces the summary, and attaches nothing if that write fails.
- What a live meeting already holds decides what may still attach. Tests cover part of this table.

| The live meeting holds | A recording | A recap naming a file | A recap naming no file |
| --- | --- | --- | --- |
| Nothing | Candidate | Candidate | Candidate |
| A recording | Same: held. Else own meeting. | Same: identity. Else own meeting. | Candidate |
| A recap naming a file | Same: held. Else own meeting. | Same: identity. Else own meeting. | Own meeting |
| A recap naming no file | Candidate. The row keeps the recap link; only the ledger records the file. | Own meeting | Same link: identity. Else own meeting. |

## Where the code is

Under `frontend/src-tauri/src/`:

- `audio/teams_recap_sync.rs`: sync loop, store, report, commands.
- `audio/teams_recap_list.rs`, `teams_recap_list.js`: reading the Recap app's list.
- `audio/teams_recap.rs`, `teams_recap.js`, `teams_recap_navigation.rs`: the Teams window, reading one recap, identity keys.
- `audio/teams_recap_metadata.rs`: file name stamps and suffixes.
- `audio/teams_recap_live_match.rs`: both matching rules.
- `audio/sharepoint_live_match.rs`: linking a recording to a live meeting.
- `pipeline/scan_stage.rs`: the automatic scan's attach and its ambiguity log line.
- `summary/commands.rs`: link import and choosing a recap's target meeting.
- `database/repositories/meeting_sources.rs`, `meeting_calendar.rs`: lookups.

The home screen card is `frontend/src/components/TeamsRecapSync.tsx`.

Tests: the test modules of those Rust files; `frontend/tests/components/teams-recap-*`; `frontend/tests/browser/*.cjs`, run with `pnpm run test:browser` (see `frontend/tests/README.md`).
