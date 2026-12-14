//! Endpoint normalization and exact built-in provider matching.
//!
//! Matching is deliberately strict: host, path, and protocol must all agree
//! with a built-in manifest. A host-only match is not enough to claim a
//! provider's quota endpoints, so anything weaker becomes a Custom provider.

use super::model::WireProtocol;
use crate::domain::provider::WireFormat;
use crate::providers::builtin::ManifestProfile;
use url::Url;

/// A validated endpoint plus the pieces the UI may display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedEndpoint {
    /// Canonical URL without a trailing slash; persisted in the provider row.
    pub url: String,
    /// Host (and non-default port) only — never the path or query.
    pub safe_host: String,
    pub loopback: bool,
}

/// Validates and canonicalizes a provider base URL.
///
/// Rejects relative URLs, non-http(s) schemes, embedded userinfo, queries,
/// and fragments. Those values would otherwise persist into SQLite or leak
/// through logs and IPC.
pub fn normalize_base_url(raw: &str) -> Result<NormalizedEndpoint, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty");
    }
    let parsed = Url::parse(trimmed).map_err(|_| "invalid")?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err("scheme");
    }
    let host = parsed.host_str().ok_or("host")?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("userinfo");
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("query");
    }
    let mut url = parsed.to_string();
    while url.ends_with('/') {
        url.pop();
    }
    if url.is_empty() {
        return Err("invalid");
    }
    let safe_host = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    };
    Ok(NormalizedEndpoint {
        url,
        safe_host,
        loopback: is_loopback_host(host),
    })
}

/// Literal loopback hosts. A hostname like `localhost` is intentionally not
/// treated as loopback here: only literal addresses are exempt from the
/// DNS-rebinding guard, and a local proxy needs an explicit review anyway.
pub fn is_loopback_host(host: &str) -> bool {
    // `Url::host_str` keeps the brackets around IPv6 literals.
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    host.eq_ignore_ascii_case("127.0.0.1")
        || host == "::1"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// Finds a built-in manifest whose fixed base URL and wire protocol exactly
/// match the candidate. Gateway manifests (`customBaseUrl`) are skipped: their
/// host is a placeholder and cannot identify a provider.
pub fn match_builtin<'a>(
    profiles: &'a [ManifestProfile],
    base_url: &str,
    protocol: WireProtocol,
) -> Option<&'a ManifestProfile> {
    let normalized = normalize_base_url(base_url).ok()?;
    profiles.iter().find(|profile| {
        if profile.custom_base_url {
            return false;
        }
        let Ok(profile_url) = normalize_base_url(&profile.base_url) else {
            return false;
        };
        if profile_url.url != normalized.url {
            return false;
        }
        let profile_protocol = WireFormat::parse(&profile.api_format)
            .map_or(WireProtocol::OpenAiCompatible, WireProtocol::from);
        profile_protocol == protocol
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_trailing_slashes_and_case() {
        let result = normalize_base_url(" HTTPS://API.Example.com/v1/ ").expect("valid");
        assert_eq!(result.url, "https://api.example.com/v1");
        assert_eq!(result.safe_host, "api.example.com");
        assert!(!result.loopback);
    }

    #[test]
    fn rejects_credential_and_query_bearing_urls() {
        assert_eq!(
            normalize_base_url("https://user:pass@api.example.com"),
            Err("userinfo")
        );
        assert_eq!(
            normalize_base_url("https://api.example.com/v1?token=x"),
            Err("query")
        );
        assert_eq!(
            normalize_base_url("https://api.example.com/v1#frag"),
            Err("query")
        );
        assert_eq!(normalize_base_url("ftp://api.example.com"), Err("scheme"));
        assert_eq!(normalize_base_url("/v1"), Err("invalid"));
    }

    #[test]
    fn literal_loopback_is_recognized_but_localhost_is_not_assumed() {
        assert!(
            normalize_base_url("http://127.0.0.1:8080")
                .expect("valid")
                .loopback
        );
        assert!(
            normalize_base_url("http://[::1]:8080")
                .expect("valid")
                .loopback
        );
        assert!(
            !normalize_base_url("http://localhost:8080")
                .expect("valid")
                .loopback
        );
    }
}
