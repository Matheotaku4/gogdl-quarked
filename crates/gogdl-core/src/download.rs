//! Generation 2 Windows builds: planning, verification and installation.
//!
//! The installer mirrors the GOG content system rather than gogdl's process
//! layout. It verifies at chunk granularity, writes chunks at their final
//! offset, and can therefore resume a file, repair one corrupt chunk, or fill a
//! file with several workers without a serial writer.

use crate::client::{GogClient, Platform};
use crate::disk::ensure_space;
use crate::error::{Error, Result};
use crate::http::{check_status, read_bytes, Http};
use crate::models::{Build, BuildMeta, BuildsResponse, DepotMeta};
use crate::paths::{
    join_inside, safe_folder, safe_link_target, safe_relative, validate_product_id,
};
use flate2::read::ZlibDecoder;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

const STATE_DIR: &str = ".gogdl-quarked";
const STATE_FILE: &str = "state.json";
const MAX_CHUNK_BYTES: u64 = 512 * 1024 * 1024;

/// How many DLCs to include.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum DlcMode {
    /// Base game only.
    Skip,
    /// Every owned DLC.
    AllOwned,
    /// Only these product ids.
    Specific(Vec<String>),
}

/// DLC selection, including the "DLC only" install mode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DlcSelection {
    /// Which DLCs to include.
    pub mode: DlcMode,
    /// Leave out the base game depots.
    pub only: bool,
}

impl Default for DlcSelection {
    fn default() -> Self {
        Self {
            mode: DlcMode::Skip,
            only: false,
        }
    }
}

/// A chunk of a depot file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Chunk {
    /// Product that serves the chunk.
    pub product_id: String,
    /// MD5 of the decompressed chunk.
    pub md5: String,
    /// MD5 of the compressed chunk.
    pub compressed_md5: String,
    /// Decompressed size.
    pub size: u64,
    /// Compressed size, when published.
    pub compressed_size: u64,
}

/// One file in an install plan.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlannedFile {
    /// Absolute destination.
    pub path: PathBuf,
    /// Path below the install root or support root.
    pub relative: PathBuf,
    /// Owning product.
    pub product_id: String,
    /// Full file MD5, when published.
    pub md5: Option<String>,
    /// Chunks in file order.
    pub chunks: Vec<Chunk>,
    /// Needs the executable bit.
    pub executable: bool,
    /// Belongs to the support tree.
    pub support: bool,
}

impl PlannedFile {
    /// Decompressed file size.
    pub fn size(&self) -> u64 {
        self.chunks.iter().map(|chunk| chunk.size).sum()
    }
}

/// One symlink in an install plan.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlannedLink {
    /// Absolute link path.
    pub path: PathBuf,
    /// Relative link target.
    pub target: String,
}

/// Everything the installer needs, computed before any write.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstallPlan {
    /// Base product.
    pub product_id: String,
    /// Selected build.
    pub build_id: String,
    /// Version name.
    pub version_name: Option<String>,
    /// Folder name published by GOG.
    pub folder_name: String,
    /// Absolute install folder.
    pub install_dir: PathBuf,
    /// Absolute support folder.
    pub support_dir: PathBuf,
    /// Files to write.
    pub files: Vec<PlannedFile>,
    /// Directories to create.
    pub dirs: Vec<PathBuf>,
    /// Symlinks to create.
    pub links: Vec<PlannedLink>,
    /// Compressed bytes to transfer for a fresh install.
    pub download_size: u64,
    /// Bytes on disk after install.
    pub disk_size: u64,
    /// Languages present in the build.
    pub languages: Vec<String>,
    /// DLCs included in the build metadata.
    pub dlcs: Vec<DlcInfo>,
}

/// DLC entry in `info` and plans.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DlcInfo {
    /// Product id.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Download and disk sizes per language, with `*` as the total.
    pub size: BTreeMap<String, SizeEntry>,
}

/// Size pair used by the gogdl `info` output.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SizeEntry {
    /// Compressed download size.
    pub download_size: u64,
    /// Installed size.
    pub disk_size: u64,
}

/// Output of `info`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GameInfo {
    /// Base-game sizes keyed by language, with `*` as the total.
    pub size: BTreeMap<String, SizeEntry>,
    /// Base-game installed size. Also lets simple consumers find the size
    /// without walking the language map.
    pub install_size: u64,
    /// Owned DLCs.
    pub dlcs: Vec<DlcInfo>,
    /// Selected build id.
    #[serde(rename = "buildId")]
    pub build_id: String,
    /// Languages in the build.
    pub languages: Vec<String>,
    /// Install folder.
    #[serde(rename = "folder_name")]
    pub folder_name: String,
    /// Redistributable ids.
    pub dependencies: Vec<String>,
    /// Build metadata ETag.
    #[serde(rename = "versionEtag")]
    pub version_etag: Option<String>,
    /// Version name.
    #[serde(rename = "versionName")]
    pub version_name: Option<String>,
    /// Branches other than the default.
    pub available_branches: Vec<Option<String>>,
    /// Platform.
    pub platform: Platform,
}

/// Request for `info`.
#[derive(Clone, Debug)]
pub struct InfoRequest {
    /// Product id.
    pub product_id: String,
    /// Platform.
    pub platform: Platform,
    /// Language.
    pub language: String,
    /// Explicit build id.
    pub build_id: Option<String>,
    /// Branch name.
    pub branch: Option<String>,
    /// Branch password.
    pub branch_password: Option<String>,
}

impl InfoRequest {
    /// Request with the Windows default and `en-US`.
    pub fn new(product_id: impl Into<String>) -> Self {
        Self {
            product_id: product_id.into(),
            platform: Platform::Windows,
            language: "en-US".to_string(),
            build_id: None,
            branch: None,
            branch_password: None,
        }
    }
}

/// Request for a plan, an install or a verification.
#[derive(Clone, Debug)]
pub struct InstallRequest {
    /// Base product id.
    pub product_id: String,
    /// Parent destination; the game folder is appended.
    pub path: PathBuf,
    /// Platform.
    pub platform: Platform,
    /// Language.
    pub language: String,
    /// Explicit build id.
    pub build_id: Option<String>,
    /// Branch name.
    pub branch: Option<String>,
    /// Branch password.
    pub branch_password: Option<String>,
    /// DLC selection.
    pub dlcs: DlcSelection,
    /// Support folder. Defaults to `<install>/gog-support`.
    pub support_path: Option<PathBuf>,
    /// Parallel chunk workers. Zero uses the CPU count.
    pub workers: usize,
    /// Verify all existing chunks even when the file size matches.
    pub repair: bool,
    /// Ignore existing chunks and download everything.
    pub force: bool,
    /// Optional cancellation flag.
    pub cancel: Option<Arc<AtomicBool>>,
}

impl InstallRequest {
    /// Request with Windows, `en-US`, no DLC and the CPU worker count.
    pub fn new(product_id: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        Self {
            product_id: product_id.into(),
            path: path.into(),
            platform: Platform::Windows,
            language: "en-US".to_string(),
            build_id: None,
            branch: None,
            branch_password: None,
            dlcs: DlcSelection::default(),
            support_path: None,
            workers: 0,
            repair: false,
            force: false,
            cancel: None,
        }
    }
}

/// Progress phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressPhase {
    /// Reading metadata.
    Planning,
    /// Checking existing files.
    Verifying,
    /// Fetching chunks.
    Downloading,
    /// Writing links, permissions and metadata.
    Finishing,
    /// Complete.
    Done,
}

/// Progress event.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadProgress {
    /// Current phase.
    pub phase: ProgressPhase,
    /// Bytes downloaded in this run.
    pub downloaded: u64,
    /// Bytes planned for this run.
    pub total: u64,
    /// Files complete.
    pub files_done: u64,
    /// Files in the plan.
    pub files_total: u64,
    /// File currently being worked on.
    pub current_file: Option<String>,
}

