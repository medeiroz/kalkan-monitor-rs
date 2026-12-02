//! Starts the `--update` process from the tray: a few minutes after start, then
//! once a day, and again an hour after a failure that asked for a retry. It
//! adds no thread and no polling: the schedule is one Slint timer (the event
//! loop is already there), and a second one runs only while a child does.

use std::cell::{Cell, RefCell};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::Duration;

use slint::{Timer, TimerMode};

use super::schedule;
use super::{log_line, EXIT_RETRY};

/// From the tray's start (or the option being turned on) to the first check.
pub const FIRST_DELAY: Duration = Duration::from_secs(5 * 60);
/// The margin in `PERIOD`, in seconds: ten minutes.
const PERIOD_MARGIN: u64 = 10 * 60;
/// Between two checks: a day plus a margin. `--update` skips a check less
/// than a full day old, and it records the check a few seconds after the timer
/// fired; exactly a day later it would find the day not quite over and the
/// next try would be another day away.
pub const PERIOD: Duration = Duration::from_secs(schedule::DAY + PERIOD_MARGIN);
/// After a failed check that may be retried today.
pub const RETRY: Duration = Duration::from_secs(60 * 60);
/// How often a running child is looked at (only while there is one).
const WATCH: Duration = Duration::from_secs(3);

/// The delay before trying again, for the exit code of `--update` (`None`
/// when it gave none): only `EXIT_RETRY` asks for one.
pub fn retry_delay(code: Option<i32>) -> Option<Duration> {
    (code == Some(EXIT_RETRY)).then_some(RETRY)
}

pub struct Launcher {
    timer: Timer,
    watch: Timer,
    enabled: Cell<bool>,
    /// The running `--update`, until the watch sees it exit. Never killed: it
    /// may be in the middle of an install.
    child: RefCell<Option<Child>>,
}

impl Launcher {
    pub fn new() -> Rc<Launcher> {
        Rc::new(Launcher {
            timer: Timer::default(),
            watch: Timer::default(),
            enabled: Cell::new(false),
            child: RefCell::new(None),
        })
    }

    /// Turning on arms the first check; turning off cancels the timer. A
    /// running `--update` is left to finish either way.
    pub fn set_enabled(self: &Rc<Self>, on: bool) {
        if on && !self.enabled.get() {
            self.arm(FIRST_DELAY);
        } else if !on && self.enabled.get() {
            self.timer.stop();
        }
        self.enabled.set(on);
    }

    /// The window's "Check now": a manual check that answers in a dialog. Not
    /// tracked: it never asks for a retry, and a second one finds the `--update`
    /// lock taken and says so. A short-lived thread reaps it (no zombie on Unix).
    pub fn check_now(&self) {
        match spawn(&["--update", "--now"]) {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => log_line(&format!("could not start the update check: {e}")),
        }
    }

    fn arm(self: &Rc<Self>, after: Duration) {
        let weak = Rc::downgrade(self);
        self.timer.start(TimerMode::SingleShot, after, move || {
            if let Some(launcher) = weak.upgrade() {
                launcher.fire();
            }
        });
    }

    fn fire(self: &Rc<Self>) {
        if !self.enabled.get() {
            return;
        }
        self.arm(PERIOD);
        if self.child_running() {
            return;
        }
        match spawn(&["--update"]) {
            Ok(child) => {
                *self.child.borrow_mut() = Some(child);
                let weak = Rc::downgrade(self);
                self.watch.start(TimerMode::Repeated, WATCH, move || {
                    if let Some(launcher) = weak.upgrade() {
                        launcher.child_exited();
                    }
                });
            }
            Err(e) => log_line(&format!("could not start the update check: {e}")),
        }
    }

    fn child_running(&self) -> bool {
        match &mut *self.child.borrow_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Called by the watch: when the child is done, stops watching and, if it
    /// asked for a retry, arms the timer for it.
    fn child_exited(self: &Rc<Self>) {
        let status = match &mut *self.child.borrow_mut() {
            Some(child) => match child.try_wait() {
                Ok(None) => return,
                Ok(Some(status)) => Some(status),
                Err(_) => None,
            },
            None => None,
        };
        self.child.borrow_mut().take();
        self.watch.stop();
        if let Some(delay) = retry_delay(status.and_then(|s| s.code())) {
            if self.enabled.get() {
                self.arm(delay);
            }
        }
    }
}

fn spawn(args: &[&str]) -> std::io::Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(args).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_retry_exit_code_rearms_the_timer() {
        assert_eq!(retry_delay(Some(0)), None);
        assert_eq!(retry_delay(Some(1)), None);
        assert_eq!(retry_delay(None), None);
        assert_eq!(retry_delay(Some(EXIT_RETRY)), Some(RETRY));
    }

    #[test]
    fn the_first_delay_and_the_retry_are_five_minutes_and_an_hour() {
        assert_eq!(FIRST_DELAY, Duration::from_secs(300));
        assert_eq!(RETRY, Duration::from_secs(3_600));
    }

    #[test]
    fn the_period_is_a_little_longer_than_the_day_update_waits_for() {
        let day = Duration::from_secs(schedule::DAY);
        assert!(PERIOD > day, "a timer firing a moment early would skip a whole day");
        assert!(PERIOD - day >= Duration::from_secs(5 * 60), "margin of at least a few minutes");
        assert!(PERIOD - day <= Duration::from_secs(60 * 60), "still about once a day");
    }
}
