import { invoke } from '@tauri-apps/api/core';
import { z } from 'zod';
import type { CalendarEvent } from '@/types/calendar';

// Mirrors memory::ask::AskSource / AskAnswer in the Rust core.
const AskSourceSchema = z.object({
  index: z.number().int().positive(),
  meeting_id: z.string(),
  title: z.string(),
  date: z.string(),
  kind: z.enum(['summary', 'transcript']),
  excerpt: z.string(),
  at_seconds: z.number().nullable(),
});

const AskAnswerSchema = z.object({
  answer: z.string(),
  sources: z.array(AskSourceSchema),
  cited: z.array(z.number().int()),
  model: z.string(),
  meetings_in_scope: z.number().int(),
});

export type AskSource = z.infer<typeof AskSourceSchema>;
export type AskAnswer = z.infer<typeof AskAnswerSchema>;

// Mirrors memory::related::Relation, memory::brief::{BriefMeeting, BriefItem, MeetingBrief}.
const RelationSchema = z.discriminatedUnion('kind', [
  z.object({ kind: z.literal('same_series') }),
  z.object({ kind: z.literal('same_title') }),
  z.object({ kind: z.literal('shared_people'), count: z.number().int() }),
]);

const BriefMeetingSchema = z.object({
  id: z.string(),
  title: z.string(),
  date: z.string(),
  relation: RelationSchema,
  overview: z.string().nullable(),
  decisions: z.array(z.string()),
  has_summary: z.boolean(),
});

const BriefItemSchema = z.object({
  meeting_id: z.string(),
  meeting_title: z.string(),
  meeting_date: z.string(),
  key: z.string(),
  text: z.string(),
  owner: z.string().nullable(),
  due: z.string().nullable(),
  done: z.boolean(),
});

const MeetingBriefSchema = z.object({
  title: z.string(),
  start: z.string(),
  related: z.array(BriefMeetingSchema),
  open_items: z.array(BriefItemSchema),
  done_items: z.array(BriefItemSchema),
});

export type Relation = z.infer<typeof RelationSchema>;
export type BriefMeeting = z.infer<typeof BriefMeetingSchema>;
export type BriefItem = z.infer<typeof BriefItemSchema>;
export type MeetingBrief = z.infer<typeof MeetingBriefSchema>;

const StoredTurnSchema = z.object({
  id: z.string(),
  question: z.string(),
  status: z.literal('answered'),
  answer: AskAnswerSchema,
});

export type StoredTurn = z.infer<typeof StoredTurnSchema>;

/** Answered turns saved by an earlier visit; anything unreadable is dropped. */
export function parseStoredTurns(raw: string | null): StoredTurn[] {
  if (!raw) return [];
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return [];
  }
  if (!Array.isArray(value)) return [];
  return value.flatMap((entry: unknown) => {
    const parsed = StoredTurnSchema.safeParse(entry);
    return parsed.success ? [parsed.data] : [];
  });
}

export interface AskTurn {
  question: string;
  answer: string;
}

/** Which meetings a question covers; absent fields mean no limit. */
export interface AskScope {
  from?: string;
  to?: string;
  meeting_ids?: string[];
}

export async function askMeetings(args: {
  askId: string;
  question: string;
  history: AskTurn[];
  scope: AskScope;
}): Promise<AskAnswer> {
  const raw: unknown = await invoke('ask_meetings', {
    askId: args.askId,
    question: args.question,
    history: args.history,
    scope: args.scope,
  });
  return AskAnswerSchema.parse(raw);
}

export async function cancelAskMeetings(askId: string): Promise<void> {
  await invoke('cancel_ask_meetings', { askId });
}

export async function getMeetingBrief(event: CalendarEvent): Promise<MeetingBrief> {
  const raw: unknown = await invoke('get_meeting_brief', { event });
  return MeetingBriefSchema.parse(raw);
}

export async function setActionItemDone(args: { meetingId: string; itemKey: string; done: boolean }): Promise<void> {
  await invoke('set_action_item_done', { meetingId: args.meetingId, itemKey: args.itemKey, done: args.done });
}

export function describeRelation(relation: Relation): string {
  switch (relation.kind) {
    case 'same_series':
      return 'Same recurring meeting';
    case 'same_title':
      return 'Same subject';
    case 'shared_people':
      return relation.count === 1 ? 'Same person' : `${relation.count} of the same people`;
    default: {
      const _exhaustive: never = relation;
      return _exhaustive;
    }
  }
}

