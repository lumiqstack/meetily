//! The clean-up that removes the audio of old meetings so recordings stop
//! filling the disk. It only chooses which meetings to ask for: every one is
//! judged again by the shared eligibility rule (`verdict::judge`) at deletion
//! time, so nothing here can remove audio the Storage tab would refuse to.

use super::audio_files::{self, RemovalCause};
use super::folder::{FolderIndex, FolderKey};
use super::verdict::{judge, Activity, Verdict};
use super::{capture_activity, orphans, purge_because, scan_of, Facts, PurgeReport, PurgeRequest};
use crate::database::repositories::meeting::MeetingsRepository;
use crate::state::AppState;
use chrono::{DateTime, Months, Utc};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_store::StoreExt;

pub const KEEP_MONTHS_RANGE: std::ops::RangeInclusive<u32> = 1..=60;

/// Mirrored by `AUDIO_RETENTION_EVENT` in `src/lib/audio-retention.ts`.
pub const RETENTION_EVENT: &str = "audio-retention";

/// Its own key, not a field of `RecordingPreferences`: the settings screens
/// save that whole object back, and a stale copy must never be able to turn
/// the clean-up on or approve it.
const STORE_FILE: &str = "recording_preferences.json";
const STORE_KEY: &str = "audio_retention";

/// Long enough for the database and the window to be up.
const STARTUP_DELAY: Duration = Duration::from_secs(90);
const INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY: Duration = Duration::from_secs(60);

/// Audio written this recently stays, whatever the meeting's date: an old
/// meeting imported or downloaded again last week is being worked on.
pub(crate) const RECENT_AUDIO_GRACE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioRetentionPrefs {
    pub enabled: bool,
    pub keep_months: u32,
    /// The user has seen what the current setting removes and approved it.
    /// Until then the clean-up only reports what it would remove.
    pub confirmed: bool,
}

impl Default for AudioRetentionPrefs {
    fn default() -> Self {
        Self { enabled: true, keep_months: 1, confirmed: false }
    }
}

impl AudioRetentionPrefs {
    fn clamped(mut self) -> Self {
        self.keep_months = self.keep_months.clamp(*KEEP_MONTHS_RANGE.start(), *KEEP_MONTHS_RANGE.end());
        self
    }

    /// Meetings dated before this are old enough. `None` when turned off.
    pub(crate) fn cutoff(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.enabled.then(|| cutoff(self.keep_months, now))
    }

    /// The setting after the user changes it. The approval survives only a
    /// change that removes nothing more than what was approved.
    fn changed(&self, enabled: bool, keep_months: u32) -> Self {
        let next = Self { enabled, keep_months, confirmed: false }.clamped();
        let removes_no_more = !next.enabled || (self.enabled && next.keep_months >= self.keep_months);
        Self { confirmed: self.confirmed && removes_no_more, ..next }
    }
}

/// Calendar months back from `now`. Out of range means nothing is old enough.
fn cutoff(keep_months: u32, now: DateTime<Utc>) -> DateTime<Utc> {
    now.checked_sub_months(Months::new(keep_months)).unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// The folders the clean-up may work in, and the roots the eligibility rule guards.
pub(crate) struct Scope {
    /// Only meeting folders inside one of these are ever touched.
    pub recordings: Vec<PathBuf>,
    pub index_roots: Vec<PathBuf>,
}

/// Why the database row alone rules a meeting out, before its folder is looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Exempt {
    TooRecent,
    NoFolder,
    OutsideRecordingsFolders,
}

/// The part of the rule the database row alone decides. Age comes from the
/// meeting's date, never from a file time.
fn exempt_by_row(facts: &Facts, cutoff: DateTime<Utc>, recordings: &[FolderKey]) -> Option<Exempt> {
    if facts.created_at.0 >= cutoff {
        return Some(Exempt::TooRecent);
    }
    let Some(folder) = facts.folder() else {
        return Some(Exempt::NoFolder);
    };
    let key = FolderKey::of(folder);
    if !recordings.iter().any(|root| root.contains(&key) && *root != key) {
        return Some(Exempt::OutsideRecordingsFolders);
    }
    None
}

