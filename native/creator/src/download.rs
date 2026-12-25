//! Explicit, reviewed household downloads. Native Tray documents are copied
//! losslessly from the run's pinned project; game and CC packages never enter
//! this boundary. A prepared archive is not a post or game acceptance evidence.
use crate::{Artifact, DraftIdentity, Result, Review, RunStore, hex_sha256};
use external_cas_tray::{
    DocumentSummary, MAX_FILE_BYTES, MAX_PROJECT_BYTES, ProjectDraft, TrayDocument, TrayKind,
    TrayName, reopen_project,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

pub const HOUSEHOLD_ARCHIVE_PATH: &str = "downloads/entire-household-tray.zip";
pub const HOUSEHOLD_RECEIPT_PATH: &str = "downloads/entire-household-tray.json";
pub const HOUSEHOLD_ARCHIVE_KIND: &str = "household_tray_archive";
pub const HOUSEHOLD_RECEIPT_KIND: &str = "household_tray_receipt";
pub const PUBLIC_ARCHIVE_PATH: &str = "download/household.zip";
pub const PUBLIC_README_PATH: &str = "download/README.txt";
const PUBLIC_RECEIPT: &str = "download.json";
const INCOMPLETE: &str = "DOWNLOAD_INCOMPLETE";
const MAX_DESCRIPTOR_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = MAX_PROJECT_BYTES + 2 * MAX_DESCRIPTOR_BYTES;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveMember {
    pub filename: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Private source receipt. It stays inside the capture run, outside share packs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HouseholdArchiveReceipt {
    pub schema: u32,
    pub archive_path: String,
    pub archive_sha256: String,
    pub archive_bytes: u64,
    pub source_draft: DraftIdentity,
    pub source_project_manifest_sha256: String,
    pub members: Vec<ArchiveMember>,
    pub household_sim_ids: Vec<u64>,
    pub captured_sim_ids: Vec<u64>,
    pub contains_entire_household: bool,
    pub contains_custom_content: bool,
    pub native_game_acceptance: bool,
}

/// Public download attachment; no source project paths, account credentials,
/// capture receipts or private Sim-selection identifiers are serialized here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicDownloadReceipt {
    pub schema: u32,
    pub status: String,
    pub share_sha256: String,
    pub archive_path: String,
    pub archive_sha256: String,
    pub archive_bytes: u64,
    pub household_member_count: usize,
    pub captured_member_count: usize,
    pub members: Vec<ArchiveMember>,
    pub contains_entire_household: bool,
    pub contains_custom_content: bool,
    pub native_game_acceptance: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChecksumManifest {
    schema: u32,
    scope: String,
    household_member_count: usize,
    captured_member_count: usize,
    contains_entire_household: bool,
    contains_custom_content: bool,
    native_game_acceptance: bool,
    members: Vec<ArchiveMember>,
}
impl ChecksumManifest {
    fn new(members: Vec<ArchiveMember>, household: usize, captured: usize) -> Self {
        Self {
            schema: 1,
            scope: "entire_household".into(),
            household_member_count: household,
            captured_member_count: captured,
            contains_entire_household: true,
            contains_custom_content: false,
            native_game_acceptance: false,
            members,
        }
    }
    fn validate(&self) -> Result<()> {
        if self.schema != 1
            || self.scope != "entire_household"
            || !self.contains_entire_household
            || self.contains_custom_content
            || self.native_game_acceptance
            || self.household_member_count == 0
            || self.captured_member_count == 0
            || self.captured_member_count > self.household_member_count
            || self.members.is_empty()
            || self.members.len() > 100_000
        {
            return Err("Invalid entire-household download scope or receipt".into());
        }
        let mut unique = BTreeSet::new();
        let (mut total, mut household, mut metadata) = (0u64, 0usize, 0usize);
        for member in &self.members {
            let name = TrayName::parse(&member.filename).map_err(|e| e.to_string())?;
            if !unique.insert(member.filename.to_ascii_lowercase())
                || member.bytes == 0
                || member.bytes > MAX_FILE_BYTES
                || !valid_hash(&member.sha256)
            {
                return Err("Invalid or duplicate household archive member".into());
            }
            total = total
                .checked_add(member.bytes)
                .ok_or("Tray size overflow")?;
            household += usize::from(name.kind == TrayKind::Household);
            metadata += usize::from(name.kind == TrayKind::Metadata);
        }
        if total > MAX_PROJECT_BYTES || household != 1 || metadata != 1 {
            return Err(
                "A download must contain exactly one complete native household snapshot".into(),
            );
        }
        Ok(())
    }
    fn readme(&self) -> Vec<u8> {
        format!(
            "External CAS — entire household Tray download\n\nThis archive contains ALL {} Sims in the source household. The capture selected {} Sims; unselected household members are included too. It is not a selected-Sim-only export.\n\nThe ZIP contains only native .trayitem, .householdbinary, .hhi and .sgi files, preserving the saved household exactly, including native metadata, outfits, alternate forms and unsupported state. Only the native files present in the verified project are included.\n\nExtract the ZIP's native Tray files into your chosen Sims 4 user profile's Tray folder after reviewing existing files and keeping backups. This README and download.json remain outside the ZIP and are not Tray files. The public download.json records the SHA-256 checksum and size of every native member.\n\nNo custom-content packages, game packages, music or source-project receipts are included. Obtain required CC separately from its creators and follow their terms. Game import and complete appearance have not been qualified by this export.\n",
            self.household_member_count, self.captured_member_count
        ).into_bytes()
    }
}

struct Snapshot {
    documents: Vec<TrayDocument>,
    draft: DraftIdentity,
    manifest_sha256: String,
    household: Vec<u64>,
    captured: Vec<u64>,
    checksums: ChecksumManifest,
}

fn canceled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err("Household download preparation canceled".into())
    } else {
        Ok(())
    }
}
fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn json_bytes(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_DESCRIPTOR_BYTES {
        return Err("Household download receipt exceeds its bounded size".into());
    }
    Ok(bytes)
}
fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>> {
    crate::store::reject_symlink_components(path)?;
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err("Download input is not a bounded regular file".into());
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    (&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 != metadata.len() {
        return Err("Download input changed while reading".into());
    }
    Ok(bytes)
}
fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&read_bounded(path, MAX_DESCRIPTOR_BYTES)?).map_err(|e| e.to_string())
}

