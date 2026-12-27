//! Database reads and writes for meeting memory.

use super::related::MeetingRecord;
use crate::database::models::DateTimeUtc;
use chrono::{DateTime, Utc};
use sqlx::{FromRow, QueryBuilder, Sqlite, SqlitePool};
use std::collections::HashMap;

#[derive(FromRow)]
struct RecordRow {
    id: String,
    title: String,
    created_at: DateTimeUtc,
    calendar_title: Option<String>,
    calendar_event_id: Option<String>,
    calendar_start: Option<String>,
    calendar_attendees: Option<String>,
    calendar_organizer: Option<String>,
}

impl RecordRow {
    fn into_record(self) -> MeetingRecord {
        // The calendar start is when the meeting was; `created_at` is when
        // the recording began, or the recap's meeting time for imports.
        let date = self
            .calendar_start
            .as_deref()
            .and_then(|start| DateTime::parse_from_rfc3339(start).ok())
            .map(|start| start.with_timezone(&Utc))
            .unwrap_or(self.created_at.0);
        let mut people: Vec<String> = self
            .calendar_attendees
            .as_deref()
            .and_then(|json| serde_json::from_str::<Vec<String>>(json).ok())
            .unwrap_or_default();
        if let Some(organizer) = self.calendar_organizer.filter(|o| !o.trim().is_empty()) {
            if !people.iter().any(|p| p.eq_ignore_ascii_case(&organizer)) {
                people.push(organizer);
            }
        }
        MeetingRecord {
            id: self.id,
            title: self.title,
            calendar_title: self.calendar_title.filter(|t| !t.trim().is_empty()),
            date,
            calendar_event_id: self.calendar_event_id,
            people,
        }
    }
}

/// Every meeting, newest first, without its summary.
pub async fn load_records(pool: &SqlitePool) -> Result<Vec<MeetingRecord>, sqlx::Error> {
    let rows: Vec<RecordRow> = sqlx::query_as(
        "SELECT id, title, created_at, calendar_title, calendar_event_id, calendar_start, \
         calendar_attendees, calendar_organizer FROM meetings",
    )
    .fetch_all(pool)
    .await?;
    let mut records: Vec<MeetingRecord> = rows.into_iter().map(RecordRow::into_record).collect();
    records.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| a.id.cmp(&b.id)));
    Ok(records)
}

/// The summary's markdown from a `summary_processes.result` blob. Edited
/// summaries are saved with their markdown too, so this is what the meeting
/// page shows.
pub fn summary_markdown(result: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(result).ok()?;
    let markdown = value.get("markdown")?.as_str()?.trim();
    (!markdown.is_empty()).then(|| markdown.to_string())
}

/// Summary markdown by meeting id, for the meetings that have one.
pub async fn load_summaries(pool: &SqlitePool, meeting_ids: &[String]) -> Result<HashMap<String, String>, sqlx::Error> {
    if meeting_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::new();
    // SQLite caps bound parameters; 500 per query stays well under it.
    for chunk in meeting_ids.chunks(500) {
        let mut query: QueryBuilder<Sqlite> =
            QueryBuilder::new("SELECT meeting_id, result FROM summary_processes WHERE result IS NOT NULL AND meeting_id IN (");
        let mut separated = query.separated(", ");
        for id in chunk {
            separated.push_bind(id);
        }
        separated.push_unseparated(")");
        let rows: Vec<(String, String)> = query.build_query_as().fetch_all(pool).await?;
        for (id, result) in rows {
            if let Some(markdown) = summary_markdown(&result) {
                out.insert(id, markdown);
            }
        }
    }
    Ok(out)
}

/// The user's done marks for these meetings' items: (meeting id, item key)
/// to done.
pub async fn load_item_states(
    pool: &SqlitePool,
    meeting_ids: &[String],
) -> Result<HashMap<(String, String), bool>, sqlx::Error> {
    if meeting_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut out = HashMap::new();
    for chunk in meeting_ids.chunks(500) {
        let mut query: QueryBuilder<Sqlite> =
            QueryBuilder::new("SELECT meeting_id, item_key, done FROM action_item_states WHERE meeting_id IN (");
        let mut separated = query.separated(", ");
        for id in chunk {
            separated.push_bind(id);
        }
        separated.push_unseparated(")");
        let rows: Vec<(String, String, bool)> = query.build_query_as().fetch_all(pool).await?;
        for (meeting_id, key, done) in rows {
            out.insert((meeting_id, key), done);
        }
    }
    Ok(out)
}

