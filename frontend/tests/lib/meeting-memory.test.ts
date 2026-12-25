import { describe, expect, test } from 'bun:test';
import {
  askHrefForBrief,
  briefToMarkdown,
  describeRelation,
  formatClock,
  parseAnswer,
  parseInlines,
  parseStoredTurns,
  scopeForPreset,
  type MeetingBrief,
} from '../../src/lib/meeting-memory';

const answer = {
  answer: 'Friday [1].',
  sources: [{ index: 1, meeting_id: 'm', title: 'T', date: '2026-12-01T10:00:00Z', kind: 'summary', excerpt: 'x', at_seconds: null }],
  cited: [1],
  model: 'ollama · llama',
  meetings_in_scope: 3,
};

const brief: MeetingBrief = {
  title: 'Standup',
  start: '2026-12-20T15:00:00Z',
  related: [
    {
      id: 'w2',
      title: 'Standup',
      date: '2026-12-13T15:00:00Z',
      relation: { kind: 'same_series' },
      overview: 'Second week.',
      decisions: ['Ship on Friday'],
      has_summary: true,
    },
    { id: 'w1', title: 'Standup', date: '2026-12-06T15:00:00Z', relation: { kind: 'same_series' }, overview: null, decisions: [], has_summary: false },
  ],
  open_items: [
    { meeting_id: 'w2', meeting_title: 'Standup', meeting_date: '2026-12-13T15:00:00Z', key: 'k', text: 'Send the plan', owner: 'Ana', due: 'Friday', done: false },
  ],
  done_items: [],
};

describe('parseInlines', () => {
  test('splits bold text and citations of sources that exist', () => {
    expect(parseInlines('**Ana** owns it [1, 3] and [9].', 2)).toEqual([
      { kind: 'bold', text: 'Ana' },
      { kind: 'text', text: ' owns it ' },
      { kind: 'cite', sources: [1] },
      { kind: 'text', text: ' and ' },
      { kind: 'text', text: '[9]' },
      { kind: 'text', text: '.' },
    ]);
  });
});

describe('parseAnswer', () => {
  test('groups list lines and joins paragraph lines', () => {
    const blocks = parseAnswer('## Heading\nFirst line\nsecond line\n\n- one [1]\n- two\n1. first\n2. second', 1);
    expect(blocks.map((b) => b.kind)).toEqual(['paragraph', 'list', 'list']);
    expect(blocks[0]).toEqual({ kind: 'paragraph', inlines: [{ kind: 'text', text: 'Heading First line second line' }] });
    const [, bullets, numbers] = blocks;
    expect(bullets).toMatchObject({ kind: 'list', ordered: false });
    expect(bullets.kind === 'list' && bullets.items.length).toBe(2);
    expect(numbers).toMatchObject({ kind: 'list', ordered: true });
  });
});

describe('parseStoredTurns', () => {
  test('keeps answered turns that read back and drops the rest', () => {
    const raw = JSON.stringify([
      { id: 'a', question: 'When?', status: 'answered', answer },
      { id: 'b', question: 'Broken', status: 'answered', answer: { answer: 1 } },
      { id: 'c', question: 'Pending', status: 'pending' },
    ]);
    expect(parseStoredTurns(raw).map((t) => t.id)).toEqual(['a']);
    expect(parseStoredTurns('not json')).toEqual([]);
    expect(parseStoredTurns(null)).toEqual([]);
    expect(parseStoredTurns('{"a":1}')).toEqual([]);
  });
});

describe('brief helpers', () => {
  test('markdown notes list the open items then each meeting', () => {
    const md = briefToMarkdown(brief, (iso) => iso.slice(0, 10));
    expect(md).toBe(
      '# Brief: Standup\n\n## Open action items\n\n- [ ] Send the plan (Ana, due Friday) — Standup, 2026-12-13\n\n' +
        '## Standup, 2026-12-13\n\nSecond week.\n\nDecisions:\n- Ship on Friday\n\n## Standup, 2026-12-06\n'
    );
  });

  test('the ask link carries the meeting ids and a label', () => {
    const url = new URL(askHrefForBrief(brief), 'http://app');
    expect(url.pathname).toBe('/ask');
    expect(url.searchParams.get('meetings')).toBe('w2,w1');
    expect(url.searchParams.get('label')).toBe('Meetings before "Standup"');
  });

  test('relations read as plain words', () => {
    expect(describeRelation({ kind: 'same_series' })).toBe('Same recurring meeting');
    expect(describeRelation({ kind: 'shared_people', count: 1 })).toBe('Same person');
    expect(describeRelation({ kind: 'shared_people', count: 3 })).toBe('3 of the same people');
  });
});

describe('formatting', () => {
  test('clock shows hours only when needed', () => {
    expect(formatClock(754)).toBe('12:34');
    expect(formatClock(3725)).toBe('1:02:05');
    expect(formatClock(-3)).toBe('0:00');
  });

  test('scope presets count back from now', () => {
    const now = new Date('2026-12-24T12:00:00Z');
    expect(scopeForPreset('all', now)).toEqual({});
    expect(scopeForPreset('7d', now)).toEqual({ from: '2026-12-17T12:00:00.000Z' });
  });
});
