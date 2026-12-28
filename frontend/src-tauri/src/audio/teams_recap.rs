//! Read a Teams AI recap from the same persisted WebView2 profile used for
//! SharePoint sign-in. The script only reads the rendered recap DOM; it does
//! not expose Tauri IPC to the remote page or copy meeting text to a URL,
//! clipboard, log, or external service.

use anyhow::{anyhow, Result};
use url::Url;

#[path = "teams_recap_metadata.rs"]
pub(crate) mod metadata;

pub(crate) fn recording_metadata(url: &Url) -> Option<metadata::RecordingMetadata> {
    let (_, file_url) = url.query_pairs().find(|(key, _)| key == "fileUrl")?;
    let file_url = Url::parse(&file_url).ok()?;
    metadata::from_filename(file_url.path().rsplit('/').next()?)
}

/// The meeting a link stands for, as a key for matching a recap against a
/// meeting Meetily already holds. A recap link's `fileUrl` names the recording
/// or transcript file, which is what recording imports store as
/// `recording_url`, so both sides reduce to that file: host plus decoded,
/// lowercased path, with the query dropped (it carries only tokens). A
/// `stream.aspx?id=/path/file.mp4` player link reduces to the same file. A
/// recap link without `fileUrl` keys on its own host and path plus its query,
/// so repeated imports of that link still collide with each other.
pub fn meeting_identity_key(link: &str) -> String {
    let link = link.trim();
    let Ok(url) = Url::parse(link) else {
        return link.to_lowercase();
    };
    if is_recap_url(&url) {
        return match recap_file_url(&url) {
            Some(file) => file_identity(&file),
            None => format!(
                "{}{}?{}",
                url.host_str().unwrap_or("").to_ascii_lowercase(),
                url.path(),
                url.query().unwrap_or("")
            ),
        };
    }
    file_identity(&url)
}

fn is_recap_url(url: &Url) -> bool {
    url.path() == "/l/meetingrecap"
}

fn recap_file_url(url: &Url) -> Option<Url> {
    let (_, file_url) = url.query_pairs().find(|(key, _)| key == "fileUrl")?;
    Url::parse(file_url.trim()).ok()
}

/// What a stored `recording_url` or an incoming link says about the recording
/// behind it. A live meeting's row holds one link, and which recaps and files
/// may still attach depends on this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// A recording or transcript file, directly or through its player page.
    File,
    /// A recap link whose `fileUrl` names the file.
    RecapOfFile,
    /// A recap link that names no file, such as one built from a thread id.
    RecapWithoutFile,
}

pub fn link_kind(link: &str) -> LinkKind {
    match Url::parse(link.trim()) {
        Ok(url) if is_recap_url(&url) => {
            if recap_file_url(&url).is_some() {
                LinkKind::RecapOfFile
            } else {
                LinkKind::RecapWithoutFile
            }
        }
        _ => LinkKind::File,
    }
}

/// The drive and item ids of the file a recap link points at.
fn recap_file_ids(url: &Url) -> Option<(String, String)> {
    let param = |name: &str| {
        url.query_pairs()
            .find(|(key, value)| key == name && !value.trim().is_empty())
            .map(|(_, value)| value.trim().to_owned())
    };
    is_recap_url(url).then_some(())?;
    Some((param("driveId")?, param("driveItemId")?))
}

/// The ids of the file behind a recap link that does not name the file itself.
/// For a while after a meeting Teams lists its recap like this. The link gets
/// `fileUrl` later, and another [`meeting_identity_key`] with it.
pub(crate) fn unnamed_file_ids(link: &str) -> Option<(String, String)> {
    let url = Url::parse(link.trim()).ok()?;
    recap_file_url(&url).is_none().then(|| recap_file_ids(&url))?
}

/// The ids of the file a recap link names, when it has them.
pub(crate) fn named_file_ids(link: &str) -> Option<(String, String)> {
    let url = Url::parse(link.trim()).ok()?;
    recap_file_url(&url).and_then(|_| recap_file_ids(&url))
}

/// [`meeting_identity_key`] with the part of a long recording removed. Teams
/// cuts a recording at 4 hours into `…-Meeting Recording.mp4` and
/// `…-Meeting Recording 2.mp4`, and a recap may name any part, so parts share
/// this key. Every suffix in [`metadata::SUFFIXES`] counts, whatever the
/// language. Any other key comes back unchanged.
pub fn whole_recording_key(identity_key: &str) -> &str {
    metadata::SUFFIXES
        .into_iter()
        .find_map(|suffix| {
            let (stem, tail) = identity_key.rsplit_once(suffix)?;
            let part = tail.split('.').next()?.trim();
            part.bytes().all(|byte| byte.is_ascii_digit()).then_some(stem)
        })
        .unwrap_or(identity_key)
}

fn file_identity(url: &Url) -> String {
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let raw_path = url.path();
    let path = if raw_path.to_ascii_lowercase().ends_with("/stream.aspx") {
        url.query_pairs()
            .find(|(key, _)| key == "id")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_else(|| crate::audio::sharepoint_sync::percent_decode_component(raw_path))
    } else {
        crate::audio::sharepoint_sync::percent_decode_component(raw_path)
    };
    format!("{host}{}", path.to_lowercase())
}

#[cfg(any(target_os = "windows", test))]
#[path = "teams_recap_navigation.rs"]
mod navigation;

#[derive(Debug, Clone)]
pub struct TeamsRecap {
    pub markdown: String,
}

const WINDOWS_ONLY: &str =
    "Automatic Teams recap extraction requires Meetily on Windows with WebView2.";

/// Why reading one recap of a sync came back without it.
#[derive(Debug)]
pub enum MissedRecap {
    /// Teams opened the recap but showed no AI summary in time. It may still
    /// be writing one, so the next sync tries again.
    NoSummary,
    /// Teams did not open the recap in time.
    NotOpened { waited: std::time::Duration },
    /// In the recap's place Teams said that the user has no access to it.
    NoAccess,
    /// The recap's notes showed, but were not all read in time.
    Unfinished { waited: std::time::Duration },
    /// The recap's page did not load, which mostly means no connection.
    Offline,
    /// The window or the page failed.
    Failed(anyhow::Error),
}

impl std::fmt::Display for MissedRecap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoSummary => f.write_str("Teams opened this recap but showed no AI summary."),
            Self::NotOpened { waited } => write!(
                f,
                "Teams did not open this recap within {} seconds.",
                waited.as_secs()
            ),
            Self::NoAccess => f.write_str("Teams says you have no access to this recap."),
            Self::Unfinished { waited } => write!(
                f,
                "Teams showed this recap, but Meetily had not read all of it after {} seconds.",
                waited.as_secs()
            ),
            Self::Offline => f.write_str("The page of this recap did not load. Check the connection to Teams."),
            Self::Failed(error) => write!(f, "{error}"),
        }
    }
}

/// How long a read may take, and how one that got no recap ends. Kept apart
/// from the window so every platform tests it.
#[cfg(any(target_os = "windows", test))]
mod reading {
    use super::MissedRecap;
    use std::time::Duration;

