//! GOG cloud saves.
//!
//! The wire format follows Galaxy: objects are gzip streams named
//! `<save-directory>/<relative path>`, and the ETag is the MD5 of the compressed
//! stream. Local file metadata is hashed the same way, with a zero gzip mtime,
//! so hashes are stable across gogdl, Quark and this crate.

use crate::client::{GogClient, Platform};
use crate::clock::{format_rfc3339, now_epoch_f64, parse_rfc3339};
use crate::error::{Error, Result};
use crate::http::{check_status, read_json};
use crate::paths::{join_inside, safe_relative, safe_save_dir, validate_product_id};
use flate2::read::GzDecoder;
use flate2::{Compression, GzBuilder};
use md5::{Digest, Md5};
use reqwest::blocking::Body;
use reqwest::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, ETAG,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

const USER_AGENT: &str =
    "GOGGalaxyCommunicationService/2.0.13.27 (Windows_32bit) dont_sync_marker/true installation_source/gog";
const PLACEHOLDER_HASH: &str = "aadd86936a80ee8a369579c3926f1b3c";
const MAX_SAVE_BYTES: usize = 8 * 1024 * 1024 * 1024;

/// A file present in GOG cloud storage.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CloudSaveFile {
    /// Path relative to the save directory.
    pub name: String,
    /// Compressed size, when published.
    pub size: u64,
    /// MD5 of the compressed object.
    pub hash: String,
    /// Timestamp text as published by GOG.
    pub last_modified: String,
    /// Parsed Unix timestamp.
    pub timestamp: f64,
}

/// Result of a sync decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveAction {
    /// Local files were uploaded.
    Upload,
    /// Cloud files were downloaded.
    Download,
    /// Nothing changed.
    None,
    /// Both sides changed; no file was touched.
    Conflict,
}

/// Restricts a sync to one direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveMode {
    /// Normal two-way sync.
    #[default]
    Sync,
    /// Never upload.
    DownloadOnly,
    /// Never download.
    UploadOnly,
}

/// Overrides the sync decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveForce {
    /// Use the timestamp decision.
    #[default]
    None,
    /// Upload every local file.
    Upload,
    /// Download every cloud file.
    Download,
}

/// Request for `save_sync`.
#[derive(Clone, Debug)]
pub struct SaveSyncRequest {
    /// Product id.
    pub product_id: String,
    /// Local save folder.
    pub path: PathBuf,
    /// Platform whose build publishes the cloud client credentials.
    pub platform: Platform,
    /// Cloud save directory, default `__default`.
    pub dir_name: String,
    /// Timestamp of the previous sync.
    pub timestamp: f64,
    /// Direction restriction.
    pub mode: SaveMode,
    /// Force mode.
    pub force: SaveForce,
}

impl SaveSyncRequest {
    /// Request with `__default`, normal sync and the input timestamp.
    pub fn new(product_id: impl Into<String>, path: impl Into<PathBuf>, timestamp: f64) -> Self {
        Self {
            product_id: product_id.into(),
            path: path.into(),
            platform: Platform::Windows,
            dir_name: "__default".to_string(),
            timestamp,
            mode: SaveMode::Sync,
            force: SaveForce::None,
        }
    }
}

/// Result of a cloud save sync.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SaveSyncReport {
    /// Decision taken.
    pub action: SaveAction,
    /// Timestamp to store for the next sync.
    pub timestamp: f64,
    /// Number of uploaded files.
    pub uploaded: u64,
    /// Number of downloaded files.
    pub downloaded: u64,
    /// Number of cloud files deleted.
    pub deleted_remote: u64,
    /// Number of local files deleted.
    pub deleted_local: u64,
    /// Local file count before the sync.
    pub local_files: u64,
    /// Cloud file count before the sync.
    pub cloud_files: u64,
    /// Human-readable notes.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug)]
struct LocalSave {
    relative: String,
    absolute: PathBuf,
    mtime: f64,
    hash: String,
}

#[derive(Clone, Debug)]
struct SaveContext {
    token: String,
    user_id: String,
    client_id: String,
}

