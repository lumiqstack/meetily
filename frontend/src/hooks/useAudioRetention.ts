import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';
import {
  AUDIO_RETENTION_EVENT,
  applyAudioRetention,
  getAudioRetention,
  setAudioRetention,
  type RetentionState,
} from '@/lib/audio-retention';

/**
 * The retention setting and what it would remove now. Always follows the
 * clean-up's own events; `followMeetings` also re-reads on every meeting change.
 */
export function useAudioRetention({ followMeetings }: { followMeetings: boolean }) {
  const [state, setState] = useState<RetentionState | null>(null);
  const latest = useRef(0);

  const refresh = useCallback(async () => {
    const request = ++latest.current;
    try {
      const next = await getAudioRetention();
      if (request === latest.current) setState(next);
    } catch (error) {
      console.error('Failed to read the audio retention setting:', error);
    }
  }, []);

  useEffect(() => {
    void refresh();
    let disposed = false;
    const unlisten: (() => void)[] = [];
    for (const name of followMeetings ? ['meetings-changed', AUDIO_RETENTION_EVENT] : [AUDIO_RETENTION_EVENT]) {
      listen(name, () => { void refresh(); })
        .then((fn) => { if (disposed) fn(); else unlisten.push(fn); })
        .catch((error) => console.error(`Failed to listen for ${name}:`, error));
    }
    return () => {
      disposed = true;
      unlisten.forEach((fn) => fn());
    };
  }, [refresh, followMeetings]);

  const change = useCallback(async (enabled: boolean, keepMonths: number) => {
    const request = ++latest.current;
    const next = await setAudioRetention(enabled, keepMonths);
    if (request === latest.current) setState(next);
  }, []);

  const apply = useCallback(async () => {
    try {
      return await applyAudioRetention();
    } finally {
      await refresh();
    }
  }, [refresh]);

  return { state, change, apply };
}
