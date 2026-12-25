//! Deliberate sharing boundary: only explicitly approved media enter a public
//! pack. Preparing a pack or opening its handoff URL does not publish a post.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path},
    sync::atomic::{AtomicBool, Ordering},
};

type Result<T> = std::result::Result<T, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Tumblr,
    X,
    CurseForge,
    LoversLab,
    ModTheSims,
}

impl Platform {
    pub const ALL: [Self; 5] = [
        Self::Tumblr,
        Self::X,
        Self::CurseForge,
        Self::LoversLab,
        Self::ModTheSims,
    ];
    pub fn name(self) -> &'static str {
        match self {
            Self::Tumblr => "Tumblr",
            Self::X => "X",
            Self::CurseForge => "CurseForge",
            Self::LoversLab => "LoversLab",
            Self::ModTheSims => "Mod The Sims",
        }
    }
    pub fn slug(self) -> &'static str {
        match self {
            Self::Tumblr => "tumblr",
            Self::X => "x",
            Self::CurseForge => "curseforge",
            Self::LoversLab => "loverslab",
            Self::ModTheSims => "mod_the_sims",
        }
    }
    pub fn parse(value: &str) -> Result<Self> {
        match value.to_ascii_lowercase().as_str() {
            "tumblr" => Ok(Self::Tumblr),
            "x" | "twitter" => Ok(Self::X),
            "curseforge" => Ok(Self::CurseForge),
            "loverslab" => Ok(Self::LoversLab),
            "mod_the_sims" | "mod-the-sims" | "modthesims" | "mts" => Ok(Self::ModTheSims),
            _ => Err(format!(
                "Unknown sharing platform {value}; choose tumblr, x, curseforge, loverslab or mod_the_sims"
            )),
        }
    }
    pub fn capability(self) -> PlatformCapability {
        let (url, api, source, detail) = match self {
            Self::Tumblr => (
                "https://www.tumblr.com/new/photo",
                "documented_authenticated_posting",
                "https://github.com/tumblr/docs/blob/master/api.md",
                "Native Tumblr NPF media posting is implemented with an explicit token-reference profile, a reviewed pack fingerprint and a separate Publish action. Account authorization must already exist. Live account acceptance remains separate from local protocol tests.",
            ),
            Self::X => (
                "https://x.com/compose/post",
                "documented_authenticated_posting",
                "https://docs.x.com/x-api/media/upload-media",
                "Native X v2 media upload and post creation are implemented with an explicit token-reference profile, expected account identity and a separate Publish action. Account authorization and eligible API access must already exist. Live account acceptance remains separate from local protocol tests.",
            ),
            Self::CurseForge => (
                "https://authors.curseforge.com/",
                "documented_existing_project_file_upload",
                "https://support.curseforge.com/support/solutions/articles/9000197321-curseforge-upload-api",
                "Native authenticated household ZIP upload to an existing CurseForge project is implemented. The household archive requires separate review. This is the Upload API, not the discovery API; project creation, gallery editing and moderation remain in the author portal.",
            ),
            Self::LoversLab => (
                "https://www.loverslab.com/files/",
                "public_upload_api_unverified",
                "https://www.loverslab.com/files/",
                "Use the site's file submission workflow with the prepared media and caption. A supported public upload API has not been verified.",
            ),
            Self::ModTheSims => (
                "https://modthesims.info/upload.php",
                "public_upload_api_unverified",
                "https://modthesims.info/wiki.php?title=MTS2:Creator_Guidelines/Sims_4_Sims",
                "Use the upload wizard and current Sims 4 creator guidelines. Screenshots and the downloadable Sim archive have separate requirements; a supported public upload API has not been verified.",
            ),
        };
        let implemented_mode = match self {
            Self::Tumblr | Self::X | Self::CurseForge => {
                "prepared_files_handoff_and_explicit_authenticated_publish"
            }
            Self::LoversLab | Self::ModTheSims => "prepared_files_and_browser_handoff",
        };
        PlatformCapability { platform: self, display_name: self.name().into(), implemented_mode: implemented_mode.into(), handoff_url: url.into(), api_status: api.into(), details: detail.into(), documentation_url: source.into(), checked_on: "2026-11-28".into(), limits_policy: "Publish preflight enforces supported media combinations; current account/site limits may still reject uploads. Masters are never silently resized or shortened".into() }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlatformCapability {
    pub platform: Platform,
    pub display_name: String,
    pub implemented_mode: String,
    pub handoff_url: String,
    pub api_status: String,
    pub details: String,
    pub documentation_url: String,
    pub checked_on: String,
    pub limits_policy: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareArtifact {
    /// Private lookup path relative to the capture run; omitted from public manifest.
    pub relative_path: String,
    pub expected_sha256: String,
    pub approved: bool,
    pub look_label: String,
    pub alt_text: String,
}

/// These text fields are explicitly authored for publication. Native Sim
/// metadata, project receipts, account IDs and source paths are not accepted.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShareRequest {
    pub platform: Platform,
    pub title: String,
    pub caption: String,
    pub tags: Vec<String>,
    pub credits: Vec<String>,
    pub artifacts: Vec<ShareArtifact>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SharedMedia {
    pub file: String,
    pub sha256: String,
    pub bytes: u64,
    pub look_label: String,
    pub alt_text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShareReceipt {
    pub schema: u32,
    pub status: String,
    pub platform: PlatformCapability,
    pub title: String,
    pub caption: String,
    pub tags: Vec<String>,
    pub credits: Vec<String>,
    pub media: Vec<SharedMedia>,
    pub notices: Vec<String>,
}

fn cancel_check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("Share preparation canceled".into())
    } else {
        Ok(())
    }
}

fn safe_source(root: &Path, relative: &str) -> Result<std::path::PathBuf> {
    // Apply the same rules on Windows and Unix, including drive/ADS/backslash
    // forms that a Unix Path parser would otherwise accept as ordinary names.
    if relative.is_empty() || relative.contains(['\\', ':', '\0']) || relative.starts_with('/') {
        return Err("Share media requires a safe relative capture path".into());
    }
    let mut path = root.to_path_buf();
    for component in Path::new(relative).components() {
        let Component::Normal(name) = component else {
            return Err("Share media path contains traversal".into());
        };
        path.push(name);
        let metadata = fs::symlink_metadata(&path)
            .map_err(|e| format!("Cannot inspect selected share media: {e}"))?;
        if crate::store::is_linked(&metadata) {
            return Err("Share media paths cannot cross symbolic links".into());
        }
    }
    if !path.is_file() {
        return Err("Selected share media is not a regular file".into());
    }
    let canonical = path.canonicalize().map_err(|e| e.to_string())?;
    if !canonical.starts_with(root) {
        return Err("Selected share media escapes the capture directory".into());
    }
    Ok(canonical)
}

fn media_extension(path: &Path) -> Result<String> {
    let extension = path
        .extension()
        .and_then(|p| p.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(
        extension.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "mp4" | "webm"
    ) {
        return Err("Share media must be PNG, JPEG, GIF, WebP, MP4 or WebM; soundtrack masters, source projects, private manifests and CC packages cannot enter a media pack".into());
    }
    Ok(extension)
}

fn signature_matches(extension: &str, bytes: &[u8]) -> bool {
    match extension {
        "png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        "mp4" => bytes.get(4..8) == Some(b"ftyp"),
        "webm" => bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        _ => false,
    }
}

fn copy_verified(
    source: &Path,
    destination: &Path,
    extension: &str,
    expected: &str,
    cancel: &AtomicBool,
) -> Result<(String, u64)> {
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Selected share media has no valid SHA-256 receipt".into());
    }
    let mut input = File::open(source).map_err(|e| e.to_string())?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        cancel_check(cancel)?;
        let count = input.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        if total == 0 && !signature_matches(extension, &buffer[..count]) {
            return Err("Share media content does not match its declared file type".into());
        }
        hasher.update(&buffer[..count]);
        output
            .write_all(&buffer[..count])
            .map_err(|e| e.to_string())?;
        total = total
            .checked_add(count as u64)
            .ok_or("Share media byte count overflow")?;
    }
    if total == 0 {
        return Err("Share media is empty".into());
    }
    let actual = format!("{:x}", hasher.finalize());
    if actual != expected.to_ascii_lowercase() {
        return Err("Share media changed since approval; review it again before exporting".into());
    }
    output.sync_all().map_err(|e| e.to_string())?;
    Ok((actual, total))
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.write_all(bytes).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())
}

