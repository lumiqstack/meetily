//! Single resolver for every on-disk location Meetily writes to.
//!
//! Before this module, each subsystem picked its own directory: models and the
//! SQLite DB under Tauri's `app_data_dir()`, recordings under `dirs::audio_dir()`,
//! import staging under `std::env::temp_dir()`, the release log under
//! `%LOCALAPPDATA%`, settings under `dirs::config_dir()`. On Windows that spreads
//! multi-gigabyte model files and an unbounded recordings folder across the
//! system drive with no way to move them.
//!
//! Everything now hangs off one **data root**, resolved once at startup:
//!
//! 1. `MEETILY_DATA_DIR` — env override, for tests and one-off runs.
//! 2. `data_root` in `<app_data_dir>/storage.json` — the persisted user choice.
//! 3. `app_data_dir()` itself — preserves the historical layout for anyone who
//!    never picks a root, so this change is inert until opted into.
//!
//! The pointer file necessarily stays on the system drive: it is how we find the
//! relocated root in the first place.

use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};

pub mod migrate;

/// Must match `identifier` in `tauri.conf.json`. Used to reconstruct the app
/// data directory in [`init_standalone`], before a Tauri `AppHandle` exists.
const APP_IDENTIFIER: &str = "com.meetily.ai";
const POINTER_FILE: &str = "storage.json";
const ENV_OVERRIDE: &str = "MEETILY_DATA_DIR";

/// Tauri's `app_data_dir()` — where the pointer file lives and where all data
/// lived historically. Kept separately from [`DATA_ROOT`] because the migration
/// needs to know where to move things *from*.
static LEGACY_ROOT: OnceLock<PathBuf> = OnceLock::new();
pub(crate) static DATA_ROOT: OnceLock<PathBuf> = OnceLock::new();
/// The configured root that could not be created at startup, when [`DATA_ROOT`]
/// is the legacy fallback because of it.
static UNAVAILABLE_ROOT: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug, Default, Serialize, Deserialize)]
struct Pointer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    data_root: Option<PathBuf>,
    /// The root the data was in before the latest change. Set until the move
    /// out of it has finished, so a launch can resume that move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_root: Option<PathBuf>,
}

/// Reconstruct Tauri's `app_data_dir()` without an `AppHandle`.
///
/// Mirrors what `tauri::path::PathResolver::app_data_dir` does per platform. It
/// has to be duplicated because `main()` opens the log file before the Tauri
/// runtime exists, and the log belongs under the data root like everything else.
fn platform_app_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        // Tauri uses FOLDERID_RoamingAppData on Windows, i.e. %APPDATA% —
        // *not* %LOCALAPPDATA%, which is what main.rs used to use for logs.
        std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(APP_IDENTIFIER))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join("Library/Application Support").join(APP_IDENTIFIER))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .map(|p| p.join(APP_IDENTIFIER))
    }
}

struct Resolution {
    root: PathBuf,
    /// The configured root, when it could not be created and `root` is the
    /// legacy fallback instead.
    unavailable: Option<PathBuf>,
}

/// Resolve the data root given the legacy directory, applying the precedence
/// documented on the module. Falls back to `legacy` whenever the configured root
/// cannot be created — an unplugged external drive must not brick the app.
fn resolve(legacy: &Path) -> Resolution {
    let configured = std::env::var_os(ENV_OVERRIDE)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| read_pointer(legacy).and_then(|p| p.data_root));

    let in_legacy = Resolution {
        root: legacy.to_path_buf(),
        unavailable: None,
    };
    let Some(candidate) = configured else {
        return in_legacy;
    };

    if same_dir(&candidate, legacy) {
        return in_legacy;
    }

    match std::fs::create_dir_all(&candidate) {
        Ok(()) => Resolution {
            root: candidate,
            unavailable: None,
        },
        Err(e) => {
            // Deliberately loud: silently writing gigabytes back to C: after the
            // user moved everything to D: is worse than a noisy log line.
            log::error!(
                "Configured data root {} is unusable ({}); falling back to {}",
                candidate.display(),
                e,
                legacy.display()
            );
            Resolution {
                root: legacy.to_path_buf(),
                unavailable: Some(candidate),
            }
        }
    }
}

fn install(legacy: PathBuf) {
    let resolved = resolve(&legacy);
    let _ = LEGACY_ROOT.set(legacy);
    if DATA_ROOT.set(resolved.root).is_ok() {
        if let Some(path) = resolved.unavailable {
            let _ = UNAVAILABLE_ROOT.set(path);
        }
    }
}

