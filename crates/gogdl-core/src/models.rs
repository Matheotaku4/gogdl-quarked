//! Data returned by the GOG content system.

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One published build.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Build {
    /// Build identifier.
    #[serde(rename = "build_id", alias = "buildId", deserialize_with = "de_string")]
    pub build_id: String,
    /// Human version name.
    #[serde(rename = "version_name", alias = "versionName", default)]
    pub version_name: Option<String>,
    /// Branch name, or `None` for the default branch.
    #[serde(default)]
    pub branch: Option<String>,
    /// Content system generation. Only generation 2 is supported.
    #[serde(default)]
    pub generation: Option<u32>,
    /// Link to the zlib-compressed build metadata.
    #[serde(default)]
    pub link: Option<String>,
    /// Remaining fields are not needed by the installer.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// Response of `/products/<id>/os/<platform>/builds`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BuildsResponse {
    /// Number of builds returned.
    #[serde(default)]
    pub total_count: u64,
    /// Build list.
    #[serde(default)]
    pub items: Vec<Build>,
}

impl BuildsResponse {
    /// Select a build.
    ///
    /// An explicit build id wins. A branch selects that branch. Otherwise the
    /// first build without a branch is used, then the first build.
    pub fn select(&self, branch: Option<&str>, build_id: Option<&str>) -> Result<Build> {
        if self.items.is_empty() {
            return Err(Error::NotFound("no build for this platform".to_string()));
        }
        if let Some(build_id) = build_id.filter(|value| !value.trim().is_empty()) {
            return self
                .items
                .iter()
                .find(|build| build.build_id == build_id)
                .cloned()
                .ok_or_else(|| Error::NotFound(format!("build {build_id}")));
        }
        if let Some(branch) = branch.filter(|value| !value.trim().is_empty()) {
            return self
                .items
                .iter()
                .find(|build| build.branch.as_deref() == Some(branch))
                .cloned()
                .ok_or_else(|| Error::NotFound(format!("branch {branch}")));
        }
        self.items
            .iter()
            .find(|build| build.branch.is_none())
            .or_else(|| self.items.first())
            .cloned()
            .ok_or_else(|| Error::NotFound("default build".to_string()))
    }
}

/// Build metadata, after zlib decompression.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildMeta {
    /// Product id at the root of this build.
    #[serde(
        rename = "baseProductId",
        alias = "base_product_id",
        default,
        deserialize_with = "de_string"
    )]
    pub base_product_id: String,
    /// Folder the game is installed into.
    #[serde(
        rename = "installDirectory",
        alias = "install_directory",
        default,
        deserialize_with = "de_string"
    )]
    pub install_directory: String,
    /// Cloud save client id.
    #[serde(
        rename = "clientId",
        alias = "client_id",
        default,
        deserialize_with = "de_string"
    )]
    pub client_id: String,
    /// Cloud save client secret.
    #[serde(
        rename = "clientSecret",
        alias = "client_secret",
        default,
        deserialize_with = "de_string"
    )]
    pub client_secret: String,
    /// Build id repeated in the metadata.
    #[serde(
        rename = "buildId",
        alias = "build_id",
        default,
        deserialize_with = "de_string"
    )]
    pub build_id: String,
    /// Version name.
    #[serde(rename = "versionName", alias = "version_name", default)]
    pub version_name: Option<String>,
    /// Depot list.
    #[serde(default)]
    pub depots: Vec<DepotMeta>,
    /// Products included in the build.
    #[serde(default)]
    pub products: Vec<ProductMeta>,
    /// Redistributable dependency ids.
    #[serde(default)]
    pub dependencies: Vec<String>,
    /// Remaining fields are kept for diagnostics.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

/// One depot in build metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DepotMeta {
    /// Product that owns the depot.
    #[serde(
        rename = "productId",
        alias = "product_id",
        default,
        deserialize_with = "de_string"
    )]
    pub product_id: String,
    /// Languages present in the depot. `*` means all languages.
    #[serde(default)]
    pub languages: Vec<String>,
    /// Supported bitness, e.g. `32` or `64`. Empty means any.
    #[serde(rename = "osBitness", alias = "os_bitness", default)]
    pub os_bitness: Vec<String>,
    /// Compressed download size.
    #[serde(
        rename = "compressedSize",
        alias = "compressed_size",
        default,
        deserialize_with = "de_u64"
    )]
    pub compressed_size: u64,
    /// Installed size.
    #[serde(default, deserialize_with = "de_u64")]
    pub size: u64,
    /// Depot manifest name.
    #[serde(default, deserialize_with = "de_string")]
    pub manifest: String,
}

/// A product listed in the build metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProductMeta {
    /// Product id.
    #[serde(
        rename = "productId",
        alias = "product_id",
        default,
        deserialize_with = "de_string"
    )]
    pub product_id: String,
    /// Display name.
    #[serde(default)]
    pub name: String,
}

/// A game or pack in the owned library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LibraryGame {
    /// GOG product id.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Vertical cover URL, when GOG publishes one.
    pub cover_url: Option<String>,
    /// `game`, `pack` or `other`.
    pub game_type: String,
}

impl BuildMeta {
    /// Install directory, refusing traversal and absolute paths.
    pub fn safe_install_directory(&self, product_id: &str) -> Result<String> {
        let folder = self.install_directory.trim();
        if folder.is_empty() {
            return Ok(format!("GOG Game {product_id}"));
        }
        super::paths::safe_folder(folder)
    }
}

fn de_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<String, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::String(text) => text,
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    })
}

fn de_u64<'de, D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<u64, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(match value {
        Value::Number(number) => number.as_u64().unwrap_or(0),
        Value::String(text) => text.parse().unwrap_or(0),
        _ => 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_selection_prefers_the_default_branch() {
        let builds: BuildsResponse = serde_json::from_value(serde_json::json!({
            "total_count": 2,
            "items": [
                {"build_id": "2", "branch": "beta", "generation": 2, "link": "https://x/beta"},
                {"build_id": "1", "branch": null, "generation": 2, "link": "https://x/base"}
            ]
        }))
        .unwrap();
        assert_eq!(builds.select(None, None).unwrap().build_id, "1");
        assert_eq!(builds.select(Some("beta"), None).unwrap().build_id, "2");
        assert_eq!(builds.select(None, Some("2")).unwrap().build_id, "2");
        assert!(builds.select(Some("missing"), None).is_err());
    }

    #[test]
    fn build_metadata_accepts_camel_case_and_strings() {
        let meta: BuildMeta = serde_json::from_value(serde_json::json!({
            "baseProductId": 1207658695u64,
            "installDirectory": "Heroic/Game",
            "clientId": "cid",
            "clientSecret": "secret",
            "buildId": "b1",
            "depots": [{
                "productId": "1207658695",
                "languages": ["en-US", "*"],
                "osBitness": ["64"],
                "compressedSize": "100",
                "size": 200,
                "manifest": "abc"
            }],
            "products": [{"productId": "1207658695", "name": "Game"}]
        }))
        .unwrap();
        assert_eq!(meta.base_product_id, "1207658695");
        assert_eq!(meta.depots[0].compressed_size, 100);
        assert_eq!(meta.safe_install_directory("1").unwrap(), "Heroic/Game");
        let bad: BuildMeta = serde_json::from_value(serde_json::json!({
            "installDirectory": "../../etc"
        }))
        .unwrap();
        assert!(bad.safe_install_directory("1").is_err());
    }
}