impl GogClient {
    /// List cloud save files for a product.
    pub fn save_files(
        &self,
        product_id: &str,
        platform: Platform,
        dir_name: &str,
    ) -> Result<Vec<CloudSaveFile>> {
        validate_product_id(product_id)?;
        let dir_name = safe_save_dir(dir_name)?;
        let context = self.save_context(product_id, platform)?;
        self.list_cloud_files(&context, &dir_name)
    }

    /// Download, upload and reconcile a save folder.
    pub fn save_sync(&self, request: &SaveSyncRequest) -> Result<SaveSyncReport> {
        validate_product_id(&request.product_id)?;
        let dir_name = safe_save_dir(&request.dir_name)?;
        fs::create_dir_all(&request.path)?;
        let root = fs::canonicalize(&request.path)?;
        let context = self.save_context(&request.product_id, request.platform)?;
        let cloud = self.list_cloud_files(&context, &dir_name)?;
        let local = scan_local(&root)?;

        let mut notes = Vec::new();
        let local_by_name: BTreeMap<&str, &LocalSave> = local
            .iter()
            .map(|file| (file.relative.as_str(), file))
            .collect();
        let cloud_by_name: BTreeMap<&str, &CloudSaveFile> = cloud
            .iter()
            .filter(|file| file.hash != PLACEHOLDER_HASH)
            .map(|file| (file.name.as_str(), file))
            .collect();

        let local_only: Vec<&LocalSave> = local
            .iter()
            .filter(|file| !cloud_by_name.contains_key(file.relative.as_str()))
            .collect();
        let cloud_only: Vec<&CloudSaveFile> = cloud_by_name
            .values()
            .filter(|file| !local_by_name.contains_key(file.name.as_str()))
            .copied()
            .collect();

        let updated_local: Vec<&LocalSave> = local
            .iter()
            .filter(|file| file.mtime > request.timestamp + 0.000_001)
            .collect();
        let updated_cloud: Vec<&CloudSaveFile> = cloud_by_name
            .values()
            .filter(|file| file.timestamp > request.timestamp + 0.000_001)
            .copied()
            .collect();
        // A file missing on one side and unchanged on the other is a deletion,
        // not a new file. The timestamps tell the two cases apart. Files with
        // an unknown timestamp (0) never drive a deletion.
        let stale_cloud_only = cloud_only
            .iter()
            .any(|file| file.timestamp > 0.0 && file.timestamp <= request.timestamp + 0.000_001);
        let stale_local_only = local_only
            .iter()
            .any(|file| file.mtime > 0.0 && file.mtime <= request.timestamp + 0.000_001);

        let mut action = if local.is_empty() && cloud_by_name.is_empty() {
            SaveAction::None
        } else if local.is_empty() {
            // An empty local folder is usually a new install or a wrong path.
            // Restore the cloud instead of deleting every remote save.
            SaveAction::Download
        } else if cloud_by_name.is_empty() {
            // The cloud namespace is empty: publish the local folder.
            SaveAction::Upload
        } else if updated_local.is_empty() && !updated_cloud.is_empty() {
            SaveAction::Download
        } else if !updated_local.is_empty() && updated_cloud.is_empty() {
            SaveAction::Upload
        } else if updated_local.is_empty() && updated_cloud.is_empty() {
            match (stale_local_only, stale_cloud_only) {
                (true, true) => SaveAction::Conflict,
                (true, false) => SaveAction::Download,
                (false, true) => SaveAction::Upload,
                (false, false) => SaveAction::None,
            }
        } else {
            SaveAction::Conflict
        };

        if request.force != SaveForce::None {
            action = match request.force {
                SaveForce::Upload => SaveAction::Upload,
                SaveForce::Download => SaveAction::Download,
                SaveForce::None => action,
            };
        }

        if request.mode == SaveMode::DownloadOnly && action == SaveAction::Upload {
            notes.push("Local files are newer; upload is not allowed".to_string());
            return Ok(report(
                SaveAction::None,
                request.timestamp,
                &local,
                &cloud_by_name,
                notes,
            ));
        }
        if request.mode == SaveMode::UploadOnly && action == SaveAction::Download {
            notes.push("Cloud files are newer; download is not allowed".to_string());
            return Ok(report(
                SaveAction::None,
                request.timestamp,
                &local,
                &cloud_by_name,
                notes,
            ));
        }

        let mut uploaded = 0u64;
        let mut downloaded = 0u64;
        let mut deleted_remote = 0u64;
        let mut deleted_local = 0u64;

        match action {
            SaveAction::Upload => {
                notes.push("Uploading files to GOG cloud".to_string());
                let selected: Vec<&LocalSave> =
                    if request.force == SaveForce::Upload || cloud_by_name.is_empty() {
                        local.iter().collect()
                    } else {
                        updated_local.clone()
                    };
                for file in selected {
                    if let Some(cloud_file) = cloud_by_name.get(file.relative.as_str()) {
                        if cloud_file.hash == file.hash {
                            continue;
                        }
                    }
                    self.upload_file(&context, &dir_name, file)?;
                    uploaded += 1;
                }
                for file in &cloud_only {
                    if local_by_name.contains_key(file.name.as_str()) {
                        continue;
                    }
                    self.delete_cloud_file(&context, &dir_name, &file.name)?;
                    deleted_remote += 1;
                }
            }
            SaveAction::Download => {
                notes.push("Downloading files from GOG cloud".to_string());
                let selected: Vec<&CloudSaveFile> =
                    if request.force == SaveForce::Download || local.is_empty() {
                        cloud_by_name.values().copied().collect()
                    } else {
                        updated_cloud.clone()
                    };
                for file in selected {
                    self.download_file(&context, &dir_name, &root, file)?;
                    downloaded += 1;
                }
                for file in &local_only {
                    if cloud_by_name.contains_key(file.relative.as_str()) {
                        continue;
                    }
                    let relative = safe_relative(&file.relative)?;
                    crate::paths::remove_file_and_empty_parents(&root, &relative);
                    deleted_local += 1;
                }
            }
            SaveAction::Conflict => {
                notes.push(
                    "Files in conflict: both local and cloud saves changed. Use force upload or force download."
                        .to_string(),
                );
            }
            SaveAction::None => {
                notes.push("Nothing to do".to_string());
            }
        }

        // A conflict must keep the previous timestamp. Otherwise the next
        // normal run sees no change and silently drops the conflict.
        let timestamp = if action == SaveAction::Conflict {
            request.timestamp
        } else {
            now_epoch_f64()
        };
        Ok(
            report(action, timestamp, &local, &cloud_by_name, notes).with_counts(
                uploaded,
                downloaded,
                deleted_remote,
                deleted_local,
            ),
        )
    }

