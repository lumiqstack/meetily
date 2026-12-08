/**
 * `recording-guard` event handling: the warning before a forgotten recording
 * stops itself, its "Keep recording" action, and the notice after the stop.
 * Post-processing after the stop is driven by `recording-stop-complete`,
 * which the backend also emits; nothing here starts it.
 */

/** Mirrors `RECORDING_GUARD_EVENT` in audio/recording_guard.rs. */
export const RECORDING_GUARD_EVENT = 'recording-guard';

export type GuardReason = 'silence' | 'max_duration';

/** Mirrors `GuardEvent` in audio/recording_guard.rs — change both together. */
export type RecordingGuardEvent =
  | { kind: 'warning'; warning_id: number; reason: GuardReason; stops_in_seconds: number }
  | { kind: 'cleared'; warning_id: number; cause: 'kept' | 'activity' }
  | { kind: 'stopped'; reason: GuardReason };

const REASONS: readonly string[] = ['silence', 'max_duration'];
const CAUSES: readonly string[] = ['kept', 'activity'];

function isReason(value: unknown): value is GuardReason {
  return typeof value === 'string' && REASONS.includes(value);
}

/** Null for anything this build does not understand, such as a newer backend's event. */
export function parseGuardEvent(payload: unknown): RecordingGuardEvent | null {
  if (typeof payload !== 'object' || payload === null) return null;
  const p = payload as Record<string, unknown>;
  switch (p.kind) {
    case 'warning':
      if (typeof p.warning_id !== 'number' || !isReason(p.reason)) return null;
      return {
        kind: 'warning',
        warning_id: p.warning_id,
        reason: p.reason,
        stops_in_seconds: typeof p.stops_in_seconds === 'number' ? p.stops_in_seconds : 60,
      };
    case 'cleared':
      if (typeof p.warning_id !== 'number' || typeof p.cause !== 'string' || !CAUSES.includes(p.cause)) {
        return null;
      }
      return { kind: 'cleared', warning_id: p.warning_id, cause: p.cause as 'kept' | 'activity' };
    case 'stopped':
      if (!isReason(p.reason)) return null;
      return { kind: 'stopped', reason: p.reason };
    default:
      return null;
  }
}

/** One toast per warning, so `cleared` dismisses exactly the one it names. */
export function guardToastId(warningId: number): string {
  return `recording-guard-${warningId}`;
}

export interface GuardToastText {
  title: string;
  description: string;
}

/**
 * No countdown: the silence clock stands still while paused, so a ticking
 * number could be wrong. "About a minute" stays true.
 */
export function guardToastText(event: RecordingGuardEvent): GuardToastText {
  switch (event.kind) {
    case 'warning':
      return {
        title: event.reason === 'silence' ? 'No audio for a while' : 'Recording limit reached soon',
        description: 'Meetily will stop and save this recording in about a minute.',
      };
    case 'stopped':
      return {
        title: 'Recording stopped automatically',
        description: event.reason === 'silence'
          ? 'No audio was detected, so the recording was stopped and saved.'
          : 'It reached the maximum length, so it was stopped and saved.',
      };
    case 'cleared':
      return { title: '', description: '' };
  }
}

export interface GuardToastDeps {
  warn: (id: string, text: GuardToastText, onKeep: () => void) => void;
  dismiss: (id: string) => void;
  info: (text: GuardToastText) => void;
  /** invoke('keep_recording', { warningId }); resolves to whether the guard accepted it. */
  keepRecording: (warningId: number) => Promise<boolean>;
}

export function handleGuardEvent(event: RecordingGuardEvent, deps: GuardToastDeps): void {
  switch (event.kind) {
    case 'warning': {
      const id = guardToastId(event.warning_id);
      deps.warn(id, guardToastText(event), () => {
        deps.dismiss(id);
        // A refused keep means the recording already stopped or moved on;
        // the stopped/recording-stopped events tell the user.
        deps.keepRecording(event.warning_id).catch(error => {
          console.error('[recording-guard] keep_recording failed:', error);
        });
      });
      return;
    }
    case 'cleared':
      deps.dismiss(guardToastId(event.warning_id));
      return;
    case 'stopped':
      deps.info(guardToastText(event));
      return;
  }
}

export function hoursToMinutes(hours: number): number {
  return Math.round(hours * 60);
}

export function minutesToHours(minutes: number): number {
  return minutes / 60;
}