fn pointer_path(legacy: &Path) -> PathBuf {
    legacy.join(POINTER_FILE)
}

fn read_pointer(legacy: &Path) -> Option<Pointer> {
    let raw = std::fs::read_to_string(pointer_path(legacy)).ok()?;
    match serde_json::from_str::<Pointer>(&raw) {
        Ok(p) => Some(p),
        Err(e) => {
            log::warn!("Ignoring malformed {}: {}", POINTER_FILE, e);
            None
        }
    }
}

fn write_pointer(legacy: &Path, pointer: &Pointer) -> Result<()> {
    std::fs::create_dir_all(legacy)?;
    let target = pointer_path(legacy);
    let tmp = legacy.join(".storage.json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(pointer)?)?;
    std::fs::rename(&tmp, &target)?;
    Ok(())
}

/// Initialise from the environment, before the Tauri runtime exists.
///
/// Call this as the first statement in `main()`. [`init`] is a no-op afterwards,
/// so ordering between the two does not matter beyond "standalone first".
pub fn init_standalone() {
    install(platform_app_data_dir().unwrap_or_else(|| PathBuf::from(".")));
}

/// Initialise from the Tauri `AppHandle`, which is authoritative for
/// `app_data_dir()`. Safe to call after [`init_standalone`]; the first
/// initialisation wins.
pub fn init<R: Runtime>(app: &AppHandle<R>) {
    if DATA_ROOT.get().is_some() {
        return;
    }
    let legacy = app
        .path()
        .app_data_dir()
        .ok()
        .or_else(platform_app_data_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    install(legacy);
}

/// Tauri's `app_data_dir()` — the historical home of everything, and where the
/// pointer file lives. Equal to [`root`] when no relocation is configured.
pub fn legacy_root() -> PathBuf {
    LEGACY_ROOT
        .get()
        .cloned()
        .unwrap_or_else(|| platform_app_data_dir().unwrap_or_else(|| PathBuf::from(".")))
}

/// The resolved data root. Every other accessor in this module hangs off it.
pub fn root() -> PathBuf {
    if let Some(p) = DATA_ROOT.get() {
        return p.clone();
    }
    // Only reachable if a code path runs before init (e.g. a unit test calling
    // an accessor directly). Resolve on the fly rather than panicking.
    let legacy = legacy_root();
    resolve(&legacy).root
}

/// The configured data root that could not be reached at startup (an unmounted
/// drive). While set, [`root`] is the legacy fallback and holds none of the
/// user's meetings.
pub fn unavailable_root() -> Option<PathBuf> {
    UNAVAILABLE_ROOT.get().cloned()
}

/// True when the data root has been moved off `app_data_dir()`, i.e. there is
/// something for [`migrate`] to do.
pub fn is_relocated() -> bool {
    !same_dir(&root(), &legacy_root())
}

/// Whether two paths name the same folder, whatever their spelling. Trailing
/// separators, `.` and `..` components, and letter case on case-insensitive
/// volumes must not make one folder look like two.
fn same_dir(a: &Path, b: &Path) -> bool {
    if let (Ok(ma), Ok(mb)) = (std::fs::metadata(a), std::fs::metadata(b)) {
        // Identity rather than spelling: macOS realpath keeps the typed case, so
        // canonicalize cannot see that /x/Meetily and /x/meetily are one folder.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            return ma.dev() == mb.dev() && ma.ino() == mb.ino();
        }
        #[cfg(not(unix))]
        {
            let _ = (&ma, &mb);
            if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
                return ca == cb;
            }
        }
    }

    // At least one side does not exist yet, so compare the spelling alone.
    lexical_key(a) == lexical_key(b)
}

fn lexical_key(p: &Path) -> Vec<String> {
    let mut parts: Vec<Component> = Vec::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir if matches!(parts.last(), Some(Component::Normal(_))) => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts
        .iter()
        .map(|c| {
            let s = c.as_os_str().to_string_lossy();
            if cfg!(windows) {
                s.to_lowercase()
            } else {
                s.into_owned()
            }
        })
        .collect()
}

fn subdir(name: &str) -> PathBuf {
    let path = root().join(name);
    if let Err(e) = std::fs::create_dir_all(&path) {
        log::warn!("Failed to create {}: {}", path.display(), e);
    }
    path
}

/// Whisper, Parakeet, and summary-engine model files. The largest consumer by
/// far — individual models run to several gigabytes.
pub fn models_dir() -> PathBuf {
    subdir("models")
}

