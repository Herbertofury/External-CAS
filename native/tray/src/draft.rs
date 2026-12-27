//! Exact fixed64 CASP slot replacement in independently saved local drafts.
//! Field identities follow the pinned schema in PROVENANCE.md. No eligibility,
//! game precedence, portrait regeneration or native acceptance is implied.

use super::*;
use crate::live_draft::LiveDraftSource;
use crate::native_snapshot::NativeSnapshotSource;
use crate::saves::{SaveDraftSource, SaveId};
use std::sync::Arc;
#[path = "color.rs"]
pub(crate) mod color;
pub use color::{
    ColorShiftStorage, MissingColorShiftPolicy, OutfitColorShift, COLOR_SHIFT_SCHEMA_EVIDENCE_ID,
};

pub const DRAFT_SCHEMA_EVIDENCE_ID: &str = "simripper-862a32949e5156b371e2d2f83de4e37e0bb1afcc:sim21/outfit1/parts5/id1-fixed64/body7/shift12";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutfitSlot {
    pub sim_index: usize,
    pub sim_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub occult_form_index: Option<usize>,
    pub outfit_index: usize,
    pub outfit_id: u64,
    pub category: u64,
    pub part_index: usize,
    pub body_type: u32,
    pub part_id: u64,
    pub native_sim_sha256: String,
}
#[derive(Clone, Debug)]
struct LocatedSlot {
    slot: OutfitSlot,
    document_index: usize,
    offset: usize,
}
#[derive(Clone, Debug)]
struct Change {
    document_index: usize,
    offset: usize,
    before: Vec<u8>,
    after: Vec<u8>,
    schema_evidence_id: &'static str,
}

#[derive(Clone, Debug)]
pub struct ProjectDraft {
    source: DraftSource,
    documents: Vec<TrayDocument>,
    // Created from verified native bytes. Replace the entire view with the
    // candidate document so rejected writes cannot publish a partial index.
    locations: std::sync::Arc<[LocatedSlot]>,
    revision: u64,
    undo: Vec<Arc<[Change]>>,
    redo: Vec<Arc<[Change]>>,
    parent_manifest_sha256: String,
}

#[derive(Clone, Debug)]
enum DraftSource {
    Tray(TrayProject),
    Save {
        source: SaveDraftSource,
        sims: Vec<DraftSim>,
        verified_household: bool,
    },
    Live {
        source: LiveDraftSource,
        sim: DraftSim,
    },
    Snapshot { source: NativeSnapshotSource, sim: DraftSim },
}

#[derive(Clone, Debug)]
struct DraftSim {
    id: SaveId,
    original: Arc<[u8]>,
    current: Arc<[u8]>,
}

impl DraftSource {
    fn native_records(&self) -> Option<&[DraftSim]> {
        match self {
            Self::Tray(_) => None,
            Self::Save { sims, .. } => Some(sims),
            Self::Live { sim, .. } | Self::Snapshot { sim, .. } => Some(std::slice::from_ref(sim)),
        }
    }

    fn native_records_mut(&mut self) -> Option<&mut [DraftSim]> {
        match self {
            Self::Tray(_) => None,
            Self::Save { sims, .. } => Some(sims),
            Self::Live { sim, .. } | Self::Snapshot { sim, .. } => Some(std::slice::from_mut(sim)),
        }
    }
}

#[cfg(test)]
mod save_household_tests {
    use super::*;

    #[test]
    fn household_count_requires_matching_records_and_fresh_import_provenance() {
        fn member(id: u64, household: u64) -> Vec<u8> {
            let mut bytes = vec![9]; // SimData.sim_id, fixed64
            bytes.extend(id.to_le_bytes());
            bytes.push(33); // SimData.household_id, fixed64
            bytes.extend(household.to_le_bytes());
            bytes
        }

        let first = member(1, 5);
        let second = member(2, 5);
        let foreign = member(2, 6);
        let source = SaveDraftSource {
            path: std::env::current_dir().unwrap().join("unopened.save"),
            revision: "a".repeat(64),
            household_id: Some(SaveId(5)),
            sim_ids: vec![SaveId(1), SaveId(2)],
        };
        let make = |source: SaveDraftSource, second: &[u8]| {
            ProjectDraft::from_save(source, [(SaveId(1), first.as_slice()), (SaveId(2), second)])
                .unwrap()
        };
        let valid = make(source.clone(), &second);
        assert_eq!(valid.verified_save_household_count(0, 1, &first), Some(2));
        assert_eq!(valid.verified_save_household_count(1, 2, &second), Some(2));
        assert_eq!(valid.verified_save_household_count(1, 1, &first), None);
        assert_eq!(valid.verified_save_household_count(1, 2, &foreign), None);
        let conflicting = make(source.clone(), &foreign);
        assert_eq!(conflicting.verified_save_household_count(0, 1, &first), None);
        let mut subset = source;
        subset.sim_ids.truncate(1);
        let records = vec![first.clone()];
        let reopened = ProjectDraft::recover_save_revision(subset, records.clone(), records, 0).unwrap();
        assert_eq!(reopened.verified_save_household_count(0, 1, &first), None);
    }
}

