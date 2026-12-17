//! Firmware update check (#105): compare the connected device's version against
//! the latest Soul Audio Listener firmware release on GitHub.
//!
//! This is the CHECK only. Downloading and flashing (DFU) is a later phase and is
//! governed by the "no external toolchain" rule (ADR 0020). The version
//! comparison here is pure and host-tested; the release lookup is a single GitHub
//! API request.

use std::time::Duration;

/// Where the connected device stands relative to the latest published firmware.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FirmwareUpdate {
    /// No published release is newer than the device's version.
    UpToDate,
    /// A newer release is available.
    Available {
        /// The release tag (e.g. `v0.3.0`).
        version: String,
        /// The release notes, when present.
        notes: Option<String>,
    },
    /// Could not determine (no releases published yet, or the lookup failed).
    Unknown,
}

/// GitHub "latest release" endpoint for the firmware repo.
const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/soulaudio/listener/releases/latest";

/// Check the latest published firmware release against `current_version` (the
/// device's reported version, e.g. `0.2.0+g1234567`). Blocking; run it off the UI
/// thread. Any lookup failure or absence of releases yields
/// [`FirmwareUpdate::Unknown`].
pub fn check_latest(current_version: &str) -> FirmwareUpdate {
    match fetch_latest_release() {
        Ok(Some((tag, notes))) => {
            if is_newer(current_version, &tag) {
                FirmwareUpdate::Available {
                    version: tag,
                    notes,
                }
            } else {
                FirmwareUpdate::UpToDate
            }
        }
        Ok(None) => FirmwareUpdate::Unknown,
        Err(e) => {
            tracing::debug!("firmware update check failed: {e}");
            FirmwareUpdate::Unknown
        }
    }
}

/// Fetch the latest release's `(tag, notes)`, or `None` when the repo has no
/// releases (HTTP 404).
fn fetch_latest_release() -> anyhow::Result<Option<(String, Option<String>)>> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("soul-audio-player/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(10))
        .build()?;
    let resp = client.get(LATEST_RELEASE_URL).send()?;
    if resp.status().as_u16() == 404 {
        return Ok(None); // no releases published yet
    }
    let body: serde_json::Value = resp.error_for_status()?.json()?;
    let Some(tag) = body["tag_name"].as_str() else {
        return Ok(None);
    };
    let notes = body["body"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(Some((tag.to_owned(), notes)))
}

/// Whether `candidate`'s leading semver is strictly newer than `current`'s. Both
/// may carry prefixes (`v`, `fw-v`) and suffixes (`+g<sha>`, `-rc1`); only the
/// leading `major.minor.patch` is compared. An unparseable version is treated as
/// not-newer (conservative: never offer an update we cannot order).
fn is_newer(current: &str, candidate: &str) -> bool {
    match (
        parse_leading_semver(current),
        parse_leading_semver(candidate),
    ) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Parse the leading `major.minor.patch` from `s`, skipping any non-digit prefix
/// and ignoring any suffix on each component. Missing minor/patch default to 0.
fn parse_leading_semver(s: &str) -> Option<(u64, u64, u64)> {
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let mut parts = s[start..].split('.').map(|part| {
        let end = part
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(part.len());
        part[..end].parse::<u64>().ok()
    });
    let major = parts.next()??;
    let minor = parts.next().flatten().unwrap_or(0);
    let patch = parts.next().flatten().unwrap_or(0);
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_versions_with_prefixes_and_suffixes() {
        assert_eq!(parse_leading_semver("0.2.0+gd8258c1"), Some((0, 2, 0)));
        assert_eq!(parse_leading_semver("v0.3.0"), Some((0, 3, 0)));
        assert_eq!(parse_leading_semver("fw-v1.4.2-rc1"), Some((1, 4, 2)));
        assert_eq!(parse_leading_semver("2.0"), Some((2, 0, 0)));
        assert_eq!(parse_leading_semver("nope"), None);
    }

    #[test]
    fn newer_is_strict_and_prefix_suffix_tolerant() {
        assert!(is_newer("0.2.0+gabc", "v0.3.0"));
        assert!(is_newer("0.2.0", "0.2.1"));
        assert!(is_newer("0.2.0", "1.0.0"));
        assert!(!is_newer("0.2.0+gabc", "v0.2.0"));
        assert!(!is_newer("0.3.0", "0.2.9"));
        assert!(!is_newer("0.2.0", "garbage"));
    }
}
