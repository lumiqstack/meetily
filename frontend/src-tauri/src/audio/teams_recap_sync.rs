//! Pull every Copilot recap the Teams Recap app lists into Meetily and the
//! Obsidian vault, one button press at a time. Each recap is keyed on the
//! recording it belongs to (see `teams_recap::meeting_identity_key`), so a
//! recap never creates a second meeting or a second note, and a content hash
//! per key turns an unchanged recap into a skip instead of a rewrite. A recap
//! a sync has read a day or more after its meeting is not opened again.
//!
//! A sync opens one WebView2 window, `teams_recap::RecapReader`. There it
//! reads the Recap app's ("Meeting Recaps") Home list through
//! `teams_recap_list`, which is where Teams may ask the user to pick their
//! account, and then every listed recap. So Teams starts and signs in once per
//! sync. Rows listed without a recap link count as not ready.
//!
//! When Teams still has no recap a day after a meeting, or does not open it,
//! the sync imports the meeting's transcript instead, and the pipeline
//! summarizes it like any other. A recap that appears later attaches to that
//! meeting.
//!
//! A recap Teams says the user has no access to, such as one of a meeting
//! another organization held, is no failure. Without a transcript to import
//! either, later syncs leave it out until the user looks back.

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use log::{info, warn};
use crate::audio::sharepoint_transcript::{MeetingFile, TranscriptFetcher};
use crate::database::repositories::meeting_sources::MeetingSource;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_store::StoreExt;

const SYNC_STORE_FILE: &str = "teams_recap_sync.json";
const SYNC_STORE_KEY: &str = "state";
const LAST_LISTING_KEY: &str = "lastListing";
/// How far back the first sync reaches when the user has not chosen a date.
const DEFAULT_BACKFILL_DAYS: i64 = 30;
/// A recap appears hours after a meeting and Teams may finish generating one
/// days later, so each sync lists this much of the previous window again. It
/// retries the recaps that were not ready, and opens again the ones it holds
/// from a read too soon after their meeting (see [`FINAL_AFTER_HOURS`]).
const OVERLAP_DAYS: i64 = 7;
/// A recap a sync read this long after its meeting started is taken as final:
/// later syncs list it but do not open it, which takes about 33 s a recap. On
/// 2026-11-07 a sync opened again the 23 recaps it held, for 13 of its 18
/// minutes, and none showed a change since the sync 13 hours before.
const FINAL_AFTER_HOURS: i64 = 24;
/// How long after its meeting a recap Teams had none for is still looked for,
/// once Meetily holds the meeting anyway. Each look takes about 2 minutes.
const LATE_RECAP_DAYS: i64 = 7;
pub const PROGRESS_EVENT: &str = "teams-recap-sync-progress";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedRecap {
    pub meeting_id: String,
    /// RFC 3339, when the recap was last written.
    pub imported_at: String,
    /// SHA-256 of the recap markdown last written, hex.
    pub content_hash: String,
    /// RFC 3339, when a sync last read the recap. Records written before this
    /// was kept have none, and `imported_at` stands in.
    #[serde(default)]
    pub read_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamsRecapSyncState {
    /// `YYYY-MM-DD` the first sync starts from. Unset means
    /// [`DEFAULT_BACKFILL_DAYS`] before the first sync.
    #[serde(default)]
    pub since_date: Option<String>,
    /// RFC 3339 start time of the last completed sync.
    #[serde(default)]
    pub last_sync_date: Option<String>,
    /// `YYYY-MM-DD` the next sync reaches back to, for recaps that earlier
    /// syncs missed. A completed sync clears it.
    #[serde(default)]
    pub look_back_to: Option<String>,
    /// RFC 3339 start of the oldest meeting whose transcript the last complete
    /// sync could not read, so the next one lists it again.
    #[serde(default)]
    pub retry_from: Option<String>,
    /// Identity key -> what was written for it.
    #[serde(default)]
    pub imported: HashMap<String, ImportedRecap>,
    /// Identity key -> the meeting that stands in for a recap Teams had none
    /// of: made from the transcript, or in Meetily already. Its recap moves the
    /// key to `imported`.
    #[serde(default)]
    pub without_recap: HashMap<String, StandIn>,
    /// Identity key -> RFC 3339, when Teams last denied access to the recap of
    /// a meeting that has no other source here.
    #[serde(default)]
    pub no_access: HashMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandIn {
    pub meeting_id: String,
    /// RFC 3339, when Teams last showed that it has no recap.
    #[serde(default)]
    pub checked_at: Option<String>,
}

/// What the settings panel shows.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamsRecapSyncStateView {
    /// The date chosen for the next sync: where the first one starts, or how
    /// far a later one looks back.
    pub since_date: Option<String>,
    pub last_sync_date: Option<String>,
    pub known_recaps: usize,
    /// The Recap app can be read on this platform.
    pub available: bool,
    /// The line beside the buttons, once the list has been read.
    pub last_listing: Option<LastListingView>,
}

/// The list as the last check or sync read it. Stored apart from
/// [`TeamsRecapSyncState`]: reading the list never moves the scan window or
/// changes the known recaps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastListing {
    /// RFC 3339, when the list was read.
    pub read_at: String,
    /// RFC 3339 start of the scan window it was read for.
    pub window_start: String,
    /// Recaps listed with a link.
    pub listed: usize,
    /// Identity keys of the listed recaps whose link is valid, to count the
    /// synced ones.
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub rows_without_link: usize,
    /// Why the list was not read, when it was not.
    #[serde(default)]
    pub error: Option<String>,
    /// The oldest slot the list reached, when it stopped before the window
    /// start with rows possibly left unread.
    #[serde(default)]
    pub ended_early_at: Option<String>,
}

impl LastListing {
    fn from_listing(
        read_at: DateTime<Utc>,
        window_start: DateTime<Utc>,
        listing: &super::teams_recap_list::RecapListing,
    ) -> Self {
        // The same key the sync records an import under.
        let keys = listing
            .candidates
            .iter()
            .filter_map(|candidate| crate::audio::teams_recap::validate_recap_url(&candidate.recap_url).ok())
            .map(|url| crate::audio::teams_recap::meeting_identity_key(url.as_str()))
            .collect();
        Self {
            read_at: read_at.to_rfc3339(),
            window_start: window_start.to_rfc3339(),
            listed: listing.candidates.len(),
            keys,
            rows_without_link: listing.rows_without_link,
            error: listing.error.clone(),
            ended_early_at: listing
                .end
                .filter(|end| end.may_be_short())
                .and(listing.oldest_row.clone()),
        }
    }

