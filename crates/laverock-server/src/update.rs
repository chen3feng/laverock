//! Update check for the web UI.
//!
//! The desktop shell checks GitHub through the Tauri updater plugin; a
//! plain browser (or a paired phone) cannot, so the server reads the same
//! `latest.json` and reports whether a newer build exists. The check is
//! opt-in from the UI and only fetches the public manifest — no user data
//! is sent anywhere.

use serde::Serialize;
use std::{
    env,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use crate::settings::UpdateChannel;

/// Manifest for the pre-release channel. The release workflow overwrites
/// this asset on the fixed `updater` release on every publish.
const PRERELEASE_MANIFEST: &str =
    "https://github.com/chen3feng/laverock/releases/download/updater/latest.json";
/// Manifest for the stable channel. It is only written by stable releases
/// and persists across pre-release publishes.
const STABLE_MANIFEST: &str =
    "https://github.com/chen3feng/laverock/releases/download/updater/latest-stable.json";
const RELEASES_URL: &str = "https://github.com/chen3feng/laverock/releases";

/// Avoid hammering GitHub when the page is reloaded or the button is
/// clicked repeatedly. The UI itself also checks at most once a day.
const CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatus {
    pub current: String,
    /// `None` when the channel has no manifest yet (no stable release).
    pub latest: Option<String>,
    pub available: bool,
    /// `prerelease` or `stable`.
    pub channel: &'static str,
    /// Human-facing release page. The desktop updater installs directly.
    pub url: String,
    pub notes: Option<String>,
    pub published_at: Option<String>,
    /// Why no update can be offered, when that is not an error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

struct Cache {
    channel: UpdateChannel,
    proxy: Option<String>,
    at: Instant,
    status: UpdateStatus,
}

static CACHE: OnceLock<Mutex<Option<Cache>>> = OnceLock::new();

pub fn check(channel: UpdateChannel, proxy: Option<&str>) -> Result<UpdateStatus, String> {
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Some(cached) = cache.lock().expect("update cache lock").as_ref() {
        if cached.channel == channel
            && cached.proxy.as_deref() == proxy
            && cached.at.elapsed() < CACHE_TTL
        {
            return Ok(cached.status.clone());
        }
    }

    let status = fetch(channel, proxy)?;
    *cache.lock().expect("update cache lock") = Some(Cache {
        channel,
        proxy: proxy.map(str::to_string),
        at: Instant::now(),
        status: status.clone(),
    });
    Ok(status)
}

fn fetch(channel: UpdateChannel, proxy: Option<&str>) -> Result<UpdateStatus, String> {
    let current = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("invalid server version: {e}"))?;
    let manifest_url = match channel {
        UpdateChannel::Prerelease => {
            env::var("LAVEROCK_UPDATE_MANIFEST").unwrap_or_else(|_| PRERELEASE_MANIFEST.into())
        }
        UpdateChannel::Stable => {
            env::var("LAVEROCK_UPDATE_MANIFEST_STABLE").unwrap_or_else(|_| STABLE_MANIFEST.into())
        }
    };

    // Follow the same proxy as model downloads, so a network that only
    // reaches the internet through it can still check for updates.
    let mut builder = ureq::AgentBuilder::new().timeout(REQUEST_TIMEOUT);
    if let Some(proxy) = proxy {
        let proxy = crate::models::normalize_proxy(proxy);
        builder =
            builder.proxy(ureq::Proxy::new(&proxy).map_err(|e| format!("invalid proxy: {e}"))?);
    }
    let agent = builder.build();

    let body = match agent.get(&manifest_url).call() {
        Ok(response) => response
            .into_string()
            .map_err(|e| format!("cannot read the update manifest: {e}"))?,
        // A missing stable manifest simply means no stable release has
        // shipped yet; that is not an error for the user.
        Err(ureq::Error::Status(404, _)) if channel == UpdateChannel::Stable => {
            return Ok(UpdateStatus {
                current: current.to_string(),
                latest: None,
                available: false,
                channel: "stable",
                url: RELEASES_URL.into(),
                notes: None,
                published_at: None,
                reason: Some("no_stable_release"),
            });
        }
        Err(e) => return Err(format!("cannot reach the update server: {e}")),
    };

    let manifest: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| format!("invalid update manifest: {e}"))?;
    let version = manifest
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "update manifest has no version".to_string())?;
    let latest = semver::Version::parse(version)
        .map_err(|e| format!("invalid update version {version}: {e}"))?;
    if channel == UpdateChannel::Stable && !latest.pre.is_empty() {
        return Err(format!(
            "the stable update manifest points at pre-release {version}"
        ));
    }

    Ok(UpdateStatus {
        current: current.to_string(),
        available: latest > current,
        latest: Some(latest.to_string()),
        channel: match channel {
            UpdateChannel::Prerelease => "prerelease",
            UpdateChannel::Stable => "stable",
        },
        url: RELEASES_URL.into(),
        notes: manifest
            .get("notes")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        published_at: manifest
            .get("pub_date")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        reason: None,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn compares_semver_versions() {
        let current = semver::Version::parse("0.2.0-alpha").unwrap();
        assert!(semver::Version::parse("0.3.0-alpha").unwrap() > current);
        assert!(semver::Version::parse("0.2.0").unwrap() > current);
        assert!(semver::Version::parse("0.2.0-alpha").unwrap() <= current);
    }
}
