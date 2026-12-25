'use client';

import { useEffect, useState } from 'react';
import { useRouter } from 'next/navigation';
import { format, parseISO } from 'date-fns';
import { toast } from 'sonner';
import { CheckSquare, ChevronDown, ChevronRight, Copy, Loader2, MessageSquareText, Square } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import {
  askHrefForBrief,
  briefToMarkdown,
  describeRelation,
  getMeetingBrief,
  setActionItemDone,
  type BriefItem,
  type BriefMeeting,
  type MeetingBrief,
} from '@/lib/meeting-memory';
import { cn } from '@/lib/utils';
import type { CalendarEvent } from '@/types/calendar';

type Load =
  | { kind: 'loading' }
  | { kind: 'failed'; error: string }
  | { kind: 'ready'; brief: MeetingBrief };

const shortDate = (iso: string) => format(parseISO(iso), 'EEE d MMM');

function ItemRow({ item, onToggle, onOpenMeeting }: {
  item: BriefItem;
  onToggle: () => void;
  onOpenMeeting: () => void;
}) {
  const Box = item.done ? CheckSquare : Square;
  return (
    <li className="flex items-start gap-2 py-1.5">
      <button
        type="button"
        onClick={onToggle}
        className="mt-0.5 flex-shrink-0 text-gray-500 hover:text-gray-900"
        title={item.done ? 'Mark as open' : 'Mark as done'}
        aria-pressed={item.done}
      >
        <Box className={cn('w-4 h-4', item.done && 'text-emerald-600')} />
      </button>
      <div className="min-w-0 flex-1">
        <p className={cn('text-sm text-gray-800', item.done && 'line-through text-gray-400')}>{item.text}</p>
        <p className="text-xs text-gray-500">
          {item.owner && <span className="mr-2 font-medium text-gray-700">{item.owner}</span>}
          {item.due && <span className="mr-2">due {item.due}</span>}
          <button type="button" className="hover:underline" onClick={onOpenMeeting}>
            {item.meeting_title}, {shortDate(item.meeting_date)}
          </button>
        </p>
      </div>
    </li>
  );
}

function RelatedMeeting({ meeting, open, onToggle, onOpen }: {
  meeting: BriefMeeting;
  open: boolean;
  onToggle: () => void;
  onOpen: () => void;
}) {
  const Chevron = open ? ChevronDown : ChevronRight;
  return (
    <div className="rounded-lg border border-gray-200">
      <button type="button" onClick={onToggle} className="w-full flex items-center gap-2 px-3 py-2 text-left">
        <Chevron className="w-4 h-4 flex-shrink-0 text-gray-400" />
        <span className="min-w-0 flex-1">
          <span className="block text-sm font-medium text-gray-900 truncate">{meeting.title}</span>
          <span className="block text-xs text-gray-500">
            {shortDate(meeting.date)} · {describeRelation(meeting.relation)}
          </span>
        </span>
      </button>
      {open && (
        <div className="px-3 pb-3 pl-9 space-y-2">
          {meeting.overview ? (
            <p className="text-sm text-gray-700 whitespace-pre-line">{meeting.overview}</p>
          ) : (
            <p className="text-sm text-gray-400">{meeting.has_summary ? 'The summary has no overview.' : 'No summary yet.'}</p>
          )}
          {meeting.decisions.length > 0 && (
            <div>
              <p className="text-xs font-medium text-gray-500 uppercase tracking-wide">Decisions</p>
              <ul className="list-disc pl-5 text-sm text-gray-700 space-y-0.5">
                {meeting.decisions.map((decision) => <li key={decision}>{decision}</li>)}
              </ul>
            </div>
          )}
          <button type="button" onClick={onOpen} className="text-xs text-blue-600 hover:underline">
            Open meeting
          </button>
        </div>
      )}
    </div>
  );
}

/** Moves an item between the open and done lists after the user ticks it. */
function withItemDone(brief: MeetingBrief, item: BriefItem, done: boolean): MeetingBrief {
  const same = (other: BriefItem) => other.meeting_id === item.meeting_id && other.key === item.key;
  const updated = { ...item, done };
  const open = brief.open_items.filter((other) => !same(other));
  const closed = brief.done_items.filter((other) => !same(other));
  return done
    ? { ...brief, open_items: open, done_items: [updated, ...closed] }
    : { ...brief, open_items: [...open, updated], done_items: closed };
}

/**
 * What earlier related meetings decided and left open, for an upcoming
 * calendar meeting. Read from stored summaries; no model is called.
 */
