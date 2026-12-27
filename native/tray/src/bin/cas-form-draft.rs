//! Isolated stdin JSON interface for detached, verified appearance branches.
use external_cas_tray::{
    saves::{SaveDocument, SaveId},
    sha256,
    verified_forms::{
        draft::rebase::{RebaseChoice, RebaseKey, RebaseScope},
        draft::{AffectedRow, AppearanceDraft, ColorEdit, OutfitPlan, RowEdit, MAX_ARCHIVE_BYTES},
        NativePresence, PinnedFormsExport, VerifiedForms,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{json, value::RawValue, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    fs::{Metadata, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SCHEMA: &str = "external-cas/form-draft-command/1";
const REVIEW_SCHEMA: &str = "external-cas/form-draft-review/1";
const REBASE_REVIEW_SCHEMA: &str = "external-cas/form-draft-rebase-review/1";
const REBASE_PREVIEW_SCHEMA: &str = "external-cas/form-draft-rebase-preview/1";
const MAX_REQUEST: u64 = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    schema: String,
    source: Source,
    command: Command,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    save: String,
    save_sha256: String,
    export: String,
    export_sha256: String,
    sim_id: SaveId,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Inspect,
    Branch {
        form_flag: u32,
        branch_id: String,
        output: String,
    },
    Restore {
        archive: ArchiveRef,
    },
    Review {
        archive: ArchiveRef,
        edits: EditSelection,
    },
    Apply {
        archive: ArchiveRef,
        edits: EditSelection,
        review_sha256: String,
        output: String,
    },
    Undo {
        archive: ArchiveRef,
        output: String,
    },
    Redo {
        archive: ArchiveRef,
        output: String,
    },
    Export {
        archive: ArchiveRef,
        format: ExportFormat,
        output: String,
    },
    RebaseReview {
        current: ArchiveRef,
        incoming: ArchiveRef,
        scope: Option<RebaseScope>,
        #[serde(default)]
        choices: Vec<Choice>,
    },
    RebaseApply {
        current: ArchiveRef,
        incoming: ArchiveRef,
        scope: Option<RebaseScope>,
        choices: Vec<Choice>,
        review_sha256: String,
        preview_sha256: Option<String>,
        output: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExportFormat {
    TypedPayload,
    Archive,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ArchiveRef {
    name: String,
    sha256: String,
    revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    key: RebaseKey,
    choice: RebaseChoice,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum EditSelection {
    Rows {
        rows: Vec<RowEdit>,
    },
    WholeOutfit {
        outfit: OutfitRef,
        rows: Vec<OutfitRow>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutfitRef {
    outfit_index: usize,
    outfit_id: SaveId,
    outfit_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutfitRow {
    part_index: usize,
    part_id: Option<SaveId>,
    color: Option<ColorEdit>,
}

struct Sandbox(PathBuf);

impl Sandbox {
    fn current() -> Result<Self> {
        let root = env::current_dir()?;
        if cfg!(windows) && root.to_string_lossy().starts_with(['\\', '/']) {
            return Err("Run in a local isolated forms workspace".into());
        }
        for ancestor in root.ancestors() {
            if redirected(&fs::symlink_metadata(ancestor)?) || forbidden_area(ancestor) {
                return Err(
                    "Use an ordinary isolated directory outside game data and profiles".into(),
                );
            }
        }
        let canonical = fs::canonicalize(&root)?;
        if fs::canonicalize(".")? != canonical {
            return Err("The working directory identity changed".into());
        }
        Ok(Self(canonical))
    }

    fn check(&self) -> Result<()> {
        if fs::canonicalize(".")? != self.0 {
            return Err("The working directory identity changed".into());
        }
        Ok(())
    }

    fn input(&self, name: &str, extension: &str) -> Result<PathBuf> {
        self.check()?;
        filename(name, extension)?;
        let file = PathBuf::from(name);
        let metadata = fs::symlink_metadata(&file)?;
        if !metadata.is_file() || redirected(&metadata) {
            return Err("A named input is not an ordinary file in the workspace".into());
        }
        let resolved = fs::canonicalize(&file)?;
        if resolved.parent() != Some(self.0.as_path()) {
            return Err("A named input escaped the workspace".into());
        }
        Ok(file)
    }

    fn output(&self, name: &str, extension: &str) -> Result<PathBuf> {
        self.check()?;
        filename(name, extension)?;
        let file = PathBuf::from(name);
        match fs::symlink_metadata(&file) {
            Ok(_) => Err("Output already exists. Choose a fresh workspace filename.".into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(file),
            Err(error) => Err(error.into()),
        }
    }
}

fn redirected(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

fn forbidden_area(path: &Path) -> bool {
    path.file_name()
        .and_then(|part| part.to_str())
        .is_some_and(|part| {
            let lower = part.to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "electronic arts" | "mods" | "tray" | "saves"
            ) || lower.starts_with("the sims 4")
        })
}

fn filename(name: &str, extension: &str) -> Result<()> {
    let stem = name
        .split_once('.')
        .map_or(name, |(before, _)| before)
        .trim_end()
        .to_ascii_lowercase();
    let reserved = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || stem.len() == 4
            && matches!(stem.get(..3), Some("com" | "lpt"))
            && stem.as_bytes()[3].is_ascii_digit();
    if name.len() > 96
        || !name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.- ".contains(&byte))
        || !name.to_ascii_lowercase().ends_with(extension)
        || reserved
    {
        return Err(format!("Use one ordinary workspace filename ending in {extension}").into());
    }
    Ok(())
}

fn digest(pin: &str) -> Result<()> {
    if pin.len() != 64
        || !pin
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err("Provide an exact lowercase SHA-256 digest".into());
    }
    Ok(())
}

fn read_pinned(path: &Path, pin: &str, limit: usize) -> Result<Vec<u8>> {
    digest(pin)?;
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || redirected(&metadata) || metadata.len() > limit as u64 {
        return Err("The named offline input is redirected or exceeds its byte budget".into());
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit || sha256(&bytes) != pin {
        return Err("The named offline input differs from the reviewed digest".into());
    }
    Ok(bytes)
}

#[derive(Clone)]
struct ReviewedSource {
    verified: VerifiedForms,
    save_path: PathBuf,
    export_path: PathBuf,
}

impl ReviewedSource {
    fn open(root: &Sandbox, source: Source) -> Result<Self> {
        digest(&source.save_sha256)?;
        let save_path = root.input(&source.save, ".save")?;
        let export_path = root.input(&source.export, ".json")?;
        let raw = read_pinned(&export_path, &source.export_sha256, 32 * 1024 * 1024)?;
        let export = PinnedFormsExport::parse(&raw, &source.export_sha256)?;
        if export.identity().save_sha256 != source.save_sha256 {
            return Err("Reviewed save digest and sealed source digest disagree".into());
        }
        let save = SaveDocument::open(&save_path)?;
        let verified = export.bind(&save, source.sim_id)?;
        Ok(Self {
            verified,
            save_path,
            export_path,
        })
    }

    fn fresh(&self, root: &Sandbox) -> Result<()> {
        root.check()?;
        let save = root.input(
            self.save_path.to_str().ok_or("Invalid local save name")?,
            ".save",
        )?;
        let seal = root.input(
            self.export_path.to_str().ok_or("Invalid local seal name")?,
            ".json",
        )?;
        let _ = read_pinned(&seal, self.verified.export_sha256(), 32 * 1024 * 1024)?;
        if SaveDocument::open(save)?.summary().revision != self.verified.identity().save_sha256 {
            return Err("The reviewed native save changed before publication".into());
        }
        Ok(())
    }

    fn restore(&self, root: &Sandbox, archive: &ArchiveRef) -> Result<AppearanceDraft> {
        digest(&archive.revision)?;
        let path = root.input(&archive.name, ".casappearance")?;
        let raw = read_pinned(&path, &archive.sha256, MAX_ARCHIVE_BYTES)?;
        let draft = self
            .verified
            .restore_appearance_branch(&raw, &archive.sha256)?;
        if draft.revision() != archive.revision {
            return Err("The named appearance branch differs from its reviewed revision".into());
        }
        Ok(draft)
    }
}

fn row_edits(draft: &AppearanceDraft, selection: EditSelection) -> Result<Vec<RowEdit>> {
    match selection {
        EditSelection::Rows { rows } => Ok(rows),
        EditSelection::WholeOutfit { outfit, rows } => {
            let outfits = draft.outfits()?;
            let exact = outfits
                .get(outfit.outfit_index)
                .filter(|view| {
                    view.outfit_id == outfit.outfit_id
                        && view.outfit_sha256 == outfit.outfit_sha256
                        && view.blocked.is_none()
                })
                .ok_or("The exact native outfit is unavailable for a whole-outfit edit")?;
            if rows.len() != exact.rows.len() {
                return Err(
                    "A whole-outfit edit must describe every existing native row occurrence".into(),
                );
            }
            let mut used = BTreeSet::new();
            rows.into_iter()
                .map(|row| {
                    let target = exact
                        .rows
                        .get(row.part_index)
                        .filter(|_| used.insert(row.part_index))
                        .ok_or(
                            "The whole-outfit edit contains a duplicate or missing row occurrence",
                        )?;
                    Ok(RowEdit {
                        target: target.clone(),
                        part_id: row.part_id,
                        color: row.color,
                    })
                })
                .collect()
        }
    }
}

fn history(draft: &AppearanceDraft) -> Value {
    let (cursor, steps) = draft.history_position();
    json!({"cursor":cursor, "steps":steps, "can_undo":draft.can_undo(), "can_redo":draft.can_redo()})
}

fn view(draft: &AppearanceDraft) -> Result<Value> {
    let outfits = draft.outfits()?.into_iter().map(|item| json!({
        "outfit_index":item.outfit_index,"outfit_id":item.outfit_id,"outfit_sha256":item.outfit_sha256,
        "category":item.category,"category_index":item.category_index,"rows":item.rows,"blocked":item.blocked
    })).collect::<Vec<_>>();
    Ok(json!({
        "branch_id":draft.id(),"revision":draft.revision(),"source":draft.source(),
        "outfits_sha256":sha256(draft.raw_outfits()),"typed_payload_sha256":sha256(draft.typed_payload()?.as_bytes()),
        "history":history(draft),"outfits":outfits
    }))
}

fn review_result(
    draft: &AppearanceDraft,
    archive: &ArchiveRef,
    plan: &OutfitPlan,
    edits: &[RowEdit],
) -> Result<Value> {
    let mut receipt = json!({
        "schema":REVIEW_SCHEMA, "branch_id":draft.id(), "archive_sha256":archive.sha256,
        "archive_revision":draft.revision(), "source":draft.source(),
        "requested_edits_sha256":sha256(&serde_json::to_vec(edits)?),
        "affected":plan.affected(), "resulting_outfits_sha256":plan.resulting_outfits_sha256()
    });
    receipt["review_sha256"] = json!(sha256(&serde_json::to_vec(&receipt)?));
    Ok(receipt)
}

struct RebasePreview {
    current: AppearanceDraft,
    report: Value,
    plan: Option<OutfitPlan>,
}

fn reviewed_rebase(
    root: &Sandbox,
    source: &ReviewedSource,
    current: &ArchiveRef,
    incoming: &ArchiveRef,
    scope: Option<RebaseScope>,
    choices: Vec<Choice>,
) -> Result<RebasePreview> {
    let local = source.restore(root, current)?;
    let remote = source.restore(root, incoming)?;
    let mut scope = scope.unwrap_or(RebaseScope::All);
    if let RebaseScope::Rows { rows } = &mut scope {
        rows.sort_unstable();
    }
    let review = local.review_rebase(&remote, scope.clone())?;
    let mut report = json!({
        "schema":REBASE_REVIEW_SCHEMA, "source":local.source(), "current":current, "incoming":incoming,
        "scope":scope, "evidence":review.evidence(), "rows":review.rows(),
    });
    let review_sha256 = sha256(&serde_json::to_vec(&report)?);
    let keys: BTreeSet<_> = review.rows().iter().map(|row| row.key).collect();
    let mut selected = BTreeMap::new();
    for entry in choices {
        if !keys.contains(&entry.key) || selected.insert(entry.key, entry.choice).is_some() {
            return Err("Each rebase choice must name a distinct field in this review".into());
        }
    }
    let unresolved = review.unresolved(&selected);
    let selected_count = selected
        .values()
        .filter(|&&side| side == RebaseChoice::ApplyIncoming)
        .count();
    let blocked = if local.can_redo() {
        Some("Return to the latest revision before rebasing to preserve the redo history")
    } else if unresolved != 0 {
        Some("Every conflict needs an explicit Keep current or Apply incoming choice")
    } else if selected_count == 0 {
        Some("Select at least one incoming change")
    } else {
        None
    };
    let plan = if blocked.is_none() {
        let plan = review.preview(&local, &remote, &selected)?;
        if plan.affected().is_empty() {
            return Err("The selection no longer produces any exact change".into());
        }
        Some(plan)
    } else {
        None
    };
    let preview = if let Some(plan) = &plan {
        let mut preview = json!({
            "schema":REBASE_PREVIEW_SCHEMA, "review_sha256":review_sha256,
            "choices": selected.iter().map(|(key, choice)|json!({"key":key,"choice":choice})).collect::<Vec<_>>(),
            "affected":plan.affected(), "resulting_outfits_sha256":plan.resulting_outfits_sha256(),
        });
        preview["preview_sha256"] = json!(sha256(&serde_json::to_vec(&preview)?));
        preview
    } else {
        Value::Null
    };
    report["review_sha256"] = json!(review_sha256);
    report["conflicts"] = json!(review.rows().iter().filter(|row| row.conflict).count());
    report["unresolved"] = json!(unresolved);
    report["selected"] = json!(selected_count);
    report["can_apply"] = json!(plan.is_some());
    report["blocked"] = json!(blocked);
    report["preview"] = preview;
    Ok(RebasePreview {
        current: local,
        report,
        plan,
    })
}

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// A content-verified staging file is published by an exclusive hard link.
/// The destination can never be truncated or replaced, even after preflight.
fn publish(
    root: &Sandbox,
    output: &Path,
    bytes: &[u8],
    recheck: impl FnOnce() -> Result<()>,
) -> Result<String> {
    root.check()?;
    let instant = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = PathBuf::from(format!(
        ".cas-form-{}-{instant}.partial",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)?;
    let temp = Stage(path);
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    let pin = sha256(bytes);
    let _ = read_pinned(&temp.0, &pin, bytes.len())?;
    recheck()?;
    root.check()?;
    fs::hard_link(&temp.0, output)?;
    Ok(pin)
}

fn artifact(
    root: &Sandbox,
    source: &ReviewedSource,
    archives: &[&ArchiveRef],
    draft: &AppearanceDraft,
    output: &Path,
    format: ExportFormat,
    affected: &[AffectedRow],
) -> Result<Value> {
    let (bytes, format) = match format {
        ExportFormat::Archive => {
            // Exporting an existing head is a byte copy, even when the
            // caller pinned a valid journal with different JSON whitespace.
            let bytes = if let Some(archive) = archives
                .first()
                .filter(|row| row.revision == draft.revision())
            {
                let path = root.input(&archive.name, ".casappearance")?;
                read_pinned(&path, &archive.sha256, MAX_ARCHIVE_BYTES)?
            } else {
                draft.archive_bytes()?
            };
            (bytes, "archive")
        }
        ExportFormat::TypedPayload => (draft.typed_payload()?.into_bytes(), "typed_payload"),
    };
    let round_trip = draft.archive_bytes()?;
    let reopened = source
        .verified
        .restore_appearance_branch(&round_trip, &sha256(&round_trip))?;
    if reopened.revision() != draft.revision()
        || reopened.typed_payload()? != draft.typed_payload()?
        || reopened.history_position() != draft.history_position()
    {
        return Err("Detached journal replay failed before writing the output".into());
    }
    let sha256 = publish(root, output, &bytes, || {
        source.fresh(root)?;
        for archive in archives {
            let path = root.input(&archive.name, ".casappearance")?;
            let _ = read_pinned(&path, &archive.sha256, MAX_ARCHIVE_BYTES)?;
        }
        Ok(())
    })?;
    Ok(json!({
        "output": { "name":output, "sha256":sha256, "format":format },
        "branch_id":draft.id(),"revision":draft.revision(),"source":draft.source(),"history":history(draft),
        "affected":affected
    }))
}

fn protected_typed_fields(draft: &AppearanceDraft) -> Result<BTreeMap<String, Box<RawValue>>> {
    let mut fields: BTreeMap<String, Box<RawValue>> =
        serde_json::from_str(&draft.typed_payload()?)?;
    if fields.remove("__outfits__").is_none() {
        return Err("Missing exact native OutfitList in the detached appearance".into());
    }
    Ok(fields)
}

fn execute(root: &Sandbox, request: Request) -> Result<Value> {
    if request.schema != SCHEMA {
        return Err("Unsupported detached appearance command schema".into());
    }
    // Preflight every requested output before opening the inputs or building a plan.
    let destination = match &request.command {
        Command::Branch { output, .. }
        | Command::Apply { output, .. }
        | Command::RebaseApply { output, .. }
        | Command::Undo { output, .. }
        | Command::Redo { output, .. }
        | Command::Export {
            output,
            format: ExportFormat::Archive,
            ..
        } => Some(root.output(output, ".casappearance")?),
        Command::Export {
            output,
            format: ExportFormat::TypedPayload,
            ..
        } => Some(root.output(output, ".json")?),
        _ => None,
    };
    let output = || {
        destination
            .as_deref()
            .ok_or("Missing preflighted destination")
    };
    let source = ReviewedSource::open(root, request.source)?;
    match request.command {
        Command::Inspect => {
            let forms = source.verified.forms().iter().map(|form| {
                let presence = match form.native_presence {
                    NativePresence::Stored { occurrences } => json!({"kind":"stored","occurrences":occurrences}),
                    NativePresence::Primary => json!({"kind":"primary"}),
                    NativePresence::SealedOnly => json!({"kind":"sealed_only"}),
                };
                json!({"flag":form.flag,"native_presence":presence,"outfit_count":form.outfits.len(),
                    "appearance_sha256":form.appearance_sha256,"typed_payload_sha256":form.raw_payload_sha256,
                    "wrapper_available_mask":form.wrapper_available_mask})
            }).collect::<Vec<_>>();
            Ok(
                json!({"identity":source.verified.identity(),"export_sha256":source.verified.export_sha256(),
                "seal_sha256":source.verified.seal_sha256(),"active_form":source.verified.active_form(),"forms":forms}),
            )
        }
        Command::Branch {
            form_flag,
            branch_id,
            ..
        } => {
            let draft = source.verified.branch_appearance(form_flag, &branch_id)?;
            artifact(
                root,
                &source,
                &[],
                &draft,
                output()?,
                ExportFormat::Archive,
                &[],
            )
        }
        Command::Restore { archive } => view(&source.restore(root, &archive)?),
        Command::Review { archive, edits } => {
            let draft = source.restore(root, &archive)?;
            let edits = row_edits(&draft, edits)?;
            let plan = draft.preview_outfit_edits(&archive.revision, &edits)?;
            review_result(&draft, &archive, &plan, &edits)
        }
        Command::Apply {
            archive,
            edits,
            review_sha256,
            ..
        } => {
            digest(&review_sha256)?;
            let mut draft = source.restore(root, &archive)?;
            let edits = row_edits(&draft, edits)?;
            let plan = draft.preview_outfit_edits(&archive.revision, &edits)?;
            let reviewed = review_result(&draft, &archive, &plan, &edits)?;
            if reviewed["review_sha256"].as_str() != Some(review_sha256.as_str())
                || plan.affected().is_empty()
            {
                return Err("Apply requires a matching review of at least one exact change".into());
            }
            let affected = plan.affected().to_vec();
            draft.apply_outfit_plan(plan)?;
            let mut result = artifact(
                root,
                &source,
                &[&archive],
                &draft,
                output()?,
                ExportFormat::Archive,
                &affected,
            )?;
            result["review_sha256"] = json!(review_sha256);
            Ok(result)
        }
        Command::Undo { archive, .. } => {
            let mut draft = source.restore(root, &archive)?;
            draft.undo(&archive.revision)?;
            artifact(
                root,
                &source,
                &[&archive],
                &draft,
                output()?,
                ExportFormat::Archive,
                &[],
            )
        }
        Command::Redo { archive, .. } => {
            let mut draft = source.restore(root, &archive)?;
            draft.redo(&archive.revision)?;
            artifact(
                root,
                &source,
                &[&archive],
                &draft,
                output()?,
                ExportFormat::Archive,
                &[],
            )
        }
        Command::Export {
            archive, format, ..
        } => {
            let draft = source.restore(root, &archive)?;
            artifact(root, &source, &[&archive], &draft, output()?, format, &[])
        }
        Command::RebaseReview {
            current,
            incoming,
            scope,
            choices,
        } => Ok(reviewed_rebase(root, &source, &current, &incoming, scope, choices)?.report),
        Command::RebaseApply {
            current,
            incoming,
            scope,
            choices,
            review_sha256,
            preview_sha256,
            ..
        } => {
            digest(&review_sha256)?;
            if let Some(preview) = &preview_sha256 {
                digest(preview)?;
            }
            let RebasePreview {
                current: mut draft,
                report,
                plan,
            } = reviewed_rebase(root, &source, &current, &incoming, scope, choices)?;
            if report["review_sha256"].as_str() != Some(review_sha256.as_str()) {
                return Err(
                    "The rebase review differs from the exact reviewed archives and scope".into(),
                );
            }
            let plan = plan.ok_or_else(|| {
                report["blocked"]
                    .as_str()
                    .unwrap_or("The rebase choices are incomplete")
                    .to_owned()
            })?;
            let preview = report["preview"]["preview_sha256"]
                .as_str()
                .ok_or("Missing exact rebase preview")?;
            if preview_sha256
                .as_deref()
                .is_some_and(|expected| expected != preview)
            {
                return Err("The rebase selections differ from the exact reviewed preview".into());
            }
            let protected = protected_typed_fields(&draft)?;
            let affected = plan.affected().to_vec();
            draft.apply_outfit_plan(plan)?;
            let after = protected_typed_fields(&draft)?;
            if !protected
                .iter()
                .map(|(key, raw)| (key, raw.get()))
                .eq(after.iter().map(|(key, raw)| (key, raw.get())))
            {
                return Err("Rebase changed a protected or unknown typed appearance field".into());
            }
            let mut result = artifact(
                root,
                &source,
                &[&current, &incoming],
                &draft,
                output()?,
                ExportFormat::Archive,
                &affected,
            )?;
            result["review_sha256"] = json!(review_sha256);
            result["preview_sha256"] = json!(preview);
            result["current"] = report["current"].clone();
            result["incoming"] = report["incoming"].clone();
            result["rebase"] = report["evidence"].clone();
            Ok(result)
        }
    }
}

fn run() -> Result<Value> {
    match env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [arg] if arg == "--help" || arg == "-h" => {
            return Ok(
                json!({"schema":SCHEMA,"usage":"Use an isolated working directory and one JSON request on stdin.",
                "operations":["inspect","branch","restore","review","apply","undo","redo","export","rebase_review","rebase_apply"],
                "formats":{"save":".save","seal":".json","archive":".casappearance","typed_payload":".json"}}),
            );
        }
        [] => {}
        _ => return Err("Expected one typed JSON request on stdin. See --help.".into()),
    }
    let root = Sandbox::current()?;
    let mut request = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_REQUEST + 1)
        .read_to_end(&mut request)?;
    if request.len() as u64 > MAX_REQUEST {
        return Err("Detached appearance command exceeds its JSON input budget".into());
    }
    execute(&root, serde_json::from_slice(&request)?)
}

fn main() -> ExitCode {
    let (envelope, status) = match run() {
        Ok(result) => (json!({"ok":true,"result":result}), ExitCode::SUCCESS),
        Err(error) => (
            json!({"ok":false,"error":error.to_string()}),
            ExitCode::FAILURE,
        ),
    };
    if writeln!(io::stdout().lock(), "{envelope}").is_err() {
        return ExitCode::FAILURE;
    }
    status
}