fn source_snapshot(store: &RunStore, cancel: &AtomicBool) -> Result<Snapshot> {
    canceled(cancel)?;
    let project = reopen_project(&store.source_project()?).map_err(|e| e.to_string())?;
    let draft = ProjectDraft::from_project(&project).map_err(|e| e.to_string())?;
    // Downloading a pinned household does not depend on a soundtrack remaining
    // installed, or on game/CC packages that are not redistributed here.
    let mut image_plan = store.plan.clone();
    image_plan.music = None;
    image_plan.verify_draft(&draft)?;
    let mut household = draft
        .appearance()
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|sim| sim.sim_id)
        .collect::<Vec<_>>();
    household.sort_unstable();
    let mut captured = store
        .plan
        .inventory
        .iter()
        .map(|sim| sim.sim_id)
        .collect::<Vec<_>>();
    captured.sort_unstable();
    let native = project.directory.join("native");
    crate::store::reject_symlink_components(&native)?;
    let expected = project
        .documents
        .iter()
        .map(|doc| doc.filename.as_str())
        .collect::<BTreeSet<_>>();
    let mut actual = BTreeSet::new();
    for entry in fs::read_dir(&native).map_err(|e| e.to_string())? {
        canceled(cancel)?;
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "Native Tray filename is not UTF-8")?;
        let metadata = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
        if !metadata.is_file()
            || crate::store::is_linked(&metadata)
            || !expected.contains(name.as_str())
        {
            return Err("Project native directory contains an unlisted file, folder or link; review it before creating a download".into());
        }
        actual.insert(name);
    }
    if actual.len() != expected.len() {
        return Err("Native household file inventory changed".into());
    }
    let identity = DraftIdentity::read(&draft);
    drop(draft);
    let mut members = project
        .documents
        .iter()
        .map(|doc| ArchiveMember {
            filename: doc.filename.clone(),
            bytes: doc.bytes().len() as u64,
            sha256: doc.sha256.clone(),
        })
        .collect::<Vec<_>>();
    members.sort_by(|a, b| a.filename.cmp(&b.filename));
    let checksums = ChecksumManifest::new(members, household.len(), captured.len());
    checksums.validate()?;
    canceled(cancel)?;
    Ok(Snapshot {
        manifest_sha256: project.manifest_sha256().into(),
        documents: project.documents,
        draft: identity,
        household,
        captured,
        checksums,
    })
}

