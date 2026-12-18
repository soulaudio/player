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
        /// Direct download URL of the application firmware `.bin` asset, when the
        /// release ships one (the `…-fw-vX.Y.Z.bin` published by the firmware CD).
        /// `None` means a newer release exists but carries no installable image.
        asset_url: Option<String>,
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
        Ok(Some(release)) => {
            if is_newer(current_version, &release.tag) {
                FirmwareUpdate::Available {
                    version: release.tag,
                    notes: release.notes,
                    asset_url: release.asset_url,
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

/// Download the firmware image at `asset_url` (a GitHub release asset). Blocking; run
/// off the UI thread. The bytes are the raw ACTIVE-slot image handed to the DFU flasher.
pub fn download_asset(asset_url: &str) -> anyhow::Result<Vec<u8>> {
    download_asset_with_progress(asset_url, |_done, _total| {})
}

/// Like [`download_asset`] but streams the body in chunks, calling `on_progress(done,
/// total)` as bytes arrive so the UI can show a determinate download bar. `total` is the
/// server's Content-Length, or `0` when it sent none (the caller then shows an
/// indeterminate bar). Blocking; run off the UI thread.
pub fn download_asset_with_progress(
    asset_url: &str,
    mut on_progress: impl FnMut(u64, u64),
) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!("soul-audio-player/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(120))
        .build()?;
    let mut resp = client.get(asset_url).send()?.error_for_status()?;
    let total = resp.content_length().unwrap_or(0);
    let mut out: Vec<u8> = Vec::with_capacity(total as usize);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = resp.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        on_progress(out.len() as u64, total);
    }
    Ok(out)
}

/// A latest-release lookup result.
struct Release {
    tag: String,
    notes: Option<String>,
    asset_url: Option<String>,
}

/// Fetch the latest release (tag, notes, and the application firmware asset URL), or
/// `None` when the repo has no releases (HTTP 404).
fn fetch_latest_release() -> anyhow::Result<Option<Release>> {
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
    Ok(Some(Release {
        tag: tag.to_owned(),
        notes,
        asset_url: application_asset_url(&body),
    }))
}

/// The `browser_download_url` of the release's application firmware `.bin` asset. The
/// firmware CD publishes `soul-audio-listener-fw-vX.Y.Z.bin` (the app image) alongside
/// `…-bootloader-….bin`; pick the former, never the bootloader (flashing a bootloader
/// image over DFU would be wrong and is not what the player installs).
fn application_asset_url(body: &serde_json::Value) -> Option<String> {
    let assets = body["assets"].as_array()?;
    assets
        .iter()
        .filter_map(|a| {
            let name = a["name"].as_str()?;
            let url = a["browser_download_url"].as_str()?;
            Some((name.to_owned(), url.to_owned()))
        })
        .filter(|(name, _)| name.ends_with(".bin") && !name.contains("bootloader"))
        // Prefer a name that marks it the firmware (`-fw-`), else any non-bootloader bin.
        .max_by_key(|(name, _)| i32::from(name.contains("fw")))
        .map(|(_, url)| url)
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
    #[ignore = "network: hits the real soulaudio/listener GitHub releases"]
    fn finds_the_published_release_and_downloads_its_asset() {
        let update = check_latest("0.3.0");
        println!("check for 0.3.0: {update:?}");
        let FirmwareUpdate::Available {
            asset_url: Some(url),
            version,
            ..
        } = update
        else {
            panic!("expected an available release carrying a .bin asset, got {update:?}");
        };
        println!("release {version} asset: {url}");
        let bytes = download_asset(&url).expect("download the release asset");
        println!("downloaded {} bytes", bytes.len());
        assert!(
            bytes.len() > 100_000,
            "the firmware image should be a few hundred KB, got {}",
            bytes.len()
        );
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
