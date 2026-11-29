//! Atomic artifact publication and a single-writer resumable review manifest.
//! A receipt is never sufficient for resume: the current file bytes are rehashed.
use crate::{Artifact, CapturePlan, Dimensions, Result, Review, SCHEMA_VERSION};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

const MANIFEST: &str = "creator-run.json";
const PLAN: &str = "capture-plan.json";
const PENDING: &str = "creator-pending.json";

fn affects_capture_completion(kind: &str) -> bool {
    !matches!(
        kind,
        "household_tray_archive"
            | "household_tray_receipt"
            | "delivery_still"
            | "delivery_gif"
            | "delivery_video"
            | "delivery_receipt"
    )
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum PendingWrite {
    Commit {
        artifact: Artifact,
    },
    Archive {
        previous: String,
        artifact: Artifact,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunManifest {
    pub schema: u32,
    pub plan_sha256: String,
    pub revision: u64,
    pub artifacts: BTreeMap<String, Artifact>,
    pub look_receipts: BTreeMap<String, serde_json::Value>,
    pub failures: BTreeMap<String, String>,
    pub complete: bool,
    pub canceled: bool,
}

pub struct RunStore {
    root: PathBuf,
    _lock: File,
    pub plan: CapturePlan,
    pub manifest: RunManifest,
}

pub struct StagedArtifact {
    path: String,
    temporary: tempfile::NamedTempFile,
}
impl StagedArtifact {
    pub fn file(&mut self) -> &mut File {
        self.temporary.as_file_mut()
    }
    pub fn path(&self) -> &Path {
        self.temporary.path()
    }
}

impl RunStore {
    pub fn create(root: &Path, plan: CapturePlan) -> Result<Self> {
        if root.exists() || fs::symlink_metadata(root).is_ok() {
            return Err("Choose a new capture folder, or use resume for an existing run".into());
        }
        let parent = root
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        reject_symlink_components(parent)?;
        if !parent.is_dir() {
            return Err("The parent capture directory must already exist".into());
        }
        fs::create_dir(root).map_err(|e| e.to_string())?;
        let root = fs::canonicalize(root).map_err(|e| e.to_string())?;
        let lock = acquire_lock(&root)?;
        let manifest = RunManifest {
            schema: SCHEMA_VERSION,
            plan_sha256: plan.fingerprint()?,
            revision: 0,
            artifacts: BTreeMap::new(),
            look_receipts: BTreeMap::new(),
            failures: BTreeMap::new(),
            complete: false,
            canceled: false,
        };
        let mut result = Self {
            root,
            _lock: lock,
            plan,
            manifest,
        };
        result.write_new_json(PLAN, &result.plan)?;
        result.save()?;
        Ok(result)
    }
    pub fn open(root: &Path) -> Result<Self> {
        reject_symlink_components(root)?;
        let root = fs::canonicalize(root).map_err(|e| e.to_string())?;
        let lock = acquire_lock(&root)?;
        let plan: CapturePlan = read_json(&safe_join(&root, PLAN)?)?;
        let manifest: RunManifest = read_json(&safe_join(&root, MANIFEST)?)?;
        if manifest.schema != SCHEMA_VERSION || plan.schema != SCHEMA_VERSION {
            return Err("Unsupported Creator Studio schema".into());
        }
        if plan.fingerprint()? != manifest.plan_sha256 {
            return Err("The capture plan changed; preserve this run and create a new one".into());
        }
        for (path, artifact) in &manifest.artifacts {
            if path != &artifact.path {
                return Err("Artifact receipt key differs from its filename".into());
            }
            safe_join(&root, path)?;
        }
        let mut store = Self {
            root,
            _lock: lock,
            plan,
            manifest,
        };
        store.recover_pending()?;
        Ok(store)
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    /// UI-owned snapshots move with their enclosing capture bundle. Explicit
    /// external project/game/CC paths keep their original meaning.
    pub fn source_project(&self) -> Result<PathBuf> {
        let source = &self.plan.source.project;
        if source.is_absolute() {
            return Ok(source.clone());
        }
        if source != Path::new("../source-project") {
            return Err("Unrecognized portable capture source reference".into());
        }
        let parent = self.root.parent().ok_or("Capture bundle has no parent")?;
        let path = parent.join("source-project");
        reject_symlink_components(&path)?;
        Ok(path)
    }
    pub fn path(&self, relative: &str) -> Result<PathBuf> {
        safe_join(&self.root, relative)
    }
    pub fn save(&mut self) -> Result<()> {
        self.manifest.revision = self
            .manifest
            .revision
            .checked_add(1)
            .ok_or("Run revision exhausted")?;
        atomic_json(&self.root.join(MANIFEST), &self.manifest)
    }
    pub fn verify(&self) -> Result<()> {
        for artifact in self.manifest.artifacts.values() {
            self.verify_artifact(artifact)?;
        }
        Ok(())
    }
    pub fn verify_artifact(&self, artifact: &Artifact) -> Result<()> {
        let path = self.path(&artifact.path)?;
        let metadata =
            fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", artifact.path))?;
        if !metadata.is_file()
            || is_linked(&metadata)
            || metadata.len() != artifact.bytes
            || hash_file(&path)? != artifact.sha256
        {
            return Err(format!(
                "{} changed after publication; original receipt preserved",
                artifact.path
            ));
        }
        Ok(())
    }
    pub fn contains_verified(&self, path: &str) -> Result<bool> {
        if let Some(artifact) = self.manifest.artifacts.get(path) {
            self.verify_artifact(artifact)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
    pub fn stage(&self, relative: &str) -> Result<StagedArtifact> {
        let destination = self.path(relative)?;
        if fs::symlink_metadata(&destination).is_ok() {
            return Err(format!(
                "Refusing to replace existing output {relative}; inspect it before retrying"
            ));
        }
        let parent = destination.parent().ok_or("Output has no parent")?;
        create_safe_directories(&self.root, parent)?;
        let temporary = tempfile::Builder::new()
            .prefix(".creator-stage-")
            .tempfile_in(parent)
            .map_err(|e| e.to_string())?;
        Ok(StagedArtifact {
            path: relative.into(),
            temporary,
        })
    }
    pub fn commit(
        &mut self,
        staged: StagedArtifact,
        look_id: Option<String>,
        kind: &str,
        dimensions: Option<Dimensions>,
        frames: Option<u64>,
    ) -> Result<Artifact> {
        self.recover_pending()?;
        staged
            .temporary
            .as_file()
            .sync_all()
            .map_err(|e| e.to_string())?;
        let sha256 = hash_file(staged.temporary.path())?;
        let bytes = staged
            .temporary
            .as_file()
            .metadata()
            .map_err(|e| e.to_string())?
            .len();
        if bytes == 0 {
            return Err("An empty media output cannot be published".into());
        }
        let destination = self.path(&staged.path)?;
        let artifact = Artifact {
            path: staged.path,
            look_id,
            kind: kind.into(),
            sha256,
            bytes,
            dimensions,
            frames,
            review: Review::Pending,
            note: String::new(),
        };
        atomic_json(
            &self.root.join(PENDING),
            &PendingWrite::Commit {
                artifact: artifact.clone(),
            },
        )?;
        staged
            .temporary
            .persist_noclobber(&destination)
            .map_err(|e| e.to_string())?;
        self.manifest
            .artifacts
            .insert(artifact.path.clone(), artifact.clone());
        if affects_capture_completion(kind) {
            self.manifest.complete = false;
        }
        self.save()?;
        fs::remove_file(self.root.join(PENDING)).map_err(|e| e.to_string())?;
        Ok(artifact)
    }
    pub fn record_failure(&mut self, key: &str, error: &str) -> Result<()> {
        self.manifest.failures.insert(key.into(), error.into());
        self.manifest.complete = false;
        self.save()
    }
    pub fn clear_failure(&mut self, key: &str) -> Result<()> {
        self.manifest.failures.remove(key);
        self.save()
    }
    pub fn review(&mut self, paths: &[String], review: Review, note: &str) -> Result<usize> {
        if paths.is_empty() {
            return Err("Select explicit artifacts to review".into());
        }
        for path in paths {
            let artifact = self
                .manifest
                .artifacts
                .get(path)
                .ok_or_else(|| format!("Unknown artifact: {path}"))?;
            self.verify_artifact(artifact)?;
        }
        for path in paths {
            let artifact = self
                .manifest
                .artifacts
                .get_mut(path)
                .expect("validated above");
            artifact.review = review;
            artifact.note = note.into();
        }
        self.save()?;
        Ok(paths.len())
    }
    /// Selective regeneration preserves every old file and review receipt.
    pub fn invalidate(&mut self, paths: &[String]) -> Result<()> {
        self.recover_pending()?;
        if paths.is_empty() {
            return Err("Select explicit artifacts to regenerate".into());
        }
        if paths
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != paths.len()
        {
            return Err("Duplicate regeneration selections".into());
        }
        for path in paths {
            let artifact = self
                .manifest
                .artifacts
                .get(path)
                .ok_or_else(|| format!("Unknown artifact: {path}"))?;
            if matches!(
                artifact.kind.as_str(),
                "master_index"
                    | "music_master"
                    | "music_edit_receipt"
                    | "household_tray_archive"
                    | "household_tray_receipt"
                    | "delivery_still"
                    | "delivery_gif"
                    | "delivery_video"
                    | "delivery_receipt"
            ) || artifact.kind.starts_with("history/")
            {
                return Err("Regenerate original image, GIF or video outputs. Prepare platform versions again for changed originals; create a new capture run to change masters, soundtrack, household download or source settings".into());
            }
            self.verify_artifact(artifact)?;
        }
        let mut expanded = paths
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>();
        for path in paths {
            let artifact = &self.manifest.artifacts[path];
            if let Some(look_id) = &artifact.look_id {
                if let Some(look) = self.plan.looks.iter().find(|look| &look.id == look_id) {
                    let dependent = if path.ends_with("/hero.png") {
                        Some(format!("sim-{:016x}/contact-sheet.png", look.sim_id))
                    } else if artifact.kind == "cinematic" {
                        Some(format!("sim-{:016x}/complete-film.mp4", look.sim_id))
                    } else {
                        None
                    };
                    if let Some(dependent) = dependent {
                        if let Some(old) = self.manifest.artifacts.get(&dependent) {
                            self.verify_artifact(old)?;
                            expanded.insert(dependent);
                        }
                    }
                }
            }
        }
        // Platform versions depend on their exact parent bytes. Archive them
        // with a regenerated original (including dependent films/contact sheets)
        // so an old approval cannot outlive the source it represented. Traverse
        // the graph too: a creator may derive one platform version from another.
        let mut by_parent = std::collections::BTreeMap::<&str, Vec<&Artifact>>::new();
        for artifact in self.manifest.artifacts.values() {
            if !artifact.kind.starts_with("delivery_") {
                continue;
            }
            let mut components = artifact.path.split('/');
            if components.next() == Some("delivery") && components.next().is_some() {
                if let Some(parent_hash) = components.next() {
                    by_parent.entry(parent_hash).or_default().push(artifact);
                }
            }
        }
        let mut queue = expanded
            .iter()
            .cloned()
            .collect::<std::collections::VecDeque<_>>();
        while let Some(parent) = queue.pop_front() {
            let hash = self.manifest.artifacts[&parent].sha256.clone();
            if let Some(dependents) = by_parent.get(hash.as_str()) {
                for artifact in dependents {
                    if expanded.insert(artifact.path.clone()) {
                        self.verify_artifact(artifact)?;
                        queue.push_back(artifact.path.clone());
                    }
                }
            }
        }
        let revision = self.manifest.revision;
        for path in &expanded {
            let old = self
                .manifest
                .artifacts
                .get(path)
                .expect("validated above")
                .clone();
            let archive = format!("history/revision-{revision}/{path}");
            let target = self.path(&archive)?;
            create_safe_directories(
                &self.root,
                target.parent().ok_or("History output parent absent")?,
            )?;
            if target.exists() {
                return Err("History revision already exists".into());
            }
            let mut record = old;
            record.path = archive.clone();
            record.kind = format!("history/{}", record.kind);
            atomic_json(
                &self.root.join(PENDING),
                &PendingWrite::Archive {
                    previous: path.clone(),
                    artifact: record.clone(),
                },
            )?;
            fs::rename(self.path(path)?, &target).map_err(|e| e.to_string())?;
            self.manifest.artifacts.remove(path);
            self.manifest.artifacts.insert(archive, record);
            self.manifest.complete = false;
            self.save()?;
            fs::remove_file(self.root.join(PENDING)).map_err(|e| e.to_string())?;
        }
        self.manifest.complete = false;
        self.save()
    }
    pub fn write_new_json<T: Serialize>(&self, path: &str, value: &T) -> Result<()> {
        let mut stage = self.stage(path)?;
        serde_json::to_writer_pretty(stage.file(), value).map_err(|e| e.to_string())?;
        stage.file().write_all(b"\n").map_err(|e| e.to_string())?;
        stage.file().sync_all().map_err(|e| e.to_string())?;
        stage
            .temporary
            .persist_noclobber(self.path(path)?)
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    fn recover_pending(&mut self) -> Result<()> {
        let pending = self.path(PENDING)?;
        if !pending.exists() {
            return Ok(());
        }
        let transaction: PendingWrite = read_json(&pending)?;
        let (artifact, previous) = match transaction {
            PendingWrite::Commit { artifact } => (artifact, None),
            PendingWrite::Archive { previous, artifact } => (artifact, Some(previous)),
        };
        if self.path(&artifact.path)?.exists() {
            self.verify_artifact(&artifact)?;
            let invalidates_capture =
                previous.is_some() || affects_capture_completion(&artifact.kind);
            if let Some(previous) = previous {
                if self.path(&previous)?.exists() {
                    return Err("Interrupted regeneration has both outputs; inspect the preserved transaction".into());
                }
                self.manifest.artifacts.remove(&previous);
            }
            self.manifest
                .artifacts
                .insert(artifact.path.clone(), artifact);
            if invalidates_capture {
                self.manifest.complete = false;
            }
            self.save()?;
        }
        // No final output means publication did not happen; the previous receipt
        // remains authoritative. Temporary bytes are retained, never substituted.
        fs::remove_file(pending).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Masters have per-frame receipts so a long export never rewrites an
    /// ever-growing run manifest for every frame. A compact sequence index is
    /// published as one artifact after the complete sequence is verified.
    pub fn master_receipt(&self, relative: &str) -> Result<Option<Artifact>> {
        let image = self.path(relative)?;
        let receipt = self.path(&format!("{relative}.json"))?;
        if !image.exists() {
            return Ok(None);
        }
        if !receipt.exists() {
            return Err(format!("Master {relative} has no publication receipt"));
        }
        let artifact: Artifact = read_json(&receipt)?;
        if artifact.path != relative || artifact.kind != "master_frame" {
            return Err("Master receipt identity mismatch".into());
        }
        self.verify_artifact(&artifact)?;
        Ok(Some(artifact))
    }
    pub fn commit_master(
        &self,
        staged: StagedArtifact,
        look_id: &str,
        size: Dimensions,
    ) -> Result<Artifact> {
        staged
            .temporary
            .as_file()
            .sync_all()
            .map_err(|e| e.to_string())?;
        let artifact = Artifact {
            path: staged.path.clone(),
            look_id: Some(look_id.into()),
            kind: "master_frame".into(),
            sha256: hash_file(staged.temporary.path())?,
            bytes: staged
                .temporary
                .as_file()
                .metadata()
                .map_err(|e| e.to_string())?
                .len(),
            dimensions: Some(size),
            frames: Some(1),
            review: Review::Pending,
            note: String::new(),
        };
        let receipt = self.path(&format!("{}.json", staged.path))?;
        if receipt.exists() {
            let previous: Artifact = read_json(&receipt)?;
            if previous.sha256 != artifact.sha256
                || previous.path != artifact.path
                || previous.look_id != artifact.look_id
                || previous.dimensions != artifact.dimensions
                || previous.bytes != artifact.bytes
                || previous.kind != artifact.kind
            {
                return Err("An interrupted master frame differs from the new render; preserve it and start a new run".into());
            }
        } else {
            atomic_json(&receipt, &artifact)?;
        }
        staged
            .temporary
            .persist_noclobber(self.path(&artifact.path)?)
            .map_err(|e| e.to_string())?;
        Ok(artifact)
    }
}

fn acquire_lock(root: &Path) -> Result<File> {
    let path = safe_join(root, ".creator-lock")?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|e| e.to_string())?;
    lock.try_lock().map_err(|e| {
        format!("This capture run is already in use, or its filesystem cannot lock: {e}")
    })?;
    Ok(lock)
}

pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    reject_symlink_components(path)?;
    let file = File::open(path).map_err(|e| e.to_string())?;
    serde_json::from_reader(std::io::BufReader::new(file)).map_err(|e| e.to_string())
}

pub fn atomic_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    reject_symlink_components(path)?;
    let parent = path.parent().ok_or("JSON output has no parent")?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".creator-json-")
        .tempfile_in(parent)
        .map_err(|e| e.to_string())?;
    serde_json::to_writer_pretty(temporary.as_file_mut(), value).map_err(|e| e.to_string())?;
    temporary.write_all(b"\n").map_err(|e| e.to_string())?;
    temporary.as_file().sync_all().map_err(|e| e.to_string())?;
    temporary.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

/// Both separators and drive syntax are checked on every host, including Linux tests.
pub fn safe_join(root: &Path, relative: &str) -> Result<PathBuf> {
    if relative.is_empty()
        || relative.contains('\\')
        || relative.contains(':')
        || relative.contains('\0')
    {
        return Err("Output is not a safe portable relative path".into());
    }
    let path = Path::new(relative);
    if path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err("Output path must remain inside its capture directory".into());
    }
    let result = root.join(path);
    reject_symlink_components(&result)?;
    Ok(result)
}

pub fn reject_symlink_components(path: &Path) -> Result<()> {
    let mut checked = PathBuf::new();
    for component in path.components() {
        checked.push(component.as_os_str());
        // A Windows Prefix is not a complete filesystem root. In particular,
        // querying metadata for the intermediate verbatim prefix `\\?\C:`
        // fails with ERROR_INVALID_FUNCTION; inspect it after RootDir instead.
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&checked) {
            Ok(meta) if is_linked(&meta) => {
                return Err(format!(
                    "Symbolic links and reparse points are not capture destinations: {}",
                    checked.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "Cannot inspect capture path {}: {e}",
                    checked.display()
                ));
            }
        }
    }
    Ok(())
}

pub(crate) fn is_linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT includes junctions as well as symlinks.
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}
fn create_safe_directories(root: &Path, path: &Path) -> Result<()> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "Capture parent escaped its run")?;
    let mut next = root.to_path_buf();
    for component in relative.components() {
        if !matches!(component, Component::Normal(_)) {
            return Err("Unsafe capture directory".into());
        }
        next.push(component.as_os_str());
        match fs::symlink_metadata(&next) {
            Ok(meta) if meta.is_dir() && !is_linked(&meta) => {}
            Ok(_) => return Err("Capture parent is not a regular directory".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&next).map_err(|e| e.to_string())?
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}
pub fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let before = file.metadata().map_err(|e| e.to_string())?;
    if !before.is_file() {
        return Err("Expected a regular source file".into());
    }
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 128 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    let after = file.metadata().map_err(|e| e.to_string())?;
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return Err("Source changed while hashing".into());
    }
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_traversal_and_cross_platform_prefixes() {
        let root = tempfile::tempdir().unwrap();
        for path in ["../outside", "/absolute", "C:/escape", "a\\b", "./x", ""] {
            assert!(safe_join(root.path(), path).is_err(), "{path}");
        }
        assert!(safe_join(root.path(), "sim-42/base/hero.png").is_ok());
    }
    #[test]
    fn lock_has_single_writer_and_is_released_on_drop() {
        let root = tempfile::tempdir().unwrap();
        let a = acquire_lock(root.path()).unwrap();
        assert!(acquire_lock(root.path()).is_err());
        drop(a);
        assert!(acquire_lock(root.path()).is_ok());
    }
    #[cfg(windows)]
    #[test]
    fn windows_drive_and_verbatim_roots_are_not_queried_as_partial_prefixes() {
        let root = tempfile::tempdir().unwrap();
        let canonical = root.path().canonicalize().unwrap();
        reject_symlink_components(root.path()).unwrap();
        reject_symlink_components(&canonical).unwrap();
        let output = safe_join(&canonical, "new/capture.json").unwrap();
        assert!(output.starts_with(&canonical));
    }
    #[cfg(windows)]
    #[test]
    fn windows_junction_parent_is_refused_before_capture_writes() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let junction = root.path().join("junction");
        let result = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(other.path())
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(reject_symlink_components(&junction.join("capture")).is_err());
        assert!(safe_join(root.path(), "junction/capture.json").is_err());
        assert!(fs::read_dir(other.path()).unwrap().next().is_none());
        fs::remove_dir(&junction).unwrap();
    }
    #[test]
    fn file_hash_is_independent_of_chunking() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("input");
        let bytes = vec![37; 256 * 1024 + 13];
        fs::write(&path, &bytes).unwrap();
        assert_eq!(hash_file(&path).unwrap(), crate::hex_sha256(&bytes));
    }
    #[cfg(unix)]
    #[test]
    fn refuses_symlink_parent_and_leaf() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), root.path().join("elsewhere")).unwrap();
        assert!(safe_join(root.path(), "elsewhere/frame.png").is_err());
    }
}