/// Receiver of progress events. It is called from worker threads, so it must be
/// thread-safe and should return quickly.
pub trait ProgressSink: Send + Sync {
    /// Receive one event.
    fn on_progress(&self, progress: DownloadProgress);

    /// Receive a human-readable message.
    fn on_message(&self, _message: &str) {}
}

/// Sink that ignores everything.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopProgress;

impl ProgressSink for NoopProgress {
    fn on_progress(&self, _progress: DownloadProgress) {}
}

/// Result of an install.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstallReport {
    /// Product id.
    pub product_id: String,
    /// Build installed.
    pub build_id: String,
    /// Install folder.
    pub install_dir: PathBuf,
    /// Files in the build.
    pub files_total: u64,
    /// Files that needed no chunk.
    pub files_unchanged: u64,
    /// Chunks downloaded.
    pub chunks_downloaded: u64,
    /// Chunks reused.
    pub chunks_reused: u64,
    /// Compressed bytes transferred.
    pub bytes_downloaded: u64,
    /// File bytes written during this run. Zero on a no-op resume.
    pub bytes_written: u64,
    /// Duration in milliseconds.
    pub duration_ms: u64,
}

/// Result of a verification.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerifyReport {
    /// Product id.
    pub product_id: String,
    /// Build that was checked.
    pub build_id: String,
    /// Files in the plan.
    pub files_total: u64,
    /// Files fully valid.
    pub files_ok: u64,
    /// Missing files.
    pub files_missing: u64,
    /// Files with at least one bad chunk.
    pub files_corrupt: u64,
    /// Bytes that would be downloaded to repair.
    pub bytes_missing: u64,
    /// Relative paths of missing or corrupt files.
    pub invalid_files: Vec<String>,
    /// Symlinks that are absent or point elsewhere.
    pub invalid_links: Vec<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct InstallState {
    product_id: String,
    build_id: String,
    version_name: Option<String>,
    files: Vec<String>,
    support_files: Vec<String>,
}

struct LoadedBuild {
    builds: BuildsResponse,
    build: Build,
    meta: BuildMeta,
    base_product_id: String,
    folder_name: String,
    owned: HashSet<String>,
    dlcs: Vec<DlcInfo>,
    version_etag: Option<String>,
}

struct RuntimeFile {
    path: PathBuf,
    root: PathBuf,
    remaining: AtomicUsize,
    total_chunks: usize,
}

struct ChunkJob {
    file_index: usize,
    offset: u64,
    chunk: Chunk,
}

#[derive(Clone)]
struct SecureEndpoint {
    url_format: Option<String>,
    url: Option<String>,
    parameters: BTreeMap<String, String>,
}

struct SecureLinks {
    http: Http,
    auth: crate::auth::Auth,
    content_system: String,
    cache: Mutex<HashMap<String, Vec<SecureEndpoint>>>,
}

impl SecureLinks {
    fn new(client: &GogClient) -> Self {
        Self {
            http: client.http.clone(),
            auth: client.auth.clone(),
            content_system: client.endpoints.content_system.clone(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn urls_for(&self, product_id: &str, compressed_md5: &str) -> Result<Vec<String>> {
        let endpoints = {
            let cache = lock(&self.cache);
            cache.get(product_id).cloned()
        };
        let endpoints = match endpoints {
            Some(endpoints) => endpoints,
            None => self.fetch(product_id)?,
        };
        let mut urls = Vec::with_capacity(endpoints.len());
        for endpoint in &endpoints {
            if let Some(url) = endpoint_url(endpoint, compressed_md5)? {
                urls.push(url);
            }
        }
        if urls.is_empty() {
            return Err(Error::Invalid(format!(
                "secure link for product {product_id} has no usable URL"
            )));
        }
        Ok(urls)
    }

    fn fetch(&self, product_id: &str) -> Result<Vec<SecureEndpoint>> {
        let token = self.auth.token()?;
        let url = format!(
            "{}/products/{product_id}/secure_link?_version=2&generation=2&path=/",
            self.content_system
        );
        let value: Value = self.http.get_json(&url, Some(&token), "secure link")?;
        let urls = value
            .get("urls")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::Invalid("secure link has no urls".to_string()))?;
        let mut endpoints = Vec::new();
        for entry in urls {
            let url_format = entry
                .get("url_format")
                .and_then(Value::as_str)
                .map(str::to_string);
            let url = entry.get("url").and_then(Value::as_str).map(str::to_string);
            let mut parameters = BTreeMap::new();
            if let Some(map) = entry.get("parameters").and_then(Value::as_object) {
                for (key, value) in map {
                    let text = match value {
                        Value::String(text) => text.clone(),
                        Value::Number(number) => number.to_string(),
                        _ => continue,
                    };
                    parameters.insert(key.clone(), text);
                }
            }
            endpoints.push(SecureEndpoint {
                url_format,
                url,
                parameters,
            });
        }
        if endpoints.is_empty() {
            return Err(Error::Invalid(format!(
                "secure link for product {product_id} is empty"
            )));
        }
        lock(&self.cache).insert(product_id.to_string(), endpoints.clone());
        Ok(endpoints)
    }

    fn invalidate(&self, product_id: &str) {
        lock(&self.cache).remove(product_id);
    }
}

fn endpoint_url(endpoint: &SecureEndpoint, compressed_md5: &str) -> Result<Option<String>> {
    // Paths from GOG start with `/`; templates also contain a slash before the
    // placeholder. Collapse the resulting double slash, but keep the scheme.
    fn clean(mut url: String) -> String {
        url = url.replace("://", "\u{0}");
        while url.contains("//") {
            url = url.replace("//", "/");
        }
        url.replace('\u{0}', "://")
    }
    let galaxy = galaxy_path(compressed_md5)?;
    if let Some(template) = &endpoint.url_format {
        let mut parameters = endpoint.parameters.clone();
        let base = parameters.remove("path").unwrap_or_else(|| "/".to_string());
        let base = if base.ends_with('/') {
            base
        } else {
            format!("{base}/")
        };
        parameters.insert("path".to_string(), format!("{base}{galaxy}"));
        let mut url = template.clone();
        for (key, value) in &parameters {
            url = url.replace(&format!("{{{key}}}"), value);
        }
        if url.contains('{') {
            return Err(Error::Invalid(format!(
                "secure link template has unknown placeholders: {template}"
            )));
        }
        return Ok(Some(clean(url)));
    }
    if let Some(base) = &endpoint.url {
        let base = base.trim_end_matches('/');
        return Ok(Some(clean(format!("{base}/{galaxy}"))));
    }
    Ok(None)
}

/// Bytes charged to the progress bar for one chunk. It must match the total
/// computed before the workers start, or the display can pass 100%.
fn transfer_size(chunk: &Chunk) -> u64 {
    if chunk.compressed_size > 0 {
        chunk.compressed_size
    } else {
        chunk.size
    }
}

fn galaxy_path(value: &str) -> Result<String> {
    if value.is_empty() {
        return Err(Error::Invalid("GOG object path is empty".to_string()));
    }
    // Manifest names are MD5 paths. Reject characters that could change the
    // meaning of the CDN URL, and reject traversal before adding the path.
    if !value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.'))
    {
        return Err(Error::Invalid(format!("invalid GOG object path: {value}")));
    }
    if value.contains('/') {
        let path = safe_relative(value)?;
        return Ok(path.to_string_lossy().replace('\\', "/"));
    }
    if value.len() < 4 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::Invalid(format!("invalid GOG object name: {value}")));
    }
    Ok(format!("{}/{}/{}", &value[0..2], &value[2..4], value))
}

