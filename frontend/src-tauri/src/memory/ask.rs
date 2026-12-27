//! Answers a question across meetings: finds the summaries and transcript
//! passages that mention it with the full-text indexes, packs the best of
//! them into the model's context as numbered sources, and asks the model
//! configured for summaries to answer citing those numbers. Nothing leaves
//! the machine unless that model is a cloud one.

use super::related::MeetingRecord;
use super::sections::{fold, heading_text, truncate_chars};
use super::store;
use crate::summary::llm_target::LlmTarget;
use crate::summary::processor::{clean_llm_markdown_detailed, rough_token_count};
use chrono::{DateTime, Local, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::{HashMap, HashSet};
use tokio_util::sync::CancellationToken;

/// Which meetings a question covers. Empty means all of them.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct AskScope {
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub meeting_ids: Option<Vec<String>>,
}

impl AskScope {
    fn contains(&self, record: &MeetingRecord) -> bool {
        self.from.map_or(true, |from| record.date >= from)
            && self.to.map_or(true, |to| record.date <= to)
            && self.meeting_ids.as_ref().map_or(true, |ids| ids.iter().any(|id| id == &record.id))
    }

    fn is_narrow(&self) -> bool {
        self.from.is_some() || self.to.is_some() || self.meeting_ids.is_some()
    }
}