/// Runtime-downloaded executables (yt-dlp). Not the bundled ffmpeg, which ships
/// next to the exe and is a program file rather than user data.
pub fn bin_dir() -> PathBuf {
    subdir("bin")
}

pub fn logs_dir() -> PathBuf {
    subdir("logs")
}

/// Scratch space for imports and downloads. Replaces `std::env::temp_dir()` so
/// multi-gigabyte SharePoint downloads do not stage on the system drive.
pub fn tmp_dir() -> PathBuf {
    subdir("tmp")
}

/// Small JSON settings files that previously used `dirs::config_dir()`.
pub fn config_dir() -> PathBuf {
    subdir("config")
}

/// WebView2 user-data folder for the SharePoint auth window. Grows with browser
/// cache, so it belongs with the rest of the relocatable data.
pub fn webview_dir() -> PathBuf {
    subdir("sp-webview")
}

/// Parent for the *main* window's WebView2 profile (the runtime creates an
/// `EBWebView` folder inside it).
///
/// Kept separate from [`webview_dir`] on purpose: WebView2 requires that
/// environments created with different options use different user-data folders,
/// and the SharePoint auth window builds its own environment.
pub fn webview2_dir() -> PathBuf {
    subdir("webview2")
}

/// Default location for meeting folders. Users can still override this
/// independently via the `save_folder` recording preference.
///
/// Only moves under the data root once one has actually been chosen. Without
/// that guard, simply installing this version would relocate every new
/// recording from `~/Music/meetily-recordings` into the roaming profile — a
/// worse place than where they started, for a user who opted into nothing.
///
/// The one exception is a Music folder that a cloud client syncs (OneDrive's
/// known-folder move). There the roaming profile is the better place: see
/// [`is_cloud_synced`].
pub fn default_recordings_dir() -> PathBuf {
    if is_relocated() {
        return resolved(&subdir("recordings"));
    }
    let historical = historical_recordings_dir();
    if is_cloud_synced(&historical) {
        // A cloud client (OneDrive) may dehydrate anything under its folder,
        // after which the recording folders list nothing until it refills
        // them. Recordings go under the data root instead; a user who wants
        // them in the cloud can still set `save_folder`.
        return resolved(&subdir("recordings"));
    }
    historical
}