fn revalidate_source(store: &RunStore, expected: &Snapshot, cancel: &AtomicBool) -> Result<()> {
    let fresh = source_snapshot(store, cancel)?;
    if fresh.draft != expected.draft
        || fresh.manifest_sha256 != expected.manifest_sha256
        || fresh.checksums != expected.checksums
        || fresh.household != expected.household
        || fresh.captured != expected.captured
    {
        return Err("Household source changed during archive preparation".into());
    }
    Ok(())
}

fn private_receipt(snapshot: &Snapshot, archive: &Artifact) -> HouseholdArchiveReceipt {
    HouseholdArchiveReceipt {
        schema: 1,
        archive_path: HOUSEHOLD_ARCHIVE_PATH.into(),
        archive_sha256: archive.sha256.clone(),
        archive_bytes: archive.bytes,
        source_draft: snapshot.draft.clone(),
        source_project_manifest_sha256: snapshot.manifest_sha256.clone(),
        members: snapshot.checksums.members.clone(),
        household_sim_ids: snapshot.household.clone(),
        captured_sim_ids: snapshot.captured.clone(),
        contains_entire_household: true,
        contains_custom_content: false,
        native_game_acceptance: false,
    }
}

fn write_zip(file: &mut File, snapshot: &Snapshot, cancel: &AtomicBool) -> Result<()> {
    let mut writer = ZipWriter::new(file);
    // Fixed timestamps/permissions and sorted names give repeatable archives.
    // This crate is built with only its pure-Rust zlib-rs DEFLATE backend.
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(6))
        .last_modified_time(zip::DateTime::default())
        .unix_permissions(0o644);
    let docs = snapshot
        .documents
        .iter()
        .map(|doc| (doc.filename.as_str(), doc))
        .collect::<BTreeMap<_, _>>();
    for (name, doc) in docs {
        canceled(cancel)?;
        writer
            .start_file(name, options)
            .map_err(|e| e.to_string())?;
        for chunk in doc.bytes().chunks(64 * 1024) {
            canceled(cancel)?;
            writer.write_all(chunk).map_err(|e| e.to_string())?;
        }
    }
    writer
        .finish()
        .map_err(|e| e.to_string())?
        .sync_all()
        .map_err(|e| e.to_string())
}