/// An earlier question and answer of the same conversation.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AskTurn {
    pub question: String,
    pub answer: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Summary,
    Transcript,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AskSource {
    /// The number the answer cites, from 1.
    pub index: usize,
    pub meeting_id: String,
    pub title: String,
    pub date: DateTime<Utc>,
    pub kind: SourceKind,
    /// A short piece of the source for the reader.
    pub excerpt: String,
    /// Recording time of a transcript passage, in seconds.
    pub at_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AskAnswer {
    pub answer: String,
    pub sources: Vec<AskSource>,
    /// Source numbers the answer cites, in order of first citation.
    pub cited: Vec<usize>,
    /// `provider · model`, for the reader.
    pub model: String,
    /// Meetings the question covered.
    pub meetings_in_scope: usize,
}

/// A source before numbering.
#[derive(Debug, Clone, PartialEq)]
struct Candidate {
    meeting_id: String,
    title: String,
    date: DateTime<Utc>,
    kind: SourceKind,
    text: String,
    at_seconds: Option<f64>,
}

const STOPWORDS: &[&str] = &[
    // English
    "a", "about", "above", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as", "at", "be",
    "been", "before", "being", "between", "both", "but", "by", "can", "could", "did", "do", "does", "doing", "done",
    "for", "from", "get", "got", "had", "has", "have", "having", "he", "her", "here", "him", "his", "how", "i", "if",
    "in", "into", "is", "it", "its", "just", "last", "let", "me", "meeting", "meetings", "more", "most", "my", "no",
    "not", "now", "of", "on", "once", "only", "or", "other", "our", "out", "over", "said", "say", "says", "she",
    "should", "so", "some", "such", "tell", "than", "that", "the", "their", "them", "then", "there", "these", "they",
    "this", "those", "through", "to", "too", "under", "up", "us", "very", "was", "we", "were", "what", "when",
    "where", "which", "while", "who", "whom", "why", "will", "with", "would", "you", "your", "talk", "talked",
    "discuss", "discussed", "mention", "mentioned", "anything", "something", "know", "summarize", "summary",
    // The period is the date range's job, and "next week" in one summary
    // says nothing about what happened this week.
    "today", "yesterday", "tomorrow", "week", "weeks", "month", "months", "happen", "happened",
    // Spanish
    "al", "algo", "como", "con", "cual", "cuales", "cuando", "de", "del", "donde", "dijo", "dijeron", "el", "ella",
    "ellos", "en", "es", "esa", "ese", "eso", "esta", "este", "esto", "fue", "fueron", "ha", "han", "hay", "la",
    "las", "le", "les", "lo", "los", "mas", "me", "mi", "muy", "nos", "o", "para", "pero", "por", "que", "quien",
    "se", "sobre", "su", "sus", "un", "una", "uno", "y", "ya", "reunion", "reuniones", "hablamos", "dijimos",
    "hoy", "ayer", "manana", "semana", "semanas", "mes", "meses", "paso", "pasado", "pasada",
];

/// Removes a common English or Spanish ending so a prefix search finds
/// the other forms of the word. Never shorter than four letters.
fn stem(word: &str) -> String {
    const SUFFIXES: &[&str] = &[
        "aciones", "ciones", "iones", "ations", "ation", "cion", "sion", "mente", "amos", "emos", "imos", "ings", "ing", "edly", "ers",
        "ed", "es", "s", "ados", "adas", "ado", "ada", "idos", "ido", "ar", "er", "ir",
    ];
    if word.chars().count() < 6 {
        return word.to_string();
    }
    for suffix in SUFFIXES {
        if let Some(stem) = word.strip_suffix(suffix) {
            if stem.chars().count() >= 4 {
                return stem.to_string();
            }
        }
    }
    word.to_string()
}

/// The words of a question worth searching for, stemmed and without
/// stopwords. Short words count when they carry a digit or were written in
/// capitals (Q1, FX, BSM).
pub fn question_terms(question: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    question
        .split(|c: char| !c.is_alphanumeric())
        .filter(|raw| !raw.is_empty())
        .filter_map(|raw| {
            let word = fold(raw);
            let acronym = raw.chars().count() >= 2 && raw.chars().all(|c| c.is_uppercase() || c.is_ascii_digit());
            let has_digit = raw.chars().any(|c| c.is_ascii_digit());
            if STOPWORDS.contains(&word.as_str()) && !acronym {
                return None;
            }
            if word.chars().count() < 3 && !acronym && !has_digit {
                return None;
            }
            Some(stem(&word))
        })
        .filter(|term| seen.insert(term.clone()))
        .take(10)
        .collect()
}

/// Any of the terms, each as a prefix: the ranking puts passages with more
/// of them first.
pub fn fts_expr(terms: &[String]) -> Option<String> {
    let parts: Vec<String> = terms
        .iter()
        .map(|term| term.replace('"', ""))
        .filter(|term| !term.is_empty())
        .map(|term| format!("\"{term}\"*"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" OR "))
}

static CITATION: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[(\d+(?:\s*,\s*\d+)*)\]").unwrap());

/// Source numbers cited as `[2]` or `[2, 3]`, first citation first, only
/// numbers that exist.
pub fn citations(answer: &str, source_count: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for capture in CITATION.captures_iter(answer) {
        for number in capture[1].split(',') {
            if let Ok(n) = number.trim().parse::<usize>() {
                if (1..=source_count).contains(&n) && !out.contains(&n) {
                    out.push(n);
                }
            }
        }
    }
    out
}

fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn local_date(date: DateTime<Utc>) -> String {
    date.with_timezone(&Local).format("%a %-d %b %Y, %H:%M").to_string()
}

const SYSTEM_PROMPT: &str = "You answer questions about the user's own past meetings. Use only the numbered sources \
given; they are summaries and transcript passages of those meetings. Cite each statement with the number of the \
source it comes from in square brackets, like [2] or [1, 3]. If the sources do not answer the question, say so \
plainly and do not guess. When the question is about time, use the meeting dates. Answer in the language the \
question is written in. Be brief: a few sentences or a short list. Do not repeat the question, describe the \
sources or add a heading.";

fn build_user_prompt(question: &str, history: &[AskTurn], sources: &[Candidate], today: &str) -> String {
    let mut prompt = format!("Today is {today}.\n\n<sources>\n");
    for (i, source) in sources.iter().enumerate() {
        let what = match (source.kind, source.at_seconds) {
            (SourceKind::Summary, _) => "summary".to_string(),
            (SourceKind::Transcript, Some(at)) => format!("transcript at {}", clock(at)),
            (SourceKind::Transcript, None) => "transcript".to_string(),
        };
        prompt.push_str(&format!(
            "[{}] \"{}\", {}, {}\n{}\n\n",
            i + 1,
            source.title,
            local_date(source.date),
            what,
            source.text.trim()
        ));
    }
    prompt.push_str("</sources>\n\n");
    if !history.is_empty() {
        prompt.push_str("Earlier in this conversation:\n");
        for turn in history {
            prompt.push_str(&format!(
                "Q: {}\nA: {}\n",
                turn.question.trim(),
                truncate_chars(turn.answer.trim(), 800)
            ));
        }
        prompt.push('\n');
    }
    prompt.push_str(&format!("Question: {}", question.trim()));
    prompt
}

/// The candidates that fit `budget` tokens, in the order given. One that
/// does not fit is skipped, so a long summary never blocks the short
/// passages after it.
fn pack(candidates: Vec<Candidate>, budget: usize) -> Vec<Candidate> {
    let mut used = 0;
    let mut out = Vec::new();
    for candidate in candidates {
        // Title, date and number cost about 30 tokens.
        let cost = rough_token_count(&candidate.text) + 30;
        if used + cost > budget {
            continue;
        }
        used += cost;
        out.push(candidate);
    }
    out
}

/// Alternates the two lists, best of each first, so the answer sees both
/// what was concluded and what was said.
fn interleave(a: Vec<Candidate>, b: Vec<Candidate>) -> Vec<Candidate> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let mut a = a.into_iter();
    let mut b = b.into_iter();
    loop {
        match (a.next(), b.next()) {
            (None, None) => break,
            (x, y) => out.extend(x.into_iter().chain(y)),
        }
    }
    out
}

