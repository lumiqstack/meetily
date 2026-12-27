//! Reads the parts of a summary the brief needs: its overview, its decisions
//! and its action items. Summaries come from user templates, imported Teams
//! recaps ("Meeting notes", "Follow-up tasks") and hand edits, so the reading
//! goes by heading words and list or table shape, not by one fixed layout.

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Heading text without `#` or emphasis; empty for text before the first
    /// heading.
    pub heading: String,
    /// Number of `#`; a bold line used as a heading ranks below all of them.
    pub level: usize,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionItem {
    pub text: String,
    pub owner: Option<String>,
    pub due: Option<String>,
    /// Ticked in the summary itself (`- [x]`).
    pub checked: bool,
}

const BOLD_LEVEL: usize = 7;

/// Splits on ATX headings and on lines that are bold and nothing else
/// (`**Action Items**`), which some models write instead. Lines inside code
/// fences never split.
pub fn sections(markdown: &str) -> Vec<Section> {
    let mut out = Vec::new();
    let mut heading = String::new();
    let mut level = 0;
    let mut body = String::new();
    let mut in_fence = false;

    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
        }
        let next = if in_fence { None } else { heading_text(trimmed) };
        match next {
            Some(text) => {
                if !heading.is_empty() || !body.trim().is_empty() {
                    out.push(Section { heading, level, body: body.trim_end().to_string() });
                }
                heading = text;
                level = match trimmed.chars().take_while(|c| *c == '#').count() {
                    0 => BOLD_LEVEL,
                    hashes => hashes,
                };
                body = String::new();
            }
            None => {
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    if !heading.is_empty() || !body.trim().is_empty() {
        out.push(Section { heading, level, body: body.trim_end().to_string() });
    }
    out
}

pub(crate) fn heading_text(line: &str) -> Option<String> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &line[hashes..];
        if rest.starts_with(' ') || rest.is_empty() {
            let text = clean_inline(rest.trim().trim_end_matches('#').trim());
            return (!text.is_empty()).then_some(text);
        }
        return None;
    }
    let inner = line
        .strip_prefix("**")
        .and_then(|rest| rest.strip_suffix("**").or_else(|| rest.strip_suffix("**:")))
        .or_else(|| line.strip_prefix("__").and_then(|rest| rest.strip_suffix("__")))?;
    if inner.is_empty() || inner.contains("**") || inner.len() > 80 {
        return None;
    }
    Some(clean_inline(inner.trim().trim_end_matches(':')))
}

/// Lowercase words without accents, for matching heading names.
pub(crate) fn words(text: &str) -> Vec<String> {
    fold(text)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// Lowercase with the accents of Spanish, French and Portuguese removed.
pub(crate) fn fold(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'á' | 'à' | 'â' | 'ä' | 'ã' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            other => other,
        })
        .collect()
}

fn has_phrase(words: &[String], phrases: &[&[&str]]) -> bool {
    phrases.iter().any(|phrase| {
        words
            .windows(phrase.len())
            .any(|window| window.iter().zip(phrase.iter()).all(|(w, p)| w == p))
    })
}

const ACTION_HEADINGS: &[&[&str]] = &[
    &["action"],
    &["actions"],
    &["follow", "up"],
    &["followup"],
    &["follow", "ups"],
    &["next", "steps"],
    &["to", "do"],
    &["todo"],
    &["todos"],
    &["tasks"],
    &["accion"],
    &["acciones"],
    &["tareas"],
    &["pendientes"],
    &["proximos", "pasos"],
    &["siguientes", "pasos"],
    &["compromisos"],
    &["seguimiento"],
];

const DECISION_HEADINGS: &[&[&str]] = &[
    &["decision"],
    &["decisions"],
    &["decided"],
    &["decisiones"],
    &["acuerdos"],
    &["agreements"],
];

