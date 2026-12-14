"use client";

import { useState } from 'react';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { monthsText, retentionConfirmText, type RetentionState } from '@/lib/audio-retention';

interface AudioRetentionDialogProps {
  open: boolean;
  state: RetentionState;
  onLater: () => void;
  onRemove: () => Promise<void>;
  onTurnOff: () => Promise<void>;
}

/** The one approval before the automatic clean-up removes anything under the current setting. */
export function AudioRetentionDialog({ open, state, onLater, onRemove, onTurnOff }: AudioRetentionDialogProps) {
  const [busy, setBusy] = useState(false);

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    try {
      await action();
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(next) => { if (!next && !busy) onLater(); }}>
      <DialogContent className="max-w-md">
        <DialogHeader>
          <DialogTitle>Remove old audio?</DialogTitle>
          <DialogDescription>{retentionConfirmText(state)}</DialogDescription>
        </DialogHeader>
        <p className="text-sm text-gray-600">
          To save disk space, Meetily keeps meeting audio for {monthsText(state.prefs.keep_months)} and
          then removes it. Transcripts and summaries are kept. The audio cannot be recovered, and a
          meeting without audio can no longer be enhanced.
        </p>
        <p className="text-sm text-gray-600">
          Audio is never removed from a meeting that is being recorded, is not transcribed yet, or is
          marked Keep audio. After you approve, older audio is removed automatically. You can change
          this in Settings, Storage.
        </p>
        <DialogFooter>
          <Button variant="ghost" onClick={() => void run(onTurnOff)} disabled={busy}>
            Turn off
          </Button>
          <Button variant="outline" onClick={onLater} disabled={busy}>
            Not now
          </Button>
          <Button variant="destructive" onClick={() => void run(onRemove)} disabled={busy}>
            {busy ? 'Removing...' : 'Remove old audio'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
