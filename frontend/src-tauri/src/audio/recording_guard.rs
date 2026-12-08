//! Stops a forgotten recording: after a stretch with no sound, or at a
//! maximum length, always with a warning about a minute before.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::sync::oneshot;

use super::audio_activity::{AudioActivitySnapshot, AudioPosition};
use super::recording_commands::{current_session, stop_recording_for_session, RecordingArgs, StopOutcome};
use super::recording_state::RecordingState;
use crate::notifications::commands::NotificationManagerState;
use crate::notifications::types::{Notification, NotificationPriority, NotificationTimeout, NotificationType};

/// How long before a stop the warning goes out, and the least time between
/// a warning and its stop.
pub const GUARD_WARNING_LEAD: Duration = Duration::from_secs(60);
/// "Keep recording" on a maximum-length warning moves the cap this far past now.
pub const MAX_DURATION_EXTENSION: Duration = Duration::from_secs(60 * 60);

/// `None` disables that limit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuardPolicy {
    pub silence: Option<Duration>,
    pub max_duration: Option<Duration>,
}

impl GuardPolicy {
    pub fn is_off(&self) -> bool {
        self.silence.is_none() && self.max_duration.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Silence,
    MaxDuration,
}

/// High 32 bits: the guard's serial, one per session. Low 32 bits: the
/// warning count in that guard. A keep naming an older warning or session
/// never matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WarningId(u64);

#[derive(Debug, Clone, Copy)]
pub struct GuardObservation {
    /// Wall clock since start, pauses included.
    pub wall: Duration,
    pub activity: AudioActivitySnapshot,
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GuardAction {
    Warn { id: WarningId, reason: StopReason, stops_in: Duration },
    Clear { id: WarningId, cause: ClearCause },
    Stop(StopReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearCause {
    /// The user pressed "Keep recording".
    Kept,
    /// Sound returned or the recording resumed: no limit is near any more.
    Activity,
}

/// Silence is measured on the audio clock, which stands still while paused;
/// the maximum length on the wall clock, which does not.
#[derive(Debug)]
pub struct Guard {
    policy: GuardPolicy,
    serial: u32,
    warnings_issued: u32,
    /// Silence counts from the later of the last sound and this point, which
    /// "keep" and resume move to now.
    presence: Option<AudioPosition>,
    max_duration_deadline: Option<Duration>,
    was_paused: bool,
    phase: Phase,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Phase {
    Watching,
    Warned { id: WarningId, stop_at: Duration },
    Stopped,
}

impl Guard {
    pub fn new(policy: GuardPolicy, serial: u32) -> Self {
        Self {
            policy,
            serial,
            warnings_issued: 0,
            presence: None,
            max_duration_deadline: policy.max_duration,
            was_paused: false,
            phase: Phase::Watching,
        }
    }

    pub fn step(&mut self, obs: GuardObservation) -> Option<GuardAction> {
        if self.phase == Phase::Stopped {
            return None;
        }
        if self.was_paused && !obs.paused {
            self.presence = Some(obs.activity.now);
        }
        self.was_paused = obs.paused;

        let near = self.nearest_limit(&obs).filter(|(_, remaining)| *remaining <= GUARD_WARNING_LEAD);
        match (self.phase, near) {
            (Phase::Watching, Some((reason, _))) => {
                self.warnings_issued += 1;
                let id = WarningId((u64::from(self.serial) << 32) | u64::from(self.warnings_issued));
                // A late tick can find a limit already passed; the user still
                // gets the full lead before the stop.
                self.phase = Phase::Warned { id, stop_at: obs.wall + GUARD_WARNING_LEAD };
                Some(GuardAction::Warn { id, reason, stops_in: GUARD_WARNING_LEAD })
            }
            (Phase::Warned { stop_at, .. }, Some((reason, remaining))) => {
                if remaining.is_zero() && obs.wall >= stop_at {
                    self.phase = Phase::Stopped;
                    Some(GuardAction::Stop(reason))
                } else {
                    None
                }
            }
            (Phase::Warned { id, .. }, None) => {
                self.phase = Phase::Watching;
                Some(GuardAction::Clear { id, cause: ClearCause::Activity })
            }
            (Phase::Watching, None) | (Phase::Stopped, _) => None,
        }
    }

    /// "Keep recording" for warning `id`. Ignored unless `id` is the
    /// outstanding warning, so a second press or an old toast does nothing.
    pub fn keep(&mut self, id: WarningId, obs: GuardObservation) -> Option<GuardAction> {
        match self.phase {
            Phase::Warned { id: current, .. } if current == id => {}
            _ => return None,
        }
        self.presence = Some(obs.activity.now);
        if let Some(deadline) = self.max_duration_deadline {
            if deadline.saturating_sub(obs.wall) <= GUARD_WARNING_LEAD {
                self.max_duration_deadline = Some(obs.wall + MAX_DURATION_EXTENSION);
            }
        }
        self.phase = Phase::Watching;
        Some(GuardAction::Clear { id, cause: ClearCause::Kept })
    }

    /// The limit with the least time left, and that time (zero once passed).
    /// On a tie the maximum length wins, since it does not depend on audio.
    fn nearest_limit(&self, obs: &GuardObservation) -> Option<(StopReason, Duration)> {
        let silence = self.policy.silence.map(|limit| {
            let silent_for = match obs.activity.last_sound.max(self.presence) {
                Some(since) => obs.activity.now.duration_since(since),
                None => obs.activity.silent_for(),
            };
            (StopReason::Silence, limit.saturating_sub(silent_for))
        });
        let max_duration = self
            .max_duration_deadline
            .map(|deadline| (StopReason::MaxDuration, deadline.saturating_sub(obs.wall)));
        match (silence, max_duration) {
            (Some(s), Some(m)) => Some(if s.1 < m.1 { s } else { m }),
            (s, m) => s.or(m),
        }
    }
}

impl GuardObservation {
    /// None once the session has stopped or was cleaned up.
    pub fn read(session: &RecordingState) -> Option<Self> {
        let wall = session.get_recording_duration()?;
        Some(Self {
            wall: Duration::from_secs_f64(wall),
            activity: session.activity().snapshot(),
            paused: session.is_paused(),
        })
    }
}

/// Requests to the guard task, which alone mutates its `Guard`.
#[derive(Debug)]
pub enum GuardRequest {
    /// Replies whether the warning was still outstanding.
    Keep(WarningId, oneshot::Sender<bool>),
}

/// Rust to UI, on `RECORDING_GUARD_EVENT`. Mirrors `RecordingGuardEvent` in
/// frontend/src/lib/recording-guard.ts; change both together.
pub const RECORDING_GUARD_EVENT: &str = "recording-guard";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuardEvent {
    Warning { warning_id: WarningId, reason: StopReason, stops_in_seconds: u64 },
    Cleared { warning_id: WarningId, cause: ClearCause },
    /// Sent only after the stop actually happened.
    Stopped { reason: StopReason },
}

const GUARD_TICK: Duration = Duration::from_secs(1);
static GUARD_SERIAL: AtomicU32 = AtomicU32::new(0);

/// Start the guard for `session`. Does nothing when both limits are off or
/// the session already has a guard.
pub(crate) fn spawn_recording_guard<R: Runtime>(
    app: AppHandle<R>,
    session: Arc<RecordingState>,
    policy: GuardPolicy,
) {
    if policy.is_off() {
        info!("Recording guard off for this recording");
        return;
    }
    let Some(mut inbox) = session.install_guard_inbox() else {
        warn!("Recording guard already running for this session");
        return;
    };
    let serial = GUARD_SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
    info!("Recording guard started: {:?}", policy);
    tokio::spawn(async move {
        let mut guard = Guard::new(policy, serial);
        let mut tick = tokio::time::interval(GUARD_TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                // A keep already queued must win over the tick that would stop.
                biased;
                Some(GuardRequest::Keep(id, reply)) = inbox.recv() => {
                    let action = GuardObservation::read(&session).and_then(|obs| guard.keep(id, obs));
                    let accepted = action.is_some();
                    if let Some(action) = action {
                        emit_action(&app, &action);
                    }
                    let _ = reply.send(accepted);
                    continue;
                }
                _ = tick.tick() => {}
            }
            if !session.is_recording() {
                break;
            }
            let Some(obs) = GuardObservation::read(&session) else {
                break;
            };
            match guard.step(obs) {
                Some(GuardAction::Stop(reason)) => {
                    stop_for(&app, &session, reason).await;
                    break;
                }
                Some(action) => {
                    emit_action(&app, &action);
                    if let GuardAction::Warn { reason, .. } = action {
                        notify(&app, warning_body(reason)).await;
                    }
                }
                None => {}
            }
        }
        info!("Recording guard stopped");
    });
}

fn emit_action<R: Runtime>(app: &AppHandle<R>, action: &GuardAction) {
    let event = match *action {
        GuardAction::Warn { id, reason, stops_in } => {
            info!("Recording guard warning: {:?}, stopping in {:?}", reason, stops_in);
            GuardEvent::Warning { warning_id: id, reason, stops_in_seconds: stops_in.as_secs() }
        }
        GuardAction::Clear { id, cause } => {
            info!("Recording guard warning cleared: {:?}", cause);
            GuardEvent::Cleared { warning_id: id, cause }
        }
        GuardAction::Stop(reason) => GuardEvent::Stopped { reason },
    };
    if let Err(e) = app.emit(RECORDING_GUARD_EVENT, event) {
        warn!("Failed to emit recording guard event: {}", e);
    }
}

async fn stop_for<R: Runtime>(app: &AppHandle<R>, session: &Arc<RecordingState>, reason: StopReason) {
    info!("Recording guard stopping the recording: {:?}", reason);
    let args = RecordingArgs { save_path: String::new() };
    match stop_recording_for_session(app.clone(), args, Some(session)).await {
        Ok(StopOutcome::Stopped) => {
            emit_action(app, &GuardAction::Stop(reason));
            if let Err(e) = app.emit("recording-stop-complete", true) {
                error!("Failed to emit recording-stop-complete after automatic stop: {}", e);
            }
            crate::tray::update_tray_menu(app);
            notify(app, stopped_body(reason)).await;
        }
        // The user stopped first, or a newer recording owns the manager.
        Ok(outcome) => info!("Recording guard stop not needed: {:?}", outcome),
        Err(e) => {
            error!("Automatic recording stop failed: {}", e);
            let _ = app.emit(
                "linux-audio-notice",
                serde_json::json!({"error": true, "message": format!("Could not finish saving the recording: {}", e)}),
            );
        }
    }
}

fn warning_body(reason: StopReason) -> String {
    let why = match reason {
        StopReason::Silence => "No audio has been heard for a while.",
        StopReason::MaxDuration => "This recording is reaching its maximum length.",
    };
    format!("{why} Meetily will stop and save it in about a minute. Open Meetily to keep recording.")
}

fn stopped_body(reason: StopReason) -> String {
    match reason {
        StopReason::Silence => "Recording stopped and saved automatically: no audio was detected.",
        StopReason::MaxDuration => "Recording stopped and saved automatically: it reached the maximum length.",
    }
    .to_string()
}

async fn notify<R: Runtime>(app: &AppHandle<R>, body: String) {
    let Some(state) = app.try_state::<NotificationManagerState<R>>() else {
        return;
    };
    let manager = state.read().await;
    let Some(manager) = manager.as_ref() else {
        return;
    };
    let notification = Notification::new("Meetily", body, NotificationType::RecordingGuard)
        .with_priority(NotificationPriority::High)
        .with_timeout(NotificationTimeout::Seconds(60));
    if let Err(e) = manager.show_notification(notification).await {
        warn!("Recording guard notification failed: {}", e);
    }
}

/// "Keep recording" from the warning toast. Returns whether the guard
/// accepted it; false when the warning is gone or the recording has stopped.
#[tauri::command]
pub async fn keep_recording(warning_id: WarningId) -> Result<bool, String> {
    let accepted = match current_session().and_then(|session| session.guard_inbox().cloned()) {
        Some(inbox) => {
            let (reply, accepted) = oneshot::channel();
            inbox.send(GuardRequest::Keep(warning_id, reply)).is_ok() && accepted.await.unwrap_or(false)
        }
        None => false,
    };
    info!("Keep recording requested for {:?}: accepted={}", warning_id, accepted);
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const MIN: u64 = 60;

    fn policy(silence_min: Option<u64>, max_min: Option<u64>) -> GuardPolicy {
        GuardPolicy {
            silence: silence_min.map(|m| Duration::from_secs(m * MIN)),
            max_duration: max_min.map(|m| Duration::from_secs(m * MIN)),
        }
    }

    /// A recording as the guard task sees it, ticked once per second.
    struct Sim {
        guard: Guard,
        wall_secs: u64,
        audio_secs: u64,
        last_sound_secs: Option<u64>,
        paused: bool,
    }

    impl Sim {
        fn new(policy: GuardPolicy) -> Self {
            Self { guard: Guard::new(policy, 7), wall_secs: 0, audio_secs: 0, last_sound_secs: None, paused: false }
        }

        fn obs(&self) -> GuardObservation {
            let at = |secs: u64| AudioPosition::new(secs * u64::from(RATE), RATE);
            GuardObservation {
                wall: Duration::from_secs(self.wall_secs),
                activity: AudioActivitySnapshot {
                    now: at(self.audio_secs),
                    last_sound: self.last_sound_secs.map(at),
                },
                paused: self.paused,
            }
        }

        /// Advance `secs` seconds, one tick per second; returns every action.
        fn run(&mut self, secs: u64, sound: bool) -> Vec<GuardAction> {
            let mut actions = Vec::new();
            for _ in 0..secs {
                self.wall_secs += 1;
                if !self.paused {
                    self.audio_secs += 1;
                    if sound {
                        self.last_sound_secs = Some(self.audio_secs);
                    }
                }
                actions.extend(self.guard.step(self.obs()));
            }
            actions
        }

        fn keep(&mut self, id: WarningId) -> Option<GuardAction> {
            self.guard.keep(id, self.obs())
        }
    }

    fn warning_id(actions: &[GuardAction]) -> WarningId {
        actions
            .iter()
            .find_map(|a| match a {
                GuardAction::Warn { id, .. } => Some(*id),
                _ => None,
            })
            .expect("a warning")
    }

    fn kinds(actions: &[GuardAction]) -> Vec<&'static str> {
        actions
            .iter()
            .map(|a| match a {
                GuardAction::Warn { .. } => "warn",
                GuardAction::Clear { .. } => "clear",
                GuardAction::Stop(_) => "stop",
            })
            .collect()
    }

    /// A forgotten recording gets exactly one warning a minute ahead, then
    /// one stop at the silence limit.
    #[test]
    fn guard_warns_once_then_stops_at_silence_limit() {
        let mut sim = Sim::new(policy(Some(10), None));
        let before = sim.run(9 * MIN - 1, false);
        assert!(before.is_empty(), "{before:?}");
        let warned = sim.run(1, false);
        assert_eq!(
            warned,
            vec![GuardAction::Warn { id: warning_id(&warned), reason: StopReason::Silence, stops_in: GUARD_WARNING_LEAD }]
        );
        assert!(sim.run(MIN - 1, false).is_empty());
        assert_eq!(sim.run(1, false), vec![GuardAction::Stop(StopReason::Silence)]);
    }

    /// A tick that arrives long after the limit (sleep, clock jump) must
    /// still warn first and give the full lead before stopping.
    #[test]
    fn guard_one_late_tick_warns_and_does_not_stop() {
        let mut sim = Sim::new(policy(Some(10), Some(240)));
        sim.wall_secs = 300 * MIN;
        sim.audio_secs = 300 * MIN;
        let first = sim.guard.step(sim.obs());
        assert!(matches!(first, Some(GuardAction::Warn { .. })), "{first:?}");
        assert!(sim.run(MIN - 1, false).is_empty());
        assert_eq!(kinds(&sim.run(1, false)), vec!["stop"]);
    }

    /// Speech after the warning retires it, so no stale toast is left behind.
    #[test]
    fn guard_sound_during_warning_clears_it() {
        let mut sim = Sim::new(policy(Some(10), None));
        let warned = sim.run(9 * MIN, false);
        let id = warning_id(&warned);
        assert_eq!(sim.run(1, true), vec![GuardAction::Clear { id, cause: ClearCause::Activity }]);
        assert!(sim.run(9 * MIN - 1, false).is_empty());
    }

    /// Keep restarts the silence clock: the next warning is a full silence
    /// limit later, not a few seconds later.
    #[test]
    fn guard_keep_with_current_id_resets_silence() {
        let mut sim = Sim::new(policy(Some(10), None));
        let id = warning_id(&sim.run(9 * MIN + 30, false));
        assert_eq!(sim.keep(id), Some(GuardAction::Clear { id, cause: ClearCause::Kept }));
        assert!(sim.run(9 * MIN - 1, false).is_empty());
        assert_eq!(kinds(&sim.run(1, false)), vec!["warn"]);
    }

    /// A keep from an old toast (an earlier warning or session) must not
    /// cancel the warning that is actually pending.
    #[test]
    fn guard_keep_with_stale_id_is_ignored() {
        let mut sim = Sim::new(policy(Some(10), None));
        let first = warning_id(&sim.run(9 * MIN, false));
        sim.run(1, true);
        let second = warning_id(&sim.run(9 * MIN, false));
        assert_ne!(first, second);
        assert_eq!(sim.keep(first), None);

        let mut other_session = Sim::new(policy(Some(10), None));
        other_session.guard = Guard::new(policy(Some(10), None), 8);
        let foreign = warning_id(&other_session.run(9 * MIN, false));
        assert_eq!(sim.keep(foreign), None);

        assert_eq!(kinds(&sim.run(MIN, false)), vec!["stop"]);
    }

    /// A double click extends the cap once, not twice.
    #[test]
    fn guard_keep_is_idempotent() {
        let mut sim = Sim::new(policy(None, Some(240)));
        let id = warning_id(&sim.run(239 * MIN, false));
        assert!(sim.keep(id).is_some());
        assert_eq!(sim.keep(id), None);
        assert!(sim.run(59 * MIN - 1, false).is_empty());
        assert_eq!(kinds(&sim.run(2 * MIN, false)), vec!["warn", "stop"]);
    }

    /// Keep on a cap warning moves the cap an hour past now; the guard then
    /// warns and stops again at the new deadline.
    #[test]
    fn guard_keep_extends_max_duration() {
        let mut sim = Sim::new(policy(None, Some(240)));
        let id = warning_id(&sim.run(239 * MIN + 10, true));
        sim.keep(id);
        assert!(sim.run(59 * MIN - 1, true).is_empty());
        let actions = sim.run(MIN + 1, true);
        assert_eq!(kinds(&actions), vec!["warn", "stop"]);
        assert_eq!(actions[1], GuardAction::Stop(StopReason::MaxDuration));
        assert_eq!(sim.wall_secs, 299 * MIN + 10);
    }

    /// Paused time is not silence: two hours paused must not stop anything.
    #[test]
    fn guard_silence_frozen_while_paused() {
        let mut sim = Sim::new(policy(Some(10), None));
        sim.run(5 * MIN, false);
        sim.paused = true;
        assert!(sim.run(120 * MIN, false).is_empty());
    }

    /// Coming back from a pause counts as presence, so the user is not
    /// stopped seconds after resuming.
    #[test]
    fn guard_resume_restarts_silence() {
        let mut sim = Sim::new(policy(Some(10), None));
        sim.run(8 * MIN, false);
        sim.paused = true;
        sim.run(30 * MIN, false);
        sim.paused = false;
        assert!(sim.run(9 * MIN, false).is_empty());
        assert_eq!(kinds(&sim.run(1, false)), vec!["warn"]);
    }

    /// Resuming while warned retires the warning as well.
    #[test]
    fn guard_resume_clears_silence_warning() {
        let mut sim = Sim::new(policy(Some(10), None));
        let id = warning_id(&sim.run(9 * MIN, false));
        sim.paused = true;
        assert!(sim.run(MIN, false).is_empty());
        sim.paused = false;
        assert_eq!(sim.run(1, false), vec![GuardAction::Clear { id, cause: ClearCause::Activity }]);
    }

    /// The maximum length is wall time: it still fires while paused.
    #[test]
    fn guard_max_duration_fires_while_paused() {
        let mut sim = Sim::new(policy(Some(10), Some(240)));
        sim.run(MIN, true);
        sim.paused = true;
        let actions = sim.run(240 * MIN, false);
        assert_eq!(kinds(&actions), vec!["warn", "stop"]);
        assert_eq!(actions[1], GuardAction::Stop(StopReason::MaxDuration));
    }

    #[test]
    fn guard_disabled_limits_never_fire() {
        let mut sim = Sim::new(policy(None, None));
        assert!(sim.run(24 * 60 * MIN, false).is_empty());
    }

    /// After a stop nothing else comes out, so the session is stopped once.
    #[test]
    fn guard_stopped_is_terminal() {
        let mut sim = Sim::new(policy(Some(10), None));
        let actions = sim.run(10 * MIN, false);
        let id = warning_id(&actions);
        assert_eq!(kinds(&actions), vec!["warn", "stop"]);
        assert!(sim.run(MIN, true).is_empty());
        assert!(sim.run(30 * MIN, false).is_empty());
        assert_eq!(sim.keep(id), None);
    }

    /// With both limits on, the one that comes first warns and stops.
    #[test]
    fn guard_nearest_limit_wins() {
        let mut sim = Sim::new(policy(Some(10), Some(240)));
        sim.run(225 * MIN, true);
        let actions = sim.run(10 * MIN, false);
        assert_eq!(kinds(&actions), vec!["warn", "stop"]);
        assert_eq!(actions[1], GuardAction::Stop(StopReason::Silence));
    }

    /// The UI parses these exact shapes; a renamed field or tag would leave
    /// the warning toast without its Keep button or never dismiss it.
    #[test]
    fn guard_event_wire_shape() {
        let warning = GuardEvent::Warning {
            warning_id: WarningId((7 << 32) | 1),
            reason: StopReason::MaxDuration,
            stops_in_seconds: 60,
        };
        assert_eq!(
            serde_json::to_value(&warning).unwrap(),
            serde_json::json!({"kind": "warning", "warning_id": 30064771073u64, "reason": "max_duration", "stops_in_seconds": 60})
        );
        assert_eq!(
            serde_json::to_value(GuardEvent::Cleared { warning_id: WarningId(3), cause: ClearCause::Kept }).unwrap(),
            serde_json::json!({"kind": "cleared", "warning_id": 3, "cause": "kept"})
        );
        assert_eq!(
            serde_json::to_value(GuardEvent::Stopped { reason: StopReason::Silence }).unwrap(),
            serde_json::json!({"kind": "stopped", "reason": "silence"})
        );
        let id: WarningId = serde_json::from_value(serde_json::json!(30064771073u64)).unwrap();
        assert_eq!(id, WarningId((7 << 32) | 1));
    }
}
