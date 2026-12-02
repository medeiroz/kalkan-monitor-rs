//! Updates from GitHub releases.
//!
//! The tray process only owns a timer (`launcher`). When it fires it starts a
//! short-lived `kalkan-monitor --update`, which asks GitHub for the latest
//! release. What happens next depends on the platform:
//!
//! - **Windows**: checks the SHA-256 of the installer and runs it silently (or
//!   asks first, depending on the options). WinHTTP and CNG are loaded by that
//!   process only (delay-load, see build.rs). Same design as
//!   mchose-v9-pro-audio-switcher.
//! - **Linux and macOS**: there is no installer to run (a `.deb` needs root, a
//!   `.dmg` is dragged by hand), so it only *tells* the person and offers to
//!   open the release page. The query goes through the system's `curl` and the
//!   dialogs come from `osascript` / `zenity` / `kdialog` (`http_curl`,
//!   `popup_unix`): no TLS stack and no extra crate.

#[cfg(windows)]
mod hash;
#[cfg(windows)]
mod http;
#[cfg(not(windows))]
#[path = "http_curl.rs"]
mod http;
#[cfg(windows)]
mod install;
pub mod launcher;
pub mod options;
#[cfg(windows)]
mod popup;
#[cfg(not(windows))]
#[path = "popup_unix.rs"]
mod popup;
pub mod release;
pub mod schedule;

/// Exit code of `--update` that asks the tray to try again in an hour.
pub const EXIT_RETRY: i32 = 2;

/// The version to compare against, and whether the daily schedule is skipped.
/// Debug builds read `KALKAN_UPDATE_CURRENT` (e.g. `0.0.1`) so the offer can be
/// seen without a new release; release builds never do.
fn current_version() -> (Option<release::Version>, bool) {
    #[cfg(debug_assertions)]
    if let Some(version) = std::env::var("KALKAN_UPDATE_CURRENT").ok().and_then(|t| release::Version::parse(&t)) {
        return (Some(version), true);
    }
    (release::current(), false)
}

/// Whether this build can look for updates: a release build (it knows its
/// version), or a debug build told one through `KALKAN_UPDATE_CURRENT`.
pub fn can_check() -> bool {
    current_version().0.is_some()
}

/// Whether a new release can be installed by the program itself (the Windows
/// installer); elsewhere it only tells the person.
pub const INSTALLS: bool = cfg!(windows);

/// Appends a line to `update.log` next to the settings. Best effort: the log
/// never fails an update, and it restarts when it passes 64 KiB.
pub fn log_line(text: &str) {
    use std::io::Write;
    let dir = options::app_dir();
    let path = dir.join("update.log");
    let _ = std::fs::create_dir_all(&dir);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 64 * 1024) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "{} {text}", schedule::unix_now());
    }
}

pub use process::run_if_requested;

mod process {
    use anyhow::Result;

    use super::options::{self, Options};
    use super::release::{parse_release, Release, Version, RELEASE_API};
    use super::schedule::{unix_now, State};
    #[cfg(windows)]
    use super::install;
    use super::{can_check, current_version, http, log_line, popup, EXIT_RETRY};

    /// The largest release document we read; a real one is a few KiB.
    const MAX_RELEASE_JSON: usize = 1024 * 1024;

    /// Held while an `--update` runs, so two never run at once.
    #[cfg(windows)]
    struct Claim(windows::Win32::Foundation::HANDLE);

    #[cfg(windows)]
    impl Drop for Claim {
        fn drop(&mut self) {
            // SAFETY: closed once, here.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.0) };
        }
    }