pub fn caption_text(request: &ShareRequest) -> String {
    let mut parts = Vec::new();
    if !request.title.trim().is_empty() {
        parts.push(request.title.trim().to_string());
    }
    if !request.caption.trim().is_empty() {
        parts.push(request.caption.trim().to_string());
    }
    if !request.credits.is_empty() {
        parts.push(format!("Credits\n{}", request.credits.join("\n")));
    }
    if !request.tags.is_empty() {
        parts.push(format!("Tags: {}", request.tags.join(", ")));
    }
    parts.join("\n\n") + "\n"
}

pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Whether an artifact is a current public image/GIF/video output. Approval is
/// checked separately, so the UI can also show which pending media needs review.
/// Soundtrack caches, internal receipts and historical copies remain local even
/// if they have accidentally or deliberately been marked approved.
pub fn is_shareable_artifact(artifact: &crate::Artifact) -> bool {
    if artifact.path.starts_with("history/") {
        return false;
    }
    let extension = Path::new(&artifact.path)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match artifact.kind.as_str() {
        "still" | "contact_sheet" | "delivery_still" => {
            matches!(extension.as_str(), "png" | "jpg" | "jpeg" | "webp")
        }
        "standing_gif" | "turntable_gif" | "cinematic_gif" | "delivery_gif" => extension == "gif",
        "standing" | "turntable" | "cinematic" | "complete_film" | "delivery_video" => {
            matches!(extension.as_str(), "mp4" | "webm")
        }
        _ => false,
    }
}