const OVERVIEW_HEADINGS: &[&[&str]] = &[
    &["summary"],
    &["overview"],
    &["meeting", "notes"],
    &["resumen"],
    &["notas"],
    &["tl", "dr"],
    &["tldr"],
];

/// Other sections of a summary. Some models write them in bold after an ATX
/// action heading, where only the name tells them from an owner's name.
const OTHER_HEADINGS: &[&[&str]] = &[
    &["risk"],
    &["risks"],
    &["blockers"],
    &["issues"],
    &["discussion"],
    &["highlights"],
    &["questions"],
    &["notes"],
    &["points"],
    &["topics"],
    &["updates"],
    &["dates"],
    &["attendees"],
    &["participants"],
    &["riesgos"],
    &["bloqueos"],
    &["problemas"],
    &["discusion"],
    &["preguntas"],
    &["puntos"],
    &["temas"],
    &["fechas"],
    &["asistentes"],
    &["participantes"],
];

/// Section names are short; a long heading naming "follow-up" or "next
/// steps" is a meeting's title ("Banorte TRS Follow-Up and Staffing").
const MAX_SECTION_HEADING_WORDS: usize = 6;

pub fn is_action_heading(heading: &str) -> bool {
    let words = words(heading);
    words.len() <= MAX_SECTION_HEADING_WORDS && has_phrase(&words, ACTION_HEADINGS)
}

fn is_decision_heading(heading: &str) -> bool {
    has_phrase(&words(heading), DECISION_HEADINGS)
}

fn is_overview_heading(heading: &str) -> bool {
    has_phrase(&words(heading), OVERVIEW_HEADINGS)
}

