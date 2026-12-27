//! Line-independent JSON input for file-bound offline Quick Sync.

use external_cas_tray::quick_sync::{review, Review, Selection};
use external_cas_tray::saves::{SaveDocument, SaveFormSelector, SaveId, SaveSelection};
use external_cas_tray::{reopen_project, sha256, DocumentSummary, ProjectDraft};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::error::Error;
use std::fs::{self, Metadata};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const API_VERSION: u32 = 1;
const MAX_REQUEST: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Save,
    Tray,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    kind: Kind,
    name: String,
    revision: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Outfit {
    index: usize,
    id: SaveId,
    revision: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipient {
    document: Document,
    sim_id: SaveId,
    sim_revision: String,
    form: SaveFormSelector,
    form_revision: String,
    outfit: Option<Outfit>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RowDecision {
    id: String,
    decision: Decision,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    ApplyNew,
    KeepCurrent,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Inspect {
        document: Document,
        sim_id: SaveId,
    },
    Review {
        source: Recipient,
        current: Recipient,
        base: Option<Recipient>,
    },
    Apply {
        source: Recipient,
        current: Recipient,
        base: Option<Recipient>,
        review_revision: String,
        decisions: Vec<RowDecision>,
        output: String,
    },
}

enum Origin {
    Save(SaveDocument),
    Tray,
}

struct Opened {
    draft: ProjectDraft,
    origin: Origin,
    sim_index: usize,
}

struct Selected {
    opened: Opened,
    selection: Selection,
}

fn digest(value: &str) -> Result<()> {
    if value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(())
    } else {
        Err("Expected a lowercase SHA-256 revision".into())
    }
}

fn validate_name(name: &str, kind: Kind) -> Result<()> {
    let reserved = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_lowercase();
    let forbidden = [
        "con",
        "prn",
        "aux",
        "nul",
        "com0",
        "com1",
        "com2",
        "com3",
        "com4",
        "com5",
        "com6",
        "com7",
        "com8",
        "com9",
        "lpt0",
        "lpt1",
        "lpt2",
        "lpt3",
        "lpt4",
        "lpt5",
        "lpt6",
        "lpt7",
        "lpt8",
        "lpt9",
        "mods",
        "saves",
        "tray",
        "the sims 4",
    ];
    if name.is_empty()
        || name.len() > 80
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || name.ends_with([' ', '.'])
        || !name
            .bytes()
            .all(|v| v.is_ascii_alphanumeric() || b"_ .-".contains(&v))
        || forbidden.contains(&reserved.as_str())
        || (matches!(kind, Kind::Save) && !name.to_ascii_lowercase().ends_with(".save"))
    {
        return Err("Use one workspace project name or a named .save copy".into());
    }
    Ok(())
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

fn workspace() -> Result<PathBuf> {
    let root = std::env::current_dir()?;
    if root.to_string_lossy().starts_with(['\\', '/']) && cfg!(windows) {
        return Err("Use a local Quick Sync workspace".into());
    }
    for ancestor in root.ancestors() {
        if redirected(&fs::symlink_metadata(ancestor)?) {
            return Err("The Quick Sync workspace cannot use redirected locations".into());
        }
        if ancestor
            .file_name()
            .and_then(|part| part.to_str())
            .is_some_and(|part| {
                let part = part.to_ascii_lowercase();
                ["electronic arts", "mods", "tray", "saves"].contains(&part.as_str())
                    || part.starts_with("the sims 4")
            })
        {
            return Err("Use an isolated workspace outside game profiles and installations".into());
        }
    }
    Ok(root)
}

fn input_path(workspace: &Path, document: &Document) -> Result<PathBuf> {
    validate_name(&document.name, document.kind)?;
    digest(&document.revision)?;
    let path = workspace.join(&document.name);
    let metadata = fs::symlink_metadata(&path)?;
    if redirected(&metadata)
        || match document.kind {
            Kind::Save => !metadata.is_file(),
            Kind::Tray => !metadata.is_dir(),
        }
    {
        return Err("The named copy is unavailable or redirected".into());
    }
    Ok(path)
}

fn open(workspace: &Path, document: &Document, sim_id: SaveId) -> Result<Opened> {
    let path = input_path(workspace, document)?;
    let (draft, origin) = match document.kind {
        Kind::Save => {
            let save = SaveDocument::open(path)?;
            if save.summary().revision != document.revision {
                return Err("The named save revision changed. Inspect and review again.".into());
            }
            (
                save.import_draft(SaveSelection::Sim(sim_id))?,
                Origin::Save(save),
            )
        }
        Kind::Tray => {
            let tray = reopen_project(&path)?;
            if tray.manifest_sha256() != document.revision
                || !tray.check_source_conflicts().is_empty()
            {
                return Err("The named Tray project or its original source changed. Inspect and review again.".into());
            }
            (ProjectDraft::from_project(&tray)?, Origin::Tray)
        }
    };
    let mut matches = draft
        .appearance()?
        .into_iter()
        .filter(|sim| sim.sim_id == sim_id.0);
    let sim_index = matches
        .next()
        .ok_or("The selected native Sim is absent")?
        .sim_index;
    if sim_id.0 == 0 || matches.next().is_some() {
        return Err("The named copy does not identify a unique native Sim".into());
    }
    Ok(Opened {
        draft,
        origin,
        sim_index,
    })
}

fn inspect(workspace: &Path, document: &Document, sim_id: SaveId) -> Result<Value> {
    let opened = open(workspace, document, sim_id)?;
    let appearance = opened.draft.appearance()?.swap_remove(opened.sim_index);
    let forms = std::iter::once(&appearance.base)
        .chain(&appearance.occult_forms)
        .map(|form| {
            let selector = match form.occult_form_index {
                None => SaveFormSelector::Base,
                Some(index) => SaveFormSelector::Occult {
                    index,
                    occult_type: form.occult_type,
                },
            };
            let outfits = form
                .outfits
                .iter()
                .map(|outfit| {
                    json!({
                        "index": outfit.outfit_index, "id": SaveId(outfit.outfit_id),
                        "revision": outfit.native.sha256, "category": outfit.category,
                        "category_index": outfit.category_index,
                    })
                })
                .collect::<Vec<_>>();
            json!({"form": selector, "revision": form.native.sha256, "outfits": outfits})
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "schema_version": API_VERSION,
        "document": document,
        "sim_id": sim_id,
        "sim_revision": appearance.base.native.sha256,
        "forms": forms,
    }))
}

fn selected(workspace: &Path, locator: &Recipient) -> Result<Selected> {
    digest(&locator.sim_revision)?;
    digest(&locator.form_revision)?;
    let opened = open(workspace, &locator.document, locator.sim_id)?;
    let appearance = opened.draft.appearance()?.swap_remove(opened.sim_index);
    if appearance.base.native.sha256 != locator.sim_revision {
        return Err("The selected native Sim revision changed".into());
    }
    let form = match locator.form {
        SaveFormSelector::Base => &appearance.base,
        SaveFormSelector::Occult { index, occult_type } => appearance
            .occult_forms
            .get(index)
            .filter(|form| form.occult_type == occult_type)
            .ok_or("The selected native form identity changed")?,
    };
    if form.native.sha256 != locator.form_revision {
        return Err("The selected native form revision changed".into());
    }
    if let Some(outfit) = &locator.outfit {
        digest(&outfit.revision)?;
        let native = form
            .outfits
            .get(outfit.index)
            .ok_or("The selected native outfit is absent")?;
        if native.outfit_id != outfit.id.0 || native.native.sha256 != outfit.revision {
            return Err("The selected native outfit identity or revision changed".into());
        }
    }
    let selection = Selection {
        sim_index: opened.sim_index,
        form: locator.form.clone(),
        outfit_index: locator.outfit.as_ref().map(|outfit| outfit.index),
    };
    Ok(Selected { opened, selection })
}

fn fresh(workspace: &Path, document: &Document) -> Result<()> {
    let path = input_path(workspace, document)?;
    let same = match document.kind {
        Kind::Save => SaveDocument::open(path)?.summary().revision == document.revision,
        Kind::Tray => {
            let reopened = reopen_project(&path)?;
            reopened.manifest_sha256() == document.revision
                && reopened.check_source_conflicts().is_empty()
        }
    };
    if same {
        Ok(())
    } else {
        Err("A reviewed source changed before publication".into())
    }
}

struct Transfer<'a> {
    source: &'a Recipient,
    current: &'a Recipient,
    base: Option<&'a Recipient>,
}