fn inspect_zip(path: &Path, expected: &ChecksumManifest, cancel: &AtomicBool) -> Result<()> {
    canceled(cancel)?;
    expected.validate()?;
    crate::store::reject_symlink_components(path)?;
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if size < 22 || size > MAX_ARCHIVE_BYTES {
        return Err("Household ZIP exceeds its bounded size".into());
    }
    // Our fixed, comment-free writer always ends with an EOCD. Reject hidden
    // trailing bytes before the ZIP parser can accept them as an ignored suffix.
    let mut end = [0u8; 22];
    file.seek(SeekFrom::End(-22)).map_err(|e| e.to_string())?;
    file.read_exact(&mut end).map_err(|e| e.to_string())?;
    if &end[..4] != b"PK\x05\x06" || end[4..8] != [0; 4] || end[20..] != [0; 2] {
        return Err("Household ZIP contains an unsupported footer or trailing data".into());
    }
    let declared = u16::from_le_bytes([end[10], end[11]]);
    if declared != u16::MAX && usize::from(declared) != expected.members.len() {
        return Err("Household ZIP member count differs from its receipt".into());
    }
    file.rewind().map_err(|e| e.to_string())?;
    let mut archive = ZipArchive::new(file).map_err(|e| format!("Invalid household ZIP: {e}"))?;
    if archive.len() != expected.members.len()
        || archive.offset() != 0
        || !archive.comment().is_empty()
        || archive.has_duplicate_names()
    {
        return Err("Household ZIP has unexpected members or container data".into());
    }
    archive
        .validate_header_consistency()
        .map_err(|e| format!("Household ZIP headers disagree: {e}"))?;
    let members = expected
        .members
        .iter()
        .map(|m| (m.filename.as_str(), m))
        .collect::<BTreeMap<_, _>>();
    let mut seen = BTreeSet::new();
    for index in 0..archive.len() {
        canceled(cancel)?;
        let mut entry = archive.by_index(index).map_err(|e| e.to_string())?;
        let name = std::str::from_utf8(entry.name_raw())
            .map_err(|_| "ZIP member name is not UTF-8")?
            .to_owned();
        if !seen.insert(name.to_ascii_lowercase())
            || !entry.is_file()
            || entry.is_symlink()
            || entry.encrypted()
            || entry.compression() != CompressionMethod::Deflated
            || !entry.comment_raw().is_empty()
            || entry.extra_data().is_some_and(|data| !data.is_empty())
        {
            return Err("Household ZIP contains a duplicate, linked or unsupported member".into());
        }
        let (length, digest) = if let Some(member) = members.get(name.as_str()) {
            TrayName::parse(&name).map_err(|e| e.to_string())?;
            (member.bytes, member.sha256.clone())
        } else {
            return Err("Household ZIP contains an unexpected file or unsafe path".into());
        };
        if entry.size() != length {
            return Err("ZIP member size differs from its receipt".into());
        }
        let mut bytes = Vec::with_capacity(length as usize);
        let mut buffer = [0u8; 64 * 1024];
        loop {
            canceled(cancel)?;
            let count = entry.read(&mut buffer).map_err(|e| e.to_string())?;
            if count == 0 {
                break;
            }
            if bytes.len() as u64 + count as u64 > length {
                return Err("ZIP member expands beyond its receipt".into());
            }
            bytes.extend_from_slice(&buffer[..count]);
        }
        if bytes.len() as u64 != length || hex_sha256(&bytes) != digest {
            return Err("ZIP member content differs from its receipt".into());
        }
        // Independent native readback preserves unknown wire fields and
        // checks actual household membership, not metadata-side Sim IDs.
        let document = TrayDocument::from_bytes(&name, bytes).map_err(|e| e.to_string())?;
        if let DocumentSummary::Household(household) = document.summary
            && household.sims.len() != expected.household_member_count
        {
            return Err("Download household member count differs from native Tray data".into());
        }
    }
    Ok(())
}

fn managed_artifact<'a>(store: &'a RunStore, path: &str, kind: &str) -> Result<&'a Artifact> {
    let artifact = store
        .manifest
        .artifacts
        .get(path)
        .ok_or("Household download has no committed receipt")?;
    if artifact.path != path
        || artifact.kind != kind
        || artifact.look_id.is_some()
        || artifact.dimensions.is_some()
        || artifact.frames.is_some()
    {
        return Err("Household download artifact identity differs".into());
    }
    store.verify_artifact(artifact)?;
    Ok(artifact)
}

