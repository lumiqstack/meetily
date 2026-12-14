import { describe, expect, test } from 'bun:test';
import {
  monthsText,
  needsApproval,
  parseRetentionEvent,
  retentionConfirmText,
  retentionPurgedText,
  retentionStatusText,
  type RetentionState,
} from '../../src/lib/audio-retention';

const GB = 1024 * 1024 * 1024;
const state = (prefs: Partial<RetentionState['prefs']>, meetings: number): RetentionState => ({
  prefs: { enabled: true, keep_months: 1, confirmed: false, ...prefs },
  preview: { meetings, bytes: meetings * GB },
});

describe('audio retention wording', () => {
  test('periods read as months or whole years', () => {
    expect([1, 3, 12, 18, 24].map(monthsText)).toEqual(['1 month', '3 months', '1 year', '18 months', '2 years']);
  });

  test('approval is needed only when on, unapproved and something is old enough', () => {
    expect(needsApproval(state({}, 3))).toBe(true);
    expect(needsApproval(state({}, 0))).toBe(false);
    expect(needsApproval(state({ confirmed: true }, 3))).toBe(false);
    expect(needsApproval(state({ enabled: false }, 3))).toBe(false);
  });

  test('the status line never claims a removal that has not been approved', () => {
    expect(retentionStatusText(state({}, 3))).toBe(
      'Nothing has been removed yet. Waiting for your approval to remove the audio of 3 meetings (3.0 GB).',
    );
    expect(retentionStatusText(state({ confirmed: true }, 1))).toBe(
      'At the next clean-up, within a few hours, the audio of 1 meeting (1.0 GB) will be removed.',
    );
    expect(retentionStatusText(state({ confirmed: true, keep_months: 12 }, 0))).toBe(
      'No audio is older than 1 year right now.',
    );
    expect(retentionStatusText(state({ enabled: false }, 0))).toBe('Off. Audio stays until you remove it.');
  });

  test('the confirmation states the count, the period and the bytes', () => {
    expect(retentionConfirmText(state({ keep_months: 3 }, 240))).toBe(
      'Permanently remove the audio of 240 meetings older than 3 months? This frees 240.0 GB.',
    );
  });

  test('events from the backend are parsed, and unknown ones ignored', () => {
    const purged = parseRetentionEvent({ kind: 'purged', meetings: 2, freed_bytes: 2 * GB, keep_months: 1 });
    expect(purged).toEqual({ kind: 'purged', meetings: 2, freed_bytes: 2 * GB, keep_months: 1 });
    expect(retentionPurgedText(purged as never)).toBe('Removed the audio of 2 meetings older than 1 month, 2.0 GB freed.');
    expect(parseRetentionEvent({ kind: 'pending', meetings: 1, bytes: 5, keep_months: 1 })?.kind).toBe('pending');
    expect(parseRetentionEvent({ kind: 'purged', meetings: 2 })).toBeNull();
    expect(parseRetentionEvent({ kind: 'later', meetings: 2, keep_months: 1 })).toBeNull();
    expect(parseRetentionEvent(null)).toBeNull();
  });
});