/// Removes emphasis, inline code and link targets, keeping the visible text.
pub(crate) fn clean_inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // [label](target) and [label](<target>) keep only the label.
        if c == '[' {
            if let Some(close) = chars[i + 1..].iter().position(|&x| x == ']').map(|p| p + i + 1) {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(end) = chars[close + 2..].iter().position(|&x| x == ')').map(|p| p + close + 2) {
                        out.extend(&chars[i + 1..close]);
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        if c == '*' || c == '`' || (c == '_' && (i + 1 < chars.len() && chars[i + 1] == '_')) {
            i += if c == '_' { 2 } else { 1 };
            continue;
        }
        out.push(c);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A top-level list item: `- x`, `* x`, `+ x`, `1. x`, `1) x`, with an
/// optional task box. Returns the box state and the text.
fn list_item(line: &str) -> Option<(bool, &str)> {
    let indent = line.len() - line.trim_start().len();
    if indent > 1 {
        return None;
    }
    let rest = line.trim_start();
    let after_marker = if let Some(r) = rest.strip_prefix("- ").or_else(|| rest.strip_prefix("* ")).or_else(|| rest.strip_prefix("+ ")) {
        r
    } else {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest[digits..].strip_prefix(". ").or_else(|| rest[digits..].strip_prefix(") "))?
    };
    let after_marker = after_marker.trim_start();
    for (prefix, checked) in [("[ ] ", false), ("[x] ", true), ("[X] ", true)] {
        if let Some(text) = after_marker.strip_prefix(prefix) {
            return Some((checked, text));
        }
    }
    for (bare, checked) in [("[ ]", false), ("[x]", true), ("[X]", true)] {
        if after_marker == bare {
            return Some((checked, ""));
        }
    }
    Some((false, after_marker))
}

fn table_cells(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.starts_with('|') {
        return None;
    }
    let inner = trimmed.trim_start_matches('|').trim_end_matches('|');
    Some(inner.split('|').map(|cell| clean_inline(cell.trim())).collect())
}

fn is_separator_row(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells
            .iter()
            .all(|cell| !cell.is_empty() && cell.chars().all(|c| matches!(c, '-' | ':' | ' ')))
}

#[derive(Default)]
struct Columns {
    owner: Option<usize>,
    task: Option<usize>,
    due: Option<usize>,
    /// Columns that only point back at the transcript.
    reference: Vec<usize>,
}

fn columns(header: &[String]) -> Columns {
    let mut columns = Columns::default();
    for (index, cell) in header.iter().enumerate() {
        let w = words(cell);
        let any = |names: &[&str]| w.iter().any(|word| names.contains(&word.as_str()));
        if any(&["reference", "segment", "timestamp", "stamp", "referencia", "fragmento"]) {
            columns.reference.push(index);
        } else if columns.owner.is_none() && any(&["owner", "owners", "responsible", "assignee", "who", "responsable", "encargado", "encargada", "propietario", "propietaria", "asignado", "asignada"]) {
            columns.owner = Some(index);
        } else if columns.due.is_none() && any(&["due", "deadline", "date", "when", "fecha", "plazo"]) {
            columns.due = Some(index);
        } else if columns.task.is_none() && any(&["task", "tasks", "action", "item", "description", "what", "tarea", "accion", "descripcion"]) {
            columns.task = Some(index);
        }
    }
    columns
}

fn meaningful(value: &str) -> Option<String> {
    let value = value.trim();
    let folded = fold(value);
    let empty = value.is_empty()
        || matches!(folded.as_str(), "-" | "—" | "–" | "n/a" | "na" | "none" | "tbd" | "ninguno" | "ninguna" | "no especificado" | "not specified" | "unspecified");
    (!empty).then(|| value.to_string())
}

/// Teams writes these under its task list; they are not tasks.
const BOILERPLATE: &[&str] = &["are these tasks useful", "open original teams recap", "no action items", "no se asignaron", "none identified"];

/// "None noted in this section." is what the summary prompt asks for when a
/// section is empty; the Spanish form is its translation.
fn says_empty(folded: &str) -> bool {
    let text = folded.trim().trim_end_matches('.');
    meaningful(text).is_none()
        || (["none", "no ", "nothing", "ningun", "nada", "sin "].iter().any(|start| text.starts_with(start))
            && ["in this section", "en esta seccion"].iter().any(|end| text.ends_with(end)))
}

fn worth_keeping(text: &str) -> bool {
    let folded = fold(text);
    if says_empty(&folded) {
        return false;
    }
    if folded.chars().filter(|c| c.is_alphanumeric()).count() < 3 {
        return false;
    }
    !BOILERPLATE.iter().any(|b| folded.starts_with(b))
}

fn items_in(body: &str) -> Vec<ActionItem> {
    let mut items = Vec::new();
    let mut table: Option<Columns> = None;
    let mut header: Option<Vec<String>> = None;

    for line in body.lines() {
        if let Some(cells) = table_cells(line) {
            if is_separator_row(&cells) {
                if let Some(h) = header.take() {
                    table = Some(columns(&h));
                }
                continue;
            }
            match &table {
                None => header = Some(cells),
                Some(cols) => {
                    let task = cols.task.and_then(|i| cells.get(i)).and_then(|v| meaningful(v));
                    let text = task.or_else(|| {
                        let rest: Vec<&str> = cells
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| Some(*i) != cols.owner && Some(*i) != cols.due && !cols.reference.contains(i))
                            .map(|(_, v)| v.as_str())
                            .filter(|v| meaningful(v).is_some())
                            .collect();
                        (!rest.is_empty()).then(|| rest.join(" — "))
                    });
                    if let Some(text) = text.filter(|t| worth_keeping(t)) {
                        items.push(ActionItem {
                            text,
                            owner: cols.owner.and_then(|i| cells.get(i)).and_then(|v| meaningful(v)),
                            due: cols.due.and_then(|i| cells.get(i)).and_then(|v| meaningful(v)),
                            checked: false,
                        });
                    }
                }
            }
            continue;
        }
        table = None;
        header = None;
        if let Some((checked, raw)) = list_item(line) {
            let text = clean_inline(raw);
            if worth_keeping(&text) {
                items.push(ActionItem { text, owner: None, due: None, checked });
            }
        }
    }
    items
}

/// Every action item in the summary's action sections, in order. Headings
/// below an action heading (one per owner, say) are part of its section,
/// except under a top-level one, which is the summary's title.
pub fn action_items(markdown: &str) -> Vec<ActionItem> {
    let mut items = Vec::new();
    let mut parent: Option<usize> = None;
    for section in sections(markdown) {
        if is_action_heading(&section.heading) {
            if parent.map_or(true, |level| section.level <= level) {
                parent = (section.level > 1).then_some(section.level);
            }
        } else if parent.map_or(true, |level| section.level <= level)
            || is_decision_heading(&section.heading)
            || is_overview_heading(&section.heading)
            || has_phrase(&words(&section.heading), OTHER_HEADINGS)
        {
            parent = None;
            continue;
        }
        items.extend(items_in(&section.body));
    }
    items
}

/// The list items of the summary's decision sections.
pub fn decisions(markdown: &str) -> Vec<String> {
    sections(markdown)
        .iter()
        .filter(|section| is_decision_heading(&section.heading) && !is_action_heading(&section.heading))
        .flat_map(|section| items_in(&section.body))
        .map(|item| item.text)
        .collect()
}

/// A short opening of the summary: its overview section when it has one,
/// else its first section that is not a task list. Top-level lines only, so
/// a Teams recap gives its topic lines without the detail under each.
pub fn overview(markdown: &str, max_chars: usize) -> Option<String> {
    let all = sections(markdown);
    let candidates = all.iter().filter(|s| !is_action_heading(&s.heading) && !s.body.trim().is_empty());
    let chosen = all
        .iter()
        .find(|s| is_overview_heading(&s.heading) && !s.body.trim().is_empty())
        .or_else(|| candidates.clone().next())?;

    let mut out = String::new();
    for line in chosen.body.lines() {
        if line.trim().is_empty() || table_cells(line).is_some() {
            continue;
        }
        let text = match list_item(line) {
            Some((_, raw)) => clean_inline(raw),
            None if line.starts_with(' ') || line.starts_with('\t') => continue,
            None => clean_inline(line),
        };
        if text.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&text);
        if out.chars().count() >= max_chars {
            break;
        }
    }
    let out = truncate_chars(&out, max_chars);
    (!out.trim().is_empty()).then_some(out)
}

/// At most `max` characters, cut at a word and marked with `…`.
pub fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    let at_word = cut.rfind(char::is_whitespace).filter(|&i| i > max / 2).map_or(cut.as_str(), |i| &cut[..i]);
    format!("{}…", at_word.trim_end())
}