impl Transfer<'_> {
    fn review(&self, workspace: &Path) -> Result<(String, Review, Selected)> {
        let source = selected(workspace, self.source)?;
        let current = selected(workspace, self.current)?;
        let base = self
            .base
            .map(|ancestor| selected(workspace, ancestor))
            .transpose()?;
        let options = review(
            base.as_ref()
                .map(|ancestor| (&ancestor.opened.draft, &ancestor.selection)),
            &source.opened.draft,
            &source.selection,
            &current.opened.draft,
            &current.selection,
        )?;
        let revision = sha256(&serde_json::to_vec(&(
            API_VERSION,
            workspace,
            &options.revision,
            self.source,
            self.current,
            self.base,
        ))?);
        Ok((revision, options, current))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    sims: Vec<String>,
    documents: Vec<(String, String)>,
    unrelated: Vec<(String, String)>,
}

fn snapshot(draft: &ProjectDraft) -> Result<Snapshot> {
    let sims = draft.native_sims()?.into_iter().map(sha256).collect();
    let hashes = draft
        .documents()
        .iter()
        .map(|doc| (doc.filename.clone(), sha256(doc.bytes())));
    let documents = hashes.clone().collect();
    let unrelated = draft
        .documents()
        .iter()
        .zip(hashes)
        .filter_map(|(doc, hash)| {
            (!matches!(doc.summary, DocumentSummary::Household(_))).then_some(hash)
        })
        .collect();
    Ok(Snapshot {
        sims,
        documents,
        unrelated,
    })
}