    /// Delete every cloud save object in a directory.
    pub fn save_clear(
        &self,
        product_id: &str,
        platform: Platform,
        dir_name: &str,
    ) -> Result<usize> {
        validate_product_id(product_id)?;
        let dir_name = safe_save_dir(dir_name)?;
        let context = self.save_context(product_id, platform)?;
        let files = self.list_cloud_files(&context, &dir_name)?;
        let mut deleted = 0;
        for file in files {
            self.delete_cloud_file(&context, &dir_name, &file.name)?;
            deleted += 1;
        }
        Ok(deleted)
    }

    fn save_context(&self, product_id: &str, platform: Platform) -> Result<SaveContext> {
        let builds = self.builds(product_id, platform, None)?;
        let build = builds.select(None, None)?;
        let link = build
            .link
            .as_deref()
            .filter(|link| !link.trim().is_empty())
            .ok_or_else(|| Error::Unsupported("build has no cloud save metadata".to_string()))?;
        let meta = self
            .http
            .get_zlib_json(link, None, "cloud save build metadata")?;
        let client_id = meta
            .get("clientId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let client_secret = meta
            .get("clientSecret")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let token = self.auth.token_for(&client_id, &client_secret)?;
        let user_id = match self
            .auth
            .credentials_for(&client_id)?
            .map(|credentials| credentials.user_id)
            .filter(|value| !value.is_empty())
        {
            Some(user_id) => user_id,
            None => self.auth.user_id()?,
        };
        Ok(SaveContext {
            token,
            user_id,
            client_id,
        })
    }

    fn list_cloud_files(
        &self,
        context: &SaveContext,
        dir_name: &str,
    ) -> Result<Vec<CloudSaveFile>> {
        let url = format!(
            "{}/v1/{}/{}",
            self.endpoints.cloud, context.user_id, context.client_id
        );
        let response = self
            .http
            .client()
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {}", context.token))
            .header(ACCEPT_ENCODING, "identity")
            .header("Accept", "application/json")
            .header("X-Object-Meta-User-Agent", USER_AGENT)
            .header("User-Agent", USER_AGENT)
            .send()?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        let response = check_status(response, "cloud save list")?;
        let value: Value = read_json(response, "cloud save list")?;
        let entries = value
            .as_array()
            .or_else(|| value.get("files").and_then(Value::as_array))
            .ok_or_else(|| Error::Invalid("cloud save list is not an array".to_string()))?;
        let prefix = format!("{dir_name}/");
        let mut files = Vec::new();
        for entry in entries {
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let Some(relative) = name.strip_prefix(&prefix) else {
                continue;
            };
            if relative.is_empty() || safe_relative(relative).is_err() {
                continue;
            }
            let hash = entry
                .get("hash")
                .or_else(|| entry.get("md5"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            let last_modified = entry
                .get("last_modified")
                .or_else(|| entry.get("lastModified"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let timestamp = parse_rfc3339(&last_modified).unwrap_or(0.0);
            let size = entry.get("size").and_then(Value::as_u64).unwrap_or(0);
            files.push(CloudSaveFile {
                name: relative.to_string(),
                size,
                hash,
                last_modified,
                timestamp,
            });
        }
        files.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(files)
    }

    fn cloud_base(&self, context: &SaveContext) -> String {
        format!(
            "{}/v1/{}/{}",
            self.endpoints.cloud, context.user_id, context.client_id
        )
    }

    fn object_url(&self, context: &SaveContext, dir_name: &str, relative: &str) -> Result<String> {
        let relative = safe_relative(relative)?;
        let mut url = Url::parse(&self.cloud_base(context))
            .map_err(|error| Error::Invalid(format!("cloud save URL: {error}")))?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| Error::Invalid("cloud save URL is not hierarchical".to_string()))?;
            segments.push(dir_name);
            for component in relative.components() {
                if let std::path::Component::Normal(part) = component {
                    segments.push(&part.to_string_lossy());
                }
            }
        }
        Ok(url.into())
    }

    fn upload_file(&self, context: &SaveContext, dir_name: &str, file: &LocalSave) -> Result<()> {
        let target = self.object_url(context, dir_name, &file.relative)?;
        let parent = file
            .absolute
            .parent()
            .ok_or_else(|| Error::Invalid(format!("save has no parent: {}", file.relative)))?;
        let temp = parent.join(format!(
            ".gogdl-quarked-save-{}-{}.tmp",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let result = (|| -> Result<()> {
            let compressed = compress_to_temp(&file.absolute, &temp)?;
            let size = fs::metadata(&temp)?.len();
            let modified = format_rfc3339(file.mtime as i64);
            let handle = File::open(&temp)?;
            let response = self
                .http
                .client()
                .put(target)
                .header(AUTHORIZATION, format!("Bearer {}", context.token))
                .header(CONTENT_ENCODING, "gzip")
                .header(CONTENT_TYPE, "application/octet-stream")
                .header(CONTENT_LENGTH, size.to_string())
                .header(ETAG, compressed.clone())
                .header("X-Object-Meta-LocalLastModified", modified)
                .header("X-Object-Meta-User-Agent", USER_AGENT)
                .header("User-Agent", USER_AGENT)
                .body(Body::new(handle))
                .send()?;
            check_status(response, "cloud save upload")?;
            Ok(())
        })();
        let _ = fs::remove_file(&temp);
        result
    }

    fn download_file(
        &self,
        context: &SaveContext,
        dir_name: &str,
        root: &Path,
        file: &CloudSaveFile,
    ) -> Result<()> {
        let relative = safe_relative(&file.name)?;
        let target = join_inside(root, &relative)?;
        let parent = target
            .parent()
            .ok_or_else(|| Error::Invalid(format!("save has no parent: {}", file.name)))?;
        reject_symlink_parents(root, parent)?;
        fs::create_dir_all(parent)?;
        reject_symlink_parents(root, parent)?;
        let temp = parent.join(format!(
            ".gogdl-quarked-save-{}-{}.tmp",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let url = self.object_url(context, dir_name, &file.name)?;
        let response = self
            .http
            .client()
            .get(url)
            .header(AUTHORIZATION, format!("Bearer {}", context.token))
            .header(ACCEPT_ENCODING, "identity")
            .header("X-Object-Meta-User-Agent", USER_AGENT)
            .header("User-Agent", USER_AGENT)
            .send()?;
        let response = check_status(response, "cloud save download")?;
        let compressed = response
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.to_ascii_lowercase().contains("gzip"))
            .unwrap_or(false);
        let modified = response
            .headers()
            .get("X-Object-Meta-LocalLastModified")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_rfc3339)
            .unwrap_or(file.timestamp);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(&temp)?;
        let result = (|| -> Result<()> {
            let mut reader = BufReader::new(response);
            let gzip = if compressed {
                true
            } else {
                let buffer = reader.fill_buf()?;
                buffer.starts_with(&[0x1f, 0x8b])
            };
            if gzip {
                let mut decoder = GzDecoder::new(reader);
                copy_limited(&mut decoder, &mut output, MAX_SAVE_BYTES)?;
            } else {
                copy_limited(&mut reader, &mut output, MAX_SAVE_BYTES)?;
            }
            output.sync_all()?;
            Ok(())
        })();
        drop(output);
        if let Err(error) = result {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        if let Err(error) = fs::rename(&temp, &target) {
            let _ = fs::remove_file(&temp);
            return Err(Error::Io(error));
        }
        set_mtime(&target, modified)?;
        Ok(())
    }

    fn delete_cloud_file(
        &self,
        context: &SaveContext,
        dir_name: &str,
        relative: &str,
    ) -> Result<()> {
        let url = self.object_url(context, dir_name, relative)?;
        let response = self
            .http
            .client()
            .delete(url)
            .header(AUTHORIZATION, format!("Bearer {}", context.token))
            .header(ACCEPT_ENCODING, "identity")
            .header("X-Object-Meta-User-Agent", USER_AGENT)
            .header("User-Agent", USER_AGENT)
            .send()?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(());
        }
        check_status(response, "cloud save delete").map(|_| ())
    }
}

fn report(
    action: SaveAction,
    timestamp: f64,
    local: &[LocalSave],
    cloud: &BTreeMap<&str, &CloudSaveFile>,
    notes: Vec<String>,
) -> SaveSyncReport {
    SaveSyncReport {
        action,
        timestamp,
        uploaded: 0,
        downloaded: 0,
        deleted_remote: 0,
        deleted_local: 0,
        local_files: local.len() as u64,
        cloud_files: cloud.len() as u64,
        notes,
    }
}

impl SaveSyncReport {
    fn with_counts(
        mut self,
        uploaded: u64,
        downloaded: u64,
        deleted_remote: u64,
        deleted_local: u64,
    ) -> Self {
        self.uploaded = uploaded;
        self.downloaded = downloaded;
        self.deleted_remote = deleted_remote;
        self.deleted_local = deleted_local;
        self
    }
}

/// Refuse a symlinked directory between the save root and a downloaded file.
/// The second call also catches a directory created through a racing symlink.
fn reject_symlink_parents(root: &Path, parent: &Path) -> Result<()> {
    let relative = parent
        .strip_prefix(root)
        .map_err(|_| Error::UnsafePath(parent.display().to_string()))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component);
        if let Ok(metadata) = fs::symlink_metadata(&current) {
            if metadata.file_type().is_symlink() {
                return Err(Error::UnsafePath(format!(
                    "save path uses a symlink: {}",
                    current.display()
                )));
            }
        }
    }
    Ok(())
}

fn scan_local(root: &Path) -> Result<Vec<LocalSave>> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let entries = fs::read_dir(&directory)?;
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                stack.push(path);
                continue;
            }
            if !metadata.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(".gogdl-quarked-save-") {
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|_| Error::Invalid("save path left its root".to_string()))?
                .to_string_lossy()
                .replace('\\', "/");
            if safe_relative(&relative).is_err() {
                continue;
            }
            let (hash, _size) = gzip_md5(&path)?;
            let mtime = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs_f64())
                .unwrap_or(0.0);
            files.push(LocalSave {
                relative,
                absolute: path,
                mtime,
                hash,
            });
        }
    }
    files.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(files)
}

