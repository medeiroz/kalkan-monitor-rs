//! The questions and answers of the short-lived `--update` process, as plain
//! message boxes: no window toolkit, and the download is a few seconds.

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONINFORMATION, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MB_OK, SW_SHOWNORMAL,
};

use super::release::{release_page_url, Release, Version};

/// What the person chose.
#[derive(Debug, PartialEq, Eq)]
pub enum Offer {
    Install,
    Later,
    OpenPage,
}

/// Asks whether to install `release` (or, without a SHA-256 to check it
/// against, only whether to open its page).
pub fn offer(release: &Release, current: Version) -> Offer {
    let new = release.version;
    if release.sha256.is_some() {
        let text = format!(
            "Kalkan Monitor {new} is available (you have {current}).\n\n\
             Download and install it now? The app restarts when it finishes."
        );
        if ask(&text) {
            Offer::Install
        } else {
            Offer::Later
        }
    } else {
        let text = format!(
            "Kalkan Monitor {new} is available (you have {current}), but it was published without a \
             checksum, so it cannot be installed automatically.\n\nOpen the release page to download it?"
        );
        if ask(&text) {
            Offer::OpenPage
        } else {
            Offer::Later
        }
    }
}

fn ask(text: &str) -> bool {
    // SAFETY: both strings outlive the call; no owner window.
    let answer = unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            w!("Kalkan Monitor"),
            MB_YESNO | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST,
        )
    };
    answer == IDYES
}

/// A plain answer with one "OK" button.
pub fn show_message(text: &str) {
    // SAFETY: both strings outlive the call; no owner window.
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), w!("Kalkan Monitor"), MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST);
    }
}

/// Opens the page of `release` in the default browser.
pub fn open_release_page(release: &Release) -> bool {
    // SAFETY: the strings outlive the call; no owner window.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(release_page_url(release)),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 mean success.
    result.0 as isize > 32
}
