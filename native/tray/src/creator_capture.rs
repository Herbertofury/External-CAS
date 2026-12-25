//! Read-only Creator Studio capture inventory and deterministic job planning.
//! A plan is not a rendered media pack. Rendering must revalidate the draft,
//! source providers, complete appearance, and render settings before execution.
use crate::{invalid, sha256, AppearanceForm, ProjectDraft, Result, SimAppearance};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureKind {
    Hero, Front, ThreeQuarter, Side, Back, Portrait, Transparent,
    StandingGif, StandingVideo, TurntableGif, TurntableVideo, CinematicVideo,
}

impl CaptureKind {
    pub const ALL: [Self; 12] = [
        Self::Hero, Self::Front, Self::ThreeQuarter, Self::Side, Self::Back,
        Self::Portrait, Self::Transparent, Self::StandingGif, Self::StandingVideo,
        Self::TurntableGif, Self::TurntableVideo, Self::CinematicVideo,
    ];

    pub fn filename(self) -> &'static str {
        match self {
            Self::Hero => "hero.png",
            Self::Front => "front.png",
            Self::ThreeQuarter => "three-quarter.png",
            Self::Side => "side.png",
            Self::Back => "back.png",
            Self::Portrait => "portrait.png",
            Self::Transparent => "transparent.png",
            Self::StandingGif => "standing.gif",
            Self::StandingVideo => "standing.mp4",
            Self::TurntableGif => "turntable.gif",
            Self::TurntableVideo => "turntable.mp4",
            Self::CinematicVideo => "cinematic.mp4",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureJob {
    pub kind: CaptureKind,
    /// Relative path only; the executor must choose an exclusive output root.
    pub relative_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookCapturePlan {
    pub occult_form_index: Option<usize>,
    pub occult_type: Option<u32>,
    pub form_sha256: String,
    pub outfit_index: usize,
    pub outfit_id: u64,
    pub category: Option<u32>,
    pub category_index: usize,
    pub outfit_sha256: String,
    pub jobs: Vec<CaptureJob>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmptyCaptureForm {
    pub occult_form_index: Option<usize>,
    pub occult_type: Option<u32>,
    pub form_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatorCapturePlan {
    pub sim_id: u64,
    pub sim_index: usize,
    pub base_sha256: String,
    pub occult_types: Option<u32>,
    pub current_occult_types: Option<u32>,
    pub occult_form_available: Option<bool>,
    /// All observed stored forms and outfits, not proof that all runtime forms
    /// (including generated forms) were discovered.
    pub looks: Vec<LookCapturePlan>,
    pub empty_forms: Vec<EmptyCaptureForm>,
}

/// Build all per-look outputs from one freshly parsed native appearance.
pub fn plan_creator_captures(sim: &SimAppearance) -> Result<CreatorCapturePlan> {
    if sim.base.occult_form_index.is_some() {
        return Err(invalid("Creator capture base must use base form identity"));
    }
    let mut plan = CreatorCapturePlan {
        sim_id: sim.sim_id,
        sim_index: sim.sim_index,
        base_sha256: sim.base.native.sha256.clone(),
        occult_types: sim.occult_types,
        current_occult_types: sim.current_occult_types,
        occult_form_available: sim.occult_form_available,
        looks: Vec::new(),
        empty_forms: Vec::new(),
    };
    let mut form_ids = BTreeSet::new();
    for form in std::iter::once(&sim.base).chain(&sim.occult_forms) {
        if !form_ids.insert(form.occult_form_index) {
            return Err(invalid("Duplicate creator capture form index"));
        }
        append_form(sim.sim_id, form, &mut plan)?;
    }
    Ok(plan)
}

fn append_form(sim_id: u64, form: &AppearanceForm, plan: &mut CreatorCapturePlan) -> Result<()> {
    if sha256(&form.native.bytes) != form.native.sha256 {
        return Err(invalid("Stale creator capture form source"));
    }
    let form_dir = match form.occult_form_index {
        None => "base".to_owned(),
        Some(index) => format!("occult-{index}"),
    };
    if form.outfits.is_empty() {
        plan.empty_forms.push(EmptyCaptureForm {
            occult_form_index: form.occult_form_index,
            occult_type: form.occult_type,
            form_sha256: form.native.sha256.clone(),
        });
    }
    let mut outfit_indexes = BTreeSet::new();
    for outfit in &form.outfits {
        if !outfit_indexes.insert(outfit.outfit_index) {
            return Err(invalid("Duplicate creator capture outfit index"));
        }
        if sha256(&outfit.native.bytes) != outfit.native.sha256 {
            return Err(invalid("Stale creator capture outfit source"));
        }
        let category = match outfit.category {
            Some(value) => value.to_string(),
            None => "unknown".to_owned(),
        };
        let directory = format!(
            "sim-{sim_id:016x}/{form_dir}/category-{category}-slot-{}-outfit-{}",
            outfit.category_index, outfit.outfit_index
        );
        let jobs = CaptureKind::ALL.into_iter().map(|kind| CaptureJob {
            kind,
            relative_path: format!("{directory}/{}", kind.filename()),
        }).collect();
        plan.looks.push(LookCapturePlan {
            occult_form_index: form.occult_form_index,
            occult_type: form.occult_type,
            form_sha256: form.native.sha256.clone(),
            outfit_index: outfit.outfit_index,
            outfit_id: outfit.outfit_id,
            category: outfit.category,
            category_index: outfit.category_index,
            outfit_sha256: outfit.native.sha256.clone(),
            jobs,
        });
    }
    Ok(())
}

impl ProjectDraft {
    /// Read the current draft rather than relying on a stale UI selection.
    /// Caller must additionally pin and verify the actual draft revision and
    /// installed resource providers before executing any capture jobs.
    pub fn creator_capture_plan(&self, sim_id: u64) -> Result<CreatorCapturePlan> {
        let appearances = self.appearance()?;
        let mut matching = appearances.iter().filter(|sim| sim.sim_id == sim_id);
        let sim = matching.next().ok_or_else(|| invalid("Creator capture Sim not found"))?;
        if matching.next().is_some() {
            return Err(invalid("Ambiguous creator capture Sim identity"));
        }
        plan_creator_captures(sim)
    }
}

/// Phase in turns for an orbit with exactly N frames, excluding the duplicate
/// 360-degree endpoint. Integer frame identity is retained by the caller.
pub fn turntable_phase(frame_index: u32, frame_count: u32) -> Result<f64> {
    if frame_count < 2 || frame_index >= frame_count {
        return Err(invalid("Invalid creator turntable frame"));
    }
    Ok(f64::from(frame_index) / f64::from(frame_count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NativeMessage, OutfitAppearance};

    fn native() -> NativeMessage {
        NativeMessage { bytes: vec![], sha256: sha256(&[]), fields: vec![] }
    }

    fn outfit(index: usize, category: Option<u32>, category_index: usize) -> OutfitAppearance {
        OutfitAppearance {
            outfit_index: index, outfit_id: index as u64 + 1,
            category, category_index, parts: vec![], native: native(),
        }
    }

    fn form(index: Option<usize>, outfits: Vec<OutfitAppearance>) -> AppearanceForm {
        AppearanceForm {
            occult_form_index: index, occult_type: index.map(|_| 123),
            skin_tone: None, skin_tone_value_shift: None, physique: None,
            facial: None, genetics: None, outfits, current_outfit_match: None,
            native: native(),
        }
    }

    fn sim() -> SimAppearance {
        SimAppearance {
            sim_index: 0, sim_id: 42, gender: None, age: None, extended_species: None,
            current_outfit_category: None, current_outfit_index: None, custom_texture: None,
            pelt_layers: None, occult_types: Some(123), current_occult_types: None,
            occult_form_available: Some(true),
            base: form(None, vec![outfit(0, Some(0), 0), outfit(1, Some(0), 1)]),
            occult_forms: vec![form(Some(0), vec![outfit(0, None, 0)]), form(Some(1), vec![])],
        }
    }

    #[test]
    fn every_stored_look_gets_distinct_complete_job_list() {
        let sim = sim();
        let plan = plan_creator_captures(&sim).unwrap();
        assert_eq!(plan.looks.len(), 3);
        assert_eq!(plan.empty_forms.len(), 1);
        assert_eq!(plan.empty_forms[0].occult_form_index, Some(1));
        assert_eq!(plan.looks[2].category, None);
        assert_eq!(plan.looks[2].occult_type, Some(123));
        let paths: BTreeSet<_> = plan.looks.iter().flat_map(|look| {
            assert_eq!(look.jobs.len(), CaptureKind::ALL.len());
            look.jobs.iter().map(|job| job.relative_path.as_str())
        }).collect();
        assert_eq!(paths.len(), 36);
        assert!(paths.iter().any(|path| path.contains("occult-0/category-unknown")));
        assert_eq!(plan_creator_captures(&sim).unwrap(), plan);
    }

    #[test]
    fn stale_source_or_ambiguous_identity_refused() {
        let mut value = sim();
        value.base.outfits[0].native.bytes.push(1);
        assert!(plan_creator_captures(&value).is_err());
        let mut value = sim();
        value.occult_forms[0].native.bytes.push(1);
        assert!(plan_creator_captures(&value).is_err());
        let mut value = sim();
        value.occult_forms[1].occult_form_index = Some(0);
        assert!(plan_creator_captures(&value).is_err());
        let mut value = sim();
        value.occult_forms[1].occult_form_index = None;
        assert!(plan_creator_captures(&value).is_err());
        let mut value = sim();
        value.base.outfits[1].outfit_index = 0;
        assert!(plan_creator_captures(&value).is_err());
    }

    #[test]
    fn orbit_excludes_duplicate_endpoint() {
        assert_eq!(turntable_phase(0, 360).unwrap(), 0.0);
        assert_eq!(turntable_phase(90, 360).unwrap(), 0.25);
        assert!(turntable_phase(359, 360).unwrap() < 1.0);
        assert!(turntable_phase(360, 360).is_err());
        assert!(turntable_phase(0, 0).is_err());
        assert!(turntable_phase(0, 1).is_err());
    }
}
