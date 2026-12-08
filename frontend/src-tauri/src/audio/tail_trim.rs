//! Cuts the silent tail of a saved recording, so later transcription has
//! less to decode or upload. audio.mp4 is the only copy of the meeting, so the
//! cut is written to a temp file, verified, and swapped in with one rename.

use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::audio_activity::AudioPosition;
use super::ffmpeg::{find_ffmpeg_path, probe_duration_ms};

/// Kept after the last evidence of content.
pub const TRIM_PADDING: Duration = Duration::from_secs(3);
/// Trim only when more than this would go.
pub const MIN_REMOVABLE_TAIL: Duration = Duration::from_secs(30);
/// Accepted shortfall of the trimmed file against the cut point: AAC frames
/// are ~21 ms and the duration probe rounds.
pub const VERIFY_TOLERANCE: Duration = Duration::from_secs(1);
/// A stream copy of a 12 h recording takes seconds; past this ffmpeg is stuck.
pub const TRIM_FFMPEG_TIMEOUT: Duration = Duration::from_secs(120);
/// Not an audio extension, so no audio lookup ever picks it up; listed in the
/// meeting folder's app files so folder removal deletes a crash leftover.
pub const TRIM_TEMP_NAME: &str = ".audio.mp4.trim.tmp";

/// Where content provably ends, on the recording clock, plus padding.
///
/// `last_segment_end` is the latest transcript segment end in seconds.
/// None without any evidence of sound: then the threshold may be wrong for
/// this room, and nothing is cut.
pub fn keep_until(last_sound: Option<AudioPosition>, last_segment_end: Option<f64>) -> Option<Duration> {
    let sound = last_sound.map(AudioPosition::as_duration);
    let segment = last_segment_end
        .filter(|end| *end > 0.0)
        .and_then(|end| Duration::try_from_secs_f64(end).ok());
    sound.max(segment).map(|end| end + TRIM_PADDING)
}

pub fn worth_cutting(file_len: Duration, keep_until: Duration) -> bool {
    file_len.saturating_sub(keep_until) > MIN_REMOVABLE_TAIL
}

pub fn accept_trimmed(original: Duration, keep_until: Duration, trimmed: Duration) -> bool {
    trimmed + VERIFY_TOLERANCE >= keep_until && trimmed <= original
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrimOutcome {
    Trimmed { from: Duration, to: Duration },
    /// Also the result of a second run on a file already trimmed.
    NotWorthIt { file_len: Duration },
    /// audio.mp4 untouched and the temp removed.
    Skipped(TrimSkip),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TrimSkip {
    FfmpegMissing,
    ProbeFailed(String),
    FfmpegFailed(String),
    FfmpegTimedOut,
    VerifyFailed { expected_at_least: Duration, got: Duration },
    ReplaceFailed(String),
}

/// Cut `audio` to `keep_until` in place. Blocking. Never fails the caller:
/// every failure is `Skipped` with `audio` byte-identical to before.
pub fn trim_silent_tail(audio: &Path, keep_until: Duration) -> TrimOutcome {
    let tmp = audio.with_file_name(TRIM_TEMP_NAME);
    remove_if_present(&tmp);
    let outcome = trim_via(audio, &tmp, keep_until);
    if matches!(outcome, TrimOutcome::Skipped(_)) {
        remove_if_present(&tmp);
    }
    outcome
}

fn trim_via(audio: &Path, tmp: &Path, keep_until: Duration) -> TrimOutcome {
    let Some(ffmpeg) = find_ffmpeg_path() else {
        return TrimOutcome::Skipped(TrimSkip::FfmpegMissing);
    };
    let original = match probe_duration_ms(audio) {
        Ok(ms) => Duration::from_millis(ms),
        Err(e) => return TrimOutcome::Skipped(TrimSkip::ProbeFailed(e)),
    };
    if !worth_cutting(original, keep_until) {
        return TrimOutcome::NotWorthIt { file_len: original };
    }

    if let Err(skip) = run_ffmpeg(&ffmpeg, &trim_args(audio, tmp, keep_until)) {
        return TrimOutcome::Skipped(skip);
    }

    let trimmed = match probe_duration_ms(tmp) {
        Ok(ms) => Duration::from_millis(ms),
        Err(e) => return TrimOutcome::Skipped(TrimSkip::ProbeFailed(e)),
    };
    if !accept_trimmed(original, keep_until, trimmed) {
        return TrimOutcome::Skipped(TrimSkip::VerifyFailed { expected_at_least: keep_until, got: trimmed });
    }

    // The new bytes must be durable before the name points at them. Opened
    // for writing because Windows refuses to flush a read-only handle.
    if let Err(e) = std::fs::OpenOptions::new().write(true).open(tmp).and_then(|f| f.sync_all()) {
        return TrimOutcome::Skipped(TrimSkip::ReplaceFailed(e.to_string()));
    }
    if let Err(e) = std::fs::rename(tmp, audio) {
        return TrimOutcome::Skipped(TrimSkip::ReplaceFailed(e.to_string()));
    }
    #[cfg(unix)]
    if let Some(dir) = audio.parent() {
        let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    }
    TrimOutcome::Trimmed { from: original, to: trimmed }
}

/// `-t` after `-i` limits the output; `-c copy` keeps the AAC packets as they
/// are; `-f mp4` because the temp's extension names no muxer.
pub(crate) fn trim_args(audio: &Path, tmp: &Path, keep_until: Duration) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-nostdin", "-hide_banner", "-loglevel", "error", "-y", "-i"]
        .into_iter()
        .map(OsString::from)
        .collect();
    args.push(audio.into());
    for arg in ["-map", "0:a:0", "-c", "copy", "-t"] {
        args.push(arg.into());
    }
    args.push(format!("{:.3}", keep_until.as_secs_f64()).into());
    for arg in ["-map_metadata", "0", "-f", "mp4"] {
        args.push(arg.into());
    }
    args.push(tmp.into());
    args
}

fn run_ffmpeg(ffmpeg: &Path, args: &[OsString]) -> Result<(), TrimSkip> {
    let mut command = Command::new(ffmpeg);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|e| TrimSkip::FfmpegFailed(e.to_string()))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() >= TRIM_FFMPEG_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(TrimSkip::FfmpegTimedOut);
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(TrimSkip::FfmpegFailed(e.to_string())),
        }
    };
    if status.success() {
        return Ok(());
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
    }
    Err(TrimSkip::FfmpegFailed(format!("{status}: {}", stderr.trim())))
}

