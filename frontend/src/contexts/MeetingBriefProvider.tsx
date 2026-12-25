'use client';

import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from 'react';
import { MeetingBriefDialog } from '@/components/MeetingMemory/MeetingBriefDialog';
import type { CalendarEvent } from '@/types/calendar';

interface MeetingBriefContextValue {
  openBrief: (event: CalendarEvent) => void;
}

const MeetingBriefContext = createContext<MeetingBriefContextValue | null>(null);

/** One brief dialog for the app, opened from the dashboard or the nudge. */
export function MeetingBriefProvider({ children }: { children: ReactNode }) {
  const [event, setEvent] = useState<CalendarEvent | null>(null);
  const openBrief = useCallback((next: CalendarEvent) => setEvent(next), []);
  const close = useCallback(() => setEvent(null), []);
  const value = useMemo(() => ({ openBrief }), [openBrief]);
  return (
    <MeetingBriefContext.Provider value={value}>
      {children}
      <MeetingBriefDialog event={event} onClose={close} />
    </MeetingBriefContext.Provider>
  );
}

export function useMeetingBrief(): MeetingBriefContextValue {
  const value = useContext(MeetingBriefContext);
  if (!value) throw new Error('useMeetingBrief must be used inside MeetingBriefProvider');
  return value;
}