/// Explicit opt-in operation. Produces a Pending archive for the whole household,
/// never a selected-Sim subset. Existing unreceipted destinations are not replaced.
pub fn prepare_household_archive(
    store: &mut RunStore,
    cancel: &AtomicBool,
) -> Result<HouseholdArchiveReceipt> {
    canceled(cancel)?;
    if store
        .manifest
        .artifacts
        .contains_key(HOUSEHOLD_RECEIPT_PATH)
    {
        return verify_household_archive(store, cancel);
    }
    let snapshot = source_snapshot(store, cancel)?;
    let was_complete = store.manifest.complete;
    let archive = if store
        .manifest
        .artifacts
        .contains_key(HOUSEHOLD_ARCHIVE_PATH)
    {
        let artifact =
            managed_artifact(store, HOUSEHOLD_ARCHIVE_PATH, HOUSEHOLD_ARCHIVE_KIND)?.clone();
        inspect_zip(
            &store.path(HOUSEHOLD_ARCHIVE_PATH)?,
            &snapshot.checksums,
            cancel,
        )?;
        artifact
    } else {
        let mut stage = store.stage(HOUSEHOLD_ARCHIVE_PATH)?;
        write_zip(stage.file(), &snapshot, cancel)?;
        inspect_zip(stage.path(), &snapshot.checksums, cancel)?;
        revalidate_source(store, &snapshot, cancel)?;
        canceled(cancel)?;
        store.commit(stage, None, HOUSEHOLD_ARCHIVE_KIND, None, None)?
    };
    // Recover a crash after the durable ZIP commit by validating its contents
    // against the same immutable source before adding the missing receipt.
    let receipt = private_receipt(&snapshot, &archive);
    let mut stage = store.stage(HOUSEHOLD_RECEIPT_PATH)?;
    stage
        .file()
        .write_all(&json_bytes(&receipt)?)
        .map_err(|e| e.to_string())?;
    revalidate_source(store, &snapshot, cancel)?;
    store.verify_artifact(&archive)?;
    canceled(cancel)?;
    store.commit(stage, None, HOUSEHOLD_RECEIPT_KIND, None, None)?;
    if was_complete {
        store.manifest.complete = true;
        store.save()?;
    }
    Ok(receipt)
}

pub fn verify_household_archive(
    store: &RunStore,
    cancel: &AtomicBool,
) -> Result<HouseholdArchiveReceipt> {
    let snapshot = source_snapshot(store, cancel)?;
    let archive = managed_artifact(store, HOUSEHOLD_ARCHIVE_PATH, HOUSEHOLD_ARCHIVE_KIND)?;
    let receipt_artifact = managed_artifact(store, HOUSEHOLD_RECEIPT_PATH, HOUSEHOLD_RECEIPT_KIND)?;
    let receipt: HouseholdArchiveReceipt = read_json(&store.path(HOUSEHOLD_RECEIPT_PATH)?)?;
    if receipt != private_receipt(&snapshot, archive) {
        return Err(
            "Household download source or private receipt changed; prepare a new capture run"
                .into(),
        );
    }
    inspect_zip(
        &store.path(HOUSEHOLD_ARCHIVE_PATH)?,
        &snapshot.checksums,
        cancel,
    )?;
    store.verify_artifact(archive)?;
    store.verify_artifact(receipt_artifact)?;
    revalidate_source(store, &snapshot, cancel)?;
    Ok(receipt)
}

fn checked_file(root: &Path, relative: &str) -> Result<PathBuf> {
    let path = crate::store::safe_join(root, relative)?;
    let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if !metadata.is_file() || crate::store::is_linked(&metadata) {
        return Err("Download pack member is not a regular file".into());
    }
    Ok(path)
}
fn verify_file(path: &Path, size: u64, digest: &str, cancel: &AtomicBool) -> Result<()> {
    if size == 0 || !valid_hash(digest) {
        return Err("Invalid public file receipt".into());
    }
    crate::store::reject_symlink_components(path)?;
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() != size {
        return Err("Public file size changed".into());
    }
    let mut total = 0u64;
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        canceled(cancel)?;
        let count = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .ok_or("Public file size overflow")?;
        if total > size {
            return Err("Public file grew while verifying".into());
        }
        hash.update(&buffer[..count]);
    }
    if total != size || format!("{:x}", hash.finalize()) != digest {
        return Err("Public file changed after preparation".into());
    }
    Ok(())
}

