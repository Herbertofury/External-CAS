//! Publish only the verified native files of a saved project into a new folder.

use super::*;
use std::sync::atomic::AtomicU64;

static NEXT_EXPORT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeExportReceipt {
    pub file_count: usize,
    pub bytes_copied: u64,
    pub verified: bool,
}

fn exact_native_inventory(project: &TrayProject) -> Result<()> {
    let native = project.directory.join("native");
    plain_path(&native)?;
    let expected = project
        .manifest
        .files
        .iter()
        .map(|f| f.filename.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    let mut observed = BTreeSet::new();
    for entry in fs::read_dir(native)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid("Non-UTF-8 file in native snapshot"))?;
        if !entry.file_type()?.is_file() || !observed.insert(name.to_ascii_lowercase()) {
            return Err(invalid("Native snapshot has a non-file or duplicate entry"));
        }
    }
    if observed != expected {
        return Err(invalid(
            "Native snapshot file set differs from its manifest",
        ));
    }
    Ok(())
}

fn verified_saved_project(project: &TrayProject) -> Result<TrayProject> {
    let reopened = reopen_project(&project.directory)?;
    if reopened.manifest_sha256() != project.manifest_sha256()
        || reopened.directory != project.directory
        || serde_json::to_vec(&reopened.manifest).map_err(|e| invalid(e.to_string()))?
            != serde_json::to_vec(&project.manifest).map_err(|e| invalid(e.to_string()))?
        || reopened.documents.len() != project.documents.len()
        || reopened
            .documents
            .iter()
            .zip(&project.documents)
            .any(|(a, b)| {
                a.filename != b.filename || a.sha256 != b.sha256 || a.bytes() != b.bytes()
            })
    {
        return Err(TrayError::Conflict(
            "Saved project session or manifest changed; reopen before export".into(),
        ));
    }
    exact_native_inventory(&reopened)?;
    if !reopened.check_source_conflicts().is_empty() {
        return Err(TrayError::Conflict(
            "Original Tray source is missing or changed; export requires conflict review".into(),
        ));
    }
    Ok(reopened)
}

fn export_destination(project: &TrayProject, destination: &Path) -> Result<PathBuf> {
    let destination = external_destination(destination)?;
    let sibling_root = project.directory.parent().unwrap_or(&project.directory);
    let protected_suffix = destination
        .strip_prefix(sibling_root)
        .unwrap_or(&destination);
    if destination.components().any(|component| {
        matches!(component, Component::Normal(name) if name.to_string_lossy().eq_ignore_ascii_case("the sims 4"))
    }) || protected_suffix.components().any(|component| {
        matches!(component, Component::Normal(name) if ["mods", "tray", "saves", "game profile", "game-profile"]
            .iter().any(|protected| name.to_string_lossy().eq_ignore_ascii_case(protected)))
    }) {
        return Err(invalid("Native export must be outside game profiles, Mods, Tray and Saves"));
    }
    if destination.starts_with(&project.directory) || project.directory.starts_with(&destination) {
        return Err(invalid("Native export must be outside its source project"));
    }
    for file in &project.manifest.files {
        let source = fs::canonicalize(&file.original_path)?;
        if destination.starts_with(source.parent().unwrap_or(&source))
            || source.starts_with(&destination)
        {
            return Err(invalid(
                "Native export must be outside the original source library",
            ));
        }
        if source.file_name() != Some(file.filename.as_ref()) {
            return Err(invalid(
                "Original source filename differs from its manifest identity",
            ));
        }
    }
    if fs::symlink_metadata(&destination).is_ok() {
        return Err(TrayError::Conflict(
            "Native export destination already exists".into(),
        ));
    }
    Ok(destination)
}

