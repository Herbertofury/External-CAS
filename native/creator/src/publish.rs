//! Reviewed, explicit publication through documented service APIs.
//!
//! The public pack is immutable. Credentials never enter it or the private
//! journal. Every media byte is checked against the current run approval and
//! snapshotted before the first upload. A durable intent precedes each request;
//! an ambiguous mutation is never retried automatically.
use crate::{
    Dimensions, Result, Review, RunStore,
    share::{self, Platform, ShareReceipt},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fmt,
    fs::{self, File},
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub const MAX_UPLOAD_FILE_BYTES: u64 = 2_000_000_000;
pub const UPLOAD_CHUNK_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PACK_BYTES: u64 = 2_500_000_000;
const MAX_REQUEST_SECONDS: u64 = 15 * 60;
const MAX_PUBLICATION_SECONDS: u64 = 60 * 60;
const MAX_STATUS_POLLS: usize = 60;
const JOURNAL_SCHEMA: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseType {
    Alpha,
    Beta,
    Release,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "platform", rename_all = "snake_case", deny_unknown_fields)]
pub enum PublishDestination {
    /// A Tumblr short blog name, without a scheme, domain, or slash.
    Tumblr { blog: String },
    /// The numeric account ID expected from the supplied user access token.
    X { user_id: String },
    /// An existing, explicitly selected project. This never creates a project.
    CurseForge {
        project_id: u64,
        game_version_ids: Vec<u64>,
        release_type: ReleaseType,
        display_name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishProfile {
    pub destination: PublishDestination,
    /// Only the service-specific EXTERNAL_CAS_*_TOKEN variable is allowed.
    pub token_env: String,
}

impl PublishProfile {
    pub fn defaults(platform: Platform) -> Result<Self> {
        let destination =
            match platform {
                Platform::Tumblr => PublishDestination::Tumblr {
                    blog: String::new(),
                },
                Platform::X => PublishDestination::X {
                    user_id: String::new(),
                },
                Platform::CurseForge => PublishDestination::CurseForge {
                    project_id: 0,
                    game_version_ids: vec![],
                    release_type: ReleaseType::Release,
                    display_name: String::new(),
                },
                _ => return Err(
                    "This service has no verified publication API; use its reviewed upload handoff"
                        .into(),
                ),
            };
        Ok(Self {
            destination,
            token_env: token_name(platform).into(),
        })
    }
    pub fn platform(&self) -> Platform {
        match self.destination {
            PublishDestination::Tumblr { .. } => Platform::Tumblr,
            PublishDestination::X { .. } => Platform::X,
            PublishDestination::CurseForge { .. } => Platform::CurseForge,
        }
    }
    pub fn validate(&self) -> Result<()> {
        if self.token_env != token_name(self.platform()) {
            return Err(format!(
                "This profile may only read {}",
                token_name(self.platform())
            ));
        }
        match &self.destination {
            PublishDestination::Tumblr { blog } => {
                if blog.is_empty()
                    || blog.len() > 64
                    || !blog
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    || blog.starts_with('-')
                    || blog.ends_with('-')
                {
                    return Err("Enter a Tumblr short blog name using lowercase letters, digits and internal hyphens".into());
                }
            }
            PublishDestination::X { user_id } => {
                if !numeric_id(user_id) {
                    return Err(
                        "Enter the numeric X account ID to verify before publication".into(),
                    );
                }
            }
            PublishDestination::CurseForge {
                project_id,
                game_version_ids,
                display_name,
                ..
            } => {
                if *project_id == 0 {
                    return Err("Choose an existing CurseForge project ID".into());
                }
                if game_version_ids.is_empty()
                    || game_version_ids.len() > 64
                    || game_version_ids.contains(&0)
                    || game_version_ids.iter().collect::<BTreeSet<_>>().len()
                        != game_version_ids.len()
                {
                    return Err("Choose 1–64 distinct, nonzero CurseForge game-version IDs".into());
                }
                if display_name.chars().count() > 200 || display_name.contains(['\0', '\r', '\n']) {
                    return Err(
                        "CurseForge display name must be a single line of at most 200 characters"
                            .into(),
                    );
                }
            }
        }
        Ok(())
    }
    pub fn load(path: &Path) -> Result<Self> {
        crate::store::reject_symlink_components(path)?;
        let profile: Self = read_limited_json(path, 64 * 1024)?;
        profile.validate()?;
        Ok(profile)
    }
    /// Explicit Save may replace a regular profile, never a linked path.
    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        crate::store::reject_symlink_components(path)?;
        if path.exists() && !path.is_file() {
            return Err("Profile destination must be a regular JSON file".into());
        }
        crate::store::atomic_json(path, self)
    }
    pub fn credential_from_environment(&self) -> Result<Credential> {
        self.validate()?;
        let value = std::env::var(&self.token_env).map_err(|_| {
            format!(
                "Set {} to an authorized user access token before publishing",
                self.token_env
            )
        })?;
        Credential::new(value)
    }
}

fn token_name(platform: Platform) -> &'static str {
    match platform {
        Platform::Tumblr => "EXTERNAL_CAS_TUMBLR_TOKEN",
        Platform::X => "EXTERNAL_CAS_X_TOKEN",
        Platform::CurseForge => "EXTERNAL_CAS_CURSEFORGE_TOKEN",
        _ => "",
    }
}

