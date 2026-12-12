//! GOG OAuth sessions, stored in the gogdl-compatible auth JSON file.

use crate::clock::now_epoch_f64;
use crate::error::{Error, Result};
use crate::http::Http;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use url::Url;

/// Public GOG Galaxy client id, used by Heroic, gogdl and Quark.
pub const CLIENT_ID: &str = "46899977096215655";
/// Public GOG Galaxy client secret.
pub const CLIENT_SECRET: &str = "9d85c43b1482497dbbce61f6e4aa173a433796eeae2ca8c5f6129f2dc4de46d9";
/// Redirect registered for the Galaxy client.
pub const REDIRECT_URI: &str = "https://embed.gog.com/on_login_success?origin=client";

const REFRESH_MARGIN_SECONDS: f64 = 60.0;
static WRITE_LOCK: Mutex<()> = Mutex::new(());
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

/// The GOG authorization page. After sign-in the browser lands on the redirect
/// URI with `?code=...` in its address.
pub fn login_url() -> String {
    let mut url = Url::parse("https://auth.gog.com/auth").expect("static auth URL");
    url.query_pairs_mut()
        .append_pair("client_id", CLIENT_ID)
        .append_pair("redirect_uri", REDIRECT_URI)
        .append_pair("response_type", "code")
        .append_pair("layout", "galaxy");
    url.into()
}

/// One stored session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credentials {
    /// Bearer token used by GOG APIs.
    pub access_token: String,
    /// Lifetime in seconds, as returned by GOG.
    #[serde(default, deserialize_with = "de_f64")]
    pub expires_in: f64,
    /// Token used to renew this session.
    #[serde(default)]
    pub refresh_token: String,
    /// Unix time when the token was obtained.
    #[serde(rename = "loginTime", default, deserialize_with = "de_f64")]
    pub login_time: f64,
    /// GOG account id.
    #[serde(default, deserialize_with = "de_string")]
    pub user_id: String,
    /// Galaxy session id.
    #[serde(default, deserialize_with = "de_string")]
    pub session_id: String,
    /// Usually `bearer`.
    #[serde(default)]
    pub token_type: String,
    /// Granted scopes.
    #[serde(default)]
    pub scope: String,
    /// Fields written by GOG or another client and kept untouched.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Credentials {
    /// True when the token is expired, or expires within one minute.
    pub fn is_expired_at(&self, now: f64) -> bool {
        self.expires_in <= 0.0 || self.login_time + self.expires_in <= now + REFRESH_MARGIN_SECONDS
    }

    /// Unix time of expiry.
    pub fn expires_at(&self) -> f64 {
        self.login_time + self.expires_in.max(0.0)
    }
}

/// State shown by `auth --status`.
#[derive(Clone, Debug, Serialize)]
pub struct AuthStatus {
    /// True when a usable base session exists.
    pub logged_in: bool,
    /// GOG account id, when known.
    pub user_id: Option<String>,
    /// Unix expiry time, when known.
    pub expires_at: Option<f64>,
    /// True when the base token needs a refresh.
    pub expired: bool,
    /// Auth file in use.
    pub auth_path: PathBuf,
}

/// Reads and writes the auth file. Every mutation is serialized in this
/// process and replaces the file atomically.
#[derive(Clone)]
pub struct Auth {
    path: PathBuf,
    http: Http,
    auth_base: String,
}

impl Auth {
    pub(crate) fn new(path: PathBuf, http: Http, auth_base: String) -> Self {
        Self {
            path,
            http,
            auth_base: auth_base.trim_end_matches('/').to_string(),
        }
    }

    /// Auth file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Read status without changing the file.
    pub fn status(&self) -> Result<AuthStatus> {
        let credentials = self.credentials_for(CLIENT_ID)?;
        let now = now_epoch_f64();
        Ok(AuthStatus {
            logged_in: credentials
                .as_ref()
                .is_some_and(|credentials| !credentials.access_token.is_empty()),
            user_id: credentials.as_ref().and_then(|credentials| {
                (!credentials.user_id.is_empty()).then(|| credentials.user_id.clone())
            }),
            expires_at: credentials.as_ref().map(Credentials::expires_at),
            expired: credentials
                .as_ref()
                .is_none_or(|credentials| credentials.is_expired_at(now)),
            auth_path: self.path.clone(),
        })
    }

    /// Exchange an authorization code for a session and store it.
    pub fn login(&self, code: &str) -> Result<Credentials> {
        let code = code.trim();
        if code.is_empty() {
            return Err(Error::Auth("authorization code is empty".to_string()));
        }
        let mut url = Url::parse(&format!("{}/token", self.auth_base))
            .map_err(|error| Error::Invalid(format!("token URL: {error}")))?;
        url.query_pairs_mut()
            .append_pair("client_id", CLIENT_ID)
            .append_pair("client_secret", CLIENT_SECRET)
            .append_pair("grant_type", "authorization_code")
            .append_pair("redirect_uri", REDIRECT_URI)
            .append_pair("code", code);
        let response: Value = self
            .http
            .get_json(url.as_str(), None, "authorization code")
            .map_err(|error| Error::Auth(format!("GOG refused the authorization code: {error}")))?;
        self.store_token(CLIENT_ID, response, None)
    }