fn recently_added(newest_change: Option<SystemTime>, now: SystemTime) -> bool {
    // A missing or future file time is not proof of age.
    !matches!(
        newest_change.map(|changed| now.duration_since(changed)),
        Some(Ok(age)) if age >= RECENT_AUDIO_GRACE
    )
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub meeting_id: String,
    pub bytes: u64,
}

fn candidates_blocking(
    facts: Vec<Facts>,
    cutoff: DateTime<Utc>,
    now: SystemTime,
    recordings: &[FolderKey],
    index: &FolderIndex,
    activity: &Activity,
) -> Vec<Candidate> {
    let mut found = Vec::new();
    for facts in facts {
        if exempt_by_row(&facts, cutoff, recordings).is_some() {
            continue;
        }
        if facts.folder().is_some_and(|folder| audio_files::is_kept(Path::new(folder))) {
            continue;
        }
        let Ok(scan) = scan_of(&facts) else { continue };
        let transcribing = crate::audio::retranscription::is_retranscription_active_for_meeting(&facts.meeting_id);
        let Verdict::Removable(removable) = judge(&facts, transcribing, activity, index, scan) else {
            continue;
        };
        if recently_added(removable.newest_change(), now) {
            continue;
        }
        found.push(Candidate { bytes: removable.bytes(), meeting_id: facts.meeting_id });
    }
    found
}

/// The meetings whose audio the clean-up would remove right now.
pub(crate) async fn candidates(
    pool: &SqlitePool,
    scope: &Scope,
    cutoff: DateTime<Utc>,
    now: DateTime<Utc>,
) -> anyhow::Result<Vec<Candidate>> {
    let facts = MeetingsRepository::audio_facts(pool, None).await?;
    let index = FolderIndex::load(pool, scope.index_roots.clone()).await?;
    let activity = capture_activity(pool).await?;
    let recordings: Vec<FolderKey> = scope.recordings.iter().map(FolderKey::of).collect();
    let now = SystemTime::from(now);
    Ok(tokio::task::spawn_blocking(move || {
        candidates_blocking(facts, cutoff, now, &recordings, &index, &activity)
    })
    .await?)
}

/// Removes the audio of every candidate. Transcripts, summaries, database
/// rows and the other files in each folder stay.
pub(crate) async fn clean_up(
    pool: &SqlitePool,
    scope: Scope,
    cutoff: DateTime<Utc>,
    now: DateTime<Utc>,
) -> anyhow::Result<PurgeReport> {
    let found = candidates(pool, &scope, cutoff, now).await?;
    if found.is_empty() {
        return Ok(PurgeReport::default());
    }
    let request = PurgeRequest {
        meeting_ids: found.into_iter().map(|c| c.meeting_id).collect(),
        orphan_folders: Vec::new(),
    };
    purge_because(pool, scope.index_roots, request, SystemTime::from(now), RemovalCause::Retention).await
}

#[derive(Debug, Serialize, Clone, PartialEq)]
pub struct Preview {
    pub meetings: usize,
    pub bytes: u64,
}

impl From<&[Candidate]> for Preview {
    fn from(found: &[Candidate]) -> Self {
        Self { meetings: found.len(), bytes: found.iter().map(|c| c.bytes).sum() }
    }
}

#[derive(Debug, Serialize)]
pub struct RetentionState {
    pub prefs: AudioRetentionPrefs,
    /// What the clean-up would remove now under `prefs.keep_months`, whether
    /// or not it is turned on.
    pub preview: Preview,
}

#[derive(Debug, Serialize, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RetentionEvent {
    /// Old audio is waiting for the user's approval.
    Pending { meetings: usize, bytes: u64, keep_months: u32 },
    Purged { meetings: usize, freed_bytes: u64, keep_months: u32 },
}

fn load<R: Runtime>(app: &AppHandle<R>) -> Result<AudioRetentionPrefs, String> {
    let store = app.store(STORE_FILE).map_err(|e| e.to_string())?;
    Ok(store
        .get(STORE_KEY)
        .and_then(|value| serde_json::from_value::<AudioRetentionPrefs>(value).ok())
        .unwrap_or_default()
        .clamped())
}