/// Deliberately neither Clone nor Serialize. Debug is always redacted.
pub struct Credential(Vec<u8>);
impl Credential {
    pub fn new(value: String) -> Result<Self> {
        let mut bytes = value.into_bytes();
        if bytes.is_empty()
            || bytes.len() > 8192
            || !bytes.iter().all(|b| (0x21..=0x7e).contains(b))
        {
            bytes.fill(0);
            return Err("Access token must be nonempty printable ASCII without whitespace or control characters".into());
        }
        Ok(Self(bytes))
    }
    #[cfg(windows)]
    fn text(&self) -> &str {
        std::str::from_utf8(&self.0).expect("credential validated as ASCII")
    }
}
impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential([redacted])")
    }
}
impl Drop for Credential {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishState {
    Prepared,
    Uploaded,
    Published,
    Uncertain,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublishOutcome {
    pub state: PublishState,
    /// True only after a confirmed post creation or CurseForge file acceptance.
    pub complete: bool,
    pub operation_id: String,
    pub remote_ids: Vec<String>,
    pub url: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublishMedia {
    pub file: String,
    pub sha256: String,
    pub bytes: u64,
    pub mime: String,
    pub alt_text: String,
    pub dimensions: Option<Dimensions>,
    pub frames: Option<u64>,
    pub duration_ms: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublishPreview {
    pub fingerprint: String,
    pub platform: Platform,
    pub destination: String,
    pub title: String,
    pub text: String,
    /// The exact attachments that will be sent. CurseForge contains the ZIP only.
    pub media: Vec<PublishMedia>,
    pub notices: Vec<String>,
    pub previous: Option<PublishOutcome>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Tumblr,
    X,
    CurseForge,
}
impl Endpoint {
    pub fn host(self) -> &'static str {
        match self {
            Self::Tumblr => "api.tumblr.com",
            Self::X => "api.x.com",
            Self::CurseForge => "www.curseforge.com",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

/// Testable streaming request. Header values can contain credentials: no Debug.
pub struct HttpRequest<'a> {
    pub endpoint: Endpoint,
    pub method: HttpMethod,
    pub path: String,
    pub content_type: Option<String>,
    pub credential: &'a Credential,
    pub body: &'a mut dyn Read,
    pub content_length: u64,
    pub response_limit: usize,
    pub timeout: Duration,
}
#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportErrorKind {
    Canceled,
    Connection,
    Timeout,
    Io,
    ResponseTooLarge,
    Unsupported,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransportError {
    pub kind: TransportErrorKind,
    /// True unless the implementation proves that no request bytes were sent.
    pub may_have_been_sent: bool,
}

pub trait Transport {
    fn execute(
        &mut self,
        request: HttpRequest<'_>,
        cancel: &AtomicBool,
    ) -> std::result::Result<HttpResponse, TransportError>;
    /// The default wait is cancellable in at most 50ms. Memory fakes override it.
    fn wait(&mut self, duration: Duration, cancel: &AtomicBool) -> Result<()> {
        let start = Instant::now();
        while start.elapsed() < duration {
            check_cancel(cancel)?;
            std::thread::sleep(
                (duration - start.elapsed().min(duration)).min(Duration::from_millis(50)),
            );
        }
        check_cancel(cancel)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct UploadedMedia {
    file: String,
    sha256: String,
    id: String,
    uploaded_bytes: u64,
    ready: bool,
    finalized: bool,
    metadata_set: bool,
    expires_at: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Intent {
    operation: String,
    endpoint: String,
    path: String,
    mutation: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Journal {
    schema: u32,
    fingerprint: String,
    destination: PublishDestination,
    outcome: PublishOutcome,
    uploaded: Vec<UploadedMedia>,
    in_flight: Option<Intent>,
}

struct VerifiedFile {
    info: PublishMedia,
    snapshot: Option<File>,
}
struct Prepared {
    preview: PublishPreview,
    receipt: ShareReceipt,
    files: Vec<VerifiedFile>,
}

pub fn preview_from_run(
    store: &RunStore,
    pack: &Path,
    profile: &PublishProfile,
    cancel: &AtomicBool,
) -> Result<PublishPreview> {
    Ok(prepare(store, pack, profile, cancel, false)?.preview)
}

/// Call only in response to an explicit Publish action after showing the preview.
pub fn publish_from_run(
    store: &RunStore,
    pack: &Path,
    profile: &PublishProfile,
    expected_fingerprint: &str,
    cancel: &AtomicBool,
) -> Result<PublishOutcome> {
    // Validate before reading any environment credential or initializing HTTP.
    let prepared = prepare(store, pack, profile, cancel, true)?;
    check_fingerprint(&prepared, expected_fingerprint)?;
    if let Some(previous) = &prepared.preview.previous {
        if previous.complete || previous.state == PublishState::Uncertain {
            return Ok(previous.clone());
        }
    }
    let credential = profile.credential_from_environment()?;
    let mut transport = NativeTransport::new()?;
    publish_prepared(
        store,
        profile,
        prepared,
        &credential,
        &mut transport,
        cancel,
    )
}

/// Identical publication logic with an explicitly provided transport and token.
/// Tests use a memory fake; this never opens a localhost listener.
pub fn publish_with_transport(
    store: &RunStore,
    pack: &Path,
    profile: &PublishProfile,
    expected_fingerprint: &str,
    credential: &Credential,
    transport: &mut dyn Transport,
    cancel: &AtomicBool,
) -> Result<PublishOutcome> {
    let prepared = prepare(store, pack, profile, cancel, true)?;
    check_fingerprint(&prepared, expected_fingerprint)?;
    publish_prepared(store, profile, prepared, credential, transport, cancel)
}

fn check_fingerprint(prepared: &Prepared, expected: &str) -> Result<()> {
    if prepared.preview.fingerprint != expected {
        return Err(
            "The pack or destination changed after preview; review a fresh publication preview"
                .into(),
        );
    }
    Ok(())
}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("Publication canceled".into())
    } else {
        Ok(())
    }
}
fn numeric_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id.bytes().all(|b| b.is_ascii_digit())
        && id.bytes().any(|b| b != b'0')
}
fn media_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn now_seconds() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|v| v.as_secs())
        .map_err(|_| "System clock precedes the Unix epoch".into())
}
fn read_limited_bytes(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if crate::store::is_linked(&metadata) || !metadata.is_file() || metadata.len() > limit as u64 {
        return Err("JSON receipt is linked, not a regular file, or exceeds its size limit".into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| e.to_string())?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > limit {
        return Err("JSON receipt grew beyond its size limit".into());
    }
    Ok(bytes)
}
fn read_limited_json<T: for<'de> Deserialize<'de>>(path: &Path, limit: usize) -> Result<T> {
    serde_json::from_slice(&read_limited_bytes(path, limit)?)
        .map_err(|_| "Invalid publication JSON receipt/profile".into())
}

fn mime_for(path: &str) -> Result<&'static str> {
    match Path::new(path).extension().and_then(|v| v.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => Ok("image/png"), "jpg" | "jpeg" => Ok("image/jpeg"),
        "webp" => Ok("image/webp"), "gif" => Ok("image/gif"),
        "mp4" => Ok("video/mp4"), "zip" => Ok("application/zip"),
        _ => Err("This publication client supports PNG, JPEG, WebP, GIF, MP4 and explicitly reviewed household ZIPs".into()),
    }
}
fn snapshot_checked(
    path: &Path,
    expected: &str,
    bytes: u64,
    cancel: &AtomicBool,
    snapshot: bool,
) -> Result<Option<File>> {
    if bytes == 0 || bytes > MAX_UPLOAD_FILE_BYTES {
        return Err(
            "Attachment is empty or exceeds the 2 GB client limit; the master remains unchanged"
                .into(),
        );
    }
    let metadata = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if crate::store::is_linked(&metadata) || !metadata.is_file() || metadata.len() != bytes {
        return Err("Packed attachment changed or is not a regular file".into());
    }
    let mut input = File::open(path).map_err(|e| e.to_string())?;
    let mut output = if snapshot {
        Some(tempfile::tempfile().map_err(|e| e.to_string())?)
    } else {
        None
    };
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        check_cancel(cancel)?;
        let count = input.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .ok_or("Attachment size overflow")?;
        if total > bytes {
            return Err("Packed attachment grew during verification".into());
        }
        hash.update(&buffer[..count]);
        if let Some(output) = output.as_mut() {
            output
                .write_all(&buffer[..count])
                .map_err(|e| e.to_string())?;
        }
    }
    if total != bytes || format!("{:x}", hash.finalize()) != expected {
        return Err("Packed attachment hash differs from the reviewed run artifact".into());
    }
    if let Some(output) = output.as_mut() {
        output.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    }
    Ok(output)
}

fn prepare(
    store: &RunStore,
    pack: &Path,
    profile: &PublishProfile,
    cancel: &AtomicBool,
    snapshot: bool,
) -> Result<Prepared> {
    profile.validate()?;
    check_cancel(cancel)?;
    crate::store::reject_symlink_components(pack)?;
    let pack = fs::canonicalize(pack).map_err(|e| format!("Cannot open share pack: {e}"))?;
    for marker in ["INCOMPLETE", "DOWNLOAD_INCOMPLETE"] {
        if pack.join(marker).exists() {
            return Err("Share pack preparation is incomplete".into());
        }
    }
    let receipt_path = crate::store::safe_join(&pack, "share.json")?;
    let receipt_bytes = read_limited_bytes(&receipt_path, MAX_RESPONSE_BYTES)?;
    let receipt_sha256 = digest(&receipt_bytes);
    let receipt: ShareReceipt =
        serde_json::from_slice(&receipt_bytes).map_err(|_| "Invalid share receipt JSON")?;
    if receipt.schema != 1
        || receipt.status != "prepared_not_published"
        || receipt.platform.platform != profile.platform()
    {
        return Err(
            "Share pack schema/status/platform does not match this publication profile".into(),
        );
    }
    if receipt.media.len() > 31
        || receipt.title.len() > 16_384
        || receipt.caption.len() > 262_144
        || receipt.tags.len() > 30
        || receipt.credits.len() > 128
    {
        return Err("Share pack exceeds publication text or attachment bounds".into());
    }
    let text = authored_text(&receipt)?;
    if profile.platform() == Platform::X
        && receipt
            .media
            .iter()
            .any(|m| mime_for(&m.file).ok() == Some("video/mp4"))
        && u64::from(store.plan.settings.fps.numerator)
            > 60 * u64::from(store.plan.settings.fps.denominator)
    {
        return Err("X video must be at most 60 fps. Choose an explicitly rendered compatible source; no frames are dropped".into());
    }
    let mut files = Vec::new();
    let mut names = BTreeSet::new();
    let mut total_bytes = 0u64;
    for item in &receipt.media {
        total_bytes = total_bytes
            .checked_add(item.bytes)
            .ok_or("Packed size overflow")?;
        if total_bytes > MAX_PACK_BYTES {
            return Err("Selected pack exceeds the 2.5 GB bounded client workload".into());
        }
    }
    // The public receipt is not authority: find matching CURRENT approved output.
    for item in &receipt.media {
        check_cancel(cancel)?;
        if !item.file.starts_with("media/") || !names.insert(item.file.clone()) {
            return Err("Duplicate or non-media packed attachment".into());
        }
        let artifact = store
            .manifest
            .artifacts
            .values()
            .find(|a| {
                a.sha256 == item.sha256
                    && a.bytes == item.bytes
                    && a.review == Review::Approved
                    && share::is_shareable_artifact(a)
                    && mime_for(&a.path).ok() == mime_for(&item.file).ok()
            })
            .ok_or("A packed attachment has no current Approved shareable artifact in this run")?;
        let source = store.path(&artifact.path)?;
        if artifact.kind.starts_with("delivery_") {
            share::verify_media_for_sharing(store, artifact, cancel)?;
        } else {
            snapshot_checked(&source, &artifact.sha256, artifact.bytes, cancel, false)?;
        }
        let path = crate::store::safe_join(&pack, &item.file)?;
        let file = snapshot_checked(
            &path,
            &item.sha256,
            item.bytes,
            cancel,
            snapshot && profile.platform() != Platform::CurseForge,
        )?;
        if item.alt_text.chars().count() > 4096 {
            return Err("Attachment alt text exceeds 4096 characters".into());
        }
        let duration_ms = artifact.frames.map(|n| {
            let fps = if artifact.kind.ends_with("_gif") {
                store.plan.settings.gif_fps
            } else {
                store.plan.settings.fps
            };
            ((u128::from(n) * u128::from(fps.denominator) * 1000)
                / u128::from(fps.numerator.max(1)))
            .min(u128::from(u64::MAX)) as u64
        });
        files.push(VerifiedFile {
            info: PublishMedia {
                file: item.file.clone(),
                sha256: item.sha256.clone(),
                bytes: item.bytes,
                mime: mime_for(&item.file)?.into(),
                alt_text: item.alt_text.clone(),
                dimensions: artifact.dimensions,
                frames: artifact.frames,
                duration_ms,
            },
            snapshot: file,
        });
    }
    let mut notices = Vec::new();
    let download_binding;
    if profile.platform() == Platform::CurseForge {
        let attachment = crate::download::verify_download_attachment(&pack, cancel)?;
        let archive = crate::download::verify_household_archive(store, cancel)?;
        if !archive.members.iter().any(|member| {
            external_cas_tray::TrayName::parse(&member.filename)
                .ok()
                .is_some_and(|name| {
                    matches!(
                        name.kind,
                        external_cas_tray::TrayKind::HouseholdPortrait
                            | external_cas_tray::TrayKind::SimPortrait
                    )
                })
        }) {
            return Err("CurseForge Sims/Households submissions require the householdbinary, trayitem and at least one native .hhi or .sgi portrait. The saved source has no portrait; it will not be fabricated or uploaded as a complete site submission".into());
        }
        let current = store
            .manifest
            .artifacts
            .get(crate::download::HOUSEHOLD_ARCHIVE_PATH)
            .ok_or("No reviewed household archive is recorded in this run")?;
        if current.review != Review::Approved
            || current.kind != "household_tray_archive"
            || archive.archive_sha256 != attachment.archive_sha256
            || archive.archive_bytes != attachment.archive_bytes
            || current.sha256 != attachment.archive_sha256
            || current.bytes != attachment.archive_bytes
        {
            return Err(
                "The attached household ZIP is not the current separately Approved archive".into(),
            );
        }
        if total_bytes
            .checked_add(attachment.archive_bytes)
            .is_none_or(|n| n > MAX_PACK_BYTES)
        {
            return Err(
                "Media and household ZIP together exceed the 2.5 GB bounded pack workload".into(),
            );
        }
        let path = crate::store::safe_join(&pack, &attachment.archive_path)?;
        let file = snapshot_checked(
            &path,
            &attachment.archive_sha256,
            attachment.archive_bytes,
            cancel,
            snapshot,
        )?;
        download_binding = Some(serde_json::to_value(&attachment).map_err(|e| e.to_string())?);
        files.clear();
        files.push(VerifiedFile {
            info: PublishMedia {
                file: attachment.archive_path,
                sha256: attachment.archive_sha256,
                bytes: attachment.archive_bytes,
                mime: "application/zip".into(),
                alt_text: String::new(),
                dimensions: None,
                frames: None,
                duration_ms: None,
            },
            snapshot: file,
        });
        notices.push("Uploads the separately reviewed entire-household ZIP to the existing project. Preview images and project galleries remain in the author portal; this API does not publish them.".into());
        notices.push("A successful file upload is still subject to CurseForge moderation; Uploaded does not mean publicly released.".into());
    } else {
        download_binding = None;
    }
    validate_media(profile.platform(), &files, &text, &receipt, &mut notices)?;
    // The operation key identifies the exact public pack and destination.
    // Approval is reverified separately above: moving an identical current
    // artifact must not bypass an earlier uncertain submission of this pack.
    let fingerprint = digest(&serde_json::to_vec(&json!({
        "schema":JOURNAL_SCHEMA,"destination":profile.destination,"receipt":receipt,"share_sha256":receipt_sha256,
        "download":download_binding
    })).map_err(|e| e.to_string())?);
    let previous = load_journal(store, &fingerprint)?.map(|j| recovered_outcome(j));
    let destination = match &profile.destination {
        PublishDestination::Tumblr { blog } => format!("Tumblr blog {blog}"),
        PublishDestination::X { user_id } => format!("X account {user_id}"),
        PublishDestination::CurseForge { project_id, .. } => {
            format!("CurseForge project {project_id}")
        }
    };
    Ok(Prepared {
        preview: PublishPreview {
            fingerprint,
            platform: profile.platform(),
            destination,
            title: receipt.title.clone(),
            text,
            media: files.iter().map(|f| f.info.clone()).collect(),
            notices,
            previous,
        },
        receipt,
        files,
    })
}

fn authored_text(receipt: &ShareReceipt) -> Result<String> {
    if receipt
        .tags
        .iter()
        .any(|s| s.is_empty() || s.chars().count() > 140 || s.contains([',', '\n', '\r', '\0']))
        || receipt.credits.iter().any(|s| s.len() > 8192)
    {
        return Err("Invalid or excessive publication tags/credits".into());
    }
    let mut parts = Vec::new();
    if !receipt.title.is_empty() {
        parts.push(receipt.title.clone());
    }
    if !receipt.caption.is_empty() {
        parts.push(receipt.caption.clone());
    }
    if !receipt.credits.is_empty() {
        parts.push(receipt.credits.join("\n"));
    }
    if receipt.platform.platform == Platform::X && !receipt.tags.is_empty() {
        if receipt
            .tags
            .iter()
            .any(|t| !t.chars().all(|c| c.is_alphanumeric() || c == '_'))
        {
            return Err("X tags must contain only letters, digits and underscores; edit the pack caption explicitly".into());
        }
        parts.push(
            receipt
                .tags
                .iter()
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    let text = parts.join("\n\n");
    if text.contains('\0') {
        return Err("Publication text contains a NUL character".into());
    }
    Ok(text)
}

fn validate_media(
    platform: Platform,
    files: &[VerifiedFile],
    text: &str,
    receipt: &ShareReceipt,
    notices: &mut Vec<String>,
) -> Result<()> {
    if files.is_empty() {
        return Err("Select at least one reviewed attachment".into());
    }
    match platform {
        Platform::Tumblr => {
            let videos = files
                .iter()
                .filter(|f| f.info.mime.starts_with("video/"))
                .count();
            if videos > 1 || files.len() - videos > 30 {
                return Err(
                    "Tumblr accepts at most 30 image/GIF blocks and one uploaded video per post"
                        .into(),
                );
            }
            if receipt.title.chars().count() > 4096 || text.chars().count() > 262_144 {
                return Err(
                    "Tumblr publication text exceeds this client's block/post limit".into(),
                );
            }
            for file in files {
                let m = &file.info;
                let limit = match m.mime.as_str() {
                    "video/mp4" => 500_000_000,
                    "image/gif" => 10_000_000,
                    _ => 20_000_000,
                };
                if m.bytes > limit {
                    return Err(format!(
                        "{} exceeds Tumblr's {limit}-byte {} upload limit; choose a reviewed derivative",
                        m.file, m.mime
                    ));
                }
                if m.mime == "video/mp4" && m.duration_ms.is_none_or(|d| d > 600_000) {
                    return Err("Tumblr video needs a known duration of at most 10 minutes".into());
                }
                if let Some(size) = m.dimensions {
                    if m.mime.starts_with("image/")
                        && (size.width >= 10_000
                            || size.height >= 10_000
                            || u64::from(size.width) * u64::from(size.height) >= 100_000_000)
                    {
                        return Err("Tumblr image dimensions exceed the documented bounds".into());
                    }
                }
                if m.mime == "image/gif" && m.bytes > 5_000_000 {
                    notices.push(format!("{} exceeds 5 MB; Tumblr may display only its first frame if conversion fails", m.file));
                }
            }
            notices.push("Tumblr can transcode uploaded videos and GIFs; local reviewed masters are preserved.".into());
        }
        Platform::X => {
            let motion = files
                .iter()
                .filter(|f| matches!(f.info.mime.as_str(), "video/mp4" | "image/gif"))
                .count();
            if (motion != 0 && files.len() != 1) || files.len() > 4 {
                return Err("X supports up to four still images, or one GIF, or one video per post; choose one supported selection".into());
            }
            if x_text_upper_bound(text) > 280 {
                return Err("X caption exceeds the conservative 280-character weighted limit. Shorten its title/caption/credits/tags explicitly; nothing is truncated".into());
            }
            for file in files {
                let m = &file.info;
                let limit = match m.mime.as_str() {
                    "video/mp4" => MAX_UPLOAD_FILE_BYTES,
                    "image/gif" => 15_000_000,
                    _ => 5_000_000,
                };
                if m.bytes > limit {
                    return Err(format!(
                        "{} exceeds the supported X {} upload size ({limit} bytes); choose a reviewed derivative",
                        m.file, m.mime
                    ));
                }
                if m.alt_text.chars().count() > 1000 {
                    return Err("X alt text exceeds 1000 characters".into());
                }
                if m.mime == "image/gif" {
                    let size = m.dimensions.ok_or("X GIF requires verified dimensions")?;
                    let frames = m.frames.ok_or("X GIF requires verified frame count")?;
                    if size.width > 1280
                        || size.height > 1080
                        || frames > 350
                        || u128::from(size.width) * u128::from(size.height) * u128::from(frames)
                            > 300_000_000
                    {
                        return Err("X GIF exceeds its supported dimension/frame/pixel bounds; use a reviewed smaller GIF or MP4".into());
                    }
                }
                if m.mime == "video/mp4" {
                    let duration = m.duration_ms.ok_or("X video needs a known duration")?;
                    if !(500..=1_200_000).contains(&duration) {
                        return Err(
                            "This X client supports video durations from 0.5 seconds to 20 minutes"
                                .into(),
                        );
                    }
                    let size = m.dimensions.ok_or("X video needs verified dimensions")?;
                    if size.width < 32
                        || size.height < 32
                        || size.width.max(size.height) > 1280
                        || size.width.min(size.height) > 1024
                        || u64::from(size.width) > 3 * u64::from(size.height)
                        || u64::from(size.height) > 3 * u64::from(size.width)
                    {
                        return Err("Choose an X video derivative within 32–1280 pixels, short edge at most 1024, aspect ratio 1:3–3:1; the master is not resized".into());
                    }
                }
            }
            notices.push("X verifies account entitlements again when creating the post. This client uses a bounded 2 GB, 20-minute video profile and does not silently resize or truncate.".into());
            notices.push("Caption weighting is conservative for URL/emoji sequences; the API remains authoritative.".into());
        }
        Platform::CurseForge => {
            if files.len() != 1
                || files[0].info.mime != "application/zip"
                || files[0].info.bytes >= 2_000_000_000
            {
                return Err(
                    "CurseForge requires one separately reviewed household ZIP smaller than 2 GB"
                        .into(),
                );
            }
        }
        _ => return Err("No verified native publication API for this service".into()),
    }
    Ok(())
}
fn x_text_upper_bound(text: &str) -> usize {
    fn weight(c: char) -> usize {
        match c as u32 {
            0..=4351 | 8192..=8205 | 8208..=8223 | 8242..=8247 => 1,
            _ => 2,
        }
    }
    let mut total = text.chars().map(weight).sum::<usize>();
    for word in text.split_whitespace() {
        if word.starts_with("https://") || word.starts_with("http://") {
            total += 23usize.saturating_sub(word.chars().map(weight).sum::<usize>());
        }
    }
    total
}

fn journal_path(store: &RunStore, fingerprint: &str) -> Result<PathBuf> {
    if fingerprint.len() != 64 || !fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid publication fingerprint".into());
    }
    store.path(&format!("publish/{fingerprint}.json"))
}
fn load_journal(store: &RunStore, fingerprint: &str) -> Result<Option<Journal>> {
    let path = journal_path(store, fingerprint)?;
    if !path.exists() {
        return Ok(None);
    }
    let journal: Journal = read_limited_json(&path, 512 * 1024)?;
    if journal.schema != JOURNAL_SCHEMA
        || journal.fingerprint != fingerprint
        || journal.outcome.operation_id != fingerprint
        || journal.uploaded.len() > 31
        || journal.outcome.remote_ids.len() > 64
        || (journal.outcome.state == PublishState::Published && !journal.outcome.complete)
        || (journal.outcome.complete
            && !matches!(
                journal.outcome.state,
                PublishState::Published | PublishState::Uploaded
            ))
    {
        return Err("Publication journal does not match its immutable operation or has an inconsistent outcome".into());
    }
    Ok(Some(journal))
}
fn recovered_outcome(mut journal: Journal) -> PublishOutcome {
    if journal.in_flight.as_ref().is_some_and(|i| i.mutation) {
        journal.outcome.state = PublishState::Uncertain;
        journal.outcome.complete = false;
        journal.outcome.message = "A previous request was interrupted before its outcome was recorded. Inspect the destination; this operation will not be resent.".into();
    }
    journal.outcome
}

fn publish_prepared(
    store: &RunStore,
    profile: &PublishProfile,
    mut prepared: Prepared,
    credential: &Credential,
    transport: &mut dyn Transport,
    cancel: &AtomicBool,
) -> Result<PublishOutcome> {
    if let Some(previous) = &prepared.preview.previous {
        if previous.complete || previous.state == PublishState::Uncertain {
            return Ok(previous.clone());
        }
    }
    let fingerprint = &prepared.preview.fingerprint;
    let directory = store.path("publish")?;
    if !directory.exists() {
        fs::create_dir(&directory).map_err(|e| e.to_string())?;
    }
    if !directory.is_dir() {
        return Err("Private publication journal path is not a directory".into());
    }
    let mut journal = load_journal(store, fingerprint)?.unwrap_or_else(|| Journal {
        schema: JOURNAL_SCHEMA,
        fingerprint: fingerprint.clone(),
        destination: profile.destination.clone(),
        outcome: PublishOutcome {
            state: PublishState::Prepared,
            complete: false,
            operation_id: fingerprint.clone(),
            remote_ids: vec![],
            url: None,
            message: "Reviewed and prepared; no remote creation confirmed".into(),
        },
        uploaded: vec![],
        in_flight: None,
    });
    if journal.destination != profile.destination {
        return Err("Private journal target differs from the reviewed target".into());
    }
    if journal.uploaded.len() > prepared.files.len()
        || journal.uploaded.iter().any(|m| {
            !media_id(&m.id)
                || !prepared.files.iter().any(|f| {
                    f.info.file == m.file
                        && f.info.sha256 == m.sha256
                        && m.uploaded_bytes <= f.info.bytes
                })
        })
    {
        return Err("Publication upload journal no longer matches the reviewed attachments".into());
    }
    journal.in_flight = None; // An interrupted GET is safe; mutations returned above.
    let mut engine = Engine {
        store,
        journal,
        credential,
        transport,
        cancel,
        started: Instant::now(),
    };
    engine.persist()?;
    let result = match &profile.destination {
        PublishDestination::Tumblr { blog } => publish_tumblr(&mut engine, blog, &mut prepared),
        PublishDestination::X { user_id } => publish_x(&mut engine, user_id, &mut prepared),
        PublishDestination::CurseForge {
            project_id,
            game_version_ids,
            release_type,
            display_name,
        } => publish_curseforge(
            &mut engine,
            *project_id,
            game_version_ids,
            *release_type,
            display_name,
            &mut prepared,
        ),
    };
    if let Err(error) = result {
        if engine
            .journal
            .in_flight
            .as_ref()
            .is_some_and(|i| i.mutation)
        {
            engine.journal.outcome.state = PublishState::Uncertain;
            engine.journal.outcome.complete = false;
            engine.journal.outcome.message = format!(
                "{error}. A remote mutation may have succeeded. Inspect the destination and recorded IDs; this operation will not be resent."
            );
        } else {
            engine.journal.outcome.message = error;
            engine.journal.outcome.complete = false;
        }
        // If persistence itself fails, the preceding durable intent remains the
        // conservative restart boundary. Return the remote IDs we did receive.
        if engine.persist().is_err() {
            engine.journal.outcome.message.push_str(" The local outcome could not be saved; retain these remote IDs and inspect the destination before any further action.");
        }
    }
    Ok(engine.journal.outcome)
}

struct Engine<'a> {
    store: &'a RunStore,
    journal: Journal,
    credential: &'a Credential,
    transport: &'a mut dyn Transport,
    cancel: &'a AtomicBool,
    started: Instant,
}
impl Engine<'_> {
    fn persist(&self) -> Result<()> {
        crate::store::atomic_json(
            &journal_path(self.store, &self.journal.fingerprint)?,
            &self.journal,
        )
    }
    fn check(&self) -> Result<()> {
        check_cancel(self.cancel)?;
        if self.started.elapsed() >= Duration::from_secs(MAX_PUBLICATION_SECONDS) {
            return Err("Publication reached its finite one-hour time budget".into());
        }
        Ok(())
    }
    fn ack(&mut self) -> Result<()> {
        let previous = self.journal.in_flight.take();
        let result = self.persist();
        if result.is_err() {
            self.journal.in_flight = previous;
        }
        result
    }
    fn request(
        &mut self,
        endpoint: Endpoint,
        method: HttpMethod,
        path: &str,
        operation: &str,
        mut body: Body,
    ) -> Result<HttpResponse> {
        self.check()?;
        if !safe_endpoint_path(endpoint, path) {
            return Err("Refusing an unsupported publication endpoint".into());
        }
        let mutation = method == HttpMethod::Post;
        if mutation {
            self.journal.in_flight = Some(Intent {
                operation: operation.into(),
                endpoint: endpoint.host().into(),
                path: path.into(),
                mutation,
            });
            self.persist()?; // Must be durable before the transport sees a byte.
        }
        let length = body.length;
        let content_type = body.content_type.clone();
        let remaining =
            Duration::from_secs(MAX_PUBLICATION_SECONDS).saturating_sub(self.started.elapsed());
        let result = self.transport.execute(
            HttpRequest {
                endpoint,
                method,
                path: path.into(),
                content_type,
                credential: self.credential,
                body: &mut body,
                content_length: length,
                response_limit: MAX_RESPONSE_BYTES,
                timeout: Duration::from_secs(MAX_REQUEST_SECONDS).min(remaining),
            },
            self.cancel,
        );
        let response = match result {
            Ok(response) => response,
            Err(error) => {
                if !mutation || !error.may_have_been_sent {
                    self.journal.in_flight = None;
                    self.persist()?;
                }
                return Err(format!("{operation} stopped: {:?}", error.kind));
            }
        };
        if response.body.len() > MAX_RESPONSE_BYTES {
            return Err(format!("{operation} response exceeded the 1 MiB limit"));
        }
        if !(200..300).contains(&response.status) {
            // 408/409/5xx may follow a committed mutation. No replay is safe.
            if !mutation
                || ((400..500).contains(&response.status) && !matches!(response.status, 408 | 409))
            {
                self.journal.in_flight = None;
                self.persist()?;
            }
            let detail = match response.status {
                401 => "the token is missing, expired or unauthorized",
                403 => "the account lacks permission, entitlement or accepted media settings",
                413 => "the service rejected the attachment size",
                429 => "the service rate limit was reached; no retry was performed",
                300..=399 => "redirects are refused to protect the credential",
                _ => "the service rejected the request or could not confirm it",
            };
            // Never copy a server response into errors/journals: it can reflect
            // credentials, private account data, or untrusted control text.
            return Err(format!("{operation}: HTTP {} — {detail}", response.status));
        }
        Ok(response)
    }
    fn json(
        &mut self,
        endpoint: Endpoint,
        method: HttpMethod,
        path: &str,
        operation: &str,
        value: Option<Value>,
    ) -> Result<Value> {
        let body = match value {
            Some(v) => Body::json(v)?,
            None => Body::empty(),
        };
        let response = self.request(endpoint, method, path, operation, body)?;
        serde_json::from_slice(&response.body)
            .map_err(|_| format!("{operation} returned an invalid JSON response"))
    }
    fn complete(
        &mut self,
        state: PublishState,
        id: String,
        url: Option<String>,
        message: &str,
    ) -> Result<()> {
        if !self.journal.outcome.remote_ids.contains(&id) {
            self.journal.outcome.remote_ids.push(id);
        }
        self.journal.outcome.state = state;
        self.journal.outcome.complete = true;
        self.journal.outcome.url = url;
        self.journal.outcome.message = message.into();
        self.ack()
    }
    fn remember_upload(
        &mut self,
        file: &PublishMedia,
        id: String,
        bytes: u64,
        finalized: bool,
        ready: bool,
        ttl: u64,
    ) -> Result<usize> {
        if ttl == 0 || ttl > 7 * 86_400 {
            return Err("X returned an unsupported media expiry interval".into());
        }
        self.journal.uploaded.push(UploadedMedia {
            file: file.file.clone(),
            sha256: file.sha256.clone(),
            id: id.clone(),
            uploaded_bytes: bytes,
            finalized,
            ready,
            metadata_set: false,
            expires_at: now_seconds()?.saturating_add(ttl),
        });
        self.journal.outcome.remote_ids.push(id);
        self.journal.outcome.state = PublishState::Uploaded;
        self.journal.outcome.message =
            "Media upload exists; no public post has been confirmed".into();
        self.ack()?;
        Ok(self.journal.uploaded.len() - 1)
    }
}

fn safe_endpoint_path(endpoint: Endpoint, path: &str) -> bool {
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains(['\\', '#', '\r', '\n', '\0'])
        || path.len() > 512
        || !path.is_ascii()
    {
        return false;
    }
    match endpoint {
        Endpoint::Tumblr => {
            path == "/v2/user/info" || (path.starts_with("/v2/blog/") && path.ends_with("/posts"))
        }
        Endpoint::X => {
            path == "/2/users/me"
                || path == "/2/tweets"
                || path == "/2/media/metadata"
                || path.starts_with("/2/media/upload")
        }
        Endpoint::CurseForge => {
            path.starts_with("/api/projects/") && path.ends_with("/upload-file")
        }
    }
}

struct Body {
    readers: std::collections::VecDeque<Box<dyn Read>>,
    length: u64,
    content_type: Option<String>,
}
impl Body {
    fn empty() -> Self {
        Self {
            readers: Default::default(),
            length: 0,
            content_type: None,
        }
    }
    fn bytes(bytes: Vec<u8>, content_type: &str) -> Self {
        let mut body = Self::empty();
        body.content_type = Some(content_type.into());
        body.push_bytes(bytes);
        body
    }
    fn json(value: Value) -> Result<Self> {
        let bytes = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err("JSON request exceeds its 1 MiB limit".into());
        }
        Ok(Self::bytes(bytes, "application/json"))
    }
    fn multipart(boundary: &str) -> Self {
        Self {
            readers: Default::default(),
            length: 0,
            content_type: Some(format!("multipart/form-data; boundary={boundary}")),
        }
    }
    fn push_bytes(&mut self, bytes: Vec<u8>) {
        self.length += bytes.len() as u64;
        self.readers.push_back(Box::new(Cursor::new(bytes)));
    }
    fn field(&mut self, boundary: &str, name: &str, value: &[u8], mime: Option<&str>) {
        let mut header =
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n");
        if let Some(mime) = mime {
            header.push_str(&format!("Content-Type: {mime}\r\n"));
        }
        header.push_str("\r\n");
        self.push_bytes(header.into_bytes());
        self.push_bytes(value.to_vec());
        self.push_bytes(b"\r\n".to_vec());
    }
    fn file(
        &mut self,
        boundary: &str,
        name: &str,
        file: &VerifiedFile,
        offset: u64,
        bytes: u64,
    ) -> Result<()> {
        if offset
            .checked_add(bytes)
            .is_none_or(|v| v > file.info.bytes)
        {
            return Err("Multipart file slice exceeds verified bytes".into());
        }
        let filename = Path::new(&file.info.file)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or("Invalid public attachment name")?;
        if !filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        {
            return Err("Unsafe multipart attachment name".into());
        }
        let mut reader = file
            .snapshot
            .as_ref()
            .ok_or("Publication requires a verified file snapshot")?
            .try_clone()
            .map_err(|e| e.to_string())?;
        reader
            .seek(SeekFrom::Start(offset))
            .map_err(|e| e.to_string())?;
        self.push_bytes(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: {}\r\n\r\n", file.info.mime).into_bytes());
        self.length = self
            .length
            .checked_add(bytes)
            .ok_or("Multipart length overflow")?;
        self.readers.push_back(Box::new(reader.take(bytes)));
        self.push_bytes(b"\r\n".to_vec());
        Ok(())
    }
    fn finish(&mut self, boundary: &str) {
        self.push_bytes(format!("--{boundary}--\r\n").into_bytes());
    }
}
impl Read for Body {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        while let Some(reader) = self.readers.front_mut() {
            let count = reader.read(output)?;
            if count != 0 {
                return Ok(count);
            }
            self.readers.pop_front();
        }
        Ok(0)
    }
}
fn boundary(engine: &Engine<'_>, purpose: &str) -> String {
    format!(
        "externalcas{}",
        &digest(format!("{}:{purpose}", engine.journal.fingerprint).as_bytes())[..48]
    )
}
fn json_id(value: &Value, pointer: &str) -> Result<String> {
    let value = value
        .pointer(pointer)
        .ok_or("Successful API response did not contain a remote ID")?;
    let id = value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|n| n.to_string()))
        .ok_or("API remote ID has an unsupported type")?;
    if !numeric_id(&id) {
        return Err("API remote ID is malformed".into());
    }
    Ok(id)
}
fn json_media_id(value: &Value, pointer: &str) -> Result<String> {
    let value = value
        .pointer(pointer)
        .ok_or("Successful API response did not contain a media ID")?;
    let id = value
        .as_str()
        .map(str::to_owned)
        .or_else(|| value.as_u64().map(|n| n.to_string()))
        .ok_or("API media ID has an unsupported type")?;
    if !media_id(&id) {
        return Err("API media ID contains unsupported URL characters".into());
    }
    Ok(id)
}
fn reject_partial_errors(value: &Value) -> Result<()> {
    if value
        .get("errors")
        .and_then(Value::as_array)
        .is_some_and(|e| !e.is_empty())
    {
        return Err(
            "The API returned partial errors; the client will not assume complete success".into(),
        );
    }
    Ok(())
}

