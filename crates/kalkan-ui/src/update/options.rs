//! The two update files, next to `settings.json` in `%APPDATA%\KalkanMonitor`:
//!
//! - `update-options.json`: what the user chose (written by the window);
//! - `update-state.json`: when GitHub was last asked (written by `--update`).
//!
//! Two files, two writers. A missing, empty or corrupt file means the defaults;
//! saves go through a temporary file and a rename, so a crash never leaves a
//! half-written file behind.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::schedule::State;

const OPTIONS_FILE: &str = "update-options.json";
const STATE_FILE: &str = "update-state.json";

/// The user's choices. Both default to on.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(default)]
pub struct Options {
    /// Ask GitHub once a day.
    pub check_updates: bool,
    /// With `check_updates`: install a newer release without asking.
    pub auto_update: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { check_updates: true, auto_update: true }
    }
}

/// `%APPDATA%\KalkanMonitor` (where `settings.json` lives).
pub fn app_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(std::env::temp_dir).join("KalkanMonitor")
}

fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn save<T: Serialize>(dir: &Path, file: &str, value: &T) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(file);
    let tmp = dir.join(format!("{file}.tmp"));
    fs::write(&tmp, serde_json::to_vec_pretty(value)?).with_context(|| format!("writing {}", tmp.display()))?;
    fs::rename(&tmp, &path).with_context(|| format!("replacing {}", path.display()))
}

pub fn load_options(dir: &Path) -> Options {
    load(&dir.join(OPTIONS_FILE))
}

pub fn save_options(dir: &Path, options: &Options) -> Result<()> {
    save(dir, OPTIONS_FILE, options)
}

pub fn load_state(dir: &Path) -> State {
    load(&dir.join(STATE_FILE))
}

pub fn save_state(dir: &Path, state: &State) -> Result<()> {
    save(dir, STATE_FILE, state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::testutil::TempDir;

    const JUNK: [&str; 5] = ["", "{", "null", "[]", "\"text\""];

    #[test]
    fn missing_empty_or_corrupt_options_are_the_defaults() {
        let tmp = TempDir::new("options-junk");
        assert_eq!(load_options(&tmp.0), Options::default());
        for junk in JUNK.into_iter().chain([r#"{"check_updates":"sim"}"#]) {
            fs::write(tmp.0.join(OPTIONS_FILE), junk).unwrap();
            assert_eq!(load_options(&tmp.0), Options::default(), "{junk}");
        }
    }

    #[test]
    fn missing_empty_or_corrupt_state_is_the_default() {
        let tmp = TempDir::new("state-junk");
        assert_eq!(load_state(&tmp.0), State::default());
        for junk in JUNK.into_iter().chain([r#"{"last_check":-1}"#]) {
            fs::write(tmp.0.join(STATE_FILE), junk).unwrap();
            assert_eq!(load_state(&tmp.0), State::default(), "{junk}");
        }
    }

    #[test]
    fn both_options_default_to_on_and_a_partial_file_keeps_the_rest() {
        let tmp = TempDir::new("options-defaults");
        fs::write(tmp.0.join(OPTIONS_FILE), "{}").unwrap();
        assert_eq!(load_options(&tmp.0), Options { check_updates: true, auto_update: true });
        fs::write(tmp.0.join(OPTIONS_FILE), r#"{"auto_update":false}"#).unwrap();
        assert_eq!(load_options(&tmp.0), Options { check_updates: true, auto_update: false });
    }

    #[test]
    fn options_and_state_round_trip() {
        let tmp = TempDir::new("options-roundtrip");
        // The directory is created on the first save.
        let dir = tmp.0.join("nested");
        let options = Options { check_updates: false, auto_update: false };
        save_options(&dir, &options).unwrap();
        assert_eq!(load_options(&dir), options);
        let state = State { last_check: 123, failures: 2, failures_day: 7 };
        save_state(&dir, &state).unwrap();
        assert_eq!(load_state(&dir), state);
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }
}
