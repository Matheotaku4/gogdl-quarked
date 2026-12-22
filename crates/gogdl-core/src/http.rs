//! HTTP transport with bounded reads, retries and GOG status mapping.

use crate::error::{Error, Result};
use flate2::read::ZlibDecoder;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{HeaderMap, ACCEPT, ACCEPT_ENCODING, AUTHORIZATION, CONTENT_TYPE};
use reqwest::StatusCode;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::io::Read;
use std::thread;
use std::time::Duration;

/// Largest JSON document accepted from GOG.
pub(crate) const MAX_JSON: usize = 256 * 1024 * 1024;
/// Largest decompressed build or depot manifest accepted from GOG.
pub(crate) const MAX_MANIFEST: usize = 512 * 1024 * 1024;

/// Cloneable blocking HTTP client. `reqwest::blocking::Client` is thread-safe.
#[derive(Clone)]
pub(crate) struct Http {
    client: Client,
    retries: u32,
    local_redirects_only: bool,
}

impl Http {
    pub(crate) fn new(
        user_agent: &str,
        timeout: Duration,
        retries: u32,
        local_redirects_only: bool,
    ) -> Result<Self> {
        let policy = if local_redirects_only {
            reqwest::redirect::Policy::custom(|attempt| {
                if !crate::test_endpoints::is_loopback_url(attempt.url()) {
                    attempt.error(crate::test_endpoints::LOOPBACK_ONLY)
                } else if attempt.previous().len() >= 5 {
                    attempt.error("too many redirects")
                } else {
                    attempt.follow()
                }
            })
        } else {
            reqwest::redirect::Policy::limited(5)
        };
        let client = Client::builder()
            .user_agent(user_agent)
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(20)))
            .redirect(policy)
            .build()
            .map_err(Error::Http)?;
        Ok(Self {
            client,
            retries: retries.min(8),
            local_redirects_only,
        })
    }

    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    fn send_with_retry<F>(&self, build: F) -> Result<Response>
    where
        F: Fn() -> RequestBuilder,
    {
        let mut last_error = None;
        for attempt in 0..=self.retries {
            let result = build().send();
            match result {
                Ok(response) => {
                    let status = response.status();
                    if (status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS)
                        && attempt < self.retries
                    {
                        let wait = parse_retry_after(response.headers())
                            .unwrap_or_else(|| backoff(attempt));
                        drop(response);
                        thread::sleep(wait);
                        continue;
                    }
                    return Ok(response);
                }
                Err(error) => {
                    if self.local_redirects_only && error.is_redirect() {
                        return Err(Error::Invalid(
                            crate::test_endpoints::LOOPBACK_ONLY.to_string(),
                        ));
                    }
                    let transient = error.is_timeout()
                        || error.is_connect()
                        || error.is_request()
                        || error.is_body();
                    last_error = Some(error);
                    if !transient || attempt == self.retries {
                        break;
                    }
                    thread::sleep(backoff(attempt));
                }
            }
        }
        Err(Error::Network(
            last_error
                .map(|error| error.to_string())
                .unwrap_or_else(|| "request failed".to_string()),
        ))
    }

    /// GET with an optional bearer token.
    pub(crate) fn get(&self, url: &str, token: Option<&str>, accept: &str) -> Result<Response> {
        self.send_with_retry(|| {
            let mut request = self
                .client
                .get(url)
                .header(ACCEPT, accept)
                .header(ACCEPT_ENCODING, "identity");
            if let Some(token) = token {
                request = request.header(AUTHORIZATION, format!("Bearer {token}"));
            }
            request
        })
    }

    /// GET a JSON document.
    pub(crate) fn get_json<T: DeserializeOwned>(
        &self,
        url: &str,
        token: Option<&str>,
        context: &str,
    ) -> Result<T> {
        let response = self.get(url, token, "application/json")?;
        let response = check_status(response, context)?;
        read_json(response, context)
    }

    /// GET a document that is either zlib-compressed JSON or plain JSON.
    pub(crate) fn get_zlib_json_with_etag(
        &self,
        url: &str,
        token: Option<&str>,
        context: &str,
    ) -> Result<(Value, Option<String>)> {
        let response = self.get(url, token, "application/json")?;
        let etag = response
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let response = check_status(response, context)?;
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = read_bytes(response, MAX_MANIFEST, context)?;
        match zlib_json(&bytes) {
            Some(value) => Ok((value, etag)),
            None => {
                if content_type.contains("json")
                    || bytes.starts_with(b"{")
                    || bytes.starts_with(b"[")
                {
                    serde_json::from_slice(&bytes)
                        .map_err(|error| Error::Invalid(format!("{context}: {error}")))
                        .map(|value| (value, etag))
                } else {
                    Err(Error::Invalid(format!(
                        "{context}: response is neither zlib JSON nor JSON"
                    )))
                }
            }
        }
    }

    /// GET a smaller zlib-compressed or plain JSON document.
    pub(crate) fn get_zlib_json(
        &self,
        url: &str,
        token: Option<&str>,
        context: &str,
    ) -> Result<Value> {
        self.get_zlib_json_with_etag(url, token, context)
            .map(|(value, _)| value)
    }
}

fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(300 * u64::from(attempt.min(5)) + 300)
}

/// Turn an unsuccessful response into a typed error.
pub(crate) fn check_status(response: Response, context: &str) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err(Error::Auth(format!(
            "GOG refused the session while reading {context} (HTTP {})",
            status.as_u16()
        )));
    }
    if status == StatusCode::NOT_FOUND {
        return Err(Error::NotFound(context.to_string()));
    }
    Err(Error::Invalid(format!(
        "GOG answered HTTP {} for {context}",
        status.as_u16()
    )))
}

/// Read a bounded JSON body.
pub(crate) fn read_json<T: DeserializeOwned>(response: Response, context: &str) -> Result<T> {
    let bytes = read_bytes(response, MAX_JSON, context)?;
    serde_json::from_slice(&bytes).map_err(|error| Error::Invalid(format!("{context}: {error}")))
}

/// Read a bounded body.
pub(crate) fn read_bytes(response: Response, limit: usize, context: &str) -> Result<Vec<u8>> {
    let mut reader = response.take(limit as u64 + 1);
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|error| Error::Network(format!("{context}: {error}")))?;
    if bytes.len() > limit {
        return Err(Error::Invalid(format!(
            "{context}: response larger than {} bytes",
            limit
        )));
    }
    Ok(bytes)
}

/// Read a text body.
pub(crate) fn read_text(response: Response, limit: usize, context: &str) -> Result<String> {
    let bytes = read_bytes(response, limit, context)?;
    String::from_utf8(bytes)
        .map_err(|_| Error::Invalid(format!("{context}: response is not UTF-8")))
}

fn zlib_json(bytes: &[u8]) -> Option<Value> {
    let mut decoder = ZlibDecoder::new(bytes);
    let mut output = Vec::new();
    let mut limited = (&mut decoder).take(MAX_MANIFEST as u64 + 1);
    limited.read_to_end(&mut output).ok()?;
    if output.len() > MAX_MANIFEST {
        return None;
    }
    serde_json::from_slice(&output).ok()
}

/// Parse an ETag header into a plain string.
pub(crate) fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    header_string(headers, "retry-after")
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(|seconds| Duration::from_secs(seconds.min(30)))
}
