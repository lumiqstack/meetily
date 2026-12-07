import { describe, expect, test } from 'bun:test';
import {
  guardToastId,
  handleGuardEvent,
  hoursToMinutes,
  minutesToHours,
  parseGuardEvent,
  type GuardToastDeps,
} from '../../src/lib/recording-guard';

function fakeDeps() {
  const log: string[] = [];
  let onKeep: (() => void) | undefined;
  const kept: number[] = [];
  const deps: GuardToastDeps = {
    warn: (id, text, keep) => { log.push(`warn ${id} ${text.title}`); onKeep = keep; },
    dismiss: (id) => { log.push(`dismiss ${id}`); },
    info: (text) => { log.push(`info ${text.title}`); },
    keepRecording: async (warningId) => { kept.push(warningId); return true; },
  };
  return { deps, log, kept, pressKeep: () => onKeep?.() };
}

describe('parseGuardEvent', () => {
  test('reads the shapes the backend sends', () => {
    expect(parseGuardEvent({ kind: 'warning', warning_id: 30064771073, reason: 'silence', stops_in_seconds: 60 }))
      .toEqual({ kind: 'warning', warning_id: 30064771073, reason: 'silence', stops_in_seconds: 60 });
    expect(parseGuardEvent({ kind: 'cleared', warning_id: 3, cause: 'kept' }))
      .toEqual({ kind: 'cleared', warning_id: 3, cause: 'kept' });
    expect(parseGuardEvent({ kind: 'stopped', reason: 'max_duration' }))
      .toEqual({ kind: 'stopped', reason: 'max_duration' });
  });

  // A newer backend must not crash the context or show a toast without an id.
  test('rejects unknown kinds and malformed payloads', () => {
    expect(parseGuardEvent({ kind: 'snoozed', warning_id: 1 })).toBeNull();
    expect(parseGuardEvent({ kind: 'warning', reason: 'silence' })).toBeNull();
    expect(parseGuardEvent({ kind: 'stopped', reason: 'boredom' })).toBeNull();
    expect(parseGuardEvent(null)).toBeNull();
    expect(parseGuardEvent('warning')).toBeNull();
  });
});

describe('handleGuardEvent', () => {
  // A cleared event must dismiss the toast its warning opened, or the
  // "will stop" toast lingers over a recording that keeps going.
  test('warning then cleared dismisses the same toast', () => {
    const { deps, log } = fakeDeps();
    handleGuardEvent({ kind: 'warning', warning_id: 7, reason: 'silence', stops_in_seconds: 60 }, deps);
    handleGuardEvent({ kind: 'cleared', warning_id: 7, cause: 'activity' }, deps);
    expect(log).toEqual([`warn ${guardToastId(7)} No audio for a while`, `dismiss ${guardToastId(7)}`]);
  });

  // Keep must answer the warning that is on screen, not some other id.
  test('keep dismisses the toast and sends its warning id', () => {
    const { deps, log, kept, pressKeep } = fakeDeps();
    handleGuardEvent({ kind: 'warning', warning_id: 42, reason: 'max_duration', stops_in_seconds: 60 }, deps);
    pressKeep();
    expect(kept).toEqual([42]);
    expect(log).toEqual([`warn ${guardToastId(42)} Recording limit reached soon`, `dismiss ${guardToastId(42)}`]);
  });

  test('stopped tells the user why', () => {
    const { deps, log } = fakeDeps();
    handleGuardEvent({ kind: 'stopped', reason: 'silence' }, deps);
    expect(log).toEqual(['info Recording stopped automatically']);
  });
});

test('hours and minutes round-trip for the maximum length setting', () => {
  expect(hoursToMinutes(4)).toBe(240);
  expect(hoursToMinutes(0.5)).toBe(30);
  expect(minutesToHours(240)).toBe(4);
  expect(hoursToMinutes(minutesToHours(90))).toBe(90);
});
