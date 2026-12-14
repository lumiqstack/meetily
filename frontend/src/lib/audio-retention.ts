import { invoke } from '@tauri-apps/api/core';
import { formatBytes, type PurgeReport } from '@/lib/recordings';

// Mirrors src-tauri/src/recordings/retention.rs. Rust decides which meetings
// are old enough and safe to lose their audio; this file only words it.

/** Mirrors `RETENTION_EVENT` in recordings/retention.rs. */
export const AUDIO_RETENTION_EVENT = 'audio-retention';

export interface AudioRetentionPrefs {
  enabled: boolean;
  keep_months: number;
  /** The user approved what the current setting removes. */
  confirmed: boolean;
}

export interface RetentionPreview { meetings: number; bytes: number }
export interface RetentionState { prefs: AudioRetentionPrefs; preview: RetentionPreview }

export type AudioRetentionEvent =
  | { kind: 'pending'; meetings: number; bytes: number; keep_months: number }
  | { kind: 'purged'; meetings: number; freed_bytes: number; keep_months: number };

export const KEEP_MONTHS_CHOICES = [1, 3, 6, 12, 24] as const;

export const getAudioRetention = () => invoke<RetentionState>('audio_retention_get');
export const setAudioRetention = (enabled: boolean, keepMonths: number) =>
  invoke<RetentionState>('audio_retention_set', { enabled, keepMonths });
/** Records the user's approval and removes the old audio now. */
export const applyAudioRetention = () => invoke<PurgeReport>('audio_retention_apply');

export function monthsText(months: number): string {
  if (months % 12 === 0) {
    const years = months / 12;
    return years === 1 ? '1 year' : `${years} years`;
  }
  return months === 1 ? '1 month' : `${months} months`;
}

function meetingsText(count: number): string {
  return count === 1 ? '1 meeting' : `${count} meetings`;
}

/** Null for anything this build does not understand. */
export function parseRetentionEvent(payload: unknown): AudioRetentionEvent | null {
  if (typeof payload !== 'object' || payload === null) return null;
  const p = payload as Record<string, unknown>;
  if (typeof p.meetings !== 'number' || typeof p.keep_months !== 'number') return null;
  if (p.kind === 'pending' && typeof p.bytes === 'number') {
    return { kind: 'pending', meetings: p.meetings, bytes: p.bytes, keep_months: p.keep_months };
  }
  if (p.kind === 'purged' && typeof p.freed_bytes === 'number') {
    return { kind: 'purged', meetings: p.meetings, freed_bytes: p.freed_bytes, keep_months: p.keep_months };
  }
  return null;
}

/** True when old audio is waiting for the user's approval before anything is removed. */
export function needsApproval(state: RetentionState): boolean {
  return state.prefs.enabled && !state.prefs.confirmed && state.preview.meetings > 0;
}

/** The line under the setting: what it has done, will do, or is waiting for. */
export function retentionStatusText(state: RetentionState): string {
  const { prefs, preview } = state;
  const period = monthsText(prefs.keep_months);
  const amount = `the audio of ${meetingsText(preview.meetings)} (${formatBytes(preview.bytes)})`;
  if (!prefs.enabled) {
    return preview.meetings === 0
      ? 'Off. Audio stays until you remove it.'
      : `Off. Audio stays until you remove it. Turning this on would remove ${amount}.`;
  }
  if (preview.meetings === 0) return `No audio is older than ${period} right now.`;
  if (!prefs.confirmed) return `Nothing has been removed yet. Waiting for your approval to remove ${amount}.`;
  return `At the next clean-up, within a few hours, ${amount} will be removed.`;
}

/** The sentence the approval dialog asks. */
export function retentionConfirmText(state: RetentionState): string {
  const { prefs, preview } = state;
  return `Permanently remove the audio of ${meetingsText(preview.meetings)} older than ${monthsText(prefs.keep_months)}? This frees ${formatBytes(preview.bytes)}.`;
}

export function retentionPurgedText(event: Extract<AudioRetentionEvent, { kind: 'purged' }>): string {
  return `Removed the audio of ${meetingsText(event.meetings)} older than ${monthsText(event.keep_months)}, ${formatBytes(event.freed_bytes)} freed.`;
}