const SUMMARY_SOURCES: usize = 8;
const SUMMARY_CHARS: usize = 6000;
const PASSAGES: usize = 10;
const PASSAGES_PER_MEETING: usize = 3;
/// Segments either side of a hit, so a passage reads as a conversation.
const PASSAGE_RADIUS: usize = 3;
const PASSAGE_CHARS: usize = 1500;
/// Most summaries read when a scope is read whole.
const READ_WHOLE_SCOPE: usize = 12;
/// Prompt tokens kept for the instructions, the history and the answer.
const PROMPT_RESERVE: usize = 1500;
const MAX_SOURCE_TOKENS: usize = 24_000;

/// `scope_ids` is a JSON array of the meetings in scope. They are filtered in
/// the query, because the limit would otherwise fill up with better matches
/// from other meetings.
async fn summary_hits(pool: &SqlitePool, expr: &str, scope_ids: &str) -> Result<Vec<String>, sqlx::Error> {
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT meeting_id FROM summaries_fts WHERE summaries_fts MATCH ? \
         AND meeting_id IN (SELECT value FROM json_each(?)) ORDER BY bm25(summaries_fts) LIMIT 80",
    )
    .bind(expr)
    .bind(scope_ids)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

async fn transcript_hits(pool: &SqlitePool, expr: &str, scope_ids: &str) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT t.meeting_id, t.rowid FROM transcripts_fts JOIN transcripts t ON t.rowid = transcripts_fts.rowid \
         WHERE transcripts_fts MATCH ? AND t.meeting_id IN (SELECT value FROM json_each(?)) \
         ORDER BY bm25(transcripts_fts) LIMIT 300",
    )
    .bind(expr)
    .bind(scope_ids)
    .fetch_all(pool)
    .await
}

struct Segment {
    rowid: i64,
    text: String,
    at_seconds: Option<f64>,
    speaker: Option<String>,
}

async fn meeting_segments(pool: &SqlitePool, meeting_id: &str) -> Result<Vec<Segment>, sqlx::Error> {
    let rows: Vec<(i64, String, Option<f64>, Option<String>)> = sqlx::query_as(
        "SELECT rowid, transcript, audio_start_time, speaker FROM transcripts WHERE meeting_id = ? \
         ORDER BY audio_start_time IS NULL, audio_start_time, rowid",
    )
    .bind(meeting_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(rowid, text, at_seconds, speaker)| Segment { rowid, text, at_seconds, speaker })
        .collect())
}

fn passage_text(segments: &[Segment]) -> String {
    let mut out = String::new();
    for segment in segments {
        let text = segment.text.trim();
        if text.is_empty() {
            continue;
        }
        match segment.speaker.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(speaker) => out.push_str(&format!("{speaker}: {text}\n")),
            None => out.push_str(&format!("{text}\n")),
        }
    }
    truncate_chars(out.trim_end(), PASSAGE_CHARS)
}

/// The segments around a hit that fit a passage, nearest first, so that long
/// segments before the hit never push it out.
fn passage_range(segments: &[Segment], hit: usize) -> std::ops::Range<usize> {
    let chars = |i: usize| {
        let segment = &segments[i];
        segment.text.chars().count() + segment.speaker.as_deref().map_or(0, |s| s.chars().count() + 2) + 1
    };
    let (mut start, mut end) = (hit, hit + 1);
    let mut used = chars(hit);
    let (mut before, mut after) = (true, true);
    for _ in 0..PASSAGE_RADIUS {
        before = before && start > 0 && used + chars(start - 1) <= PASSAGE_CHARS;
        if before {
            start -= 1;
            used += chars(start);
        }
        after = after && end < segments.len() && used + chars(end) <= PASSAGE_CHARS;
        if after {
            used += chars(end);
            end += 1;
        }
    }
    start..end
}

/// Where the first word that starts with a term begins, in characters.
fn term_position(line: &str, terms: &[String]) -> Option<usize> {
    let mut at = 0;
    for word in line.split(|c: char| !c.is_alphanumeric()) {
        let folded = fold(word);
        if !word.is_empty() && terms.iter().any(|term| folded.starts_with(term.as_str())) {
            return Some(at);
        }
        at += word.chars().count() + 1;
    }
    None
}

/// At most `max` characters of a line, a quarter of them before its term.
fn clip_around_term(line: &str, terms: &[String], max: usize) -> String {
    let start = term_position(line, terms).unwrap_or(0).saturating_sub(max / 4);
    let text: String = line.chars().skip(start).take(max.saturating_sub(2)).collect();
    format!("{}{}…", if start > 0 { "…" } else { "" }, text.trim())
}