impl ProjectDraft {
    pub fn from_project(project: &TrayProject) -> Result<Self> {
        let reopened = reopen_project(&project.directory)?;
        if reopened.manifest_sha256() != project.manifest_sha256()
            || reopened.documents.len() != project.documents.len()
            || reopened.manifest.files.iter().any(|f| {
                !project
                    .documents
                    .iter()
                    .any(|d| d.filename == f.filename && d.sha256 == f.sha256)
            })
        {
            return Err(TrayError::Conflict(
                "Project changed before draft creation".into(),
            ));
        }
        if reopened
            .documents
            .iter()
            .filter(|d| matches!(d.summary, DocumentSummary::Household(_)))
            .count()
            != 1
        {
            return Err(invalid("Select exactly one native household to edit"));
        }
        let parent_manifest_sha256 = reopened.manifest_sha256().to_owned();
        let revision = reopened
            .manifest
            .draft
            .as_ref()
            .map(|d| d.revision)
            .unwrap_or(0);
        // Resolve every supported outfit before exposing an editable draft.
        let locations = located_slots(&reopened.documents)?.into();
        Ok(Self {
            locations,
            documents: reopened.documents.clone(),
            source: DraftSource::Tray(reopened),
            revision,
            undo: Vec::new(),
            redo: Vec::new(),
            parent_manifest_sha256,
        })
    }
    pub(crate) fn from_save<'a>(
        source: SaveDraftSource,
        native_sims: impl IntoIterator<Item = (SaveId, &'a [u8])>,
    ) -> Result<Self> {
        let mut sims = Vec::new();
        let mut locations = Vec::new();
        for (id, bytes) in native_sims {
            let index = sims.len();
            locate_sim_slots(&mut locations, index, index, bytes, bytes)?;
            let bytes: Arc<[u8]> = Arc::from(bytes);
            sims.push(DraftSim {
                id,
                original: bytes.clone(),
                current: bytes,
            });
        }
        // This constructor is reached by SaveDocument::import_draft. Only a
        // native HouseholdData selection supplies the complete stored roster.
        let verified_household = source.household_id.is_some_and(|household| {
            household.0 != 0
                && !sims.is_empty()
                && source.sim_ids.iter().copied().eq(sims.iter().map(|member| member.id))
                && sims.iter().all(|member| {
                    fields(&member.original).is_ok_and(|record| {
                        number(&record, 4, 1).ok().flatten() == Some(household.0)
                    })
                })
        });
        let parent_manifest_sha256 = source.revision.clone();
        Ok(Self {
            source: DraftSource::Save { source, sims, verified_household },
            documents: Vec::new(),
            locations: locations.into(),
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            parent_manifest_sha256,
        })
    }
    pub fn save_source(&self) -> Option<&SaveDraftSource> {
        match &self.source {
            DraftSource::Tray(_) | DraftSource::Live { .. } | DraftSource::Snapshot { .. } => None,
            DraftSource::Save { source, .. } => Some(source),
        }
    }

    /// Count the freshly imported native household roster if it still contains
    /// the exact selected SimData. A recovered archive stores selected Sims and
    /// can lack independent proof that its selection was the full roster.
    pub fn verified_save_household_count(
        &self, sim_index: usize, sim_id: u64, current_record: &[u8],
    ) -> Option<u32> {
        let DraftSource::Save { sims, verified_household: true, .. } = &self.source else {
            return None;
        };
        let member = sims.get(sim_index)?;
        if member.id.0 != sim_id || member.current.as_ref() != current_record {
            return None;
        }
        u32::try_from(sims.len()).ok()
    }

    /// The originating game-owned capture, with no authority over its save.
    pub fn live_source(&self) -> Option<&LiveDraftSource> {
        match &self.source {
            DraftSource::Live { source, .. } => Some(source),
            _ => None,
        }
    }

    pub fn original_live_sim(&self) -> Option<&[u8]> {
        match &self.source {
            DraftSource::Live { sim, .. } => Some(&sim.original),
            _ => None,
        }
    }

    /// Name and identity read directly from the pinned native capture.
    pub fn live_sim_metadata(&self) -> Result<Option<SimMetadata>> {
        self.original_live_sim().map(|raw| parse_sim(raw, false)).transpose()
    }

    /// Complete raw bytes are immutable. This source has no accepted history,
    /// game owner, runtime generation, save path, or publish authority.
    pub fn from_snapshot(source: NativeSnapshotSource, native: Vec<u8>) -> Result<Self> {
        source.verify(&native)?;
        if parse_sim(&native, false)?.sim_id != Some(source.sim_id.0) {
            return Err(invalid("Native snapshot Sim identity differs from its bytes"));
        }
        crate::appearance::parse_sim_appearance(0, &native)?;
        let mut locations = Vec::new();
        locate_sim_slots(&mut locations, 0, 0, &native, &native)?;
        let native: Arc<[u8]> = native.into();
        let sim = DraftSim { id: source.sim_id, original: native.clone(), current: native };
        Ok(Self { parent_manifest_sha256: source.receipt_sha256.clone(),
            source: DraftSource::Snapshot { source, sim }, documents: Vec::new(),
            locations: locations.into(), revision: 0, undo: Vec::new(), redo: Vec::new() })
    }
    pub fn snapshot_source(&self) -> Option<&NativeSnapshotSource> {
        match &self.source { DraftSource::Snapshot { source, .. } => Some(source), _ => None }
    }
    pub fn snapshot_sim_metadata(&self) -> Result<Option<SimMetadata>> {
        match &self.source { DraftSource::Snapshot { sim, .. } => parse_sim(&sim.original, false).map(Some), _ => Ok(None) }
    }
    pub fn original_snapshot_sim(&self) -> Option<&[u8]> {
        match &self.source { DraftSource::Snapshot { sim, .. } => Some(&sim.original), _ => None }
    }