fn selections(
    options: &Review,
    choices: Vec<RowDecision>,
) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    let known: BTreeSet<_> = options.rows.iter().map(|row| row.id.as_str()).collect();
    let mut apply = BTreeSet::new();
    let mut keep = BTreeSet::new();
    for RowDecision { id, decision } in choices {
        if !known.contains(id.as_str()) || apply.contains(&id) || keep.contains(&id) {
            return Err("Choose each exact reviewed row at most once".into());
        }
        match decision {
            Decision::ApplyNew => {
                apply.insert(id);
            }
            Decision::KeepCurrent => {
                keep.insert(id);
            }
        }
    }
    if apply.is_empty() {
        return Err("Choose at least one reviewed row to apply. No output was created.".into());
    }
    Ok((apply, keep))
}

fn publish(
    draft: &ProjectDraft,
    origin: &Origin,
    path: &Path,
    locator: &Recipient,
    selected_sim: usize,
    expected: &Snapshot,
) -> Result<(String, usize)> {
    match origin {
        Origin::Save(original) => {
            let receipt = draft.publish_save(path, draft.revision())?;
            let reopened = SaveDocument::open(path)?;
            let changes = original.compare(&reopened);
            if changes.slot_changed
                || changes.households != Default::default()
                || !changes.sims.added.is_empty()
                || !changes.sims.removed.is_empty()
                || changes.sims.changed != [locator.sim_id]
                || reopened.summary().revision != receipt.revision
                || original.summary().resource_count != reopened.summary().resource_count
                || sha256(reopened.native_sim(locator.sim_id)?) != expected.sims[selected_sim]
            {
                return Err("The new save failed independent native readback. Inspect the output before retrying.".into());
            }
            // Compare native bytes independently from the copy writer's own
            // full DBPF and SaveGameData verification.
            for sim in &original.summary().sims {
                if sim.id != locator.sim_id
                    && original.native_sim(sim.id)? != reopened.native_sim(sim.id)?
                {
                    return Err("An unrelated native Sim changed during publication".into());
                }
            }
            Ok((receipt.revision, original.summary().sims.len() - 1))
        }
        Origin::Tray => {
            let saved = draft.save_as(path)?;
            let reopened = reopen_project(path)?;
            let reconstructed = ProjectDraft::from_project(&reopened)?;
            if saved.manifest_sha256() != reopened.manifest_sha256()
                || &snapshot(&reconstructed)? != expected
                || reopened.documents.len() != draft.documents().len()
                || reopened
                    .documents
                    .iter()
                    .zip(draft.documents())
                    .any(|(a, b)| a.filename != b.filename || a.bytes() != b.bytes())
            {
                return Err("The new Tray project failed independent native readback. Inspect the output before retrying.".into());
            }
            Ok((
                reopened.manifest_sha256().to_owned(),
                expected.sims.len() - 1,
            ))
        }
    }
}

