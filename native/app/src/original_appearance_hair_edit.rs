//! Independent, revision-pinned edits to stored hair, eyebrow and facial-hair
//! colors. Neither the original runtime linking mask nor the OutfitData
//! hairstyle-propagation Boolean is inferred or edited here.
//!
//! CASBodyType in installed movie 62ECC59A:00000000:89D13757C58C2E05,
//! ordinal 139, payload 356e7637b00b1fef55c7e62a646305404d453e5f3ecec2b7c7d8f723680b83ce,
//! establishes the three explicit body-type identities. The same movie's
//! ColorSwatchPanel obtains a separate runtime mask through CallGameService.

use external_cas_tray::{
    ProjectDraft,
    saves::{SaveFormSelector, SaveId},
    sculpt_edit::{
        SculptChange, SculptPatch, SculptPath, SculptValue, inspect_sculpt_fields,
        preview_sculpt_patch,
    },
    sha256,
};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum HairColorRegion {
    Head = 2,
    Eyebrows = 34,
    FacialHair = 28,
}

impl HairColorRegion {
    fn body_type(self) -> u32 {
        self as u32
    }

    pub(crate) fn from_body_type(body_type: u32) -> Option<Self> {
        [Self::Head, Self::Eyebrows, Self::FacialHair]
            .into_iter()
            .find(|region| region.body_type() == body_type)
    }
}

/// Exact part and prior color from the selected native outfit. A caller
/// chooses the packed replacement explicitly; other rows retain their bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HairColorEdit {
    pub(crate) region: HairColorRegion,
    pub(crate) part_index: usize,
    pub(crate) part_id: u64,
    pub(crate) previous: u64,
    pub(crate) replacement: u64,
}