    /// Return a valid base access token, refreshing it when needed.
    pub fn token(&self) -> Result<String> {
        self.token_inner(CLIENT_ID, CLIENT_SECRET, false)
    }

    /// Return a token for a game-scoped GOG client. Cloud save storage uses the
    /// `clientId`/`clientSecret` published in the build metadata.
    pub fn token_for(&self, client_id: &str, client_secret: &str) -> Result<String> {
        if client_id.is_empty() || client_secret.is_empty() {
            return Err(Error::Auth(
                "build metadata has no cloud save client credentials".to_string(),
            ));
        }
        self.token_inner(client_id, client_secret, true)
    }

    /// Account id of the base session.
    pub fn user_id(&self) -> Result<String> {
        let credentials = self
            .base_credentials()?
            .ok_or_else(|| Error::Auth("no GOG session stored".to_string()))?;
        if credentials.user_id.is_empty() {
            return Err(Error::Auth(
                "stored GOG session has no account id".to_string(),
            ));
        }
        Ok(credentials.user_id)
    }

    /// Remove the base session and keep game-scoped entries.
    pub fn logout(&self) -> Result<()> {
        let _guard = lock_writes();
        let mut root = self.read_root()?;
        root.remove(CLIENT_ID);
        self.write_root(&root)
    }

    /// Read a stored session without refreshing it.
    pub fn credentials_for(&self, client_id: &str) -> Result<Option<Credentials>> {
        let root = self.read_root()?;
        parse_credentials(root.get(client_id))
    }

    /// Read the base session without refreshing it.
    pub fn base_credentials(&self) -> Result<Option<Credentials>> {
        self.credentials_for(CLIENT_ID)
    }

    fn token_inner(
        &self,
        client_id: &str,
        client_secret: &str,
        game_scope: bool,
    ) -> Result<String> {
        let now = now_epoch_f64();
        if let Some(credentials) = self.credentials_for(client_id)? {
            if !credentials.access_token.is_empty() && !credentials.is_expired_at(now) {
                return Ok(credentials.access_token);
            }
        }
        let refreshed = self.refresh(client_id, client_secret, game_scope)?;
        Ok(refreshed.access_token)
    }

