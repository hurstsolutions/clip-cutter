//! Which yt-dlp release is the newest: yt-dlp has no "check only" mode, so ask GitHub's
//! REST API for the latest stable release. One fixed URL, no redirects, bounded in time and size.
use std::sync::Arc;
use std::time::Duration;

use crate::{looks_like_version, version_key, DlError};

/// The only URL this module ever requests.
pub const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";

/// Whole request, connect to last byte.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// The release JSON is about 100 KB; anything over this is refused.
pub const MAX_RESPONSE_BYTES: u64 = 1_000_000;

/// The version of the latest stable yt-dlp release, e.g. `2026.12.12`. Blocks for at most
/// [`CHECK_TIMEOUT`]. Any failure (offline, rate-limited, bad answer) is a [`DlError::Network`].
pub fn latest_ytdlp_version() -> Result<String, DlError> {
    let agent = agent(CHECK_TIMEOUT, "application/vnd.github+json");
    let mut resp = agent
        .get(LATEST_RELEASE_URL)
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(request_error)?;
    let status = resp.status().as_u16();
    if status != 200 {
        // Redirects are not followed (max_redirects 0), so a 3xx ends up here too.
        return Err(status_error(status));
    }
    let body = resp
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_string()
        .map_err(request_error)?;
    parse_latest_release(&body)
}

// ring's provider is deprecated only for lacking post-quantum key exchange; it builds on every
// target without cmake or nasm, and nothing secret travels over this connection.
/// No redirects are followed (callers check each one), https only, the given total time.
#[allow(deprecated)]
pub(crate) fn agent(timeout: Duration, accept: &str) -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::Rustls)
        // The system's trust store (Keychain, Windows certificate store), so a company proxy or
        // antivirus that the system trusts does not make every check fail.
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(15)))
        .max_redirects(0)
        .https_only(true)
        .http_status_as_error(false)
        .user_agent(format!("ClipCutter/{}", env!("CARGO_PKG_VERSION")))
        .accept(accept)
        .tls_config(tls)
        .build()
        .new_agent()
}

fn net(msg: impl Into<String>) -> DlError {
    DlError::Network(msg.into())
}

pub(crate) fn status_error(status: u16) -> DlError {
    match status {
        403 | 429 => net(format!(
            "GitHub is limiting requests right now (HTTP {status}); try again later"
        )),
        404 => net("GitHub has no latest yt-dlp release (HTTP 404)"),
        s if (300..400).contains(&s) => net(format!("GitHub answered with a redirect (HTTP {s})")),
        s => net(format!("GitHub answered HTTP {s}")),
    }
}

fn request_error(e: ureq::Error) -> DlError {
    use ureq::Error as E;
    match e {
        E::StatusCode(s) => status_error(s),
        E::Timeout(_) => net(format!(
            "GitHub did not answer within {} s",
            CHECK_TIMEOUT.as_secs()
        )),
        E::HostNotFound => net("cannot reach GitHub (offline, or the name does not resolve)"),
        E::ConnectionFailed => net("cannot connect to GitHub (offline?)"),
        E::BodyExceedsLimit(_) => net("GitHub's answer was too large"),
        E::TooManyRedirects | E::RedirectFailed => net("GitHub answered with a redirect"),
        // Io, TLS and the rest: the error text has no URL or personal data in it.
        e => net(format!("cannot reach GitHub: {e}")),
    }
}

/// The version in the release JSON's `tag_name` (`2026.12.12`), if it looks like a
/// yt-dlp version. Nothing else in the answer is read.
pub fn parse_latest_release(json: &str) -> Result<String, DlError> {
    #[derive(serde::Deserialize)]
    struct Release {
        tag_name: Option<String>,
    }
    let r: Release = serde_json::from_str(json)
        .map_err(|_| net("GitHub's answer about the latest yt-dlp could not be read"))?;
    let tag = r.tag_name.unwrap_or_default();
    let tag = tag.trim();
    if looks_like_version(tag) {
        Ok(tag.to_string())
    } else {
        // Cut what goes into the message: the text came from the network.
        let shown: String = tag.chars().filter(|c| !c.is_control()).take(40).collect();
        Err(net(format!(
            "GitHub named a latest yt-dlp release that is not a version: {shown:?}"
        )))
    }
}

/// Whether `latest` is newer than `current`. False unless both look like yt-dlp versions.
pub fn is_newer(latest: &str, current: &str) -> bool {
    looks_like_version(latest)
        && looks_like_version(current)
        && version_key(latest) > version_key(current)
}