/// Build one atomic SculptPatch for existing aligned hair-color lanes.
/// The target identity is checked against the current draft before
/// exposing a patch, and the ordinary sculpt apply path rechecks it at commit.
pub(crate) fn plan_independent_hair_colors(
    draft: &ProjectDraft,
    target: &external_cas_tray::part_edit::OutfitEditTarget,
    edits: &[HairColorEdit],
) -> Result<SculptPatch, String> {
    if edits.is_empty() {
        return Err("Select at least one stored hair-color field.".into());
    }
    let sims = draft.native_sims().map_err(|e| e.to_string())?;
    let raw = sims
        .get(target.sim_index)
        .ok_or("The selected Sim is absent.")?;
    let snapshot = inspect_sculpt_fields(raw, target.form.clone()).map_err(|e| e.to_string())?;
    if snapshot.target.sim_id.0 != target.sim_id
        || snapshot.target.sim_revision != target.expected_sim_sha256
    {
        return Err("The selected hair-color Sim revision changed.".into());
    }
    let mut appearances = draft.appearance().map_err(|e| e.to_string())?.into_iter();
    let appearance = appearances
        .nth(target.sim_index)
        .ok_or("The selected Sim appearance is absent.")?;
    let form = match target.form {
        SaveFormSelector::Base => &appearance.base,
        SaveFormSelector::Occult { index, occult_type } => appearance
            .occult_forms
            .get(index)
            .filter(|form| form.occult_form_index == Some(index) && form.occult_type == occult_type)
            .ok_or("The selected hair-color form changed.")?,
    };
    let outfit = form
        .outfits
        .get(target.outfit_index)
        .filter(|outfit| {
            outfit.outfit_index == target.outfit_index
                && outfit.outfit_id == target.outfit_id
                && outfit.native.sha256 == target.expected_outfit_sha256
                && sha256(&outfit.native.bytes) == outfit.native.sha256
        })
        .ok_or("The selected hair-color outfit revision changed.")?;
    let mut seen = BTreeSet::new();
    let mut changes = Vec::new();
    for edit in edits {
        let body_type = edit.region.body_type();
        if !seen.insert(edit.part_index) {
            return Err("Select each native hair-color slot at most once.".into());
        }
        let part = outfit
            .parts
            .get(edit.part_index)
            .filter(|part| {
                part.part_index == edit.part_index
                    && part.body_type == body_type
                    && part.cas_part_id != 0
                    && part.cas_part_id == edit.part_id
                    && part.color_shift == Some(edit.previous)
            })
            .ok_or("The exact selected hair part or aligned native color changed.")?;
        if edit.previous != edit.replacement {
            changes.push(SculptChange {
                path: SculptPath::OutfitColor {
                    outfit_id: SaveId(outfit.outfit_id),
                    part_index: part.part_index,
                    body_type,
                },
                before: Some(SculptValue::Id {
                    value: SaveId(edit.previous),
                }),
                after: Some(SculptValue::Id {
                    value: SaveId(edit.replacement),
                }),
            });
        }
    }
    let patch = SculptPatch {
        target: snapshot.target,
        changes,
    };
    preview_sculpt_patch(raw, &patch).map_err(|e| e.to_string())?;
    Ok(patch)
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_tray::{
        AppearanceForm, OutfitAppearance,
        live_draft::{LiveDraftSource, open_live_draft},
        part_edit::OutfitEditTarget,
    };
    use std::{fs, path::PathBuf};

    fn vint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        while value >= 128 {
            out.push(value as u8 | 128);
            value >>= 7;
        }
        out.push(value as u8);
        out
    }

    fn uint(number: u32, value: u64) -> Vec<u8> {
        [vint(u64::from(number) << 3), vint(value)].concat()
    }

    fn blob(number: u32, value: &[u8]) -> Vec<u8> {
        [
            vint((u64::from(number) << 3) | 2),
            vint(value.len() as u64),
            value.to_vec(),
        ]
        .concat()
    }

    fn fixture() -> ProjectDraft {
        let ids = [11u64, 22, 33]
            .into_iter()
            .flat_map(|id| [vec![9], id.to_le_bytes().to_vec()].concat())
            .collect::<Vec<_>>();
        let body = [2u64, 34, 28]
            .into_iter()
            .flat_map(|kind| uint(1, kind))
            .collect::<Vec<_>>();
        let color = [0x4000_0000_0000_0000u64; 3]
            .into_iter()
            .flat_map(|value| uint(1, value))
            .collect::<Vec<_>>();
        let outfit = [
            uint(1, 44),
            blob(5, &ids),
            blob(7, &body),
            uint(9, 1),
            blob(12, &color),
            blob(97, b"retained outfit extension"),
        ]
        .concat();
        let raw = [
            vec![9],
            61u64.to_le_bytes().to_vec(),
            blob(21, &blob(1, &outfit)),
            blob(91, b"retained Sim extension"),
        ]
        .concat();
        ProjectDraft::from_live(
            LiveDraftSource {
                sim_id: SaveId(61),
                save_guid: SaveId(41),
                history_lane: "41:1:61:1:full-appearance-v1".into(),
                history_node: "0123456789abcdef0123456789abcdef".into(),
                native_sha256: sha256(&raw),
            },
            raw,
        )
        .unwrap()
    }

    fn source(draft: &ProjectDraft, outfit_index: usize) -> (AppearanceForm, OutfitEditTarget) {
        let sim = draft.appearance().unwrap().remove(0);
        let outfit = &sim.base.outfits[outfit_index];
        let target = OutfitEditTarget {
            sim_index: 0,
            sim_id: sim.sim_id,
            expected_sim_sha256: sim.base.native.sha256.clone(),
            form: SaveFormSelector::Base,
            outfit_index,
            outfit_id: outfit.outfit_id,
            expected_outfit_sha256: outfit.native.sha256.clone(),
        };
        (sim.base, target)
    }

    fn selected(outfit: &OutfitAppearance, part: usize, region: HairColorRegion) -> HairColorEdit {
        let native = &outfit.parts[part];
        let previous = native.color_shift.unwrap();
        HairColorEdit {
            region,
            part_index: part,
            part_id: native.cas_part_id,
            previous,
            replacement: previous ^ 0x0000_0000_0000_0001,
        }
    }

    fn outside(message: &external_cas_tray::NativeMessage, field: u32) -> Vec<Vec<u8>> {
        message
            .fields
            .iter()
            .filter(|f| f.number != field)
            .map(|f| message.encoded(f).unwrap().to_vec())
            .collect()
    }

    #[test]
    fn eyebrow_and_beard_edits_are_atomic_and_preserve_the_hairstyle_flag() {
        let mut draft = fixture();
        let original = draft.native_sims().unwrap()[0].to_vec();
        let (before, target) = source(&draft, 0);
        let eyebrow = selected(&before.outfits[0], 1, HairColorRegion::Eyebrows);
        let beard = selected(&before.outfits[0], 2, HairColorRegion::FacialHair);
        let mut wrong_region = beard.clone();
        wrong_region.region = HairColorRegion::Head;
        assert!(
            plan_independent_hair_colors(&draft, &target, &[eyebrow.clone(), wrong_region])
                .is_err()
        );
        assert!(
            plan_independent_hair_colors(&draft, &target, &[eyebrow.clone(), eyebrow.clone()])
                .is_err()
        );
        assert_eq!(draft.native_sims().unwrap()[0], original);
        let plan = plan_independent_hair_colors(&draft, &target, &[eyebrow, beard]).unwrap();
        assert_eq!(plan.changes.len(), 2);
        draft.apply_sculpt_patches(0, &[plan]).unwrap();
        let (after, _) = source(&draft, 0);
        assert_eq!(outside(&before.native, 21), outside(&after.native, 21));
        assert_eq!(
            outside(&before.outfits[0].native, 12),
            outside(&after.outfits[0].native, 12)
        );
        assert_eq!(
            before.outfits[0].parts[0].color_shift,
            after.outfits[0].parts[0].color_shift
        );
        assert!(
            plan_independent_hair_colors(
                &draft,
                &target,
                &[selected(&before.outfits[0], 0, HairColorRegion::Head)]
            )
            .is_err()
        );
        draft.undo(1).unwrap();
        assert_eq!(draft.native_sims().unwrap()[0], original);
    }

    #[test]
    #[ignore = "requires the retained QA14 native draft in the project"]
    fn edits_a_retained_head_hair_color_without_touching_its_peer_rows() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .to_owned();
        let path =
            root.join(".local/live-draft-qualification/native-capture-1544-1/accepted.casdraft");
        let baseline = sha256(&fs::read(&path).unwrap());
        let mut draft = open_live_draft(&path).unwrap();
        let original = draft.native_sims().unwrap()[0].to_vec();
        let (before, target) = source(&draft, 1);
        let outfit = &before.outfits[1];
        let hair = outfit
            .parts
            .iter()
            .find(|part| {
                part.body_type == HairColorRegion::Head.body_type() && part.cas_part_id == 0xc5c1
            })
            .unwrap();
        let chosen = selected(outfit, hair.part_index, HairColorRegion::Head);
        let plan =
            plan_independent_hair_colors(&draft, &target, std::slice::from_ref(&chosen)).unwrap();
        draft
            .apply_sculpt_patches(draft.revision(), &[plan])
            .unwrap();
        let (after, _) = source(&draft, 1);
        assert_eq!(outside(&before.native, 21), outside(&after.native, 21));
        assert_eq!(
            outside(&outfit.native, 12),
            outside(&after.outfits[1].native, 12)
        );
        for (index, part) in outfit.parts.iter().enumerate() {
            assert_eq!(after.outfits[1].parts[index].cas_part_id, part.cas_part_id);
            assert_eq!(
                after.outfits[1].parts[index].color_shift,
                if index == chosen.part_index {
                    Some(chosen.replacement)
                } else {
                    part.color_shift
                }
            );
        }
        draft.undo(draft.revision()).unwrap();
        assert_eq!(draft.native_sims().unwrap()[0], original);
        assert_eq!(sha256(&fs::read(path).unwrap()), baseline);
    }
}