fn save<R: Runtime>(app: &AppHandle<R>, prefs: &AudioRetentionPrefs) -> Result<(), String> {
    let store = app.store(STORE_FILE).map_err(|e| e.to_string())?;
    let previous = store.get(STORE_KEY);
    store.set(STORE_KEY, serde_json::to_value(prefs).map_err(|e| e.to_string())?);
    if let Err(e) = store.save() {
        // Keep the cached store equal to disk.
        match previous {
            Some(previous) => store.set(STORE_KEY, previous),
            None => {
                store.delete(STORE_KEY);
            }
        }
        return Err(e.to_string());
    }
    log::info!(
        "[retention] setting saved: enabled={}, keep_months={}, confirmed={}",
        prefs.enabled,
        prefs.keep_months,
        prefs.confirmed
    );
    Ok(())
}

async fn scope<R: Runtime>(app: &AppHandle<R>) -> Scope {
    let save_folder = crate::audio::recording_preferences::load_recording_preferences(app)
        .await
        .ok()
        .map(|p| p.save_folder);
    Scope {
        recordings: orphans::recordings_folders(save_folder.as_deref()),
        index_roots: orphans::configured_roots(save_folder.as_deref()),
    }
}

fn announce<R: Runtime>(app: &AppHandle<R>, report: &PurgeReport) {
    for id in &report.purged_meetings {
        crate::api::emit_meetings_changed(app, id);
    }
}

fn emit<R: Runtime>(app: &AppHandle<R>, event: RetentionEvent) {
    if let Err(e) = app.emit(RETENTION_EVENT, event) {
        log::warn!("[retention] could not notify the window: {}", e);
    }
}

/// One pass. False when the app is not ready yet and the pass should be retried soon.
async fn tick<R: Runtime>(app: &AppHandle<R>) -> bool {
    let Some(state) = app.try_state::<AppState>() else {
        return false;
    };
    let pool = state.db_manager.pool().clone();
    let prefs = match load(app) {
        Ok(prefs) => prefs,
        Err(e) => {
            log::warn!("[retention] skipped, the setting could not be read: {}", e);
            return true;
        }
    };
    let now = Utc::now();
    let Some(cutoff) = prefs.cutoff(now) else {
        log::info!("[retention] turned off, nothing to do");
        return true;
    };
    let scope = scope(app).await;

    if !prefs.confirmed {
        match candidates(&pool, &scope, cutoff, now).await {
            Ok(found) if !found.is_empty() => {
                let preview = Preview::from(found.as_slice());
                log::info!(
                    "[retention] waiting for approval: {} meetings, {} bytes older than {} months",
                    preview.meetings,
                    preview.bytes,
                    prefs.keep_months
                );
                emit(
                    app,
                    RetentionEvent::Pending {
                        meetings: preview.meetings,
                        bytes: preview.bytes,
                        keep_months: prefs.keep_months,
                    },
                );
            }
            Ok(_) => log::info!("[retention] nothing older than {} months", prefs.keep_months),
            Err(e) => log::error!("[retention] could not look for old audio: {}", e),
        }
        return true;
    }

    match clean_up(&pool, scope, cutoff, now).await {
        Ok(report) => {
            log::info!(
                "[retention] audio of {} meetings older than {} months removed, {} bytes freed, {} skipped, {} failed",
                report.purged_meetings.len(),
                prefs.keep_months,
                report.freed_bytes,
                report.skipped.len(),
                report.failed.len()
            );
            announce(app, &report);
            if !report.purged_meetings.is_empty() {
                emit(
                    app,
                    RetentionEvent::Purged {
                        meetings: report.purged_meetings.len(),
                        freed_bytes: report.freed_bytes,
                        keep_months: prefs.keep_months,
                    },
                );
            }
        }
        Err(e) => log::error!("[retention] clean-up failed: {}", e),
    }
    true
}

