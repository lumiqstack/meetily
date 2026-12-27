//! The pre-meeting brief: what happened in the meetings an upcoming one
//! follows on from, and which of their action items are still open. Built
//! from stored summaries without calling a model, so it is ready the moment
//! the calendar nudge fires, offline included.

use super::related::{related, BriefTarget, MeetingRecord, Relation};
use super::sections::{action_items, decisions, item_key, overview, same_task};
use super::store;
use crate::calendar::CalendarEvent;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::SqlitePool;
use std::collections::{HashMap, HashSet};

/// Past meetings the brief reads.
const RELATED_LIMIT: usize = 5;
const OVERVIEW_CHARS: usize = 500;
const DECISIONS_PER_MEETING: usize = 5;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BriefMeeting {
    pub id: String,
    pub title: String,
    pub date: DateTime<Utc>,
    pub relation: Relation,
    pub overview: Option<String>,
    pub decisions: Vec<String>,
    pub has_summary: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BriefItem {
    pub meeting_id: String,
    pub meeting_title: String,
    pub meeting_date: DateTime<Utc>,
    pub key: String,
    pub text: String,
    pub owner: Option<String>,
    pub due: Option<String>,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MeetingBrief {
    pub title: String,
    pub start: DateTime<Utc>,
    /// Newest first within the strongest relation.
    pub related: Vec<BriefMeeting>,
    /// Items not marked done, newest meeting first.
    pub open_items: Vec<BriefItem>,
    /// Items marked done, so a mistaken tick can be undone.
    pub done_items: Vec<BriefItem>,
}

impl MeetingBrief {
    pub fn is_empty(&self) -> bool {
        self.related.is_empty()
    }

    /// One line for the system notification, when there is anything to say.
    pub fn notification_line(&self) -> Option<String> {
        match (self.open_items.len(), self.related.len()) {
            (_, 0) => None,
            (0, n) => Some(format!("Brief ready from {n} earlier {}", if n == 1 { "meeting" } else { "meetings" })),
            (1, _) => Some("1 open item from earlier meetings".to_string()),
            (n, _) => Some(format!("{n} open items from earlier meetings")),
        }
    }
}

pub fn target_for_event(event: &CalendarEvent) -> BriefTarget {
    let mut people = event.attendees.clone();
    if let Some(organizer) = event.organizer.as_ref().filter(|o| !o.trim().is_empty()) {
        if !people.iter().any(|p| p.eq_ignore_ascii_case(organizer)) {
            people.push(organizer.clone());
        }
    }
    BriefTarget {
        title: event.title.clone(),
        start: event.start,
        event_id: Some(event.id.clone()),
        people,
    }
}

fn display_title(record: &MeetingRecord) -> String {
    record.calendar_title.clone().unwrap_or_else(|| record.title.clone())
}

/// Assembles the brief from what the store holds. Pure.
pub fn assemble(
    target: &BriefTarget,
    related_meetings: Vec<(MeetingRecord, Relation)>,
    summaries: &HashMap<String, String>,
    states: &HashMap<(String, String), bool>,
) -> MeetingBrief {
    let mut seen_keys = HashSet::new();
    let mut seen_texts: Vec<String> = Vec::new();
    let mut open_items = Vec::new();
    let mut done_items = Vec::new();

    // Items newest meeting first, so a task carried over from week to week
    // shows once, from the latest meeting that lists it, with that
    // meeting's state: one a later meeting marked done stays done even when
    // its wording changed a little.
    let mut by_date: Vec<&(MeetingRecord, Relation)> = related_meetings.iter().collect();
    by_date.sort_by(|(a, _), (b, _)| b.date.cmp(&a.date));
    for (record, _) in by_date {
        let Some(markdown) = summaries.get(&record.id) else { continue };
        // Compared with newer meetings only: two similar tasks of one meeting
        // ("Review the Q1 report", "Review the Q2 report") are two tasks.
        let mut texts = Vec::new();
        for item in action_items(markdown) {
            let key = item_key(&item.text);
            if !seen_keys.insert(key.clone()) || seen_texts.iter().any(|newer| same_task(newer, &item.text)) {
                continue;
            }
            texts.push(item.text.clone());
            let done = states.get(&(record.id.clone(), key.clone())).copied().unwrap_or(item.checked);
            let entry = BriefItem {
                meeting_id: record.id.clone(),
                meeting_title: display_title(record),
                meeting_date: record.date,
                key,
                text: item.text,
                owner: item.owner,
                due: item.due,
                done,
            };
            if done {
                done_items.push(entry);
            } else {
                open_items.push(entry);
            }
        }
        seen_texts.extend(texts);
    }

    let related = related_meetings
        .into_iter()
        .map(|(record, relation)| {
            let markdown = summaries.get(&record.id);
            BriefMeeting {
                title: display_title(&record),
                overview: markdown.and_then(|m| overview(m, OVERVIEW_CHARS)),
                decisions: markdown
                    .map(|m| decisions(m).into_iter().take(DECISIONS_PER_MEETING).collect())
                    .unwrap_or_default(),
                has_summary: markdown.is_some(),
                id: record.id,
                date: record.date,
                relation,
            }
        })
        .collect();

    MeetingBrief {
        title: target.title.clone(),
        start: target.start,
        related,
        open_items,
        done_items,
    }
}

pub async fn build(pool: &SqlitePool, target: &BriefTarget) -> Result<MeetingBrief, sqlx::Error> {
    let records = store::load_records(pool).await?;
    let found = related(target, &records, RELATED_LIMIT);
    let ids: Vec<String> = found.iter().map(|(r, _)| r.id.clone()).collect();
    let summaries = store::load_summaries(pool, &ids).await?;
    let states = store::load_item_states(pool, &ids).await?;
    Ok(assemble(target, found, &summaries, &states))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::types::SourceKind;
    use crate::memory::store::tests::{insert_meeting, insert_summary, test_pool};
    use chrono::TimeZone;

    fn event(title: &str, id: &str) -> CalendarEvent {
        CalendarEvent {
            id: id.to_string(),
            source: SourceKind::OutlookCom,
            title: title.to_string(),
            start: Utc.with_ymd_and_hms(2026, 12, 20, 15, 0, 0).unwrap(),
            end: Utc.with_ymd_and_hms(2026, 12, 20, 15, 30, 0).unwrap(),
            organizer: Some("Cy".to_string()),
            attendees: vec!["Ana".to_string(), "cy".to_string()],
            location: None,
            body: None,
            teams_join_url: None,
            is_recurring_instance: true,
        }
    }

    #[test]
    fn target_adds_the_organizer_once() {
        let target = target_for_event(&event("Standup", "S@2026-12-20T15:00:00+00:00"));
        assert_eq!(target.people, vec!["Ana", "cy"]);
        let mut e = event("Standup", "x");
        e.organizer = Some("Dee".to_string());
        assert_eq!(target_for_event(&e).people, vec!["Ana", "cy", "Dee"]);
    }

    #[tokio::test]
    async fn brief_carries_open_items_once_and_respects_marks() {
        let pool = test_pool().await;
        insert_meeting(&pool, "w1", "Standup", "2026-12-06T15:00:00Z").await;
        insert_meeting(&pool, "w2", "Standup", "2026-12-13T15:00:00Z").await;
        insert_meeting(&pool, "other", "Budget review", "2026-12-14T15:00:00Z").await;
        insert_summary(
            &pool,
            "w1",
            r###"{"markdown":"## Summary\n\nFirst week.\n\n## Action Items\n\n- Send the plan\n- Book the room\n- [x] Old done task"}"###,
        )
        .await;
        insert_summary(
            &pool,
            "w2",
            r###"{"markdown":"## Summary\n\nSecond week.\n\n## Key Decisions\n\n- Ship on Friday\n\n## Action Items\n\n- Send the plan!\n- Fix the build"}"###,
        )
        .await;
        insert_summary(&pool, "other", r###"{"markdown":"## Action Items\n\n- Unrelated"}"###).await;
        store::set_item_done(&pool, "w1", &item_key("Book the room"), true).await.unwrap();

        let brief = build(&pool, &target_for_event(&event("Standup", "x"))).await.unwrap();

        let related: Vec<&str> = brief.related.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(related, vec!["w2", "w1"]);
        assert_eq!(brief.related[0].overview.as_deref(), Some("Second week."));
        assert_eq!(brief.related[0].decisions, vec!["Ship on Friday"]);
        assert_eq!(brief.related[0].relation, Relation::SameTitle);

        let open: Vec<(&str, &str)> = brief.open_items.iter().map(|i| (i.meeting_id.as_str(), i.text.as_str())).collect();
        // "Send the plan" appears in both weeks; it shows once, from week 2.
        assert_eq!(open, vec![("w2", "Send the plan!"), ("w2", "Fix the build")]);
        let done: Vec<&str> = brief.done_items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(done, vec!["Book the room", "Old done task"]);
    }

    #[tokio::test]
    async fn unticking_a_summary_checkbox_reopens_the_item() {
        let pool = test_pool().await;
        insert_meeting(&pool, "w1", "Standup", "2026-12-06T15:00:00Z").await;
        insert_summary(&pool, "w1", r###"{"markdown":"## Follow-up tasks\n\n- [x] Old done task"}"###).await;
        store::set_item_done(&pool, "w1", &item_key("Old done task"), false).await.unwrap();
        let brief = build(&pool, &target_for_event(&event("Standup", "x"))).await.unwrap();
        assert_eq!(brief.open_items.len(), 1);
        assert!(brief.done_items.is_empty());
    }

    #[test]
    fn notification_line_counts_open_items_then_meetings() {
        let target = target_for_event(&event("Standup", "x"));
        let empty = assemble(&target, vec![], &HashMap::new(), &HashMap::new());
        assert_eq!(empty.notification_line(), None);

        let record = MeetingRecord {
            id: "w1".into(),
            title: "Standup".into(),
            calendar_title: None,
            date: Utc.with_ymd_and_hms(2026, 12, 13, 15, 0, 0).unwrap(),
            calendar_event_id: None,
            people: vec![],
        };
        let summaries = HashMap::from([("w1".to_string(), "## Action Items\n- One\n- Two".to_string())]);
        let brief = assemble(&target, vec![(record.clone(), Relation::SameTitle)], &summaries, &HashMap::new());
        assert_eq!(brief.notification_line().as_deref(), Some("2 open items from earlier meetings"));
        let brief = assemble(&target, vec![(record, Relation::SameTitle)], &HashMap::new(), &HashMap::new());
        assert_eq!(brief.notification_line().as_deref(), Some("Brief ready from 1 earlier meeting"));
    }

    #[tokio::test]
    async fn a_meeting_with_no_history_has_an_empty_brief() {
        let pool = test_pool().await;
        insert_meeting(&pool, "w1", "Something else", "2026-12-06T15:00:00Z").await;
        let brief = build(&pool, &target_for_event(&event("Standup", "x"))).await.unwrap();
        assert!(brief.is_empty());
        assert!(brief.open_items.is_empty());
    }

    #[tokio::test]
    async fn a_related_meeting_without_a_summary_is_listed_without_items() {
        let pool = test_pool().await;
        insert_meeting(&pool, "w1", "Standup", "2026-12-06T15:00:00Z").await;
        let brief = build(&pool, &target_for_event(&event("Standup", "x"))).await.unwrap();
        assert_eq!(brief.related.len(), 1);
        assert!(!brief.related[0].has_summary);
        assert_eq!(brief.related[0].overview, None);
    }

    #[tokio::test]
    async fn similar_tasks_of_one_meeting_are_all_kept() {
        let pool = test_pool().await;
        insert_meeting(&pool, "w1", "Standup", "2026-12-06T15:00:00Z").await;
        insert_summary(
            &pool,
            "w1",
            r###"{"markdown":"## Action Items\n\n- Review the Q1 budget report\n- Review the Q2 budget report\n- Review the Q2 budget report"}"###,
        )
        .await;
        let brief = build(&pool, &target_for_event(&event("Standup", "x"))).await.unwrap();
        let open: Vec<&str> = brief.open_items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(open, vec!["Review the Q1 budget report", "Review the Q2 budget report"]);
    }
}
