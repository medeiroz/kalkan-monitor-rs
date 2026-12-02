//! The release query on Linux and macOS, through the system's `curl` (present
//! on macOS and on nearly every Linux desktop). No TLS stack in this program:
//! only the short-lived `--update` process runs it, never the tray.

use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};

fn user_agent() -> String {
    format!("kalkan-monitor/{}", option_env!("APP_VERSION").unwrap_or("dev"))
}

/// The arguments of the request: https only (also after a redirect), a hard
/// time limit, and a size limit enforced by curl itself.
fn curl_args(url: &str, max_bytes: usize) -> Vec<String> {
    [
        "--silent",
        "--show-error",
        "--fail",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        "30",
        "--max-filesize",
    ]
    .into_iter()
    .map(String::from)
    .chain([
        max_bytes.to_string(),
        "--user-agent".into(),
        user_agent(),
        "--header".into(),
        "Accept: application/vnd.github+json".into(),
        url.into(),
    ])
    .collect()
}

/// Fetches `url` (with `Accept: application/vnd.github+json`) and returns the
/// body, failing if it would exceed `max_bytes`.
pub fn get(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    if !url.starts_with("https://") {
        bail!("not an https URL");
    }
    let output = Command::new("curl")
        .args(curl_args(url, max_bytes))
        .stdin(Stdio::null())
        .output()
        .context("running curl (is it installed?)")?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        bail!("fetching {url}: curl {}: {}", output.status, why.trim());
    }
    if output.stdout.len() > max_bytes {
        bail!("fetching {url}: response too large");
    }
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::release::{parse_release, RELEASE_API};

    #[test]
    fn the_request_is_https_only_and_bounded() {
        let args = curl_args("https://api.github.com/x", 1024);
        let at = |flag: &str| args.iter().position(|a| a == flag).unwrap();
        assert_eq!(args[at("--proto") + 1], "=https");
        assert_eq!(args[at("--proto-redir") + 1], "=https");
        assert_eq!(args[at("--max-filesize") + 1], "1024");
        assert_eq!(args.last().unwrap(), "https://api.github.com/x");
    }

    #[test]
    fn a_non_https_url_is_refused_before_running_anything() {
        assert!(get("http://api.github.com/x", 10).unwrap_err().to_string().contains("https"));
        assert!(get("file:///etc/passwd", 10).is_err());
    }

    #[test]
    #[ignore = "needs network and curl"]
    fn the_real_release_api_answers() {
        let body = get(RELEASE_API, 1 << 20).unwrap();
        assert!(matches!(parse_release(&body), Ok(Some(_))));
    }
}
