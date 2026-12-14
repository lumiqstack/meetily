import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestInstance, type ReactTestRenderer } from 'react-test-renderer';
import type { ReactNode } from 'react';

const originalCore = { ...await import('@tauri-apps/api/core') };
const originalEvent = { ...await import('@tauri-apps/api/event') };
const originalToast = { ...await import('sonner') };
const originalDialog = { ...await import('../../src/components/ui/dialog') };
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originalCore);
  mock.module('@tauri-apps/api/event', () => originalEvent);
  mock.module('sonner', () => originalToast);
  mock.module('../../src/components/ui/dialog', () => originalDialog);
});

// Radix portals need a DOM; the test renderer has none, so render dialog parts inline.
const Pass = ({ children }: { children?: ReactNode }) => <div>{children}</div>;
mock.module('../../src/components/ui/dialog', () => ({
  Dialog: ({ open, children }: { open: boolean; children?: ReactNode }) => (open ? <div data-dialog>{children}</div> : null),
  DialogContent: Pass,
  DialogHeader: Pass,
  DialogFooter: Pass,
  DialogTitle: Pass,
  DialogDescription: Pass,
}));

const toastSuccess = mock(() => {});
mock.module('sonner', () => ({ toast: { success: toastSuccess, error() {}, info() {}, warning() {} } }));
const originalSwitch = { ...await import('../../src/components/ui/switch') };
afterAll(() => mock.module('../../src/components/ui/switch', () => originalSwitch));
mock.module('../../src/components/ui/switch', () => ({
  Switch: (props: { checked: boolean; onCheckedChange: (on: boolean) => void }) => (
    <input type="checkbox" data-switch checked={props.checked} onChange={(e) => props.onCheckedChange(e.target.checked)} />
  ),
}));

const handlers = new Map<string, Set<() => void>>();
mock.module('@tauri-apps/api/event', () => ({
  ...originalEvent,
  listen: async (name: string, handler: () => void) => {
    const listening = handlers.get(name) ?? new Set();
    handlers.set(name, listening.add(handler));
    return () => listening.delete(handler);
  },
}));

const MB = 1024 * 1024;
const survey = {
  meetings: [
    { meeting_id: 'done', title: 'Weekly sync', created_at: '2026-01-10T10:00:00Z', kept: false, audio: { state: 'removable', bytes: 40 * MB } },
    {
      meeting_id: 'pending',
      title: 'Not transcribed',
      created_at: '2026-01-11T10:00:00Z',
      kept: false,
      audio: { state: 'held', bytes: 10 * MB, reason: { code: 'not_transcribed', text: 'Not transcribed yet. The audio is the only copy.' } },
    },
    { meeting_id: 'other', title: 'Planning', created_at: '2026-01-12T10:00:00Z', kept: true, audio: { state: 'removable', bytes: 8 * MB } },
  ],
  orphans: [],
  volumes: [{ mount_point: '/', free_bytes: 5 * 1024 * MB, total_bytes: 100 * 1024 * MB, audio_bytes: 58 * MB }],
  audio_bytes: 58 * MB,
};

let retention = { prefs: { enabled: true, keep_months: 1, confirmed: false }, preview: { meetings: 2, bytes: 48 * MB } };
const calls: { command: string; args?: Record<string, unknown> }[] = [];
const invoke = mock(async (command: string, args?: Record<string, unknown>): Promise<unknown> => {
  calls.push({ command, args });
  if (command === 'recordings_survey') return survey;
  if (command === 'audio_retention_get') return retention;
  if (command === 'audio_retention_set') {
    const { enabled, keepMonths } = args as { enabled: boolean; keepMonths: number };
    retention = { prefs: { enabled, keep_months: keepMonths, confirmed: false }, preview: retention.preview };
    return retention;
  }
  if (command === 'audio_retention_apply') {
    retention = { prefs: { ...retention.prefs, confirmed: true }, preview: { meetings: 0, bytes: 0 } };
    return { freed_bytes: 48 * MB, purged_meetings: ['done', 'other'], purged_orphans: 0, skipped: [], failed: [] };
  }
  if (command === 'recordings_purge') {
    return { freed_bytes: 40 * MB, purged_meetings: ['done'], purged_orphans: 0, skipped: [], failed: [] };
  }
  throw new Error(`Unexpected command: ${command}`);
});
mock.module('@tauri-apps/api/core', () => ({ ...originalCore, invoke }));
const { StorageSettings } = await import('../../src/components/Storage/StorageSettings');

const flush = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 0)); });

const textOf = (node: ReactTestInstance | string): string =>
  typeof node === 'string' ? node : node.children.map(textOf).join('');
const checkboxes = (r: ReactTestRenderer) =>
  r.root.findAll((n) => n.type === 'input' && n.props.type === 'checkbox' && !n.props['data-switch']);
const statusLine = (r: ReactTestRenderer) => textOf(r.root.find((n) => n.props['data-retention-status'] === true));
const buttonWith = (r: ReactTestRenderer, label: string) =>
  r.root.findAll((n) => n.type === 'button' && textOf(n).includes(label))[0];