fn remove_if_present(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::warn!("Could not remove {}: {}", path.display(), e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::stream_encoder::StreamingEncoder;

    const RATE: u32 = 48_000;

    fn secs(s: f64) -> Duration {
        Duration::from_secs_f64(s)
    }

    /// Cutting at the later of the two signals keeps speech the other missed.
    #[test]
    fn keep_until_is_latest_evidence_plus_padding() {
        let sound = Some(AudioPosition::new(20 * u64::from(RATE), RATE));
        assert_eq!(keep_until(sound, Some(12.5)), Some(secs(23.0)));
        assert_eq!(keep_until(sound, Some(41.0)), Some(secs(44.0)));
        assert_eq!(keep_until(None, Some(41.0)), Some(secs(44.0)));
        assert_eq!(keep_until(sound, None), Some(secs(23.0)));
    }

    /// An all-quiet recording must not be cut to three seconds.
    #[test]
    fn keep_until_none_without_evidence() {
        assert_eq!(keep_until(None, None), None);
        assert_eq!(keep_until(None, Some(0.0)), None);
    }

    /// A corrupt segment time must neither panic nor decide the cut.
    #[test]
    fn keep_until_ignores_non_finite_segment_times() {
        let sound = Some(AudioPosition::new(10 * u64::from(RATE), RATE));
        assert_eq!(keep_until(sound, Some(f64::NAN)), Some(secs(13.0)));
        assert_eq!(keep_until(sound, Some(f64::INFINITY)), Some(secs(13.0)));
        assert_eq!(keep_until(None, Some(f64::NEG_INFINITY)), None);
    }

    #[test]
    fn worth_cutting_requires_30s_tail() {
        assert!(!worth_cutting(secs(53.0), secs(23.0)));
        assert!(worth_cutting(secs(53.1), secs(23.0)));
        assert!(!worth_cutting(secs(10.0), secs(23.0)));
    }

    /// A trimmed file shorter than the cut point lost content; one longer
    /// than the original is not the file we asked for.
    #[test]
    fn accept_trimmed_rejects_short_or_longer_output() {
        assert!(accept_trimmed(secs(90.0), secs(23.0), secs(23.0)));
        assert!(accept_trimmed(secs(90.0), secs(23.0), secs(22.2)));
        assert!(!accept_trimmed(secs(90.0), secs(23.0), secs(21.9)));
        assert!(!accept_trimmed(secs(90.0), secs(23.0), secs(90.5)));
    }

    /// A re-encode would lose quality and take minutes; `-t` before `-i`
    /// would limit reading instead of the output.
    #[test]
    fn trim_args_stream_copy_after_input() {
        let args = trim_args(Path::new("/m/audio.mp4"), Path::new("/m/.audio.mp4.trim.tmp"), secs(23.0));
        let args: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        let at = |flag: &str| args.iter().position(|a| a == flag).unwrap_or_else(|| panic!("{flag} in {args:?}"));
        assert_eq!(args[at("-i") + 1], "/m/audio.mp4");
        assert_eq!(args[at("-c") + 1], "copy");
        assert_eq!(args[at("-t") + 1], "23.000");
        assert!(at("-t") > at("-i"));
        assert_eq!(args[at("-f") + 1], "mp4");
        assert_eq!(args.last().unwrap(), "/m/.audio.mp4.trim.tmp");
        assert!(!args.iter().any(|a| a == "aac" || a.starts_with("-c:a")));
    }

    /// Writes `tone_secs` of a tone then `silence_secs` of silence through the
    /// production encoder, pacing writes so its queue never drops a window.
    fn record(path: &Path, tone_secs: usize, silence_secs: usize) {
        let encoder = StreamingEncoder::new(path.to_path_buf(), RATE).unwrap();
        let window = 24_000;
        let mut phase = 0.0f32;
        let mut sent = 0usize;
        for i in 0..(tone_secs + silence_secs) * 2 {
            let samples: Vec<f32> = (0..window)
                .map(|_| {
                    phase += 440.0 * std::f32::consts::TAU / RATE as f32;
                    if i < tone_secs * 2 { phase.sin() * 0.25 } else { 0.0 }
                })
                .collect();
            encoder.write(samples).unwrap();
            sent += window;
            while sent as f64 / f64::from(RATE) - encoder.duration_seconds() > 10.0 {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        encoder.finalize().unwrap();
    }

    fn probed(path: &Path) -> Duration {
        Duration::from_millis(probe_duration_ms(path).unwrap())
    }

    #[test]
    fn trim_cuts_silent_tail_and_keeps_head() {
        if find_ffmpeg_path().is_none() {
            eprintln!("skipping: ffmpeg not found");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("audio.mp4");
        record(&audio, 20, 70);

        let outcome = trim_silent_tail(&audio, secs(23.0));
        let TrimOutcome::Trimmed { from, to } = outcome else {
            panic!("expected a trim, got {outcome:?}");
        };
        assert!(from > secs(89.0), "original {from:?}");
        assert!(to >= secs(22.0) && to <= secs(24.0), "trimmed {to:?}");
        assert!((probed(&audio).as_secs_f64() - to.as_secs_f64()).abs() < 0.05);
        assert!(!dir.path().join(TRIM_TEMP_NAME).exists());

        // Retranscription refuses a file that decodes much shorter than its
        // header declares; the remux must not trip that.
        let decoded = crate::audio::decoder::decode_audio_file(&audio).unwrap();
        assert_eq!(decoded.truncation(), None);
        assert!(decoded.duration_seconds > 22.0, "decoded {}s", decoded.duration_seconds);
    }

    #[test]
    fn trim_rerun_is_noop() {
        if find_ffmpeg_path().is_none() {
            eprintln!("skipping: ffmpeg not found");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("audio.mp4");
        record(&audio, 5, 40);
        assert!(matches!(trim_silent_tail(&audio, secs(8.0)), TrimOutcome::Trimmed { .. }));
        let once = std::fs::read(&audio).unwrap();
        assert!(matches!(trim_silent_tail(&audio, secs(8.0)), TrimOutcome::NotWorthIt { .. }));
        assert_eq!(std::fs::read(&audio).unwrap(), once);
    }

    /// When anything goes wrong the only copy of the meeting is untouched and
    /// no temp is left behind.
    #[test]
    fn trim_failure_leaves_original_identical() {
        if find_ffmpeg_path().is_none() {
            eprintln!("skipping: ffmpeg not found");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("audio.mp4");
        let garbage: Vec<u8> = (0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        std::fs::write(&audio, &garbage).unwrap();

        assert!(matches!(trim_silent_tail(&audio, secs(3.0)), TrimOutcome::Skipped(_)));
        assert_eq!(std::fs::read(&audio).unwrap(), garbage);
        assert!(!dir.path().join(TRIM_TEMP_NAME).exists());
    }

    /// A temp left by a crash mid-trim is cleared by the next run.
    #[test]
    fn trim_removes_stale_temp() {
        if find_ffmpeg_path().is_none() {
            eprintln!("skipping: ffmpeg not found");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let audio = dir.path().join("audio.mp4");
        record(&audio, 5, 5);
        std::fs::write(dir.path().join(TRIM_TEMP_NAME), b"left by a crash").unwrap();
        assert!(matches!(trim_silent_tail(&audio, secs(8.0)), TrimOutcome::NotWorthIt { .. }));
        assert!(!dir.path().join(TRIM_TEMP_NAME).exists());
    }
}
