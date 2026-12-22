//! Loopback-only endpoint overrides for tests.
//!
//! `GOGDL_QUARKED_TEST_ENDPOINTS` points to a JSON file that replaces some or
//! all base GOG endpoints. Only plain HTTP on the loopback interface is
//! accepted, so a test configuration can never send a token to a remote host.

use crate::client::{Endpoints, GogOptions};
use crate::error::{Error, Result};
use serde_json::Value;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use url::{Host, Url};

/// Environment variable naming the test endpoint JSON file.
pub const TEST_ENDPOINTS_ENV: &str = "GOGDL_QUARKED_TEST_ENDPOINTS";

/// Error marker for every rejected endpoint or redirect.
pub const LOOPBACK_ONLY: &str = "GOGDL_QUARKED_TEST_ENDPOINTS n'accepte que la boucle locale";

/// Apply `GOGDL_QUARKED_TEST_ENDPOINTS` to `options`, when the variable is set.
///
/// The whole file is validated before the options change. Any invalid entry
/// returns an error, and the caller must stop before reading a token or
/// sending a request.
pub fn apply_to_options(options: &mut GogOptions) -> Result<()> {
    let Some(path) = std::env::var_os(TEST_ENDPOINTS_ENV) else {
        return Ok(());
    };
    if path.is_empty() {
        return Ok(());
    }
    let path = Path::new(&path);
    let text = std::fs::read_to_string(path).map_err(|error| {
        Error::Invalid(format!(
            "{TEST_ENDPOINTS_ENV}: fichier illisible ({}): {error}",
            path.display()
        ))
    })?;
    apply_overrides(&mut options.endpoints, &text)?;
    options.restrict_redirects_to_local = true;
    Ok(())
}

/// Replace the endpoints named in a JSON object, keeping the others.
///
/// Accepted keys are the field names of [`Endpoints`]: `auth`, `embed`, `api`,
/// `content_system`, `cdn`, `cloud`, `gameplay` and `users`.
pub fn apply_overrides(base: &mut Endpoints, json: &str) -> Result<()> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| Error::Invalid(format!("{TEST_ENDPOINTS_ENV}: JSON invalide: {error}")))?;
    let object = value.as_object().ok_or_else(|| {
        Error::Invalid(format!("{TEST_ENDPOINTS_ENV}: un objet JSON est attendu"))
    })?;
    let mut updated = base.clone();
    for (key, value) in object {
        let text = value.as_str().ok_or_else(|| {
            Error::Invalid(format!(
                "{TEST_ENDPOINTS_ENV}: l'adresse « {key} » doit être une chaîne"
            ))
        })?;
        validate_loopback_url(text)?;
        match key.as_str() {
            "auth" => updated.auth = text.to_string(),
            "embed" => updated.embed = text.to_string(),
            "api" => updated.api = text.to_string(),
            "content_system" => updated.content_system = text.to_string(),
            "cdn" => updated.cdn = text.to_string(),
            "cloud" => updated.cloud = text.to_string(),
            "gameplay" => updated.gameplay = text.to_string(),
            "users" => updated.users = text.to_string(),
            other => {
                return Err(Error::Invalid(format!(
                    "{TEST_ENDPOINTS_ENV}: champ inconnu « {other} »"
                )));
            }
        }
    }
    *base = updated;
    Ok(())
}

/// Parse and validate one endpoint address.
pub fn validate_loopback_url(value: &str) -> Result<Url> {
    let url = Url::parse(value)
        .map_err(|error| Error::Invalid(format!("{LOOPBACK_ONLY} : {value} ({error})")))?;
    if !is_loopback_url(&url) {
        return Err(Error::Invalid(format!("{LOOPBACK_ONLY} : {value}")));
    }
    Ok(url)
}

/// True for `http://127.0.0.1:<port>`, `http://localhost:<port>` and
/// `http://[::1]:<port>`, with no user information.
pub fn is_loopback_url(url: &Url) -> bool {
    if url.scheme() != "http"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_none()
    {
        return false;
    }
    match url.host() {
        Some(Host::Ipv4(ip)) => ip == Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(ip)) => ip == Ipv6Addr::LOCALHOST,
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_partial_loopback_overrides() {
        let mut endpoints = Endpoints::default();
        apply_overrides(
            &mut endpoints,
            r#"{
                "auth": "http://127.0.0.1:18080",
                "cloud": "http://localhost:18081/",
                "api": "http://[::1]:18082"
            }"#,
        )
        .unwrap();
        assert_eq!(endpoints.auth, "http://127.0.0.1:18080");
        assert_eq!(endpoints.cloud, "http://localhost:18081/");
        assert_eq!(endpoints.api, "http://[::1]:18082");
        assert_eq!(endpoints.embed, "https://embed.gog.com");
        assert_eq!(endpoints.content_system, "https://content-system.gog.com");
    }

    #[test]
    fn accepts_every_loopback_spelling() {
        for value in [
            "http://127.0.0.1:1",
            "http://localhost:65535",
            "http://LOCALHOST:8080",
            "http://[::1]:9000",
        ] {
            assert!(validate_loopback_url(value).is_ok(), "{value}");
        }
    }

    #[test]
    fn rejects_every_non_loopback_address() {
        for value in [
            "https://auth.gog.com",
            "https://127.0.0.1:8443",
            "http://example.com",
            "http://example.com:80",
            "http://127.0.0.2:8080",
            "http://localhost.example.com:8080",
            "file:///tmp/endpoints.json",
            "ftp://127.0.0.1:21",
            "http://127.0.0.1",
            "http://localhost",
            "http://[::1]",
            "http://user@127.0.0.1:8080",
            "not a url",
        ] {
            let error = validate_loopback_url(value).unwrap_err().to_string();
            assert!(error.contains(LOOPBACK_ONLY), "{value}: {error}");
        }
    }

    #[test]
    fn rejects_the_whole_file_when_one_entry_is_invalid() {
        let mut endpoints = Endpoints::default();
        let error = apply_overrides(
            &mut endpoints,
            r#"{"cloud": "http://127.0.0.1:9000", "auth": "https://example.com"}"#,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains(LOOPBACK_ONLY), "{error}");
        assert_eq!(endpoints.cloud, "https://cloudstorage.gog.com");
        assert_eq!(endpoints.auth, "https://auth.gog.com");
    }

    #[test]
    fn rejects_unknown_keys_and_non_string_values() {
        let mut endpoints = Endpoints::default();
        let unknown = apply_overrides(&mut endpoints, r#"{"base": "http://127.0.0.1:1"}"#)
            .unwrap_err()
            .to_string();
        assert!(unknown.contains("champ inconnu"), "{unknown}");
        let not_string = apply_overrides(&mut endpoints, r#"{"cloud": 1234}"#)
            .unwrap_err()
            .to_string();
        assert!(not_string.contains("chaîne"), "{not_string}");
        let not_object = apply_overrides(&mut endpoints, "[]")
            .unwrap_err()
            .to_string();
        assert!(not_object.contains("objet JSON"), "{not_object}");
    }
}
