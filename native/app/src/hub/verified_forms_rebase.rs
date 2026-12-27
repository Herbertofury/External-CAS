//! Conflict review between two immutable archived branches of one sealed form.
use super::super::view::*;
use super::{compact_part, slots};
use crate::{
    draft_archive::{AppearanceHead, Archive},
    library::Library,
};
use eframe::egui::{self, RichText};
use external_cas_material::color::{PackedColorShift, shift_reference_rgb};
use external_cas_tray::verified_forms::{
    VerifiedForms,
    draft::{
        AppearanceDraft, OutfitView,
        rebase::{
            RebaseChoice, RebaseField, RebaseKey, RebaseReview, RebaseRow, RebaseScope, RebaseValue,
        },
    },
};
use std::{collections::BTreeMap, sync::Arc};

pub(super) enum Action {
    Back,
    Apply,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Conflicts,
    Selected,
}

pub(super) struct Panel {
    heads: Vec<AppearanceHead>,
    selected: usize,
    review: Option<RebaseReview>,
    decisions: BTreeMap<RebaseKey, RebaseChoice>,
    filter: Filter,
    query: String,
    pub(super) issue: String,
}

impl Panel {
    pub(super) fn new(
        store: &Archive,
        seal: &VerifiedForms,
        current: &AppearanceDraft,
    ) -> Result<Self, String> {
        let heads = store
            .appearance_heads(seal)?
            .into_iter()
            .filter(|head| head.id != current.id() && head.form_flag == current.source().form_flag)
            .collect::<Vec<_>>();
        if heads.is_empty() {
            return Err("Create a second archived branch of this sealed form to compare.".into());
        }
        Ok(Self {
            heads,
            selected: 0,
            review: None,
            decisions: BTreeMap::new(),
            filter: Filter::All,
            query: String::new(),
            issue: String::new(),
        })
    }

    fn compare(
        &mut self,
        store: &Archive,
        seal: &VerifiedForms,
        current: &AppearanceDraft,
    ) -> Result<(), String> {
        let available = Self::new(store, seal, current)?.heads;
        let selected = &self.heads[self.selected].id;
        let index = available
            .iter()
            .position(|head| &head.id == selected)
            .ok_or("The selected incoming branch is no longer available.")?;
        let incoming = store.restore_appearance_branch(seal, &available[index])?;
        let review = current
            .review_rebase(&incoming, RebaseScope::All)
            .map_err(|error| error.to_string())?;
        self.heads = available;
        self.selected = index;
        if self.review.as_ref().is_none_or(|previous| {
            previous.evidence().review_sha256 != review.evidence().review_sha256
        }) {
            self.decisions.clear();
            self.filter = Filter::All;
            self.query.clear();
        }
        self.review = Some(review);
        Ok(())
    }