fn apply(
    workspace: &Path,
    transfer: Transfer<'_>,
    reviewed: &str,
    decisions: Vec<RowDecision>,
    output: &str,
) -> Result<Value> {
    digest(reviewed)?;
    validate_name(output, transfer.current.document.kind)?;
    let output_path = workspace.join(output);
    match fs::symlink_metadata(&output_path) {
        Ok(_) => return Err("The output name already exists".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let (revision, options, current) = transfer.review(workspace)?;
    if revision != reviewed {
        return Err("The review revision changed. Review the exact sources again.".into());
    }
    let (apply, keep) = selections(&options, decisions)?;
    let Opened {
        mut draft,
        origin,
        sim_index,
    } = current.opened;
    let before = snapshot(&draft)?;
    let draft_revision = draft.revision();
    options.apply(&mut draft, draft_revision, &apply)?;
    let after = snapshot(&draft)?;
    if !draft.can_undo() || before.sims.get(sim_index) == after.sims.get(sim_index) {
        return Err("No native appearance changed. No output was created.".into());
    }
    if before.unrelated != after.unrelated
        || before.sims.len() != after.sims.len()
        || before
            .sims
            .iter()
            .zip(&after.sims)
            .enumerate()
            .any(|(index, (a, b))| index != sim_index && a != b)
    {
        return Err("The draft changed unrelated native data. No output was created.".into());
    }
    draft.undo(draft.revision())?;
    if draft.can_undo() || snapshot(&draft)? != before {
        return Err(
            "Undo failed to recover the exact original draft. No output was created.".into(),
        );
    }
    draft.redo(draft.revision())?;
    if draft.can_redo() || snapshot(&draft)? != after {
        return Err("Redo failed to recover the exact new draft. No output was created.".into());
    }
    for locator in [Some(transfer.source), Some(transfer.current), transfer.base]
        .into_iter()
        .flatten()
    {
        fresh(workspace, &locator.document)?;
    }
    let (published, unrelated_sims) = publish(
        &draft,
        &origin,
        &output_path,
        transfer.current,
        sim_index,
        &after,
    )?;
    Ok(json!({
        "schema_version": API_VERSION,
        "output": output,
        "kind": transfer.current.document.kind,
        "revision": published,
        "source_revision": transfer.current.document.revision,
        "review_revision": reviewed,
        "sim_id": transfer.current.sim_id,
        "sim_revision": after.sims[sim_index],
        "applied_rows": apply,
        "kept_rows": keep,
        "undo_redo_verified": true,
        "reopened_byte_exact": true,
        "unrelated_sims_verified": unrelated_sims,
    }))
}

fn execute(workspace: &Path, request: Request) -> Result<Value> {
    match request {
        Request::Inspect { document, sim_id } => inspect(workspace, &document, sim_id),
        Request::Review {
            source,
            current,
            base,
        } => {
            let transfer = Transfer {
                source: &source,
                current: &current,
                base: base.as_ref(),
            };
            let (review_revision, options, _) = transfer.review(workspace)?;
            Ok(json!({
                "schema_version": API_VERSION,
                "review_revision": review_revision,
                "compatible_rows": options.compatible_ids(),
                "rows": options.rows,
                "warnings": options.warnings,
            }))
        }
        Request::Apply {
            source,
            current,
            base,
            review_revision,
            decisions,
            output,
        } => {
            let transfer = Transfer {
                source: &source,
                current: &current,
                base: base.as_ref(),
            };
            apply(workspace, transfer, &review_revision, decisions, &output)
        }
    }
}

fn run() -> Result<Value> {
    match std::env::args_os().skip(1).collect::<Vec<_>>().as_slice() {
        [help] if help == "--help" || help == "-h" => {
            return Ok(json!({
                "schema_version": API_VERSION,
                "usage": "Run from an isolated workspace and pass one inspect, review, or apply JSON request on stdin.",
            }));
        }
        [] => {}
        _ => return Err("Expected a typed JSON request on stdin. See --help.".into()),
    }
    let root = workspace()?;
    let mut request = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_REQUEST + 1)
        .read_to_end(&mut request)?;
    if request.len() as u64 > MAX_REQUEST {
        return Err("Quick Sync JSON input exceeds 4 MiB".into());
    }
    execute(&root, serde_json::from_slice(&request)?)
}

fn main() -> ExitCode {
    let (envelope, status) = match run() {
        Ok(result) => (json!({"ok": true, "result": result}), ExitCode::SUCCESS),
        Err(error) => (
            json!({"ok": false, "error": error.to_string()}),
            ExitCode::FAILURE,
        ),
    };
    if writeln!(io::stdout().lock(), "{envelope}").is_err() {
        return ExitCode::FAILURE;
    }
    status
}