pub(crate) fn verify_media_for_sharing(
    store: &crate::RunStore,
    artifact: &crate::Artifact,
    cancel: &AtomicBool,
) -> Result<()> {
    if artifact.kind.starts_with("delivery_") {
        crate::delivery::verify_current_delivery(store, artifact, cancel)?;
        Ok(())
    } else {
        store.verify_artifact(artifact)
    }
}

/// Export while the caller owns the run's single-writer lock. Approval is read
/// from the current manifest, never granted by a caller-supplied JSON boolean.
pub fn export_from_run(
    store: &crate::RunStore,
    destination: &Path,
    request: &ShareRequest,
    cancel: &AtomicBool,
) -> Result<ShareReceipt> {
    let public_request = checked_request(store, request, cancel)?;
    export_share_pack(store.root(), destination, &public_request, cancel)
}

fn checked_request(
    store: &crate::RunStore,
    request: &ShareRequest,
    cancel: &AtomicBool,
) -> Result<ShareRequest> {
    for item in &request.artifacts {
        cancel_check(cancel)?;
        let artifact = store
            .manifest
            .artifacts
            .get(&item.relative_path)
            .ok_or_else(|| {
                format!(
                    "Selected share media has no run receipt: {}",
                    item.relative_path
                )
            })?;
        if !is_shareable_artifact(artifact) {
            return Err("Only current image/GIF/video outputs may be shared; soundtrack masters, internal receipts and archived captures stay local".into());
        }
        if artifact.review != crate::Review::Approved {
            return Err(format!(
                "{} is not approved in the current run",
                item.relative_path
            ));
        }
        if artifact.sha256 != item.expected_sha256 {
            return Err("Share selection no longer matches the reviewed run receipt".into());
        }
        verify_media_for_sharing(store, artifact, cancel)?;
    }
    let mut public_request = request.clone();
    if let Some(music) = &store.plan.music {
        let credit = music.credit();
        if !credit.is_empty() && !public_request.credits.contains(&credit) {
            public_request.credits.push(credit);
        }
    }
    Ok(public_request)
}

/// Only the explicit household export service calls this after independently
/// verifying its current Approved native ZIP. The marker spans media preparation
/// and archive attachment, including the legitimate archive-only CurseForge case.
pub(crate) fn export_household_media_pack(
    store: &crate::RunStore,
    destination: &Path,
    request: &ShareRequest,
    cancel: &AtomicBool,
) -> Result<ShareReceipt> {
    let public_request = checked_request(store, request, cancel)?;
    export_share_pack_impl(store.root(), destination, &public_request, cancel, true)
}

/// Create a new directory exclusively. An interrupted/error pack retains an
/// INCOMPLETE marker and cannot be mistaken for a completed share receipt.
pub fn export_share_pack(
    capture_root: &Path,
    destination: &Path,
    request: &ShareRequest,
    cancel: &AtomicBool,
) -> Result<ShareReceipt> {
    export_share_pack_impl(capture_root, destination, request, cancel, false)
}