    #[cfg(windows)]
    fn claim() -> Option<Claim> {
        use windows::core::w;
        use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows::Win32::System::Threading::CreateMutexW;

        // SAFETY: constant name; default security; initially owned.
        let handle = unsafe { CreateMutexW(None, true, w!("Local\\KalkanMonitor.Update")) }.ok()?;
        // SAFETY: reads the thread's last error right after the call above.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: the handle is valid and not used again.
            let _ = unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Claim(handle))
    }

    /// Held while an `--update` runs: an advisory lock on `update.lock`, which
    /// the system drops when the process ends, so it is never left stale.
    #[cfg(not(windows))]
    struct Claim(#[allow(dead_code)] std::fs::File);

    #[cfg(not(windows))]
    fn claim() -> Option<Claim> {
        use std::fs::{self, OpenOptions, TryLockError};

        let dir = options::app_dir();
        let _ = fs::create_dir_all(&dir);
        let file = OpenOptions::new().create(true).append(true).open(dir.join("update.lock")).ok()?;
        match file.try_lock() {
            Ok(()) => Some(Claim(file)),
            Err(TryLockError::WouldBlock) => None,
            // A file system without locks: better to go on than never update.
            Err(TryLockError::Error(_)) => Some(Claim(file)),
        }
    }

    /// Whether to ask GitHub now: only a build that knows its version, with
    /// "Check for updates" on, on a day the schedule says is due.
    pub(super) fn should_check(options: &Options, state: &State, current: Option<Version>, now: u64) -> bool {
        current.is_some() && options.check_updates && state.due(now)
    }

    /// The release, only when its version is greater than `current`.
    pub(super) fn newer(release: Option<Release>, current: Version) -> Option<Release> {
        release.filter(|r| r.version > current)
    }

    /// Counts the failure; asks for a retry only while attempts remain today.
    pub(super) fn exit_code_after_failure(state: &mut State, now: u64) -> i32 {
        if state.failed(now) {
            EXIT_RETRY
        } else {
            0
        }
    }

    /// Asks GitHub for the latest stable release; `None` when it has no
    /// installer we would accept.
    fn fetch_latest() -> Result<Option<Release>> {
        parse_release(&http::get(RELEASE_API, MAX_RELEASE_JSON)?)
    }

    /// What a manual check found.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Manual {
        UpToDate,
        Offer(Release),
        Failed(String),
    }

    pub(super) fn manual_outcome(fetched: Result<Option<Release>>, current: Version) -> Manual {
        match fetched {
            Ok(release) => newer(release, current).map_or(Manual::UpToDate, Manual::Offer),
            Err(e) => Manual::Failed(format!("{e:#}")),
        }
    }

    /// Handles `--update` / `--update --now` when it is the command line, and
    /// returns the exit code. Must run before the single-instance check and the
    /// elevation: this process is not the app.
    pub fn run_if_requested() -> Option<i32> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().map(String::as_str) != Some("--update") {
            return None;
        }
        let now = args.iter().any(|a| a == "--now");
        let result = if now { run_now() } else { run() };
        Some(result.unwrap_or_else(|e| {
            log_line(&format!("update failed: {e:#}"));
            1
        }))
    }

    /// The daily check: `EXIT_RETRY` after a failure that may be retried
    /// today, 0 otherwise.
    fn run() -> Result<i32> {
        let Some(_claim) = claim() else {
            return Ok(0);
        };
        let dir = options::app_dir();
        #[cfg(windows)]
        install::clean_leftovers(&std::env::temp_dir());

        let opts = options::load_options(&dir);
        let mut state = options::load_state(&dir);
        let now = unix_now();
        let (current, forced) = current_version();
        // Forced runs ignore the calendar and leave the state file alone, so
        // they never delay the check of the installed program.
        let always_due = State::default();
        let schedule = if forced { &always_due } else { &state };
        let Some(current) = current.filter(|_| should_check(&opts, schedule, current, now)) else {
            return Ok(0);
        };

        log_line("checking for updates");
        match check(&dir, &opts, &mut state, forced, current, now) {
            Ok(()) => Ok(0),
            Err(e) => {
                log_line(&format!("update failed: {e:#}"));
                let code = exit_code_after_failure(&mut state, now);
                if !forced {
                    save(&dir, &state);
                }
                Ok(code)
            }
        }
    }

    /// `--update --now`, from the window's "Check now" button. Unlike the daily
    /// check it ignores the schedule and the options, never installs unattended
    /// and always answers in a message box.
    fn run_now() -> Result<i32> {
        let Some(_claim) = claim() else {
            popup::show_message("An update check is already running.");
            return Ok(0);
        };
        if !can_check() {
            return Ok(0);
        }
        let (Some(current), forced) = current_version() else {
            return Ok(0);
        };
        let dir = options::app_dir();
        #[cfg(windows)]
        install::clean_leftovers(&std::env::temp_dir());
        log_line("checking for updates (manual)");
        let mut state = options::load_state(&dir);
        let now = unix_now();
        match manual_outcome(fetch_latest(), current) {
            Manual::UpToDate => {
                record_check(&dir, &mut state, !forced, now);
                popup::show_message(&format!("Kalkan Monitor {current} is up to date."));
            }
            Manual::Offer(release) => {
                log_line(&format!("found version {}", release.version));
                record_check(&dir, &mut state, !forced, now);
                offer(&release, current)?;
            }
            Manual::Failed(error) => {
                log_line(&format!("update failed: {error}"));
                popup::show_message(&format!("Could not check for updates:\n{error}"));
            }
        }
        Ok(0)
    }

    /// Asks GitHub and acts on the answer. A successful check is recorded (saved
    /// unless `forced`), except that a silent install records it only once the
    /// installer started, so a failed download or verification does not use up
    /// the day.
    fn check(dir: &std::path::Path, opts: &Options, state: &mut State, forced: bool, current: Version, now: u64) -> Result<()> {
        let Some(release) = newer(fetch_latest()?, current) else {
            record_check(dir, state, !forced, now);
            return Ok(());
        };
        log_line(&format!("found version {}", release.version));

        // Windows only: without a checksum nothing is installed unattended, the
        // popup then offers only the release page. A forced debug run only ever
        // shows it. Elsewhere there is nothing to install, only to tell.
        #[cfg(windows)]
        if !forced && opts.check_updates && opts.auto_update && release.sha256.is_some() {
            log_line(&format!("downloading {}", release.url));
            install::install(&release)?;
            log_line("installer started");
            record_check(dir, state, !forced, now);
            return Ok(());
        }
        #[cfg(not(windows))]
        let _ = opts;

        record_check(dir, state, !forced, now);
        offer(&release, current)
    }

    /// Shows the offer and acts on the answer.
    fn offer(release: &Release, current: Version) -> Result<()> {
        match popup::offer(release, current) {
            #[cfg(windows)]
            popup::Offer::Install => {
                log_line(&format!("downloading {}", release.url));
                install::install(release).inspect_err(|e| {
                    log_line(&format!("update failed: {e:#}"));
                    popup::show_message(&format!("The update failed:\n{e:#}"));
                })?;
                log_line("installer started");
            }
            popup::Offer::OpenPage => {
                if !popup::open_release_page(release) {
                    log_line("could not open the release page");
                }
            }
            popup::Offer::Later => {}
        }
        Ok(())
    }

    fn record_check(dir: &std::path::Path, state: &mut State, persist: bool, now: u64) {
        state.checked(now);
        if persist {
            save(dir, state);
        }
    }

    /// Saves the state file; a failure is only logged, as the check went on.
    fn save(dir: &std::path::Path, state: &State) {
        if let Err(e) = options::save_state(dir, state) {
            log_line(&format!("{e:#}"));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::update::schedule::{DAY, MAX_FAILURES};

        /// Midnight of an arbitrary day, so "same day" arithmetic is exact.
        const T: u64 = 20_000 * DAY;

        fn release(version: Version) -> Release {
            Release { version, url: "https://example.invalid/setup.exe".to_string(), size: 1, sha256: None }
        }

        #[test]
        fn should_check_needs_a_release_build_the_option_and_a_due_day() {
            let on = Options::default();
            let off = Options { check_updates: false, ..Options::default() };
            let current = Some(Version(0, 1, 2));
            let fresh = State::default();
            let mut checked = State::default();
            checked.checked(T);

            assert!(should_check(&on, &fresh, current, T));
            assert!(!should_check(&on, &fresh, None, T), "local build");
            assert!(!should_check(&off, &fresh, current, T), "option off");
            assert!(!should_check(&on, &checked, current, T + DAY - 1), "checked today");
            assert!(should_check(&on, &checked, current, T + DAY));
        }

        #[test]
        fn only_a_greater_version_is_newer() {
            let current = Version(0, 1, 9);
            assert_eq!(newer(None, current), None);
            assert_eq!(newer(Some(release(Version(0, 1, 9))), current), None);
            assert_eq!(newer(Some(release(Version(0, 1, 8))), current), None);
            assert_eq!(newer(Some(release(Version(0, 0, 99))), current), None);
            assert_eq!(newer(Some(release(Version(0, 1, 10))), current), Some(release(Version(0, 1, 10))));
            assert_eq!(newer(Some(release(Version(1, 0, 0))), current), Some(release(Version(1, 0, 0))));
        }

        #[test]
        fn a_manual_check_reports_up_to_date_an_offer_or_a_failure() {
            let current = Version(0, 1, 9);
            assert_eq!(manual_outcome(Ok(None), current), Manual::UpToDate);
            assert_eq!(manual_outcome(Ok(Some(release(Version(0, 1, 9)))), current), Manual::UpToDate);
            assert_eq!(manual_outcome(Ok(Some(release(Version(0, 1, 8)))), current), Manual::UpToDate);
            assert_eq!(
                manual_outcome(Ok(Some(release(Version(0, 1, 10)))), current),
                Manual::Offer(release(Version(0, 1, 10)))
            );
            match manual_outcome(Err(anyhow::anyhow!("offline")), current) {
                Manual::Failed(text) => assert!(text.contains("offline"), "{text}"),
                other => panic!("expected a failure, got {other:?}"),
            }
        }

        #[test]
        fn a_failure_asks_for_a_retry_only_while_attempts_remain() {
            let mut state = State::default();
            for attempt in 1..MAX_FAILURES {
                assert_eq!(exit_code_after_failure(&mut state, T + attempt as u64), EXIT_RETRY);
            }
            assert_eq!(exit_code_after_failure(&mut state, T + 100), 0);
            assert_eq!(state.failures, MAX_FAILURES);
            // A new day starts a new tally.
            assert_eq!(exit_code_after_failure(&mut state, T + DAY), EXIT_RETRY);
            assert_eq!(state.failures, 1);
        }

        #[test]
        fn a_second_update_cannot_claim_the_mutex() {
            let first = claim();
            assert!(first.is_some());
            assert!(claim().is_none(), "the second one stands down");
            drop(first);
            assert!(claim().is_some(), "released on drop");
        }
    }
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::PathBuf;

    /// A scratch directory under the system temp dir, removed on drop.
    pub struct TempDir(pub PathBuf);

    impl TempDir {
        pub fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("kalkan-test-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
