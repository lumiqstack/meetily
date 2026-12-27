//! Which past meetings an upcoming one follows on from: the same recurring
//! series, the same subject, or the same people. Pure, so the rules are
//! tested without a database or a calendar.

use super::sections::words;
use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

/// What the brief knows about a past meeting before reading its summary.
#[derive(Debug, Clone, PartialEq)]
pub struct MeetingRecord {
    pub id: String,
    /// The meeting's own title, which a generated summary may have replaced.
    pub title: String,
    /// The calendar subject it was recorded against, when matched.
    pub calendar_title: Option<String>,
    pub date: DateTime<Utc>,
    pub calendar_event_id: Option<String>,
    /// Attendees and organizer from the calendar match.
    pub people: Vec<String>,
}

/// The meeting a brief is for.
#[derive(Debug, Clone, PartialEq)]
pub struct BriefTarget {
    pub title: String,
    pub start: DateTime<Utc>,
    pub event_id: Option<String>,
    pub people: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Relation {
    /// Another occurrence of the same recurring Outlook series.
    SameSeries,
    /// The same subject, once dates and numbers are ignored.
    SameTitle,
    /// Shares people with the upcoming meeting.
    SharedPeople { count: usize },
}

impl Relation {
    fn rank(self) -> usize {
        match self {
            Relation::SameSeries => 3,
            Relation::SameTitle => 2,
            Relation::SharedPeople { .. } => 1,
        }
    }
}

/// The first 16 bytes of every global appointment id, in hex.
const GLOBAL_ID_PREFIX: &str = "040000008200E00074C5B7101A82E008";

/// The series part of an Outlook event id. A recurring instance's id is the
/// global appointment id, `@`, then the occurrence start (see
/// `outlook_com::build_event`); a one-off meeting has no series. An
/// occurrence that was moved or edited carries its original date in the four
/// bytes after the prefix ([MS-OXOCAL] 2.2.1.27), zero in the others, so
/// they are cleared here.
pub fn series_key(event_id: &str) -> Option<String> {
    let (series, occurrence) = event_id.rsplit_once('@')?;
    DateTime::parse_from_rfc3339(occurrence).ok()?;
    let date = GLOBAL_ID_PREFIX.len()..GLOBAL_ID_PREFIX.len() + 8;
    let has_date = series.get(..date.start).is_some_and(|p| p.eq_ignore_ascii_case(GLOBAL_ID_PREFIX))
        && series.get(date.clone()).is_some();
    let mut key = series.to_string();
    if has_date {
        key.replace_range(date, "00000000");
    }
    (!key.is_empty()).then_some(key)
}

/// Subject words without dates, numbers, reply prefixes or punctuation, so
/// "Weekly sync 12/03" and "Weekly Sync – 19 Mar" compare equal.
pub fn title_key(title: &str) -> String {
    const NOISE: &[&str] = &[
        "re", "fw", "fwd", "rv", "canceled", "cancelled", "cancelado", "updated", "invitation", "jan", "feb", "mar",
        "apr", "may", "jun", "jul", "aug", "sep", "sept", "oct", "nov", "dec", "ene", "abr", "ago", "dic",
        "january", "february", "march", "april", "june", "july", "august", "september", "october", "november",
        "december", "enero", "febrero", "marzo", "abril", "mayo", "junio", "julio", "agosto", "septiembre",
        "setiembre", "octubre", "noviembre", "diciembre",
    ];
    words(title)
        .into_iter()
        .filter(|w| !w.chars().any(|c| c.is_ascii_digit()) && !NOISE.contains(&w.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn person_key(name: &str) -> String {
    words(name).join(" ")
}

/// People who are in so many meetings that sharing them says nothing: in
/// practice the user, who is on every invitation. Counted only once there
/// are enough meetings with attendees to tell.
fn everywhere(records: &[MeetingRecord]) -> HashSet<String> {
    let with_people: Vec<&MeetingRecord> = records.iter().filter(|r| !r.people.is_empty()).collect();
    if with_people.len() < 6 {
        return HashSet::new();
    }
    let mut counts: HashMap<String, usize> = HashMap::new();
    for record in &with_people {
        let unique: HashSet<String> = record.people.iter().map(|p| person_key(p)).collect();
        for person in unique {
            *counts.entry(person).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .filter(|(_, count)| *count * 2 > with_people.len())
        .map(|(person, _)| person)
        .collect()
}

/// Past meetings related to `target`, best reason first and newest first
/// within a reason, at most `limit`. Only meetings that started before the
/// target count, so the meeting being recorded now never relates to itself.
pub fn related(target: &BriefTarget, records: &[MeetingRecord], limit: usize) -> Vec<(MeetingRecord, Relation)> {
    let target_series = target.event_id.as_deref().and_then(series_key);
    let target_title = title_key(&target.title);
    let common = everywhere(records);
    let target_people: HashSet<String> = target
        .people
        .iter()
        .map(|p| person_key(p))
        .filter(|p| !p.is_empty() && !common.contains(p))
        .collect();

    let mut found: Vec<(MeetingRecord, Relation)> = records
        .iter()
        .filter(|record| record.date < target.start)
        .filter_map(|record| {
            let series = record.calendar_event_id.as_deref().and_then(series_key);
            if target_series.is_some() && series == target_series {
                return Some((record.clone(), Relation::SameSeries));
            }
            let same_title = !target_title.is_empty()
                && target_title.chars().count() >= 3
                && [Some(record.title.as_str()), record.calendar_title.as_deref()]
                    .into_iter()
                    .flatten()
                    .any(|title| title_key(title) == target_title);
            if same_title {
                return Some((record.clone(), Relation::SameTitle));
            }
            let people: HashSet<String> = record.people.iter().map(|p| person_key(p)).collect();
            let shared = target_people.intersection(&people).count();
            // Two shared people, or the one other person of a one-to-one.
            let enough = shared >= 2 || (shared == 1 && target_people.len() == 1);
            enough.then(|| (record.clone(), Relation::SharedPeople { count: shared }))
        })
        .collect();

    found.sort_by(|(a, ra), (b, rb)| {
        rb.rank()
            .cmp(&ra.rank())
            .then_with(|| match (ra, rb) {
                (Relation::SharedPeople { count: x }, Relation::SharedPeople { count: y }) => y.cmp(x),
                _ => std::cmp::Ordering::Equal,
            })
            .then_with(|| b.date.cmp(&a.date))
    });
    found.truncate(limit);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn day(d: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, d, 15, 0, 0).unwrap()
    }

    fn record(id: &str, title: &str, d: u32, event_id: Option<&str>, people: &[&str]) -> MeetingRecord {
        MeetingRecord {
            id: id.to_string(),
            title: title.to_string(),
            calendar_title: None,
            date: day(d),
            calendar_event_id: event_id.map(str::to_string),
            people: people.iter().map(|p| p.to_string()).collect(),
        }
    }

    fn target(title: &str, event_id: Option<&str>, people: &[&str]) -> BriefTarget {
        BriefTarget {
            title: title.to_string(),
            start: day(20),
            event_id: event_id.map(str::to_string),
            people: people.iter().map(|p| p.to_string()).collect(),
        }
    }

    fn ids(found: &[(MeetingRecord, Relation)]) -> Vec<&str> {
        found.iter().map(|(r, _)| r.id.as_str()).collect()
    }

    #[test]
    fn series_key_needs_an_occurrence_stamp() {
        assert_eq!(series_key("0400ABC@2026-12-03T15:00:00+00:00"), Some("0400ABC".to_string()));
        assert_eq!(series_key("0400ABC"), None);
        assert_eq!(series_key("someone@example.com"), None);
    }

    #[test]
    fn title_key_ignores_dates_numbers_and_prefixes() {
        assert_eq!(title_key("Weekly Sync – 12/03"), "weekly sync");
        assert_eq!(title_key("RE: Weekly sync 19 Mar"), "weekly sync");
        assert_eq!(title_key("Revisión semanal"), "revision semanal");
    }

    #[test]
    fn same_series_ranks_first_then_newest() {
        let records = vec![
            record("old-series", "Standup", 3, Some("S1@2026-12-03T15:00:00+00:00"), &[]),
            record("new-series", "Generated heading", 10, Some("S1@2026-12-10T15:00:00+00:00"), &[]),
            record("same-title", "Standup", 15, None, &[]),
            record("other-series", "Standup", 16, Some("S2@2026-12-16T15:00:00+00:00"), &[]),
        ];
        let found = related(&target("Standup", Some("S1@2026-12-20T15:00:00+00:00"), &[]), &records, 10);
        assert_eq!(ids(&found), vec!["new-series", "old-series", "other-series", "same-title"]);
        assert_eq!(found[0].1, Relation::SameSeries);
        assert_eq!(found[2].1, Relation::SameTitle);
    }

    #[test]
    fn calendar_subject_matches_when_the_title_was_replaced() {
        let mut r = record("m", "Cutover plan and budget", 10, None, &[]);
        r.calendar_title = Some("Client workshop".to_string());
        let found = related(&target("Client Workshop", None, &[]), &[r], 5);
        assert_eq!(ids(&found), vec!["m"]);
    }

    #[test]
    fn meetings_after_the_target_start_are_left_out() {
        let records = vec![record("later", "Standup", 21, None, &[]), record("earlier", "Standup", 19, None, &[])];
        assert_eq!(ids(&related(&target("Standup", None, &[]), &records, 5)), vec!["earlier"]);
    }

    #[test]
    fn people_shared_with_everyone_do_not_count() {
        // "Me" is on every invitation; only Ana and Bo say anything.
        let mut records: Vec<MeetingRecord> = (1..=6)
            .map(|d| record(&format!("filler-{d}"), &format!("Topic {d} x{d}"), d, None, &["Me", &format!("P{d}")]))
            .collect();
        records.push(record("ana-bo", "Planning", 10, None, &["Me", "Ana", "Bo"]));
        records.push(record("ana-only", "Review", 11, None, &["Me", "Ana", "Cy"]));
        let found = related(&target("Something new", None, &["Me", "Ana", "Bo"]), &records, 5);
        assert_eq!(ids(&found), vec!["ana-bo"]);
        assert_eq!(found[0].1, Relation::SharedPeople { count: 2 });
    }

    #[test]
    fn one_to_one_matches_on_the_other_person() {
        let records = vec![record("1on1", "Catch-up", 10, None, &["Ana"]), record("x", "Other", 11, None, &["Bo"])];
        let found = related(&target("Ana / me", None, &["ana"]), &records, 5);
        assert_eq!(ids(&found), vec!["1on1"]);
    }

    #[test]
    fn a_short_or_empty_subject_matches_nothing_by_title() {
        let records = vec![record("a", "1:1", 10, None, &[]), record("b", "", 11, None, &[])];
        assert!(related(&target("1:1", None, &[]), &records, 5).is_empty());
    }

    #[test]
    fn limit_keeps_the_best() {
        let records: Vec<MeetingRecord> = (1..=8).map(|d| record(&format!("s{d}"), "Standup", d, None, &[])).collect();
        assert_eq!(ids(&related(&target("Standup", None, &[]), &records, 3)), vec!["s8", "s7", "s6"]);
    }

    #[test]
    fn a_moved_occurrence_belongs_to_its_series() {
        // Bytes 17 to 20 of the id hold the original date of a changed
        // occurrence and are zero for the others.
        let series = "040000008200E00074C5B7101A82E00800000000B0A1C2D3E4F5DA01000000000000000010000000AABBCCDDEEFF00112233445566778899";
        let moved = "040000008200E00074C5B7101A82E00807EA0C0AB0A1C2D3E4F5DA01000000000000000010000000AABBCCDDEEFF00112233445566778899";
        let records = vec![record("moved", "1:1", 11, Some(&format!("{moved}@2026-12-11T15:00:00+00:00")), &[])];
        let found = related(&target("1:1", Some(&format!("{series}@2026-12-20T15:00:00+00:00")), &[]), &records, 5);
        assert_eq!(ids(&found), vec!["moved"]);
        assert_eq!(found[0].1, Relation::SameSeries);
    }

    #[test]
    fn title_key_ignores_full_month_names() {
        assert_eq!(title_key("Steering committee December 12"), title_key("Steering committee January 9"));
        assert_eq!(title_key("Comité 5 de enero"), title_key("Comité 2 de febrero"));
    }
}