fn publish_tumblr(engine: &mut Engine<'_>, blog: &str, prepared: &mut Prepared) -> Result<()> {
    let user = engine.json(
        Endpoint::Tumblr,
        HttpMethod::Get,
        "/v2/user/info",
        "Verify Tumblr blog",
        None,
    )?;
    // Tumblr documents this list as blogs the authenticated user can post to.
    if !user
        .pointer("/response/user/blogs")
        .and_then(Value::as_array)
        .is_some_and(|blogs| {
            blogs
                .iter()
                .any(|b| b.get("name").and_then(Value::as_str) == Some(blog))
        })
    {
        return Err("The supplied Tumblr user token cannot post to the reviewed blog".into());
    }
    let mut blocks = Vec::new();
    for (index, file) in prepared.files.iter().enumerate() {
        let mut media = json!({"type":file.info.mime,"identifier":format!("media_{index}")});
        if let Some(size) = file.info.dimensions {
            media["width"] = json!(size.width);
            media["height"] = json!(size.height);
        }
        blocks.push(if file.info.mime.starts_with("video/") {
            json!({"type":"video","provider":"tumblr","media":media})
        } else {
            json!({"type":"image","media":[media],"alt_text":file.info.alt_text})
        });
    }
    for paragraph in prepared.preview.text.split('\n') {
        if paragraph.is_empty() {
            blocks.push(json!({"type":"text","text":""}));
            continue;
        }
        let mut chars = paragraph.chars().peekable();
        while chars.peek().is_some() {
            let chunk: String = chars.by_ref().take(4096).collect();
            blocks.push(json!({"type":"text","text":chunk}));
        }
    }
    if blocks.len() > 1000 {
        return Err(
            "Tumblr content exceeds 1000 text/media blocks; edit the caption before publishing"
                .into(),
        );
    }
    let value =
        json!({"content":blocks,"state":"published","tags":prepared.receipt.tags.join(",")});
    let encoded = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
    if encoded.len() > MAX_RESPONSE_BYTES {
        return Err("Tumblr NPF content exceeds 1 MiB".into());
    }
    let boundary = boundary(engine, "tumblr-post");
    let mut body = Body::multipart(&boundary);
    body.field(&boundary, "json", &encoded, Some("application/json"));
    for (index, file) in prepared.files.iter().enumerate() {
        body.file(
            &boundary,
            &format!("media_{index}"),
            file,
            0,
            file.info.bytes,
        )?;
    }
    body.finish(&boundary);
    let response = engine.request(
        Endpoint::Tumblr,
        HttpMethod::Post,
        &format!("/v2/blog/{blog}/posts"),
        "Create Tumblr post",
        body,
    )?;
    let value: Value = serde_json::from_slice(&response.body)
        .map_err(|_| "Tumblr creation response is invalid JSON")?;
    reject_partial_errors(&value)?;
    let id = json_id(&value, "/response/id")?;
    engine.complete(
        PublishState::Published,
        id.clone(),
        Some(format!("https://www.tumblr.com/{blog}/{id}")),
        "Tumblr confirmed post creation. Uploaded video processing may delay its public display.",
    )
}