/// Words that say nothing about which task it is.
const FILLER: &[&str] = &[
    "the", "a", "an", "to", "of", "for", "in", "on", "at", "with", "about", "and", "or", "by", "from", "will",
    "el", "la", "los", "las", "de", "del", "para", "con", "en", "y", "o", "por", "un", "una", "al",
];

fn task_words(text: &str) -> std::collections::HashSet<String> {
    words(text).into_iter().filter(|w| !FILLER.contains(&w.as_str())).collect()
}

/// Whether two item texts name the same task as written in two meetings:
/// most of the shorter one's words are in the other ("Tell finance about
/// the 14 January freeze" and "Dana: tell finance about the freeze").
pub fn same_task(a: &str, b: &str) -> bool {
    let (a, b) = (task_words(a), task_words(b));
    let smaller = a.len().min(b.len());
    if smaller < 2 {
        return false;
    }
    let shared = a.intersection(&b).count();
    shared * 4 >= smaller * 3
}

/// Stable key for an item's done mark: same words, same key, whatever the
/// case, spacing or punctuation.
pub fn item_key(text: &str) -> String {
    let normalised = words(text).join(" ");
    let digest = Sha256::digest(normalised.as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENERATED: &str = "## Summary\n\nThe team reviewed the Q1 migration plan and agreed on a date.\n\n## Key Decisions\n\n- Move the cutover to 14 March\n- Keep the old pipeline for one sprint\n\n## Action Items\n\n| **Owner** | Task | Due | Reference Transcript Segment | Segment Time stamp |\n| --- | --- | --- | --- | --- |\n| **Ana** | Send the cutover plan to ops | Friday | \"I'll send it\" | 00:12:03 |\n| Bo | Check the **rollback** script | — | \"rollback\" | 00:20:10 |\n| — | — | — | — | — |\n\n## Discussion Highlights\n\nLong text.";

    const RECAP: &str = "## Meeting notes\n\n- **Migration status:** Ana reported progress\n  - **Detail:** nested detail line\n- **Budget:** Bo asked for numbers\n\n## Follow-up tasks\n\n- [ ] **Cutover plan:** Ana will send the plan\n* [ ] .\n* [x] **Rollback:** Bo checks the script\n* [ ] Are these tasks useful? [Open original Teams recap](<https://teams.microsoft.com/x>)\n[Open original Teams recap](<https://teams.microsoft.com/x>)";

    #[test]
    fn splits_on_atx_and_bold_headings_but_not_inside_fences() {
        let md = "intro\n# One\nbody\n**Two**\nmore\n```\n# not a heading\n```\n";
        let s = sections(md);
        let headings: Vec<&str> = s.iter().map(|x| x.heading.as_str()).collect();
        assert_eq!(headings, vec!["", "One", "Two"]);
        assert!(s[2].body.contains("# not a heading"));
    }

    #[test]
    fn reads_owner_task_and_due_from_the_template_table() {
        let items = action_items(GENERATED);
        assert_eq!(items.len(), 2, "{items:?}");
        assert_eq!(items[0].text, "Send the cutover plan to ops");
        assert_eq!(items[0].owner.as_deref(), Some("Ana"));
        assert_eq!(items[0].due.as_deref(), Some("Friday"));
        assert_eq!(items[1].text, "Check the rollback script");
        assert_eq!(items[1].due, None);
    }

    #[test]
    fn reads_teams_recap_tasks_and_drops_its_boilerplate() {
        let items = action_items(RECAP);
        let texts: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, vec!["Cutover plan: Ana will send the plan", "Rollback: Bo checks the script"]);
        assert!(!items[0].checked);
        assert!(items[1].checked);
    }

    #[test]
    fn spanish_and_combined_headings_count_as_action_sections() {
        for heading in ["Próximos pasos", "Tareas pendientes", "Key Decisions and Action Items", "Next steps", "To-do", "Follow-ups"] {
            assert!(is_action_heading(heading), "{heading}");
        }
        for heading in [
            "Transaction review",
            "Summary",
            "Discussion Highlights",
            "Attendees",
            "Staffing Strategy, Budget Review and Client Follow-Up",
        ] {
            assert!(!is_action_heading(heading), "{heading}");
        }
    }

    #[test]
    fn a_summary_without_an_action_section_has_no_items() {
        assert!(action_items("## Summary\n\n- a point\n- another point").is_empty());
    }

    #[test]
    fn decisions_come_from_the_decision_section_only() {
        assert_eq!(decisions(GENERATED), vec!["Move the cutover to 14 March", "Keep the old pipeline for one sprint"]);
        assert!(decisions(RECAP).is_empty());
    }

    #[test]
    fn overview_prefers_the_summary_section_and_skips_nested_lines() {
        assert_eq!(
            overview(GENERATED, 400).unwrap(),
            "The team reviewed the Q1 migration plan and agreed on a date."
        );
        assert_eq!(
            overview(RECAP, 400).unwrap(),
            "Migration status: Ana reported progress\nBudget: Bo asked for numbers"
        );
        assert_eq!(overview("## Action Items\n- only tasks", 400), None);
    }

    #[test]
    fn overview_is_cut_at_a_word() {
        let text = overview("## Summary\n\nalpha beta gamma delta epsilon", 14).unwrap();
        assert_eq!(text, "alpha beta…");
    }

    #[test]
    fn links_and_emphasis_are_removed_from_item_text() {
        assert_eq!(clean_inline("**Plan:** see [the doc](<https://x/y>) and `code`"), "Plan: see the doc and code");
        assert_eq!(clean_inline("__bold__ text"), "bold text");
    }

    #[test]
    fn the_same_task_reworded_in_a_later_meeting_matches() {
        assert!(same_task("Tell finance about the 14 January freeze", "Dana: tell finance about the freeze"));
        assert!(same_task("Send the agenda to Northwind", "Priya will send the agenda to Northwind by 8 January"));
        assert!(!same_task("Write the rollback runbook", "Lee: publish the runbook in the ops wiki"));
        assert!(!same_task("Run the rollback drill in staging", "Book the cutover window with ops"));
        // One shared word is not enough to call two tasks the same.
        assert!(!same_task("Review", "Review the budget"));
    }

    #[test]
    fn item_keys_ignore_case_spacing_and_punctuation() {
        assert_eq!(item_key("Send the plan!"), item_key("send   the PLAN"));
        assert_ne!(item_key("Send the plan"), item_key("Send the budget"));
        assert_eq!(item_key("x").len(), 16);
    }

    #[test]
    fn a_section_the_summary_says_is_empty_has_no_items() {
        // The summary prompt asks for this sentence when a section is empty.
        assert!(action_items("## Action Items\n\n- None noted in this section.").is_empty());
        assert!(action_items("## Action Items\n\n| Owner | Task | Due |\n| --- | --- | --- |\n| — | None noted in this section. | — |").is_empty());
        assert!(action_items("## Action Items\n\n- None\n- N/A").is_empty());
        assert!(decisions("## Key Decisions\n\n- None noted in this section.").is_empty());
        assert_eq!(action_items("## Action Items\n\n- None of the vendors replied: chase them").len(), 1);
    }

    #[test]
    fn reads_a_summary_translated_to_spanish() {
        let items = action_items(
            "## Elementos de acción\n\n| **Propietario** | Tarea | Fecha límite |\n| --- | --- | --- |\n| Ana | Enviar el plan | viernes |",
        );
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].text, "Enviar el plan");
        assert_eq!(items[0].owner.as_deref(), Some("Ana"));
        assert_eq!(items[0].due.as_deref(), Some("viernes"));
    }

    #[test]
    fn items_grouped_under_subheadings_belong_to_the_section() {
        let md = "# Client follow-up\n\n## Summary\n\n- a point\n\n## Action Items\n\n**Ana**\n- Send the plan\n\n### Bo\n- Book the room\n\n## Risks\n- Not a task";
        let texts: Vec<String> = action_items(md).into_iter().map(|i| i.text).collect();
        assert_eq!(texts, vec!["Send the plan", "Book the room"]);
        // Bold lines used as section headings end each other.
        let md = "**Action Items**\n- Send the plan\n\n**Notes**\n- Not a task";
        assert_eq!(action_items(md).len(), 1);
        // A named section below the tasks is not part of them.
        let md = "## Action Items\n- Send the plan\n\n**Key Decisions**\n- Ship Friday\n\n**Summary**\n- A point";
        assert_eq!(action_items(md).len(), 1);
        assert_eq!(decisions(md), vec!["Ship Friday"]);
    }

    #[test]
    fn a_bold_section_after_the_tasks_is_not_part_of_them() {
        for heading in ["Risks", "Discussion Highlights", "Open Questions", "Riesgos", "Temas tratados"] {
            let md = format!("## Action Items\n- Send the plan\n\n**{heading}**\n- Not a task");
            assert_eq!(action_items(&md).len(), 1, "{heading}");
        }
    }
}