    pub(super) fn apply(
        &self,
        store: &mut Archive,
        seal: &VerifiedForms,
        current: &AppearanceDraft,
    ) -> Result<(AppearanceDraft, Vec<OutfitView>, usize), String> {
        let review = self
            .review
            .as_ref()
            .ok_or("Review the incoming changes first.")?;
        if !store.appearance_rebase_heads_current(current, review.evidence())? {
            return Err(
                "The current or incoming archive moved to another revision. Review again.".into(),
            );
        }
        let incoming = store.restore_appearance_branch(seal, &self.heads[self.selected])?;
        let mut candidate = current.clone();
        let affected = candidate
            .apply_rebase(&incoming, review, &self.decisions)
            .map_err(|error| error.to_string())?;
        let outfits = candidate.outfits().map_err(|error| error.to_string())?;
        store.put_appearance_rebase(&candidate, review, &self.decisions)?;
        Ok((candidate, outfits, affected))
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        store: &Archive,
        seal: &VerifiedForms,
        current: &AppearanceDraft,
        library: Option<&Arc<Library>>,
        thumbs: &mut super::super::thumbs::Thumbs,
    ) -> Option<Action> {
        let mut result = None;
        ui.horizontal_wrapped(|ui| {
            text(ui, "Rebase this branch", 18., INK);
            pill(
                ui,
                &format!("Current · {}", short(current.id())),
                CANVAS,
                ACCENT,
            );
            pill(ui, "Same sealed base", SKY, ACCENT);
            if button(ui, "Back to edits", true, false) {
                result = Some(Action::Back);
            }
        });
        ui.horizontal_wrapped(|ui| {
            let before = self.selected;
            egui::ComboBox::from_id_salt("branch-rebase-incoming")
                .selected_text(format!(
                    "Incoming · {}",
                    short(&self.heads[self.selected].id)
                ))
                .show_ui(ui, |ui| {
                    for (index, head) in self.heads.iter().enumerate() {
                        ui.selectable_value(&mut self.selected, index, short(&head.id))
                            .on_hover_text(format!(
                                "Branch {} · revision {}",
                                head.id, head.revision
                            ));
                    }
                });
            if before != self.selected {
                self.review = None;
                self.decisions.clear();
                self.issue.clear();
            }
            if button(ui, "Review incoming changes", true, false) {
                self.issue = self.compare(store, seal, current).err().unwrap_or_default();
            }
        });
        let Some(review) = &self.review else {
            if !self.issue.is_empty() {
                text(ui, &self.issue, 13., ROSE);
            }
            return result;
        };
        let staged = self
            .decisions
            .values()
            .filter(|&&choice| choice == RebaseChoice::ApplyIncoming)
            .count();
        let conflicts = review.rows().iter().filter(|row| row.conflict).count();
        ui.horizontal_wrapped(|ui| {
            for (filter, label, total) in [
                (Filter::All, "All changes", review.rows().len()),
                (Filter::Conflicts, "Conflicts", conflicts),
                (Filter::Selected, "Selected", staged),
            ] {
                ui.selectable_value(&mut self.filter, filter, format!("{label} ({total})"));
            }
            ui.add_sized(
                [195., 26.],
                egui::TextEdit::singleline(&mut self.query).hint_text("Find outfit, slot or field"),
            );
        });
        let query = self.query.trim().to_lowercase();
        let filter = self.filter;
        let shown = review
            .rows()
            .iter()
            .filter(|row| {
                let allowed = match filter {
                    Filter::All => true,
                    Filter::Conflicts => row.conflict,
                    Filter::Selected => {
                        self.decisions.get(&row.key) == Some(&RebaseChoice::ApplyIncoming)
                    }
                };
                allowed && (query.is_empty() || label(row).to_lowercase().contains(&query))
            })
            .collect::<Vec<_>>();
        ui.horizontal_wrapped(|ui| {
            if button(ui, "Keep current for shown", !shown.is_empty(), false) {
                for row in &shown {
                    self.decisions.insert(row.key, RebaseChoice::KeepCurrent);
                }
            }
            if button(ui, "Apply incoming for shown", !shown.is_empty(), false) {
                for row in &shown {
                    self.decisions.insert(row.key, RebaseChoice::ApplyIncoming);
                }
            }
            if button(
                ui,
                "Select compatible shown",
                shown.iter().any(|row| !row.conflict),
                false,
            ) {
                for row in shown.iter().filter(|row| !row.conflict) {
                    self.decisions.insert(row.key, RebaseChoice::ApplyIncoming);
                }
            }
        });
        if review.rows().is_empty() {
            text(
                ui,
                "The incoming branch has no remaining changes to apply.",
                14.,
                SOFT,
            );
        } else if shown.is_empty() {
            text(ui, "No changes match this view.", 14., SOFT);
        } else {
            egui::ScrollArea::vertical()
                .id_salt(("appearance-rebase", &review.evidence().review_sha256))
                .max_height(350.)
                .show_rows(ui, 52., shown.len(), |ui, range| {
                    for index in range {
                        let row = shown[index];
                        ui.push_id(
                            (
                                row.key.row.outfit_index,
                                row.key.row.part_index,
                                field_label(row.key.field),
                            ),
                            |ui| {
                                ui.spacing_mut().item_spacing.y = 2.;
                                ui.horizontal(|ui| {
                                    ui.allocate_ui(egui::vec2(245., 49.), |ui| {
                                        let caption = label(row);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&caption).strong().size(12.),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(caption);
                                        let layer = row
                                            .layer_id
                                            .map(|layer| format!(" · Layer {layer}"))
                                            .unwrap_or_default();
                                        text(
                                            ui,
                                            format!(
                                                "Native row {}{layer}",
                                                row.key.row.part_index + 1
                                            ),
                                            11.,
                                            SOFT,
                                        );
                                        if row.conflict && !self.decisions.contains_key(&row.key) {
                                            text(ui, "Needs a choice", 11., AMBER);
                                        } else if row.conflict {
                                            text(ui, "Conflict reviewed", 11., SOFT);
                                        }
                                        ui.response().on_hover_text(format!(
                                            "Sealed base: {}",
                                            value_label(row.base, row.key.field)
                                        ));
                                    });
                                    option(
                                        ui,
                                        library,
                                        thumbs,
                                        row,
                                        &mut self.decisions,
                                        RebaseChoice::KeepCurrent,
                                    );
                                    option(
                                        ui,
                                        library,
                                        thumbs,
                                        row,
                                        &mut self.decisions,
                                        RebaseChoice::ApplyIncoming,
                                    );
                                });
                            },
                        );
                    }
                });
        }
        thumbs.finish(ui, library);
        let current_pin = store.appearance_rebase_heads_current(current, review.evidence());
        let valid = current.revision() == review.evidence().current_revision
            && matches!(current_pin, Ok(true));
        let unresolved = review.unresolved(&self.decisions);
        let selected = self
            .decisions
            .values()
            .filter(|&&choice| choice == RebaseChoice::ApplyIncoming)
            .count();
        let can_apply = valid && !current.can_redo() && unresolved == 0 && selected > 0;
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            text(
                ui,
                format!("{selected} selected · {unresolved} unresolved"),
                14.,
                INK,
            );
            if button(ui, "Apply rebase to current branch", can_apply, true) {
                result = Some(Action::Apply);
            }
        });
        if !self.issue.is_empty() {
            text(ui, &self.issue, 13., ROSE);
        } else if !valid {
            text(
                ui,
                "An archived branch changed. Review again from its current head.",
                13.,
                AMBER,
            );
        } else if current.can_redo() {
            text(
                ui,
                "Return to the latest revision before merging to preserve redo history.",
                13.,
                AMBER,
            );
        } else if unresolved > 0 {
            text(
                ui,
                "Choose a side for every conflict. Hidden conflicts still need a choice.",
                13.,
                AMBER,
            );
        }
        result
    }
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn field_label(field: RebaseField) -> &'static str {
    match field {
        RebaseField::Part => "Part",
        RebaseField::Brightness => "Brightness",
        RebaseField::Saturation => "Saturation",
        RebaseField::Hue => "Hue",
        RebaseField::Opacity => "Opacity",
    }
}