fn publish_x(engine: &mut Engine<'_>, user_id: &str, prepared: &mut Prepared) -> Result<()> {
    let identity = engine.json(
        Endpoint::X,
        HttpMethod::Get,
        "/2/users/me",
        "Verify X account",
        None,
    )?;
    reject_partial_errors(&identity)?;
    if json_id(&identity, "/data/id")? != user_id {
        return Err(
            "The X token belongs to a different account from the reviewed numeric account ID"
                .into(),
        );
    }
    let mut media_ids = Vec::new();
    for file in &prepared.files {
        engine.check()?;
        let existing = engine
            .journal
            .uploaded
            .iter()
            .position(|u| u.file == file.info.file && u.sha256 == file.info.sha256);
        let index = if let Some(index) = existing {
            if engine.journal.uploaded[index].expires_at <= now_seconds()?.saturating_add(10) {
                return Err("A previously uploaded X media ID expired. Inspect the prior upload; prepare a new reviewed operation instead of silently duplicating it".into());
            }
            index
        } else if !matches!(file.info.mime.as_str(), "video/mp4" | "image/gif") {
            let boundary = boundary(engine, &file.info.file);
            let mut body = Body::multipart(&boundary);
            body.field(&boundary, "media_category", b"tweet_image", None);
            body.file(&boundary, "media", file, 0, file.info.bytes)?;
            body.finish(&boundary);
            let response = engine.request(
                Endpoint::X,
                HttpMethod::Post,
                "/2/media/upload",
                "Upload X image",
                body,
            )?;
            let value: Value = serde_json::from_slice(&response.body)
                .map_err(|_| "X image response is invalid JSON")?;
            reject_partial_errors(&value)?;
            let id = json_media_id(&value, "/data/id")?;
            let ttl = value
                .pointer("/data/expires_after_secs")
                .and_then(Value::as_u64)
                .ok_or("X image response has no expiry")?;
            let ready = value.pointer("/data/processing_info").is_none();
            let index =
                engine.remember_upload(&file.info, id, file.info.bytes, true, ready, ttl)?;
            if !ready {
                x_wait_for_processing(engine, index, Some(value))?;
            }
            index
        } else {
            let category = if file.info.mime == "image/gif" {
                "tweet_gif"
            } else {
                "tweet_video"
            };
            let value = engine.json(Endpoint::X, HttpMethod::Post, "/2/media/upload/initialize", "Initialize X media", Some(json!({
                "media_type":file.info.mime,"total_bytes":file.info.bytes,"media_category":category
            })))?;
            reject_partial_errors(&value)?;
            let id = json_media_id(&value, "/data/id")?;
            let ttl = value
                .pointer("/data/expires_after_secs")
                .and_then(Value::as_u64)
                .ok_or("X upload initialization has no expiry")?;
            engine.remember_upload(&file.info, id, 0, false, false, ttl)?
        };
        if !engine.journal.uploaded[index].finalized {
            let id = engine.journal.uploaded[index].id.clone();
            let mut offset = engine.journal.uploaded[index].uploaded_bytes;
            if offset % UPLOAD_CHUNK_BYTES != 0 && offset != file.info.bytes {
                return Err("X journal contains a non-boundary chunk offset".into());
            }
            while offset < file.info.bytes {
                let bytes = (file.info.bytes - offset).min(UPLOAD_CHUNK_BYTES);
                let boundary = boundary(engine, &format!("{}:{offset}", file.info.file));
                let mut body = Body::multipart(&boundary);
                body.field(
                    &boundary,
                    "segment_index",
                    (offset / UPLOAD_CHUNK_BYTES).to_string().as_bytes(),
                    None,
                );
                body.file(&boundary, "media", file, offset, bytes)?;
                body.finish(&boundary);
                engine.request(
                    Endpoint::X,
                    HttpMethod::Post,
                    &format!("/2/media/upload/{id}/append"),
                    "Append X media chunk",
                    body,
                )?;
                offset += bytes;
                engine.journal.uploaded[index].uploaded_bytes = offset;
                engine.ack()?;
            }
            let value = engine.json(
                Endpoint::X,
                HttpMethod::Post,
                &format!("/2/media/upload/{id}/finalize"),
                "Finalize X media",
                None,
            )?;
            reject_partial_errors(&value)?;
            if json_media_id(&value, "/data/id")? != id {
                return Err("X finalize response identifies a different upload".into());
            }
            engine.journal.uploaded[index].finalized = true;
            engine.journal.uploaded[index].ready = value.pointer("/data/processing_info").is_none();
            engine.ack()?;
            if !engine.journal.uploaded[index].ready {
                x_wait_for_processing(engine, index, Some(value))?;
            }
        } else if !engine.journal.uploaded[index].ready {
            x_wait_for_processing(engine, index, None)?;
        }
        let id = engine.journal.uploaded[index].id.clone();
        if !file.info.alt_text.is_empty() && !engine.journal.uploaded[index].metadata_set {
            let response = engine.json(
                Endpoint::X,
                HttpMethod::Post,
                "/2/media/metadata",
                "Set X accessibility description",
                Some(json!({
                    "id":id,"metadata":{"alt_text":{"text":file.info.alt_text}}
                })),
            )?;
            reject_partial_errors(&response)?;
            if json_media_id(&response, "/data/id")? != id {
                return Err("X metadata response identifies a different media item".into());
            }
            engine.journal.uploaded[index].metadata_set = true;
            engine.ack()?;
        }
        media_ids.push(id);
    }
    let value = engine.json(
        Endpoint::X,
        HttpMethod::Post,
        "/2/tweets",
        "Create X post",
        Some(json!({
            "text":prepared.preview.text,"media":{"media_ids":media_ids}
        })),
    )?;
    reject_partial_errors(&value)?;
    let id = json_id(&value, "/data/id")?;
    engine.complete(
        PublishState::Published,
        id.clone(),
        Some(format!("https://x.com/i/status/{id}")),
        "X confirmed creation of the reviewed post.",
    )
}