    /// One-record view for portrait and UI projection only. This intentionally
    /// supplies no history, session, export target or mutation capability.
    pub fn standalone_metadata(&self) -> Result<Option<SimMetadata>> {
        match &self.source {
            DraftSource::Snapshot { .. } => self.snapshot_sim_metadata(),
            _ => self.live_sim_metadata(),
        }
    }

    pub fn from_live(source: LiveDraftSource, native: Vec<u8>) -> Result<Self> {
        Self::build_live_revision(source, native, None, 0)
    }

    /// Recover a native revision retained by the independent archive. The
    /// immutable capture supplies the only provenance for the current bytes.
    pub fn recover_live_revision(
        source: LiveDraftSource,
        original: Vec<u8>,
        current: Vec<u8>,
        revision: u64,
    ) -> Result<Self> {
        Self::build_live_revision(source, original, Some(current), revision)
    }

    fn build_live_revision(
        source: LiveDraftSource,
        original: Vec<u8>,
        current: Option<Vec<u8>>,
        revision: u64,
    ) -> Result<Self> {
        source.verify_original(&original)?;
        let metadata = parse_sim(&original, false)?;
        if metadata.sim_id != Some(source.sim_id.0) {
            return Err(invalid("The original Live record does not own this Sim"));
        }
        crate::appearance::parse_sim_appearance(0, &original)?;
        let original: Arc<[u8]> = original.into();
        let current = match current {
            Some(bytes) if bytes.as_slice() != original.as_ref() => {
                if revision == 0 {
                    return Err(invalid("A changed Live capture requires a nonzero draft revision"));
                }
                crate::part_edit::verify_live_appearance_replacement(&original, &bytes)?;
                bytes.into()
            }
            _ => original.clone(),
        };
        let mut locations = Vec::new();
        locate_sim_slots(&mut locations, 0, 0, &current, &current)?;
        let sim = DraftSim { id: source.sim_id, original, current };
        Ok(Self {
            parent_manifest_sha256: source.native_sha256.clone(),
            source: DraftSource::Live { source, sim },
            documents: Vec::new(),
            locations: locations.into(),
            revision,
            undo: Vec::new(),
            redo: Vec::new(),
        })
    }

    /// The verified Tray snapshot and its original source pins, independent of edits.
    pub fn tray_archive_source(&self) -> Option<&TrayProject> {
        self.tray_source().ok()
    }

    /// Original selected Save SimData in the same order as native_sims().
    pub fn original_save_sims(&self) -> Option<Vec<&[u8]>> {
        let DraftSource::Save { sims, .. } = &self.source else {
            return None;
        };
        Some(sims.iter().map(|sim| sim.original.as_ref()).collect())
    }

    /// Reconstruct an archived Save draft without opening the source save.
    /// Publishing still checks the exact archived source revision and writes a new copy.
    pub fn recover_save_revision(
        source: SaveDraftSource,
        originals: Vec<Vec<u8>>,
        current: Vec<Vec<u8>>,
        revision: u64,
    ) -> Result<Self> {
        if !source.path.is_absolute() || !archive_digest(&source.revision)
            || source.sim_ids.is_empty() || originals.len() != source.sim_ids.len()
            || current.len() != source.sim_ids.len()
        {
            return Err(invalid("Archived save selection or source revision differs"));
        }
        let mut ids = BTreeSet::new();
        let mut locations = Vec::new();
        let mut sims = Vec::with_capacity(current.len());
        for (index, ((id, original), current)) in source.sim_ids.iter().copied()
            .zip(originals).zip(current).enumerate()
        {
            if id.0 == 0 || !ids.insert(id) || original.len() as u64 > MAX_FILE_BYTES
                || current.len() as u64 > MAX_FILE_BYTES
                || number(&fields(&original)?, 1, 1)? != Some(id.0)
                || number(&fields(&current)?, 1, 1)? != Some(id.0)
            {
                return Err(invalid("Archived native Save Sim identity differs"));
            }
            locate_sim_slots(&mut locations, index, index, &current, &current)?;
            let original: Arc<[u8]> = original.into();
            let current = if original.as_ref() == current.as_slice() { original.clone() } else { current.into() };
            sims.push(DraftSim { id, original, current });
        }
        Ok(Self {
            parent_manifest_sha256: source.revision.clone(),
            source: DraftSource::Save { source, sims, verified_household: false },
            documents: Vec::new(),
            locations: locations.into(),
            revision,
            undo: Vec::new(),
            redo: Vec::new(),
        })
    }