fn verify_media_pack(
    pack: &Path,
    cancel: &AtomicBool,
    attaching: bool,
) -> Result<(PathBuf, crate::share::ShareReceipt, String)> {
    canceled(cancel)?;
    crate::store::reject_symlink_components(pack)?;
    let root = pack.canonicalize().map_err(|e| e.to_string())?;
    if !root.is_dir()
        || root.join("INCOMPLETE").exists()
        || (!attaching && root.join(INCOMPLETE).exists())
    {
        return Err("Choose a completed Creator Studio share pack".into());
    }
    let bytes = read_bounded(&checked_file(&root, "share.json")?, MAX_DESCRIPTOR_BYTES)?;
    let receipt: crate::share::ShareReceipt =
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if receipt.schema != 1
        || receipt.status != "prepared_not_published"
        || (receipt.media.is_empty()
            && receipt.platform.platform != crate::share::Platform::CurseForge)
        || serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|e| e.to_string())?
            != serde_json::to_value(&receipt).map_err(|e| e.to_string())?
    {
        return Err("Destination is not a supported generated media share pack".into());
    }
    let mut media_names = BTreeSet::new();
    for (index, media) in receipt.media.iter().enumerate() {
        let extension = Path::new(&media.file)
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or("");
        if !matches!(
            extension,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "mp4" | "webm"
        ) || media.file != format!("media/{:04}.{extension}", index + 1)
        {
            return Err("Share pack contains an unsafe or unexpected media filename".into());
        }
        verify_file(
            &checked_file(&root, &media.file)?,
            media.bytes,
            &media.sha256,
            cancel,
        )?;
        media_names.insert(Path::new(&media.file).file_name().unwrap().to_os_string());
    }
    let media_dir = crate::store::safe_join(&root, "media")?;
    for entry in fs::read_dir(media_dir).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if !media_names.remove(&entry.file_name()) {
            return Err("Share media directory contains an unlisted file".into());
        }
    }
    if !media_names.is_empty() {
        return Err("Share media inventory changed".into());
    }
    for name in ["caption.txt", "caption.html", "SHARE.txt"] {
        checked_file(&root, name)?;
    }
    for entry in fs::read_dir(&root).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        if !matches!(
            name.to_str(),
            Some(
                "share.json"
                    | "caption.txt"
                    | "caption.html"
                    | "SHARE.txt"
                    | "media"
                    | "download"
                    | "download.json"
            )
        ) && !(attaching && name == INCOMPLETE)
        {
            return Err("Share pack contains an unrelated file or incomplete attachment".into());
        }
        crate::store::reject_symlink_components(&entry.path())?;
    }
    Ok((root, receipt, hex_sha256(&bytes)))
}

fn public_checksums(receipt: &PublicDownloadReceipt) -> Result<ChecksumManifest> {
    if receipt.schema != 1
        || receipt.status != "prepared_not_published"
        || receipt.archive_path != PUBLIC_ARCHIVE_PATH
        || !valid_hash(&receipt.archive_sha256)
        || !valid_hash(&receipt.share_sha256)
        || receipt.archive_bytes == 0
        || receipt.archive_bytes > MAX_ARCHIVE_BYTES
        || !receipt.contains_entire_household
        || receipt.contains_custom_content
        || receipt.native_game_acceptance
    {
        return Err("Invalid public household download receipt".into());
    }
    let checksums = ChecksumManifest::new(
        receipt.members.clone(),
        receipt.household_member_count,
        receipt.captured_member_count,
    );
    checksums.validate()?;
    Ok(checksums)
}

/// Independently inspect the explicit download attachment, including the
/// enclosing media pack. This does not confer approval or contact any site.
pub fn verify_download_attachment(
    pack: &Path,
    cancel: &AtomicBool,
) -> Result<PublicDownloadReceipt> {
    verify_attachment(pack, cancel, false)
}

