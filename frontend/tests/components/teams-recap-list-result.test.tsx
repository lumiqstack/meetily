import { afterAll, describe, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer, type ReactTestInstance } from 'react-test-renderer';

// Check recap list reports on a line beside its button that stays, not in a
// toast that goes. The line comes from the stored last listing, so it is back
// whenever the home screen opens; a check that never reached the list says why there.
const originals = {
  core: { ...await import('@tauri-apps/api/core') },
  event: { ...await import('@tauri-apps/api/event') },
  sonner: { ...await import('sonner') },
};
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originals.core);
  mock.module('@tauri-apps/api/event', () => originals.event);
  mock.module('sonner', () => originals.sonner);
});

const toasts: string[] = [];
const toastOf = (kind: string) => (title: string) => {
  toasts.push(`${kind}: ${title}`);
};
mock.module('sonner', () => ({
  toast: { error: toastOf('error'), success: toastOf('success'), warning: toastOf('warning'), info: toastOf('info') },
}));
mock.module('@tauri-apps/api/event', () => ({ ...originals.event, listen: async () => () => undefined }));

let stored: unknown = null;
let lastSyncDate: string | null = null;
let check: () => Promise<unknown> = async () => ({});
let sync: () => Promise<unknown> = async () => ({});
const invoke = mock(async (command: string, _args?: unknown): Promise<unknown> => {
  if (command === 'get_teams_recap_sync_state_command') {
    return { sinceDate: null, lastSyncDate, knownRecaps: 0, available: true, lastListing: stored };
  }
  if (command === 'teams_recap_list_debug_command') return check();
  if (command === 'sync_teams_recaps_command') return sync();
  return undefined;
});
mock.module('@tauri-apps/api/core', () => ({ ...originals.core, invoke }));
const { TeamsRecapSync } = await import('../../src/components/TeamsRecapSync');

const readNow = (listed: number, synced: number) => ({
  readAt: new Date().toISOString(), windowStart: '2026-10-29T01:16:21+00:00',
  listed, synced, noAccess: 0, pending: listed - synced, notReady: 0, error: null, endedEarlyAt: null,
});

async function render(): Promise<ReactTestRenderer> {
  let renderer: ReactTestRenderer | undefined;
  await act(async () => {
    renderer = create(<TeamsRecapSync vaultConfigured />);
  });
  return renderer!;
}

const resultLine = (renderer: ReactTestRenderer): string | null => {
  const found = renderer.root.findAll((node) => node.props['data-testid'] === 'recap-list-result');
  return found.length ? found[0].children.join('') : null;
};

async function press(renderer: ReactTestRenderer, label: string) {
  const button = renderer.root.find(
    (node: ReactTestInstance) => node.type === 'button' && node.children.filter((child) => typeof child === 'string').join('') === label,
  );
  await act(async () => {
    await button.props.onClick();
  });
}
const pressCheck = (renderer: ReactTestRenderer) => press(renderer, 'Check recap list');

describe('Check recap list result line', () => {
  test('shows the stored result when the home screen opens', async () => {
    stored = readNow(28, 3);
    toasts.length = 0;
    const renderer = await render();
    expect(resultLine(renderer)).toMatch(/^Checked at .+: 28 recaps, 3 already synced, 25 pending\.$/);
    await act(async () => renderer.unmount());
  });

  test('a check puts what it read on the line, with no toast', async () => {
    stored = null;
    toasts.length = 0;
    const renderer = await render();
    expect(resultLine(renderer)).toBeNull();
    check = async () => {
      stored = readNow(28, 0);
      return {};
    };
    await pressCheck(renderer);
    expect(resultLine(renderer)).toMatch(/: 28 recaps, 0 already synced, 28 pending\.$/);
    expect(toasts).toEqual([]);
    await act(async () => renderer.unmount());
  });

  test('a check that never reached the list says why on the line', async () => {
    stored = readNow(28, 0);
    toasts.length = 0;
    const renderer = await render();
    check = async () => {
      throw 'A Teams recap sync is already running.';
    };
    await pressCheck(renderer);
    expect(resultLine(renderer)).toBe('Check failed: A Teams recap sync is already running.');
    expect(toasts).toEqual([]);
    await act(async () => renderer.unmount());
  });
});

describe('The date beside the buttons', () => {
  const dateField = (renderer: ReactTestRenderer) =>
    renderer.root.find((node: ReactTestInstance) => node.type === 'input' && node.props.type === 'date');
  const label = (renderer: ReactTestRenderer) =>
    renderer.root.findAll((node: ReactTestInstance) => node.type === 'label')[0].findAllByType('span')[0].children.join('');

  test('is where the first sync starts, and later how far the next one looks back', async () => {
    lastSyncDate = null;
    let renderer = await render();
    expect(label(renderer)).toBe('Start from');
    await act(async () => renderer.unmount());

    lastSyncDate = '2026-12-24T21:26:04+00:00';
    renderer = await render();
    expect(label(renderer)).toBe('Look back to');
    invoke.mockClear();
    await act(async () => dateField(renderer).props.onChange({ target: { value: '2026-12-01' } }));
    await act(async () => dateField(renderer).props.onBlur());
    expect(invoke.mock.calls[0]).toEqual(['set_teams_recap_sync_prefs_command', { sinceDate: '2026-12-01' }]);
    await act(async () => renderer.unmount());
  });
});

describe('A sync that lost its connection', () => {
  test('says so, not that it finished', async () => {
    toasts.length = 0;
    const renderer = await render();
    sync = async () => ({
      scanned: 3, new: 1, updated: 0, skipped: 0, kept: 0, notReady: 0, unread: 1,
      failed: [{ title: 'Standup', error: 'boom' }], possibleDuplicates: [], meetingsFolder: 'V/Meetings',
    });
    await press(renderer, 'Sync Teams recaps');
    expect(toasts).toEqual(['warning: Teams recap sync stopped: no connection to Teams']);
    await act(async () => renderer.unmount());
  });
});