    /// Reconstruct the exact archived Tray documents without reopening a changed
    /// project. The original manifest and native-file pins still govern save-as.
    pub fn recover_tray_revision(
        directory: PathBuf,
        manifest: ProjectManifest,
        manifest_sha256: String,
        originals: Vec<TrayDocument>,
        documents: Vec<TrayDocument>,
        revision: u64,
    ) -> Result<Self> {
        if !directory.is_absolute() || !archive_digest(&manifest_sha256)
            || !(manifest.schema == 1 || manifest.schema == 2) || manifest.native_editing_qualified
            || manifest.files.len() != originals.len() || originals.len() != documents.len()
            || (manifest.schema == 2 && !manifest.draft.as_ref().is_some_and(|draft| {
                draft.schema_evidence_id == DRAFT_SCHEMA_EVIDENCE_ID
                    && !draft.native_game_acceptance_verified && draft.revision <= revision
            }))
        {
            return Err(invalid("Archived Tray project identity or schema differs"));
        }
        let mut filenames = BTreeSet::new();
        let mut households = 0;
        let mut metadata = 0;
        for ((file, baseline), current) in manifest.files.iter().zip(&originals).zip(&documents) {
            if !filenames.insert(file.filename.to_ascii_lowercase())
                || file.filename != baseline.filename || file.filename != current.filename
                || file.sha256 != baseline.sha256 || file.size != baseline.bytes().len() as u64
                || !file.original_path.is_absolute()
                || file.original_sha256.is_some() != file.original_size.is_some()
                || (manifest.schema == 2 && file.original_sha256.is_none())
                || file.original_sha256.as_deref().is_some_and(|value| !archive_digest(value))
                || file.original_size.is_some_and(|size| size == 0 || size > MAX_FILE_BYTES)
            {
                return Err(invalid("Archived Tray native inventory differs"));
            }
            match (&baseline.summary, &current.summary) {
                (DocumentSummary::Household(before), DocumentSummary::Household(after)) => {
                    households += 1;
                    if before.family_id != after.family_id
                        || before.sims.iter().map(|sim| sim.sim_id).ne(after.sims.iter().map(|sim| sim.sim_id))
                    {
                        return Err(invalid("Archived Tray household or Sim identity differs"));
                    }
                }
                _ if baseline.bytes() != current.bytes() => {
                    return Err(invalid("Archived Tray companion document changed"));
                }
                (DocumentSummary::Metadata(_), DocumentSummary::Metadata(_))
                    if baseline.filename == manifest.metadata_filename => metadata += 1,
                (DocumentSummary::Metadata(_), _) => {
                    return Err(invalid("Archived Tray metadata identity differs"));
                }
                _ => {}
            }
        }
        if households != 1 || metadata != 1 {
            return Err(invalid("Archived Tray project must contain one exact household"));
        }
        let locations = located_slots(&documents)?.into();
        Ok(Self {
            source: DraftSource::Tray(TrayProject {
                directory, manifest, documents: originals, manifest_sha256: manifest_sha256.clone(),
            }),
            documents,
            locations,
            revision,
            undo: Vec::new(),
            redo: Vec::new(),
            parent_manifest_sha256: manifest_sha256,
        })
    }
    /// Exact SimData bytes in the editor's selected Sim order.
    pub fn native_sims(&self) -> Result<Vec<&[u8]>> {
        if let Some(sims) = self.source.native_records() {
            return Ok(sims.iter().map(|sim| sim.current.as_ref()).collect());
        }
        let mut result = Vec::new();
        for document in &self.documents {
            if matches!(document.summary, DocumentSummary::Household(_)) {
                result.extend(document.native_sims()?);
            }
        }
        Ok(result)
    }
    pub(crate) fn save_changes(&self) -> Result<(&SaveDraftSource, Vec<(SaveId, &[u8])>)> {
        let DraftSource::Save { source, sims, .. } = &self.source else {
            return Err(invalid("Select a save-backed project"));
        };
        let changed = sims
            .iter()
            .filter(|sim| sim.current != sim.original)
            .map(|sim| (sim.id, sim.current.as_ref()))
            .collect();
        Ok((source, changed))
    }
    pub(crate) fn save_sim(&self, id: SaveId) -> Result<(usize, &[u8])> {
        let DraftSource::Save { sims, .. } = &self.source else {
            return Err(invalid("Select a save-backed project"));
        };
        sims.iter()
            .enumerate()
            .find(|(_, sim)| sim.id == id)
            .map(|(index, sim)| (index, sim.current.as_ref()))
            .ok_or_else(|| invalid(format!("Sim {id} is outside this draft selection")))
    }
    fn tray_source(&self) -> Result<&TrayProject> {
        match &self.source {
            DraftSource::Tray(source) => Ok(source),
            DraftSource::Save { .. } => Err(invalid(
                "Use save-copy publication for this save-backed draft",
            )),
            DraftSource::Live { .. } | DraftSource::Snapshot { .. } => Err(invalid(
                "Publish this standalone Live draft as a .casdraft copy",
            )),
        }
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn slots(&self) -> Result<Vec<OutfitSlot>> {
        Ok(self.slot_view().cloned().collect())
    }
    /// Current immutable revision, in native Sim, form, outfit and part order.
    pub fn slot_view(&self) -> impl ExactSizeIterator<Item = &OutfitSlot> {
        self.locations.iter().map(|location| &location.slot)
    }
    pub fn slot_at(&self, index: usize) -> Option<&OutfitSlot> {
        self.locations.get(index).map(|location| &location.slot)
    }
    pub fn documents(&self) -> &[TrayDocument] {
        &self.documents
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    pub fn is_changed(&self) -> bool {
        if let Some(sims) = self.source.native_records() {
            return sims.iter().any(|sim| sim.current != sim.original);
        }
        let DraftSource::Tray(source) = &self.source else {
            unreachable!()
        };
        self.documents.iter().any(|d| {
            source
                .documents
                .iter()
                .any(|s| s.filename == d.filename && s.sha256 != d.sha256)
        })
    }
    /// Copy one selected part between Sims or forms. Both slots must still belong to this draft.
    pub fn copy_outfit_part(
        &mut self,
        expected_revision: u64,
        source_slot: &OutfitSlot,
        target_slot: &OutfitSlot,
    ) -> Result<()> {
        self.require_revision(expected_revision)?;
        if !self
            .locations
            .iter()
            .any(|location| &location.slot == source_slot)
        {
            return Err(TrayError::Conflict(
                "Copy source outfit slot changed; refresh the selection".into(),
            ));
        }
        self.apply_slot(
            expected_revision,
            target_slot,
            source_slot.part_id,
            source_slot.body_type,
        )
    }
    /// Copy a compatible part from an independently opened project tab.
    pub fn copy_outfit_part_from(
        &mut self,
        expected_revision: u64,
        target_slot: &OutfitSlot,
        source: &Self,
        source_revision: u64,
        source_slot: &OutfitSlot,
    ) -> Result<()> {
        source.require_revision(source_revision)?;
        if !source
            .locations
            .iter()
            .any(|location| &location.slot == source_slot)
        {
            return Err(TrayError::Conflict(
                "Copy source outfit slot changed; refresh the selection".into(),
            ));
        }
        self.apply_slot(
            expected_revision,
            target_slot,
            source_slot.part_id,
            source_slot.body_type,
        )
    }
    pub fn apply_slot(
        &mut self,
        expected_revision: u64,
        slot: &OutfitSlot,
        new_part_id: u64,
        selected_body_type: u32,
    ) -> Result<()> {
        self.require_revision(expected_revision)?;
        if new_part_id == 0 || selected_body_type != slot.body_type {
            return Err(invalid(
                "Selected CASP must have a nonzero ID and the exact existing body type",
            ));
        }
        let found = self
            .locations
            .iter()
            .find(|s| &s.slot == slot)
            .ok_or_else(|| {
                TrayError::Conflict(
                    "Outfit slot or source Sim hash changed; refresh before applying".into(),
                )
            })?;
        if new_part_id == slot.part_id {
            return Ok(());
        }
        let change = Change {
            document_index: found.document_index,
            offset: found.offset,
            before: slot.part_id.to_le_bytes().to_vec(),
            after: new_part_id.to_le_bytes().to_vec(),
            schema_evidence_id: DRAFT_SCHEMA_EVIDENCE_ID,
        };
        self.commit_changes(vec![change])
    }
    pub fn undo(&mut self, expected_revision: u64) -> Result<()> {
        self.require_revision(expected_revision)?;
        let change = self
            .undo
            .last()
            .cloned()
            .ok_or_else(|| invalid("Nothing to undo"))?;
        self.replace(&change, true)?;
        self.undo.pop();
        self.redo.push(change);
        self.advance_revision()
    }
    pub fn redo(&mut self, expected_revision: u64) -> Result<()> {
        self.require_revision(expected_revision)?;
        let change = self
            .redo
            .last()
            .cloned()
            .ok_or_else(|| invalid("Nothing to redo"))?;
        self.replace(&change, false)?;
        self.redo.pop();
        self.undo.push(change);
        self.advance_revision()
    }
    pub(crate) fn require_revision(&self, expected: u64) -> Result<()> {
        if self.snapshot_source().is_some() { return Err(invalid("Native observations are read-only; a fresh exact owner is required for editing")); }
        if expected != self.revision {
            return Err(TrayError::Conflict(
                "Draft revision changed; refresh the selection".into(),
            ));
        }
        if self.revision == u64::MAX {
            return Err(invalid("Draft revision exhausted"));
        }
        Ok(())
    }
    fn advance_revision(&mut self) -> Result<()> {
        self.revision = self
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("Draft revision exhausted"))?;
        Ok(())
    }
    fn document_bytes(&self, index: usize) -> Result<&[u8]> {
        match self.source.native_records() {
            None => self.documents.get(index).map(TrayDocument::bytes),
            Some(sims) => sims.get(index).map(|sim| sim.current.as_ref()),
        }
        .ok_or_else(|| invalid("Draft document absent"))
    }
    fn sim_bytes_for_slot(&self, located: &LocatedSlot) -> Result<&[u8]> {
        match &self.source {
            DraftSource::Tray(_) => self.documents[located.document_index]
                .native_sims()?
                .get(located.slot.sim_index)
                .copied()
                .ok_or_else(|| invalid("Native Sim absent")),
            DraftSource::Save { .. } | DraftSource::Live { .. } | DraftSource::Snapshot { .. } => self.document_bytes(located.document_index),
        }
    }
    pub(crate) fn update_document(
        &mut self,
        document_index: usize,
        updated: &[u8],
        evidence: &'static str,
    ) -> Result<()> {
        let changes = self
            .document_change(document_index, updated, evidence)?
            .into_iter()
            .collect();
        self.commit_changes(changes)
    }

    pub(crate) fn update_native_sims(
        &mut self,
        updates: BTreeMap<usize, Vec<u8>>,
        evidence: &'static str,
    ) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut changes = Vec::new();
        match &self.source {
            DraftSource::Tray(_) => {
                let (index, document) = self
                    .documents
                    .iter()
                    .enumerate()
                    .find(|(_, document)| matches!(document.summary, DocumentSummary::Household(_)))
                    .ok_or_else(|| invalid("Native household document absent"))?;
                let updated = color::replace_household_sims(document, &updates)?;
                changes.extend(self.document_change(index, &updated, evidence)?);
            }
            DraftSource::Save { .. } | DraftSource::Live { .. } | DraftSource::Snapshot { .. } => {
                for (index, updated) in updates {
                    changes.extend(self.document_change(index, &updated, evidence)?);
                }
            }
        }
        self.commit_changes(changes)
    }