fn verify_attachment(
    pack: &Path,
    cancel: &AtomicBool,
    attaching: bool,
) -> Result<PublicDownloadReceipt> {
    let (root, _, share_sha256) = verify_media_pack(pack, cancel, attaching)?;
    let receipt: PublicDownloadReceipt = read_json(&checked_file(&root, PUBLIC_RECEIPT)?)?;
    let checksums = public_checksums(&receipt)?;
    if receipt.share_sha256 != share_sha256 {
        return Err("Download attachment belongs to a different share receipt".into());
    }
    let directory = crate::store::safe_join(&root, "download")?;
    let files = fs::read_dir(directory)
        .map_err(|e| e.to_string())?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    let actual: BTreeSet<_> = files.iter().map(|f| f.file_name()).collect();
    let expected: BTreeSet<_> = ["household.zip", "README.txt"]
        .into_iter()
        .map(std::ffi::OsString::from)
        .collect();
    if files.len() != 2 || actual != expected {
        return Err("Download attachment contains unlisted files".into());
    }
    // The receipt fixes scope, counts and each checksum, and therefore fixes
    // the exact deterministic instructions. No unverified sidecar is shared.
    if read_bounded(
        &checked_file(&root, PUBLIC_README_PATH)?,
        MAX_DESCRIPTOR_BYTES,
    )? != checksums.readme()
    {
        return Err("Download README differs from its public receipt".into());
    }
    let archive = checked_file(&root, PUBLIC_ARCHIVE_PATH)?;
    verify_file(
        &archive,
        receipt.archive_bytes,
        &receipt.archive_sha256,
        cancel,
    )?;
    inspect_zip(&archive, &checksums, cancel)?;
    verify_file(
        &archive,
        receipt.archive_bytes,
        &receipt.archive_sha256,
        cancel,
    )?;
    Ok(receipt)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::store::reject_symlink_components(path)?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    output.write_all(bytes).map_err(|e| e.to_string())?;
    output.sync_all().map_err(|e| e.to_string())
}

/// Explicitly attach an Approved, current entire-household ZIP to a completed
/// generated media pack. An interrupted attachment retains DOWNLOAD_INCOMPLETE;
/// use a new pack rather than overwriting partial or unrelated files.
pub fn attach_reviewed_household_archive(
    store: &RunStore,
    pack: &Path,
    cancel: &AtomicBool,
) -> Result<PublicDownloadReceipt> {
    attach_household_archive(store, pack, cancel, false)
}

/// Prepare media and the separately reviewed household as one complete share
/// operation. Only CurseForge may have no media: its file API uploads the native
/// household ZIP, while gallery images remain a distinct author-portal action.
pub fn export_household_share_pack(
    store: &RunStore,
    destination: &Path,
    request: &crate::share::ShareRequest,
    cancel: &AtomicBool,
) -> Result<(crate::share::ShareReceipt, PublicDownloadReceipt)> {
    canceled(cancel)?;
    verify_household_archive(store, cancel)?;
    let archive = managed_artifact(store, HOUSEHOLD_ARCHIVE_PATH, HOUSEHOLD_ARCHIVE_KIND)?;
    if archive.review != Review::Approved {
        return Err("Review and approve the entire-household archive before sharing it".into());
    }
    if request.artifacts.is_empty() && request.platform != crate::share::Platform::CurseForge {
        return Err(
            "Select approved media for this service; only CurseForge supports an archive-only pack"
                .into(),
        );
    }
    let media = crate::share::export_household_media_pack(store, destination, request, cancel)?;
    let download = attach_household_archive(store, destination, cancel, true)?;
    Ok((media, download))
}