fn gzip_md5(path: &Path) -> Result<(String, u64)> {
    let source = File::open(path)?;
    let mut reader = BufReader::with_capacity(1024 * 1024, source);
    let mut sink = HashSink::default();
    {
        let mut encoder = GzBuilder::new()
            .mtime(0)
            .operating_system(3)
            .write(&mut sink, Compression::new(6));
        std::io::copy(&mut reader, &mut encoder)?;
        encoder.finish()?;
    }
    Ok(sink.finish())
}

fn compress_to_temp(source: &Path, temp: &Path) -> Result<String> {
    let mut input = BufReader::with_capacity(1024 * 1024, File::open(source)?);
    let output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(temp)?;
    let mut writer = BufWriter::new(output);
    {
        let mut encoder = GzBuilder::new()
            .mtime(0)
            .operating_system(3)
            .write(&mut writer, Compression::new(6));
        std::io::copy(&mut input, &mut encoder)?;
        encoder.finish()?;
    }
    writer.flush()?;
    writer.get_ref().sync_all()?;
    let mut reader = BufReader::new(File::open(temp)?);
    let mut hasher = Md5::new();
    std::io::copy(&mut reader, &mut HashWriter(&mut hasher))?;
    Ok(format!("{:x}", hasher.finalize()))
}

