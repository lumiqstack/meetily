import React, { useState, useEffect } from 'react';
import { Switch } from '@/components/ui/switch';
import { FolderOpen, HardDrive, Pencil } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { DeviceSelection, SelectedDevices } from '@/components/DeviceSelection';
import Analytics from '@/lib/analytics';
import { cachedDeviceLabel } from '@/lib/audioDevices';
import { toast } from 'sonner';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import { useConfig } from '@/contexts/ConfigContext';
import { hoursToMinutes, minutesToHours } from '@/lib/recording-guard';

/** Mirrors `SessionGuardPrefs` in audio/recording_preferences.rs. */
export interface SessionGuardPrefs {
  stop_on_silence: boolean;
  silence_minutes: number;
  stop_at_max_duration: boolean;
  max_duration_minutes: number;
}

export interface RecordingPreferences {
  device_selection_version: [number, number];
  save_folder: string;
  auto_save: boolean;
  file_format: string;
  preferred_mic_device: string | null;
  preferred_system_device: string | null;
  session_guard: SessionGuardPrefs;
  trim_silent_tail: boolean;
}

interface RecordingSettingsProps {
  onSave?: (preferences: RecordingPreferences) => void;
}

export function RecordingSettings({ onSave }: RecordingSettingsProps) {
  const [preferences, setPreferences] = useState<RecordingPreferences>({
    save_folder: '',
    auto_save: true,
    file_format: 'mp4',
    device_selection_version: [1, 1],
    preferred_mic_device: null,
    preferred_system_device: null,
    session_guard: {
      stop_on_silence: true,
      silence_minutes: 10,
      stop_at_max_duration: true,
      max_duration_minutes: 240,
    },
    trim_silent_tail: true,
  });
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [showRecordingNotification, setShowRecordingNotification] = useState(true);
  const { isRecording } = useRecordingState();
  const { setSelectedDevices } = useConfig();
  const [dataRoot, setDataRoot] = useState<string>('');

  // Load recording preferences on component mount
  useEffect(() => {
    const loadPreferences = async () => {
      try {
        const prefs = await invoke<RecordingPreferences>('get_recording_preferences');
        setPreferences(prefs);
      } catch (error) {
        console.error('Failed to load recording preferences:', error);
        toast.error('Could not load recording preferences', { description: String(error) });
        // If loading fails, get default folder path
        try {
          const defaultPath = await invoke<string>('get_default_recordings_folder_path');
          setPreferences(prev => ({ ...prev, save_folder: defaultPath }));
        } catch (defaultError) {
          console.error('Failed to get default folder path:', defaultError);
        }
      } finally {
        setLoading(false);
      }
    };

    loadPreferences();
  }, []);

  // Where models, the database, logs, and scratch space live
  useEffect(() => {
    invoke<string>('get_data_root')
      .then(setDataRoot)
      .catch(error => console.error('Failed to load data root:', error));
  }, []);

  const handleChangeFolder = async () => {
    try {
      const picked = await invoke<string | null>('select_recording_folder');
      if (!picked) return; // user cancelled

      const updatedPreferences = { ...preferences, save_folder: picked };
      setPreferences(updatedPreferences);
      await savePreferences(updatedPreferences);
      await Analytics.track('recordings_folder_changed', {});
    } catch (error) {
      console.error('Failed to change recordings folder:', error);
      toast.error('Could not change recordings folder', {
        description: error instanceof Error ? error.message : String(error)
      });
    }
  };

  const handleChangeDataRoot = async () => {
    try {
      const picked = await invoke<string | null>('select_data_root');
      if (!picked) return; // user cancelled

      setDataRoot(picked);
      toast.success('App data location updated', {
        description: `Restart Meetily to move your data to ${picked}.`,
        duration: 10000
      });
      await Analytics.track('data_root_changed', {});
    } catch (error) {
      console.error('Failed to change data root:', error);
      toast.error('Could not change app data location', {
        description: error instanceof Error ? error.message : String(error)
      });
    }
  };

  // Load recording notification preference
  useEffect(() => {
    const loadNotificationPref = async () => {
      try {
        const { Store } = await import('@tauri-apps/plugin-store');
        const store = await Store.load('preferences.json');
        const show = await store.get<boolean>('show_recording_notification') ?? true;
        setShowRecordingNotification(show);
      } catch (error) {
        console.error('Failed to load notification preference:', error);
      }
    };
    loadNotificationPref();
  }, []);

  const handleAutoSaveToggle = async (enabled: boolean) => {
    const newPreferences = { ...preferences, auto_save: enabled };
    setPreferences(newPreferences);
    await savePreferences(newPreferences);

    // Track auto-save setting change
    await Analytics.track('auto_save_recording_toggled', {
      enabled: enabled.toString()
    });
  };

  const handleDeviceChange = async (devices: SelectedDevices) => {
    const newPreferences: RecordingPreferences = {
      ...preferences,
      device_selection_version: [
        devices.micDevice !== preferences.preferred_mic_device ? 1 : preferences.device_selection_version[0],
        devices.systemDevice !== preferences.preferred_system_device ? 1 : preferences.device_selection_version[1],
      ],
      preferred_mic_device: devices.micDevice,
      preferred_system_device: devices.systemDevice
    };
    setPreferences(newPreferences);
    // Sync the in-memory selection ConfigContext exposes to the start path.
    // Without this, the picker only writes to disk (loaded into context once at
    // app mount), so a newly-chosen mic isn't honored until the next launch —
    // start keeps sending the stale launch-time device.
    setSelectedDevices(devices);
    await savePreferences(newPreferences);

    // Track default device preference changes
    // Note: Individual device selection analytics are tracked in DeviceSelection component
    await Analytics.track('default_devices_changed', {
      has_preferred_microphone: (!!devices.micDevice).toString(),
      has_preferred_system_audio: (!!devices.systemDevice).toString()
    });
  };

  const handleGuardChange = async (change: Partial<SessionGuardPrefs>) => {
    const newPreferences = {
      ...preferences,
      session_guard: { ...preferences.session_guard, ...change },
    };
    setPreferences(newPreferences);
    await savePreferences(newPreferences, 'Automatic stop saved');
  };

  const handleTrimToggle = async (enabled: boolean) => {
    const newPreferences = { ...preferences, trim_silent_tail: enabled };
    setPreferences(newPreferences);
    await savePreferences(newPreferences, 'Preference saved');
  };

  const handleOpenFolder = async () => {
    try {
      await invoke('open_recordings_folder');
    } catch (error) {
      console.error('Failed to open recordings folder:', error);
    }
  };

  const handleNotificationToggle = async (enabled: boolean) => {
    try {
      setShowRecordingNotification(enabled);
      const { Store } = await import('@tauri-apps/plugin-store');
      const store = await Store.load('preferences.json');
      await store.set('show_recording_notification', enabled);
      await store.save();
      toast.success('Preference saved');
      await Analytics.track('recording_notification_preference_changed', {
        enabled: enabled.toString()
      });
    } catch (error) {
      console.error('Failed to save notification preference:', error);
      toast.error('Failed to save preference');
    }
  };

  const savePreferences = async (prefs: RecordingPreferences, message?: string) => {
    setSaving(true);
    try {
      await invoke('set_recording_preferences', { preferences: prefs });
      const saved = await invoke<RecordingPreferences>('get_recording_preferences');
      setPreferences(saved);
      setSelectedDevices({ micDevice: saved.preferred_mic_device, systemDevice: saved.preferred_system_device });
      onSave?.(saved);

      if (message) {
        toast.success(message);
        return;
      }

      // Show success toast with device details
      const micDevice = prefs.preferred_mic_device ? cachedDeviceLabel(prefs.preferred_mic_device) : 'Default';
      const systemDevice = prefs.preferred_system_device ? cachedDeviceLabel(prefs.preferred_system_device) : 'Default';
      toast.success("Device preferences saved", {
        description: `Microphone: ${micDevice}, System Audio: ${systemDevice}`
      });
    } catch (error) {
      console.error('Failed to save recording preferences:', error);
      toast.error("Failed to save device preferences", {
        description: error instanceof Error ? error.message : String(error)
      });
    } finally {
      setSaving(false);
    }
  };

  if (loading) {
    return (
      <div className="animate-pulse">
        <div className="h-4 bg-gray-200 rounded w-1/4 mb-4"></div>
        <div className="h-8 bg-gray-200 rounded mb-4"></div>
      </div>
    );
  }

  return (
    <div className="space-y-6">
      <div>
        <h3 className="text-lg font-semibold mb-4">Recording Settings</h3>
        <p className="text-sm text-gray-600 mb-6">
          Configure how your audio recordings are saved during meetings.
        </p>
      </div>

      {/* Auto Save Toggle */}
      <div className="flex items-center justify-between p-4 border rounded-lg">
        <div className="flex-1">
          <div className="font-medium">Save Audio Recordings</div>
          <div className="text-sm text-gray-600">
            Automatically save audio files when recording stops
          </div>
        </div>
        <Switch
          checked={preferences.auto_save}
          onCheckedChange={handleAutoSaveToggle}
          disabled={saving}
        />
      </div>

      {/* Folder Location - Only shown when auto_save is enabled */}
      {preferences.auto_save && (
        <div className="space-y-4">
          <div className="p-4 border rounded-lg bg-gray-50">
            <div className="font-medium mb-2">Save Location</div>
            <div className="text-sm text-gray-600 mb-3 break-all">
              {preferences.save_folder || 'Default folder'}
            </div>
            <div className="flex items-center gap-2">
              <button
                onClick={handleOpenFolder}
                className="flex items-center gap-2 px-3 py-2 text-sm border border-gray-300 rounded-md hover:bg-gray-100 transition-colors"
              >
                <FolderOpen className="w-4 h-4" />
                Open Folder
              </button>
              <button
                onClick={handleChangeFolder}
                disabled={saving}
                className="flex items-center gap-2 px-3 py-2 text-sm border border-gray-300 rounded-md hover:bg-gray-100 transition-colors disabled:opacity-50"
              >
                <Pencil className="w-4 h-4" />
                Change…
              </button>
            </div>
          </div>

          <div className="p-4 border rounded-lg bg-blue-50">
            <div className="text-sm text-blue-800">
              <strong>File Format:</strong> {preferences.file_format.toUpperCase()} files
            </div>
            <div className="text-xs text-blue-600 mt-1">
              Recordings are saved with timestamp: recording_YYYYMMDD_HHMMSS.{preferences.file_format}
            </div>
          </div>
        </div>
      )}

      {/* Info when auto_save is disabled */}
      {!preferences.auto_save && (
        <div className="p-4 border rounded-lg bg-yellow-50">
          <div className="text-sm text-yellow-800">
            Audio recording is disabled. Enable "Save Audio Recordings" to automatically save your meeting audio.
          </div>
        </div>
      )}

      {/* App data location — models, database, logs, scratch space. Shown
          regardless of auto-save: the transcription models alone can be several
          gigabytes, and moving them off the system drive is the point. */}
      <div className="p-4 border rounded-lg bg-gray-50">
        <div className="flex items-center gap-2 font-medium mb-2">
          <HardDrive className="w-4 h-4" />
          App Data Location
        </div>
        <div className="text-sm text-gray-600 mb-1 break-all">
          {dataRoot || 'Loading…'}
        </div>
        <div className="text-xs text-gray-500 mb-3">
          Transcription models, the meetings database, logs, and temporary import files.
          Changing this moves your existing data on the next launch.
        </div>
        <button
          onClick={handleChangeDataRoot}
          className="flex items-center gap-2 px-3 py-2 text-sm border border-gray-300 rounded-md hover:bg-gray-100 transition-colors"
        >
          <Pencil className="w-4 h-4" />
          Change…
        </button>
      </div>

      {/* Recording Notification Toggle */}
      <div className="flex items-center justify-between p-4 border rounded-lg">
        <div className="flex-1">
          <div className="font-medium">Recording Start Notification</div>
          <div className="text-sm text-gray-600">
            Show reminder to inform participants when recording starts
          </div>
        </div>
        <Switch
          checked={showRecordingNotification}
          onCheckedChange={handleNotificationToggle}
        />
      </div>

      {/* Automatic stop */}
      <div className="p-4 border rounded-lg space-y-4">
        <div>
          <div className="font-medium">Automatic Stop</div>
          <div className="text-sm text-gray-600">
            Stop and save a recording that was left running. You get a warning about a minute before, with an option to keep recording. Changes apply from the next recording.
          </div>
        </div>

        <div className="flex items-center justify-between gap-4">
          <div className="flex items-center gap-2 text-sm">
            <span>Stop after</span>
            <input
              key={`silence-${preferences.session_guard.silence_minutes}`}
              type="number"
              min={1}
              max={120}
              defaultValue={preferences.session_guard.silence_minutes}
              disabled={saving || !preferences.session_guard.stop_on_silence}
              onBlur={e => {
                const minutes = Math.round(Number(e.currentTarget.value));
                if (Number.isFinite(minutes) && minutes !== preferences.session_guard.silence_minutes) {
                  void handleGuardChange({ silence_minutes: minutes });
                }
              }}
              onKeyDown={e => { if (e.key === 'Enter') e.currentTarget.blur(); }}
              aria-label="Minutes of silence before the recording stops"
              className="w-16 px-2 py-1 border border-gray-300 rounded-md disabled:opacity-50"
            />
            <span>minutes without sound</span>
          </div>
          <Switch
            checked={preferences.session_guard.stop_on_silence}
            onCheckedChange={enabled => handleGuardChange({ stop_on_silence: enabled })}
            disabled={saving}
          />
        </div>

        <div className="flex items-center justify-between gap-4">
          <div className="flex items-center gap-2 text-sm">
            <span>Stop after</span>
            <input
              key={`max-${preferences.session_guard.max_duration_minutes}`}
              type="number"
              min={0.5}
              max={12}
              step={0.5}
              defaultValue={minutesToHours(preferences.session_guard.max_duration_minutes)}
              disabled={saving || !preferences.session_guard.stop_at_max_duration}
              onBlur={e => {
                const minutes = hoursToMinutes(Number(e.currentTarget.value));
                if (Number.isFinite(minutes) && minutes !== preferences.session_guard.max_duration_minutes) {
                  void handleGuardChange({ max_duration_minutes: minutes });
                }
              }}
              onKeyDown={e => { if (e.key === 'Enter') e.currentTarget.blur(); }}
              aria-label="Maximum recording length in hours"
              className="w-16 px-2 py-1 border border-gray-300 rounded-md disabled:opacity-50"
            />
            <span>hours in total</span>
          </div>
          <Switch
            checked={preferences.session_guard.stop_at_max_duration}
            onCheckedChange={enabled => handleGuardChange({ stop_at_max_duration: enabled })}
            disabled={saving}
          />
        </div>
      </div>

      {/* Trailing-silence trim */}
      <div className="flex items-center justify-between p-4 border rounded-lg">
        <div className="flex-1">
          <div className="font-medium">Trim Silence at the End</div>
          <div className="text-sm text-gray-600">
            When a recording is saved, cut the silent stretch at its end so transcription has less to process
          </div>
        </div>
        <Switch
          checked={preferences.trim_silent_tail}
          onCheckedChange={handleTrimToggle}
          disabled={saving}
        />
      </div>

      {/* Device Preferences */}
      <div className="space-y-4">
        <div className="border-t pt-6">
          <h4 className="text-base font-medium text-gray-900 mb-4">Default Audio Devices</h4>
          <p className="text-sm text-gray-600 mb-4">
            Set your preferred microphone and system audio devices for recording. These will be automatically selected when starting new recordings.
          </p>

          {isRecording && (
            <p
              role="status"
              aria-live="polite"
              className="text-sm text-amber-700 bg-amber-50 border border-amber-200 rounded-md p-2 mb-4"
            >
              Device selection is locked while a recording is in progress. Connecting a new device mid-recording will not switch to it. Stop the current meeting to change devices.
            </p>
          )}

          <div className="border rounded-lg p-4 bg-gray-50">
            <DeviceSelection
              selectedDevices={{
                micDevice: preferences.preferred_mic_device,
                systemDevice: preferences.preferred_system_device
              }}
              onDeviceChange={handleDeviceChange}
              disabled={saving || isRecording}
            />
          </div>
        </div>
      </div>
    </div>
  );
}