    fn document_change(
        &self,
        document_index: usize,
        updated: &[u8],
        evidence: &'static str,
    ) -> Result<Option<Change>> {
        let before = self.document_bytes(document_index)?;
        if before == updated {
            return Ok(None);
        }
        let prefix = before
            .iter()
            .zip(updated)
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = before[prefix..]
            .iter()
            .rev()
            .zip(updated[prefix..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        Ok(Some(Change {
            document_index,
            offset: prefix,
            before: before[prefix..before.len() - suffix].to_vec(),
            after: updated[prefix..updated.len() - suffix].to_vec(),
            schema_evidence_id: evidence,
        }))
    }

    fn commit_changes(&mut self, changes: Vec<Change>) -> Result<()> {
        if self.snapshot_source().is_some() { return Err(invalid("Native observations are read-only")); }
        if changes.is_empty() {
            return Ok(());
        }
        let history_bytes = self
            .undo
            .iter()
            .flat_map(|entry| entry.iter())
            .chain(&changes)
            .map(|entry| entry.before.len() + entry.after.len())
            .try_fold(0_usize, usize::checked_add)
            .ok_or_else(|| invalid("Draft history byte overflow"))?;
        if history_bytes > 128 * 1024 * 1024 {
            return Err(invalid(
                "Draft undo budget reached; save-as a new project revision before further edits",
            ));
        }
        self.replace(&changes, false)?;
        self.undo.push(changes.into());
        self.redo.clear();
        self.advance_revision()
    }

    fn patched_document(&self, change: &Change, undo: bool) -> Result<Vec<u8>> {
        let raw = self.document_bytes(change.document_index)?;
        let (expected, replacement) = if undo {
            (&change.after, &change.before)
        } else {
            (&change.before, &change.after)
        };
        let end = change
            .offset
            .checked_add(expected.len())
            .ok_or_else(|| invalid("Draft patch extent overflow"))?;
        if raw.get(change.offset..end) != Some(expected.as_slice()) {
            return Err(TrayError::Conflict(
                "Selected native bytes no longer match their expected value".into(),
            ));
        }
        let mut bytes = raw.to_vec();
        bytes.splice(change.offset..end, replacement.iter().copied());
        Ok(bytes)
    }

    fn replace(&mut self, changes: &[Change], undo: bool) -> Result<()> {
        let mut replacements = BTreeMap::new();
        for change in changes {
            let bytes = self.patched_document(change, undo)?;
            if replacements.insert(change.document_index, bytes).is_some() {
                return Err(invalid(
                    "Draft transaction contains overlapping document updates",
                ));
            }
        }
        let live = matches!(self.source, DraftSource::Live { .. });
        if let Some(sims) = self.source.native_records_mut() {
            let mut locations = Vec::with_capacity(self.locations.len());
            let mut cursor = 0;
            for (&index, bytes) in &replacements {
                if number(&fields(bytes)?, 1, 1)?.map(SaveId) != Some(sims[index].id) {
                    return Err(invalid("A native draft edit changed the selected Sim ID"));
                }
                if live {
                    crate::part_edit::verify_live_appearance_replacement(&sims[index].current, bytes)?;
                }
                let start = self
                    .locations
                    .partition_point(|slot| slot.document_index < index);
                let end = self
                    .locations
                    .partition_point(|slot| slot.document_index <= index);
                locations.extend_from_slice(&self.locations[cursor..start]);
                locate_sim_slots(&mut locations, index, index, bytes, bytes)?;
                cursor = end;
            }
            locations.extend_from_slice(&self.locations[cursor..]);
            self.locations = locations.into();
            for (index, bytes) in replacements {
                sims[index].current = bytes.into();
            }
            return Ok(());
        }
        let updated = replacements
            .into_iter()
            .map(|(index, bytes)| {
                Ok((
                    index,
                    TrayDocument::from_bytes(&self.documents[index].filename, bytes)?,
                ))
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let locations = located_slots(
            self.documents
                .iter()
                .enumerate()
                .map(|(index, current)| updated.get(&index).unwrap_or(current)),
        )?;
        self.locations = locations.into();
        for (index, document) in updated {
            self.documents[index] = document;
        }
        Ok(())
    }
    fn verify_sources(&self) -> Result<()> {
        let source = self.tray_source()?;
        if sha256(&read_stable(&source.directory.join(PROJECT_MANIFEST))?)
            != self.parent_manifest_sha256
        {
            return Err(TrayError::Conflict(
                "Parent project manifest changed".into(),
            ));
        }
        let reopened = reopen_project(&source.directory)?;
        if reopened.documents.iter().any(|d| {
            !source
                .documents
                .iter()
                .any(|s| s.filename == d.filename && s.sha256 == d.sha256)
        }) {
            return Err(TrayError::Conflict(
                "Parent project native files changed".into(),
            ));
        }
        if !source.check_source_conflicts().is_empty() {
            return Err(TrayError::Conflict(
                "Original Tray source changed; save-as requires conflict review".into(),
            ));
        }
        Ok(())
    }
    pub fn save_as(&self, destination: &Path) -> Result<TrayProject> {
        self.save_as_with_progress(destination, |_| true)
    }
    pub fn save_as_with_progress(
        &self,
        destination: &Path,
        mut progress: impl FnMut(SnapshotProgress) -> bool,
    ) -> Result<TrayProject> {
        let source = self.tray_source()?;
        let total_files = self.documents.len();
        if !progress(SnapshotProgress {
            stage: SnapshotStage::ReadingOriginal,
            files_completed: 0,
            total_files,
            bytes_copied: 0,
            total_bytes: None,
        }) {
            return Err(TrayError::Cancelled);
        }
        self.verify_sources()?;
        let destination = external_destination(destination)?;
        if destination.starts_with(&source.directory) {
            return Err(invalid("Save the draft in a new sibling project directory"));
        }
        for f in &source.manifest.files {
            if destination.starts_with(f.original_path.parent().unwrap_or(&f.original_path)) {
                return Err(invalid(
                    "Draft destination must be outside original source library",
                ));
            }
        }
        let mut manifest = source.manifest.clone();
        manifest.schema = 2;
        manifest.draft = Some(DraftProvenance {
            schema_evidence_id: DRAFT_SCHEMA_EVIDENCE_ID.into(),
            revision: self.revision,
            parent_manifest_sha256: self.parent_manifest_sha256.clone(),
            native_game_acceptance_verified: false,
            operation_schema_evidence_ids: {
                let mut ids = source
                    .manifest
                    .draft
                    .as_ref()
                    .map(|d| d.operation_schema_evidence_ids.clone())
                    .unwrap_or_default();
                for change in self.undo.iter().flat_map(|operation| operation.iter()) {
                    if !ids.iter().any(|id| id == change.schema_evidence_id) {
                        ids.push(change.schema_evidence_id.into());
                    }
                }
                ids
            },
        });
        let mut total = 0;
        for f in &mut manifest.files {
            let doc = self
                .documents
                .iter()
                .find(|d| d.filename == f.filename)
                .ok_or_else(|| invalid("Draft file inventory differs"))?;
            f.original_sha256 = Some(f.original_sha256.as_ref().unwrap_or(&f.sha256).clone());
            f.original_size = Some(f.original_size.unwrap_or(f.size));
            f.sha256 = doc.sha256.clone();
            f.size = doc.bytes().len() as u64;
            total += f.size;
        }
        if total > MAX_PROJECT_BYTES {
            return Err(invalid("Draft exceeds snapshot byte limit"));
        }
        fs::create_dir(&destination)?;
        write_new(
            &destination.join("SNAPSHOT_INCOMPLETE"),
            b"Draft save-as is incomplete. Original and parent files are untouched.\n",
        )?;
        fs::create_dir(destination.join("native"))?;
        if !progress(SnapshotProgress {
            stage: SnapshotStage::SnapshotPrepared,
            files_completed: 0,
            total_files,
            bytes_copied: 0,
            total_bytes: Some(total),
        }) {
            return Err(TrayError::Cancelled);
        }
        let mut bytes_copied = 0;
        for (index, doc) in self.documents.iter().enumerate() {
            write_new(&destination.join("native").join(&doc.filename), doc.bytes())?;
            bytes_copied += doc.bytes().len() as u64;
            if !progress(SnapshotProgress {
                stage: SnapshotStage::CopyWritten,
                files_completed: index + 1,
                total_files,
                bytes_copied,
                total_bytes: Some(total),
            }) {
                return Err(TrayError::Cancelled);
            }
        }
        self.verify_sources()?;
        if !progress(SnapshotProgress {
            stage: SnapshotStage::SourceRevalidated,
            files_completed: total_files,
            total_files,
            bytes_copied,
            total_bytes: Some(total),
        }) {
            return Err(TrayError::Cancelled);
        }
        if !progress(SnapshotProgress {
            stage: SnapshotStage::ReadyToCommit,
            files_completed: total_files,
            total_files,
            bytes_copied,
            total_bytes: Some(total),
        }) {
            return Err(TrayError::Cancelled);
        }
        write_new(
            &destination.join(PROJECT_MANIFEST),
            &serde_json::to_vec_pretty(&manifest).map_err(|e| invalid(e.to_string()))?,
        )?;
        let reopened = load_project(&destination, true)?;
        self.verify_sources()?;
        fs::remove_file(destination.join("SNAPSHOT_INCOMPLETE"))?;
        Ok(reopened)
    }
}

fn archive_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn repeated_uint(raw: &[u8], maximum: u64) -> Result<Vec<u64>> {
    let mut result = Vec::new();
    for f in fields(raw)?.iter().filter(|f| f.number == 1) {
        match f.wire {
            0 => result.push(f.integer.unwrap()),
            2 => {
                let mut at = 0;
                while at < f.value.len() {
                    result.push(varint(f.value, &mut at)?);
                    if result.len() > MAX_FIELDS {
                        return Err(invalid("Outfit parallel array exceeds limit"));
                    }
                }
            }
            _ => return Err(invalid("Outfit parallel array changed wire type")),
        }
    }
    if result.iter().any(|&n| n > maximum) {
        return Err(invalid("Outfit parallel array value exceeds schema range"));
    }
    Ok(result)
}
fn located_slots<'a>(
    documents: impl IntoIterator<Item = &'a TrayDocument>,
) -> Result<Vec<LocatedSlot>> {
    let mut result = Vec::new();
    for (document_index, doc) in documents.into_iter().enumerate() {
        let DocumentSummary::Household(_) = &doc.summary else {
            continue;
        };
        for (sim_index, sim_raw) in doc.native_sims()?.into_iter().enumerate() {
            locate_sim_slots(&mut result, document_index, sim_index, doc.bytes(), sim_raw)?;
        }
    }
    Ok(result)
}

fn locate_sim_slots(
    result: &mut Vec<LocatedSlot>,
    document_index: usize,
    sim_index: usize,
    document: &[u8],
    sim_raw: &[u8],
) -> Result<()> {
    let mut sim_hash = None;
    let sim_fields = fields(sim_raw)?;
    let sim_id = number(&sim_fields, 1, 1)?.ok_or_else(|| invalid("Native Sim ID missing"))?;
    for (occult_form_index, list_raw) in outfit_lists(sim_raw)? {
        let listing = fields(list_raw)?;
        for (outfit_index, outfit_owner) in listing.iter().filter(|f| f.number == 1).enumerate() {
            let outfit = fields(outfit_owner.bytes()?)?;
            let outfit_id =
                number(&outfit, 1, 0)?.ok_or_else(|| invalid("Required outfit ID missing"))?;
            let category = number(&outfit, 2, 0)?.unwrap_or(0);
            let parts = unique(&outfit, 5)?
                .map(Field::bytes)
                .transpose()?
                .unwrap_or_default();
            let bodies = unique(&outfit, 7)?
                .map(Field::bytes)
                .transpose()?
                .unwrap_or_default();
            let body_types = repeated_uint(bodies, u32::MAX as u64)?;
            let mut entries = Vec::new();
            for f in fields(parts)?.iter().filter(|f| f.number == 1) {
                if !(f.wire == 1 || f.wire == 2) || f.value.len() % 8 != 0 {
                    return Err(invalid("Outfit IdList is not packed/unpacked fixed64"));
                }
                let base = (f.value.as_ptr() as usize)
                    .checked_sub(document.as_ptr() as usize)
                    .ok_or_else(|| invalid("Outfit source extent differs"))?;
                for (i, chunk) in f.value.chunks_exact(8).enumerate() {
                    entries.push((u64::from_le_bytes(chunk.try_into().unwrap()), base + i * 8));
                }
            }
            if entries.len() != body_types.len() {
                return Err(invalid("Outfit CASP and body-type arrays are not aligned"));
            }
            if let Some(shifts) = unique(&outfit, 12)? {
                let len = repeated_uint(shifts.bytes()?, u64::MAX)?.len();
                if len != 0 && len != entries.len() {
                    return Err(invalid("Outfit color-shift array is not aligned"));
                }
            }
            for (part_index, ((part_id, offset), body)) in
                entries.into_iter().zip(body_types).enumerate()
            {
                if offset
                    .checked_add(8)
                    .filter(|&end| end <= document.len())
                    .is_none()
                {
                    return Err(invalid("Outfit slot is outside native document"));
                }
                result.push(LocatedSlot {
                    document_index,
                    offset,
                    slot: OutfitSlot {
                        sim_index,
                        sim_id,
                        occult_form_index,
                        outfit_index,
                        outfit_id,
                        category,
                        part_index,
                        body_type: body as u32,
                        part_id,
                        native_sim_sha256: sim_hash.get_or_insert_with(|| sha256(sim_raw)).clone(),
                    },
                });
            }
        }
    }
    Ok(())
}
fn outfit_lists(sim_raw: &[u8]) -> Result<Vec<(Option<usize>, &[u8])>> {
    let f = fields(sim_raw)?;
    let mut out = vec![];
    if let Some(list) = unique(&f, 21)? {
        out.push((None, list.bytes()?));
    }
    if let Some(attrs) = unique(&f, 30)? {
        let af = fields(attrs.bytes()?)?;
        if let Some(tracker) = unique(&af, 17)? {
            let tf = fields(tracker.bytes()?)?;
            for (index, form) in tf.iter().filter(|f| f.number == 3).enumerate() {
                let ff = fields(form.bytes()?)?;
                if let Some(list) = unique(&ff, 21)? {
                    out.push((Some(index), list.bytes()?));
                }
            }
        }
    }
    Ok(out)
}