fn label(row: &RebaseRow) -> String {
    format!(
        "{} {} · {} · {}",
        super::category_name(row.category),
        row.category_index + 1,
        slots::label(row.body_type),
        field_label(row.key.field)
    )
}

fn value_label(value: RebaseValue, field: RebaseField) -> String {
    match value {
        RebaseValue::Part { id } => format!("CASP 0x{:016X}", id.0),
        RebaseValue::Lane { bits } => {
            let value = f32::from(bits as i16) / 16384.;
            if field == RebaseField::Hue {
                format!("{:+.1}° · {:04X}", value * 360., bits)
            } else {
                format!("{:+.1}% · {:04X}", value * 100., bits)
            }
        }
    }
}

fn option(
    ui: &mut egui::Ui,
    library: Option<&Arc<Library>>,
    thumbs: &mut super::super::thumbs::Thumbs,
    row: &RebaseRow,
    decisions: &mut BTreeMap<RebaseKey, RebaseChoice>,
    choice: RebaseChoice,
) {
    let (heading, value, part, word) = match choice {
        RebaseChoice::KeepCurrent => (
            "Keep current",
            row.current,
            row.current_part,
            row.current_color,
        ),
        RebaseChoice::ApplyIncoming => (
            "Apply incoming",
            row.incoming,
            row.incoming_part,
            row.incoming_color,
        ),
    };
    ui.allocate_ui(egui::vec2(190., 49.), |ui| {
        ui.horizontal(|ui| {
            if library.is_some() {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(31., 31.), egui::Sense::hover());
                thumbs.show(ui, library, Some(part.0), rect);
            }
            ui.vertical(|ui| {
                if ui
                    .selectable_label(decisions.get(&row.key) == Some(&choice), heading)
                    .clicked()
                {
                    decisions.insert(row.key, choice);
                }
                match value {
                    RebaseValue::Part { id } => compact_part(ui, id.0),
                    _ => {
                        ui.horizontal(|ui| {
                            if let Some(word) = word
                                && let Ok(rgb) =
                                    shift_reference_rgb([91, 133, 160], PackedColorShift(word.0))
                            {
                                let (rect, response) = ui.allocate_exact_size(
                                    egui::vec2(11., 11.),
                                    egui::Sense::hover(),
                                );
                                ui.painter().rect_filled(
                                    rect,
                                    3,
                                    egui::Color32::from_rgb(rgb[0], rgb[1], rgb[2]),
                                );
                                response.on_hover_text(format!(
                                    "Reference swatch · packed color 0x{:016X}",
                                    word.0
                                ));
                            }
                            text(ui, value_label(value, row.key.field), 12., SOFT);
                        });
                    }
                }
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_tray::verified_forms::draft::{ColorEdit, RowEdit, RowTarget};
    use external_cas_tray::{
        saves::{SaveDocument, SaveId},
        verified_forms::PinnedFormsExport,
    };
    use std::{
        env,
        path::{Path, PathBuf},
    };

    fn edit(draft: &mut AppearanceDraft, location: &RowTarget, mask: u64) {
        let fresh =
            draft.outfits().unwrap()[location.outfit_index].rows[location.part_index].clone();
        let value = fresh.expected.color_shift.unwrap() ^ mask;
        let plan = draft
            .preview_outfit_edits(
                draft.revision(),
                &[RowEdit {
                    target: fresh,
                    part_id: None,
                    color: Some(ColorEdit::Packed {
                        value: SaveId(value),
                    }),
                }],
            )
            .unwrap();
        draft.apply_outfit_plan(plan).unwrap();
    }

    #[test]
    #[ignore = "uses a private verified QA28 save and seal"]
    fn app_rebase_renders_explicit_choices_guards_stale_heads_and_archives_one_edit() {
        let export = PathBuf::from(env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_EXPORT").unwrap());
        let save = PathBuf::from(env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_SAVE").unwrap());
        let pin = env::var("EXTERNAL_CAS_VERIFIED_FORMS_SHA256").unwrap();
        let save = SaveDocument::open(save).unwrap();
        let receipt = PinnedFormsExport::open(&export, &pin).unwrap();
        let sim = receipt.identity().sim_id;
        let seal = receipt.bind(&save, sim).unwrap();
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join(".local/evidence/sealed-appearance-rebase")
            .join(super::super::super::model::new_id());
        let mut store = Archive::open(&root).unwrap();
        let mut current = seal.branch_appearance(16, &"a".repeat(32)).unwrap();
        let mut incoming = seal.branch_appearance(16, &"b".repeat(32)).unwrap();
        store.put_appearance_branch(&current, None).unwrap();
        store.put_appearance_branch(&incoming, None).unwrap();
        let row = current
            .outfits()
            .unwrap()
            .into_iter()
            .flat_map(|outfit| outfit.rows)
            .find(|row| row.expected.color_shift.is_some())
            .unwrap();
        let old = current.revision().to_owned();
        edit(&mut current, &row, 0x1_0000_0000);
        store.put_appearance_branch(&current, Some(&old)).unwrap();
        let old = incoming.revision().to_owned();
        edit(&mut incoming, &row, 0x0001_0002_0000_0000);
        store.put_appearance_branch(&incoming, Some(&old)).unwrap();
        let current_before = current.raw_outfits().to_vec();
        let mut panel = Panel::new(&store, &seal, &current).unwrap();
        panel.compare(&store, &seal, &current).unwrap();
        assert_eq!(
            panel.review.as_ref().unwrap().unresolved(&panel.decisions),
            1
        );
        let ctx = egui::Context::default();
        let mut thumbs = super::super::super::thumbs::Thumbs::default();
        let mut painted = Vec::new();
        for frame in 0..3 {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1040., 760.),
                    )),
                    time: Some(f64::from(frame) / 30.),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        panel.draw(ui, &store, &seal, &current, None, &mut thumbs);
                    });
                },
            );
            output.textures_delta.clear();
            painted = output.shapes;
        }
        fn has(shape: &egui::Shape, label: &str) -> bool {
            match shape {
                egui::Shape::Text(value) => value.galley.job.text.contains(label),
                egui::Shape::Vec(values) => values.iter().any(|shape| has(shape, label)),
                _ => false,
            }
        }
        for label in [
            "Keep current",
            "Apply incoming",
            "Needs a choice",
            "1 unresolved",
        ] {
            assert!(
                painted.iter().any(|shape| has(&shape.shape, label)),
                "{label}"
            );
        }
        assert!(panel.apply(&mut store, &seal, &current).is_err());
        let stale = incoming.revision().to_owned();
        edit(&mut incoming, &row, 0x1000);
        store
            .put_appearance_branch(&incoming, Some(&stale))
            .unwrap();
        assert!(panel.apply(&mut store, &seal, &current).is_err());
        panel.compare(&store, &seal, &current).unwrap();
        for row in panel.review.as_ref().unwrap().rows() {
            panel.decisions.insert(
                row.key,
                if row.conflict {
                    RebaseChoice::KeepCurrent
                } else {
                    RebaseChoice::ApplyIncoming
                },
            );
        }
        let (merged, _, affected) = panel.apply(&mut store, &seal, &current).unwrap();
        assert_eq!(affected, 1);
        let heads = store.appearance_heads(&seal).unwrap();
        assert_eq!(heads[0].revision, merged.revision());
        let known_incoming = store.restore_appearance_branch(&seal, &heads[1]).unwrap();
        assert_eq!(
            known_incoming.archive_bytes().unwrap(),
            incoming.archive_bytes().unwrap()
        );
        let mut restored = store.restore_appearance_branch(&seal, &heads[0]).unwrap();
        assert_eq!(restored.raw_outfits(), merged.raw_outfits());
        restored.undo(&restored.revision().to_owned()).unwrap();
        assert_eq!(restored.raw_outfits(), current_before);
        restored.redo(&restored.revision().to_owned()).unwrap();
        assert_eq!(restored.raw_outfits(), merged.raw_outfits());
    }
}
