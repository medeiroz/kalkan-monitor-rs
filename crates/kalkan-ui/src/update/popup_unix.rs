//! The questions and answers of the `--update` process on Linux and macOS.
//! There is no installer to run here (a `.dmg` / `.deb` is installed by hand),
//! so the offer is only "open the release page". The dialogs come from the
//! system: `osascript` on macOS, `zenity` or `kdialog` on Linux, with a plain
//! notification (`notify-send`) when neither exists.

use std::process::{Command, Stdio};

use super::release::{release_page_url, Release, Version};

const TITLE: &str = "Kalkan Monitor";

/// What the person chose.
#[derive(Debug, PartialEq, Eq)]
pub enum Offer {
    OpenPage,
    Later,
}

fn offer_text(new: Version, current: Version) -> String {
    format!("Kalkan Monitor {new} is available (you have {current}).\n\nOpen the release page to download it?")
}

/// Asks whether to open the page of `release`.
pub fn offer(release: &Release, current: Version) -> Offer {
    let text = offer_text(release.version, current);
    match ask(&text) {
        Some(true) => Offer::OpenPage,
        Some(false) => Offer::Later,
        None => {
            // No dialog tool: the best that can be done is to say so.
            notify(&format!(
                "Kalkan Monitor {} is available (you have {current}): {}",
                release.version,
                release_page_url(release)
            ));
            Offer::Later
        }
    }
}

/// A plain answer with one "OK" button.
pub fn show_message(text: &str) {
    if !inform(text) {
        notify(text);
    }
}

/// Opens the page of `release` in the default browser.
pub fn open_release_page(release: &Release) -> bool {
    let url = release_page_url(release);
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    Command::new(opener)
        .arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// A string literal for AppleScript: backslash and quote escaped.
fn applescript_quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The AppleScript of a dialog with the given buttons; the last one is the
/// default.
fn applescript_dialog(text: &str, buttons: &[&str]) -> String {
    let list: Vec<String> = buttons.iter().map(|b| applescript_quote(b)).collect();
    format!(
        "display dialog {} with title {} buttons {{{}}} default button {}",
        applescript_quote(text),
        applescript_quote(TITLE),
        list.join(", "),
        applescript_quote(buttons[buttons.len() - 1]),
    )
}

/// Runs a dialog program and returns its output; `None` when it is not
/// installed (or cannot be started).
fn run(program: &str, args: &[&str]) -> Option<std::process::Output> {
    Command::new(program).args(args).stdin(Stdio::null()).output().ok()
}

/// A yes/no question. `None` when no dialog tool could be run.
fn ask(text: &str) -> Option<bool> {
    if cfg!(target_os = "macos") {
        let script = applescript_dialog(text, &["Later", "Open release page"]);
        let out = run("osascript", &["-e", &script])?;
        // Closing the dialog or pressing Later is not an error worth reporting.
        return Some(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("Open release page"));
    }
    if let Some(out) = run(
        "zenity",
        &["--question", "--title", TITLE, "--text", text, "--ok-label", "Open release page", "--cancel-label", "Later"],
    ) {
        return Some(out.status.success());
    }
    let out = run(
        "kdialog",
        &["--title", TITLE, "--yes-label", "Open release page", "--no-label", "Later", "--yesno", text],
    )?;
    Some(out.status.success())
}

/// A message with one button; whether a dialog tool could be run.
fn inform(text: &str) -> bool {
    if cfg!(target_os = "macos") {
        return run("osascript", &["-e", &applescript_dialog(text, &["OK"])]).is_some();
    }
    run("zenity", &["--info", "--title", TITLE, "--text", text]).is_some()
        || run("kdialog", &["--title", TITLE, "--msgbox", text]).is_some()
}

/// Last resort: a desktop notification, or nothing (the answer is in the log).
fn notify(text: &str) {
    let _ = run("notify-send", &[TITLE, text]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applescript_strings_are_escaped() {
        assert_eq!(applescript_quote("plain"), "\"plain\"");
        assert_eq!(applescript_quote(r#"a "b" \c"#), r#""a \"b\" \\c""#);
    }

    #[test]
    fn the_dialog_script_has_the_buttons_and_the_last_is_the_default() {
        let script = applescript_dialog("Hi", &["Later", "Open release page"]);
        assert!(script.starts_with("display dialog \"Hi\" with title \"Kalkan Monitor\""), "{script}");
        assert!(script.contains("buttons {\"Later\", \"Open release page\"}"), "{script}");
        assert!(script.ends_with("default button \"Open release page\""), "{script}");
    }

    #[test]
    fn the_offer_names_both_versions() {
        let text = offer_text(Version(0, 1, 16), Version(0, 1, 15));
        assert!(text.contains("0.1.16") && text.contains("0.1.15"), "{text}");
    }
}
