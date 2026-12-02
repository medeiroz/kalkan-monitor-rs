//! Version numbers and the GitHub "latest release" document. Pure logic: no
//! network and no files.

use anyhow::Context;
use serde::Deserialize;
use std::fmt;

/// Where the newest stable release is published.
pub const RELEASE_API: &str = "https://api.github.com/repos/medeiroz/kalkan-monitor-rs/releases/latest";

/// Every installer URL must start with this, followed by `<tag>/<asset name>`.
pub const DOWNLOAD_PREFIX: &str = "https://github.com/medeiroz/kalkan-monitor-rs/releases/download/";

/// `major.minor.patch`; the derived order compares field by field, so
/// `0.1.10 > 0.1.9`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// Accepts `1.2.3` and `v1.2.3`; anything else (two parts, four parts,
    /// signs, suffixes, empty text) is `None`.
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.strip_prefix('v').unwrap_or(text);
        let mut parts = text.split('.').map(|part| {
            // `u32::from_str` also takes a leading `+`; we want digits only.
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            part.parse::<u32>().ok()
        });
        let version = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// The version of this build. Only release builds know it (`build.rs` sets
/// `APP_VERSION`); a local build, or an empty value, gives `None` and the
/// updater stays off.
pub fn current() -> Option<Version> {
    option_env!("APP_VERSION").and_then(Version::parse)
}

/// The version to show in the window: the release number, or the one in
/// Cargo.toml marked as a local build.
pub fn version_text(current: Option<Version>) -> String {
    match current {
        Some(version) => version.to_string(),
        None => format!("{} (dev)", env!("CARGO_PKG_VERSION")),
    }
}

/// A stable release with an installer we are willing to download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub url: String,
    pub size: u64,
    /// From the asset's `digest` field; `None` when absent or malformed.
    pub sha256: Option<[u8; 32]>,
}