/// A summary cut to `max` characters. A long one keeps the lines that mention
/// a term, each with its heading, then as much of the opening as fits: the
/// tasks of a long recap are at its end.
fn summary_text(markdown: &str, terms: &[String], max: usize) -> String {
    if markdown.chars().count() <= max {
        return markdown.to_string();
    }
    let lines: Vec<&str> = markdown.lines().collect();
    let mut wanted = Vec::new();
    let mut heading = None;
    for (i, line) in lines.iter().enumerate() {
        if heading_text(line.trim()).is_some() {
            heading = Some(i);
        }
        if term_position(line, terms).is_some() {
            wanted.extend(heading);
            wanted.push(i);
        }
    }
    if wanted.is_empty() {
        return truncate_chars(markdown, max);
    }
    let mut kept = std::collections::BTreeMap::new();
    let mut used = 0;
    // Three more per line cover its newline and a mark for a gap.
    let cost = |i: usize| lines[i].chars().count() + 3;
    for i in wanted {
        if kept.contains_key(&i) {
            continue;
        }
        let left = max.saturating_sub(used + 3);
        // Half of what is left, so one long paragraph leaves room for others.
        let line = if cost(i) <= left + 3 { lines[i].to_string() } else { clip_around_term(lines[i], terms, left / 2) };
        used += line.chars().count() + 3;
        kept.insert(i, line);
        if used + 100 > max {
            break;
        }
    }
    for i in 0..lines.len() {
        if kept.contains_key(&i) {
            continue;
        }
        if used + cost(i) > max {
            break;
        }
        used += cost(i);
        kept.insert(i, lines[i].to_string());
    }
    let mut out = String::new();
    let mut next = 0;
    for (i, line) in kept {
        if i > next {
            out.push_str("…\n");
        }
        out.push_str(&line);
        out.push('\n');
        next = i + 1;
    }
    out.trim_end().to_string()
}

/// The numbered sources for a question, best first, fitted to `budget`.
async fn gather(
    pool: &SqlitePool,
    question: &str,
    history: &[AskTurn],
    scope: &AskScope,
    budget: usize,
) -> Result<(Vec<Candidate>, usize), sqlx::Error> {
    let records: HashMap<String, MeetingRecord> = store::load_records(pool)
        .await?
        .into_iter()
        .filter(|record| scope.contains(record))
        .map(|record| (record.id.clone(), record))
        .collect();
    let in_scope = records.len();
    if in_scope == 0 {
        return Ok((Vec::new(), 0));
    }

    // A follow-up such as "and who owns it?" says little by itself, so the
    // previous question's words join the search.
    let mut terms = question_terms(question);
    if terms.len() < 2 {
        if let Some(previous) = history.last() {
            for term in question_terms(&previous.question) {
                if !terms.contains(&term) {
                    terms.push(term);
                }
            }
        }
    }

    let (summary_ids, transcript_rows) = match fts_expr(&terms) {
        Some(expr) => {
            let scope_ids = serde_json::json!(records.keys().collect::<Vec<_>>()).to_string();
            (summary_hits(pool, &expr, &scope_ids).await?, transcript_hits(pool, &expr, &scope_ids).await?)
        }
        None => (Vec::new(), Vec::new()),
    };

    // Summaries: those that match, then those of meetings whose transcript
    // matches. Meetings the user picked are read whole; so is a date range
    // in which no word matched ("what happened this week?").
    let mut summary_order: Vec<String> = Vec::new();
    fn push_unique(id: &String, order: &mut Vec<String>) {
        if !order.contains(id) {
            order.push(id.clone());
        }
    }
    for id in &summary_ids {
        push_unique(id, &mut summary_order);
    }
    for (id, _) in &transcript_rows {
        push_unique(id, &mut summary_order);
    }
    if scope.meeting_ids.is_some() || (scope.is_narrow() && summary_order.is_empty()) {
        let mut newest: Vec<&MeetingRecord> = records.values().collect();
        newest.sort_by(|a, b| b.date.cmp(&a.date));
        for record in newest.into_iter().take(READ_WHOLE_SCOPE) {
            push_unique(&record.id, &mut summary_order);
        }
    }
    summary_order.truncate(SUMMARY_SOURCES.max(READ_WHOLE_SCOPE));
    let summaries = store::load_summaries(pool, &summary_order).await?;
    let summary_candidates: Vec<Candidate> = summary_order
        .iter()
        .filter_map(|id| {
            let record = records.get(id)?;
            let markdown = summaries.get(id)?;
            Some(Candidate {
                meeting_id: id.clone(),
                title: record.calendar_title.clone().unwrap_or_else(|| record.title.clone()),
                date: record.date,
                kind: SourceKind::Summary,
                text: summary_text(markdown, &terms, SUMMARY_CHARS),
                at_seconds: None,
            })
        })
        .collect();

    // Transcript passages around the best hits, a few per meeting, never
    // overlapping one already taken.
    let mut segments_by_meeting: HashMap<String, Vec<Segment>> = HashMap::new();
    let mut taken: HashMap<String, Vec<std::ops::Range<usize>>> = HashMap::new();
    let mut passages = Vec::new();
    for (meeting_id, rowid) in &transcript_rows {
        if passages.len() >= PASSAGES {
            break;
        }
        if taken.get(meeting_id).map_or(0, Vec::len) >= PASSAGES_PER_MEETING {
            continue;
        }
        if !segments_by_meeting.contains_key(meeting_id) {
            let segments = meeting_segments(pool, meeting_id).await?;
            segments_by_meeting.insert(meeting_id.clone(), segments);
        }
        let segments = &segments_by_meeting[meeting_id];
        let Some(hit) = segments.iter().position(|s| s.rowid == *rowid) else { continue };
        let ranges = taken.entry(meeting_id.clone()).or_default();
        if ranges.iter().any(|range| range.contains(&hit)) {
            continue;
        }
        let range = passage_range(segments, hit);
        // Gemini imports keep the whole transcript in one segment.
        let text = if segments[hit].text.chars().count() > PASSAGE_CHARS {
            clip_around_term(&segments[hit].text, &terms, PASSAGE_CHARS)
        } else {
            passage_text(&segments[range.clone()])
        };
        let at_seconds = segments[range.clone()].iter().find_map(|s| s.at_seconds);
        ranges.push(range);
        if text.is_empty() {
            continue;
        }
        let record = &records[meeting_id];
        passages.push(Candidate {
            meeting_id: meeting_id.clone(),
            title: record.calendar_title.clone().unwrap_or_else(|| record.title.clone()),
            date: record.date,
            kind: SourceKind::Transcript,
            text,
            at_seconds,
        });
    }

    Ok((pack(interleave(summary_candidates, passages), budget), in_scope))
}

