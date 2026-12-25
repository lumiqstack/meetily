import { afterAll, beforeEach, describe, expect, mock, test } from 'bun:test';
import type { ReactNode } from 'react';
import { act, create, type ReactTestInstance, type ReactTestRenderer } from 'react-test-renderer';

// The brief lists what earlier meetings left open; ticking an item moves it
// to the done list at once and saves the mark, and a failed save puts it back.
const originals = {
  core: { ...await import('@tauri-apps/api/core') },
  sonner: { ...await import('sonner') },
  dialog: { ...await import('../../src/components/ui/dialog') },
  navigation: { ...await import('next/navigation') },
};
afterAll(() => {
  mock.module('@tauri-apps/api/core', () => originals.core);
  mock.module('sonner', () => originals.sonner);
  mock.module('../../src/components/ui/dialog', () => originals.dialog);
  mock.module('next/navigation', () => originals.navigation);
});

const Pass = ({ children }: { children?: ReactNode }) => <div>{children}</div>;
mock.module('../../src/components/ui/dialog', () => ({
  Dialog: ({ open, children }: { open: boolean; children?: ReactNode }) => (open ? <div>{children}</div> : null),
  DialogContent: Pass,
  DialogHeader: Pass,
  DialogFooter: Pass,
  DialogTitle: Pass,
  DialogDescription: Pass,
}));
const errors: string[] = [];
mock.module('sonner', () => ({
  toast: { success() {}, error: (title: string) => errors.push(title), info() {}, warning() {} },
}));
const pushed: string[] = [];
mock.module('next/navigation', () => ({ useRouter: () => ({ push: (url: string) => pushed.push(url) }) }));

const brief = {
  title: 'Standup',
  start: '2026-12-20T15:00:00Z',
  related: [
    { id: 'w2', title: 'Standup', date: '2026-12-13T15:00:00Z', relation: { kind: 'same_title' }, overview: 'Second week.', decisions: ['Ship on Friday'], has_summary: true },
  ],
  open_items: [
    { meeting_id: 'w2', meeting_title: 'Standup', meeting_date: '2026-12-13T15:00:00Z', key: 'k1', text: 'Send the plan', owner: 'Ana', due: null, done: false },
  ],
  done_items: [],
};

let failSave = false;
const saved: unknown[] = [];
const invoke = mock(async (command: string, args?: Record<string, unknown>): Promise<unknown> => {
  if (command === 'get_meeting_brief') return structuredClone(brief);
  if (command === 'set_action_item_done') {
    if (failSave) throw new Error('disk full');
    saved.push(args);
    return null;
  }
  return undefined;
});
mock.module('@tauri-apps/api/core', () => ({ ...originals.core, invoke }));
const { MeetingBriefDialog } = await import('../../src/components/MeetingMemory/MeetingBriefDialog');

const event = {
  id: 'e1', source: 'outlook_com' as const, title: 'Standup', start: '2026-12-20T15:00:00Z', end: '2026-12-20T15:30:00Z',
  organizer: null, attendees: [], location: null, body: null, teams_join_url: null, is_recurring_instance: false,
};

const text = (node: ReactTestInstance): string =>
  node.children.map((child) => (typeof child === 'string' ? child : text(child))).join('');

async function render(): Promise<ReactTestRenderer> {
  let renderer: ReactTestRenderer | undefined;
  await act(async () => {
    renderer = create(<MeetingBriefDialog event={event} onClose={() => undefined} />);
  });
  return renderer!;
}

const button = (renderer: ReactTestRenderer, title: string) =>
  renderer.root.find((node) => node.type === 'button' && node.props.title === title);

const heading = (renderer: ReactTestRenderer, prefix: string) =>
  renderer.root.findAll((node) => node.type === 'h3' && text(node).startsWith(prefix)).map(text);

describe('MeetingBriefDialog', () => {
  beforeEach(() => {
    failSave = false;
    saved.length = 0;
    errors.length = 0;
    pushed.length = 0;
  });

  test('shows open items, the earlier meeting and its decisions', async () => {
    const renderer = await render();
    const all = text(renderer.root);
    expect(heading(renderer, 'Open action items')).toEqual(['Open action items (1)']);
    expect(all).toContain('Send the plan');
    expect(all).toContain('Second week.');
    expect(all).toContain('Ship on Friday');
    expect(all).toContain('Same subject');
  });

  test('ticking an item saves the mark and moves it to done', async () => {
    const renderer = await render();
    await act(async () => {
      button(renderer, 'Mark as done').props.onClick();
    });
    expect(saved).toEqual([{ meetingId: 'w2', itemKey: 'k1', done: true }]);
    expect(heading(renderer, 'Open action items')).toEqual(['Open action items (0)']);
    expect(text(renderer.root)).toContain('Show 1 done');
  });

  test('a failed save puts the item back and says so', async () => {
    failSave = true;
    const renderer = await render();
    await act(async () => {
      button(renderer, 'Mark as done').props.onClick();
    });
    expect(heading(renderer, 'Open action items')).toEqual(['Open action items (1)']);
    expect(errors).toEqual(['Could not save the action item']);
  });

  test('asking about the meetings opens the Ask page scoped to them', async () => {
    const renderer = await render();
    const ask = renderer.root.find((node) => node.type === 'button' && text(node).includes('Ask about these meetings'));
    await act(async () => {
      ask.props.onClick();
    });
    expect(pushed).toHaveLength(1);
    expect(new URL(pushed[0], 'http://app').searchParams.get('meetings')).toBe('w2');
  });
});