/// The page of a release, for when it cannot be installed unattended.
pub fn release_page_url(release: &Release) -> String {
    format!("https://github.com/medeiroz/kalkan-monitor-rs/releases/tag/v{}", release.version)
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ReleaseDoc {
    tag_name: Option<String>,
    draft: bool,
    prerelease: bool,
    assets: Vec<AssetDoc>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct AssetDoc {
    name: String,
    size: u64,
    digest: Option<String>,
    browser_download_url: String,
}

/// Reads the body of `RELEASE_API`.
///
/// `Err`: not JSON, or no `tag_name` (what an API error body looks like).
/// `Ok(None)`: a release we must not install: draft, prerelease, a tag that is
/// not `X.Y.Z`, no matching installer asset, or a download URL that is not
/// exactly `DOWNLOAD_PREFIX + tag + "/" + asset name`.
pub fn parse_release(json: &[u8]) -> anyhow::Result<Option<Release>> {
    parse_with(json, &|version| asset_name_for(std::env::consts::OS, version))
}

/// The file the release workflow publishes for an OS (`std::env::consts::OS`):
/// the installer on Windows, the `.dmg` on macOS and the `.deb` on Linux.
pub fn asset_name_for(os: &str, version: Version) -> String {
    match os {
        "windows" => format!("KalkanMonitor-Setup-{version}.exe"),
        "macos" => format!("KalkanMonitor-{version}.dmg"),
        _ => format!("kalkan-monitor_{version}_amd64.deb"),
    }
}

fn parse_with(json: &[u8], asset_name: &dyn Fn(Version) -> String) -> anyhow::Result<Option<Release>> {
    let doc: ReleaseDoc = serde_json::from_slice(json).context("invalid release JSON")?;
    let tag = doc.tag_name.context("release JSON has no tag_name")?;
    if doc.draft || doc.prerelease {
        return Ok(None);
    }
    let Some(version) = Version::parse(&tag) else {
        return Ok(None);
    };
    let name = asset_name(version);
    let Some(asset) = doc.assets.into_iter().find(|a| a.name == name) else {
        return Ok(None);
    };
    if asset.browser_download_url != format!("{DOWNLOAD_PREFIX}{tag}/{name}") {
        return Ok(None);
    }
    Ok(Some(Release {
        version,
        url: asset.browser_download_url,
        size: asset.size,
        sha256: asset.digest.as_deref().and_then(parse_digest),
    }))
}

/// `sha256:` followed by exactly 64 hex digits.
fn parse_digest(digest: &str) -> Option<[u8; 32]> {
    let hex = digest.strip_prefix("sha256:")?.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let nibble = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = nibble(hex[2 * i])? << 4 | nibble(hex[2 * i + 1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Shape of `GET /repos/.../releases/latest`, trimmed to the fields we read.
    const RELEASE: &str = r#"{
        "tag_name": "v0.1.15",
        "name": "Kalkan Monitor v0.1.15",
        "draft": false,
        "prerelease": false,
        "assets": [
            {
                "name": "KalkanMonitor-Setup-0.1.15.exe",
                "state": "uploaded",
                "size": 32705586,
                "digest": "sha256:ada71926e405956c75a5a2e5cbb6ca4345207241c1aae45b636b8a8a0a49a6ca",
                "browser_download_url": "https://github.com/medeiroz/kalkan-monitor-rs/releases/download/v0.1.15/KalkanMonitor-Setup-0.1.15.exe"
            }
        ]
    }"#;

    /// The Windows document above, whatever OS the tests run on.
    fn parse(json: &str) -> anyhow::Result<Option<Release>> {
        parse_with(json.as_bytes(), &|v| asset_name_for("windows", v))
    }

    #[test]
    fn each_os_looks_for_the_asset_the_workflow_publishes() {
        let v = Version(0, 1, 15);
        assert_eq!(asset_name_for("windows", v), "KalkanMonitor-Setup-0.1.15.exe");
        assert_eq!(asset_name_for("macos", v), "KalkanMonitor-0.1.15.dmg");
        assert_eq!(asset_name_for("linux", v), "kalkan-monitor_0.1.15_amd64.deb");
    }

    #[test]
    fn the_real_parser_asks_for_this_platforms_asset() {
        let release = RELEASE.replace("KalkanMonitor-Setup-0.1.15.exe", &asset_name_for(std::env::consts::OS, Version(0, 1, 15)));
        assert!(parse_release(release.as_bytes()).unwrap().is_some());
    }

    #[test]
    fn versions_compare_numerically() {
        assert!(Version::parse("0.1.10").unwrap() > Version::parse("0.1.9").unwrap());
        assert!(Version::parse("1.0.0").unwrap() > Version::parse("0.99.99").unwrap());
        assert_eq!(Version::parse("v0.1.5"), Some(Version(0, 1, 5)));
        assert_eq!(Version(0, 1, 5).to_string(), "0.1.5");
        assert_eq!(Version::parse("1.2"), None);
        assert_eq!(Version::parse("1.2.3.4"), None);
        assert_eq!(Version::parse("nightly"), None);
        assert_eq!(Version::parse("1.2.x"), None);
        assert_eq!(Version::parse("1.+2.3"), None);
        assert_eq!(Version::parse("1..3"), None);
        assert_eq!(Version::parse(""), None);
    }

    #[test]
    fn a_normal_release_is_parsed() {
        let release = parse(RELEASE).unwrap().unwrap();
        assert_eq!(release.version, Version(0, 1, 15));
        assert_eq!(
            release.url,
            "https://github.com/medeiroz/kalkan-monitor-rs/releases/download/v0.1.15/KalkanMonitor-Setup-0.1.15.exe"
        );
        assert_eq!(release.size, 32705586);
        let sha = release.sha256.unwrap();
        assert_eq!(sha[0], 0xad);
        assert_eq!(sha[31], 0xca);
        assert_eq!(
            release_page_url(&release),
            "https://github.com/medeiroz/kalkan-monitor-rs/releases/tag/v0.1.15"
        );
    }

    #[test]
    fn a_digest_that_is_missing_or_malformed_gives_none() {
        let good = "sha256:ada71926e405956c75a5a2e5cbb6ca4345207241c1aae45b636b8a8a0a49a6ca";
        for bad in [
            "sha1:ada71926e405956c75a5a2e5cbb6ca4345207241",
            "sha256:ada7",
            "sha256:zza71926e405956c75a5a2e5cbb6ca4345207241c1aae45b636b8a8a0a49a6ca",
            "ada71926e405956c75a5a2e5cbb6ca4345207241c1aae45b636b8a8a0a49a6ca",
            "",
        ] {
            let json = RELEASE.replace(good, bad);
            assert_eq!(parse(&json).unwrap().unwrap().sha256, None, "{bad}");
        }
        let json = RELEASE.replace(&format!("\"digest\": \"{good}\","), "");
        assert!(!json.contains("digest"));
        let release = parse(&json).unwrap().unwrap();
        assert_eq!(release.sha256, None);
        assert_eq!(release.version, Version(0, 1, 15));
    }

    #[test]
    fn draft_prerelease_foreign_url_or_missing_asset_are_ignored() {
        let cases = [
            RELEASE.replace("\"draft\": false", "\"draft\": true"),
            RELEASE.replace("\"prerelease\": false", "\"prerelease\": true"),
            RELEASE.replace("github.com/medeiroz", "github.com/someone-else"),
            RELEASE.replace("releases/download/v0.1.15/", "releases/download/v0.1.16/"),
            RELEASE.replace("https://github.com/", "http://github.com/"),
            RELEASE.replace("KalkanMonitor-Setup-0.1.15.exe\",\n", "kalkan-monitor_0.1.15_amd64.deb\",\n"),
            RELEASE.replace("\"tag_name\": \"v0.1.15\"", "\"tag_name\": \"nightly\""),
            RELEASE.replace("\"tag_name\": \"v0.1.15\"", "\"tag_name\": \"v0.1\""),
            RELEASE.replace("\"assets\": [", "\"assets\": [], \"old_assets\": ["),
            RELEASE.replace("Setup-0.1.15.exe\",\n", "Setup-0.1.9.exe\",\n"),
        ];
        for json in cases {
            assert!(parse(&json).unwrap().is_none(), "{json}");
        }
        assert!(parse(r#"{"tag_name": "v0.1.15"}"#).unwrap().is_none());
    }

    #[test]
    fn an_api_error_body_is_an_error() {
        assert!(parse(r#"{"message": "Not Found", "status": "404"}"#).is_err());
        assert!(parse(r#"{"message": "API rate limit exceeded"}"#).is_err());
        assert!(parse("not json").is_err());
        assert!(parse("").is_err());
        assert!(parse("[]").is_err());
    }

    #[test]
    fn current_follows_the_build_env() {
        assert_eq!(current().map(|v| v.to_string()).as_deref(), option_env!("APP_VERSION"));
    }

    #[test]
    fn the_shown_version_marks_a_local_build() {
        assert_eq!(version_text(Some(Version(0, 1, 2))), "0.1.2");
        let local = version_text(None);
        assert!(local.starts_with(env!("CARGO_PKG_VERSION")), "{local}");
        assert!(local.contains("dev"), "a local build says so: {local}");
    }
}
