"use client";

import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { AudioRetentionDialog } from './AudioRetentionDialog';
import { useAudioRetention } from '@/hooks/useAudioRetention';
import {
  AUDIO_RETENTION_EVENT,
  needsApproval,
  parseRetentionEvent,
  retentionPurgedText,
} from '@/lib/audio-retention';
import { purgeResultText } from '@/lib/recordings';

const message = (error: unknown) => (error instanceof Error ? error.message : String(error));

/**
 * App-wide: asks once before the automatic clean-up removes anything, and
 * says so whenever a later clean-up removed audio.
 */
export function AudioRetentionPrompt() {
  const { state, change, apply } = useAudioRetention({ followMeetings: false });
  const [dismissed, setDismissed] = useState(false);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    listen(AUDIO_RETENTION_EVENT, (event) => {
      const parsed = parseRetentionEvent(event.payload);
      if (parsed?.kind === 'purged') {
        toast.info('Old audio removed', {
          description: `${retentionPurgedText(parsed)} Transcripts and summaries are kept.`,
        });
      }
    })
      .then((fn) => { if (disposed) fn(); else unlisten = fn; })
      .catch((error) => console.error('Failed to listen for audio-retention:', error));
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  if (!state || dismissed || !needsApproval(state)) return null;

  return (
    <AudioRetentionDialog
      open
      state={state}
      onLater={() => setDismissed(true)}
      onRemove={async () => {
        try {
          const report = await apply();
          const { title, description } = purgeResultText(report);
          if (report.failed.length > 0) toast.warning(title, { description });
          else toast.success(title, { description });
        } catch (error) {
          toast.error('Old audio was not removed', { description: message(error) });
        } finally {
          setDismissed(true);
        }
      }}
      onTurnOff={async () => {
        try {
          await change(false, state.prefs.keep_months);
          toast.info('Automatic clean-up is off', { description: 'You can turn it on in Settings, Storage.' });
        } catch (error) {
          toast.error('The setting was not saved', { description: message(error) });
        }
      }}
    />
  );
}