    /// The first recap of a sync also waits for Teams to start in its window.
    /// On 2026-11-06 a start took up to 64 s, and a recap opened 12 s after
    /// its link in a window where Teams had started.
    pub(super) const START_WAIT: Duration = Duration::from_secs(180);
    /// Every later recap opens in a window where Teams has started.
    pub(super) const UNATTENDED_WAIT: Duration = Duration::from_secs(60);
    /// What a recap gets for its notes to show, however late it opened. Most
    /// need 5 s. On 2026-12-26 one needed 43 s.
    const SUMMARY_WAIT: Duration = Duration::from_secs(90);
    /// The longest a recap is read once its notes show. The page script scrolls
    /// through them a step a poll, so a long recap takes minutes. On 2026-12-23
    /// 7 were cut off while they were read, because opening and reading together
    /// had a minute.
    const NOTES_WAIT: Duration = Duration::from_secs(600);
    /// What the script gets between two new notes or steps. If Teams moves the
    /// page back to its top, it scrolls down again through what it has read.
    const STALLED_WAIT: Duration = Duration::from_secs(120);
    /// How long a page must keep saying that the user has no access before the
    /// read ends. On 2026-12-27 it said so within 7 s of Teams loading in all 8
    /// reads of 4 recaps, kept saying it, and none opened.
    const NO_ACCESS_WAIT: Duration = Duration::from_secs(10);
    /// How long a recap waits for a connection before the sync goes on to the
    /// next one. After a sleep the laptop had none for 4 minutes on 2026-12-23
    /// and for 3 on 2026-12-25.
    const OFFLINE_WAIT: Duration = Duration::from_secs(5 * 60);
    /// How often a page without a connection loads its link again.
    const RELOAD_EVERY: Duration = Duration::from_secs(10);
    /// Polls come 12 s apart at most, when a page does not answer. After a
    /// longer gap the computer has slept.
    pub(super) const SLEPT_GAP: Duration = Duration::from_secs(45);

    pub(super) fn wait_for(earlier_reads: usize) -> Duration {
        if earlier_reads == 0 {
            START_WAIT
        } else {
            UNATTENDED_WAIT
        }
    }

    /// What the script says beside its state, for the log. All of it is counts
    /// and fixed words, except the page: host and path with ids masked, never
    /// the query or the page's text.
    #[derive(Debug, Default, Clone, PartialEq, serde::Deserialize)]
    #[serde(default)]
    pub(super) struct Seen {
        /// While `waiting`.
        page: Option<String>,
        visibility: Option<String>,
        focused: Option<bool>,
        frames: Option<u64>,
        signs: Vec<String>,
        /// While `recap_open`: what is missing.
        step: Option<String>,
        /// Once the notes show.
        sweep: Option<Sweep>,
    }

    const NO_ACCESS: &str = "no access";
    /// What a page without the recap may show.
    const SIGNS: [&str; 6] = [NO_ACCESS, "not available", "error", "other organization", "sign-in", "recap tab"];
    /// What an open recap may miss.
    const STEPS: [&str; 4] =
        ["no AI summary tab", "opening the AI summary", "no notes in the AI summary", "expanding the notes"];

    impl Seen {
        /// The page and how Teams sees the window, for the log, or `None` when
        /// the script said nothing about it.
        pub(super) fn place(&self) -> Option<String> {
            let mut page: String = self.page.as_deref()?.chars().take(100).collect();
            if self.is_error_page() {
                page.push_str(" (the browser's error page)");
            }
            let visibility = match self.visibility.as_deref() {
                Some("visible") => "visible",
                Some("hidden") => "hidden",
                _ => "visibility unknown",
            };
            let focus = match self.focused {
                Some(true) => "focused",
                Some(false) => "not focused",
                None => "focus unknown",
            };
            let signs: Vec<&str> = SIGNS.into_iter().filter(|sign| self.signs.iter().any(|said| said == sign)).collect();
            let shows = if signs.is_empty() { String::new() } else { format!(", shows: {}", signs.join(", ")) };
            Some(format!("{page}, {visibility}, {focus}{shows}"))
        }

        /// Frames the page has drawn since it loaded.
        pub(super) fn frames(&self) -> Option<u64> {
            self.frames
        }

        pub(super) fn step(&self) -> Option<&'static str> {
            let said = self.step.as_deref()?;
            STEPS.into_iter().find(|step| *step == said)
        }

        fn denies_access(&self) -> bool {
            self.signs.iter().any(|sign| sign == NO_ACCESS)
        }