impl GogClient {
    /// Compute the install plan without writing anything.
    pub fn install_plan(&self, request: &InstallRequest) -> Result<InstallPlan> {
        validate_product_id(&request.product_id)?;
        if request.platform != Platform::Windows {
            return Err(Error::Unsupported(format!(
                "platform {} is not supported",
                request.platform
            )));
        }
        let loaded = self.load_build(
            &request.product_id,
            request.platform,
            request.build_id.as_deref(),
            request.branch.as_deref(),
            request.branch_password.as_deref(),
            &request.dlcs,
        )?;
        let base = loaded.base_product_id.clone();
        let dlc_ids = self.dlcs_to_include(&loaded, &request.dlcs)?;
        let depots = select_depots(
            &loaded.meta,
            &base,
            &dlc_ids,
            &request.language,
            request.dlcs.only,
        )?;

        let install_dir = request.path.join(&loaded.folder_name);
        let support_dir = request
            .support_path
            .clone()
            .unwrap_or_else(|| install_dir.join("gog-support"));

        let mut files = Vec::new();
        let mut dirs = Vec::new();
        let mut links = Vec::new();
        let mut seen_files: HashSet<PathBuf> = HashSet::new();
        let mut seen_links: HashSet<PathBuf> = HashSet::new();
        let mut download_size = 0u64;
        let mut disk_size = 0u64;

        for depot in &depots {
            let depot_product = if depot.product_id.trim().is_empty() {
                base.clone()
            } else {
                depot.product_id.clone()
            };
            validate_product_id(&depot_product)?;
            if depot.manifest.trim().is_empty() {
                return Err(Error::Invalid(format!(
                    "depot {} has no manifest",
                    depot.product_id
                )));
            }
            let manifest_url = format!(
                "{}/content-system/v2/meta/{}",
                self.endpoints.cdn,
                galaxy_path(&depot.manifest)?
            );
            let manifest = self
                .http
                .get_zlib_json(&manifest_url, None, "depot manifest")?;
            let items = manifest
                .get("depot")
                .and_then(|depot| depot.get("items"))
                .and_then(Value::as_array)
                .ok_or_else(|| Error::Invalid("depot manifest has no items".to_string()))?;
            for item in items {
                let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "DepotFile" => {
                        let raw_path = item
                            .get("path")
                            .and_then(Value::as_str)
                            .ok_or_else(|| Error::Invalid("depot file has no path".to_string()))?;
                        let relative = safe_relative(raw_path)?;
                        let flags = item
                            .get("flags")
                            .and_then(Value::as_array)
                            .map(|flags| {
                                flags
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        let support = flags.iter().any(|flag| flag == "support");
                        let executable = flags.iter().any(|flag| flag == "executable");
                        let destination = if support {
                            support_dir.join(&depot_product).join(&relative)
                        } else {
                            install_dir.join(&relative)
                        };
                        if !seen_files.insert(destination.clone()) {
                            continue;
                        }
                        let mut chunks = Vec::new();
                        if let Some(items) = item.get("chunks").and_then(Value::as_array) {
                            for chunk in items {
                                let size = chunk.get("size").and_then(Value::as_u64).unwrap_or(0);
                                let compressed_size = chunk
                                    .get("compressedSize")
                                    .or_else(|| chunk.get("compressed_size"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(size);
                                let md5 = chunk
                                    .get("md5")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_ascii_lowercase();
                                let compressed_md5 = chunk
                                    .get("compressedMd5")
                                    .or_else(|| chunk.get("compressed_md5"))
                                    .and_then(Value::as_str)
                                    .unwrap_or(&md5)
                                    .to_ascii_lowercase();
                                if size > MAX_CHUNK_BYTES {
                                    return Err(Error::Invalid(format!(
                                        "chunk of {raw_path} is larger than {MAX_CHUNK_BYTES} bytes"
                                    )));
                                }
                                chunks.push(Chunk {
                                    product_id: depot_product.clone(),
                                    md5,
                                    compressed_md5,
                                    size,
                                    compressed_size,
                                });
                                download_size = download_size.saturating_add(compressed_size);
                                disk_size = disk_size.saturating_add(size);
                            }
                        }
                        files.push(PlannedFile {
                            path: destination,
                            relative,
                            product_id: depot_product.clone(),
                            md5: item
                                .get("md5")
                                .and_then(Value::as_str)
                                .map(|value| value.to_ascii_lowercase()),
                            chunks,
                            executable,
                            support,
                        });
                    }
                    "DepotDirectory" => {
                        let raw_path = item.get("path").and_then(Value::as_str).unwrap_or_default();
                        if let Ok(relative) = safe_relative(raw_path) {
                            dirs.push(install_dir.join(relative));
                        }
                    }
                    "DepotLink" => {
                        let raw_path = item
                            .get("path")
                            .and_then(Value::as_str)
                            .ok_or_else(|| Error::Invalid("depot link has no path".to_string()))?;
                        let raw_target =
                            item.get("target").and_then(Value::as_str).ok_or_else(|| {
                                Error::Invalid("depot link has no target".to_string())
                            })?;
                        let relative = safe_relative(raw_path)?;
                        let target = safe_link_target(raw_target)?;
                        let path = install_dir.join(relative);
                        if seen_links.insert(path.clone()) {
                            links.push(PlannedLink {
                                path,
                                target: target.to_string_lossy().to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }

        if files.is_empty() {
            return Err(Error::Invalid(
                "the selected build contains no file".to_string(),
            ));
        }
        files.sort_by(|left, right| left.path.cmp(&right.path));
        links.sort_by(|left, right| left.path.cmp(&right.path));
        dirs.sort();
        dirs.dedup();

        Ok(InstallPlan {
            product_id: base,
            build_id: loaded.build.build_id.clone(),
            version_name: loaded
                .meta
                .version_name
                .clone()
                .or_else(|| loaded.build.version_name.clone()),
            folder_name: loaded.folder_name,
            install_dir,
            support_dir,
            files,
            dirs,
            links,
            download_size,
            disk_size,
            languages: calculate_languages(&loaded.meta, &loaded.base_product_id, &dlc_ids),
            dlcs: loaded.dlcs,
        })
    }

    /// Download or repair a build.
    pub fn install(
        &self,
        request: &InstallRequest,
        progress: &dyn ProgressSink,
    ) -> Result<InstallReport> {
        let started = Instant::now();
        progress.on_progress(DownloadProgress {
            phase: ProgressPhase::Planning,
            downloaded: 0,
            total: 0,
            files_done: 0,
            files_total: 0,
            current_file: None,
        });
        let plan = self.install_plan(request)?;
        progress.on_message(&format!(
            "Installing build {} into {}",
            plan.build_id,
            plan.install_dir.display()
        ));
        self.install_plan_to_disk(&plan, request, progress, started)
    }

    /// Check an install without writing anything.
    pub fn verify_install(&self, request: &InstallRequest) -> Result<VerifyReport> {
        let plan = self.install_plan(request)?;
        let mut report = VerifyReport {
            product_id: plan.product_id.clone(),
            build_id: plan.build_id.clone(),
            files_total: plan.files.len() as u64,
            files_ok: 0,
            files_missing: 0,
            files_corrupt: 0,
            bytes_missing: 0,
            invalid_files: Vec::new(),
            invalid_links: Vec::new(),
        };
        for file in &plan.files {
            let root = planned_root(&plan, file);
            match check_file(file, true, root)? {
                (true, _) => report.files_ok += 1,
                (false, missing) => {
                    if file.path.exists() {
                        report.files_corrupt += 1;
                    } else {
                        report.files_missing += 1;
                    }
                    report.bytes_missing = report.bytes_missing.saturating_add(
                        missing
                            .iter()
                            .map(|index| file.chunks[*index].compressed_size)
                            .sum::<u64>(),
                    );
                    report
                        .invalid_files
                        .push(relative_display(&plan.install_dir, &file.path));
                }
            }
        }
        for link in &plan.links {
            let valid = fs::read_link(&link.path)
                .map(|target| target == Path::new(&link.target))
                .unwrap_or(false);
            if !valid {
                report
                    .invalid_links
                    .push(relative_display(&plan.install_dir, &link.path));
            }
        }
        Ok(report)
    }

    /// Build metadata used by `info`.
    pub fn game_info(&self, request: &InfoRequest) -> Result<GameInfo> {
        let selection = DlcSelection::default();
        let loaded = self.load_build(
            &request.product_id,
            request.platform,
            request.build_id.as_deref(),
            request.branch.as_deref(),
            request.branch_password.as_deref(),
            &selection,
        )?;
        let base = loaded.base_product_id.clone();
        let owned_dlc = owned_dlc_ids(&loaded.meta, &base, &loaded.owned);
        let sizes = calculate_sizes(&loaded.meta, &base, &owned_dlc, Some(&request.language));
        let base_size = sizes.get(&base).cloned().unwrap_or_default();
        let install_size = base_size.get("*").map(|size| size.disk_size).unwrap_or(0);
        let languages = calculate_languages(&loaded.meta, &base, &owned_dlc);
        let dlcs = dlc_infos(&loaded.meta, &base, &loaded.owned, &sizes);
        let mut branches: Vec<Option<String>> = vec![None];
        for build in &loaded.builds.items {
            if let Some(branch) = &build.branch {
                if !branches
                    .iter()
                    .any(|item| item.as_deref() == Some(branch.as_str()))
                {
                    branches.push(Some(branch.clone()));
                }
            }
        }
        Ok(GameInfo {
            size: base_size,
            install_size,
            dlcs,
            build_id: loaded.build.build_id.clone(),
            languages,
            folder_name: loaded.folder_name,
            dependencies: loaded.meta.dependencies.clone(),
            version_etag: loaded.version_etag,
            version_name: loaded
                .meta
                .version_name
                .clone()
                .or_else(|| loaded.build.version_name.clone()),
            available_branches: branches,
            platform: request.platform,
        })
    }

    fn load_build(
        &self,
        product_id: &str,
        platform: Platform,
        build_id: Option<&str>,
        branch: Option<&str>,
        branch_password: Option<&str>,
        selection: &DlcSelection,
    ) -> Result<LoadedBuild> {
        let builds = self.builds(product_id, platform, branch_password)?;
        let build = builds.select(branch, build_id)?;
        if let Some(generation) = build.generation {
            if generation != 2 {
                return Err(Error::Unsupported(format!(
                    "build {} uses depot generation {generation}; only generation 2 is supported",
                    build.build_id
                )));
            }
        }
        let link = build
            .link
            .as_deref()
            .filter(|link| !link.trim().is_empty())
            .ok_or_else(|| Error::Invalid("selected build has no metadata link".to_string()))?;
        let (value, version_etag) =
            self.http
                .get_zlib_json_with_etag(link, None, "build metadata")?;
        let mut meta: BuildMeta = serde_json::from_value(value)
            .map_err(|error| Error::Invalid(format!("build metadata: {error}")))?;
        if meta.build_id.is_empty() {
            meta.build_id = build.build_id.clone();
        }
        let base_product_id = if meta.base_product_id.trim().is_empty() {
            product_id.to_string()
        } else {
            meta.base_product_id.clone()
        };
        validate_product_id(&base_product_id)?;
        if meta.depots.is_empty() {
            return Err(Error::Unsupported(
                "this build has no content system depot".to_string(),
            ));
        }
        let folder_name = meta.safe_install_directory(&base_product_id)?;
        let owned = match self.owned_ids() {
            Ok(ids) => ids.into_iter().collect(),
            Err(error) => {
                if matches!(selection.mode, DlcMode::Skip) {
                    HashSet::new()
                } else {
                    return Err(error);
                }
            }
        };
        let all_dlc_ids = owned_dlc_ids(&meta, &base_product_id, &owned);
        let size = calculate_sizes(&meta, &base_product_id, &all_dlc_ids, None);
        let dlcs = dlc_infos(&meta, &base_product_id, &owned, &size);
        Ok(LoadedBuild {
            builds,
            build,
            meta,
            base_product_id,
            folder_name,
            owned,
            dlcs,
            version_etag,
        })
    }

    fn dlcs_to_include(
        &self,
        loaded: &LoadedBuild,
        selection: &DlcSelection,
    ) -> Result<Vec<String>> {
        let base = &loaded.base_product_id;
        let available: HashMap<&str, &str> = loaded
            .meta
            .products
            .iter()
            .filter(|product| &product.product_id != base)
            .map(|product| (product.product_id.as_str(), product.name.as_str()))
            .collect();
        match &selection.mode {
            DlcMode::Skip => {
                if selection.only {
                    return Err(Error::Unsupported(
                        "a DLC-only install needs at least one DLC".to_string(),
                    ));
                }
                Ok(Vec::new())
            }
            DlcMode::AllOwned => Ok(loaded
                .meta
                .products
                .iter()
                .filter(|product| &product.product_id != base)
                .filter(|product| loaded.owned.contains(&product.product_id))
                .map(|product| product.product_id.clone())
                .collect()),
            DlcMode::Specific(ids) => {
                let mut output = Vec::new();
                for id in ids {
                    let id = validate_product_id(id)?;
                    if id == base {
                        continue;
                    }
                    if !available.contains_key(id) {
                        return Err(Error::NotFound(format!(
                            "DLC {id} is not part of this build"
                        )));
                    }
                    if !loaded.owned.contains(id) {
                        return Err(Error::NotOwned(id.to_string()));
                    }
                    if !output.iter().any(|item| item == id) {
                        output.push(id.to_string());
                    }
                }
                Ok(output)
            }
        }
    }

    fn install_plan_to_disk(
        &self,
        plan: &InstallPlan,
        request: &InstallRequest,
        progress: &dyn ProgressSink,
        started: Instant,
    ) -> Result<InstallReport> {
        let previous = read_state(&plan.install_dir);
        fs::create_dir_all(&plan.install_dir)?;
        fs::create_dir_all(&plan.support_dir)?;
        for directory in &plan.dirs {
            fs::create_dir_all(directory)?;
        }

        let files_total = plan.files.len() as u64;
        let mut missing: Vec<Vec<usize>> = Vec::with_capacity(plan.files.len());
        let mut valid_files = 0u64;
        for file in &plan.files {
            check_cancel(request)?;
            let root = planned_root(plan, file);
            if request.force {
                ensure_file_size(file, root)?;
                missing.push((0..file.chunks.len()).collect());
            } else {
                let (valid, missing_chunks) = check_file(file, request.repair, root)?;
                if valid {
                    valid_files += 1;
                    missing.push(Vec::new());
                } else {
                    // Keep a file that already has the right size: only its
                    // bad chunks are rewritten. Truncating here would erase the
                    // valid chunks the verifier just found.
                    let total: u64 = file.chunks.iter().map(|chunk| chunk.size).sum();
                    let size_matches = fs::metadata(&file.path)
                        .map(|metadata| metadata.is_file() && metadata.len() == total)
                        .unwrap_or(false);
                    if !size_matches {
                        ensure_file_size(file, root)?;
                    }
                    if file.chunks.is_empty() {
                        valid_files += 1;
                    }
                    missing.push(missing_chunks);
                }
            }
            progress.on_progress(DownloadProgress {
                phase: ProgressPhase::Verifying,
                downloaded: 0,
                total: 0,
                files_done: valid_files,
                files_total,
                current_file: Some(relative_display(&plan.install_dir, &file.path)),
            });
        }

        let mut jobs = VecDeque::new();
        let mut needed_disk = 0u64;
        let mut total_transfer = 0u64;
        for (file_index, file) in plan.files.iter().enumerate() {
            let mut offset = 0u64;
            let missing_set: HashSet<usize> = missing[file_index].iter().copied().collect();
            for (chunk_index, chunk) in file.chunks.iter().enumerate() {
                if missing_set.contains(&chunk_index) {
                    jobs.push_back(ChunkJob {
                        file_index,
                        offset,
                        chunk: chunk.clone(),
                    });
                    needed_disk = needed_disk.saturating_add(chunk.size);
                    total_transfer = total_transfer.saturating_add(transfer_size(chunk));
                }
                offset = offset.saturating_add(chunk.size);
            }
        }

        ensure_space(
            &plan.install_dir,
            needed_disk.saturating_add(64 * 1024 * 1024),
        )?;

        let runtime: Vec<RuntimeFile> = plan
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| RuntimeFile {
                path: file.path.clone(),
                root: planned_root(plan, file).to_path_buf(),
                remaining: AtomicUsize::new(missing[index].len()),
                total_chunks: file.chunks.len(),
            })
            .collect();
        let completed_files = AtomicU64::new(valid_files);
        let downloaded = AtomicU64::new(0);
        let written = AtomicU64::new(0);
        let chunks_downloaded = AtomicU64::new(0);
        let stop = AtomicBool::new(false);
        let first_error: Mutex<Option<Error>> = Mutex::new(None);
        let current_file: Mutex<Option<String>> = Mutex::new(None);
        let queue = Mutex::new(jobs);
        let links = SecureLinks::new(self);

        let worker_count = if request.workers == 0 {
            thread::available_parallelism()
                .map(|count| count.get())
                .unwrap_or(4)
        } else {
            request.workers
        }
        .clamp(1, 16);

        progress.on_progress(DownloadProgress {
            phase: ProgressPhase::Downloading,
            downloaded: 0,
            total: total_transfer,
            files_done: completed_files.load(Ordering::Relaxed),
            files_total,
            current_file: None,
        });

        thread::scope(|scope| {
            for _ in 0..worker_count {
                scope.spawn(|| loop {
                    if stop.load(Ordering::Relaxed) || is_cancelled(request) {
                        break;
                    }
                    let job = {
                        let mut queue = lock(&queue);
                        queue.pop_front()
                    };
                    let Some(job) = job else {
                        break;
                    };
                    let display =
                        relative_display(&plan.install_dir, &plan.files[job.file_index].path);
                    *lock(&current_file) = Some(display);
                    match download_chunk(&links, &job.chunk) {
                        Ok(data) => {
                            if let Err(error) = write_chunk(
                                &runtime[job.file_index].path,
                                job.offset,
                                &data,
                                &runtime[job.file_index].root,
                            ) {
                                set_error(&first_error, error, &stop);
                                break;
                            }
                            downloaded.fetch_add(transfer_size(&job.chunk), Ordering::Relaxed);
                            written.fetch_add(job.chunk.size, Ordering::Relaxed);
                            chunks_downloaded.fetch_add(1, Ordering::Relaxed);
                            let remaining = runtime[job.file_index]
                                .remaining
                                .fetch_sub(1, Ordering::AcqRel)
                                .saturating_sub(1);
                            let mut done = completed_files.load(Ordering::Relaxed);
                            if remaining == 0 && runtime[job.file_index].total_chunks > 0 {
                                done = completed_files.fetch_add(1, Ordering::AcqRel) + 1;
                            }
                            let current = lock(&current_file).clone();
                            progress.on_progress(DownloadProgress {
                                phase: ProgressPhase::Downloading,
                                downloaded: downloaded.load(Ordering::Relaxed),
                                total: total_transfer,
                                files_done: done,
                                files_total,
                                current_file: current,
                            });
                        }
                        Err(error) => {
                            set_error(&first_error, error, &stop);
                            break;
                        }
                    }
                });
            }
        });

        if let Some(error) = lock(&first_error).take() {
            if let Some(cancel) = &request.cancel {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Error::Cancelled);
                }
            }
            return Err(error);
        }
        check_cancel(request)?;

        progress.on_progress(DownloadProgress {
            phase: ProgressPhase::Finishing,
            downloaded: downloaded.load(Ordering::Relaxed),
            total: total_transfer,
            files_done: completed_files.load(Ordering::Relaxed),
            files_total,
            current_file: None,
        });

        for file in &plan.files {
            if file.executable {
                let permissions = fs::metadata(&file.path)?.permissions().mode();
                fs::set_permissions(&file.path, fs::Permissions::from_mode(permissions | 0o111))?;
            }
        }
        for link in &plan.links {
            create_link(link, &plan.install_dir)?;
        }
        write_game_info(plan, &plan.install_dir)?;
        write_state(plan, previous.as_ref())?;

        progress.on_progress(DownloadProgress {
            phase: ProgressPhase::Done,
            downloaded: downloaded.load(Ordering::Relaxed),
            total: total_transfer,
            files_done: files_total,
            files_total,
            current_file: None,
        });

        Ok(InstallReport {
            product_id: plan.product_id.clone(),
            build_id: plan.build_id.clone(),
            install_dir: plan.install_dir.clone(),
            files_total,
            files_unchanged: valid_files,
            chunks_downloaded: chunks_downloaded.load(Ordering::Relaxed),
            chunks_reused: plan
                .files
                .iter()
                .map(|file| file.chunks.len() as u64)
                .sum::<u64>()
                .saturating_sub(chunks_downloaded.load(Ordering::Relaxed)),
            bytes_downloaded: downloaded.load(Ordering::Relaxed),
            bytes_written: written.load(Ordering::Relaxed),
            duration_ms: started.elapsed().as_millis() as u64,
        })
    }
}

fn select_depots(
    meta: &BuildMeta,
    base: &str,
    dlc_ids: &[String],
    language: &str,
    only_dlc: bool,
) -> Result<Vec<DepotMeta>> {
    let mut selected = Vec::new();
    let mut products: Vec<String> = if only_dlc {
        dlc_ids.to_vec()
    } else {
        let mut values = vec![base.to_string()];
        values.extend(dlc_ids.iter().cloned());
        values
    };
    products.sort();
    products.dedup();

    for product in &products {
        let mut candidates: Vec<DepotMeta> = meta
            .depots
            .iter()
            .filter(|depot| {
                let depot_product = if depot.product_id.is_empty() {
                    base
                } else {
                    depot.product_id.as_str()
                };
                depot_product == product
            })
            .cloned()
            .collect();
        if candidates.is_empty() {
            if product == base {
                return Err(Error::NotFound(format!(
                    "product {base} has no depot in this build"
                )));
            }
            continue;
        }
        candidates.retain(|depot| language_matches(&depot.languages, language));
        if candidates.is_empty() {
            if product == base {
                let mut available = meta
                    .depots
                    .iter()
                    .filter(|depot| depot.product_id.is_empty() || depot.product_id == base)
                    .flat_map(|depot| depot.languages.iter().cloned())
                    .collect::<Vec<_>>();
                available.sort();
                available.dedup();
                return Err(Error::Unsupported(format!(
                    "language {language} is not available for product {base}; available: {}",
                    available.join(", ")
                )));
            }
            continue;
        }
        let has_64 = candidates.iter().any(|depot| {
            depot.os_bitness.is_empty() || depot.os_bitness.iter().any(|bit| bit == "64")
        });
        if has_64 {
            candidates.retain(|depot| {
                depot.os_bitness.is_empty() || depot.os_bitness.iter().any(|bit| bit == "64")
            });
        }
        selected.extend(candidates);
    }
    if selected.is_empty() {
        return Err(Error::NotFound(
            "no depot matches this language and build".to_string(),
        ));
    }
    selected.sort_by(|left, right| {
        left.product_id
            .cmp(&right.product_id)
            .then_with(|| left.manifest.cmp(&right.manifest))
    });
    Ok(selected)
}

fn language_matches(languages: &[String], requested: &str) -> bool {
    if languages.is_empty() {
        return true;
    }
    let requested = requested.trim().to_ascii_lowercase();
    let primary = requested.split('-').next().unwrap_or(&requested);
    languages.iter().any(|language| {
        let language = language.trim().to_ascii_lowercase();
        language == "*"
            || language == requested
            || language == primary
            || language_name_matches(&language, primary)
    })
}

fn language_name_matches(value: &str, primary: &str) -> bool {
    let names: &[(&str, &str)] = &[
        ("english", "en"),
        ("french", "fr"),
        ("german", "de"),
        ("italian", "it"),
        ("spanish", "es"),
        ("polish", "pl"),
        ("russian", "ru"),
        ("portuguese", "pt"),
        ("brazilian", "pt"),
        ("japanese", "ja"),
        ("korean", "ko"),
        ("chinese", "zh"),
        ("dutch", "nl"),
        ("swedish", "sv"),
        ("czech", "cs"),
        ("turkish", "tr"),
        ("hungarian", "hu"),
        ("ukrainian", "uk"),
    ];
    names
        .iter()
        .any(|(name, code)| *code == primary && (value == *name || value.starts_with(name)))
}

fn owned_dlc_ids(meta: &BuildMeta, base: &str, owned: &HashSet<String>) -> Vec<String> {
    meta.products
        .iter()
        .filter(|product| product.product_id != base)
        .filter(|product| owned.contains(&product.product_id))
        .map(|product| product.product_id.clone())
        .collect()
}

fn dlc_infos(
    meta: &BuildMeta,
    base: &str,
    owned: &HashSet<String>,
    sizes: &BTreeMap<String, BTreeMap<String, SizeEntry>>,
) -> Vec<DlcInfo> {
    meta.products
        .iter()
        .filter(|product| product.product_id != base)
        .filter(|product| owned.contains(&product.product_id))
        .map(|product| DlcInfo {
            id: product.product_id.clone(),
            title: if product.name.trim().is_empty() {
                format!("DLC {}", product.product_id)
            } else {
                product.name.clone()
            },
            size: sizes.get(&product.product_id).cloned().unwrap_or_default(),
        })
        .collect()
}

fn calculate_sizes(
    meta: &BuildMeta,
    base: &str,
    dlc_ids: &[String],
    language: Option<&str>,
) -> BTreeMap<String, BTreeMap<String, SizeEntry>> {
    let allowed: HashSet<&str> = std::iter::once(base)
        .chain(dlc_ids.iter().map(String::as_str))
        .collect();
    let mut output: BTreeMap<String, BTreeMap<String, SizeEntry>> = BTreeMap::new();
    for depot in &meta.depots {
        let product = if depot.product_id.is_empty() {
            base
        } else {
            depot.product_id.as_str()
        };
        if !allowed.contains(product) {
            continue;
        }
        if let Some(language) = language {
            if !depot.languages.is_empty() && !language_matches(&depot.languages, language) {
                continue;
            }
        }
        let product_entry = output.entry(product.to_string()).or_default();
        let total = product_entry.entry("*".to_string()).or_default();
        total.download_size = total.download_size.saturating_add(depot.compressed_size);
        total.disk_size = total.disk_size.saturating_add(depot.size);
        for language in &depot.languages {
            if language == "*" || language.trim().is_empty() {
                continue;
            }
            let entry = product_entry.entry(language.clone()).or_default();
            entry.download_size = entry.download_size.saturating_add(depot.compressed_size);
            entry.disk_size = entry.disk_size.saturating_add(depot.size);
        }
    }
    output
}

fn calculate_languages(meta: &BuildMeta, base: &str, dlc_ids: &[String]) -> Vec<String> {
    let allowed: HashSet<&str> = std::iter::once(base)
        .chain(dlc_ids.iter().map(String::as_str))
        .collect();
    let mut languages = HashSet::new();
    for depot in &meta.depots {
        let product = if depot.product_id.is_empty() {
            base
        } else {
            depot.product_id.as_str()
        };
        if !allowed.contains(product) {
            continue;
        }
        for language in &depot.languages {
            if language != "*" && !language.trim().is_empty() {
                languages.insert(language.clone());
            }
        }
    }
    let mut languages: Vec<String> = languages.into_iter().collect();
    languages.sort();
    languages
}

fn planned_root<'a>(plan: &'a InstallPlan, file: &PlannedFile) -> &'a Path {
    if file.support {
        &plan.support_dir
    } else {
        &plan.install_dir
    }
}

fn check_safe_path(root: &Path, path: &Path) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| Error::UnsafePath(path.display().to_string()))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => current.push(part),
            std::path::Component::CurDir => continue,
            _ => return Err(Error::UnsafePath(path.display().to_string())),
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(Error::UnsafePath(format!(
                    "install path uses a symlink: {}",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(Error::Io(error)),
        }
    }
    Ok(())
}

fn check_file(file: &PlannedFile, verify_hashes: bool, root: &Path) -> Result<(bool, Vec<usize>)> {
    check_safe_path(root, &file.path)?;
    let total: u64 = file.chunks.iter().map(|chunk| chunk.size).sum();
    let metadata = match fs::symlink_metadata(&file.path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok((false, (0..file.chunks.len()).collect()));
        }
        Err(error) => return Err(Error::Io(error)),
    };
    if !metadata.is_file() || metadata.len() != total {
        return Ok((false, (0..file.chunks.len()).collect()));
    }
    if total == 0 {
        return Ok((true, Vec::new()));
    }
    // A normal install trusts a file with the expected size. Repair and
    // verify hash every chunk so equal-size corruption is found.
    if !verify_hashes {
        return Ok((true, Vec::new()));
    }
    let file_handle = File::open(&file.path)?;
    let mut reader = BufReader::with_capacity(1024 * 1024, file_handle);
    let mut missing = Vec::new();
    for (index, chunk) in file.chunks.iter().enumerate() {
        let size = usize::try_from(chunk.size)
            .map_err(|_| Error::Invalid("chunk is too large for this system".to_string()))?;
        let mut buffer = vec![0u8; size];
        if reader.read_exact(&mut buffer).is_err() {
            return Ok((false, (0..file.chunks.len()).collect()));
        }
        if !chunk.md5.is_empty() && md5_hex(&buffer) != chunk.md5 {
            missing.push(index);
        }
    }
    Ok((missing.is_empty(), missing))
}

fn ensure_file_size(file: &PlannedFile, root: &Path) -> Result<()> {
    check_safe_path(root, &file.path)?;
    let total: u64 = file.chunks.iter().map(|chunk| chunk.size).sum();
    if let Some(parent) = file.path.parent() {
        fs::create_dir_all(parent)?;
    }
    // O_NOFOLLOW closes the race between the check and the open for the final
    // component. The parent check above also refuses an existing symlink.
    check_safe_path(root, &file.path)?;
    let handle = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&file.path)?;
    handle.set_len(total)?;
    handle.sync_all()?;
    Ok(())
}

fn download_chunk(links: &SecureLinks, chunk: &Chunk) -> Result<Vec<u8>> {
    let mut last_error = None;
    for attempt in 0..4u32 {
        let urls = match links.urls_for(&chunk.product_id, &chunk.compressed_md5) {
            Ok(urls) => urls,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        let url = &urls[(attempt as usize) % urls.len()];
        let response = match links.http.get(url, None, "application/octet-stream") {
            Ok(response) => response,
            Err(error) => {
                last_error = Some(error);
                sleep_attempt(attempt);
                continue;
            }
        };
        let status = response.status();
        if status == reqwest::StatusCode::UNAUTHORIZED
            || status == reqwest::StatusCode::FORBIDDEN
            || status == reqwest::StatusCode::NOT_FOUND
        {
            links.invalidate(&chunk.product_id);
            last_error = Some(Error::Invalid(format!(
                "CDN refused chunk {} (HTTP {})",
                chunk.compressed_md5,
                status.as_u16()
            )));
            sleep_attempt(attempt);
            continue;
        }
        let response = match check_status(response, "chunk download") {
            Ok(response) => response,
            Err(error) => {
                last_error = Some(error);
                sleep_attempt(attempt);
                continue;
            }
        };
        let limit = chunk
            .compressed_size
            .max(chunk.size)
            .saturating_add(1024 * 1024)
            .min(MAX_CHUNK_BYTES) as usize;
        let compressed = match read_bytes(response, limit, "chunk") {
            Ok(bytes) => bytes,
            Err(error) => {
                last_error = Some(error);
                sleep_attempt(attempt);
                continue;
            }
        };
        if !chunk.compressed_md5.is_empty() && md5_hex(&compressed) != chunk.compressed_md5 {
            last_error = Some(Error::Invalid(format!(
                "compressed MD5 mismatch for chunk {}",
                chunk.compressed_md5
            )));
            sleep_attempt(attempt);
            continue;
        }
        let mut decoder = ZlibDecoder::new(compressed.as_slice());
        let mut data = Vec::with_capacity(chunk.size as usize);
        let mut limited = (&mut decoder).take(chunk.size.saturating_add(1));
        if let Err(error) = limited.read_to_end(&mut data) {
            last_error = Some(Error::Invalid(format!(
                "chunk {} is not a zlib stream: {error}",
                chunk.compressed_md5
            )));
            sleep_attempt(attempt);
            continue;
        }
        if data.len() as u64 != chunk.size {
            last_error = Some(Error::Invalid(format!(
                "chunk {} decompressed to {} bytes, expected {}",
                chunk.compressed_md5,
                data.len(),
                chunk.size
            )));
            sleep_attempt(attempt);
            continue;
        }
        if !chunk.md5.is_empty() && md5_hex(&data) != chunk.md5 {
            last_error = Some(Error::Invalid(format!(
                "chunk {} MD5 mismatch",
                chunk.compressed_md5
            )));
            sleep_attempt(attempt);
            continue;
        }
        return Ok(data);
    }
    Err(last_error.unwrap_or_else(|| Error::Network("chunk download failed".to_string())))
}

fn write_chunk(path: &Path, offset: u64, data: &[u8], root: &Path) -> Result<()> {
    check_safe_path(root, path)?;
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all_at(data, offset)?;
    Ok(())
}

fn create_link(link: &PlannedLink, install_dir: &Path) -> Result<()> {
    let parent = link
        .path
        .parent()
        .ok_or_else(|| Error::UnsafePath(link.path.display().to_string()))?;
    check_safe_path(install_dir, parent)?;
    fs::create_dir_all(parent)?;
    check_safe_path(install_dir, parent)?;
    match fs::remove_file(&link.path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(Error::Io(error)),
    }
    std::os::unix::fs::symlink(&link.target, &link.path)?;
    Ok(())
}

fn write_game_info(plan: &InstallPlan, install_dir: &Path) -> Result<()> {
    let primary = primary_executable(plan);
    let working_dir = primary
        .as_deref()
        .and_then(|path| Path::new(path).parent())
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.to_string_lossy().replace('\\', "/"))
        .unwrap_or_default();
    // GOG depots normally ship the authoritative goggame-<id>.info and .id
    // files. Keep them: they list every play task, DLC and working directory.
    let official_info = metadata_product_ids(plan, ".info");
    let official_id = metadata_product_ids(plan, ".id");

    let mut products: Vec<String> = vec![plan.product_id.clone()];
    for file in &plan.files {
        if !products.iter().any(|id| id == &file.product_id) {
            products.push(file.product_id.clone());
        }
    }
    for product in products {
        if !official_info.contains(&product) {
            let mut tasks = Vec::new();
            if let Some(primary) = &primary {
                tasks.push(serde_json::json!({
                    "isPrimary": true,
                    "type": "FileTask",
                    "path": primary,
                    "workingDir": working_dir.clone(),
                    "arguments": "",
                    "category": "game"
                }));
            }
            let info = serde_json::json!({
                "gameId": product,
                "rootGameId": plan.product_id,
                "buildId": plan.build_id,
                "versionName": plan.version_name,
                "installedLanguage": plan.languages.first(),
                "playTasks": tasks,
                "dlcs": plan.dlcs.iter().map(|dlc| dlc.id.clone()).collect::<Vec<_>>()
            });
            let path = install_dir.join(format!("goggame-{product}.info"));
            check_safe_path(install_dir, &path)?;
            write_atomic(&path, &serde_json::to_vec_pretty(&info)?)?;
        }
        if !official_id.contains(&product) {
            let id = serde_json::json!({
                "buildId": plan.build_id,
                "versionName": plan.version_name
            });
            let path = install_dir.join(format!("goggame-{product}.id"));
            check_safe_path(install_dir, &path)?;
            write_atomic(&path, &serde_json::to_vec_pretty(&id)?)?;
        }
    }
    Ok(())
}

/// Product ids whose authoritative `goggame-<id><suffix>` file is part of the
/// install plan. Those files must not be replaced by generated metadata.
fn metadata_product_ids(plan: &InstallPlan, suffix: &str) -> HashSet<String> {
    plan.files
        .iter()
        .filter_map(|file| {
            if file.relative.components().count() != 1 {
                return None;
            }
            let name = file.relative.file_name()?.to_str()?;
            let id = name.strip_prefix("goggame-")?.strip_suffix(suffix)?;
            validate_product_id(id).ok()?;
            Some(id.to_string())
        })
        .collect()
}

fn primary_executable(plan: &InstallPlan) -> Option<String> {
    let mut candidates: Vec<&PlannedFile> = plan
        .files
        .iter()
        .filter(|file| file.executable && !file.support)
        .filter(|file| {
            file.relative
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(".exe")
        })
        .filter(|file| {
            let path = file.relative.to_string_lossy().to_ascii_lowercase();
            !path.contains("unins")
                && !path.contains("redist")
                && !path.contains("crash")
                && !path.contains("touchup")
        })
        .collect();
    candidates.sort_by_key(|file| {
        (
            file.relative.components().count(),
            file.relative.as_os_str().len(),
        )
    });
    candidates
        .first()
        .map(|file| file.relative.to_string_lossy().replace('\\', "/"))
}

fn write_state(plan: &InstallPlan, previous: Option<&InstallState>) -> Result<()> {
    let mut files = Vec::new();
    let mut support_files = Vec::new();
    for file in &plan.files {
        let relative = if file.support {
            format!(
                "{}/{}",
                file.product_id,
                file.relative.to_string_lossy().replace('\\', "/")
            )
        } else {
            file.relative.to_string_lossy().replace('\\', "/")
        };
        if file.support {
            support_files.push(relative);
        } else {
            files.push(relative);
        }
    }
    for link in &plan.links {
        if let Ok(relative) = link.path.strip_prefix(&plan.install_dir) {
            files.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    files.sort();
    files.dedup();
    support_files.sort();
    support_files.dedup();

    if let Some(previous) = previous {
        if previous.product_id == plan.product_id {
            let new_files: HashSet<&str> = files.iter().map(String::as_str).collect();
            for path in &previous.files {
                if !new_files.contains(path.as_str()) {
                    if let Ok(relative) = safe_relative(path) {
                        crate::paths::remove_file_and_empty_parents(&plan.install_dir, &relative);
                    }
                }
            }
            let new_support: HashSet<&str> = support_files.iter().map(String::as_str).collect();
            for path in &previous.support_files {
                if !new_support.contains(path.as_str()) {
                    if let Ok(relative) = safe_relative(path) {
                        crate::paths::remove_file_and_empty_parents(&plan.support_dir, &relative);
                    }
                }
            }
        }
    }

    let state = InstallState {
        product_id: plan.product_id.clone(),
        build_id: plan.build_id.clone(),
        version_name: plan.version_name.clone(),
        files,
        support_files,
    };
    let directory = plan.install_dir.join(STATE_DIR);
    check_safe_path(&plan.install_dir, &directory)?;
    fs::create_dir_all(&directory)?;
    let bytes = serde_json::to_vec_pretty(&state)?;
    write_atomic(&directory.join(STATE_FILE), &bytes)
}

fn read_state(install_dir: &Path) -> Option<InstallState> {
    let path = install_dir.join(STATE_DIR).join(STATE_FILE);
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!(
        ".{}.{}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("gogdl"),
        std::process::id(),
        nonce
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(&temp)?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&temp);
        return Err(Error::Io(error));
    }
    drop(file);
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(Error::Io(error));
    }
    Ok(())
}

fn relative_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn md5_hex(bytes: &[u8]) -> String {
    let mut digest = Md5::new();
    digest.update(bytes);
    format!("{:x}", digest.finalize())
}

fn is_cancelled(request: &InstallRequest) -> bool {
    request
        .cancel
        .as_ref()
        .map(|flag| flag.load(Ordering::Relaxed))
        .unwrap_or(false)
}

fn check_cancel(request: &InstallRequest) -> Result<()> {
    if is_cancelled(request) {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}

fn set_error(slot: &Mutex<Option<Error>>, error: Error, stop: &AtomicBool) {
    let mut slot = lock(slot);
    if slot.is_none() {
        *slot = Some(error);
    }
    stop.store(true, Ordering::Relaxed);
}

fn sleep_attempt(attempt: u32) {
    thread::sleep(Duration::from_millis(250 * u64::from(attempt + 1)));
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Compute the folder used by `--path/<folder>` without touching the disk.
pub fn plan_folder(meta: &BuildMeta, product_id: &str) -> Result<String> {
    let folder = meta.safe_install_directory(product_id)?;
    safe_folder(&folder)
}

/// Join a relative path below an install root. Public for callers that need to
/// resolve a planned file without constructing the whole plan.
pub fn join_plan_path(root: &Path, relative: &str) -> Result<PathBuf> {
    let relative = safe_relative(relative)?;
    join_inside(root, &relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn galaxy_paths_are_split() {
        assert_eq!(
            galaxy_path("0123456789abcdef0123456789abcdef").unwrap(),
            "01/23/0123456789abcdef0123456789abcdef"
        );
        assert_eq!(galaxy_path("aa/bb").unwrap(), "aa/bb");
        assert!(galaxy_path("").is_err());
        assert!(galaxy_path("abc").is_err());
        assert!(galaxy_path("../outside").is_err());
        assert!(galaxy_path("aa/../../outside").is_err());
        assert!(galaxy_path("aa/bb?query").is_err());
    }

    #[test]
    fn language_matching_accepts_regions_and_names() {
        assert!(language_matches(&["*".to_string()], "en-US"));
        assert!(language_matches(&["en-US".to_string()], "en-US"));
        assert!(language_matches(&["en".to_string()], "en-US"));
        assert!(language_matches(&["English".to_string()], "en-US"));
        assert!(!language_matches(&["fr-FR".to_string()], "en-US"));
    }

    #[test]
    fn sizes_count_the_total_once() {
        let meta: BuildMeta = serde_json::from_value(serde_json::json!({
            "depots": [
                {"productId": "1", "languages": ["*"], "compressedSize": 10, "size": 20, "manifest": "a"},
                {"productId": "1", "languages": ["en-US", "fr-FR"], "compressedSize": 5, "size": 8, "manifest": "b"}
            ]
        }))
        .unwrap();
        let sizes = calculate_sizes(&meta, "1", &[], None);
        assert_eq!(sizes["1"]["*"].download_size, 15);
        assert_eq!(sizes["1"]["*"].disk_size, 28);
        assert_eq!(sizes["1"]["en-US"].download_size, 5);
        assert_eq!(sizes["1"]["fr-FR"].disk_size, 8);
    }

    #[test]
    fn endpoint_templates_are_filled() {
        let endpoint = SecureEndpoint {
            url_format: Some("https://cdn/{path}".to_string()),
            url: None,
            parameters: [("path".to_string(), "/content/".to_string())].into(),
        };
        let url = endpoint_url(&endpoint, "0123456789abcdef0123456789abcdef")
            .unwrap()
            .unwrap();
        assert_eq!(
            url,
            "https://cdn/content/01/23/0123456789abcdef0123456789abcdef"
        );
    }

    #[test]
    fn progress_and_total_use_the_same_chunk_size() {
        let compressed = Chunk {
            product_id: "1".to_string(),
            md5: String::new(),
            compressed_md5: String::new(),
            size: 10,
            compressed_size: 4,
        };
        assert_eq!(transfer_size(&compressed), 4);
        let uncompressed = Chunk {
            compressed_size: 0,
            ..compressed
        };
        assert_eq!(transfer_size(&uncompressed), 10);
    }

    #[test]
    fn official_game_info_is_not_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let official = br#"{"gameId":"1","name":"Official","playTasks":[{"path":"game.exe","workingDir":"bin","isPrimary":true}]}"#;
        std::fs::write(directory.path().join("goggame-1.info"), official).unwrap();
        let plan = InstallPlan {
            product_id: "1".to_string(),
            build_id: "b".to_string(),
            version_name: None,
            folder_name: "Game".to_string(),
            install_dir: directory.path().to_path_buf(),
            support_dir: directory.path().join("gog-support"),
            files: vec![PlannedFile {
                path: directory.path().join("goggame-1.info"),
                relative: PathBuf::from("goggame-1.info"),
                product_id: "1".to_string(),
                md5: None,
                chunks: Vec::new(),
                executable: false,
                support: false,
            }],
            dirs: Vec::new(),
            links: Vec::new(),
            download_size: 0,
            disk_size: 0,
            languages: Vec::new(),
            dlcs: Vec::new(),
        };
        write_game_info(&plan, directory.path()).unwrap();
        assert_eq!(
            std::fs::read(directory.path().join("goggame-1.info")).unwrap(),
            official
        );
    }

    #[test]
    fn state_round_trip() {
        let directory = tempfile::tempdir().unwrap();
        let plan = InstallPlan {
            product_id: "1".to_string(),
            build_id: "b".to_string(),
            version_name: None,
            folder_name: "Game".to_string(),
            install_dir: directory.path().to_path_buf(),
            support_dir: directory.path().join("gog-support"),
            files: Vec::new(),
            dirs: Vec::new(),
            links: Vec::new(),
            download_size: 0,
            disk_size: 0,
            languages: Vec::new(),
            dlcs: Vec::new(),
        };
        write_state(&plan, None).unwrap();
        let state = read_state(&plan.install_dir).unwrap();
        assert_eq!(state.build_id, "b");
    }
}