    fn refresh(
        &self,
        client_id: &str,
        client_secret: &str,
        without_new_session: bool,
    ) -> Result<Credentials> {
        let guard = lock_writes();
        let root = self.read_root()?;
        // Another thread may have refreshed the token while this one waited
        // for the write lock. Reuse that token instead of rotating it twice.
        if let Some(current) = parse_credentials(root.get(client_id))? {
            if !current.access_token.is_empty() && !current.is_expired_at(now_epoch_f64()) {
                return Ok(current);
            }
        }
        let base = parse_credentials(root.get(CLIENT_ID))?
            .ok_or_else(|| Error::Auth("no GOG session stored; sign in first".to_string()))?;
        let refresh_token = if !base.refresh_token.is_empty() {
            base.refresh_token.clone()
        } else {
            parse_credentials(root.get(client_id))?
                .map(|credentials| credentials.refresh_token)
                .unwrap_or_default()
        };
        if refresh_token.is_empty() {
            return Err(Error::Auth(
                "stored GOG session has no refresh token; sign in again".to_string(),
            ));
        }
        let mut url = Url::parse(&format!("{}/token", self.auth_base))
            .map_err(|error| Error::Invalid(format!("token URL: {error}")))?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("client_id", client_id)
                .append_pair("client_secret", client_secret)
                .append_pair("grant_type", "refresh_token")
                .append_pair("refresh_token", &refresh_token);
            if without_new_session {
                query.append_pair("without_new_session", "1");
            }
        }
        let response: Value = self
            .http
            .get_json(url.as_str(), None, "token refresh")
            .map_err(|error| Error::Auth(format!("could not refresh the GOG session: {error}")))?;
        // `store_token` takes the write lock itself; release this one first.
        drop(guard);
        self.store_token(client_id, response, Some(&refresh_token))
    }

    fn store_token(
        &self,
        client_id: &str,
        mut response: Value,
        fallback_refresh: Option<&str>,
    ) -> Result<Credentials> {
        let _guard = lock_writes();
        let object = response
            .as_object_mut()
            .ok_or_else(|| Error::Auth("GOG token response is not an object".to_string()))?;
        let access_token = object
            .get("access_token")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if access_token.is_empty() {
            return Err(Error::Auth(
                "GOG token response has no access token".to_string(),
            ));
        }
        if !object.contains_key("refresh_token") {
            if let Some(refresh_token) = fallback_refresh {
                object.insert(
                    "refresh_token".to_string(),
                    Value::String(refresh_token.to_string()),
                );
            }
        }
        let login_time = serde_json::Number::from_f64(now_epoch_f64())
            .ok_or_else(|| Error::Auth("system clock is invalid".to_string()))?;
        object.insert("loginTime".to_string(), Value::Number(login_time));

        let credentials = parse_credentials(Some(&response))?
            .ok_or_else(|| Error::Auth("GOG token response is unreadable".to_string()))?;
        let mut root = self.read_root()?;
        // Keep fields written by other tools for this client id. Known token
        // fields are replaced; unknown metadata survives a refresh.
        let mut entry = match root.remove(client_id) {
            Some(Value::Object(previous)) => previous,
            _ => Map::new(),
        };
        if let Value::Object(response) = response {
            entry.extend(response);
        }
        root.insert(client_id.to_string(), Value::Object(entry));
        self.write_root(&root)?;
        Ok(credentials)
    }

    fn read_root(&self) -> Result<Map<String, Value>> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(error) => return Err(Error::Io(error)),
        };
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|error| Error::Auth(format!("stored auth file is not valid JSON: {error}")))?;
        let map = value
            .as_object()
            .cloned()
            .ok_or_else(|| Error::Auth("stored auth file is not a JSON object".to_string()))?;
        // Older gogdl versions wrote the credentials at the root.
        if map.contains_key("access_token") && map.contains_key("refresh_token") {
            let mut wrapped = Map::new();
            wrapped.insert(CLIENT_ID.to_string(), Value::Object(map));
            return Ok(wrapped);
        }
        Ok(map)
    }

    fn write_root(&self, root: &Map<String, Value>) -> Result<()> {
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let nonce = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(
            ".{}.{}.{}.tmp",
            self.path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("auth"),
            std::process::id(),
            nonce
        ));
        let bytes = serde_json::to_vec_pretty(root)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&temp);
            return Err(Error::Io(error));
        }
        drop(file);
        if let Err(error) = fs::rename(&temp, &self.path) {
            let _ = fs::remove_file(&temp);
            return Err(Error::Io(error));
        }
        let _ = fs::set_permissions(&self.path, fs::Permissions::from_mode(0o600));
        Ok(())
    }
}

fn parse_credentials(value: Option<&Value>) -> Result<Option<Credentials>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    serde_json::from_value(value.clone())
        .map(Some)
        .map_err(|error| Error::Auth(format!("stored auth entry is unreadable: {error}")))
}

fn lock_writes() -> std::sync::MutexGuard<'static, ()> {
    WRITE_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn de_f64<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<f64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    match value {
        Value::Number(number) => Ok(number.as_f64().unwrap_or(0.0)),
        Value::String(text) => Ok(text.parse::<f64>().unwrap_or(0.0)),
        Value::Null => Ok(0.0),
        _ => Ok(0.0),
    }
}

fn de_string<'de, D: Deserializer<'de>>(deserializer: D) -> std::result::Result<String, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text,
        Value::Number(number) => number.to_string(),
        Value::Null => String::new(),
        _ => String::new(),
    })
}

/// Exchange an authorization code using a client with default options.
pub fn exchange_code(auth_path: &Path, code: &str) -> Result<Credentials> {
    let options = crate::client::GogOptions {
        auth_path: auth_path.to_path_buf(),
        ..Default::default()
    };
    crate::client::GogClient::with_options(options)?.login(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials(value: Value) -> Credentials {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn gog_token_fields_are_parsed_and_extra_fields_kept() {
        let parsed = credentials(serde_json::json!({
            "access_token": "a",
            "expires_in": 3600,
            "refresh_token": "r",
            "loginTime": 1_700_000_000.5,
            "user_id": "42",
            "session_id": "99",
            "token_type": "bearer",
            "custom": {"kept": true}
        }));
        assert_eq!(parsed.access_token, "a");
        assert_eq!(parsed.refresh_token, "r");
        assert_eq!(parsed.user_id, "42");
        assert!(parsed.extra.contains_key("custom"));
        assert!(!parsed.is_expired_at(1_700_000_100.0));
        assert!(parsed.is_expired_at(1_700_003_600.0));
    }

    #[test]
    fn string_numbers_are_accepted() {
        let parsed = credentials(serde_json::json!({
            "access_token": "a",
            "expires_in": "3600",
            "loginTime": "1700000000",
            "user_id": 42
        }));
        assert_eq!(parsed.expires_in, 3600.0);
        assert_eq!(parsed.user_id, "42");
    }
}
