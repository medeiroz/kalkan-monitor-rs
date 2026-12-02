//! Downloads the installer of a release, checks it against what the release
//! announced and starts it.

use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

use super::release::{Release, Version};
use super::{hash, http};

/// Every installer file name starts with this; `clean_leftovers` relies on it.
const PREFIX: &str = "KalkanMonitor-Setup-";
const SUFFIX: &str = ".exe";

/// The largest installer we accept, announced size included (a real one is ~32 MB).
const MAX_SIZE: u64 = 128 * 1024 * 1024;

/// What the installer is started with: no windows, no restart of Windows, and
/// the app is launched again when it finishes.
pub const INSTALLER_ARGS: [&str; 4] = ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1"];

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// `%TEMP%\KalkanMonitor-Setup-<version>.exe`.
pub fn installer_path(version: Version) -> PathBuf {
    std::env::temp_dir().join(format!("{PREFIX}{version}{SUFFIX}"))
}

/// Succeeds only when the file has exactly the announced size and the announced
/// SHA-256. A release without a digest cannot be verified, so it fails.
pub fn verify(path: &Path, release: &Release) -> Result<()> {
    let len = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?.len();
    // A real installer is never empty, so an announced size of 0 never matches.
    if len == 0 || len != release.size {
        bail!("the downloaded installer has the wrong size");
    }
    let Some(expected) = release.sha256 else {
        bail!("the release has no SHA-256 to check the installer against");
    };
    if hash::sha256_file(path)? != expected {
        bail!("the downloaded installer does not match its SHA-256");
    }
    Ok(())
}

/// Deletes the installers of earlier updates from `dir`; every other file stays.
pub fn clean_leftovers(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(PREFIX) && name.ends_with(SUFFIX) && entry.path().is_file() {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Downloads the installer, verifies it and starts it without waiting: the
/// installer kills this process, so it must not be our child in any way that
/// dies with us. A file that fails verification is deleted and never run.
pub fn install(release: &Release) -> Result<()> {
    if release.size == 0 || release.size > MAX_SIZE {
        bail!("the announced installer size is not acceptable");
    }
    let path = installer_path(release.version);
    http::download(&release.url, &path, &mut |_, _| {})?;
    verify_or_delete(&path, release)?;
    run_installer(&path)
}

/// `verify`, deleting the file when it fails so it can never be run; the
/// error is verify's, whether or not the delete worked.
fn verify_or_delete(path: &Path, release: &Release) -> Result<()> {
    let result = verify(path, release);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

fn run_installer(path: &Path) -> Result<()> {
    let mut command = Command::new(path);
    command.args(INSTALLER_ARGS);
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    // Dropping the `Child` neither waits for it nor kills it.
    command.spawn().with_context(|| format!("starting {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::testutil::TempDir;

    const CONTENT: &[u8] = b"pretend this is an installer";

    fn release(size: u64, sha256: Option<[u8; 32]>) -> Release {
        Release {
            version: Version(1, 2, 3),
            url: "https://example.invalid/setup.exe".to_string(),
            size,
            sha256,
        }
    }

    /// Writes `content` and returns the path with the hash of what is there.
    fn file_with(tmp: &TempDir, content: &[u8]) -> (PathBuf, [u8; 32]) {
        let path = tmp.0.join("setup.exe");
        fs::write(&path, content).unwrap();
        let digest = hash::sha256_file(&path).unwrap();
        (path, digest)
    }

    /// The whole error chain as text.
    fn why(result: Result<()>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    #[test]
    fn verify_accepts_the_matching_file() {
        let tmp = TempDir::new("install-ok");
        let (path, digest) = file_with(&tmp, CONTENT);
        verify(&path, &release(CONTENT.len() as u64, Some(digest))).unwrap();
    }

    #[test]
    fn verify_rejects_a_wrong_size_a_wrong_hash_and_a_missing_hash() {
        let tmp = TempDir::new("install-bad");
        let (path, digest) = file_with(&tmp, CONTENT);
        let size = CONTENT.len() as u64;

        assert!(why(verify(&path, &release(size + 1, Some(digest)))).contains("wrong size"));
        assert!(why(verify(&path, &release(0, Some(digest)))).contains("wrong size"));

        let mut other = digest;
        other[31] ^= 1;
        assert!(why(verify(&path, &release(size, Some(other)))).contains("does not match"));
        assert!(why(verify(&path, &release(size, None))).contains("no SHA-256"));
        assert!(why(verify(&tmp.0.join("nope.exe"), &release(size, Some(digest)))).contains("nope.exe"));
    }

    #[test]
    fn a_file_that_fails_verification_is_deleted_and_a_good_one_is_kept() {
        let tmp = TempDir::new("install-delete");
        let (path, mut digest) = file_with(&tmp, CONTENT);
        let size = CONTENT.len() as u64;
        verify_or_delete(&path, &release(size, Some(digest))).unwrap();
        assert!(path.exists());
        digest[0] ^= 1;
        assert!(why(verify_or_delete(&path, &release(size, Some(digest)))).contains("does not match"));
        assert!(!path.exists(), "the bad file is gone");
    }

    #[test]
    fn an_html_error_page_is_rejected() {
        let tmp = TempDir::new("install-html");
        let (path, _) = file_with(&tmp, b"<html><body>429 Too Many Requests</body></html>");
        assert!(verify(&path, &release(32_705_586, Some([0xab; 32]))).is_err());
    }

    #[test]
    fn clean_leftovers_removes_only_installers() {
        let tmp = TempDir::new("install-clean");
        let old = tmp.0.join("KalkanMonitor-Setup-0.1.0.exe");
        let new = tmp.0.join("KalkanMonitor-Setup-0.2.0.exe");
        let other = tmp.0.join("outro.txt");
        for file in [&old, &new, &other] {
            fs::write(file, b"x").unwrap();
        }
        clean_leftovers(&tmp.0);
        assert!(!old.exists());
        assert!(!new.exists());
        assert!(other.exists());
    }

    #[test]
    fn the_installer_args_and_path_are_the_ones_the_installer_expects() {
        assert_eq!(INSTALLER_ARGS, ["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/RELAUNCH=1"]);
        let path = installer_path(Version(1, 2, 3));
        assert_eq!(path.parent().unwrap(), std::env::temp_dir());
        assert_eq!(path.file_name().unwrap(), "KalkanMonitor-Setup-1.2.3.exe");
    }

    #[test]
    fn install_rejects_an_unacceptable_size_before_downloading() {
        for size in [0, MAX_SIZE + 1] {
            let err = why(install(&release(size, Some([0; 32]))));
            assert!(err.contains("not acceptable"), "{err}");
        }
    }
}
