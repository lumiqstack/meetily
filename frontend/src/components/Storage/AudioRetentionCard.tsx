"use client";

import { useState } from 'react';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { Switch } from '@/components/ui/switch';
import { AudioRetentionDialog } from './AudioRetentionDialog';
import { useAudioRetention } from '@/hooks/useAudioRetention';
import { KEEP_MONTHS_CHOICES, monthsText, retentionStatusText } from '@/lib/audio-retention';
import { purgeResultText } from '@/lib/recordings';

const message = (error: unknown) => (error instanceof Error ? error.message : String(error));

/** The automatic clean-up setting on the Storage tab. */
export function AudioRetentionCard() {
  const { state, change, apply } = useAudioRetention({ followMeetings: true });
  const [reviewing, setReviewing] = useState(false);
  const [saving, setSaving] = useState(false);

  if (!state) return null;
  const { prefs, preview } = state;
  const choices = KEEP_MONTHS_CHOICES.includes(prefs.keep_months as (typeof KEEP_MONTHS_CHOICES)[number])
    ? KEEP_MONTHS_CHOICES
    : [...KEEP_MONTHS_CHOICES, prefs.keep_months].sort((a, b) => a - b);

  const save = async (enabled: boolean, keepMonths: number) => {
    setSaving(true);
    try {
      await change(enabled, keepMonths);
    } catch (error) {
      toast.error('The setting was not saved', { description: message(error) });
    } finally {
      setSaving(false);
    }
  };

  const remove = async () => {
    try {
      const report = await apply();
      const { title, description } = purgeResultText(report);
      if (report.failed.length > 0) toast.warning(title, { description });
      else toast.success(title, { description });
    } catch (error) {
      toast.error('Old audio was not removed', { description: message(error) });
    } finally {
      setReviewing(false);
    }
  };

  return (
    <div className="p-4 border rounded-lg space-y-3" data-audio-retention>
      <div className="flex items-center justify-between gap-4">
        <div className="flex-1">
          <div className="font-medium">Remove old audio automatically</div>
          <div className="text-sm text-gray-600">
            Removes the audio of older meetings when the app starts and every few hours. Transcripts
            and summaries are always kept.
          </div>
        </div>
        <Switch
          aria-label="Remove old audio automatically"
          checked={prefs.enabled}
          disabled={saving}
          onCheckedChange={(enabled) => void save(enabled, prefs.keep_months)}
        />
      </div>

      <label className="flex items-center gap-2 text-sm text-gray-700">
        Keep audio for
        <select
          className="border rounded-md px-2 py-1 text-sm bg-white disabled:opacity-50"
          aria-label="Keep audio for"
          value={prefs.keep_months}
          disabled={saving || !prefs.enabled}
          onChange={(e) => void save(prefs.enabled, Number(e.target.value))}
        >
          {choices.map((months) => (
            <option key={months} value={months}>{monthsText(months)}</option>
          ))}
        </select>
      </label>

      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-sm text-gray-600" data-retention-status>{retentionStatusText(state)}</p>
        {prefs.enabled && preview.meetings > 0 && (
          <Button variant="outline" size="sm" onClick={() => setReviewing(true)}>
            Review and remove
          </Button>
        )}
      </div>

      <AudioRetentionDialog
        open={reviewing}
        state={state}
        onLater={() => setReviewing(false)}
        onRemove={remove}
        onTurnOff={async () => {
          await save(false, prefs.keep_months);
          setReviewing(false);
        }}
      />
    </div>
  );
}
