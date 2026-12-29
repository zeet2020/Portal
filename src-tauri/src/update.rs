//! Asking GitHub whether there is a newer release. The one request Portal
//! makes off the local network; it carries nothing about this machine.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Set when a release is built. Anything else has no release to be behind.
pub const VERSION: &str = match option_env!("PORTAL_VERSION") {
    Some(version) => version,
    None => "dev",
};

/// Skips drafts and prereleases.
const LATEST: &str = "https://api.github.com/repos/zeet2020/portal/releases/latest";

#[derive(Default, Serialize)]
pub struct Update {
    available: bool,
    version: String,
    /// The release page.
    url: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
}

/// Blocks on the network.
pub fn check() -> Result<Update, String> {
    if parse(VERSION).is_none() {
        return Err("This is a development build, with no release to compare it to.".into());
    }
    let release = latest().map_err(|e| format!("Couldn't check for updates: {e}"))?;
    if parse(&release.tag_name) <= parse(VERSION) {
        return Ok(Update::default());
    }
    Ok(Update { available: true, version: release.tag_name, url: release.html_url })
}

fn latest() -> Result<Release, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .user_agent("Portal") // GitHub refuses requests without one
        .https_only(true)
        .build()
        .into();
    let mut response = agent
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| e.to_string())?;
    let body = response.body_mut().with_config().limit(1 << 20).read_to_vec().map_err(|e| e.to_string())?;
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

/// The x.y.z of a tag like "v1.2.3-rc1".
///
/// ponytail: ignores the suffix, so v0.3.0-rc1 isn't told about v0.3.0. Handle
/// it if release candidates ever go out to people.
fn parse(tag: &str) -> Option<[u32; 3]> {
    let core = tag.strip_prefix('v').unwrap_or(tag).split('-').next()?;
    let parts: Vec<u32> = core.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "asks GitHub, and needs a published release"]
    fn the_latest_release_can_be_read() {
        let release = latest().unwrap();
        assert!(parse(&release.tag_name).is_some(), "{}", release.tag_name);
        assert!(release.html_url.starts_with("https://github.com/"));
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(parse("v0.10.0") > parse("v0.9.9"));
        assert_eq!(parse("v1.2.3-4-gabc"), parse("1.2.3"));
        assert_eq!((parse("dev"), parse("1.2"), parse("v1.2.x")), (None, None, None));
    }
}