        /// The browser shows its own error page: the link did not load.
        fn is_error_page(&self) -> bool {
            self.page.as_deref().is_some_and(|page| page.starts_with("chromewebdata"))
        }
    }

    /// How far the script got through a recap's notes.
    #[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
    pub(super) struct Sweep {
        notes: usize,
        tasks: usize,
        /// Views it scrolled on from although their rows did not all show.
        gaps: u32,
        /// Scroll steps taken, and the pane they went through, in pixels.
        steps: u32,
        height: u32,
        pane: u32,
    }

    impl Sweep {
        fn progress(self) -> (usize, usize, u32) {
            (self.notes, self.tasks, self.steps)
        }
    }

    impl std::fmt::Display for Sweep {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            let Self { notes, tasks, gaps, steps, height, pane } = self;
            write!(f, "notes={notes}, tasks={tasks}, gaps={gaps}, {steps} steps down {height} px in a {pane} px pane")
        }
    }

    /// What a read does next.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Turn {
        Poll,
        /// The page has no connection: load the link again, then poll.
        Reload,
        TimeUp,
        /// The computer slept, which can leave the page half loaded: start over.
        Slept,
        /// There was no connection for [`OFFLINE_WAIT`].
        Offline,
    }

    /// One read of a recap: what its page has shown, and the time it has used.
    #[derive(Debug)]
    pub(super) struct Reading {
        wait: Duration,
        /// A person waits for this recap, so every second counts. In a sync,
        /// time asleep or without a connection does not.
        attended: bool,
        used: Duration,
        disconnected: bool,
        offline: Duration,
        reloaded_at: Duration,
        /// Since when the page has said that the user has no access.
        denied_after: Option<Duration>,
        opened_after: Option<Duration>,
        notes_after: Option<Duration>,
        /// When the script last got further through the notes.
        progress_after: Duration,
        /// What the open recap missed last.
        step: Option<&'static str>,
        sweep: Option<Sweep>,
        last_wait: Option<String>,
    }

    impl Reading {
        /// Of a recap in a sync.
        pub(super) fn unattended(wait: Duration) -> Self {
            Self {
                wait,
                attended: false,
                used: Duration::ZERO,
                disconnected: false,
                offline: Duration::ZERO,
                reloaded_at: Duration::ZERO,
                denied_after: None,
                opened_after: None,
                notes_after: None,
                progress_after: Duration::ZERO,
                step: None,
                sweep: None,
                last_wait: None,
            }
        }

        /// Of a recap someone asked for.
        pub(super) fn attended(wait: Duration) -> Self {
            Self { attended: true, ..Self::unattended(wait) }
        }

        pub(super) fn is_attended(&self) -> bool {
            self.attended
        }

        /// Wait until `wait` has been used in all.
        pub(super) fn wait_until(&mut self, wait: Duration) {
            self.wait = wait;
        }

        /// Count the time since the last poll and say what to do now.
        pub(super) fn pass(&mut self, since_last: Duration) -> Turn {
            if !self.attended {
                if since_last >= SLEPT_GAP {
                    return Turn::Slept;
                }
                if self.disconnected {
                    self.offline += since_last;
                    if self.offline >= OFFLINE_WAIT {
                        return Turn::Offline;
                    }
                    if self.offline - self.reloaded_at >= RELOAD_EVERY {
                        self.reloaded_at = self.offline;
                        return Turn::Reload;
                    }
                    return Turn::Poll;
                }
            }
            self.used += since_last;
            if self.used < self.limit() && !self.has_no_access() {
                Turn::Poll
            } else {
                Turn::TimeUp
            }
        }

        /// Whether the page has said for long enough that the user has no access.
        /// Someone who asked for the recap may still change account.
        pub(super) fn has_no_access(&self) -> bool {
            !self.attended && self.denied_after.is_some_and(|since| self.used - since >= NO_ACCESS_WAIT)
        }

        fn limit(&self) -> Duration {
            let earned = match (self.opened_after, self.notes_after) {
                (_, Some(notes)) => (self.progress_after + STALLED_WAIT).min(notes + NOTES_WAIT),
                (Some(opened), None) => opened + SUMMARY_WAIT,
                (None, None) => Duration::ZERO,
            };
            self.wait.max(earned)
        }

        /// Take in what the script said about the page.
        pub(super) fn observe(&mut self, status: &str, seen: &Seen) {
            let notes_show = matches!(status, "collecting_recap" | "waiting_tasks" | "ready");
            if notes_show {
                if self.notes_after.is_none() || seen.sweep.map(Sweep::progress) != self.sweep.map(Sweep::progress) {
                    self.progress_after = self.used;
                }
                self.notes_after.get_or_insert(self.used);
            }
            if notes_show || status == "recap_open" {
                self.opened_after.get_or_insert(self.used);
            }
            self.denied_after = (status == "waiting" && self.opened_after.is_none() && seen.denies_access())
                .then(|| self.denied_after.unwrap_or(self.used));
            self.step = seen.step().or(self.step);
            self.sweep = seen.sweep.or(self.sweep);
            self.disconnected = status == "waiting" && seen.is_error_page();
            if let Some(place) = seen.place().filter(|_| status == "waiting") {
                self.last_wait = Some(match seen.frames() {
                    Some(frames) => format!("{place}, {frames} frames"),
                    None => place,
                });
            }
        }

        /// The time that counted so far.
        pub(super) fn used(&self) -> Duration {
            self.used
        }

        /// How long after its link the recap first showed, if it did.
        pub(super) fn opened_after(&self) -> Option<Duration> {
            self.opened_after
        }

        /// How a read whose time is up ends.
        pub(super) fn missed(&self) -> MissedRecap {
            match (self.notes_after, self.opened_after) {
                (Some(notes), _) => MissedRecap::Unfinished { waited: self.used - notes },
                (None, Some(_)) => MissedRecap::NoSummary,
                (None, None) if self.has_no_access() => MissedRecap::NoAccess,
                (None, None) => MissedRecap::NotOpened { waited: self.used },
            }
        }

        /// The log's line for a recap that was read.
        pub(super) fn extracted(&self) -> String {
            format!("extracted after {} s: {}", self.used.as_secs(), self.sweep.unwrap_or_default())
        }

        /// The log's line for one that was not.
        pub(super) fn story(&self) -> String {
            let secs = self.used.as_secs();
            let step = self.step.map(|step| format!(": {step}")).unwrap_or_default();
            let sweep = self.sweep.map(|sweep| format!(": {sweep}")).unwrap_or_default();
            match (self.notes_after, self.opened_after, &self.last_wait) {
                (Some(notes), _, _) => format!("notes shown after {} s, but not all read within {secs} s{sweep}", notes.as_secs()),
                (None, Some(opened), _) => format!("open after {} s, but no AI summary within {secs} s{step}", opened.as_secs()),
                (None, None, Some(place)) => format!("not open within {secs} s, last waiting on {place}"),
                (None, None, None) => format!("not open within {secs} s"),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const POLL: Duration = Duration::from_millis(1500);

        fn secs(value: u64) -> Duration {
            Duration::from_secs(value)
        }

        fn page(json: &str) -> Seen {
            serde_json::from_str(json).unwrap()
        }

        /// Poll every 1.5 s, the page saying `status`, until the read has to do
        /// something else.
        fn run(reading: &mut Reading, status: &str, page: &Seen) -> Turn {
            loop {
                match reading.pass(POLL) {
                    Turn::Poll => reading.observe(status, page),
                    turn => return turn,
                }
            }
        }

        #[test]
        fn a_page_that_keeps_denying_access_ends_the_read_early() {
            let denied = page(r#"{"page":"teams.cloud.microsoft/v2/","signs":["no access"]}"#);
            let mut reading = Reading::unattended(START_WAIT);
            polls(&mut reading, "waiting", 4);
            assert_eq!(run(&mut reading, "waiting", &denied), Turn::TimeUp);
            assert!(reading.used() < secs(20), "{:?}", reading.used());
            assert!(matches!(reading.missed(), MissedRecap::NoAccess));
            // The hidden window need not show itself for it.
            reading.wait_until(START_WAIT);
            assert!(reading.has_no_access());
        }

        #[test]
        fn a_page_that_denies_access_for_a_moment_is_read_on() {
            let denied = page(r#"{"page":"teams.cloud.microsoft/v2/","signs":["no access"]}"#);
            let mut reading = Reading::unattended(UNATTENDED_WAIT);
            for _ in 0..5 {
                for (seen, count) in [(&denied, 4), (&Seen::default(), 1)] {
                    for _ in 0..count {
                        assert_eq!(reading.pass(POLL), Turn::Poll);
                        reading.observe("waiting", seen);
                    }
                }
            }
            assert_eq!(run(&mut reading, "waiting", &Seen::default()), Turn::TimeUp);
            assert!(matches!(reading.missed(), MissedRecap::NotOpened { .. }));
        }

        #[test]
        fn a_recap_someone_asked_for_waits_although_access_is_denied() {
            let denied = page(r#"{"page":"teams.cloud.microsoft/v2/","signs":["no access"]}"#);
            let mut reading = Reading::attended(secs(60));
            assert_eq!(run(&mut reading, "waiting", &denied), Turn::TimeUp);
            assert_eq!(reading.used(), secs(60));
            assert!(matches!(reading.missed(), MissedRecap::NotOpened { .. }));
        }

        fn polls(reading: &mut Reading, status: &str, count: usize) {
            for _ in 0..count {
                assert_eq!(reading.pass(POLL), Turn::Poll);
                reading.observe(status, &Seen::default());
            }
        }

        #[test]
        fn the_first_recap_also_waits_for_teams_to_start_and_later_ones_get_a_minute() {
            assert_eq!(wait_for(0), secs(180));
            assert_eq!(wait_for(1), secs(60));
            assert_eq!(wait_for(29), secs(60));
        }

        #[test]
        fn a_recap_that_does_not_open_ends_after_its_wait() {
            let mut reading = Reading::unattended(secs(60));
            polls(&mut reading, "opening_web", 2);
            assert_eq!(run(&mut reading, "waiting", &Seen::default()), Turn::TimeUp);
            assert_eq!(reading.opened_after(), None);
            assert!(matches!(reading.missed(), MissedRecap::NotOpened { waited } if waited == secs(60)));
            assert_eq!(reading.missed().to_string(), "Teams did not open this recap within 60 seconds.");
            assert_eq!(reading.story(), "not open within 60 s");
        }

        #[test]
        fn a_recap_without_notes_gets_time_to_show_them_however_late_it_opened() {
            for (opens_after_polls, ends_at) in [(6, secs(99)), (30, secs(135))] {
                let mut reading = Reading::unattended(secs(60));
                polls(&mut reading, "waiting", opens_after_polls);
                reading.observe("recap_open", &page(r#"{"status":"recap_open","step":"no AI summary tab"}"#));
                assert_eq!(run(&mut reading, "recap_open", &page(r#"{"step":"Budget with Alex"}"#)), Turn::TimeUp);
                assert_eq!(reading.used(), ends_at);
                assert!(matches!(reading.missed(), MissedRecap::NoSummary));
                assert!(reading.story().ends_with(": no AI summary tab"), "{}", reading.story());
            }
        }

        /// The page of a recap whose reading got `steps` down.
        fn swept(steps: usize) -> Seen {
            page(&format!(
                r#"{{"sweep":{{"notes":80,"tasks":9,"gaps":1,"steps":{steps},"height":36000,"pane":300}}}}"#
            ))
        }

        /// A recap that showed its notes after 13.5 s and got `steps` down.
        fn long_recap(steps: usize) -> Reading {
            let mut reading = Reading::unattended(secs(60));
            polls(&mut reading, "waiting", 5);
            polls(&mut reading, "recap_open", 3);
            for step in 1..=steps {
                assert_eq!(reading.pass(POLL), Turn::Poll, "step {step}");
                reading.observe("collecting_recap", &swept(step));
            }
            reading
        }

        #[test]
        fn a_long_recap_is_read_for_as_long_as_the_script_gets_further() {
            // On 2026-12-24 one was open after 7 s, showed its notes at 11 s,
            // and was still being read when the sync gave it up at 60 s.
            let reading = long_recap(160);
            assert_eq!(
                reading.extracted(),
                "extracted after 252 s: notes=80, tasks=9, gaps=1, 160 steps down 36000 px in a 300 px pane"
            );

            // It does end, and it is not taken for a recap without a summary.
            let mut reading = long_recap(400);
            assert_eq!(reading.pass(POLL), Turn::TimeUp);
            assert_eq!(reading.used(), Duration::from_millis(13_500) + NOTES_WAIT);
            assert_eq!(
                reading.missed().to_string(),
                "Teams showed this recap, but Meetily had not read all of it after 600 seconds."
            );
        }

        #[test]
        fn a_recap_the_script_gets_no_further_in_ends_2_minutes_later() {
            let mut reading = long_recap(40);
            // The pane's height is no progress: Teams may measure its rows anew.
            let taller = page(r#"{"sweep":{"notes":80,"tasks":9,"gaps":1,"steps":40,"height":36200,"pane":300}}"#);
            assert_eq!(run(&mut reading, "collecting_recap", &taller), Turn::TimeUp);
            assert_eq!(reading.used(), secs(72) + STALLED_WAIT);
            assert_eq!(
                reading.story(),
                "notes shown after 13 s, but not all read within 192 s: notes=80, tasks=9, gaps=1, 40 steps down 36200 px in a 300 px pane"
            );
        }

        #[test]
        fn a_sync_starts_a_recap_over_when_the_computer_slept() {
            let mut reading = Reading::unattended(secs(60));
            polls(&mut reading, "waiting", 3);
            // A page that does not answer holds a poll for 10 s; that is no sleep.
            assert_eq!(reading.pass(secs(12)), Turn::Poll);
            assert_eq!(reading.pass(secs(1003)), Turn::Slept);
        }

        #[test]
        fn time_without_a_connection_does_not_count_and_the_link_loads_again() {
            let offline = page(r#"{"page":"chromewebdata/","visibility":"visible","focused":false,"frames":81}"#);
            let mut reading = Reading::unattended(secs(60));
            polls(&mut reading, "waiting", 2);
            reading.observe("waiting", &offline);
            let mut reloads = 0;
            for _ in 0..160 {
                match reading.pass(POLL) {
                    Turn::Reload => reloads += 1,
                    turn => assert_eq!(turn, Turn::Poll),
                }
                reading.observe("waiting", &offline);
            }
            assert_eq!(reading.used(), secs(3), "4 minutes offline used none of the recap's time");
            assert!((20..=24).contains(&reloads), "{reloads} reloads in 240 s");

            // Back online, the recap has the rest of its minute.
            reading.observe("waiting", &Seen::default());
            polls(&mut reading, "waiting", 30);
            polls(&mut reading, "recap_open", 1);
            assert_eq!(reading.opened_after(), Some(Duration::from_millis(49_500)));
        }

        #[test]
        fn a_recap_waits_5_minutes_for_a_connection() {
            let offline = page(r#"{"page":"chromewebdata/"}"#);
            let mut reading = Reading::unattended(secs(60));
            reading.observe("waiting", &offline);
            let mut waited = Duration::ZERO;
            while matches!(reading.pass(POLL), Turn::Poll | Turn::Reload) {
                reading.observe("waiting", &offline);
                waited += POLL;
            }
            assert_eq!(waited + POLL, OFFLINE_WAIT);
            assert_eq!(reading.pass(POLL), Turn::Offline);
            assert!(reading.story().contains("chromewebdata/ (the browser's error page), "), "{}", reading.story());
        }

        #[test]
        fn a_person_waiting_is_never_kept_longer_by_sleep_or_a_lost_connection() {
            let offline = page(r#"{"page":"chromewebdata/"}"#);
            let mut reading = Reading::attended(secs(25));
            assert!(reading.is_attended());
            assert_eq!(run(&mut reading, "waiting", &offline), Turn::TimeUp);
            assert_eq!(reading.used(), Duration::from_millis(25_500));
            // The window then shows, for them to sign in or retry.
            reading.wait_until(reading.used() + secs(300));
            assert_eq!(reading.pass(secs(100)), Turn::Poll);
            assert_eq!(reading.pass(secs(200)), Turn::TimeUp);
        }

        #[test]
        fn a_waiting_page_is_logged_by_host_path_visibility_signs_and_frames() {
            let seen = page(
                r#"{"status":"waiting","page":"login.microsoftonline.com/{id}/oauth2/v2.0/authorize","visibility":"hidden","focused":false,"frames":0,"signs":[]}"#,
            );
            assert_eq!(
                seen.place().as_deref(),
                Some("login.microsoftonline.com/{id}/oauth2/v2.0/authorize, hidden, not focused")
            );
            let mut reading = Reading::unattended(secs(60));
            reading.observe("waiting", &seen);
            assert_eq!(
                reading.story(),
                "not open within 0 s, last waiting on login.microsoftonline.com/{id}/oauth2/v2.0/authorize, hidden, not focused, 0 frames"
            );

            // Only fixed words for visibility and signs, and a page name of
            // bounded length.
            let odd = page(&format!(
                r#"{{"page":"{}","visibility":"prerender <b>","signs":["Budget with Alex","error","no access"]}}"#,
                "a".repeat(300)
            ));
            assert_eq!(
                odd.place(),
                Some(format!("{}, visibility unknown, focus unknown, shows: no access, error", "a".repeat(100)))
            );
            // A script that says nothing about the page leaves the last place.
            let silent = page(r#"{"status":"waiting"}"#);
            assert_eq!(silent.place(), None);
            reading.observe("waiting", &silent);
            assert!(reading.story().contains("last waiting on login.microsoftonline.com"));
        }

        #[test]
        fn every_state_inside_the_recap_counts_as_open() {
            for status in ["recap_open", "collecting_recap", "waiting_tasks", "ready"] {
                let mut reading = Reading::unattended(secs(60));
                assert_eq!(reading.pass(secs(5)), Turn::Poll);
                reading.observe(status, &Seen::default());
                assert_eq!(reading.opened_after(), Some(secs(5)), "{status}");
            }
        }
    }
}

pub fn validate_recap_url(input: &str) -> Result<Url> {
    if input.len() > 8_192 {
        return Err(anyhow!(
            "Teams recap link is too long (maximum 8,192 characters)."
        ));
    }
    let url = Url::parse(input).map_err(|_| anyhow!("Enter a valid Teams meeting recap link."))?;
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    if url.scheme() != "https"
        || !matches!(
            host.as_str(),
            "teams.microsoft.com"
                | "teams.cloud.microsoft"
                | "teams.microsoft.com.mcas.ms"
                | "teams.cloud.microsoft.mcas.ms"
        )
        || url.path() != "/l/meetingrecap"
    {
        return Err(anyhow!(
            "Use a Teams meeting recap sharing link (https://teams.microsoft.com/l/meetingrecap?...)."
        ));
    }
    Ok(url)
}

#[cfg(target_os = "windows")]
pub(crate) mod windows {
    use super::reading::{Reading, Turn, SLEPT_GAP};
    use super::*;
    use ::windows::core::{Interface, PWSTR};
    use serde::Deserialize;
    use std::time::Duration;
    use tauri::{AppHandle, Manager, Runtime, WebviewWindow};
    use tokio::sync::oneshot;
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_18;
    use webview2_com::{
        take_pwstr, CoTaskMemPWSTR, ExecuteScriptCompletedHandler,
        LaunchingExternalUriSchemeEventHandler,
    };

    pub(crate) const SILENT_WAIT: Duration = Duration::from_secs(25);
    pub(crate) const INTERACTIVE_WAIT: Duration = Duration::from_secs(300);
    pub(crate) const POLL_INTERVAL: Duration = Duration::from_millis(1500);

    // Teams renders this view asynchronously. Choose the AI summary tab by
    // role/name, then read only its notes and task rows. A layout change
    // produces "waiting" and ultimately a clear error, never a transcript
    // or unrelated Activity text masquerading as a recap.
    const RECAP_SCRIPT: &str = include_str!("teams_recap.js");

    #[derive(Debug, Deserialize)]
    struct Probe {
        status: String,
        #[serde(default)]
        notes: Vec<String>,
        #[serde(default)]
        tasks: Vec<String>,
        #[serde(flatten)]
        seen: super::reading::Seen,
    }

    /// How polling a recap's page ended.
    enum Polled {
        Read(TeamsRecap),
        TimeUp,
        Slept,
        Offline,
    }

    /// The window's title while a sync reads its recaps.
    const READING_TITLE: &str = "Teams recaps — Meetily is reading them. Leave this window open.";

    pub(crate) async fn block_desktop_handoff<R: Runtime>(window: &WebviewWindow<R>) -> Result<()> {
        let (sender, receiver) = oneshot::channel::<Result<(), String>>();
        window
            .with_webview(move |webview| {
                let outcome = (|| -> ::windows::core::Result<()> {
                    let core = unsafe { webview.controller().CoreWebView2()? };
                    let core18: ICoreWebView2_18 = core.cast()?;
                    let handler =
                        LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
                            if let Some(args) = args {
                                let mut uri = PWSTR::null();
                                unsafe { args.Uri(&mut uri)? };
                                let uri = take_pwstr(uri);
                                let scheme = uri.split(':').next().unwrap_or("");
                                if super::super::sharepoint::is_teams_app_scheme(scheme) {
                                    unsafe { args.SetCancel(true)? };
                                    log::info!(
                                        "Blocked Teams desktop-app handoff during recap import ({scheme})"
                                    );
                                } else {
                                    // Not blocked: a sign-in may need its app.
                                    // The scheme alone, as links can hold tokens.
                                    log::info!("The Teams window opened another app ({scheme})");
                                }
                            }
                            Ok(())
                        }));
                    let mut token = 0;
                    unsafe { core18.add_LaunchingExternalUriScheme(&handler, &mut token)? };
                    Ok(())
                })()
                .map_err(|error| error.to_string());
                let _ = sender.send(outcome);
            })
            .map_err(|e| anyhow!("Could not configure the Teams WebView2 window: {e}"))?;
        tokio::time::timeout(Duration::from_secs(10), receiver)
            .await
            .map_err(|_| anyhow!("Timed out configuring the Teams WebView2 window."))?
            .map_err(|_| anyhow!("The Teams WebView2 window closed during setup."))?
            .map_err(|e| anyhow!("Could not block Teams desktop-app handoff: {e}"))
    }

    pub(crate) async fn execute_script<R: Runtime>(window: &WebviewWindow<R>, script: &str) -> Result<String> {
        let (sender, receiver) = oneshot::channel::<Result<String, String>>();
        let script = script.to_owned();
        window
            .with_webview(move |webview| {
                let core = unsafe { webview.controller().CoreWebView2() };
                match core {
                    Ok(core) => {
                        let handler = ExecuteScriptCompletedHandler::create(Box::new(
                            move |error_code, result| {
                                let value = error_code
                                    .map(|()| result)
                                    .map_err(|error| format!("WebView2 script failed: {error}"));
                                let _ = sender.send(value);
                                Ok(())
                            },
                        ));
                        let wide = CoTaskMemPWSTR::from(script.as_str());
                        if let Err(error) =
                            unsafe { core.ExecuteScript(*wide.as_ref().as_pcwstr(), &handler) }
                        {
                            // The callback is not invoked if ExecuteScript itself fails.
                            // The receiver's closed channel reports that failure below.
                            log::warn!("Teams recap WebView2 script could not start: {error}");
                        }
                    }
                    Err(error) => {
                        let _ = sender.send(Err(format!("WebView2 is unavailable: {error}")));
                    }
                }
            })
            .map_err(|e| anyhow!("Could not access the Teams WebView2 window: {e}"))?;

        match tokio::time::timeout(Duration::from_secs(10), receiver).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(error))) => Err(anyhow!(error)),
            Ok(Err(_)) => Err(anyhow!("Teams WebView2 did not return a script result.")),
            Err(_) => Err(anyhow!("Timed out reading the Teams recap page.")),
        }
    }

    fn format_recap(probe: Probe) -> Result<TeamsRecap> {
        let mut markdown = String::new();
        if !probe.notes.is_empty() {
            markdown.push_str("## Meeting notes\n\n");
            for note in probe.notes {
                markdown.push_str(note.trim_end());
                markdown.push('\n');
            }
        }
        if !probe.tasks.is_empty() {
            if !markdown.is_empty() {
                markdown.push('\n');
            }
            markdown.push_str("## Follow-up tasks\n\n");
            for task in probe.tasks {
                markdown.push_str(task.trim());
                markdown.push('\n');
            }
        }
        if markdown.trim().is_empty() {
            return Err(anyhow!(
                "The Teams AI summary contained no meeting notes or tasks."
            ));
        }
        Ok(TeamsRecap { markdown })
    }

    /// How long Teams may stay on its app-choice page, or show notes without
    /// their tasks, before a read fails.
    const STUCK_AFTER: Duration = Duration::from_secs(45);

    async fn poll<R: Runtime>(
        window: &WebviewWindow<R>,
        source_url: &Url,
        navigation: &mut navigation::Navigation,
        reading: &mut Reading,
    ) -> Result<Polled> {
        let mut launcher_since = None;
        let mut tasks_since = None;
        let mut previous_state = String::new();
        let mut last_poll = tokio::time::Instant::now();
        loop {
            let now = tokio::time::Instant::now();
            match reading.pass(now - last_poll) {
                Turn::Poll => {}
                Turn::Reload => window.navigate(source_url.clone())?,
                Turn::TimeUp => return Ok(Polled::TimeUp),
                Turn::Slept => return Ok(Polled::Slept),
                Turn::Offline => return Ok(Polled::Offline),
            }
            last_poll = now;
            if window.url().is_err() {
                return Err(anyhow!(
                    "The Teams recap window was closed. Retry the import when ready."
                ));
            }
            if let Ok(raw) = execute_script(window, RECAP_SCRIPT).await {
                if let Ok(probe) = serde_json::from_str::<Probe>(&raw) {
                    // Only fixed state names, and for a waiting page its host and
                    // path: never page text, queries or titles.
                    let status = match probe.status.as_str() {
                        "ready" => "ready",
                        "launcher" => "launcher",
                        "opening_web" => "opening_web",
                        "signed_in_chat" => "signed_in_chat",
                        "waiting_tasks" => "waiting_tasks",
                        "collecting_recap" => "collecting_recap",
                        "recap_open" => "recap_open",
                        _ => "waiting",
                    };
                    let place = if status == "waiting" { probe.seen.place() } else { None };
                    let state = match (&place, probe.seen.step()) {
                        (Some(place), _) => format!("{status} on {place}"),
                        (None, Some(step)) => format!("{status}, {step}"),
                        (None, None) => status.to_owned(),
                    };
                    if state != previous_state {
                        match probe.seen.frames().filter(|_| place.is_some()) {
                            Some(frames) => log::info!("Teams recap state: {state}, {frames} frames"),
                            None => log::info!("Teams recap state: {state}"),
                        }
                        previous_state = state;
                    }
                    reading.observe(status, &probe.seen);
                    match navigation.observe(status, reading.used().as_millis() as u64) {
                        navigation::Action::RetryLink => {
                            log::info!(
                                "Teams recap: retrying original link after sign-in restored a chat"
                            );
                            if reading.is_attended() {
                                window.set_title("Teams recap — reopening requested meeting")?;
                                window.show()?;
                            }
                            window.navigate(source_url.clone())?;
                        }
                        navigation::Action::ReportWrongPage => {
                            log::info!("Teams recap state: wrong_page_after_retry");
                            return Err(anyhow!(
                                "Teams signed in but opened a chat instead of the requested meeting recap, even after reopening the link. No recap was imported. Check that this link opens the correct recap in Teams on the web, then retry the link in Meetily."
                            ));
                        }
                        navigation::Action::Wait => {}
                    }
                    if status == "ready" {
                        log::info!("Teams recap {}", reading.extracted());
                        return format_recap(probe).map(Polled::Read);
                    }
                    if status == "waiting_tasks" {
                        let since = *tasks_since.get_or_insert(reading.used());
                        if reading.used() - since > STUCK_AFTER {
                            return Err(anyhow!("Teams meeting notes loaded, but its Follow-up tasks section could not be read. No partial recap was saved. Open Follow-up tasks in the recap window and retry."));
                        }
                    } else {
                        tasks_since = None;
                    }
                    if status == "launcher" || status == "opening_web" {
                        let since = *launcher_since.get_or_insert(reading.used());
                        if reading.used() - since > STUCK_AFTER {
                            return Err(anyhow!(
                                "Teams stayed on its app-choice page. Select the web/browser option in Meetily's sign-in window, not the Teams desktop app, then retry."
                            ));
                        }
                    } else {
                        launcher_since = None;
                    }
                }
            }
            tokio::time::sleep(POLL_INTERVAL).await;
        }
    }

    /// The hidden window every Teams flow here uses, on the shared profile,
    /// with the desktop app hand-off blocked before any Teams page loads.
    /// Callers hold `AUTH_FLOW_LOCK` for as long as it is open.
    pub(crate) async fn open_window<R: Runtime>(app: &AppHandle<R>, url: &Url) -> Result<WebviewWindow<R>> {
        let data_dir = crate::storage::webview_dir();
        let window =
            super::super::sharepoint::create_auth_window_deferred(app, url, &data_dir).await?;
        if let Err(error) = block_desktop_handoff(&window).await {
            let _ = window.close();
            return Err(error);
        }
        Ok(window)
    }

    /// Read the one recap a user asked for. The window appears when the hidden
    /// phase finds nothing, so the user can sign in.
    pub async fn extract<R: Runtime>(app: &AppHandle<R>, url: &Url) -> Result<TeamsRecap> {
        // The same lock and profile protect the existing SharePoint cookie
        // flow from a competing Teams window destroying its auth webview.
        let _auth_flow = super::super::sharepoint::AUTH_FLOW_LOCK.lock().await;
        let window = open_window(app, url).await?;

        let result = async {
            window.navigate(url.clone())?;
            let mut navigation = navigation::Navigation::default();
            let mut reading = Reading::attended(SILENT_WAIT);
            if let Polled::Read(recap) = poll(&window, url, &mut navigation, &mut reading).await? {
                return Ok(recap);
            }
            window.set_title("Teams recap — sign in and open the requested AI summary")?;
            window.show()?;
            window.set_focus()?;
            reading.wait_until(reading.used() + INTERACTIVE_WAIT);
            match poll(&window, url, &mut navigation, &mut reading).await? {
                Polled::Read(recap) => Ok(recap),
                _ => Err(anyhow!(
                    "Teams did not show an AI summary for this link. Sign in if prompted, then check that the recap's AI summary tab is available."
                )),
            }
        }
        .await;
        let _ = window.close();
        result
    }

    /// A sync's one Teams window: it reads the Recap app's list, then the
    /// recaps one after another, so Teams starts and signs in once per sync.
    /// Dropping it closes the window.
    pub(crate) struct RecapReader<R: Runtime> {
        window: WebviewWindow<R>,
        reads: usize,
        /// Whether a recap has opened in this window yet.
        opened_any: bool,
        /// Held while the window is open: every Teams and SharePoint flow
        /// uses its profile.
        _auth_flow: tokio::sync::MutexGuard<'static, ()>,
    }

    impl<R: Runtime> RecapReader<R> {
        pub(crate) async fn open(app: &AppHandle<R>) -> Result<Self> {
            let auth_flow = super::super::sharepoint::AUTH_FLOW_LOCK.lock().await;
            // Names the window only: it opens on about:blank.
            let teams = Url::parse(crate::audio::teams_recap_list::TEAMS_WEB_URL).expect("constant URL");
            let window = open_window(app, &teams).await?;
            Ok(Self { window, reads: 0, opened_any: false, _auth_flow: auth_flow })
        }

        /// Read the Recap app's list in this window. It shows itself when the
        /// list is not read while hidden, so the user can pick their account,
        /// and the recaps are then read where they signed in.
        pub(crate) async fn list(
            &self,
            since: chrono::DateTime<chrono::Utc>,
        ) -> Result<crate::audio::teams_recap_list::RecapListing> {
            crate::audio::teams_recap_list::windows::list_in(&self.window, since, false).await
        }

        /// Read one recap, giving up on it when its time is up. A recap the
        /// computer slept through starts over.
        pub(crate) async fn read(&mut self, url: &Url) -> std::result::Result<TeamsRecap, MissedRecap> {
            let wait = super::reading::wait_for(self.reads);
            if self.reads == 0 {
                let _ = self.window.set_title(READING_TITLE);
            }
            self.reads += 1;
            loop {
                if let Some(result) = self.attempt(url, wait).await {
                    return result;
                }
                log::info!("Teams recap: the computer slept, so this recap starts over");
            }
        }

        /// Open a recap and read it, or `None` if the computer slept meanwhile.
        /// If the window is hidden and no recap has opened in it yet, it shows
        /// itself after [`SILENT_WAIT`], as the list does.
        async fn attempt(&mut self, url: &Url, wait: Duration) -> Option<std::result::Result<TeamsRecap, MissedRecap>> {
            let leaving = tokio::time::Instant::now();
            if let Err(error) = self.leave_page().await {
                return (leaving.elapsed() < SLEPT_GAP).then_some(Err(MissedRecap::Failed(error)));
            }
            if let Err(error) = self.window.navigate(url.clone()) {
                return Some(Err(MissedRecap::Failed(error.into())));
            }
            let mut navigation = navigation::Navigation::default();
            let shows_itself = matches!(self.window.is_visible(), Ok(false)) && !self.opened_any;
            let mut reading = Reading::unattended(if shows_itself { SILENT_WAIT } else { wait });
            let mut result = poll(&self.window, url, &mut navigation, &mut reading).await;
            if shows_itself && matches!(result, Ok(Polled::TimeUp)) && !reading.has_no_access() {
                if reading.opened_after().is_none() {
                    log::info!(
                        "Teams recap: showing the window, no recap opened in {} s while it was hidden",
                        reading.used().as_secs()
                    );
                    let _ = self.window.show();
                }
                reading.wait_until(wait);
                result = poll(&self.window, url, &mut navigation, &mut reading).await;
            }
            if reading.opened_after().is_some() {
                self.opened_any = true;
            }
            match result {
                Ok(Polled::Read(recap)) => {
                    // A recap that was read needs nothing from them, and a
                    // long sync would pile them up over the user's screen.
                    super::super::sharepoint::close_popups(self.window.app_handle());
                    Some(Ok(recap))
                }
                Ok(Polled::Slept) => None,
                Ok(Polled::Offline) => Some(Err(MissedRecap::Offline)),
                Ok(Polled::TimeUp) => {
                    log::info!("Teams recap: {}", reading.story());
                    Some(Err(reading.missed()))
                }
                Err(error) => Some(Err(MissedRecap::Failed(error))),
            }
        }

        /// Go to an empty page and wait until the previous recap's page is
        /// gone, so a poll that runs before the next recap loads cannot read
        /// the previous one in its place.
        async fn leave_page(&self) -> Result<()> {
            self.window.navigate(Url::parse("about:blank").expect("constant URL"))?;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while tokio::time::Instant::now() < deadline {
                if execute_script(&self.window, "location.href").await.ok().as_deref() == Some("\"about:blank\"") {
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(anyhow!("The Teams window did not leave the previous recap's page."))
        }
    }

    impl<R: Runtime> Drop for RecapReader<R> {
        fn drop(&mut self) {
            let _ = self.window.close();
        }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use windows::RecapReader;

/// Elsewhere there is no WebView2 window to read recaps in.
#[cfg(not(target_os = "windows"))]
pub(crate) struct RecapReader<R: tauri::Runtime>(std::marker::PhantomData<fn() -> R>);

#[cfg(not(target_os = "windows"))]
impl<R: tauri::Runtime> RecapReader<R> {
    pub(crate) async fn open(_app: &tauri::AppHandle<R>) -> Result<Self> {
        Err(anyhow!(WINDOWS_ONLY))
    }

    pub(crate) async fn list(
        &self,
        _since: chrono::DateTime<chrono::Utc>,
    ) -> Result<crate::audio::teams_recap_list::RecapListing> {
        Err(anyhow!(WINDOWS_ONLY))
    }

    pub(crate) async fn read(&mut self, _url: &Url) -> std::result::Result<TeamsRecap, MissedRecap> {
        Err(MissedRecap::Failed(anyhow!(WINDOWS_ONLY)))
    }
}

/// Read one recap the user asked for: the window appears if Teams needs them.
/// A sync reads its recaps through [`RecapReader`] instead.
pub async fn extract_teams_recap<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    source_url: &str,
) -> Result<TeamsRecap> {
    let url = validate_recap_url(source_url)?;
    #[cfg(target_os = "windows")]
    {
        windows::extract(app, &url).await
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (app, url);
        Err(anyhow!(WINDOWS_ONLY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_meeting_recap_links() {
        assert!(
            validate_recap_url("https://teams.microsoft.com/l/meetingrecap?threadId=test").is_ok()
        );
        assert!(validate_recap_url(
            "https://teams.microsoft.com.mcas.ms/l/meetingrecap?threadId=test"
        )
        .is_ok());
        assert!(validate_recap_url("https://teams.microsoft.com/v2/").is_err());
        assert!(validate_recap_url("https://evil.example/l/meetingrecap").is_err());
        assert!(validate_recap_url("http://teams.microsoft.com/l/meetingrecap").is_err());
    }

    #[test]
    fn recap_link_and_recording_link_share_one_identity() {
        let direct = "https://contoso-my.sharepoint.com/personal/jdoe/Documents/Recordings/Weekly sync-20260721_100221-Meeting Recording.mp4";
        let encoded = "https://Contoso-my.sharepoint.com/personal/jdoe/Documents/Recordings/Weekly%20sync-20260721_100221-Meeting%20Recording.mp4?tempauth=abc";
        let recap = format!(
            "https://teams.microsoft.com/l/meetingrecap?threadId=19%3Ameeting&fileUrl={}",
            url::form_urlencoded::byte_serialize(encoded.as_bytes()).collect::<String>()
        );
        let stream = "https://contoso-my.sharepoint.com/personal/jdoe/_layouts/15/stream.aspx?id=%2Fpersonal%2Fjdoe%2FDocuments%2FRecordings%2FWeekly%20sync-20260721_100221-Meeting%20Recording.mp4";
        let key = meeting_identity_key(direct);
        assert_eq!(
            key,
            "contoso-my.sharepoint.com/personal/jdoe/documents/recordings/weekly sync-20260721_100221-meeting recording.mp4"
        );
        assert_eq!(meeting_identity_key(encoded), key);
        assert_eq!(meeting_identity_key(&recap), key);
        assert_eq!(meeting_identity_key(stream), key);
    }

    /// JavaScript's `encodeURIComponent`, which `teams_recap_list.js` applies
    /// to every value of the links it builds.
    fn encode_uri_component(value: &str) -> String {
        value
            .bytes()
            .map(|byte| match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' => (byte as char).to_string(),
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => (byte as char).to_string(),
                _ => format!("%{byte:02X}"),
            })
            .collect()
    }

    /// A link as `teams_recap_list.js` builds it from a Recap app row whose
    /// `recommendationData.url` is `file`: the Share button's keys in its
    /// order, `fileUrl` with Office's `?web=1`, on the list page's host.
    fn listed_link(host: &str, file: &str) -> String {
        let occurrence = "040000008200E00074C5B7101A82E00807EA0B05000000000000000000000000000000001000000000112233445566778899AABBCCDDEEFF";
        let series = format!("{}00000000{}", &occurrence[..32], &occurrence[40..]);
        let file_url = format!("{file}?web=1");
        let params = [
            ("driveId", "b!drive"),
            ("driveItemId", "01ITEM"),
            ("sitePath", file),
            ("fileUrl", file_url.as_str()),
            ("iCalUid", occurrence),
            ("masterICalUid", series.as_str()),
            ("threadId", "19:meeting_abc@thread.v2"),
            ("organizerId", "org-1"),
            ("callId", "call-1"),
            ("threadType", "meeting"),
            ("meetingType", "Recurring"),
            ("subType", "RecapSharingLink_RecapCore"),
            ("recapType", "ODSPTranscript"),
        ];
        let query: Vec<String> = params
            .iter()
            .map(|(key, value)| format!("{key}={}", encode_uri_component(value)))
            .collect();
        format!("https://{host}/l/meetingrecap?{}", query.join("&"))
    }

    #[test]
    fn a_link_built_from_a_recap_app_row_keys_and_dates_on_its_recording() {
        let dir = "https://contoso-my.sharepoint.com/personal/jdoe_contoso_com/Documents/Recordings";
        // (as the row writes the file, as SharePoint lists it, its title)
        let files = [
            (
                format!("{dir}/Weekly%20sync-20261105_133311-Meeting%20Recording.mp4"),
                format!("{dir}/Weekly sync-20261105_133311-Meeting Recording.mp4"),
                "Weekly sync",
            ),
            (
                format!("{dir}/Revisi%C3%B3n%20semanal-20261105_133311-Grabaci%C3%B3n%20de%20la%20reuni%C3%B3n.mp4"),
                format!("{dir}/Revisión semanal-20261105_133311-Grabación de la reunión.mp4"),
                "Revisión semanal",
            ),
        ];
        for (row_file, listed_file, title) in &files {
            for host in ["teams.cloud.microsoft", "teams.microsoft.com"] {
                let link = listed_link(host, row_file);
                assert!(validate_recap_url(&link).is_ok(), "{link}");
                assert_eq!(link_kind(&link), LinkKind::RecapOfFile);
                assert_eq!(meeting_identity_key(&link), meeting_identity_key(listed_file));
                assert_eq!(meeting_identity_key(&link), meeting_identity_key(row_file));
                let metadata = recording_metadata(&Url::parse(&link).unwrap()).expect("the file name's stamp");
                assert_eq!(metadata.title, *title);
                assert_eq!(metadata.recorded_at, "2026-11-05T13:33:11");
            }
        }
    }

    #[test]
    fn a_listed_link_to_a_utc_stamped_file_keys_on_it_without_a_local_time() {
        // A recording in the user's own OneDrive carries a UTC stamp, which is
        // not the local time `recorded_at` means; the sync passes the row's
        // start time instead.
        let file = "https://contoso-my.sharepoint.com/personal/jdoe_contoso_com/Documents/Recordings/Weekly%20sync-20261105_233029UTC-Meeting%20Recording.mp4";
        let link = listed_link("teams.cloud.microsoft", file);
        assert_eq!(meeting_identity_key(&link), meeting_identity_key(file));
        assert_eq!(recording_metadata(&Url::parse(&link).unwrap()), None);
    }

    #[test]
    fn recap_link_without_file_url_keys_on_itself() {
        let a = "https://teams.microsoft.com/l/meetingrecap?threadId=19%3Aabc&organizerId=1";
        let b = "https://teams.microsoft.com/l/meetingrecap?threadId=19%3Aabc&organizerId=2";
        assert_eq!(meeting_identity_key(a), meeting_identity_key(&format!(" {a} ")));
        assert_ne!(meeting_identity_key(a), meeting_identity_key(b));
        assert_eq!(meeting_identity_key("not a url"), "not a url");
    }

    #[test]
    fn a_link_says_whether_it_is_a_file_or_a_recap_and_whether_that_names_one() {
        let file = "https://c-my.sharepoint.com/personal/j/Documents/Recordings/S-20261102_100000-Meeting%20Recording.mp4";
        assert_eq!(link_kind(file), LinkKind::File);
        assert_eq!(
            link_kind("https://c-my.sharepoint.com/personal/j/_layouts/15/stream.aspx?id=%2Fa%2FS.mp4"),
            LinkKind::File
        );
        assert_eq!(
            link_kind("https://teams.microsoft.com/l/meetingrecap?threadId=19%3Ax&fileUrl=https%3A%2F%2Fc.sharepoint.com%2FS.mp4%3Fweb%3D1"),
            LinkKind::RecapOfFile
        );
        assert_eq!(link_kind("https://teams.microsoft.com/l/meetingrecap?threadId=19%3Ax"), LinkKind::RecapWithoutFile);
        assert_eq!(
            link_kind("https://teams.microsoft.com/l/meetingrecap?threadId=19%3Ax&fileUrl="),
            LinkKind::RecapWithoutFile
        );
    }

    #[test]
    fn the_parts_of_a_long_recording_share_one_whole_recording_key() {
        let whole = |link: &str| whole_recording_key(&meeting_identity_key(link)).to_owned();
        let dir = "https://c-my.sharepoint.com/personal/j/Documents/Recordings";
        let first = whole(&format!("{dir}/Workshop-20261016_150059-Meeting%20Recording.mp4"));
        assert_eq!(first, "c-my.sharepoint.com/personal/j/documents/recordings/workshop-20261016_150059");
        assert_eq!(whole(&format!("{dir}/Workshop-20261016_150059-Meeting%20Recording%202.mp4")), first);
        assert_eq!(whole(&format!("{dir}/Workshop-20261016_150059-Meeting%20Transcript.mp4")), first);
        let recap = "https://teams.microsoft.com/l/meetingrecap?fileUrl=https%3A%2F%2Fc-my.sharepoint.com%2Fpersonal%2Fj%2FDocuments%2FRecordings%2FWorkshop-20261016_150059-Meeting%20Recording%202.mp4%3Fweb%3D1";
        assert_eq!(whole(recap), first);

        assert_ne!(whole(&format!("{dir}/Workshop-20261017_150059-Meeting%20Recording.mp4")), first);
        // Not the Teams form: the key stays whole.
        for key in ["h/a/meeting recording.mp4", "h/a/x-meeting recording notes.mp4", "teams.microsoft.com/l/meetingrecap?threadid=1"] {
            assert_eq!(whole_recording_key(key), key);
        }
        // The title may hold the words too; the last occurrence decides.
        assert_eq!(
            whole_recording_key("h/a/review-meeting recording rules-20261016_150059-meeting transcript.mp4"),
            "h/a/review-meeting recording rules-20261016_150059"
        );
    }

    #[test]
    fn a_spanish_recording_keys_and_dates_like_an_english_one() {
        let dir = "https://c-my.sharepoint.com/personal/j/Documents/Recordings";
        // As SharePoint lists the path, and as the recap's Share button encodes it.
        let raw = format!("{dir}/Revisión semanal-20261105_133311-Grabación de la reunión.mp4");
        let encoded = format!(
            "{dir}/Revisi%C3%B3n%20semanal-20261105_133311-Grabaci%C3%B3n%20de%20la%20reuni%C3%B3n.mp4"
        );
        let recap = format!(
            "https://teams.microsoft.com/l/meetingrecap?threadId=19%3Ax&fileUrl={}",
            url::form_urlencoded::byte_serialize(format!("{encoded}?web=1").as_bytes()).collect::<String>()
        );
        let key = meeting_identity_key(&raw);
        assert_eq!(meeting_identity_key(&encoded), key);
        assert_eq!(meeting_identity_key(&recap), key);
        assert_eq!(
            whole_recording_key(&key),
            "c-my.sharepoint.com/personal/j/documents/recordings/revisión semanal-20261105_133311"
        );

        let read = recording_metadata(&Url::parse(&recap).unwrap()).unwrap();
        assert_eq!(read.title, "Revisión semanal");
        assert_eq!(read.recorded_at, "2026-11-05T13:33:11");
    }
}