/// `path` with links in its existing part followed, so a folder reached
/// through a junction or symlink is named by where it really is. An app data
/// folder that is a junction to another drive would otherwise show, and store,
/// a system-drive path for recordings that live on the other drive.
///
/// The part of `path` that does not exist yet is kept as written.
pub fn resolved(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(existing) {
            let mut out = without_verbatim_prefix(real);
            out.extend(rest.iter().rev());
            return out;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Windows' canonical form is `\\?\D:\x`; the app shows and stores `D:\x`.
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let plain = {
        let raw = path.to_string_lossy();
        match (raw.strip_prefix(r"\\?\UNC\"), raw.strip_prefix(r"\\?\")) {
            (Some(unc), _) => Some(PathBuf::from(format!(r"\\{unc}"))),
            (None, Some(local)) => Some(PathBuf::from(local)),
            (None, None) => None,
        }
    };
    plain.unwrap_or(path)
}

/// Whether `path` is inside a folder a cloud sync client manages (OneDrive).
///
/// Two signs, either of which is enough: the path lies under one of the
/// OneDrive roots the client publishes in `OneDrive`, `OneDriveCommercial` or
/// `OneDriveConsumer`, or the nearest existing ancestor carries the cloud
/// placeholder attributes (a reparse point marked pinned, unpinned, offline or
/// recall-on-access). Only Windows has the attributes; the environment check
/// runs everywhere.
pub fn is_cloud_synced(path: &Path) -> bool {
    under_any_root(path, &cloud_roots()) || has_cloud_attributes(path)
}

/// If `folder` exists but lists nothing and is a cloud placeholder, a sentence
/// telling the user how to get its contents back. `None` for a normal folder.
pub fn online_only_hint(folder: &Path) -> Option<String> {
    let empty = std::fs::read_dir(folder).ok()?.next().is_none();
    if !empty || !has_cloud_attributes(folder) {
        return None;
    }
    Some(format!(
        "{} is online-only in OneDrive, so its files are not on this computer. \
         In File Explorer, right-click the folder, choose \"Always keep on this device\", \
         wait for the download, then retry.",
        folder.display()
    ))
}

fn cloud_roots() -> Vec<PathBuf> {
    ["OneDrive", "OneDriveCommercial", "OneDriveConsumer"]
        .iter()
        .filter_map(|name| std::env::var_os(name))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn under_any_root(path: &Path, roots: &[PathBuf]) -> bool {
    let key = lexical_key(path);
    roots.iter().any(|root| {
        let root_key = lexical_key(root);
        !root_key.is_empty() && key.starts_with(&root_key)
    })
}

/// Cloud placeholder attributes on `path` or its nearest existing ancestor.
#[cfg(windows)]
fn has_cloud_attributes(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const FILE_ATTRIBUTE_PINNED: u32 = 0x0008_0000;
    const FILE_ATTRIBUTE_UNPINNED: u32 = 0x0010_0000;
    const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    const CLOUD_MARKS: u32 = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_PINNED
        | FILE_ATTRIBUTE_UNPINNED
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

    let existing = path
        .ancestors()
        .find(|p| std::fs::symlink_metadata(p).is_ok());
    let Some(existing) = existing else {
        return false;
    };
    let Ok(meta) = std::fs::symlink_metadata(existing) else {
        return false;
    };
    let attrs = meta.file_attributes();
    attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 && attrs & CLOUD_MARKS != 0
}

#[cfg(not(windows))]
fn has_cloud_attributes(_path: &Path) -> bool {
    false
}

/// Whether `path` is a cloud placeholder whose data is not on this computer
/// (Windows `OFFLINE` or `RECALL_ON_DATA_ACCESS`). Always false elsewhere.
#[cfg(windows)]
pub fn is_online_only_file(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
    const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
    std::fs::symlink_metadata(path)
        .map(|m| m.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS) != 0)
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn is_online_only_file(_path: &Path) -> bool {
    false
}

/// Where recordings lived before the data root existed: the platform's
/// Music/Movies folder. Also used by the migration to find data to move.
pub fn historical_recordings_dir() -> PathBuf {
    // The move code falls back to this folder and empties it. A test run must
    // never reach the real one: it holds the user's meetings.
    #[cfg(test)]
    return std::env::temp_dir().join(format!("meetily-test-no-recordings-{}", std::process::id()));

    #[cfg(not(test))]
    platform_recordings_dir()
}

fn platform_recordings_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    let base = dirs::audio_dir().or_else(dirs::document_dir);

    #[cfg(target_os = "macos")]
    let base = dirs::video_dir().or_else(dirs::document_dir);

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = dirs::document_dir();

    base.unwrap_or_else(|| PathBuf::from("."))
        .join("meetily-recordings")
}

/// Directory holding `meeting_minutes.sqlite` and its WAL/SHM sidecars.
pub fn db_dir() -> PathBuf {
    let path = root();
    if let Err(e) = std::fs::create_dir_all(&path) {
        log::warn!("Failed to create {}: {}", path.display(), e);
    }
    path
}

/// Persist a new data root. Takes effect on the next launch — rebinding the
/// model directories, an open SQLite pool, and a live WebView2 profile at
/// runtime is not worth the complexity.
pub fn set_root(path: &Path) -> Result<()> {
    set_root_in(&legacy_root(), &root(), path)
}

/// [`set_root`] with the pointer directory and the root in effect passed in, so
/// it can be tested without the process-wide roots.
fn set_root_in(legacy: &Path, current: &Path, path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(anyhow!("Data root must be an absolute path"));
    }

    std::fs::create_dir_all(path)
        .map_err(|e| anyhow!("Cannot create {}: {}", path.display(), e))?;

    // Prove it is writable now rather than discovering it at next startup, when
    // the only recourse is a silent fallback to the system drive.
    let probe = path.join(".meetily-write-test");
    std::fs::write(&probe, b"ok")
        .map_err(|e| anyhow!("{} is not writable: {}", path.display(), e))?;
    let _ = std::fs::remove_file(&probe);

    std::fs::create_dir_all(legacy)
        .map_err(|e| anyhow!("Cannot create {}: {}", legacy.display(), e))?;

    let data_root = if same_dir(path, legacy) {
        None
    } else {
        Some(path.to_path_buf())
    };
    let configured = read_pointer(legacy).and_then(|p| p.data_root);
    let unchanged = match (&data_root, &configured) {
        (Some(new), Some(old)) => same_dir(new, old),
        (None, None) => true,
        _ => false,
    };
    if unchanged {
        return Ok(());
    }

    // One move at a time: replacing previous_root, or the state file below,
    // while an earlier move is unfinished would strand whatever it had left.
    if let Some(reason) = migrate::unfinished_move(legacy, current) {
        return Err(anyhow!(reason));
    }

    // The data stays where it is until restart, so the root in effect now is
    // the one the next launch has to move from.
    let previous_root = (!same_dir(current, path)).then(|| current.to_path_buf());
    let moving = previous_root.is_some();

    write_pointer(
        legacy,
        &Pointer {
            data_root,
            previous_root,
        },
    )?;

    // A new move into this target must not be short-circuited by the record of
    // an earlier move that happened to use the same two roots.
    if moving {
        let _ = std::fs::remove_file(path.join(migrate::STATE_FILE));
    }

    log::info!("Data root set to {} (restart required)", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn resolve_prefers_pointer_over_legacy() {
        let legacy = tempdir().unwrap();
        let target = tempdir().unwrap();

        std::fs::write(
            legacy.path().join(POINTER_FILE),
            serde_json::to_string(&Pointer {
                data_root: Some(target.path().to_path_buf()),
                previous_root: None,
            })
            .unwrap(),
        )
        .unwrap();

        assert_eq!(resolve(legacy.path()).root, target.path());
    }

    #[test]
    fn resolve_falls_back_to_legacy_without_pointer() {
        let legacy = tempdir().unwrap();
        assert_eq!(resolve(legacy.path()).root, legacy.path());
    }

    #[test]
    fn resolve_falls_back_when_pointer_is_malformed() {
        let legacy = tempdir().unwrap();
        std::fs::write(legacy.path().join(POINTER_FILE), "{ not json").unwrap();
        assert_eq!(resolve(legacy.path()).root, legacy.path());
    }

    #[test]
    fn resolve_falls_back_when_target_is_uncreatable() {
        let legacy = tempdir().unwrap();

        // A path under a *file* can never be created as a directory, which is
        // the portable stand-in for "the drive is not mounted".
        let blocker = legacy.path().join("not-a-dir");
        std::fs::write(&blocker, b"x").unwrap();
        let unusable = blocker.join("root");

        std::fs::write(
            legacy.path().join(POINTER_FILE),
            serde_json::to_string(&Pointer {
                data_root: Some(unusable),
                previous_root: None,
            })
            .unwrap(),
        )
        .unwrap();

        assert_eq!(resolve(legacy.path()).root, legacy.path());
    }

    /// An unmounted drive behind the configured root must not look like a fresh
    /// install: onboarding would start a new database at the fallback, and its
    /// meetings vanish once the drive is back.
    #[test]
    fn uncreatable_root_is_reported_and_is_not_a_first_launch() {
        let legacy = tempdir().unwrap();
        let blocker = legacy.path().join("not-a-dir");
        std::fs::write(&blocker, b"x").unwrap();
        let unusable = blocker.join("root");
        write_pointer(
            legacy.path(),
            &Pointer {
                data_root: Some(unusable.clone()),
                previous_root: None,
            },
        )
        .unwrap();

        let resolved = resolve(legacy.path());

        assert_eq!(resolved.root, legacy.path());
        assert_eq!(resolved.unavailable.as_deref(), Some(unusable.as_path()));
        assert!(!crate::database::manager::DatabaseManager::is_first_launch_in(
            &resolved.root,
            resolved.unavailable.as_deref()
        ));
    }

    #[test]
    fn missing_database_without_a_configured_root_is_a_first_launch() {
        let legacy = tempdir().unwrap();

        let resolved = resolve(legacy.path());

        assert!(resolved.unavailable.is_none());
        assert!(crate::database::manager::DatabaseManager::is_first_launch_in(
            &resolved.root,
            resolved.unavailable.as_deref()
        ));
    }

    #[test]
    fn set_root_writes_a_readable_pointer() {
        let legacy = tempdir().unwrap();
        let target = tempdir().unwrap();

        let _ = LEGACY_ROOT.set(legacy.path().to_path_buf());
        // set_root reads legacy_root(), which falls back to the platform dir if
        // the OnceLock was already claimed by another test in this binary. Only
        // assert when we actually own it.
        if legacy_root() == legacy.path() {
            set_root(target.path()).unwrap();
            let pointer = read_pointer(legacy.path()).unwrap();
            assert_eq!(pointer.data_root.as_deref(), Some(target.path()));
        }
    }

    #[test]
    fn pointer_written_before_previous_root_still_parses() {
        let old: Pointer = serde_json::from_str(r#"{"data_root":"/Volumes/Data/meetily"}"#).unwrap();
        assert_eq!(old.data_root, Some(PathBuf::from("/Volumes/Data/meetily")));
        assert!(old.previous_root.is_none());
        assert_eq!(serde_json::to_string(&Pointer::default()).unwrap(), "{}");
    }

    #[test]
    fn set_root_rejects_relative_paths() {
        assert!(set_root(Path::new("relative/path")).is_err());
    }

    #[test]
    fn same_dir_ignores_trailing_separators_and_dot_components() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("Meetily");
        std::fs::create_dir_all(&dir).unwrap();

        assert!(same_dir(&dir, Path::new(&format!("{}/", dir.display()))));
        assert!(same_dir(&dir, &dir.join(".")));
        assert!(same_dir(&dir, &dir.join("..").join("Meetily")));
    }

    #[test]
    fn same_dir_is_false_for_different_folders() {
        let tmp = tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();

        assert!(!same_dir(&a, &b));
        // Neither side of this comparison may need to exist for the answer to be known.
        assert!(same_dir(&tmp.path().join("missing").join("..").join("a"), &a));
    }

    #[test]
    fn same_dir_matches_the_same_folder_in_another_case() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("meetily");
        std::fs::create_dir_all(&dir).unwrap();
        let upper = PathBuf::from(dir.to_string_lossy().to_uppercase());

        // Only meaningful where the volume ignores case (macOS and Windows defaults).
        if !upper.exists() {
            eprintln!("skipped: the volume is case-sensitive");
            return;
        }
        assert!(same_dir(&dir, &upper));
    }

    #[test]
    fn under_any_root_matches_prefix_regardless_of_spelling() {
        let roots = vec![PathBuf::from("/Users/me/OneDrive - Corp")];
        assert!(under_any_root(
            Path::new("/Users/me/OneDrive - Corp/Music/meetily-recordings"),
            &roots
        ));
        assert!(under_any_root(
            Path::new("/Users/me/OneDrive - Corp/./Music/../Music"),
            &roots
        ));
        assert!(!under_any_root(Path::new("/Users/me/OneDriveX/Music"), &roots));
        assert!(!under_any_root(Path::new("/Users/me/Music"), &roots));
        assert!(!under_any_root(Path::new("/Users/me/Music"), &[]));
    }

    #[cfg(unix)]
    #[test]
    fn resolved_follows_a_link_and_keeps_the_part_that_does_not_exist() {
        let tmp = tempdir().unwrap();
        let real = tmp.path().join("real");
        let link = tmp.path().join("link");
        std::fs::create_dir_all(real.join("recordings")).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let real = std::fs::canonicalize(&real).unwrap();

        assert_eq!(resolved(&link.join("recordings")), real.join("recordings"));
        assert_eq!(
            resolved(&link.join("recordings/new meeting/audio.mp4")),
            real.join("recordings/new meeting/audio.mp4")
        );
    }

    /// The laptop case: `%APPDATA%\com.meetily.ai` is a junction to another drive.
    #[cfg(windows)]
    #[test]
    fn resolved_follows_a_junction_and_drops_the_verbatim_prefix() {
        let tmp = tempdir().unwrap();
        let real = tmp.path().join("real");
        let link = tmp.path().join("link");
        std::fs::create_dir_all(real.join("recordings")).unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&real)
            .output()
            .unwrap();
        assert!(made.status.success(), "mklink failed: {made:?}");

        let through_link = resolved(&link.join("recordings"));
        assert!(!through_link.to_string_lossy().starts_with(r"\\?\"));
        assert!(same_dir(&through_link, &real.join("recordings")));
        assert_eq!(lexical_key(&through_link), lexical_key(&resolved(&real.join("recordings"))));
    }

    #[test]
    fn resolved_leaves_a_path_with_nothing_existing_alone() {
        assert_eq!(resolved(Path::new("relative/nowhere")), Path::new("relative/nowhere"));
    }

    #[test]
    fn tests_never_see_the_real_recordings_folder() {
        assert_ne!(historical_recordings_dir(), platform_recordings_dir());
        assert!(historical_recordings_dir().starts_with(std::env::temp_dir()));
    }

    #[test]
    fn online_only_hint_is_none_for_ordinary_folders() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(online_only_hint(dir.path()), None);
        std::fs::write(dir.path().join("audio.mp4"), b"x").unwrap();
        assert_eq!(online_only_hint(dir.path()), None);
        assert_eq!(online_only_hint(&dir.path().join("missing")), None);
    }
}
