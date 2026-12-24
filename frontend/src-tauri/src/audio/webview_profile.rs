//! Frees a WebView2 profile folder before a new window opens on it.
//!
//! WebView2 runs one browser process per profile folder, and that process
//! outlives its last window. While it is shutting down or hung, a new window on
//! the folder can fail with "The requested resource is in use" (0x800700AA,
//! observed 2026-11-20). Microsoft's advice is to wait for it to exit and try
//! again: https://github.com/MicrosoftEdge/WebView2Feedback/issues/2065

use log::warn;
use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const BROWSER: &str = "msedgewebview2.exe";
/// A browser still running this long after its last window closed is hung.
const EXIT_GRACE: Duration = Duration::from_secs(15);
const KILL_WAIT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Wait until no browser runs on `profile`, and end one that is hung. The
/// caller has closed every window on the profile.
pub(crate) async fn release(profile: &Path) {
    // Only WebView2 locks a profile to one browser process.
    if !cfg!(windows) {
        return;
    }
    let profile = profile.to_path_buf();
    if let Err(e) = tokio::task::spawn_blocking(move || free(BROWSER, &profile, EXIT_GRACE)).await {
        warn!("Could not check for a browser on the sign-in profile: {e}");
    }
}

fn free(browser: &str, profile: &Path, grace: Duration) {
    // A browser may name the folder by another path, such as through a junction.
    let Ok(profile) = std::fs::canonicalize(profile) else {
        return;
    };
    let mut system = System::new();
    if exits_within(grace, &mut system, browser, &profile) {
        return;
    }
    let hung = running_on(&mut system, browser, &profile);
    warn!(
        "The last sign-in browser still runs {} s after its window closed; ending its {} process(es)",
        grace.as_secs(),
        hung.len()
    );
    for process in hung {
        process.kill();
    }
    if !exits_within(KILL_WAIT, &mut system, browser, &profile) {
        warn!("The last sign-in browser could not be ended");
    }
}

fn exits_within(limit: Duration, system: &mut System, browser: &str, profile: &Path) -> bool {
    let started = Instant::now();
    loop {
        if running_on(system, browser, profile).is_empty() {
            return true;
        }
        if started.elapsed() >= limit {
            return false;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// The processes named `browser` that run on `profile`. Command lines are read
/// for those alone, not for every process on the machine.
fn running_on<'a>(system: &'a mut System, browser: &str, profile: &Path) -> Vec<&'a Process> {
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::new());
    let browsers: Vec<Pid> = system
        .processes()
        .iter()
        .filter(|(_, process)| process.name().eq_ignore_ascii_case(browser))
        .map(|(pid, _)| *pid)
        .collect();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&browsers),
        true,
        ProcessRefreshKind::new().with_cmd(UpdateKind::OnlyIfNotSet),
    );
    browsers
        .iter()
        .filter_map(|pid| system.process(*pid))
        .filter(|process| uses_profile(process.cmd(), profile))
        .collect()
}

/// WebView2 names the profile folder, or a folder in it, in the command line of
/// each of its processes.
fn uses_profile(args: &[OsString], profile: &Path) -> bool {
    args.iter()
        .filter_map(|arg| arg.to_str()?.strip_prefix("--user-data-dir="))
        .any(|dir| std::fs::canonicalize(dir).is_ok_and(|dir| dir.starts_with(profile)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, ExitStatus, Stdio};
    use std::thread::JoinHandle;

    /// Not a test of its own: [`browser_on`] runs it in another process.
    #[test]
    #[ignore = "the stand-in browser of the tests below"]
    fn stand_in_browser() {
        let seconds = std::env::var("STAND_IN_SECONDS").map_or(0, |value| value.parse().unwrap());
        std::thread::sleep(Duration::from_secs(seconds));
    }

    /// Run this test executable for `seconds` with a browser's command line on
    /// `profile`. The handle gives its exit status once it is gone.
    fn browser_on(profile: &Path, seconds: u64) -> JoinHandle<ExitStatus> {
        let dir = profile.join("EBWebView");
        std::fs::create_dir_all(&dir).unwrap();
        let (_crate, stand_in) = concat!(module_path!(), "::stand_in_browser")
            .split_once("::")
            .unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", stand_in, "--"])
            .arg(format!("--user-data-dir={}", dir.display()))
            .env("STAND_IN_SECONDS", seconds.to_string())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::spawn(move || child.wait().unwrap())
    }

    /// The name this test executable, and so a stand-in, runs under.
    fn own_name() -> String {
        let pid = sysinfo::get_current_pid().unwrap();
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::new(),
        );
        system
            .process(pid)
            .unwrap()
            .name()
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn a_hung_browser_is_ended_and_one_on_another_profile_is_not() {
        let hung = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let hung_exit = browser_on(hung.path(), 60);
        let other_exit = browser_on(other.path(), 5);

        free(&own_name(), hung.path(), Duration::ZERO);
        assert!(!hung_exit.join().unwrap().success(), "it must be ended");
        assert!(
            other_exit.join().unwrap().success(),
            "it must exit by itself"
        );
    }

    #[test]
    fn a_browser_that_is_shutting_down_is_left_to_finish() {
        let profile = tempfile::tempdir().unwrap();
        let exit = browser_on(profile.path(), 1);

        free(&own_name(), profile.path(), Duration::from_secs(60));
        assert!(exit.join().unwrap().success(), "it must exit by itself");
    }
}