pub async fn ask(
    pool: &SqlitePool,
    target: &LlmTarget,
    question: &str,
    history: &[AskTurn],
    scope: &AskScope,
    cancellation_token: Option<&CancellationToken>,
) -> Result<AskAnswer, String> {
    let question = question.trim();
    if question.is_empty() {
        return Err("Type a question first".to_string());
    }
    let history: Vec<AskTurn> = history.iter().rev().take(3).rev().cloned().collect();
    let budget = target
        .context_tokens()
        .await
        .saturating_sub(PROMPT_RESERVE)
        .clamp(400, MAX_SOURCE_TOKENS);
    let (sources, in_scope) = gather(pool, question, &history, scope, budget)
        .await
        .map_err(|e| format!("Failed to search meetings: {e}"))?;
    let model = format!("{} · {}", target.provider_name, target.model_name);

    if sources.is_empty() {
        let answer = if in_scope == 0 {
            "No meetings are in the selected range."
        } else {
            "None of your meetings in the selected range mention that. Try other words, or widen the range."
        };
        return Ok(AskAnswer { answer: answer.to_string(), sources: Vec::new(), cited: Vec::new(), model, meetings_in_scope: in_scope });
    }

    let today = Local::now().format("%A %-d %B %Y").to_string();
    let user_prompt = build_user_prompt(question, &history, &sources, &today);
    let client = reqwest::Client::new();
    let completion = target.complete(&client, SYSTEM_PROMPT, &user_prompt, cancellation_token).await?;
    let answer = clean_llm_markdown_detailed(&completion.content).markdown;
    if answer.trim().is_empty() {
        return Err("The model returned an empty answer".to_string());
    }

    let cited = citations(&answer, sources.len());
    let sources = sources
        .into_iter()
        .enumerate()
        .map(|(i, source)| AskSource {
            index: i + 1,
            excerpt: match source.kind {
                SourceKind::Summary => super::sections::overview(&source.text, 280)
                    .unwrap_or_else(|| truncate_chars(&source.text, 280)),
                SourceKind::Transcript => truncate_chars(&source.text, 280),
            },
            meeting_id: source.meeting_id,
            title: source.title,
            date: source.date,
            kind: source.kind,
            at_seconds: source.at_seconds,
        })
        .collect();
    Ok(AskAnswer { answer, sources, cited, model, meetings_in_scope: in_scope })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::store::tests::{insert_meeting, insert_summary, test_pool};
    use chrono::TimeZone;

    #[test]
    fn terms_drop_stopwords_and_stem() {
        assert_eq!(
            question_terms("What did we decide about the client workshop?"),
            vec!["decide", "client", "workshop"]
        );
        assert_eq!(question_terms("¿Qué dijeron sobre la migración?"), vec!["migra"]);
        assert_eq!(question_terms("Status of Q1 FX deals"), vec!["statu", "q1", "fx", "deals"]);
        assert_eq!(question_terms("migration migrations"), vec!["migr"]);
        assert!(question_terms("what did we say?").is_empty());
    }

    #[test]
    fn stems_keep_four_letters() {
        assert_eq!(stem("decision"), "deci");
        assert_eq!(stem("decided"), "decid");
        assert_eq!(stem("plans"), "plans");
        assert_eq!(stem("reunion"), "reunion");
    }

    #[test]
    fn fts_expression_is_an_or_of_prefixes() {
        assert_eq!(fts_expr(&["a\"b".to_string(), "c".to_string()]).unwrap(), "\"ab\"* OR \"c\"*");
        assert_eq!(fts_expr(&[]), None);
    }

    #[test]
    fn citations_are_read_in_order_and_bounded() {
        assert_eq!(citations("Yes [2]. Also [1, 3] and [2] again, not [9].", 3), vec![2, 1, 3]);
        assert!(citations("no sources", 3).is_empty());
    }

    #[test]
    fn packing_skips_what_does_not_fit_but_keeps_later_small_sources() {
        let make = |text: &str| Candidate {
            meeting_id: "m".into(),
            title: "t".into(),
            date: Utc::now(),
            kind: SourceKind::Summary,
            text: text.to_string(),
            at_seconds: None,
        };
        let big = "word ".repeat(2000);
        let packed = pack(vec![make("short one"), make(&big), make("short two")], 200);
        let texts: Vec<&str> = packed.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["short one", "short two"]);
    }

    #[test]
    fn interleave_alternates_then_drains() {
        let make = |id: &str| Candidate {
            meeting_id: id.into(),
            title: String::new(),
            date: Utc::now(),
            kind: SourceKind::Summary,
            text: String::new(),
            at_seconds: None,
        };
        let out = interleave(vec![make("s1"), make("s2"), make("s3")], vec![make("p1")]);
        let ids: Vec<&str> = out.iter().map(|c| c.meeting_id.as_str()).collect();
        assert_eq!(ids, vec!["s1", "p1", "s2", "s3"]);
    }

    #[test]
    fn prompt_numbers_sources_and_carries_history() {
        let source = Candidate {
            meeting_id: "m".into(),
            title: "Standup".into(),
            date: Utc.with_ymd_and_hms(2026, 12, 3, 15, 0, 0).unwrap(),
            kind: SourceKind::Transcript,
            text: "Ana: we ship Friday".into(),
            at_seconds: Some(754.0),
        };
        let history = vec![AskTurn { question: "When do we ship?".into(), answer: "Friday [1].".into() }];
        let prompt = build_user_prompt("Who said so?", &history, &[source], "Thursday 24 December 2026");
        assert!(prompt.starts_with("Today is Thursday 24 December 2026."));
        assert!(prompt.contains("[1] \"Standup\", "));
        assert!(prompt.contains("transcript at 12:34\nAna: we ship Friday"));
        assert!(prompt.contains("Q: When do we ship?\nA: Friday [1]."));
        assert!(prompt.ends_with("Question: Who said so?"));
    }

    async fn insert_segment(pool: &SqlitePool, meeting_id: &str, id: &str, text: &str, at: f64, speaker: Option<&str>) {
        sqlx::query(
            "INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, speaker) VALUES (?, ?, ?, '', ?, ?)",
        )
        .bind(id)
        .bind(meeting_id)
        .bind(text)
        .bind(at)
        .bind(speaker)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn gathers_matching_summaries_and_passages_within_scope() {
        let pool = test_pool().await;
        insert_meeting(&pool, "recap", "Client workshop", "2026-12-10T15:00:00Z").await;
        insert_summary(&pool, "recap", r###"{"markdown":"## Meeting notes\n\n- The workshop moved to January."}"###).await;
        insert_meeting(&pool, "rec", "Planning", "2026-12-12T15:00:00Z").await;
        for (i, text) in ["Hello all", "Next item", "About the workshop agenda", "Ana owns the slides", "Bye"].iter().enumerate() {
            insert_segment(&pool, "rec", &format!("s{i}"), text, i as f64 * 10.0, Some("Speaker 1")).await;
        }
        insert_meeting(&pool, "old", "Workshop retro", "2026-01-10T15:00:00Z").await;
        insert_summary(&pool, "old", r###"{"markdown":"The workshop went well."}"###).await;
        insert_meeting(&pool, "noise", "Budget", "2026-12-11T15:00:00Z").await;
        insert_summary(&pool, "noise", r###"{"markdown":"Budget numbers."}"###).await;

        let scope = AskScope { from: Some(Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap()), ..Default::default() };
        let (sources, in_scope) = gather(&pool, "What about the workshop?", &[], &scope, 10_000).await.unwrap();
        assert_eq!(in_scope, 3);
        let kinds: Vec<(&str, SourceKind)> = sources.iter().map(|s| (s.meeting_id.as_str(), s.kind)).collect();
        assert_eq!(kinds, vec![("recap", SourceKind::Summary), ("rec", SourceKind::Transcript)]);
        assert!(sources[1].text.contains("Speaker 1: About the workshop agenda"));
        assert!(sources[1].text.contains("Speaker 1: Hello all"));
        assert_eq!(sources[1].at_seconds, Some(0.0));
    }

    #[tokio::test]
    async fn a_small_scope_is_read_whole_when_no_word_matches() {
        let pool = test_pool().await;
        insert_meeting(&pool, "m1", "Standup", "2026-12-21T15:00:00Z").await;
        insert_summary(&pool, "m1", r###"{"markdown":"Shipped the release."}"###).await;
        insert_meeting(&pool, "m2", "Other", "2026-11-01T15:00:00Z").await;
        insert_summary(&pool, "m2", r###"{"markdown":"Older."}"###).await;
        let scope = AskScope { from: Some(Utc.with_ymd_and_hms(2026, 12, 18, 0, 0, 0).unwrap()), ..Default::default() };
        let (sources, _) = gather(&pool, "What happened this week?", &[], &scope, 10_000).await.unwrap();
        assert_eq!(sources.iter().map(|s| s.meeting_id.as_str()).collect::<Vec<_>>(), vec!["m1"]);

        // Unscoped, a question with no matching words finds nothing.
        let (sources, in_scope) = gather(&pool, "What happened this week?", &[], &AskScope::default(), 10_000).await.unwrap();
        assert!(sources.is_empty());
        assert_eq!(in_scope, 2);
    }

    #[tokio::test]
    async fn a_follow_up_borrows_the_previous_question_words() {
        let pool = test_pool().await;
        insert_meeting(&pool, "m1", "Planning", "2026-12-21T15:00:00Z").await;
        insert_summary(&pool, "m1", r###"{"markdown":"The cutover is in March."}"###).await;
        let history = vec![AskTurn { question: "When is the cutover?".into(), answer: "March [1].".into() }];
        let (sources, _) = gather(&pool, "and who owns it?", &history, &AskScope::default(), 10_000).await.unwrap();
        assert_eq!(sources.len(), 1);
    }

    #[tokio::test]
    async fn meeting_scope_limits_to_those_meetings() {
        let pool = test_pool().await;
        for id in ["a", "b"] {
            insert_meeting(&pool, id, id, "2026-12-21T15:00:00Z").await;
            insert_summary(&pool, id, r###"{"markdown":"Release plan."}"###).await;
        }
        let scope = AskScope { meeting_ids: Some(vec!["b".into()]), ..Default::default() };
        let (sources, in_scope) = gather(&pool, "release", &[], &scope, 10_000).await.unwrap();
        assert_eq!(in_scope, 1);
        assert_eq!(sources.iter().map(|s| s.meeting_id.as_str()).collect::<Vec<_>>(), vec!["b"]);
    }

    #[test]
    fn spanish_we_forms_find_the_other_forms_of_the_verb() {
        assert_eq!(question_terms("¿Qué acordamos y qué decidimos?"), vec!["acord", "decid"]);
    }

    #[tokio::test]
    async fn hits_outside_the_scope_do_not_crowd_out_those_inside() {
        let pool = test_pool().await;
        insert_meeting(&pool, "new", "Planning", "2026-12-21T15:00:00Z").await;
        let filler = "and many other things that make this a weaker match ".repeat(4);
        insert_segment(&pool, "new", "new-0", &format!("the budget {filler}"), 0.0, None).await;
        insert_summary(&pool, "new", &format!(r###"{{"markdown":"The budget {filler}"}}"###)).await;
        for m in 0..90 {
            let id = format!("old{m}");
            insert_meeting(&pool, &id, "Finance", "2026-01-10T15:00:00Z").await;
            insert_summary(&pool, &id, r###"{"markdown":"Budget budget"}"###).await;
            for s in 0..4 {
                insert_segment(&pool, &id, &format!("{id}-{s}"), "budget budget", s as f64, None).await;
            }
        }
        let by_date = AskScope { from: Some(Utc.with_ymd_and_hms(2026, 12, 18, 0, 0, 0).unwrap()), ..Default::default() };
        let by_meeting = AskScope { meeting_ids: Some(vec!["new".into()]), ..Default::default() };
        for scope in [by_date, by_meeting] {
            let (sources, _) = gather(&pool, "What about the budget?", &[], &scope, 10_000).await.unwrap();
            let kinds: Vec<SourceKind> = sources.iter().map(|s| s.kind).collect();
            assert_eq!(kinds, vec![SourceKind::Summary, SourceKind::Transcript], "{scope:?}");
        }
    }

    #[tokio::test]
    async fn a_passage_keeps_the_segment_that_matched() {
        let pool = test_pool().await;
        insert_meeting(&pool, "m", "Planning", "2026-12-21T15:00:00Z").await;
        let long = "unrelated talk ".repeat(50);
        for i in 0..3 {
            insert_segment(&pool, "m", &format!("s{i}"), &long, i as f64 * 60.0, None).await;
        }
        insert_segment(&pool, "m", "hit", "The cutover is on 14 March", 180.0, None).await;
        insert_segment(&pool, "m", "after", "Thanks", 200.0, None).await;
        let (sources, _) = gather(&pool, "When is the cutover?", &[], &AskScope::default(), 10_000).await.unwrap();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].text.contains("The cutover is on 14 March"), "{}", sources[0].text);
        assert!(sources[0].text.chars().count() <= PASSAGE_CHARS + 1);
        // The time shown is where the passage starts, not where a dropped segment was.
        assert_eq!(sources[0].at_seconds, Some(120.0));
    }

    #[tokio::test]
    async fn a_long_summary_keeps_the_part_that_matched() {
        let pool = test_pool().await;
        insert_meeting(&pool, "m", "Planning", "2026-12-21T15:00:00Z").await;
        let notes = "- A topic nobody asked about, at some length\n".repeat(200);
        let markdown = format!("## Meeting notes\n\n{notes}\n## Follow-up tasks\n\n- [ ] Ana sends the migración plan");
        insert_summary(&pool, "m", &serde_json::json!({ "markdown": markdown }).to_string()).await;
        let (sources, _) = gather(&pool, "¿Quién envía el plan de migracion?", &[], &AskScope::default(), 10_000).await.unwrap();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].text.starts_with("## Meeting notes"));
        assert!(sources[0].text.contains("## Follow-up tasks"));
        assert!(sources[0].text.contains("Ana sends the migración plan"));
        assert!(sources[0].text.chars().count() <= SUMMARY_CHARS + 1);
    }

    #[tokio::test]
    async fn a_word_for_the_period_does_not_narrow_the_period() {
        let pool = test_pool().await;
        insert_meeting(&pool, "m1", "Standup", "2026-12-21T15:00:00Z").await;
        insert_summary(&pool, "m1", r###"{"markdown":"Shipped the release."}"###).await;
        insert_meeting(&pool, "m2", "Planning", "2026-12-20T15:00:00Z").await;
        insert_summary(&pool, "m2", r###"{"markdown":"Next week we start. La próxima semana empezamos."}"###).await;
        let scope = AskScope { from: Some(Utc.with_ymd_and_hms(2026, 12, 18, 0, 0, 0).unwrap()), ..Default::default() };
        for question in ["What happened this week?", "¿Qué pasó esta semana?"] {
            let (sources, _) = gather(&pool, question, &[], &scope, 10_000).await.unwrap();
            assert_eq!(sources.len(), 2, "{question}");
        }
    }

    #[test]
    fn a_matching_paragraph_over_the_limit_is_clipped_not_dropped() {
        let terms = vec!["cutover".to_string()];
        let filler = "unrelated ".repeat(700);
        for paragraph in [
            format!("The cutover is on 14 March. {filler}"),
            format!("{filler}The cutover is on 14 March. {filler}"),
        ] {
            let text = summary_text(&format!("## Meeting notes\n\n{paragraph}"), &terms, SUMMARY_CHARS);
            assert!(text.starts_with("## Meeting notes"));
            assert!(text.contains("The cutover is on 14 March"), "{text}");
            assert!(text.chars().count() <= SUMMARY_CHARS);
        }
    }

    #[tokio::test]
    async fn a_transcript_stored_as_one_segment_is_clipped_around_the_match() {
        let pool = test_pool().await;
        insert_meeting(&pool, "m", "Planning", "2026-12-21T15:00:00Z").await;
        let filler = "unrelated talk ".repeat(400);
        insert_segment(&pool, "m", "all", &format!("{filler}The cutover is on 14 March. {filler}"), 0.0, None).await;
        let (sources, _) = gather(&pool, "When is the cutover?", &[], &AskScope::default(), 10_000).await.unwrap();
        assert_eq!(sources.len(), 1);
        assert!(sources[0].text.contains("The cutover is on 14 March"), "{}", sources[0].text);
        assert!(sources[0].text.chars().count() <= PASSAGE_CHARS);
    }

    #[test]
    fn a_match_in_a_long_summary_keeps_its_bold_heading() {
        let notes = "- A topic nobody asked about, at some length\n".repeat(200);
        let markdown = format!("## Meeting notes\n\n{notes}\n## Action Items\n\n**Ana**\n- Send the cutover plan");
        let text = summary_text(&markdown, &["cutover".to_string()], SUMMARY_CHARS);
        assert!(text.contains("**Ana**\n- Send the cutover plan"), "{text}");
    }
}