/// Records the user's mark. Returns false when the meeting does not exist.
pub async fn set_item_done(pool: &SqlitePool, meeting_id: &str, item_key: &str, done: bool) -> Result<bool, sqlx::Error> {
    let exists = sqlx::query("SELECT 1 FROM meetings WHERE id = ?")
        .bind(meeting_id)
        .fetch_optional(pool)
        .await?
        .is_some();
    if !exists {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO action_item_states (meeting_id, item_key, done, updated_at) VALUES (?, ?, ?, ?) \
         ON CONFLICT(meeting_id, item_key) DO UPDATE SET done = excluded.done, updated_at = excluded.updated_at",
    )
    .bind(meeting_id)
    .bind(item_key)
    .bind(done)
    .bind(Utc::now().to_rfc3339())
    .execute(pool)
    .await?;
    Ok(true)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) async fn test_pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite pool");
        sqlx::migrate!("./migrations").run(&pool).await.expect("migrations apply");
        pool
    }

    pub(crate) async fn insert_meeting(pool: &SqlitePool, id: &str, title: &str, created_at: &str) {
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES (?, ?, ?, ?)")
            .bind(id)
            .bind(title)
            .bind(created_at)
            .bind(created_at)
            .execute(pool)
            .await
            .unwrap();
    }

    pub(crate) async fn insert_summary(pool: &SqlitePool, id: &str, result: &str) {
        sqlx::query(
            "INSERT INTO summary_processes (meeting_id, status, created_at, updated_at, result) \
             VALUES (?, 'completed', '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z', ?)",
        )
        .bind(id)
        .bind(result)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn summary_hits(pool: &SqlitePool, query: &str) -> Vec<String> {
        sqlx::query_as::<_, (String,)>("SELECT meeting_id FROM summaries_fts WHERE summaries_fts MATCH ? ORDER BY meeting_id")
            .bind(query)
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .map(|(id,)| id)
            .collect()
    }

    #[tokio::test]
    async fn summary_index_follows_inserts_updates_and_deletes() {
        let pool = test_pool().await;
        insert_meeting(&pool, "m1", "One", "2026-12-01T10:00:00Z").await;
        insert_meeting(&pool, "m2", "Two", "2026-12-02T10:00:00Z").await;
        insert_summary(&pool, "m1", r###"{"markdown":"Cutover moved to March"}"###).await;
        // Not JSON, and JSON without markdown: neither fails the write.
        insert_summary(&pool, "m2", "not json").await;
        assert_eq!(summary_hits(&pool, "cutover").await, vec!["m1"]);

        sqlx::query("UPDATE summary_processes SET result = ? WHERE meeting_id = 'm1'")
            .bind(r###"{"markdown":"Budget approved"}"###)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE summary_processes SET result = ? WHERE meeting_id = 'm2'")
            .bind(r###"{"summary_json":[]}"###)
            .execute(&pool)
            .await
            .unwrap();
        assert!(summary_hits(&pool, "cutover").await.is_empty());
        assert_eq!(summary_hits(&pool, "budget").await, vec!["m1"]);

        sqlx::query("DELETE FROM summary_processes WHERE meeting_id = 'm1'").execute(&pool).await.unwrap();
        assert!(summary_hits(&pool, "budget").await.is_empty());
    }

    #[tokio::test]
    async fn summary_index_matches_without_accents() {
        let pool = test_pool().await;
        insert_meeting(&pool, "m1", "Uno", "2026-12-01T10:00:00Z").await;
        insert_summary(&pool, "m1", r###"{"markdown":"Revisión de la migración"}"###).await;
        assert_eq!(summary_hits(&pool, "migracion").await, vec!["m1"]);
    }

    #[tokio::test]
    async fn records_use_the_calendar_start_and_people() {
        let pool = test_pool().await;
        insert_meeting(&pool, "plain", "Plain", "2026-12-01T10:00:00Z").await;
        insert_meeting(&pool, "cal", "Generated", "2026-12-05T10:03:00Z").await;
        sqlx::query(
            "UPDATE meetings SET calendar_title = 'Standup', calendar_event_id = 'S@2026-12-05T10:00:00+00:00', \
             calendar_start = '2026-12-05T10:00:00+00:00', calendar_attendees = '[\"Ana\",\"Bo\"]', \
             calendar_organizer = 'Cy' WHERE id = 'cal'",
        )
        .execute(&pool)
        .await
        .unwrap();

        let records = load_records(&pool).await.unwrap();
        assert_eq!(records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), vec!["cal", "plain"]);
        assert_eq!(records[0].date.to_rfc3339(), "2026-12-05T10:00:00+00:00");
        assert_eq!(records[0].people, vec!["Ana", "Bo", "Cy"]);
        assert_eq!(records[0].calendar_title.as_deref(), Some("Standup"));
        assert_eq!(records[1].date.to_rfc3339(), "2026-12-01T10:00:00+00:00");
        assert!(records[1].people.is_empty());
    }

    #[tokio::test]
    async fn item_marks_round_trip_and_go_with_their_meeting() {
        let pool = test_pool().await;
        insert_meeting(&pool, "m1", "One", "2026-12-01T10:00:00Z").await;
        assert!(set_item_done(&pool, "m1", "k1", true).await.unwrap());
        assert!(set_item_done(&pool, "m1", "k2", true).await.unwrap());
        assert!(set_item_done(&pool, "m1", "k2", false).await.unwrap());
        assert!(!set_item_done(&pool, "missing", "k1", true).await.unwrap());

        let states = load_item_states(&pool, &["m1".to_string()]).await.unwrap();
        assert_eq!(states.get(&("m1".to_string(), "k1".to_string())), Some(&true));
        assert_eq!(states.get(&("m1".to_string(), "k2".to_string())), Some(&false));

        sqlx::query("DELETE FROM meetings WHERE id = 'm1'").execute(&pool).await.unwrap();
        assert!(load_item_states(&pool, &["m1".to_string()]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn summaries_load_by_id_and_skip_rows_without_markdown() {
        let pool = test_pool().await;
        for id in ["a", "b", "c"] {
            insert_meeting(&pool, id, id, "2026-12-01T10:00:00Z").await;
        }
        insert_summary(&pool, "a", r###"{"markdown":"  Alpha  "}"###).await;
        insert_summary(&pool, "b", r###"{"markdown":"   "}"###).await;
        let loaded = load_summaries(&pool, &["a".into(), "b".into(), "c".into()]).await.unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded["a"], "Alpha");
    }

    #[tokio::test]
    async fn migration_indexes_the_summaries_of_an_existing_database() {
        const MEMORY: i64 = 20261224000000;
        let pool = sqlx::sqlite::SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await.unwrap();
        let all = sqlx::migrate!("./migrations");
        for migration in all.iter().filter(|m| m.version < MEMORY) {
            sqlx::raw_sql(migration.sql.as_ref()).execute(&pool).await.unwrap();
        }
        for id in ["recap", "broken", "legacy", "number", "empty"] {
            insert_meeting(&pool, id, id, "2026-12-01T10:00:00Z").await;
        }
        insert_summary(&pool, "recap", r###"{"markdown":"Revisión del presupuesto"}"###).await;
        insert_summary(&pool, "broken", "{\"markdown\":\"presupuesto").await;
        insert_summary(&pool, "legacy", r###"{"SessionSummary":{"title":"presupuesto"}}"###).await;
        insert_summary(&pool, "number", r###"{"markdown":7}"###).await;
        sqlx::query("INSERT INTO summary_processes (meeting_id, status, created_at, updated_at) VALUES ('empty', 'pending', '', '')")
            .execute(&pool)
            .await
            .unwrap();
        for migration in all.iter().filter(|m| m.version >= MEMORY) {
            sqlx::raw_sql(migration.sql.as_ref()).execute(&pool).await.unwrap();
        }
        assert_eq!(summary_hits(&pool, "presupuesto").await, vec!["recap"]);
    }
}