/// Runs the clean-up shortly after start and then every few hours while the app is open.
pub fn spawn_job<R: Runtime>(app: AppHandle<R>) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(STARTUP_DELAY).await;
        loop {
            let ran = tick(&app).await;
            tokio::time::sleep(if ran { INTERVAL } else { RETRY }).await;
        }
    });
}

async fn state_of<R: Runtime>(
    app: &AppHandle<R>,
    pool: &SqlitePool,
    prefs: AudioRetentionPrefs,
) -> Result<RetentionState, String> {
    let now = Utc::now();
    let found = candidates(pool, &scope(app).await, cutoff(prefs.keep_months, now), now)
        .await
        .map_err(|e| {
            log::error!("[retention] preview failed: {}", e);
            "Could not work out how much old audio there is.".to_string()
        })?;
    Ok(RetentionState { prefs, preview: Preview::from(found.as_slice()) })
}

#[tauri::command]
pub async fn audio_retention_get<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
) -> Result<RetentionState, String> {
    let prefs = load(&app)?;
    state_of(&app, state.db_manager.pool(), prefs).await
}

#[tauri::command]
pub async fn audio_retention_set<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    enabled: bool,
    keep_months: u32,
) -> Result<RetentionState, String> {
    let prefs = load(&app)?.changed(enabled, keep_months);
    save(&app, &prefs)?;
    state_of(&app, state.db_manager.pool(), prefs).await
}

