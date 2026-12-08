//! Last-sound tracking on the mixed recording stream.
//!
//! The recording guard reads it to stop a forgotten recording, and the saver
//! reads it to cut the silent tail of audio.mp4. Both use the same clock: the
//! number of mixed samples the pipeline has offered to the encoder.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

/// A mixed window whose RMS is at or above this level counts as sound.
///
/// Measured on the mixed window, after the mic's high-pass and loudness
/// normalizer (up to +12 dB of gain), so a quiet room sits near -50..-60 dBFS
/// while speech sits around -23 dBFS. It errs low on purpose: a false "sound"
/// only keeps a recording running longer and trims less, while a false
/// "silence" would stop a live meeting or cut speech.
pub const SOUND_THRESHOLD_DBFS: f32 = -50.0;

/// A position on the mixed-stream clock.
///
/// Paused time is absent from this clock because paused capture chunks never
/// reach the pipeline. A file position is never later than the pipeline
/// position of the same audio: the encoder can only drop windows, which moves
/// later audio earlier in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct AudioPosition {
    samples: u64,
    sample_rate: u32,
}

impl AudioPosition {
    pub fn new(samples: u64, sample_rate: u32) -> Self {
        Self { samples, sample_rate }
    }

    pub fn as_duration(self) -> Duration {
        if self.sample_rate == 0 {
            return Duration::ZERO;
        }
        let rate = u64::from(self.sample_rate);
        Duration::from_secs(self.samples / rate)
            + Duration::from_nanos((self.samples % rate) * 1_000_000_000 / rate)
    }

    pub fn duration_since(self, earlier: AudioPosition) -> Duration {
        self.as_duration().saturating_sub(earlier.as_duration())
    }
}

/// Mixed-stream activity for one recording session.
///
/// The pipeline task is the only writer. Readers take a lock-free snapshot.
/// `RecordingState::cleanup` does not reset it, because the saver reads it
/// after cleanup has run; `begin` is the only reset.
#[derive(Debug, Default)]
pub struct AudioActivity {
    sample_rate: AtomicU32,
    position: AtomicU64,
    /// End of the last window at or above the threshold; 0 means none yet.
    last_sound_end: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowLevel {
    pub rms_dbfs: f32,
    pub sound: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioActivitySnapshot {
    pub now: AudioPosition,
    /// None until the first window at or above the threshold.
    pub last_sound: Option<AudioPosition>,
}

impl AudioActivitySnapshot {
    /// Silence on the audio clock. With no sound yet it counts from the start.
    pub fn silent_for(&self) -> Duration {
        let since = self
            .last_sound
            .unwrap_or(AudioPosition::new(0, self.now.sample_rate));
        self.now.duration_since(since)
    }
}

impl AudioActivity {
    pub fn begin(&self, sample_rate: u32) {
        self.sample_rate.store(sample_rate, Ordering::Relaxed);
        self.last_sound_end.store(0, Ordering::Relaxed);
        self.position.store(0, Ordering::Release);
    }

    /// Account one mixed window, full or partial. An empty window is a no-op.
    pub fn record_window(&self, mixed: &[f32]) -> WindowLevel {
        if mixed.is_empty() {
            return WindowLevel { rms_dbfs: f32::NEG_INFINITY, sound: false };
        }
        let mean_square = mixed.iter().map(|s| s * s).sum::<f32>() / mixed.len() as f32;
        let rms_dbfs = 10.0 * mean_square.max(1e-12).log10();
        let sound = rms_dbfs >= SOUND_THRESHOLD_DBFS;
        let end = self.position.load(Ordering::Relaxed) + mixed.len() as u64;
        if sound {
            self.last_sound_end.store(end, Ordering::Relaxed);
        }
        self.position.store(end, Ordering::Release);
        WindowLevel { rms_dbfs, sound }
    }

    pub fn snapshot(&self) -> AudioActivitySnapshot {
        let rate = self.sample_rate.load(Ordering::Relaxed);
        let now = self.position.load(Ordering::Acquire);
        // The writer may store a newer sound end before the matching position.
        let last = self.last_sound_end.load(Ordering::Relaxed).min(now);
        AudioActivitySnapshot {
            now: AudioPosition::new(now, rate),
            last_sound: (last > 0).then(|| AudioPosition::new(last, rate)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const WINDOW: usize = 28_800;

    fn tone(len: usize, amplitude: f32) -> Vec<f32> {
        (0..len)
            .map(|i| amplitude * (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin())
            .collect()
    }

    fn started() -> AudioActivity {
        let activity = AudioActivity::default();
        activity.begin(RATE);
        activity
    }

    /// Room noise below the threshold must not count as sound, or a forgotten
    /// recording in a quiet room would never stop.
    #[test]
    fn activity_ignores_windows_below_threshold() {
        let activity = started();
        // A sine at amplitude 0.001 has an RMS of about -63 dBFS.
        let level = activity.record_window(&tone(WINDOW, 0.001));
        assert!(!level.sound);
        assert_eq!(activity.snapshot().last_sound, None);
        assert_eq!(activity.snapshot().silent_for(), Duration::from_millis(600));
    }

    /// The last sound is where its window ends, so the trim never cuts the
    /// final 600 ms of speech.
    #[test]
    fn activity_last_sound_is_window_end() {
        let activity = started();
        activity.record_window(&tone(WINDOW, 0.001));
        assert!(activity.record_window(&tone(WINDOW, 0.1)).sound);
        activity.record_window(&vec![0.0; WINDOW]);
        let snapshot = activity.snapshot();
        assert_eq!(
            snapshot.last_sound.map(AudioPosition::as_duration),
            Some(Duration::from_millis(1200))
        );
        assert_eq!(snapshot.now.as_duration(), Duration::from_millis(1800));
        assert_eq!(snapshot.silent_for(), Duration::from_millis(600));
    }

    /// The flushed partial window counts by its length, keeping this clock
    /// equal to the samples the encoder was offered.
    #[test]
    fn activity_counts_partial_windows_by_length() {
        let activity = started();
        activity.record_window(&vec![0.0; WINDOW]);
        activity.record_window(&tone(14_400, 0.1));
        activity.record_window(&[]);
        let snapshot = activity.snapshot();
        assert_eq!(snapshot.now.as_duration(), Duration::from_millis(900));
        assert_eq!(snapshot.silent_for(), Duration::ZERO);
    }

    /// A new pipeline starts from zero, so a previous session's sound cannot
    /// leak into the next one.
    #[test]
    fn begin_forgets_previous_activity() {
        let activity = started();
        activity.record_window(&tone(WINDOW, 0.1));
        activity.begin(RATE);
        let snapshot = activity.snapshot();
        assert_eq!(snapshot.now.as_duration(), Duration::ZERO);
        assert_eq!(snapshot.last_sound, None);
    }
}
