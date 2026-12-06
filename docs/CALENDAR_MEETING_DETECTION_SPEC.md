# Outlook calendar and Teams meeting auto-detect (Windows)

The feature is implemented. The code and its tests define the behaviour. This
file keeps only the decisions, external facts and gaps the code cannot state.

Goal: stop users forgetting to press record. Meetily reads upcoming Outlook
meetings, nudges before each Teams meeting, and offers "Join and record".
Windows only: other platforms compile the module but run no calendar code and
show no calendar UI.

## Decisions and external facts

- No Microsoft Graph, Entra app registration or add-in. EWS to Exchange Online
  is blocked as of October 2026.
- No ICS feed. The target tenant blocks calendar publishing and sharing, so
  the link can never be obtained. The ICS source was removed on 2026-11-03.
- Classic Outlook COM is the only source. The new Outlook app has no object
  model and is never read.
- The appointment body is never read over COM. The Outlook Object Model Guard
  can raise a security dialog on `Body` access. The body field and its summary
  toggle exist for a future source that can fill it.
- All COM calls run on one dedicated thread, because the Outlook object model
  needs a single-threaded apartment.
- `CoCreateInstance` starts classic Outlook in the background, even when the
  user closed it. Accepted for now because the nudge needs the calendar.
- Policy: prompt, never auto-start recording. The detector only emits
  prompts; arming after "Join and record" is frontend state.
- Teams meetings only. In-room, phone and Zoom events are out of scope, as is
  writing to the calendar or reading notification toasts.
- No PRO gate.
- `calendar_title` is stored separately because generating a summary replaces
  `meetings.title`. Teams recap sync compares against it; see
  [TEAMS_RECAP_SYNC_SPEC.md](TEAMS_RECAP_SYNC_SPEC.md).

## Privacy

- Event details are stored locally only, like transcripts.
- A body goes to the summary provider only when the toggle is on. That
  provider may be remote, and the settings copy says so. The toggle is read at
  summary time, so turning it off later stops the body from being sent.
- No calendar data is sent to analytics.

## Rules not yet covered by a test

- The body is never read over COM.
- COM reader logs carry only state names and HRESULTs, never subjects, people
  or links.
- Every COM object is released at the end of each poll, so Outlook can exit
  while Meetily keeps running.
- A disabled calendar never matches a call, even with events still in memory.
- "Join and record" is offered only when Teams call detection is on.

## Open questions and known gaps

- `Restrict` parses its date filter with the machine locale. The filter text
  is right for an English Windows locale. A non-English locale is a known gap
  and should surface as an error status, not as missing meetings.
- Whether the `PropertyAccessor` read of the Teams join link raises the Object
  Model Guard on a managed PC is a Windows QA check. If it does, the fallback
  is the location text only.
- The COM calls have no automated test. They are checked by hand on Windows.
- Should the Outlook poll pause during a recording? Proposed: no. The reader
  has its own thread and does not touch the audio threads.
- An "only read Outlook while it is running" option may be wanted.

## Where the code is

Rust, under `frontend/src-tauri/src/`:

- `calendar/mod.rs`: module entry and the call-match entry point.
- `calendar/types.rs`: event, settings and status types, constants.
- `calendar/source.rs`: the `CalendarSource` trait.
- `calendar/outlook_com.rs`: classic Outlook COM reader.
- `calendar/teams_link.rs`: Teams join-link extraction.
- `calendar/scheduler.rs`: nudge planning and event matching.
- `calendar/manager.rs`: polling, event list, settings, status.
- `calendar/commands.rs`: Tauri commands.
- `meeting_detection/window_title.rs`: Teams meeting window title.
- `summary/calendar_context.rs`: the calendar block of the summary prompt.

Frontend, under `frontend/src/`:

- `contexts/CalendarNudgeProvider.tsx`: the nudge toast.
- `app/_components/HomeDashboard.tsx`: "Join and record" on the home page.
- `contexts/TeamsMeetingDetectionProvider.tsx`: the call start prompt.
- `lib/calendar-handoff.ts`: event handoff and arming.
- `components/OutlookCalendarSettings.tsx`: settings UI.
