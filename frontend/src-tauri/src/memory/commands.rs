use super::ask::{self, AskAnswer, AskScope, AskTurn};
use super::brief::{self, MeetingBrief};
use super::store;
use crate::calendar::CalendarEvent;
use crate::state::AppState;
use crate::summary::llm_target::LlmTarget;
use log::{info, warn};
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::State;
use tokio_util::sync::CancellationToken;

/// Questions being answered, by the id the page gave them, so Stop can
/// cancel the model call.
static ASKS: Lazy<Mutex<HashMap<String, CancellationToken>>> = Lazy::new(|| Mutex::new(HashMap::new()));

#[tauri::command]
pub async fn ask_meetings(
    state: State<'_, AppState>,
    ask_id: String,
    question: String,
    history: Option<Vec<AskTurn>>,
    scope: Option<AskScope>,
) -> Result<AskAnswer, String> {
    let pool = state.db_manager.pool();
    let target = LlmTarget::from_settings(pool).await?;
    let token = CancellationToken::new();
    ASKS.lock().unwrap().insert(ask_id.clone(), token.clone());
    info!(
        "Meeting question: {} chars, {} earlier turns, model {}",
        question.chars().count(),
        history.as_ref().map_or(0, Vec::len),
        target.provider_name
    );
    let started = std::time::Instant::now();
    let result = ask::ask(
        pool,
        &target,
        &question,
        history.as_deref().unwrap_or_default(),
        &scope.unwrap_or_default(),
        Some(&token),
    )
    .await;
    ASKS.lock().unwrap().remove(&ask_id);
    match &result {
        Ok(answer) => info!(
            "Meeting question answered in {:.1}s: {} sources, {} cited, {} meetings in scope",
            started.elapsed().as_secs_f64(),
            answer.sources.len(),
            answer.cited.len(),
            answer.meetings_in_scope
        ),
        Err(error) => warn!("Meeting question failed after {:.1}s: {}", started.elapsed().as_secs_f64(), error),
    }
    result
}

/// True when the question was still being answered.
#[tauri::command]
pub fn cancel_ask_meetings(ask_id: String) -> bool {
    match ASKS.lock().unwrap().remove(&ask_id) {
        Some(token) => {
            token.cancel();
            true
        }
        None => false,
    }
}

#[tauri::command]
pub async fn get_meeting_brief(state: State<'_, AppState>, event: CalendarEvent) -> Result<MeetingBrief, String> {
    brief::build(state.db_manager.pool(), &brief::target_for_event(&event))
        .await
        .map_err(|e| format!("Failed to build the meeting brief: {e}"))
}

#[tauri::command]
pub async fn set_action_item_done(
    state: State<'_, AppState>,
    meeting_id: String,
    item_key: String,
    done: bool,
) -> Result<(), String> {
    match store::set_item_done(state.db_manager.pool(), &meeting_id, &item_key, done).await {
        Ok(true) => Ok(()),
        Ok(false) => Err("That meeting no longer exists".to_string()),
        Err(e) => Err(format!("Failed to save the action item: {e}")),
    }
}