/** `m:ss`, or `h:mm:ss` from an hour. */
export function formatClock(seconds: number): string {
  const total = Math.max(0, Math.round(seconds));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const pad = (n: number) => String(n).padStart(2, '0');
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

/** A piece of an answer line: text, bold text, or a citation of sources. */
export type AnswerInline =
  | { kind: 'text'; text: string }
  | { kind: 'bold'; text: string }
  | { kind: 'cite'; sources: number[] };

export type AnswerBlock =
  | { kind: 'paragraph'; inlines: AnswerInline[] }
  | { kind: 'list'; ordered: boolean; items: AnswerInline[][] };

const INLINE = /\*\*([^*]+)\*\*|\[(\d+(?:\s*,\s*\d+)*)\]/g;

/** Splits a line on `**bold**` and `[1, 2]` citations of existing sources. */
export function parseInlines(line: string, sourceCount: number): AnswerInline[] {
  const out: AnswerInline[] = [];
  let last = 0;
  for (const match of line.matchAll(INLINE)) {
    const at = match.index ?? 0;
    if (at > last) out.push({ kind: 'text', text: line.slice(last, at) });
    if (match[1] !== undefined) {
      out.push({ kind: 'bold', text: match[1] });
    } else {
      const sources = (match[2] ?? '')
        .split(',')
        .map((n) => Number.parseInt(n.trim(), 10))
        .filter((n) => n >= 1 && n <= sourceCount);
      out.push(sources.length > 0 ? { kind: 'cite', sources } : { kind: 'text', text: match[0] });
    }
    last = at + match[0].length;
  }
  if (last < line.length) out.push({ kind: 'text', text: line.slice(last) });
  return out;
}

const BULLET = /^\s*[-*+]\s+(.*)$/;
const NUMBERED = /^\s*\d+[.)]\s+(.*)$/;

/**
 * The small part of Markdown an answer uses: paragraphs, bullet and
 * numbered lists, bold, and citations. Anything else stays as text.
 */
export function parseAnswer(markdown: string, sourceCount: number): AnswerBlock[] {
  const blocks: AnswerBlock[] = [];
  let paragraph: string[] = [];

  const flushParagraph = () => {
    if (paragraph.length > 0) {
      blocks.push({ kind: 'paragraph', inlines: parseInlines(paragraph.join(' '), sourceCount) });
      paragraph = [];
    }
  };

  for (const rawLine of markdown.split('\n')) {
    const line = rawLine.replace(/^#{1,6}\s+/, '');
    const bullet = BULLET.exec(line);
    const numbered = bullet ? null : NUMBERED.exec(line);
    const item = bullet ?? numbered;
    if (item) {
      flushParagraph();
      const ordered = numbered !== null;
      const previous = blocks[blocks.length - 1];
      const inlines = parseInlines(item[1] ?? '', sourceCount);
      if (previous?.kind === 'list' && previous.ordered === ordered) {
        previous.items.push(inlines);
      } else {
        blocks.push({ kind: 'list', ordered, items: [inlines] });
      }
    } else if (line.trim() === '') {
      flushParagraph();
    } else {
      paragraph.push(line.trim());
    }
  }
  flushParagraph();
  return blocks;
}

/** Scope presets offered on the Ask page. */
export const SCOPE_PRESETS = [
  { id: 'all', label: 'All time', days: null },
  { id: '7d', label: 'Last 7 days', days: 7 },
  { id: '30d', label: 'Last 30 days', days: 30 },
  { id: '90d', label: 'Last 90 days', days: 90 },
] as const;

export type ScopePresetId = (typeof SCOPE_PRESETS)[number]['id'];

export function scopeForPreset(id: ScopePresetId, now: Date): AskScope {
  const preset = SCOPE_PRESETS.find((p) => p.id === id);
  if (!preset || preset.days === null) return {};
  return { from: new Date(now.getTime() - preset.days * 24 * 60 * 60 * 1000).toISOString() };
}

/** The brief as Markdown notes, for pasting into the meeting's own notes. */
export function briefToMarkdown(brief: MeetingBrief, formatDate: (iso: string) => string): string {
  const lines: string[] = [`# Brief: ${brief.title}`, ''];
  if (brief.open_items.length > 0) {
    lines.push('## Open action items', '');
    for (const item of brief.open_items) {
      const extra = [item.owner, item.due ? `due ${item.due}` : null].filter(Boolean).join(', ');
      lines.push(`- [ ] ${item.text}${extra ? ` (${extra})` : ''} — ${item.meeting_title}, ${formatDate(item.meeting_date)}`);
    }
    lines.push('');
  }
  for (const meeting of brief.related) {
    lines.push(`## ${meeting.title}, ${formatDate(meeting.date)}`, '');
    if (meeting.overview) lines.push(meeting.overview, '');
    if (meeting.decisions.length > 0) {
      lines.push('Decisions:', ...meeting.decisions.map((d) => `- ${d}`), '');
    }
  }
  return lines.join('\n').trimEnd() + '\n';
}

/** The Ask page, limited to the brief's meetings. */
export function askHrefForBrief(brief: MeetingBrief): string {
  const params = new URLSearchParams({
    meetings: brief.related.map((m) => m.id).join(','),
    label: `Meetings before "${brief.title}"`,
  });
  return `/ask?${params.toString()}`;
}