fn export_share_pack_impl(
    capture_root: &Path,
    destination: &Path,
    request: &ShareRequest,
    cancel: &AtomicBool,
    household_attachment: bool,
) -> Result<ShareReceipt> {
    cancel_check(cancel)?;
    if request.artifacts.is_empty()
        && !(household_attachment && request.platform == Platform::CurseForge)
    {
        return Err("Select at least one approved capture to share".into());
    }
    if request.artifacts.iter().any(|item| !item.approved) {
        return Err("Every selected share item must be explicitly approved".into());
    }
    let root = capture_root
        .canonicalize()
        .map_err(|e| format!("Cannot open capture root: {e}"))?;
    if !root.is_dir() {
        return Err("Capture root is not a directory".into());
    }
    let mut unique = BTreeSet::new();
    let mut prepared = Vec::new();
    for item in &request.artifacts {
        if !unique.insert(item.relative_path.to_lowercase()) {
            return Err("Share selection contains duplicate paths".into());
        }
        let source = safe_source(&root, &item.relative_path)?;
        let extension = media_extension(&source)?;
        prepared.push((source, extension));
    }
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent
        .canonicalize()
        .map_err(|e| format!("Share destination parent must exist: {e}"))?;
    let name = destination
        .file_name()
        .ok_or("Share destination needs a new directory name")?;
    let destination = parent.join(name);
    // Avoid unexpectedly making a private game/project tree into a share pack.
    if root == destination {
        return Err("Choose a separate new directory for the share pack".into());
    }
    fs::create_dir(&destination)
        .map_err(|e| format!("Share destination must be a new directory: {e}"))?;
    write_new(
        &destination.join("INCOMPLETE"),
        b"Share preparation has not completed. Do not publish this directory.\n",
    )?;
    if household_attachment {
        write_new(
            &destination.join("DOWNLOAD_INCOMPLETE"),
            b"Household download attachment is incomplete. Do not publish this pack.\n",
        )?;
    }
    fs::create_dir(destination.join("media")).map_err(|e| e.to_string())?;
    let mut media = Vec::new();
    let mut notices = Vec::new();
    for (index, ((source, extension), item)) in prepared.iter().zip(&request.artifacts).enumerate()
    {
        cancel_check(cancel)?;
        let name = format!("media/{:04}.{extension}", index + 1);
        let (sha256, bytes) = copy_verified(
            source,
            &destination.join(&name),
            extension,
            &item.expected_sha256,
            cancel,
        )?;
        media.push(SharedMedia {
            file: name,
            sha256,
            bytes,
            look_label: item.look_label.clone(),
            alt_text: item.alt_text.clone(),
        });
        if request.platform == Platform::ModTheSims
            && matches!(extension.as_str(), "mp4" | "webm" | "webp")
        {
            notices.push(format!("Item {}: the documented MTS image/archive upload types do not list .{extension}; choose a supported image or externally hosted video link in the upload workflow.", index + 1));
        }
    }
    if matches!(
        request.platform,
        Platform::CurseForge | Platform::LoversLab | Platform::ModTheSims
    ) {
        notices.push(if household_attachment {
            "This pack includes the separately reviewed entire-household Tray archive in download/household.zip. All household members are included, including Sims not selected for capture. CC is not included; supply creator dependency links separately.".into()
        } else {
            "This media pack does not contain a downloadable Sim or CC. Attach the separately reviewed Tray archive and creator dependency links in the site's workflow.".into()
        });
    }
    let receipt = ShareReceipt {
        schema: 1,
        status: "prepared_not_published".into(),
        platform: request.platform.capability(),
        title: request.title.clone(),
        caption: request.caption.clone(),
        tags: request.tags.clone(),
        credits: request.credits.clone(),
        media,
        notices,
    };
    let caption = caption_text(request);
    write_new(&destination.join("caption.txt"), caption.as_bytes())?;
    let html = format!(
        "<!doctype html><meta charset=\"utf-8\"><title>{}</title><pre>{}</pre>",
        escape_html(&request.title),
        escape_html(&caption)
    );
    write_new(&destination.join("caption.html"), html.as_bytes())?;
    let instructions = format!(
        "{} share pack — prepared, not published\n\n1. Review media/ and caption.txt.\n2. Open {}\n3. Choose the intended account/project, attach the selected files, paste the caption and review current site limits.\n4. Publish using the site's explicit action.\n\n{}\n\n{}\n",
        request.platform.name(),
        receipt.platform.handoff_url,
        receipt.platform.details,
        receipt.notices.join("\n")
    );
    write_new(&destination.join("SHARE.txt"), instructions.as_bytes())?;
    cancel_check(cancel)?;
    write_new(
        &destination.join("share.json"),
        &serde_json::to_vec_pretty(&receipt).map_err(|e| e.to_string())?,
    )?;
    fs::remove_file(destination.join("INCOMPLETE")).map_err(|e| e.to_string())?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(hash: String) -> ShareRequest {
        ShareRequest {
            platform: Platform::Tumblr,
            title: "<Sim & outfit>".into(),
            caption: "A look\n<script>alert(1)</script>".into(),
            tags: vec!["Sims 4".into()],
            credits: vec!["Music: creator supplied".into()],
            artifacts: vec![ShareArtifact {
                relative_path: "private-name/front.png".into(),
                expected_sha256: hash,
                approved: true,
                look_label: "Everyday 1".into(),
                alt_text: "Front view".into(),
            }],
        }
    }
    fn fixture(root: &Path) -> String {
        fs::create_dir(root.join("private-name")).unwrap();
        let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]));
        image.save(root.join("private-name/front.png")).unwrap();
        format!(
            "{:x}",
            Sha256::digest(fs::read(root.join("private-name/front.png")).unwrap())
        )
    }
    #[test]
    fn approved_pack_is_complete_escaped_and_has_no_private_paths() {
        let dir = tempfile::tempdir().unwrap();
        let hash = fixture(dir.path());
        let output = dir.path().join("public-pack");
        let receipt =
            export_share_pack(dir.path(), &output, &request(hash), &AtomicBool::new(false))
                .unwrap();
        assert_eq!(receipt.status, "prepared_not_published");
        assert!(!output.join("INCOMPLETE").exists());
        let serialized = fs::read_to_string(output.join("share.json")).unwrap();
        assert!(!serialized.contains("private-name"));
        assert!(!serialized.contains(&dir.path().display().to_string()));
        assert_eq!(
            fs::read(output.join("media/0001.png")).unwrap(),
            fs::read(dir.path().join("private-name/front.png")).unwrap()
        );
        let html = fs::read_to_string(output.join("caption.html")).unwrap();
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(
            export_share_pack(
                dir.path(),
                &output,
                &request(receipt.media[0].sha256.clone()),
                &AtomicBool::new(false)
            )
            .is_err()
        );
    }
    #[test]
    fn unapproved_changed_and_traversal_media_never_produce_success_receipts() {
        let dir = tempfile::tempdir().unwrap();
        let hash = fixture(dir.path());
        let mut r = request(hash);
        r.artifacts[0].approved = false;
        assert!(
            export_share_pack(
                dir.path(),
                &dir.path().join("rejected"),
                &r,
                &AtomicBool::new(false)
            )
            .is_err()
        );
        assert!(!dir.path().join("rejected").exists());
        r.artifacts[0].approved = true;
        r.artifacts[0].relative_path = "../front.png".into();
        assert!(
            export_share_pack(
                dir.path(),
                &dir.path().join("escaped"),
                &r,
                &AtomicBool::new(false)
            )
            .is_err()
        );
        r.artifacts[0].relative_path = "private-name/front.png".into();
        r.artifacts[0].expected_sha256 = "0".repeat(64);
        let output = dir.path().join("changed");
        assert!(export_share_pack(dir.path(), &output, &r, &AtomicBool::new(false)).is_err());
        assert!(output.join("INCOMPLETE").exists());
        assert!(!output.join("share.json").exists());
    }
    #[test]
    fn platform_capabilities_distinguish_explicit_publish_from_handoff() {
        for platform in Platform::ALL {
            let capability = platform.capability();
            assert_eq!(
                capability.implemented_mode,
                match platform {
                    Platform::Tumblr | Platform::X | Platform::CurseForge =>
                        "prepared_files_handoff_and_explicit_authenticated_publish",
                    Platform::LoversLab | Platform::ModTheSims =>
                        "prepared_files_and_browser_handoff",
                }
            );
            assert!(capability.handoff_url.starts_with("https://"));
            assert!(!capability.documentation_url.is_empty());
        }
        assert_eq!(Platform::parse("mts").unwrap(), Platform::ModTheSims);
        assert!(Platform::parse("../../project").is_err());
    }

    fn run_store(directory: &Path) -> crate::RunStore {
        use crate::{
            CapturePlan, CaptureSettings, CaptureSource, DraftIdentity, RunStore, SCHEMA_VERSION,
        };
        let plan = CapturePlan {
            schema: SCHEMA_VERSION,
            source: CaptureSource {
                project: directory.join("source"),
                game_root: directory.join("game"),
                roots: Vec::new(),
                diagnostic_packages: Vec::new(),
                draft: DraftIdentity {
                    revision: 0,
                    documents: Vec::new(),
                },
            },
            settings: CaptureSettings::default(),
            music: None,
            inventory: Vec::new(),
            looks: Vec::new(),
        };
        RunStore::create(&directory.join("capture"), plan).unwrap()
    }

    #[test]
    fn approved_soundtrack_and_internal_receipt_still_cannot_enter_share_pack() {
        let directory = tempfile::tempdir().unwrap();
        fixture(directory.path());
        let mut store = run_store(directory.path());
        let mut wave = store.stage("audio/soundtrack.wav").unwrap();
        {
            let mut writer = hound::WavWriter::new(
                wave.file(),
                hound::WavSpec {
                    channels: 2,
                    sample_rate: 48000,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )
            .unwrap();
            for _ in 0..32 {
                writer.write_sample(0.25f32).unwrap();
            }
            writer.finalize().unwrap();
        }
        store
            .commit(wave, None, "music_master", None, Some(16))
            .unwrap();
        // An internal kind must also be rejected if it has a valid public image
        // extension and signature: filtering only extensions is insufficient.
        let mut internal = store.stage("audio/internal.png").unwrap();
        internal
            .file()
            .write_all(&fs::read(directory.path().join("private-name/front.png")).unwrap())
            .unwrap();
        store
            .commit(internal, None, "music_edit_receipt", None, None)
            .unwrap();
        let paths = vec![
            "audio/soundtrack.wav".to_string(),
            "audio/internal.png".to_string(),
        ];
        store
            .review(&paths, crate::Review::Approved, "auditioned locally")
            .unwrap();
        for (index, path) in paths.iter().enumerate() {
            let artifact = &store.manifest.artifacts[path];
            assert_eq!(artifact.review, crate::Review::Approved);
            assert!(!is_shareable_artifact(artifact));
            let selection = ShareRequest {
                artifacts: vec![ShareArtifact {
                    relative_path: path.clone(),
                    expected_sha256: artifact.sha256.clone(),
                    approved: true,
                    look_label: "private soundtrack cache".into(),
                    alt_text: String::new(),
                }],
                ..request(String::new())
            };
            let output = directory.path().join(format!("private-share-{index}"));
            assert!(
                export_from_run(&store, &output, &selection, &AtomicBool::new(false))
                    .unwrap_err()
                    .contains("soundtrack masters")
            );
            assert!(!output.exists());
            store.verify_artifact(artifact).unwrap();
            if index == 0 {
                let direct = directory.path().join("direct-wave-pack");
                assert!(
                    export_share_pack(store.root(), &direct, &selection, &AtomicBool::new(false))
                        .is_err()
                );
                assert!(!direct.exists());
            }
        }
    }

    #[test]
    fn run_export_requires_current_manifest_approval_not_caller_claims() {
        let directory = tempfile::tempdir().unwrap();
        let hash = fixture(directory.path());
        let mut store = run_store(directory.path());
        let mut staged = store.stage("private-name/front.png").unwrap();
        staged
            .file()
            .write_all(&fs::read(directory.path().join("private-name/front.png")).unwrap())
            .unwrap();
        store
            .commit(staged, Some("look".into()), "still", None, Some(1))
            .unwrap();
        let selection = request(hash);
        assert!(selection.artifacts[0].approved);
        let destination = directory.path().join("share");
        assert!(
            export_from_run(&store, &destination, &selection, &AtomicBool::new(false))
                .unwrap_err()
                .contains("not approved")
        );
        assert!(!destination.exists());
        store
            .review(
                &["private-name/front.png".into()],
                crate::Review::Approved,
                "reviewed",
            )
            .unwrap();
        export_from_run(&store, &destination, &selection, &AtomicBool::new(false)).unwrap();
        store
            .review(
                &["private-name/front.png".into()],
                crate::Review::Rejected,
                "changed mind",
            )
            .unwrap();
        assert!(
            export_from_run(
                &store,
                &directory.path().join("revoked"),
                &selection,
                &AtomicBool::new(false)
            )
            .is_err()
        );
    }
}
