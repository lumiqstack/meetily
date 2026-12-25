'use client';

import React, { useEffect, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { useConfig } from '@/contexts/ConfigContext';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import Analytics from '@/lib/analytics';
import { armJoinAndRecord, stashCalendarEventForAutoStart } from '@/lib/calendar-handoff';
import { getMeetingBrief, type MeetingBrief } from '@/lib/meeting-memory';
import { useMeetingBrief } from '@/contexts/MeetingBriefProvider';
import type { CalendarEvent } from '@/types/calendar';

export type { CalendarEvent } from '@/types/calendar';

interface CalendarMeetingUpcomingPayload {
  type: string;
  event: CalendarEvent;
  lead_minutes: number;
  starts_in_seconds: number;
}

const UPCOMING_EVENT = 'calendar-meeting-upcoming';

const isTauriRuntime = () => (
  typeof window !== 'undefined' &&
  '__TAURI_INTERNALS__' in window
);

function describeStart(startsInSeconds: number): string {
  if (startsInSeconds <= 30) return 'starts now';
  const minutes = Math.ceil(startsInSeconds / 60);
  return `starts in ${minutes} ${minutes === 1 ? 'minute' : 'minutes'}`;
}

/** The brief for the nudge's event; a failure only hides the link. */
async function briefFor(event: CalendarEvent): Promise<MeetingBrief | null> {
  try {
    return await getMeetingBrief(event);
  } catch (error) {
    console.warn('[CalendarNudge] Brief unavailable:', error);
    return null;
  }
}

function briefLabel(brief: MeetingBrief): string {
  const open = brief.open_items.length;
  if (open === 0) return 'View the brief from earlier meetings';
  return `View the brief: ${open} open ${open === 1 ? 'item' : 'items'} from earlier meetings`;
}

/**
 * Shows the in-app nudge for an upcoming Teams meeting from the Outlook
 * calendar. The system notification is raised by the Rust core; this toast
 * is the one with buttons. "Record now" reuses the sidebar's auto-start path
 * and hands over the meeting title.
 */
export function CalendarNudgeProvider({ children }: { children: React.ReactNode }) {
  const recordingState = useRecordingState();
  const { calendarSettings, meetingDetectionSettings } = useConfig();
  const { openBrief } = useMeetingBrief();
  const openBriefRef = useRef(openBrief);
  openBriefRef.current = openBrief;

  const recordingStateRef = useRef(recordingState);
  const settingsRef = useRef(calendarSettings);
  const detectionRef = useRef(meetingDetectionSettings);

  useEffect(() => {
    detectionRef.current = meetingDetectionSettings;
  }, [meetingDetectionSettings]);

  useEffect(() => {
    recordingStateRef.current = recordingState;
  }, [recordingState]);

  useEffect(() => {
    settingsRef.current = calendarSettings;
  }, [calendarSettings]);

  useEffect(() => {
    if (!isTauriRuntime()) return;

    let unlisten: (() => void) | null = null;
    let cleanedUp = false;

    listen<CalendarMeetingUpcomingPayload>(UPCOMING_EVENT, (event) => {
      void briefFor(event.payload.event).then((brief) => showNudge(event.payload, brief));
    }).then((fn) => {
      if (cleanedUp) {
        fn();
      } else {
        unlisten = fn;
      }
    }).catch((error) => {
      console.error('[CalendarNudge] Failed to listen for nudges:', error);
    });

    return () => {
      cleanedUp = true;
      unlisten?.();
    };
  }, []);

  const showNudge = (payload: CalendarMeetingUpcomingPayload, brief: MeetingBrief | null) => {
    // The backend only emits while enabled, but settings can change between
    // the emit and the render.
    if (settingsRef.current && !settingsRef.current.calendar_enabled) return;
    const current = recordingStateRef.current;
    if (current.isRecording || current.isStopping) return;

    const { event, starts_in_seconds } = payload;
    // "Join and record" needs the Teams call detector to fire the start, so
    // it is only offered when detection is on and the event has a link.
    const canJoinAndRecord = Boolean(
      event.teams_join_url &&
      detectionRef.current?.meeting_detection_enabled &&
      detectionRef.current?.teams_detection_enabled
    );

    const joinAndRecord = async () => {
      Analytics.trackButtonClick('calendar_nudge_join_and_record', 'calendar_nudge');
      try {
        await invoke('open_teams_join_url', { url: event.teams_join_url });
      } catch (error) {
        console.error('[CalendarNudge] Failed to open the Teams link:', error);
        toast.error('Could not open the Teams link', {
          description: error instanceof Error ? error.message : String(error),
        });
        return;
      }
      armJoinAndRecord(event);
      toast.success(`Recording will start when the Teams call begins`, {
        description: `Meetily is waiting for "${event.title}". The wait ends after 10 minutes.`,
        duration: 8000,
      });
    };

    let toastId: string | number;
    toastId = toast.info(`${event.title} ${describeStart(starts_in_seconds)}`, {
      description: (
        <div className="space-y-3 min-w-[280px]">
          <p className="text-sm text-gray-700">
            {event.organizer ? `Organized by ${event.organizer}. ` : ''}
            Record this Teams meeting with Meetily?
          </p>
          {brief && brief.related.length > 0 && (
            <button
              type="button"
              onClick={() => {
                Analytics.trackButtonClick('calendar_nudge_brief', 'calendar_nudge');
                openBriefRef.current(event);
              }}
              className="text-xs text-blue-600 hover:underline text-left"
            >
              {briefLabel(brief)}
            </button>
          )}
          <div className="flex flex-wrap gap-2">
            {canJoinAndRecord && (
              <button
                onClick={() => {
                  toast.dismiss(toastId);
                  void joinAndRecord();
                }}
                className="px-3 py-1.5 text-xs font-medium rounded bg-gray-900 text-white hover:bg-gray-800"
              >
                Join and record
              </button>
            )}
            <button
              onClick={() => {
                toast.dismiss(toastId);
                Analytics.trackButtonClick('calendar_nudge_record', 'calendar_nudge');
                stashCalendarEventForAutoStart(event);
                window.location.assign('/');
              }}
              className={canJoinAndRecord
                ? 'px-3 py-1.5 text-xs font-medium rounded border border-gray-300 text-gray-700 hover:bg-gray-50'
                : 'px-3 py-1.5 text-xs font-medium rounded bg-gray-900 text-white hover:bg-gray-800'}
            >
              Record now
            </button>
            <button
              onClick={() => {
                toast.dismiss(toastId);
                Analytics.trackButtonClick('calendar_nudge_dismissed', 'calendar_nudge');
              }}
              className="px-3 py-1.5 text-xs font-medium rounded border border-gray-300 text-gray-700 hover:bg-gray-50"
            >
              Dismiss
            </button>
          </div>
        </div>
      ),
      duration: Math.max(15000, (starts_in_seconds + 120) * 1000),
    });

    console.log('[CalendarNudge] Nudge displayed for', event.id);
  };

  return <>{children}</>;
}