fn attach_household_archive(
    store: &RunStore,
    pack: &Path,
    cancel: &AtomicBool,
    continuing: bool,
) -> Result<PublicDownloadReceipt> {
    let private = verify_household_archive(store, cancel)?;
    let archive = managed_artifact(store, HOUSEHOLD_ARCHIVE_PATH, HOUSEHOLD_ARCHIVE_KIND)?;
    if archive.review != Review::Approved {
        return Err("Review and approve the entire-household archive before sharing it".into());
    }
    let (root, media, share_sha256) = verify_media_pack(pack, cancel, continuing)?;
    for item in &media.media {
        let artifact = store
            .manifest
            .artifacts
            .values()
            .find(|a| {
                a.sha256 == item.sha256
                    && a.bytes == item.bytes
                    && a.review == Review::Approved
                    && crate::share::is_shareable_artifact(a)
            })
            .ok_or("Share pack media is no longer Approved in this capture run")?;
        crate::share::verify_media_for_sharing(store, artifact, cancel)?;
    }
    let public = PublicDownloadReceipt {
        schema: 1,
        status: "prepared_not_published".into(),
        share_sha256,
        archive_path: PUBLIC_ARCHIVE_PATH.into(),
        archive_sha256: private.archive_sha256.clone(),
        archive_bytes: private.archive_bytes,
        household_member_count: private.household_sim_ids.len(),
        captured_member_count: private.captured_sim_ids.len(),
        members: private.members.clone(),
        contains_entire_household: true,
        contains_custom_content: false,
        native_game_acceptance: false,
    };
    let public_json = crate::store::safe_join(&root, PUBLIC_RECEIPT)?;
    let directory = crate::store::safe_join(&root, "download")?;
    if public_json.exists() || directory.exists() {
        if verify_download_attachment(&root, cancel)? == public {
            return Ok(public);
        }
        return Err(
            "Share pack already has a different download attachment; choose a new pack".into(),
        );
    }
    canceled(cancel)?;
    let marker = b"Household download attachment is incomplete. Do not publish this pack.\n";
    if continuing {
        if read_bounded(&root.join(INCOMPLETE), 4096)? != marker {
            return Err("Household attachment intent marker changed".into());
        }
    } else {
        write_new(&root.join(INCOMPLETE), marker)?;
    }
    fs::create_dir(&directory).map_err(|e| e.to_string())?;
    let output_path = crate::store::safe_join(&root, PUBLIC_ARCHIVE_PATH)?;
    let mut input = File::open(store.path(HOUSEHOLD_ARCHIVE_PATH)?).map_err(|e| e.to_string())?;
    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&output_path)
        .map_err(|e| e.to_string())?;
    let mut remaining = public.archive_bytes;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        canceled(cancel)?;
        let count = input.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        remaining = remaining
            .checked_sub(count as u64)
            .ok_or("Household ZIP changed while copying")?;
        output
            .write_all(&buffer[..count])
            .map_err(|e| e.to_string())?;
    }
    if remaining != 0 {
        return Err("Household ZIP changed while copying".into());
    }
    output.sync_all().map_err(|e| e.to_string())?;
    drop(output);
    verify_file(
        &output_path,
        public.archive_bytes,
        &public.archive_sha256,
        cancel,
    )?;
    inspect_zip(&output_path, &public_checksums(&public)?, cancel)?;
    store.verify_artifact(archive)?;
    if private_receipt(&source_snapshot(store, cancel)?, archive) != private {
        return Err("Household source changed during download attachment".into());
    }
    if hex_sha256(&read_bounded(
        &root.join("share.json"),
        MAX_DESCRIPTOR_BYTES,
    )?) != public.share_sha256
    {
        return Err("Share receipt changed during household attachment".into());
    }
    write_new(
        &crate::store::safe_join(&root, PUBLIC_README_PATH)?,
        &public_checksums(&public)?.readme(),
    )?;
    write_new(&public_json, &json_bytes(&public)?)?;
    let readback: PublicDownloadReceipt = read_json(&public_json)?;
    if readback != public {
        return Err("Download attachment receipt readback differs".into());
    }
    if verify_attachment(&root, cancel, true)? != public {
        return Err("Download attachment final verification differs".into());
    }
    canceled(cancel)?;
    fs::remove_file(root.join(INCOMPLETE)).map_err(|e| e.to_string())?;
    Ok(public)
}