async function render() {
  let renderer!: ReactTestRenderer;
  await act(async () => { renderer = create(<StorageSettings />); });
  await flush();
  return renderer;
}

describe('Storage settings', () => {
  beforeEach(() => {
    // Earlier renders are never unmounted; only the current one should hear events.
    handlers.clear();
    calls.length = 0;
    toastSuccess.mockClear();
    retention = { prefs: { enabled: true, keep_months: 1, confirmed: false }, preview: { meetings: 2, bytes: 48 * MB } };
  });

  test('held rows show the reason and offer no checkbox', async () => {
    const r = await render();
    const labels = checkboxes(r).map((c) => c.props['aria-label']);
    expect(labels).toEqual(['Select Weekly sync', 'Select Planning']);
    expect(textOf(r.root)).toContain('Not transcribed yet. The audio is the only copy.');
    expect(textOf(r.root)).toContain('Recordings use 58.0 MB');
    expect(textOf(r.root)).toContain('5.0 GB free of 100.0 GB on /');
  });

  test('confirming states the count and bytes and purges by id only', async () => {
    const r = await render();
    await act(async () => { buttonWith(r, '30 days').props.onClick(); });
    expect(checkboxes(r).map((c) => c.props.checked)).toEqual([true, true]);

    await act(async () => { checkboxes(r)[1].props.onChange({ target: { checked: false } }); });
    await act(async () => { buttonWith(r, 'Remove selected audio').props.onClick(); });

    const dialog = r.root.find((n) => n.props['data-dialog'] === true);
    expect(textOf(dialog)).toContain('Permanently remove the audio of 1 meeting? This frees 40.0 MB.');
    expect(textOf(dialog)).toContain('Transcripts and summaries are kept.');

    calls.length = 0;
    await act(async () => { await buttonWith(r, 'Remove audio').props.onClick(); });
    await flush();

    expect(calls[0]).toEqual({
      command: 'recordings_purge',
      args: { request: { meetingIds: ['done'], orphanFolders: [] } },
    });
    expect(calls.some((c) => c.command === 'recordings_survey')).toBe(true);
    expect(toastSuccess).toHaveBeenCalledTimes(1);
    expect(r.root.findAll((n) => n.props['data-dialog'] === true)).toHaveLength(0);
  });

  test('refreshes when meetings change', async () => {
    await render();
    calls.length = 0;
    await act(async () => { handlers.get('meetings-changed')!.forEach((handler) => handler()); });
    await flush();
    expect(calls.map((c) => c.command).sort()).toEqual(['audio_retention_get', 'recordings_survey']);
  });

  test('rows marked Keep audio say so', async () => {
    const r = await render();
    const marked = r.root.findAll((n) => n.props['data-kept'] === true);
    expect(marked).toHaveLength(1);
    expect(textOf(marked[0].parent!.parent!)).toContain('Planning');
  });

  test('old audio waits for approval, and approving removes it', async () => {
    const r = await render();
    expect(statusLine(r)).toBe(
      'Nothing has been removed yet. Waiting for your approval to remove the audio of 2 meetings (48.0 MB).',
    );
    expect(calls.some((c) => c.command === 'audio_retention_apply')).toBe(false);

    await act(async () => { buttonWith(r, 'Review and remove').props.onClick(); });
    const dialog = r.root.find((n) => n.props['data-dialog'] === true);
    expect(textOf(dialog)).toContain('Permanently remove the audio of 2 meetings older than 1 month? This frees 48.0 MB.');

    await act(async () => { await buttonWith(r, 'Remove old audio').props.onClick(); });
    await flush();
    expect(calls.filter((c) => c.command === 'audio_retention_apply')).toHaveLength(1);
    expect(toastSuccess).toHaveBeenCalledTimes(1);
    expect(statusLine(r)).toBe('No audio is older than 1 month right now.');
    expect(buttonWith(r, 'Review and remove')).toBeUndefined();
  });

  test('changing the period or turning it off saves at once and removes nothing', async () => {
    const r = await render();
    const select = r.root.find((n) => n.type === 'select');
    expect(select.findAll((n) => n.type === 'option').map(textOf)).toEqual(['1 month', '3 months', '6 months', '1 year', '2 years']);

    calls.length = 0;
    await act(async () => { select.props.onChange({ target: { value: '6' } }); });
    await flush();
    expect(calls[0]).toEqual({ command: 'audio_retention_set', args: { enabled: true, keepMonths: 6 } });

    calls.length = 0;
    const toggle = r.root.find((n) => n.props['data-switch'] === true);
    await act(async () => { toggle.props.onChange({ target: { checked: false } }); });
    await flush();
    expect(calls[0]).toEqual({ command: 'audio_retention_set', args: { enabled: false, keepMonths: 6 } });
    expect(statusLine(r)).toBe(
      'Off. Audio stays until you remove it. Turning this on would remove the audio of 2 meetings (48.0 MB).',
    );
    expect(buttonWith(r, 'Review and remove')).toBeUndefined();
    expect(calls.some((c) => c.command === 'audio_retention_apply')).toBe(false);
  });
});