fn x_wait_for_processing(
    engine: &mut Engine<'_>,
    index: usize,
    mut value: Option<Value>,
) -> Result<()> {
    let id = engine.journal.uploaded[index].id.clone();
    for _ in 0..MAX_STATUS_POLLS {
        engine.check()?;
        if engine.journal.uploaded[index].expires_at <= now_seconds()? {
            return Err("X media expired before processing completed".into());
        }
        let response = if let Some(value) = value.take() {
            value
        } else {
            engine.json(
                Endpoint::X,
                HttpMethod::Get,
                &format!("/2/media/upload?command=STATUS&media_id={id}"),
                "Check X media processing",
                None,
            )?
        };
        reject_partial_errors(&response)?;
        if json_media_id(&response, "/data/id")? != id {
            return Err("X processing response identifies a different upload".into());
        }
        let info = response
            .pointer("/data/processing_info")
            .ok_or("X processing status is missing")?;
        match info.get("state").and_then(Value::as_str) {
            Some("succeeded") => {
                engine.journal.uploaded[index].ready = true;
                engine.ack()?;
                return Ok(());
            }
            Some("failed") => return Err("X rejected media processing; no post was created".into()),
            Some("pending" | "in_progress") => {
                let seconds = info
                    .get("check_after_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(1);
                if seconds > 60 {
                    return Err("X requested a processing wait longer than the bounded poll interval; resume this reviewed operation later".into());
                }
                engine
                    .transport
                    .wait(Duration::from_secs(seconds.max(1)), engine.cancel)?;
            }
            _ => {
                return Err(
                    "X returned an unknown media processing state; no post was created".into(),
                );
            }
        }
    }
    Err("X processing remains pending after 60 bounded polls; no post was created. Resume the same reviewed operation to check again".into())
}

fn publish_curseforge(
    engine: &mut Engine<'_>,
    project_id: u64,
    game_versions: &[u64],
    release_type: ReleaseType,
    display_name: &str,
    prepared: &mut Prepared,
) -> Result<()> {
    let mut metadata = json!({
        "changelog":prepared.preview.text,"changelogType":"text",
        "gameVersions":game_versions,"releaseType":release_type,"isMarkedForManualRelease":false
    });
    if !display_name.is_empty() {
        metadata["displayName"] = json!(display_name);
    }
    let encoded = serde_json::to_vec(&metadata).map_err(|e| e.to_string())?;
    let boundary = boundary(engine, "curseforge-file");
    let mut body = Body::multipart(&boundary);
    body.field(&boundary, "metadata", &encoded, Some("application/json"));
    let file = &prepared.files[0];
    body.file(&boundary, "file", file, 0, file.info.bytes)?;
    body.finish(&boundary);
    let response = engine.request(
        Endpoint::CurseForge,
        HttpMethod::Post,
        &format!("/api/projects/{project_id}/upload-file"),
        "Upload CurseForge project file",
        body,
    )?;
    let value: Value = serde_json::from_slice(&response.body)
        .map_err(|_| "CurseForge upload response is invalid JSON")?;
    let id = json_id(&value, "/id")?;
    engine.complete(PublishState::Uploaded, id, Some("https://authors.curseforge.com/".into()),
        "CurseForge accepted the file for the existing project. Public release still depends on service moderation; no preview gallery was uploaded.")
}

/// Windows uses the OS HTTPS stack, certificate validation and proxy settings.
/// No native C codec/TLS crate, curl executable, browser, or hidden login flow.
#[cfg(windows)]
pub use winhttp::NativeTransport;

#[cfg(not(windows))]
pub struct NativeTransport;
#[cfg(not(windows))]
impl NativeTransport {
    pub fn new() -> Result<Self> {
        Err("Native authenticated publishing uses Windows WinHTTP in this Windows application; use preview on this host".into())
    }
}
#[cfg(not(windows))]
impl Transport for NativeTransport {
    fn execute(
        &mut self,
        _: HttpRequest<'_>,
        _: &AtomicBool,
    ) -> std::result::Result<HttpResponse, TransportError> {
        Err(TransportError {
            kind: TransportErrorKind::Unsupported,
            may_have_been_sent: false,
        })
    }
}

#[cfg(windows)]
mod winhttp {
    use super::*;
    use std::{
        ffi::c_void,
        ptr::{null, null_mut},
    };
    use windows_sys::Win32::Networking::WinHttp::*;

    struct Handle(*mut c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    pub struct NativeTransport {
        session: Handle,
    }
    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn failure(kind: TransportErrorKind, sent: bool) -> TransportError {
        TransportError {
            kind,
            may_have_been_sent: sent,
        }
    }
    fn check(
        cancel: &AtomicBool,
        start: Instant,
        timeout: Duration,
        sent: bool,
    ) -> std::result::Result<(), TransportError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(failure(TransportErrorKind::Canceled, sent));
        }
        if start.elapsed() >= timeout {
            return Err(failure(TransportErrorKind::Timeout, sent));
        }
        Ok(())
    }
    impl NativeTransport {
        pub fn new() -> Result<Self> {
            let agent = wide("External-CAS-Creator/0.1");
            // Synchronous handles are intentional. Each OS call has a bounded
            // timeout; cancellation is checked between 64 KiB I/O operations.
            let session = Handle(unsafe {
                WinHttpOpen(
                    agent.as_ptr(),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    null(),
                    null(),
                    0,
                )
            });
            if session.0.is_null() {
                return Err("Could not initialize Windows HTTPS".into());
            }
            let protocols: u32 =
                WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3;
            if unsafe {
                WinHttpSetOption(
                    session.0,
                    WINHTTP_OPTION_SECURE_PROTOCOLS,
                    (&protocols as *const u32).cast(),
                    4,
                )
            } == 0
            {
                return Err("The Windows HTTPS stack could not enable TLS 1.2/1.3".into());
            }
            if unsafe { WinHttpSetTimeouts(session.0, 5_000, 5_000, 10_000, 10_000) } == 0 {
                return Err("Could not configure bounded Windows HTTPS timeouts".into());
            }
            Ok(Self { session })
        }
    }
    impl Transport for NativeTransport {
        fn execute(
            &mut self,
            request: HttpRequest<'_>,
            cancel: &AtomicBool,
        ) -> std::result::Result<HttpResponse, TransportError> {
            let start = Instant::now();
            check(cancel, start, request.timeout, false)?;
            if !safe_endpoint_path(request.endpoint, &request.path)
                || request.response_limit > MAX_RESPONSE_BYTES
                || request.content_length > u32::MAX as u64
                || request.timeout > Duration::from_secs(MAX_REQUEST_SECONDS)
                || request
                    .content_type
                    .as_ref()
                    .is_some_and(|s| !s.is_ascii() || s.contains(['\r', '\n', '\0']))
            {
                return Err(failure(TransportErrorKind::Unsupported, false));
            }
            let host = wide(request.endpoint.host());
            let connection =
                Handle(unsafe { WinHttpConnect(self.session.0, host.as_ptr(), 443, 0) });
            if connection.0.is_null() {
                return Err(failure(TransportErrorKind::Connection, false));
            }
            let verb = wide(match request.method {
                HttpMethod::Get => "GET",
                HttpMethod::Post => "POST",
            });
            let path = wide(&request.path);
            let handle = Handle(unsafe {
                WinHttpOpenRequest(
                    connection.0,
                    verb.as_ptr(),
                    path.as_ptr(),
                    null(),
                    null(),
                    null(),
                    WINHTTP_FLAG_SECURE,
                )
            });
            if handle.0.is_null() {
                return Err(failure(TransportErrorKind::Connection, false));
            }
            // Never forward a bearer token to a redirect or automatically use
            // Windows credentials/cookies. Service targets are fixed above.
            let disabled: u32 = WINHTTP_DISABLE_REDIRECTS
                | WINHTTP_DISABLE_COOKIES
                | WINHTTP_DISABLE_AUTHENTICATION;
            if unsafe {
                WinHttpSetOption(
                    handle.0,
                    WINHTTP_OPTION_DISABLE_FEATURE,
                    (&disabled as *const u32).cast(),
                    4,
                )
            } == 0
            {
                return Err(failure(TransportErrorKind::Unsupported, false));
            }
            let auth = if request.endpoint == Endpoint::CurseForge {
                "X-Api-Token: "
            } else {
                "Authorization: Bearer "
            };
            let mut headers = format!(
                "Accept: application/json\r\n{auth}{}\r\n",
                request.credential.text()
            );
            if let Some(content_type) = request.content_type.as_ref() {
                headers.push_str(&format!("Content-Type: {content_type}\r\n"));
            }
            let mut headers_wide = wide(&headers);
            // Erase temporary token-bearing UTF-8 storage without relying on
            // an unsafe String mutation; UTF-16 is erased after the OS copies it.
            let mut header_bytes = headers.into_bytes();
            header_bytes.fill(0);
            check(cancel, start, request.timeout, false)?;
            let sent = unsafe {
                WinHttpSendRequest(
                    handle.0,
                    headers_wide.as_ptr(),
                    (headers_wide.len() - 1) as u32,
                    null(),
                    0,
                    request.content_length as u32,
                    0,
                )
            };
            headers_wide.fill(0);
            if sent == 0 {
                return Err(failure(TransportErrorKind::Connection, true));
            }
            let mut remaining = request.content_length;
            let mut buffer = [0u8; 64 * 1024];
            while remaining != 0 {
                check(cancel, start, request.timeout, true)?;
                let take = remaining.min(buffer.len() as u64) as usize;
                let count = request
                    .body
                    .read(&mut buffer[..take])
                    .map_err(|_| failure(TransportErrorKind::Io, true))?;
                if count == 0 {
                    return Err(failure(TransportErrorKind::Io, true));
                }
                let mut offset = 0usize;
                while offset < count {
                    check(cancel, start, request.timeout, true)?;
                    let mut written = 0u32;
                    if unsafe {
                        WinHttpWriteData(
                            handle.0,
                            buffer[offset..count].as_ptr().cast(),
                            (count - offset) as u32,
                            &mut written,
                        )
                    } == 0
                        || written == 0
                        || written as usize > count - offset
                    {
                        return Err(failure(TransportErrorKind::Connection, true));
                    }
                    offset += written as usize;
                }
                remaining -= count as u64;
            }
            check(cancel, start, request.timeout, true)?;
            if unsafe { WinHttpReceiveResponse(handle.0, null_mut()) } == 0 {
                return Err(failure(TransportErrorKind::Connection, true));
            }
            let mut status = 0u32;
            let mut size = 4u32;
            if unsafe {
                WinHttpQueryHeaders(
                    handle.0,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    null(),
                    (&mut status as *mut u32).cast(),
                    &mut size,
                    null_mut(),
                )
            } == 0
                || status > u16::MAX as u32
            {
                return Err(failure(TransportErrorKind::Connection, true));
            }
            let mut response = Vec::new();
            loop {
                check(cancel, start, request.timeout, true)?;
                let mut read = 0u32;
                if unsafe {
                    WinHttpReadData(
                        handle.0,
                        buffer.as_mut_ptr().cast(),
                        buffer.len() as u32,
                        &mut read,
                    )
                } == 0
                {
                    return Err(failure(TransportErrorKind::Connection, true));
                }
                if read == 0 {
                    break;
                }
                if read as usize > buffer.len()
                    || response.len().saturating_add(read as usize) > request.response_limit
                {
                    return Err(failure(TransportErrorKind::ResponseTooLarge, true));
                }
                response.extend_from_slice(&buffer[..read as usize]);
            }
            Ok(HttpResponse {
                status: status as u16,
                body: response,
            })
        }
    }
}