    /// Counted against the meetings synced so far, with a recap or without, so
    /// a sync after the check moves its recaps from pending to synced.
    fn view(&self, state: &TeamsRecapSyncState) -> LastListingView {
        let synced = self
            .keys
            .iter()
            .filter(|key| state.imported.contains_key(*key) || state.without_recap.contains_key(*key))
            .count();
        let no_access = self.keys.iter().filter(|key| state.no_access.contains_key(*key)).count();
        LastListingView {
            read_at: self.read_at.clone(),
            window_start: self.window_start.clone(),
            listed: self.listed,
            synced,
            no_access,
            pending: self.listed.saturating_sub(synced + no_access),
            not_ready: self.rows_without_link,
            error: self.error.clone(),
            ended_early_at: self.ended_early_at.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LastListingView {
    pub read_at: String,
    pub window_start: String,
    pub listed: usize,
    /// Listed recaps a sync has already saved.
    pub synced: usize,
    /// Listed recaps Teams gives the user no access to.
    pub no_access: usize,
    /// Listed recaps the next sync would save.
    pub pending: usize,
    /// Listed meetings without a recap link yet.
    pub not_ready: usize,
    pub error: Option<String>,
    pub ended_early_at: Option<String>,
}

/// One meeting row the Recap app lists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecapCandidate {
    pub recap_url: String,
    pub title: String,
    /// When the meeting started, as the list shows it (RFC 3339 when known).
    pub started_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecapSyncFailure {
    pub title: String,
    pub error: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecapSyncReport {
    pub scanned: usize,
    pub new: usize,
    pub updated: usize,
    pub skipped: usize,
    /// Held from a read at least [`FINAL_AFTER_HOURS`] after their meeting,
    /// so not opened.
    pub kept: usize,
    pub not_ready: usize,
    /// Meetings without a recap, imported from their transcript.
    pub transcripts: usize,
    /// Meetings without a recap that Meetily held already.
    pub covered: usize,
    /// Recaps Teams gives the user no access to, and with no transcript either.
    pub no_access: usize,
    pub failed: Vec<RecapSyncFailure>,
    /// Recaps left for the next sync because the connection to Teams was lost.
    pub unread: usize,
    /// Titles of recaps imported as their own meeting although a live
    /// recording overlaps them in time without being confirmed as the same.
    pub possible_duplicates: Vec<String>,
    pub meetings_folder: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncProgress<'a> {
    done: usize,
    total: usize,
    current_title: &'a str,
}

#[derive(Debug, PartialEq)]
enum Outcome {
    New { possible_duplicate: bool },
    Updated,
    Skipped,
    /// Held from a read at least [`FINAL_AFTER_HOURS`] after its meeting, so
    /// not opened.
    Kept,
    NotReady,
    /// Teams has no recap, so the meeting was made from its transcript.
    Transcript { possible_duplicate: bool },
    /// Teams has no recap, and Meetily holds the meeting already.
    Covered,
    /// Teams gives the user no access to the recap.
    NoAccess,
    /// Teams did not open the recap in time. The sync tries it once more after
    /// the others, then counts it failed with this message.
    NotOpened(String),
    /// The recap's page did not load. Tried once more too, unless the sync ends
    /// for lack of a connection.
    Offline(String),
    Failed(String),
}

impl Outcome {
    /// For the log, which never names the meeting.
    fn label(&self) -> &'static str {
        match self {
            Outcome::New { .. } => "new",
            Outcome::Updated => "updated",
            Outcome::Skipped => "unchanged",
            Outcome::Kept => "kept, not opened",
            Outcome::NotReady => "not ready",
            Outcome::Transcript { .. } => "no recap, transcript imported",
            Outcome::Covered => "no recap, meeting already here",
            Outcome::NoAccess => "no access",
            Outcome::NotOpened(_) => "not open",
            Outcome::Offline(_) => "no connection",
            Outcome::Failed(_) => "failed",
        }
    }
}

// ---------------------------------------------------------------------------
// State store
// ---------------------------------------------------------------------------

fn load_state<R: Runtime>(app: &AppHandle<R>) -> TeamsRecapSyncState {
    let Ok(store) = app.store(SYNC_STORE_FILE) else {
        return TeamsRecapSyncState::default();
    };
    store
        .get(SYNC_STORE_KEY)
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// Load-modify-save under one lock: the sync loop and the settings panel
/// both write, and each save rewrites the whole record.
static STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn update_state<R: Runtime>(
    app: &AppHandle<R>,
    modify: impl FnOnce(&mut TeamsRecapSyncState),
) -> Result<()> {
    let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = load_state(app);
    modify(&mut state);
    let store = app
        .store(SYNC_STORE_FILE)
        .map_err(|e| anyhow!("Could not open the recap sync store: {e}"))?;
    store.set(
        SYNC_STORE_KEY,
        serde_json::to_value(&state).context("Could not serialize recap sync state")?,
    );
    store
        .save()
        .map_err(|e| anyhow!("Could not persist the recap sync store: {e}"))
}

fn load_last_listing<R: Runtime>(app: &AppHandle<R>) -> Option<LastListing> {
    let store = app.store(SYNC_STORE_FILE).ok()?;
    store
        .get(LAST_LISTING_KEY)
        .and_then(|value| serde_json::from_value(value).ok())
}

/// Keep what the list showed for the line beside the buttons. A failure costs
/// only that line, so it is logged instead of failing the check or sync.
fn record_listing<R: Runtime>(app: &AppHandle<R>, last: &LastListing) {
    let saved = (|| -> Result<()> {
        let _guard = STATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let store = app
            .store(SYNC_STORE_FILE)
            .map_err(|e| anyhow!("Could not open the recap sync store: {e}"))?;
        store.set(
            LAST_LISTING_KEY,
            serde_json::to_value(last).context("Could not serialize the list result")?,
        );
        store
            .save()
            .map_err(|e| anyhow!("Could not persist the recap sync store: {e}"))
    })();
    if let Err(e) = saved {
        warn!("[recap-sync] could not record the list result: {e}");
    }
}

fn parse_since_date(value: &str) -> Result<NaiveDate> {
    NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .map_err(|_| anyhow!("Enter the since date as YYYY-MM-DD."))
}

/// Where this sync starts reading: the previous sync's start minus the
/// overlap, or the look-back date if that is earlier. The first sync starts
/// at the chosen since date, else at the default backfill.
fn scan_window_start(state: &TeamsRecapSyncState, now: DateTime<Utc>) -> DateTime<Utc> {
    let midnight = |date: &Option<String>| {
        let date = parse_since_date(date.as_deref()?).ok()?;
        Some(date.and_hms_opt(0, 0, 0).expect("midnight exists").and_utc())
    };
    if let Some(last) = state
        .last_sync_date
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
    {
        let overlap = last.with_timezone(&Utc) - Duration::days(OVERLAP_DAYS);
        // A transcript that stays out of reach is not asked for forever. The
        // list goes by calendar slot, which can be earlier than the recording.
        let retry = crate::summary::commands::listed_instant(state.retry_from.as_deref())
            .map(|start| (start - Duration::days(1)).max(now - Duration::days(DEFAULT_BACKFILL_DAYS)));
        return [midnight(&state.look_back_to), retry].into_iter().flatten().fold(overlap, DateTime::min);
    }
    midnight(&state.since_date).unwrap_or(now - Duration::days(DEFAULT_BACKFILL_DAYS))
}

impl TeamsRecapSyncState {
    /// The date the user chose for the next sync.
    fn chosen_date(&mut self) -> &mut Option<String> {
        if self.last_sync_date.is_some() {
            &mut self.look_back_to
        } else {
            &mut self.since_date
        }
    }

    /// Whether the next sync skips this recap because Teams gave the user no
    /// access to it. Looking back asks Teams again.
    fn leaves_out(&self, key: &str) -> bool {
        self.look_back_to.is_none() && self.no_access.contains_key(key)
    }

    /// A sync that started at `started_at` read its whole window, except for
    /// transcripts of meetings from `retry_from` on.
    fn complete(&mut self, started_at: DateTime<Utc>, retry_from: Option<DateTime<Utc>>) {
        self.retry_from = retry_from.map(|start| start.to_rfc3339());
        self.last_sync_date = Some(started_at.to_rfc3339());
        self.look_back_to = None;
    }
}

fn content_hash(markdown: &str) -> String {
    let digest = Sha256::digest(markdown.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Whether the sync keeps its copy of a listed recap without opening it: a
/// sync read it at least [`FINAL_AFTER_HOURS`] after its meeting started, and
/// the meeting needs no new date, which takes writing the recap again. A recap
/// listed without a start is always opened.
fn keeps_unopened(held: Option<&ImportedRecap>, listed_start: Option<&str>, needs_redate: bool) -> bool {
    if needs_redate {
        return false;
    }
    let (Some(entry), Some(start)) = (held, crate::summary::commands::listed_instant(listed_start)) else {
        return false;
    };
    let read_at = entry.read_at.as_deref().unwrap_or(&entry.imported_at);
    DateTime::parse_from_rfc3339(read_at)
        .is_ok_and(|read| read.with_timezone(&Utc) - start >= Duration::hours(FINAL_AFTER_HOURS))
}

/// Whether enough time has passed since a meeting to take a missing recap for
/// one that is not coming. A meeting without a known start may just have ended.
fn recap_is_overdue(start: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    start.is_some_and(|start| now - start >= Duration::hours(FINAL_AFTER_HOURS))
}

/// Whether Teams may still name the file of a recap that it lists with the
/// file's ids alone, as it does soon after a meeting. The name changes the
/// recap's identity, so a recap read before then would be saved again.
fn awaits_file_link(candidate: &RecapCandidate, now: DateTime<Utc>) -> bool {
    let start = meeting_start(candidate);
    start.is_some()
        && !recap_is_overdue(start, now)
        && crate::audio::teams_recap::unnamed_file_ids(&candidate.recap_url).is_some()
}

/// Whether a sync looked for the recap this meeting stands in for long enough
/// after it took place. A meeting listed without a start is always looked for.
fn is_final_stand_in(held: Option<&StandIn>, listed_start: Option<&str>) -> bool {
    let checked = held
        .and_then(|held| held.checked_at.as_deref())
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok());
    let (Some(checked), Some(start)) = (checked, crate::summary::commands::listed_instant(listed_start)) else {
        return false;
    };
    checked.with_timezone(&Utc) - start >= Duration::days(LATE_RECAP_DAYS)
}

/// A recap Teams opened without an AI summary may still be in the works, so it
/// stays unrecorded and the next sync retries it. One that did not open gets
/// another read this sync. Any other miss failed, and the report says why.
fn missed_outcome(missed: crate::audio::teams_recap::MissedRecap) -> Outcome {
    use crate::audio::teams_recap::MissedRecap;
    match missed {
        MissedRecap::NoSummary => Outcome::NotReady,
        MissedRecap::NoAccess => Outcome::NoAccess,
        missed @ MissedRecap::NotOpened { .. } => Outcome::NotOpened(missed.to_string()),
        missed @ MissedRecap::Offline => Outcome::Offline(missed.to_string()),
        missed => Outcome::Failed(missed.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Listing
// ---------------------------------------------------------------------------

/// The Recap app can only be read through the Windows WebView2 profile.
pub const fn sync_available() -> bool {
    cfg!(target_os = "windows")
}

// ---------------------------------------------------------------------------
// Sync loop
// ---------------------------------------------------------------------------

static SYNC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How a recap ends whose stand-in the user deleted: a late recap must not
/// bring the meeting back. `None` when the recap may be written.
async fn settled_by_deletion(pool: &sqlx::SqlitePool, stand_in: Option<&StandIn>) -> Option<Outcome> {
    use crate::database::repositories::meeting::MeetingsRepository;
    let meeting_id = &stand_in?.meeting_id;
    match MeetingsRepository::get_meeting_metadata(pool, meeting_id).await {
        Ok(Some(_)) => None,
        Ok(None) => Some(Outcome::Covered),
        Err(e) => Some(Outcome::Failed(format!("Failed to load meeting {meeting_id}: {e}"))),
    }
}

async fn import_candidate<R: Runtime>(
    app: &AppHandle<R>,
    pool: &sqlx::SqlitePool,
    known: &TeamsRecapSyncState,
    candidate: &RecapCandidate,
    reader: &mut crate::audio::teams_recap::RecapReader<R>,
) -> Outcome {
    let validated = match crate::audio::teams_recap::validate_recap_url(&candidate.recap_url) {
        Ok(url) => url,
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    let source_url = validated.as_str();
    let key = crate::audio::teams_recap::meeting_identity_key(source_url);
    let recording = crate::audio::teams_recap::recording_metadata(&validated);
    let listed_start = candidate.started_at.as_deref();
    let seen_before = known.imported.get(&key);
    if seen_before.is_none() && is_final_stand_in(known.without_recap.get(&key), listed_start) {
        return Outcome::Covered;
    }
    if known.leaves_out(&key) {
        return Outcome::NoAccess;
    }
    if seen_before.is_none() && awaits_file_link(candidate, Utc::now()) {
        return Outcome::NotReady;
    }
    let stand_in = known.without_recap.get(&key).filter(|_| seen_before.is_none());
    if let Some(settled) = settled_by_deletion(pool, stand_in).await {
        return settled;
    }
    // A recap the sync holds is written again, unchanged, when its meeting is
    // not dated by the recap's row, so the meeting and its note move to when it
    // took place.
    let needs_redate = match seen_before {
        Some(entry) => {
            match crate::summary::commands::recap_meeting_needs_redate(pool, &entry.meeting_id, listed_start).await {
                Ok(needs) => needs,
                Err(e) => return Outcome::Failed(e),
            }
        }
        None => false,
    };
    if keeps_unopened(seen_before, listed_start, needs_redate) {
        return Outcome::Kept;
    }

    let recap = match reader.read(&validated).await {
        Ok(recap) => recap,
        Err(missed) => return missed_outcome(missed),
    };
    let read_at = Utc::now().to_rfc3339();
    let markdown = crate::summary::commands::recap_markdown_with_source(&recap.markdown, source_url);
    let hash = content_hash(&markdown);
    if !needs_redate && seen_before.is_some_and(|entry| entry.content_hash == hash) {
        // When this read happened decides whether the next sync opens it.
        if let Err(e) = update_state(app, |state| {
            if let Some(entry) = state.imported.get_mut(&key) {
                entry.read_at = Some(read_at);
            }
        }) {
            warn!("[recap-sync] could not record when the recap was read: {e}");
        }
        return Outcome::Skipped;
    }

    // Again, because the read can take minutes.
    if let Some(settled) = settled_by_deletion(pool, stand_in).await {
        return settled;
    }
    let persisted = match crate::summary::commands::persist_recap_from_link(
        app,
        pool,
        candidate.title.clone(),
        source_url,
        recording.as_ref().map(|metadata| metadata.recorded_at.as_str()),
        listed_start,
        &markdown,
    )
    .await
    {
        Ok(persisted) => persisted,
        Err(e) => return Outcome::Failed(e),
    };

    if let Err(e) = update_state(app, |state| {
        state.without_recap.remove(&key);
        state.no_access.remove(&key);
        state.imported.insert(
            key,
            ImportedRecap {
                meeting_id: persisted.meeting_id.clone(),
                imported_at: Utc::now().to_rfc3339(),
                content_hash: hash,
                read_at: Some(read_at),
            },
        );
    }) {
        warn!("[recap-sync] could not record recap import: {e}");
    }
    written_outcome(seen_before.is_some(), &persisted)
}

/// Imports one listed recap. The sync's reads Teams; tests stand in for it.
trait RecapImporter {
    /// Before each recap: how many recaps already have their outcome.
    fn starting(&mut self, _settled: usize, _total: usize, _candidate: &RecapCandidate) {}
    async fn import(&mut self, candidate: &RecapCandidate) -> Outcome;
    /// Whether the meeting's transcript should stand in for a recap that ended
    /// like this.
    fn wants_transcript(&self, _candidate: &RecapCandidate, _missed: &Outcome) -> bool {
        false
    }
}

/// Reads each recap in the sync's Teams window and reports progress.
struct WindowImporter<'a, R: Runtime> {
    app: &'a AppHandle<R>,
    pool: &'a sqlx::SqlitePool,
    known: &'a TeamsRecapSyncState,
    reader: &'a mut crate::audio::teams_recap::RecapReader<R>,
}

impl<R: Runtime> RecapImporter for WindowImporter<'_, R> {
    fn starting(&mut self, settled: usize, total: usize, candidate: &RecapCandidate) {
        let _ = self.app.emit(
            PROGRESS_EVENT,
            SyncProgress { done: settled, total, current_title: &candidate.title },
        );
    }

    async fn import(&mut self, candidate: &RecapCandidate) -> Outcome {
        import_candidate(self.app, self.pool, self.known, candidate, &mut *self.reader).await
    }

    fn wants_transcript(&self, candidate: &RecapCandidate, missed: &Outcome) -> bool {
        lacks_recap(self.known, candidate, missed, Utc::now())
    }
}

/// When a listed meeting took place: by its row, else by its file's stamp.
fn meeting_start(candidate: &RecapCandidate) -> Option<DateTime<Utc>> {
    crate::summary::commands::listed_instant(candidate.started_at.as_deref()).or_else(|| {
        let link = crate::audio::teams_recap::validate_recap_url(&candidate.recap_url).ok()?;
        let recording = crate::audio::teams_recap::recording_metadata(&link)?;
        Some(crate::audio::import::resolve_meeting_date("", None, Some(&recording.recorded_at)))
    })
}

/// Whether Teams has no recap to give for a listed meeting: it opened without
/// one, or did not open, although it is overdue. A recap the sync holds from an
/// earlier read is not missing, and one it leaves out was settled before.
fn lacks_recap(known: &TeamsRecapSyncState, candidate: &RecapCandidate, missed: &Outcome, now: DateTime<Utc>) -> bool {
    use crate::audio::teams_recap::{meeting_identity_key, validate_recap_url};
    if !matches!(missed, Outcome::NotReady | Outcome::NoAccess | Outcome::NotOpened(_)) {
        return false;
    }
    let Ok(link) = validate_recap_url(&candidate.recap_url) else {
        return false;
    };
    let key = meeting_identity_key(link.as_str());
    !known.imported.contains_key(&key) && !known.leaves_out(&key) && recap_is_overdue(meeting_start(candidate), now)
}

/// A sync ends when this many recaps in a row found no connection, after a
/// quarter of an hour. One alone may have a link that never loads, which must
/// not keep the ones after it from being read.
const OFFLINE_IN_A_ROW: usize = 3;

/// How many recaps in a row found no connection, counting this one.
fn offline_in_a_row(before: usize, outcome: &Outcome) -> usize {
    match outcome {
        Outcome::Offline(_) => before + 1,
        // Not opened, so it says nothing about the connection.
        Outcome::Kept | Outcome::Covered | Outcome::NoAccess => before,
        _ => 0,
    }
}

/// Import every candidate in order, then once more each one that did not open.
/// On 2026-11-07 the first 7 recaps of a sync never opened and the 23 after
/// them all did. Without a connection it stops, and the recaps that have no
/// outcome yet count as unread. Returns the recaps whose meeting's transcript
/// should be read instead, not yet in the report, with how each one ended.
async fn import_all<'a>(
    candidates: &'a [RecapCandidate],
    importer: &mut impl RecapImporter,
    report: &mut RecapSyncReport,
) -> Vec<(&'a RecapCandidate, Outcome)> {
    let total = candidates.len();
    let mut settled = 0;
    let mut offline = 0;
    let mut not_opened = Vec::new();
    let mut without_recap = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        importer.starting(settled, total, candidate);
        info!("[recap-sync] recap {}/{total}", index + 1);
        let outcome = importer.import(candidate).await;
        info!("[recap-sync] recap {}/{total}: {}", index + 1, outcome.label());
        offline = offline_in_a_row(offline, &outcome);
        if offline == OFFLINE_IN_A_ROW {
            report.unread = total - settled - without_recap.len();
            return without_recap;
        }
        if matches!(outcome, Outcome::NotOpened(_) | Outcome::Offline(_)) {
            not_opened.push(candidate);
        } else if importer.wants_transcript(candidate, &outcome) {
            without_recap.push((candidate, outcome));
        } else {
            settled += 1;
            report.tally(&candidate.title, outcome);
        }
    }
    let retries = not_opened.len();
    for (index, candidate) in not_opened.into_iter().enumerate() {
        importer.starting(settled, total, candidate);
        info!("[recap-sync] retry {}/{retries}", index + 1);
        let outcome = importer.import(candidate).await;
        info!("[recap-sync] retry {}/{retries}: {}", index + 1, outcome.label());
        offline = offline_in_a_row(offline, &outcome);
        if offline == OFFLINE_IN_A_ROW {
            report.unread = total - settled - without_recap.len();
            return without_recap;
        }
        if importer.wants_transcript(candidate, &outcome) {
            without_recap.push((candidate, outcome));
        } else {
            settled += 1;
            report.tally(&candidate.title, outcome);
        }
    }
    without_recap
}

/// Settle a meeting Teams has no recap for: Meetily holds it already, or its
/// transcript becomes the meeting. Without a transcript the recap ends as it
/// did. Call only once the sync's Teams window is closed.
async fn import_without_recap<R: Runtime>(
    app: &AppHandle<R>,
    pool: &sqlx::SqlitePool,
    known: &TeamsRecapSyncState,
    candidate: &RecapCandidate,
    missed: Outcome,
    transcripts: &mut TranscriptFetcher<'_, R>,
) -> Outcome {
    use crate::audio::teams_recap;
    use crate::summary::commands::{find_meeting_without_recap, recap_meeting_date, MeetingWithoutRecap};

    let link = match teams_recap::validate_recap_url(&candidate.recap_url) {
        Ok(link) => link,
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    let key = teams_recap::meeting_identity_key(link.as_str());
    // A recap that did not open may still exist, so only one that opened
    // without a summary or that Teams keeps from the user counts as looked for.
    let checked_at = matches!(missed, Outcome::NotReady | Outcome::NoAccess).then(|| Utc::now().to_rfc3339());
    let hold = |meeting_id: String| {
        if let Err(e) = update_state(app, |state| {
            state.no_access.remove(&key);
            let held = state.without_recap.entry(key.clone()).or_default();
            held.meeting_id = meeting_id;
            held.checked_at = checked_at.or(held.checked_at.take());
        }) {
            warn!("[recap-sync] could not record a meeting without a recap: {e}");
        }
    };
    // Also when the meeting was deleted since: a sync does not bring it back.
    if let Some(held) = known.without_recap.get(&key) {
        hold(held.meeting_id.clone());
        return Outcome::Covered;
    }

    let Some(_claim) = crate::audio::sharepoint_sync::claim_recording(link.as_str()) else {
        return transcript_failure(&missed, &anyhow!("Meetily is importing its recording now."));
    };
    let file = MeetingFile::from_recap_link(&link);
    let recording = teams_recap::recording_metadata(&link);
    let recorded_at = recording.as_ref().map(|metadata| metadata.recorded_at.as_str());
    let listed_start = candidate.started_at.as_deref();
    let held_before = match MeetingSource::find_meeting_by_identity(pool, &key).await {
        Ok(held) => held.is_some(),
        Err(e) => return Outcome::Failed(format!("Failed to check for an existing meeting: {e}")),
    };
    let possible_duplicate =
        match find_meeting_without_recap(pool, &candidate.title, link.as_str(), recorded_at, listed_start).await {
            Ok(MeetingWithoutRecap::Held(meeting_id)) => {
                // With its transcript here, the recording need not be imported.
                let transcribed = crate::database::repositories::meeting::MeetingsRepository::
                    get_meeting_transcripts_paginated(pool, &meeting_id, 1, 0)
                    .await
                    .is_ok_and(|(_, total)| total > 0);
                if let Some(file) = file.filter(|_| transcribed) {
                    crate::audio::sharepoint_sync::mark_imported_public(app, file.url.as_str());
                }
                hold(meeting_id);
                return Outcome::Covered;
            }
            // Imported once and in no meeting now: the user deleted it. A
            // meeting that just gave the recording up for another is not that.
            Ok(MeetingWithoutRecap::New { .. })
                if !held_before
                    && file.as_ref().is_some_and(|file| {
                        crate::audio::sharepoint_sync::is_marked_imported(app, file.url.as_str())
                    }) =>
            {
                return Outcome::Covered;
            }
            Ok(MeetingWithoutRecap::New { possible_duplicate }) => possible_duplicate,
            Err(e) => return Outcome::Failed(e),
        };

    let Some(file) = file else {
        info!("[recap-sync] no recap, and the link does not say where the transcript is");
        leave_out(app, &key, &missed);
        return missed;
    };
    let transcript = match transcripts.fetch(&file).await {
        Ok(Some(transcript)) => transcript,
        Ok(None) => {
            info!("[recap-sync] no recap, and SharePoint has no transcript either");
            leave_out(app, &key, &missed);
            return missed;
        }
        Err(e) => return transcript_failure(&missed, &e),
    };
    let saved = crate::audio::import::save_teams_transcript(
        app,
        crate::audio::import::TeamsTranscript {
            title: &candidate.title,
            url: file.url.as_str(),
            created_at: recap_meeting_date(&candidate.title, recorded_at, listed_start),
            cues: &transcript.cues,
            raw: &transcript.raw,
            file_name: transcript.file_name,
        },
        None,
    )
    .await;
    match saved {
        Ok(saved) => {
            hold(saved.meeting_id.clone());
            // Or the next SharePoint scan would import the recording as well.
            crate::audio::sharepoint_sync::mark_imported_public(app, file.url.as_str());
            crate::api::emit_meetings_changed(app, &saved.meeting_id);
            crate::pipeline::wake();
            Outcome::Transcript { possible_duplicate }
        }
        Err(e) => transcript_failure(&missed, &e),
    }
}

/// Remember a recap the user has no access to, so later syncs leave it out.
fn leave_out<R: Runtime>(app: &AppHandle<R>, key: &str, missed: &Outcome) {
    if *missed != Outcome::NoAccess {
        return;
    }
    if let Err(e) = update_state(app, |state| {
        state.no_access.insert(key.to_owned(), Utc::now().to_rfc3339());
    }) {
        warn!("[recap-sync] could not record a recap without access: {e}");
    }
}

/// Neither the recap nor the transcript could be had, with both reasons.
fn transcript_failure(missed: &Outcome, error: &anyhow::Error) -> Outcome {
    let recap = match missed {
        Outcome::NotOpened(why) => why.as_str(),
        Outcome::NoAccess => "Teams says you have no access to this recap.",
        _ => "Teams has no recap of this meeting.",
    };
    Outcome::Failed(format!("{recap} Its transcript was not imported either: {error:#}"))
}

/// Whether the scan window may move on. A sync that read no recap learned
/// nothing, and may have misread the list, so moving on could lose the rest of
/// the first sync's backfill for good. Recaps kept unopened and meetings
/// without a recap do not count: if Teams stopped opening recaps, moving on
/// could lose the new ones that failed.
fn read_any_recap(report: &RecapSyncReport) -> bool {
    report.new + report.updated + report.skipped > 0
}

/// How a written recap counts: "updated" when it replaced something, whether an
/// earlier copy of itself or the meeting's own summary.
fn written_outcome(
    seen_before: bool,
    persisted: &crate::summary::commands::ImportedRecapFromLinkResponse,
) -> Outcome {
    if seen_before || persisted.replaced_summary {
        Outcome::Updated
    } else {
        Outcome::New { possible_duplicate: persisted.possible_duplicate }
    }
}

impl RecapSyncReport {
    fn tally(&mut self, title: &str, outcome: Outcome) {
        match outcome {
            Outcome::New { possible_duplicate } => {
                self.new += 1;
                if possible_duplicate {
                    self.possible_duplicates.push(title.to_owned());
                }
            }
            Outcome::Updated => self.updated += 1,
            Outcome::Skipped => self.skipped += 1,
            Outcome::Kept => self.kept += 1,
            Outcome::NotReady => self.not_ready += 1,
            Outcome::Transcript { possible_duplicate } => {
                self.transcripts += 1;
                if possible_duplicate {
                    self.possible_duplicates.push(title.to_owned());
                }
            }
            Outcome::Covered => self.covered += 1,
            Outcome::NoAccess => self.no_access += 1,
            Outcome::NotOpened(error) | Outcome::Offline(error) | Outcome::Failed(error) => {
                warn!("[recap-sync] {title}: {error}");
                self.failed.push(RecapSyncFailure { title: title.to_owned(), error });
            }
        }
    }
}

/// Run one sync: list recaps from the scan window, import each, record the
/// window. Re-running converges: every imported recap is in the store
/// before the next one starts, and unchanged recaps are skipped.
pub async fn sync_recaps<R: Runtime>(app: &AppHandle<R>) -> Result<RecapSyncReport, String> {
    let Ok(_running) = SYNC_LOCK.try_lock() else {
        return Err("A Teams recap sync is already running.".into());
    };
    let vault_path = crate::summary::commands::require_obsidian_vault(app).await?;
    let meetings_folder = crate::obsidian::meetings_path(&vault_path)
        .to_string_lossy()
        .to_string();

    let started_at = Utc::now();
    let state = load_state(app);
    let since = scan_window_start(&state, started_at);
    info!("[recap-sync] listing recaps since {}", since.to_rfc3339());
    // One Teams window for the whole sync. It reads the list first, which is
    // where Teams may ask the user to pick their account, and then every
    // recap, so they are read where the user signed in. On 2026-11-07 a second
    // hidden window opened after the list did not open a recap for 10 minutes.
    let mut reader = crate::audio::teams_recap::RecapReader::open(app).await.map_err(|e| {
        let error = format!("Could not open the Teams window for the recaps: {e}");
        warn!("[recap-sync] {error}");
        error
    })?;
    let listing = reader.list(since).await.map_err(|e| e.to_string())?;
    record_listing(app, &LastListing::from_listing(Utc::now(), since, &listing));
    if let Some(error) = &listing.error {
        return Err(error.clone());
    }

    let app_state = app.state::<crate::state::AppState>();
    let pool = app_state.db_manager.pool();
    let mut report = RecapSyncReport {
        scanned: listing.candidates.len() + listing.rows_without_link,
        // A listed meeting with no recap link yet is retried next sync.
        not_ready: listing.rows_without_link,
        meetings_folder,
        ..Default::default()
    };
    // Oldest first so a sync interrupted midway leaves a contiguous prefix.
    let mut ordered = listing.candidates;
    ordered.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    let total = ordered.len();
    let mut importer = WindowImporter { app, pool, known: &state, reader: &mut reader };
    let without_recap = import_all(&ordered, &mut importer, &mut report).await;
    // The transcripts need the profile this window holds.
    drop(reader);
    let mut transcripts = TranscriptFetcher::new(app);
    let settled = total - without_recap.len();
    let mut retry_from: Option<DateTime<Utc>> = None;
    for (index, (candidate, missed)) in without_recap.into_iter().enumerate() {
        let outcome = if report.unread > 0 {
            missed
        } else {
            let _ = app.emit(
                PROGRESS_EVENT,
                SyncProgress { done: settled + index, total, current_title: &candidate.title },
            );
            import_without_recap(app, pool, &state, candidate, missed, &mut transcripts).await
        };
        info!("[recap-sync] without a recap {}: {}", index + 1, outcome.label());
        if matches!(outcome, Outcome::Failed(_)) {
            retry_from = [retry_from, meeting_start(candidate)].into_iter().flatten().min();
        }
        report.tally(&candidate.title, outcome);
    }
    let _ = app.emit(PROGRESS_EVENT, SyncProgress { done: total, total, current_title: "" });

    if report.unread > 0 {
        info!("[recap-sync] no connection to Teams, so the sync ends and the scan window stays where it was");
    } else if !read_any_recap(&report) {
        info!("[recap-sync] no recap was read, so the scan window stays where it was");
    } else if let Err(e) = update_state(app, |state| state.complete(started_at, retry_from)) {
        warn!("[recap-sync] could not persist last sync date: {e}");
    }
    info!(
        "[recap-sync] scanned {} new {} updated {} skipped {} kept {} not ready {} transcripts {} already here {} no access {} failed {} unread {}",
        report.scanned,
        report.new,
        report.updated,
        report.skipped,
        report.kept,
        report.not_ready,
        report.transcripts,
        report.covered,
        report.no_access,
        report.failed.len(),
        report.unread
    );
    Ok(report)
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn sync_teams_recaps_command<R: Runtime>(app: AppHandle<R>) -> Result<RecapSyncReport, String> {
    sync_recaps(&app).await
}

#[tauri::command]
pub async fn get_teams_recap_sync_state_command<R: Runtime>(
    app: AppHandle<R>,
) -> Result<TeamsRecapSyncStateView, String> {
    let mut state = load_state(&app);
    let last_listing = load_last_listing(&app).map(|last| last.view(&state));
    Ok(TeamsRecapSyncStateView {
        since_date: state.chosen_date().take(),
        last_sync_date: state.last_sync_date,
        known_recaps: state.imported.len(),
        available: sync_available(),
        last_listing,
    })
}

#[tauri::command]
pub async fn set_teams_recap_sync_prefs_command<R: Runtime>(
    app: AppHandle<R>,
    since_date: Option<String>,
) -> Result<(), String> {
    let since_date = match since_date.as_deref().map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => Some(parse_since_date(value).map_err(|e| e.to_string())?.to_string()),
        None => None,
    };
    update_state(&app, |state| *state.chosen_date() = since_date).map_err(|e| e.to_string())
}

/// The raw candidate list, without importing anything. For checking the
/// listing against Teams and for the QA doc. Like a sync, it records what the
/// list showed for the line beside the buttons.
#[tauri::command]
pub async fn teams_recap_list_debug_command<R: Runtime>(
    app: AppHandle<R>,
) -> Result<RecapListDebug, String> {
    let Ok(_running) = SYNC_LOCK.try_lock() else {
        return Err("A Teams recap sync is already running.".into());
    };
    let state = load_state(&app);
    let since = scan_window_start(&state, Utc::now());
    let listing = super::teams_recap_list::list_recaps(&app, since, true).await.map_err(|e| {
        warn!("[recap-sync] list check failed: {e:#}");
        e.to_string()
    })?;
    record_listing(&app, &LastListing::from_listing(Utc::now(), since, &listing));
    let probe_file = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Could not resolve app data directory: {e}"))?
        .join(PROBE_FILE);
    let json = serde_json::to_string_pretty(&listing).map_err(|e| e.to_string())?;
    std::fs::write(&probe_file, json)
        .map_err(|e| format!("Could not write {}: {e}", probe_file.display()))?;
    info!(
        "[recap-sync] list check: {} recaps, {} rows without a link, probe saved",
        listing.candidates.len(),
        listing.rows_without_link
    );
    Ok(RecapListDebug {
        candidates: listing.candidates,
        rows_without_link: listing.rows_without_link,
        page_url: listing.page_url,
        error: listing.error,
        probe_file: probe_file.to_string_lossy().to_string(),
    })
}

/// Written next to the app's data by the list check, for reading the Meet
/// app's layout on the machine that ran it. It holds meeting titles and page
/// text, so it stays local.
const PROBE_FILE: &str = "teams_recap_list_probe.json";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecapListDebug {
    pub candidates: Vec<RecapCandidate>,
    pub rows_without_link: usize,
    pub page_url: Option<String>,
    pub error: Option<String>,
    pub probe_file: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn first_sync_defaults_to_thirty_days_back() {
        let now = at("2026-11-02T10:00:00Z");
        assert_eq!(scan_window_start(&TeamsRecapSyncState::default(), now), at("2026-10-03T10:00:00Z"));
    }

    #[test]
    fn chosen_since_date_wins_until_a_sync_has_run() {
        let state = TeamsRecapSyncState { since_date: Some("2026-09-01".into()), ..Default::default() };
        assert_eq!(scan_window_start(&state, at("2026-11-02T10:00:00Z")), at("2026-09-01T00:00:00Z"));
        let bad = TeamsRecapSyncState { since_date: Some("September".into()), ..Default::default() };
        assert_eq!(scan_window_start(&bad, at("2026-11-02T10:00:00Z")), at("2026-10-03T10:00:00Z"));
    }

    #[test]
    fn later_syncs_overlap_the_previous_window() {
        let state = TeamsRecapSyncState {
            since_date: Some("2026-01-01".into()),
            last_sync_date: Some("2026-10-30T08:00:00+00:00".into()),
            ..Default::default()
        };
        assert_eq!(scan_window_start(&state, at("2026-11-02T10:00:00Z")), at("2026-10-23T08:00:00Z"));
    }

    #[test]
    fn a_look_back_date_widens_the_next_sync_and_only_that_one() {
        let now = at("2026-12-26T10:00:00Z");
        let mut state = TeamsRecapSyncState {
            since_date: Some("2026-10-09".into()),
            last_sync_date: Some("2026-12-24T21:26:04+00:00".into()),
            ..Default::default()
        };
        // Where the first sync started says nothing about the next one.
        assert_eq!(*state.chosen_date(), None);
        *state.chosen_date() = Some("2026-12-01".into());
        assert_eq!(state.since_date.as_deref(), Some("2026-10-09"));
        assert_eq!(scan_window_start(&state, now), at("2026-12-01T00:00:00Z"));
        // It never narrows the window.
        *state.chosen_date() = Some("2026-12-23".into());
        assert_eq!(scan_window_start(&state, now), at("2026-12-17T21:26:04Z"));

        *state.chosen_date() = Some("2026-12-01".into());
        state.complete(now, None);
        assert_eq!(scan_window_start(&state, now), at("2026-12-19T10:00:00Z"));
    }

    #[test]
    fn a_meeting_whose_transcript_failed_is_listed_again_for_30_days() {
        let mut state = TeamsRecapSyncState::default();
        state.complete(at("2026-12-26T10:00:00Z"), Some(at("2026-12-02T15:00:00Z")));
        // A day earlier, as the list goes by calendar slot.
        assert_eq!(scan_window_start(&state, at("2026-12-27T10:00:00Z")), at("2026-12-01T15:00:00Z"));
        assert_eq!(*state.chosen_date(), None, "it is not a date the user chose");
        // Past 30 days, younger ones that failed too are still listed.
        assert_eq!(scan_window_start(&state, at("2027-01-05T10:00:00Z")), at("2026-12-06T10:00:00Z"));
        state.complete(at("2026-12-27T10:00:00Z"), None);
        assert_eq!(scan_window_start(&state, at("2026-12-27T11:00:00Z")), at("2026-12-20T10:00:00Z"));
    }

    #[test]
    fn a_meeting_that_needed_no_read_does_not_hide_a_lost_connection() {
        assert_eq!(offline_in_a_row(2, &Outcome::Covered), 2);
        assert_eq!(offline_in_a_row(2, &Outcome::NotReady), 0);
    }

    #[test]
    fn the_first_syncs_date_is_the_one_it_starts_from() {
        let mut state = TeamsRecapSyncState::default();
        *state.chosen_date() = Some("2026-12-01".into());
        assert_eq!(scan_window_start(&state, at("2026-12-26T10:00:00Z")), at("2026-12-01T00:00:00Z"));
        assert_eq!(state.look_back_to, None);
    }

    #[test]
    fn since_date_must_be_a_calendar_date() {
        assert_eq!(parse_since_date(" 2026-02-28 ").unwrap().to_string(), "2026-02-28");
        assert!(parse_since_date("2026-02-30").is_err());
        assert!(parse_since_date("28/02/2026").is_err());
    }

    #[test]
    fn unchanged_markdown_hashes_the_same_and_edits_do_not() {
        assert_eq!(content_hash("- a\n"), content_hash("- a\n"));
        assert_ne!(content_hash("- a\n"), content_hash("- b\n"));
        assert_eq!(content_hash("").len(), 64);
    }

    fn read_at(when: &str) -> ImportedRecap {
        ImportedRecap { read_at: Some(when.into()), ..Default::default() }
    }

    #[test]
    fn a_recap_read_a_day_after_its_meeting_is_kept_unopened() {
        let start = Some("2026-11-05T19:33:55.000Z");
        assert!(keeps_unopened(Some(&read_at("2026-11-06T19:33:55+00:00")), start, false), "24 h after");
        assert!(keeps_unopened(Some(&read_at("2026-11-06T14:00:00-06:00")), start, false), "24 h 26 min after");
        assert!(!keeps_unopened(Some(&read_at("2026-11-06T13:00:00-06:00")), start, false), "23 h 26 min after");
        assert!(!keeps_unopened(None, start, false), "a recap the sync does not hold");
        let late = read_at("2026-11-08T09:00:00Z");
        assert!(!keeps_unopened(Some(&late), start, true), "its meeting needs a new date");
        assert!(!keeps_unopened(Some(&late), None, false), "listed without a start");
        assert!(!keeps_unopened(Some(&late), Some("Thursday"), false));
        assert!(!keeps_unopened(Some(&read_at("soon")), start, false));
    }

    #[test]
    fn a_record_without_a_read_time_goes_by_when_it_was_written() {
        // Records written before read times were kept.
        let entry = ImportedRecap { imported_at: "2026-11-07T19:00:00+00:00".into(), ..Default::default() };
        assert!(keeps_unopened(Some(&entry), Some("2026-11-06T16:00:00Z"), false));
        assert!(!keeps_unopened(Some(&entry), Some("2026-11-07T09:00:00Z"), false));
        // The last read decides, not the import.
        let reread = ImportedRecap { read_at: Some("2026-11-08T10:00:00+00:00".into()), ..entry };
        assert!(keeps_unopened(Some(&reread), Some("2026-11-07T09:00:00Z"), false));
    }

    #[test]
    fn only_a_recap_that_opened_without_an_ai_summary_counts_as_not_ready() {
        use crate::audio::teams_recap::MissedRecap;
        assert_eq!(missed_outcome(MissedRecap::NoSummary), Outcome::NotReady);
        // On 2026-11-06 all 30 recaps of a sync timed out before Teams had
        // opened them, and the report called every one "not ready".
        assert_eq!(
            missed_outcome(MissedRecap::NotOpened { waited: std::time::Duration::from_secs(60) }),
            Outcome::NotOpened("Teams did not open this recap within 60 seconds.".into())
        );
        // On 2026-12-23 a sync called 7 recaps "not ready" whose notes showed.
        assert_eq!(
            missed_outcome(MissedRecap::Unfinished { waited: std::time::Duration::from_secs(600) }),
            Outcome::Failed("Teams showed this recap, but Meetily had not read all of it after 600 seconds.".into())
        );
        assert_eq!(
            missed_outcome(MissedRecap::Offline),
            Outcome::Offline("The page of this recap did not load. Check the connection to Teams.".into())
        );
        assert_eq!(
            missed_outcome(MissedRecap::Failed(anyhow!("Teams stayed on its app-choice page."))),
            Outcome::Failed("Teams stayed on its app-choice page.".into())
        );
    }

    #[test]
    fn the_scan_window_moves_only_when_a_recap_was_read() {
        let mut report = RecapSyncReport { scanned: 40, not_ready: 40, ..Default::default() };
        assert!(!read_any_recap(&report), "rows without a link prove nothing about the list");
        report.failed.push(RecapSyncFailure { title: "T".into(), error: "boom".into() });
        assert!(!read_any_recap(&report));
        report.kept = 20;
        report.transcripts = 6;
        report.covered = 2;
        assert!(!read_any_recap(&report), "recaps kept unopened say nothing about the reads");
        assert!(!read_any_recap(&RecapSyncReport::default()));
        for read in [
            RecapSyncReport { new: 1, ..Default::default() },
            RecapSyncReport { updated: 1, ..Default::default() },
            RecapSyncReport { skipped: 1, ..Default::default() },
        ] {
            assert!(read_any_recap(&read));
        }
    }

    fn written(replaced_summary: bool, possible_duplicate: bool) -> crate::summary::commands::ImportedRecapFromLinkResponse {
        crate::summary::commands::ImportedRecapFromLinkResponse {
            meeting_id: "m1".into(),
            title: "T".into(),
            obsidian_file_path: "V/Meetings/T.md".into(),
            attached: replaced_summary,
            replaced_summary,
            possible_duplicate,
        }
    }

    #[test]
    fn a_written_recap_counts_as_updated_when_it_replaced_something() {
        // A brand new meeting, flagged or not.
        assert_eq!(written_outcome(false, &written(false, false)), Outcome::New { possible_duplicate: false });
        assert_eq!(written_outcome(false, &written(false, true)), Outcome::New { possible_duplicate: true });
        // An earlier copy of this recap, or a live recording's own summary.
        assert_eq!(written_outcome(true, &written(false, false)), Outcome::Updated);
        assert_eq!(written_outcome(false, &written(true, false)), Outcome::Updated);
    }

    #[test]
    fn the_report_counts_every_outcome_and_names_possible_duplicates() {
        let mut report = RecapSyncReport::default();
        report.tally("A", Outcome::New { possible_duplicate: false });
        report.tally("B", Outcome::New { possible_duplicate: true });
        report.tally("C", Outcome::Updated);
        report.tally("D", Outcome::Skipped);
        report.tally("E", Outcome::NotReady);
        report.tally("F", Outcome::Failed("boom".into()));
        report.tally("G", Outcome::NotOpened("not open".into()));
        report.tally("H", Outcome::Kept);
        report.tally("I", Outcome::Transcript { possible_duplicate: true });
        report.tally("J", Outcome::Covered);
        report.tally("K", Outcome::NoAccess);
        assert_eq!((report.transcripts, report.covered, report.no_access), (1, 1, 1));
        assert_eq!(report.failed.len(), 2, "no access is no failure");
        assert_eq!((report.new, report.updated, report.skipped, report.kept, report.not_ready), (2, 1, 1, 1, 1));
        assert_eq!(report.possible_duplicates, vec!["B".to_string(), "I".to_string()]);
        assert_eq!(report.failed[0].title, "F");
        assert_eq!(report.failed[0].error, "boom");
        assert_eq!((report.failed[1].title.as_str(), report.failed[1].error.as_str()), ("G", "not open"));
    }

    #[test]
    fn a_missing_recap_is_replaced_only_when_it_is_overdue_and_not_held() {
        let now = at("2026-11-07T10:00:00Z");
        let link = recap_link("Sync-20261101_090000");
        let listed = |start: Option<&str>| RecapCandidate {
            recap_url: link.clone(),
            title: "Sync".into(),
            started_at: start.map(str::to_owned),
        };
        let mut known = TeamsRecapSyncState::default();
        let old = listed(Some("2026-11-06T10:00:00Z"));
        assert!(lacks_recap(&known, &old, &Outcome::NotReady, now), "24 h after");
        assert!(lacks_recap(&known, &old, &Outcome::NotOpened("not open".into()), now));
        assert!(lacks_recap(&known, &old, &Outcome::NoAccess, now), "its transcript may be open to the user");
        let fresh = listed(Some("2026-11-06T10:30:00Z"));
        assert!(!lacks_recap(&known, &fresh, &Outcome::NotReady, now), "Teams may still write it");
        // Listed without a start, the file's stamp dates it.
        assert!(lacks_recap(&known, &listed(None), &Outcome::NotReady, now));
        assert!(!lacks_recap(&known, &listed(None), &Outcome::NotReady, at("2026-11-01T12:00:00Z")));
        let undated = candidate("Undated");
        assert!(!lacks_recap(&known, &undated, &Outcome::NotReady, now), "it may just have ended");
        for other in [Outcome::Skipped, Outcome::Kept, Outcome::Offline("x".into()), Outcome::Failed("boom".into())] {
            assert!(!lacks_recap(&known, &old, &other, now), "{other:?}");
        }
        // A recap read before and not shown now is not missing.
        known.imported.insert(synced_key(&link), ImportedRecap::default());
        assert!(!lacks_recap(&known, &old, &Outcome::NotReady, now));
    }

    #[test]
    fn a_recap_without_access_is_left_out_until_the_user_looks_back() {
        assert_eq!(missed_outcome(crate::audio::teams_recap::MissedRecap::NoAccess), Outcome::NoAccess);
        let link = recap_link("Sync-20261101_090000");
        let listed = RecapCandidate {
            recap_url: link.clone(),
            title: "Sync".into(),
            started_at: Some("2026-11-01T09:00:00Z".into()),
        };
        let now = at("2026-11-07T10:00:00Z");
        let mut known = TeamsRecapSyncState::default();
        assert!(!known.leaves_out(&synced_key(&link)));
        known.no_access.insert(synced_key(&link), now.to_rfc3339());
        assert!(known.leaves_out(&synced_key(&link)));
        assert!(!lacks_recap(&known, &listed, &Outcome::NoAccess, now), "settled before");
        known.look_back_to = Some("2026-10-01".into());
        assert!(!known.leaves_out(&synced_key(&link)));
        assert!(lacks_recap(&known, &listed, &Outcome::NoAccess, now));
        // The list line does not promise that the next sync saves it.
        let last = LastListing::from_listing(now, at("2026-10-28T00:00:00Z"), &listing_of(&[link.clone(), recap_link("Other-20261102_090000")]));
        let view = last.view(&known);
        assert_eq!((view.listed, view.synced, view.no_access, view.pending), (2, 0, 1, 1));
        // A state an older build stored has no such list.
        let old: TeamsRecapSyncState = serde_json::from_str("{}").unwrap();
        assert!(old.no_access.is_empty());
    }

    #[test]
    fn a_recap_listed_by_its_files_ids_waits_a_day_for_the_files_name() {
        let listed = |link: &str, start: Option<&str>| RecapCandidate {
            recap_url: format!("https://teams.cloud.microsoft/l/meetingrecap?threadId=19%3Aa{link}"),
            title: "Sync".into(),
            started_at: start.map(str::to_owned),
        };
        let start = Some("2026-11-06T17:00:00Z");
        let ids = "&driveId=d&driveItemId=i";
        assert!(awaits_file_link(&listed(ids, start), at("2026-11-06T17:40:00Z")));
        assert!(!awaits_file_link(&listed(ids, start), at("2026-11-07T17:00:00Z")), "read without it after a day");
        assert!(!awaits_file_link(&listed(ids, None), at("2026-11-06T17:40:00Z")), "it could wait forever");
        let named = format!("{ids}&fileUrl=https%3A%2F%2Fcontoso-my.sharepoint.com%2FSync.mp4");
        assert!(!awaits_file_link(&listed(&named, start), at("2026-11-06T17:40:00Z")));
        assert!(!awaits_file_link(&listed("&driveId=d", start), at("2026-11-06T17:40:00Z")), "no file to name");
    }

    #[test]
    fn a_late_recap_is_looked_for_until_a_week_after_its_meeting() {
        let start = Some("2026-11-01T10:00:00Z");
        let checked = |when: Option<&str>| StandIn { meeting_id: "m".into(), checked_at: when.map(str::to_owned) };
        assert!(!is_final_stand_in(Some(&checked(Some("2026-11-08T09:00:00+00:00"))), start));
        assert!(is_final_stand_in(Some(&checked(Some("2026-11-08T10:00:00+00:00"))), start));
        assert!(!is_final_stand_in(Some(&checked(None)), start), "Teams never showed that it has none");
        assert!(!is_final_stand_in(Some(&checked(Some("2026-12-08T10:00:00+00:00"))), None));
        assert!(!is_final_stand_in(None, start));
    }

    #[test]
    fn a_transcript_that_could_not_be_read_says_why_there_is_no_recap_either() {
        let error = anyhow!("SharePoint returned 403");
        assert_eq!(
            transcript_failure(&Outcome::NotReady, &error),
            Outcome::Failed("Teams has no recap of this meeting. Its transcript was not imported either: SharePoint returned 403".into())
        );
        assert_eq!(
            transcript_failure(&Outcome::NotOpened("Teams did not open this recap within 60 seconds.".into()), &error),
            Outcome::Failed("Teams did not open this recap within 60 seconds. Its transcript was not imported either: SharePoint returned 403".into())
        );
    }

    #[tokio::test]
    async fn a_late_recap_does_not_bring_a_deleted_meeting_back() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let stand_in = StandIn { meeting_id: "m".into(), checked_at: None };
        assert_eq!(settled_by_deletion(&pool, None).await, None);
        assert_eq!(settled_by_deletion(&pool, Some(&stand_in)).await, Some(Outcome::Covered));
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('m', 'T', '2026-11-01T10:00:00Z', '2026-11-01T10:00:00Z')")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(settled_by_deletion(&pool, Some(&stand_in)).await, None);
    }

    /// Plays back each title's outcomes in turn and notes what it was asked.
    #[derive(Default)]
    struct Scripted {
        /// Titles whose transcript should stand in for a missing recap.
        overdue: Vec<&'static str>,
        outcomes: HashMap<&'static str, Vec<Outcome>>,
        reads: Vec<String>,
        settled: Vec<usize>,
    }

    impl RecapImporter for Scripted {
        fn starting(&mut self, settled: usize, _total: usize, _candidate: &RecapCandidate) {
            self.settled.push(settled);
        }

        async fn import(&mut self, candidate: &RecapCandidate) -> Outcome {
            self.reads.push(candidate.title.clone());
            self.outcomes.get_mut(candidate.title.as_str()).expect("scripted title").remove(0)
        }

        fn wants_transcript(&self, candidate: &RecapCandidate, missed: &Outcome) -> bool {
            self.overdue.contains(&candidate.title.as_str())
                && matches!(missed, Outcome::NotReady | Outcome::NotOpened(_))
        }
    }

    fn candidate(title: &str) -> RecapCandidate {
        RecapCandidate { recap_url: format!("https://teams.cloud.microsoft/l/meetingrecap?threadId={title}"), title: title.into(), started_at: None }
    }

    #[tokio::test]
    async fn a_recap_teams_did_not_open_is_read_again_after_the_others() {
        let not_open = || Outcome::NotOpened("Teams did not open this recap within 60 seconds.".into());
        let mut importer = Scripted {
            outcomes: HashMap::from([
                ("A", vec![not_open(), Outcome::New { possible_duplicate: false }]),
                ("B", vec![Outcome::NotReady]),
                ("C", vec![not_open(), not_open()]),
                ("D", vec![Outcome::Skipped]),
            ]),
            ..Default::default()
        };
        let mut report = RecapSyncReport::default();
        let candidates = ["A", "B", "C", "D"].map(candidate);
        import_all(&candidates, &mut importer, &mut report).await;

        // A recap that opened without notes (B) is not read again this sync.
        assert_eq!(importer.reads, ["A", "B", "C", "D", "A", "C"]);
        // Progress counts recaps that have their outcome, so it never runs back.
        assert_eq!(importer.settled, [0, 0, 1, 1, 2, 3]);
        assert_eq!((report.new, report.not_ready, report.skipped), (1, 1, 1));
        assert_eq!(report.failed.len(), 1, "a recap counts once, by its second read");
        assert_eq!(report.failed[0].title, "C");
        assert_eq!(report.failed[0].error, "Teams did not open this recap within 60 seconds.");
        assert_eq!(report.unread, 0);
    }

    #[tokio::test]
    async fn meetings_without_a_recap_are_left_for_their_transcript_and_not_reported_yet() {
        let not_open = || Outcome::NotOpened("not open".into());
        let script = || Scripted {
            overdue: vec!["A", "B", "D"],
            outcomes: HashMap::from([
                ("A", vec![not_open(), not_open()]),
                ("B", vec![Outcome::NotReady]),
                ("C", vec![Outcome::NotReady]),
                ("D", vec![not_open(), new()]),
            ]),
            ..Default::default()
        };
        let mut importer = script();
        let mut report = RecapSyncReport::default();
        let candidates = ["A", "B", "C", "D"].map(candidate);
        let left = import_all(&candidates, &mut importer, &mut report).await;
        let left: Vec<_> = left.into_iter().map(|(candidate, missed)| (candidate.title.as_str(), missed)).collect();
        // A recap that did not open gets its second read first.
        assert_eq!(left, [("B", Outcome::NotReady), ("A", not_open())]);
        assert_eq!((report.new, report.not_ready, report.failed.len(), report.unread), (1, 1, 0, 0));

        // Without a connection the ones already read do not count as unread.
        let mut importer = script();
        for title in ["C", "D"] {
            importer.outcomes.insert(title, vec![offline()]);
        }
        importer.outcomes.insert("A", vec![offline()]);
        let mut report = RecapSyncReport::default();
        let candidates = ["B", "A", "C", "D"].map(candidate);
        let left = import_all(&candidates, &mut importer, &mut report).await;
        assert_eq!((left.len(), report.unread), (1, 3));
    }

    /// Imports the titles in order with their scripted outcomes. Returns the
    /// report and the titles in the order they were read.
    async fn sync_of<const N: usize>(titles: [(&'static str, Vec<Outcome>); N]) -> (RecapSyncReport, String) {
        let candidates: Vec<_> = titles.iter().map(|(title, _)| candidate(title)).collect();
        let mut importer = Scripted { outcomes: titles.into_iter().collect(), ..Default::default() };
        let mut report = RecapSyncReport::default();
        import_all(&candidates, &mut importer, &mut report).await;
        (report, importer.reads.join(" "))
    }

    fn new() -> Outcome {
        Outcome::New { possible_duplicate: false }
    }

    fn offline() -> Outcome {
        Outcome::Offline("The page of this recap did not load.".into())
    }

    #[tokio::test]
    async fn a_sync_without_a_connection_stops_and_counts_what_it_left_unread() {
        // On 2026-12-25 the laptop woke without a connection in the middle of a
        // sync, and each recap it came to failed in turn.
        let (report, reads) = sync_of([
            ("A", vec![new()]),
            ("B", vec![offline()]),
            ("C", vec![offline()]),
            ("D", vec![Outcome::Kept]),
            ("E", vec![offline()]),
            ("F", vec![]),
        ])
        .await;
        assert_eq!(reads, "A B C D E");
        assert_eq!((report.new, report.kept, report.failed.len()), (1, 1, 0));
        assert_eq!(report.unread, 4, "B and C were due another read, E and F had none");

        // The same while it reads the unopened ones once more.
        let (report, reads) = sync_of([
            ("A", vec![offline(), offline()]),
            ("B", vec![offline(), offline()]),
            ("C", vec![new()]),
            ("D", vec![offline(), offline()]),
        ])
        .await;
        assert_eq!(reads, "A B C D A B");
        assert_eq!((report.new, report.failed.len(), report.unread), (1, 1, 2), "A had its second read");
    }

    #[tokio::test]
    async fn a_link_that_never_loads_does_not_keep_the_other_recaps_from_being_read() {
        let (report, reads) = sync_of([
            ("A", vec![new()]),
            ("B", vec![offline(), offline()]),
            ("C", vec![new()]),
            ("D", vec![offline(), new()]),
            ("E", vec![new()]),
        ])
        .await;
        assert_eq!(reads, "A B C D E B D");
        assert_eq!((report.new, report.failed.len(), report.unread), (4, 1, 0));
        assert_eq!(report.failed[0].title, "B");
    }

    fn recap_link(file: &str) -> String {
        format!(
            "https://teams.microsoft.com/l/meetingrecap?threadId=19%3Aa&fileUrl=https%3A%2F%2Fcontoso-my.sharepoint.com%2Fpersonal%2Fjdoe%2FDocuments%2FRecordings%2F{file}-Meeting%20Recording.mp4"
        )
    }

    /// The key the sync records an import under.
    fn synced_key(link: &str) -> String {
        crate::audio::teams_recap::meeting_identity_key(
            crate::audio::teams_recap::validate_recap_url(link).unwrap().as_str(),
        )
    }

    fn listing_of(links: &[String]) -> crate::audio::teams_recap_list::RecapListing {
        crate::audio::teams_recap_list::RecapListing {
            candidates: links
                .iter()
                .map(|link| RecapCandidate { recap_url: link.clone(), title: "T".into(), started_at: None })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn the_last_listing_counts_its_recaps_against_the_synced_ones() {
        let links = [recap_link("Standup-20261103_090000"), recap_link("Review-20261104_090000"), recap_link("Sync-20261105_090000")];
        let mut listing = listing_of(&links);
        listing.rows_without_link = 2;
        let last = LastListing::from_listing(at("2026-11-06T18:40:20Z"), at("2026-10-29T01:16:21Z"), &listing);
        let mut state = TeamsRecapSyncState::default();
        state.imported.insert(synced_key(&links[0]), ImportedRecap::default());
        let view = last.view(&state);
        assert_eq!((view.listed, view.synced, view.pending, view.not_ready), (3, 1, 2, 2));
        assert_eq!((view.read_at.as_str(), view.window_start.as_str()), ("2026-11-06T18:40:20+00:00", "2026-10-29T01:16:21+00:00"));
        assert_eq!((view.error, view.ended_early_at), (None, None));

        // A sync after the check moves its recaps from pending to synced.
        state.imported.insert(synced_key(&links[2]), ImportedRecap::default());
        let view = last.view(&state);
        assert_eq!((view.synced, view.pending), (2, 1));

        // So does one whose meeting is here without a recap.
        state.without_recap.insert(synced_key(&links[1]), StandIn::default());
        let view = last.view(&state);
        assert_eq!((view.synced, view.pending), (3, 0));
    }

    #[test]
    fn a_listed_link_that_fails_validation_stays_pending() {
        let link = "https://example.com/l/meetingrecap?threadId=1".to_string();
        let last = LastListing::from_listing(at("2026-11-06T18:40:20Z"), at("2026-10-29T00:00:00Z"), &listing_of(&[link.clone()]));
        assert!(last.keys.is_empty());
        let mut state = TeamsRecapSyncState::default();
        state.imported.insert(crate::audio::teams_recap::meeting_identity_key(&link), ImportedRecap::default());
        let view = last.view(&state);
        assert_eq!((view.listed, view.synced, view.pending), (1, 0, 1));
    }

    #[test]
    fn a_list_that_stopped_before_the_window_start_says_how_far_back_it_got() {
        use crate::audio::teams_recap_list::ListEnd;
        let oldest = "2026-11-05T15:00:00.000Z";
        for (end, expected) in [
            (Some(ListEnd::Idle), Some(oldest)),
            (Some(ListEnd::Cap), Some(oldest)),
            (Some(ListEnd::Since), None),
            (Some(ListEnd::Empty), None),
            (None, None),
        ] {
            let mut listing = listing_of(&[recap_link("Sync-20261105_090000")]);
            listing.end = end;
            listing.oldest_row = Some(oldest.into());
            let last = LastListing::from_listing(at("2026-11-06T17:04:15Z"), at("2026-10-29T01:16:21Z"), &listing);
            assert_eq!(last.ended_early_at.as_deref(), expected, "{end:?}");
        }
    }

    #[test]
    fn a_list_that_was_not_read_keeps_the_reason() {
        let mut listing = listing_of(&[]);
        listing.error = Some("Teams did not show the Meeting Recaps list.".into());
        let view = LastListing::from_listing(at("2026-11-06T17:04:15Z"), at("2026-10-29T01:16:21Z"), &listing)
            .view(&TeamsRecapSyncState::default());
        assert_eq!(view.error.as_deref(), Some("Teams did not show the Meeting Recaps list."));
        assert_eq!((view.listed, view.synced, view.pending), (0, 0, 0));
    }

    #[test]
    fn the_last_listing_round_trips_through_json() {
        let last = LastListing::from_listing(
            at("2026-11-06T18:40:20Z"),
            at("2026-10-29T01:16:21Z"),
            &listing_of(&[recap_link("Sync-20261105_090000")]),
        );
        let json = serde_json::to_value(&last).unwrap();
        assert_eq!(json["readAt"], "2026-11-06T18:40:20+00:00");
        assert_eq!(json["keys"].as_array().unwrap().len(), 1);
        assert_eq!(serde_json::from_value::<LastListing>(json).unwrap(), last);
    }

    #[test]
    fn state_round_trips_through_json() {
        let mut state = TeamsRecapSyncState::default();
        state.imported.insert(
            "host/path.mp4".into(),
            ImportedRecap {
                meeting_id: "m1".into(),
                imported_at: "2026-11-02T10:00:00+00:00".into(),
                content_hash: "ab".into(),
                read_at: Some("2026-11-03T10:00:00+00:00".into()),
            },
        );
        let json = serde_json::to_value(&state).unwrap();
        assert_eq!(json["imported"]["host/path.mp4"]["meetingId"], "m1");
        assert_eq!(json["imported"]["host/path.mp4"]["readAt"], "2026-11-03T10:00:00+00:00");
        let back: TeamsRecapSyncState = serde_json::from_value(json).unwrap();
        assert_eq!(back.imported["host/path.mp4"].content_hash, "ab");
        assert_eq!(back.imported["host/path.mp4"].read_at.as_deref(), Some("2026-11-03T10:00:00+00:00"));
        let empty: TeamsRecapSyncState = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(empty.imported.is_empty());
        // A store written before read times were kept still loads, whole.
        let older: TeamsRecapSyncState = serde_json::from_value(serde_json::json!({
            "lastSyncDate": "2026-11-07T19:00:00+00:00",
            "imported": { "k": { "meetingId": "m1", "importedAt": "2026-11-07T19:05:00+00:00", "contentHash": "ab" } }
        }))
        .unwrap();
        assert_eq!(older.last_sync_date.as_deref(), Some("2026-11-07T19:00:00+00:00"));
        assert_eq!(older.imported["k"].read_at, None);
        assert!(older.without_recap.is_empty());
    }
}