/// The user's approval: records it and runs the clean-up now.
#[tauri::command]
pub async fn audio_retention_apply<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
) -> Result<PurgeReport, String> {
    let mut prefs = load(&app)?;
    let now = Utc::now();
    let Some(cutoff) = prefs.cutoff(now) else {
        return Err("Automatic clean-up is turned off.".to_string());
    };
    prefs.confirmed = true;
    save(&app, &prefs)?;
    let report = clean_up(state.db_manager.pool(), scope(&app).await, cutoff, now).await.map_err(|e| {
        log::error!("[retention] clean-up failed: {}", e);
        "Removing old audio stopped with an error. Open Storage again to see what is left.".to_string()
    })?;
    log::info!(
        "[retention] approved: audio of {} meetings removed, {} bytes freed",
        report.purged_meetings.len(),
        report.freed_bytes
    );
    announce(&app, &report);
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::super::audio_files::tests::{assert_keepers_intact, write_keepers};
    use super::super::verdict::{AbsentReason, LiveRecording};
    use super::super::{purge, status, AudioStatus};
    use super::*;
    use crate::database::models::DateTimeUtc;
    use chrono::SecondsFormat;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    #[test]
    fn the_default_keeps_one_month_and_waits_for_approval() {
        let prefs = AudioRetentionPrefs::default();
        assert_eq!(prefs, AudioRetentionPrefs { enabled: true, keep_months: 1, confirmed: false });
        assert_eq!(serde_json::from_str::<AudioRetentionPrefs>("{}").unwrap(), prefs);
    }

    #[test]
    fn stored_months_are_clamped_and_never_zero() {
        let stored = |json: &str| serde_json::from_str::<AudioRetentionPrefs>(json).unwrap().clamped();
        assert_eq!(stored(r#"{"keep_months":0}"#).keep_months, 1);
        assert_eq!(stored(r#"{"keep_months":999}"#).keep_months, 60);
        assert_eq!(stored(r#"{"keep_months":6,"enabled":false}"#), AudioRetentionPrefs {
            enabled: false,
            keep_months: 6,
            confirmed: false
        });
    }

    #[test]
    fn approval_survives_only_a_change_that_removes_no_more() {
        let approved = AudioRetentionPrefs { enabled: true, keep_months: 3, confirmed: true };
        assert!(approved.changed(true, 3).confirmed);
        assert!(approved.changed(true, 12).confirmed, "keeping more removes less");
        assert!(!approved.changed(true, 1).confirmed, "keeping less removes more");

        let off = approved.changed(false, 3);
        assert!(!off.enabled);
        assert!(!off.changed(true, 3).confirmed, "turning it back on asks again");

        let pending = AudioRetentionPrefs::default();
        assert!(!pending.changed(true, 12).confirmed, "a change never approves by itself");
        assert_eq!(pending.changed(true, 0).keep_months, 1);
    }

    #[test]
    fn the_cutoff_is_calendar_months_before_now() {
        let prefs = |enabled, keep_months| AudioRetentionPrefs { enabled, keep_months, confirmed: true };
        let now = at("2026-12-13T09:30:00Z");
        assert_eq!(prefs(true, 1).cutoff(now), Some(at("2026-11-13T09:30:00Z")));
        assert_eq!(prefs(true, 12).cutoff(now), Some(at("2025-12-13T09:30:00Z")));
        assert_eq!(prefs(true, 1).cutoff(at("2026-03-31T12:00:00Z")), Some(at("2026-02-28T12:00:00Z")));
        assert_eq!(prefs(false, 1).cutoff(now), None);
    }

    fn facts(id: &str, created_at: DateTime<Utc>, folder: Option<&Path>) -> Facts {
        Facts {
            meeting_id: id.into(),
            title: id.into(),
            created_at: DateTimeUtc(created_at),
            folder_path: folder.map(|f| f.to_string_lossy().into_owned()),
            has_transcript: true,
            transcription_incomplete: false,
        }
    }

    #[test]
    fn the_row_decides_age_and_place() {
        let cutoff = at("2026-11-13T00:00:00Z");
        let roots = [FolderKey::of("/rec"), FolderKey::of("/old-rec")];
        let check = |created: &str, folder: Option<&str>| {
            exempt_by_row(&facts("m", at(created), folder.map(Path::new)), cutoff, &roots)
        };

        assert_eq!(check("2026-11-12T23:59:59Z", Some("/rec/Meeting")), None);
        assert_eq!(check("2026-01-01T00:00:00Z", Some("/old-rec/Meeting/")), None);
        assert_eq!(check("2026-11-13T00:00:00Z", Some("/rec/Meeting")), Some(Exempt::TooRecent));
        assert_eq!(check("2026-12-01T00:00:00Z", Some("/rec/Meeting")), Some(Exempt::TooRecent));
        assert_eq!(check("2026-01-01T00:00:00Z", None), Some(Exempt::NoFolder));
        assert_eq!(check("2026-01-01T00:00:00Z", Some("  ")), Some(Exempt::NoFolder));
        assert_eq!(
            check("2026-01-01T00:00:00Z", Some("/Users/me/Music/Meeting")),
            Some(Exempt::OutsideRecordingsFolders)
        );
        assert_eq!(
            check("2026-01-01T00:00:00Z", Some("/recordings/Meeting")),
            Some(Exempt::OutsideRecordingsFolders),
            "a sibling whose name starts the same is not inside"
        );
        assert_eq!(
            check("2026-01-01T00:00:00Z", Some("/rec")),
            Some(Exempt::OutsideRecordingsFolders),
            "the recordings folder itself is not a meeting folder"
        );
        assert_eq!(check("2026-01-01T00:00:00Z", Some("/")), Some(Exempt::OutsideRecordingsFolders));
    }

    #[test]
    fn audio_written_in_the_last_week_counts_as_recent() {
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 60 * 60);
        assert!(!recently_added(Some(now - RECENT_AUDIO_GRACE), now));
        assert!(!recently_added(Some(now - 30 * day), now));
        assert!(recently_added(Some(now - 6 * day), now));
        assert!(recently_added(Some(now + day), now), "a file time in the future proves nothing");
        assert!(recently_added(None, now));
    }

    async fn test_pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite pool");
        sqlx::migrate!("./migrations").run(&pool).await.expect("migrations must apply to a fresh database");
        pool
    }

    struct Meeting<'a> {
        id: &'a str,
        created_at: DateTime<Utc>,
        folder: Option<&'a Path>,
        transcribed: bool,
    }

    async fn insert(pool: &SqlitePool, meeting: Meeting<'_>) {
        let created = meeting.created_at.to_rfc3339_opts(SecondsFormat::Secs, true);
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at, folder_path) VALUES (?, ?, ?, ?, ?)")
            .bind(meeting.id)
            .bind(format!("Meeting {}", meeting.id))
            .bind(&created)
            .bind(&created)
            .bind(meeting.folder.map(|f| f.to_string_lossy().into_owned()))
            .execute(pool)
            .await
            .unwrap();
        if meeting.transcribed {
            sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp) VALUES (?, ?, 'hello', ?)")
                .bind(format!("t-{}", meeting.id))
                .bind(meeting.id)
                .bind(&created)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    /// A recorded meeting folder: 1000 bytes of audio plus the files that must survive.
    fn recorded(root: &Path, name: &str) -> (PathBuf, Vec<(PathBuf, Vec<u8>)>) {
        let folder = root.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("audio.mp4"), vec![7u8; 1000]).unwrap();
        let keepers = write_keepers(&folder);
        (folder, keepers)
    }

    fn scope_of(root: &Path) -> Scope {
        Scope { recordings: vec![root.to_path_buf()], index_roots: vec![root.to_path_buf()] }
    }

    fn days(n: i64) -> chrono::Duration {
        chrono::Duration::days(n)
    }

    /// "Now" for a run: far enough ahead that audio written by the test is past the grace period.
    fn a_month_from_today() -> DateTime<Utc> {
        Utc::now() + days(30)
    }

    #[tokio::test]
    async fn clean_up_removes_only_old_transcribed_audio_inside_the_recordings_folders() {
        let pool = test_pool().await;
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let now = a_month_from_today();
        let old = now - days(45);
        let cutoff = AudioRetentionPrefs::default().cutoff(now).unwrap();

        let (old_folder, old_keepers) = recorded(root.path(), "Old");
        let (recent_folder, _) = recorded(root.path(), "Recent");
        let (untranscribed_folder, _) = recorded(root.path(), "Untranscribed");
        let (incomplete_folder, _) = recorded(root.path(), "Incomplete");
        let (kept_folder, _) = recorded(root.path(), "Kept");
        let (outside_folder, _) = recorded(elsewhere.path(), "Outside");
        audio_files::set_kept(&kept_folder, true).unwrap();

        let meeting = |id, created_at, folder, transcribed| Meeting { id, created_at, folder: Some(folder), transcribed };
        insert(&pool, meeting("old", old, &old_folder, true)).await;
        insert(&pool, meeting("recent", now - days(20), &recent_folder, true)).await;
        insert(&pool, meeting("untranscribed", old, &untranscribed_folder, false)).await;
        insert(&pool, meeting("incomplete", old, &incomplete_folder, true)).await;
        insert(&pool, meeting("kept", old, &kept_folder, true)).await;
        insert(&pool, meeting("outside", old, &outside_folder, true)).await;
        insert(&pool, Meeting { id: "no-folder", created_at: old, folder: None, transcribed: true }).await;
        sqlx::query("UPDATE meetings SET transcription_incomplete = 1 WHERE id = 'incomplete'")
            .execute(&pool)
            .await
            .unwrap();

        let found = candidates(&pool, &scope_of(root.path()), cutoff, now).await.unwrap();
        assert_eq!(found, vec![Candidate { meeting_id: "old".into(), bytes: 1000 }]);
        assert_eq!(Preview::from(found.as_slice()), Preview { meetings: 1, bytes: 1000 });

        let report = clean_up(&pool, scope_of(root.path()), cutoff, now).await.unwrap();
        assert_eq!(report.purged_meetings, vec!["old"]);
        assert_eq!(report.freed_bytes, 1000);
        assert!(report.skipped.is_empty() && report.failed.is_empty());

        assert!(!old_folder.join("audio.mp4").exists());
        assert_keepers_intact(&old_keepers);
        for survivor in [&recent_folder, &untranscribed_folder, &incomplete_folder, &kept_folder, &outside_folder] {
            assert!(survivor.join("audio.mp4").exists(), "{} lost its audio", survivor.display());
        }
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings").fetch_one(&pool).await.unwrap();
        assert_eq!(rows, 7);
        let transcripts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transcripts WHERE meeting_id = 'old'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(transcripts, 1);

        assert_eq!(
            status(&pool, vec![root.path().to_path_buf()], "old").await.unwrap(),
            AudioStatus::Absent { reason: AbsentReason::RemovedByRetention }
        );

        let again = clean_up(&pool, scope_of(root.path()), cutoff, now).await.unwrap();
        assert!(again.purged_meetings.is_empty());
        assert_eq!(again.freed_bytes, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn meetings_are_inside_under_the_real_path_and_through_a_link() {
        let pool = test_pool().await;
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        let link = tmp.path().join("link");
        let (by_real, _) = recorded(&real, "Stored by real path");
        let (by_link, _) = recorded(&real, "Stored through the link");
        let (outside, _) = recorded(&tmp.path().join("elsewhere"), "Outside");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        std::os::unix::fs::symlink(&outside, real.join("Leads out")).unwrap();

        let now = a_month_from_today();
        let old = now - days(45);
        let cutoff = AudioRetentionPrefs::default().cutoff(now).unwrap();
        let through_link = link.join(by_link.file_name().unwrap());
        let leads_out = link.join("Leads out");
        for (id, folder) in [("real", &by_real), ("link", &through_link), ("leads-out", &leads_out)] {
            insert(&pool, Meeting { id, created_at: old, folder: Some(folder), transcribed: true }).await;
        }

        for root in [&real, &link] {
            let found = candidates(&pool, &scope_of(root), cutoff, now).await.unwrap();
            let mut ids: Vec<_> = found.iter().map(|c| c.meeting_id.as_str()).collect();
            ids.sort();
            assert_eq!(ids, ["link", "real"], "recordings folder given as {}", root.display());
        }

        let report = clean_up(&pool, scope_of(&link), cutoff, now).await.unwrap();
        assert_eq!(report.purged_meetings.len(), 2);
        assert!(!by_real.join("audio.mp4").exists());
        assert!(!by_link.join("audio.mp4").exists());
        assert!(outside.join("audio.mp4").exists(), "a link out of the recordings folder is not inside it");
    }

    #[tokio::test]
    async fn a_longer_period_keeps_what_a_shorter_one_removes() {
        let pool = test_pool().await;
        let root = tempfile::tempdir().unwrap();
        let now = a_month_from_today();
        let (folder, _) = recorded(root.path(), "Two months old");
        insert(&pool, Meeting { id: "m", created_at: now - days(60), folder: Some(&folder), transcribed: true }).await;

        let found = |keep_months| {
            let prefs = AudioRetentionPrefs { enabled: true, keep_months, confirmed: true };
            let (pool, scope) = (pool.clone(), scope_of(root.path()));
            async move { candidates(&pool, &scope, prefs.cutoff(now).unwrap(), now).await.unwrap().len() }
        };
        assert_eq!(found(3).await, 0);
        assert_eq!(found(1).await, 1);
    }

    #[tokio::test]
    async fn audio_that_just_arrived_stays_whatever_the_meeting_date() {
        let pool = test_pool().await;
        let root = tempfile::tempdir().unwrap();
        let now = Utc::now() + days(1);
        let (folder, _) = recorded(root.path(), "Imported yesterday");
        insert(&pool, Meeting { id: "m", created_at: now - days(400), folder: Some(&folder), transcribed: true }).await;

        let cutoff = AudioRetentionPrefs::default().cutoff(now).unwrap();
        assert!(candidates(&pool, &scope_of(root.path()), cutoff, now).await.unwrap().is_empty());
        let report = clean_up(&pool, scope_of(root.path()), cutoff, now).await.unwrap();
        assert!(report.purged_meetings.is_empty());
        assert!(folder.join("audio.mp4").exists());
    }

    #[test]
    fn a_folder_being_recorded_into_is_never_a_candidate() {
        let root = tempfile::tempdir().unwrap();
        let (folder, _) = recorded(root.path(), "Live");
        let now = SystemTime::now() + Duration::from_secs(30 * 24 * 60 * 60);
        let cutoff = Utc::now();
        let row = || vec![facts("m", cutoff - days(90), Some(&folder))];
        let recordings = [FolderKey::of(root.path())];
        let index = FolderIndex::new(
            vec![("m".into(), folder.to_string_lossy().into_owned())],
            vec![root.path().to_path_buf()],
        );

        let idle = Activity::idle();
        assert_eq!(candidates_blocking(row(), cutoff, now, &recordings, &index, &idle).len(), 1);

        let mut recording = Activity::idle();
        recording.recording = LiveRecording::At(FolderKey::of(&folder));
        assert!(candidates_blocking(row(), cutoff, now, &recordings, &index, &recording).is_empty());

        let mut stopping = Activity::idle();
        stopping.recording = LiveRecording::Unlocated;
        assert!(candidates_blocking(row(), cutoff, now, &recordings, &index, &stopping).is_empty());

        let mut journaled = Activity::idle();
        journaled.journaled_meetings.insert("m".into());
        assert!(candidates_blocking(row(), cutoff, now, &recordings, &index, &journaled).is_empty());
    }

    #[tokio::test]
    async fn a_removal_by_hand_is_told_apart_from_the_clean_up() {
        let pool = test_pool().await;
        let root = tempfile::tempdir().unwrap();
        let (folder, keepers) = recorded(root.path(), "By hand");
        insert(&pool, Meeting { id: "m", created_at: Utc::now(), folder: Some(&folder), transcribed: true }).await;

        let request = PurgeRequest { meeting_ids: vec!["m".into()], orphan_folders: Vec::new() };
        purge(&pool, vec![root.path().to_path_buf()], request).await.unwrap();

        assert_keepers_intact(&keepers);
        assert_eq!(
            status(&pool, vec![root.path().to_path_buf()], "m").await.unwrap(),
            AudioStatus::Absent { reason: AbsentReason::RemovedByUser }
        );

        // Audio that comes back, as after a new import, is audio again.
        std::fs::write(folder.join("audio.mp4"), vec![7u8; 10]).unwrap();
        assert_eq!(
            status(&pool, vec![root.path().to_path_buf()], "m").await.unwrap(),
            AudioStatus::Removable { bytes: 10 }
        );
    }

    #[test]
    fn wire_shapes_match_the_frontend_types() {
        let pending = serde_json::to_value(RetentionEvent::Pending { meetings: 2, bytes: 9, keep_months: 1 }).unwrap();
        assert_eq!(pending, serde_json::json!({ "kind": "pending", "meetings": 2, "bytes": 9, "keep_months": 1 }));
        let purged = serde_json::to_value(RetentionEvent::Purged { meetings: 2, freed_bytes: 9, keep_months: 3 }).unwrap();
        assert_eq!(purged, serde_json::json!({ "kind": "purged", "meetings": 2, "freed_bytes": 9, "keep_months": 3 }));
        let state = serde_json::to_value(RetentionState {
            prefs: AudioRetentionPrefs::default(),
            preview: Preview { meetings: 4, bytes: 8 },
        })
        .unwrap();
        assert_eq!(
            state,
            serde_json::json!({
                "prefs": { "enabled": true, "keep_months": 1, "confirmed": false },
                "preview": { "meetings": 4, "bytes": 8 }
            })
        );
        let reason = serde_json::to_value(AbsentReason::RemovedByRetention).unwrap();
        assert_eq!(reason["code"], "removed_by_retention");
        assert!(reason["text"].as_str().unwrap().contains("automatic clean-up"));
        assert_eq!(serde_json::to_value(AbsentReason::RemovedByUser).unwrap()["code"], "removed_by_user");
    }

    #[test]
    fn the_keep_marker_can_be_set_and_cleared_twice() {
        let root = tempfile::tempdir().unwrap();
        assert!(!audio_files::is_kept(root.path()));
        audio_files::set_kept(root.path(), true).unwrap();
        audio_files::set_kept(root.path(), true).unwrap();
        assert!(audio_files::is_kept(root.path()));
        audio_files::set_kept(root.path(), false).unwrap();
        audio_files::set_kept(root.path(), false).unwrap();
        assert!(!audio_files::is_kept(root.path()));
        assert!(audio_files::set_kept(&root.path().join("missing"), true).is_err());
    }
}