fn copy_limited(reader: &mut dyn Read, writer: &mut dyn Write, limit: usize) -> Result<()> {
    let mut limited = reader.take(limit as u64 + 1);
    let copied = std::io::copy(&mut limited, writer)?;
    if copied > limit as u64 {
        return Err(Error::Invalid(
            "cloud save is larger than the supported limit".to_string(),
        ));
    }
    Ok(())
}

fn set_mtime(path: &Path, timestamp: f64) -> Result<()> {
    if !timestamp.is_finite() || timestamp <= 0.0 {
        return Ok(());
    }
    let file = OpenOptions::new().write(true).open(path)?;
    let time = UNIX_EPOCH + Duration::from_secs_f64(timestamp);
    file.set_times(fs::FileTimes::new().set_modified(time))?;
    Ok(())
}

#[derive(Default)]
struct HashSink {
    digest: Md5,
    length: u64,
}

impl HashSink {
    fn finish(self) -> (String, u64) {
        (format!("{:x}", self.digest.finalize()), self.length)
    }
}

impl Write for HashSink {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.digest.update(buffer);
        self.length = self.length.saturating_add(buffer.len() as u64);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct HashWriter<'a>(&'a mut Md5);

impl Write for HashWriter<'_> {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0.update(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_hash_matches_the_gogdl_algorithm() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("save.dat");
        fs::write(&path, b"hello").unwrap();
        let (first, size) = gzip_md5(&path).unwrap();
        let (second, _) = gzip_md5(&path).unwrap();
        assert_eq!(first, second);
        assert_eq!(size, 25);
        // Byte-for-byte output of Python gzip.compress(b"hello", 6, mtime=0),
        // which is what gogdl and GOG Galaxy upload.
        assert_eq!(first, "88c6a20bcc2a885943d8d8cb4de9af09");
    }

    #[test]
    fn scan_ignores_symlinks_and_temporary_files() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("slot")).unwrap();
        fs::write(directory.path().join("slot/a.sav"), b"a").unwrap();
        fs::write(directory.path().join(".gogdl-quarked-save-x.tmp"), b"x").unwrap();
        std::os::unix::fs::symlink(
            directory.path().join("slot/a.sav"),
            directory.path().join("link.sav"),
        )
        .unwrap();
        let files = scan_local(directory.path()).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].relative, "slot/a.sav");
    }

    #[test]
    fn download_refuses_a_symlinked_parent() {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("real")).unwrap();
        std::os::unix::fs::symlink(directory.path().join("real"), directory.path().join("link"))
            .unwrap();
        assert!(reject_symlink_parents(directory.path(), &directory.path().join("link")).is_err());
        assert!(
            reject_symlink_parents(directory.path(), &directory.path().join("real/new")).is_ok()
        );
    }

    #[test]
    fn timestamps_round_trip() {
        let value = "2025-12-09T10:00:00+00:00";
        let parsed = parse_rfc3339(value).unwrap();
        assert_eq!(format_rfc3339(parsed as i64), value);
    }
}