fn inspect_export(directory: &Path, source: &TrayProject) -> Result<u64> {
    let expected = source
        .documents
        .iter()
        .map(|doc| doc.filename.to_ascii_lowercase())
        .collect::<BTreeSet<_>>();
    let mut observed = BTreeSet::new();
    let mut total = 0;
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid("Non-UTF-8 export entry"))?;
        if !entry.file_type()?.is_file() || !observed.insert(name.to_ascii_lowercase()) {
            return Err(invalid("Export contains a non-file or duplicate entry"));
        }
        let doc = read_document(&entry.path())?;
        let baseline = source
            .documents
            .iter()
            .find(|d| d.filename == doc.filename)
            .ok_or_else(|| invalid("Export contains an unlisted native file"))?;
        if doc.sha256 != baseline.sha256 || doc.bytes() != baseline.bytes() {
            return Err(TrayError::Conflict(
                "Exported native bytes differ from saved project".into(),
            ));
        }
        total += doc.bytes().len() as u64;
    }
    if observed != expected {
        return Err(invalid("Exported native file set is incomplete"));
    }
    let library = scan_library(directory)?;
    if !library.issues.is_empty()
        || library.groups.len() != 1
        || !library.groups[0].missing.is_empty()
        || library.groups[0].paths().len() != source.documents.len()
        || library.groups[0].metadata_path.file_name()
            != Some(source.manifest.metadata_filename.as_ref())
    {
        return Err(invalid(
            "Exported native files do not form one complete Tray group",
        ));
    }
    Ok(total)
}

fn progress_or_cancel(
    progress: &mut impl FnMut(SnapshotProgress) -> bool,
    stage: SnapshotStage,
    done: usize,
    count: usize,
    copied: u64,
    total: Option<u64>,
) -> Result<()> {
    if progress(SnapshotProgress {
        stage,
        files_completed: done,
        total_files: count,
        bytes_copied: copied,
        total_bytes: total,
    }) {
        Ok(())
    } else {
        Err(TrayError::Cancelled)
    }
}

/// Export a saved native Tray group without replacing any existing path.
/// The original sources must still match their pinned hashes.
pub fn export_native(project: &TrayProject, destination: &Path) -> Result<NativeExportReceipt> {
    export_native_with_progress(project, destination, |_| true)
}

/// A false callback cancels before atomic publication. Call off the UI thread.
pub fn export_native_with_progress(
    project: &TrayProject,
    destination: &Path,
    mut progress: impl FnMut(SnapshotProgress) -> bool,
) -> Result<NativeExportReceipt> {
    let count = project.documents.len();
    progress_or_cancel(
        &mut progress,
        SnapshotStage::ReadingOriginal,
        0,
        count,
        0,
        None,
    )?;
    let saved = verified_saved_project(project)?;
    let destination = export_destination(&saved, destination)?;
    let total = saved.documents.iter().map(|d| d.bytes().len() as u64).sum();
    if total > MAX_PROJECT_BYTES {
        return Err(invalid("Native export exceeds project byte limit"));
    }
    progress_or_cancel(
        &mut progress,
        SnapshotStage::SnapshotPrepared,
        0,
        count,
        0,
        Some(total),
    )?;
    let parent = destination
        .parent()
        .ok_or_else(|| invalid("Export destination has no parent"))?;
    let name = destination
        .file_name()
        .ok_or_else(|| invalid("Export destination has no name"))?;
    let stage = loop {
        let candidate = parent.join(format!(
            ".{}.external-cas-export-{}-{}",
            name.to_string_lossy(),
            std::process::id(),
            NEXT_EXPORT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let mut written = Vec::new();
    let result = (|| -> Result<NativeExportReceipt> {
        let mut copied = 0;
        for (index, doc) in saved.documents.iter().enumerate() {
            written.push(doc.filename.clone());
            write_new(&stage.join(&doc.filename), doc.bytes())?;
            copied += doc.bytes().len() as u64;
            progress_or_cancel(
                &mut progress,
                SnapshotStage::CopyWritten,
                index + 1,
                count,
                copied,
                Some(total),
            )?;
        }
        if inspect_export(&stage, &saved)? != total {
            return Err(TrayError::Conflict(
                "Native export byte total changed".into(),
            ));
        }
        verified_saved_project(project)?;
        progress_or_cancel(
            &mut progress,
            SnapshotStage::SourceRevalidated,
            count,
            count,
            copied,
            Some(total),
        )?;
        progress_or_cancel(
            &mut progress,
            SnapshotStage::ReadyToCommit,
            count,
            count,
            copied,
            Some(total),
        )?;
        verified_saved_project(project)?;
        if fs::symlink_metadata(&destination).is_ok() {
            return Err(TrayError::Conflict(
                "Native export destination already exists".into(),
            ));
        }
        fs::rename(&stage, &destination)?;
        Ok(NativeExportReceipt {
            file_count: count,
            bytes_copied: total,
            verified: true,
        })
    })();
    if result.is_err() {
        // Remove only entries this operation created. Unknown entries prevent removal.
        for name in &written {
            let _ = fs::remove_file(stage.join(name));
        }
        let _ = fs::remove_dir(&stage);
    }
    result
}
