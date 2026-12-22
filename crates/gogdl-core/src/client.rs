//! Client construction and shared configuration.

use crate::auth::{login_url, Auth, AuthStatus, Credentials};
use crate::error::{Error, Result};
use crate::http::Http;
use crate::models::{BuildsResponse, LibraryGame};
use crate::paths::validate_product_id;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;
use url::Url;

/// GOG endpoint overrides, mainly for tests and mirrors.
#[derive(Clone, Debug)]
pub struct Endpoints {
    /// `https://auth.gog.com`
    pub auth: String,
    /// `https://embed.gog.com`
    pub embed: String,
    /// `https://api.gog.com`
    pub api: String,
    /// `https://content-system.gog.com`
    pub content_system: String,
    /// `https://gog-cdn-fastly.gog.com`
    pub cdn: String,
    /// `https://cloudstorage.gog.com`
    pub cloud: String,
    /// `https://gameplay.gog.com`
    pub gameplay: String,
    /// `https://users.gog.com`
    pub users: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            auth: "https://auth.gog.com".to_string(),
            embed: "https://embed.gog.com".to_string(),
            api: "https://api.gog.com".to_string(),
            content_system: "https://content-system.gog.com".to_string(),
            cdn: "https://gog-cdn-fastly.gog.com".to_string(),
            cloud: "https://cloudstorage.gog.com".to_string(),
            gameplay: "https://gameplay.gog.com".to_string(),
            users: "https://users.gog.com".to_string(),
        }
    }
}

impl Endpoints {
    fn normalize(mut self) -> Self {
        for endpoint in [
            &mut self.auth,
            &mut self.embed,
            &mut self.api,
            &mut self.content_system,
            &mut self.cdn,
            &mut self.cloud,
            &mut self.gameplay,
            &mut self.users,
        ] {
            while endpoint.ends_with('/') {
                endpoint.pop();
            }
        }
        self
    }
}

/// Options for a `GogClient`.
#[derive(Clone, Debug)]
pub struct GogOptions {
    /// Path to the auth JSON file, shared with gogdl.
    pub auth_path: PathBuf,
    /// GOG endpoints. Tests point these at a local server.
    pub endpoints: Endpoints,
    /// Per-request timeout.
    pub timeout: Duration,
    /// Retry count for transient failures.
    pub retries: u32,
    /// HTTP user agent.
    pub user_agent: String,
    /// Language used for metadata requests and the `X-Gog-Lc` header.
    pub locale: String,
    /// Refuse redirects whose target is not a loopback HTTP endpoint.
    /// Enabled with `GOGDL_QUARKED_TEST_ENDPOINTS`.
    pub restrict_redirects_to_local: bool,
}

impl Default for GogOptions {
    fn default() -> Self {
        Self {
            auth_path: default_auth_path(),
            endpoints: Endpoints::default(),
            timeout: Duration::from_secs(45),
            retries: 4,
            user_agent: format!("gogdl-quarked/{}", env!("CARGO_PKG_VERSION")),
            locale: "en-US".to_string(),
            restrict_redirects_to_local: false,
        }
    }
}

/// Default auth file: `$XDG_CONFIG_HOME/gogdl-quarked/auth.json`.
pub fn default_auth_path() -> PathBuf {
    if let Some(path) = std::env::var_os("GOGDL_QUARKED_AUTH") {
        if !path.is_empty() {
            return PathBuf::from(path);
        }
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("gogdl-quarked").join("auth.json")
}

/// Platforms accepted by the CLI and the installer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    /// Windows builds, run through Proton or another compatibility layer.
    Windows,
}

impl Platform {
    /// GOG platform path segment.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
        }
    }
}

impl std::fmt::Display for Platform {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for Platform {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "windows" | "win" => Ok(Self::Windows),
            "linux" | "mac" | "macos" | "osx" => Err(Error::Unsupported(format!(
                "gogdl-quarked downloads Windows games only; {value} builds are not supported"
            ))),
            other => Err(Error::Unsupported(format!("unknown platform {other}"))),
        }
    }
}

/// Entry point of the library. One client can serve one account and many
/// concurrent operations; the HTTP client and auth store are thread-safe.
#[derive(Clone)]
pub struct GogClient {
    pub(crate) http: Http,
    pub(crate) auth: Auth,
    pub(crate) endpoints: Endpoints,
    pub(crate) locale: String,
}

impl GogClient {
    /// Client with default options and the default auth path.
    pub fn new() -> Result<Self> {
        Self::with_options(GogOptions::default())
    }

    /// Client with explicit options.
    pub fn with_options(options: GogOptions) -> Result<Self> {
        let http = Http::new(
            &options.user_agent,
            options.timeout,
            options.retries,
            options.restrict_redirects_to_local,
        )?;
        let endpoints = options.endpoints.normalize();
        let auth = Auth::new(options.auth_path, http.clone(), endpoints.auth.clone());
        Ok(Self {
            http,
            auth,
            endpoints,
            locale: options.locale,
        })
    }

    /// The authorization page to open in a browser.
    pub fn login_url() -> String {
        login_url()
    }

    /// The auth file path.
    pub fn auth_path(&self) -> &std::path::Path {
        self.auth.path()
    }

    /// Read the stored session status.
    pub fn auth_status(&self) -> Result<AuthStatus> {
        self.auth.status()
    }

    /// Exchange a browser authorization code for a session.
    pub fn login(&self, code: &str) -> Result<Credentials> {
        self.auth.login(code)
    }

    /// Remove the stored session.
    pub fn logout(&self) -> Result<()> {
        self.auth.logout()
    }

    /// GOG account id of the stored session.
    pub fn user_id(&self) -> Result<String> {
        self.auth.user_id()
    }

    /// Builds published for a platform.
    pub fn builds(
        &self,
        product_id: &str,
        platform: Platform,
        password: Option<&str>,
    ) -> Result<BuildsResponse> {
        let product_id = validate_product_id(product_id)?;
        let token = self.auth.token()?;
        let mut url = Url::parse(&format!(
            "{}/products/{product_id}/os/{}/builds",
            self.endpoints.content_system,
            platform.as_str()
        ))
        .map_err(|error| Error::Invalid(format!("build URL: {error}")))?;
        url.query_pairs_mut().append_pair("generation", "2");
        if let Some(password) = password.filter(|value| !value.is_empty()) {
            url.query_pairs_mut().append_pair("password", password);
        }
        self.http.get_json(url.as_str(), Some(&token), "GOG builds")
    }

    /// Owned library. See `library::Library`.
    pub fn library(&self) -> Result<Vec<LibraryGame>> {
        crate::library::fetch_library(self)
    }

    /// Owned product ids, without titles.
    pub fn owned_ids(&self) -> Result<Vec<String>> {
        crate::library::fetch_owned_ids(self)
    }
}

impl Default for GogClient {
    fn default() -> Self {
        Self::new().expect("default HTTP client")
    }
}