export function MeetingBriefDialog({ event, onClose }: { event: CalendarEvent | null; onClose: () => void }) {
  const router = useRouter();
  const [load, setLoad] = useState<Load>({ kind: 'loading' });
  const [expanded, setExpanded] = useState<string | null>(null);
  const [showDone, setShowDone] = useState(false);

  useEffect(() => {
    if (!event) return;
    let cancelled = false;
    setLoad({ kind: 'loading' });
    setShowDone(false);
    getMeetingBrief(event)
      .then((brief) => {
        if (cancelled) return;
        setLoad({ kind: 'ready', brief });
        setExpanded(brief.related[0]?.id ?? null);
      })
      .catch((error: unknown) => {
        if (!cancelled) setLoad({ kind: 'failed', error: error instanceof Error ? error.message : String(error) });
      });
    return () => {
      cancelled = true;
    };
  }, [event]);

  const openMeeting = (id: string) => {
    onClose();
    router.push(`/meeting-details?id=${encodeURIComponent(id)}`);
  };

  const toggle = async (brief: MeetingBrief, item: BriefItem) => {
    const done = !item.done;
    setLoad({ kind: 'ready', brief: withItemDone(brief, item, done) });
    try {
      await setActionItemDone({ meetingId: item.meeting_id, itemKey: item.key, done });
    } catch (error) {
      setLoad({ kind: 'ready', brief });
      toast.error('Could not save the action item', {
        description: error instanceof Error ? error.message : String(error),
      });
    }
  };

  const copy = async (brief: MeetingBrief) => {
    try {
      await navigator.clipboard.writeText(briefToMarkdown(brief, shortDate));
      toast.success('Brief copied as notes');
    } catch (error) {
      toast.error('Could not copy the brief', { description: error instanceof Error ? error.message : String(error) });
    }
  };

  const brief = load.kind === 'ready' ? load.brief : null;

  return (
    <Dialog open={event !== null} onOpenChange={(open) => { if (!open) onClose(); }}>
      <DialogContent className="max-w-2xl max-h-[85vh] flex flex-col">
        <DialogHeader>
          <DialogTitle>Brief: {event?.title}</DialogTitle>
          <DialogDescription>
            {event && `${format(parseISO(event.start), 'EEEE d MMMM, HH:mm')}`}
            {event && event.attendees.length > 0 && ` · ${event.attendees.length} attendees`}
          </DialogDescription>
        </DialogHeader>

        <div className="flex-1 min-h-0 overflow-y-auto space-y-5 pr-1">
          {load.kind === 'loading' && (
            <p className="flex items-center gap-2 text-sm text-gray-500">
              <Loader2 className="w-4 h-4 animate-spin" />
              Reading earlier meetings…
            </p>
          )}
          {load.kind === 'failed' && <p className="text-sm text-red-600">{load.error}</p>}
          {brief && brief.related.length === 0 && (
            <p className="text-sm text-gray-500">
              No earlier meeting matches this one yet. A brief shows meetings of the same recurring series, with the
              same subject, or with the same people.
            </p>
          )}
          {brief && brief.related.length > 0 && (
            <>
              <section>
                <h3 className="text-xs font-medium text-gray-500 uppercase tracking-wide mb-1">
                  Open action items ({brief.open_items.length})
                </h3>
                {brief.open_items.length === 0 ? (
                  <p className="text-sm text-gray-400">Nothing open from these meetings.</p>
                ) : (
                  <ul className="divide-y divide-gray-100">
                    {brief.open_items.map((item) => (
                      <ItemRow
                        key={`${item.meeting_id}:${item.key}`}
                        item={item}
                        onToggle={() => void toggle(brief, item)}
                        onOpenMeeting={() => openMeeting(item.meeting_id)}
                      />
                    ))}
                  </ul>
                )}
                {brief.done_items.length > 0 && (
                  <div className="mt-1">
                    <button type="button" className="text-xs text-gray-500 hover:text-gray-800" onClick={() => setShowDone((v) => !v)}>
                      {showDone ? 'Hide' : 'Show'} {brief.done_items.length} done
                    </button>
                    {showDone && (
                      <ul className="divide-y divide-gray-100">
                        {brief.done_items.map((item) => (
                          <ItemRow
                            key={`${item.meeting_id}:${item.key}`}
                            item={item}
                            onToggle={() => void toggle(brief, item)}
                            onOpenMeeting={() => openMeeting(item.meeting_id)}
                          />
                        ))}
                      </ul>
                    )}
                  </div>
                )}
              </section>

              <section className="space-y-2">
                <h3 className="text-xs font-medium text-gray-500 uppercase tracking-wide">Earlier meetings</h3>
                {brief.related.map((meeting) => (
                  <RelatedMeeting
                    key={meeting.id}
                    meeting={meeting}
                    open={expanded === meeting.id}
                    onToggle={() => setExpanded(expanded === meeting.id ? null : meeting.id)}
                    onOpen={() => openMeeting(meeting.id)}
                  />
                ))}
              </section>
            </>
          )}
        </div>

        <DialogFooter className="gap-2 sm:gap-2">
          {brief && brief.related.length > 0 && (
            <>
              <Button variant="outline" onClick={() => void copy(brief)}>
                <Copy />
                Copy as notes
              </Button>
              <Button
                variant="outline"
                onClick={() => {
                  onClose();
                  router.push(askHrefForBrief(brief));
                }}
              >
                <MessageSquareText />
                Ask about these meetings
              </Button>
            </>
          )}
          <Button onClick={onClose}>Close</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
