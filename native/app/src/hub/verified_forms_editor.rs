//! Edit detached outfit rows without acquiring a native draft or write grant.
use super::super::view::*;
use super::rebase;
use crate::{draft_archive::Archive, library::Library};
use eframe::egui;
use external_cas_tray::{
    saves::SaveId,
    sculpt_edit::PackedColorChannel,
    verified_forms::{
        VerifiedForms,
        draft::{AppearanceDraft, ColorEdit, OutfitPlan, OutfitView, RowEdit},
    },
};
use std::{collections::BTreeSet, sync::Arc};

pub(super) struct Editor {
    pub draft: AppearanceDraft,
    outfits: Vec<OutfitView>,
    active_outfit: usize,
    picks: BTreeSet<(usize, usize)>,
    part: String,
    color: String,
    channel: Option<PackedColorChannel>,
    plan: Option<OutfitPlan>,
    notice: String,
    problem: String,
    rebase: Option<rebase::Panel>,
}

impl Editor {
    pub(super) fn new(draft: AppearanceDraft) -> Result<Self, String> {
        let outfits = draft.outfits().map_err(|error| error.to_string())?;
        Ok(Self {
            draft,
            outfits,
            active_outfit: 0,
            picks: BTreeSet::new(),
            part: String::new(),
            color: String::new(),
            channel: None,
            plan: None,
            notice: String::new(),
            problem: String::new(),
            rebase: None,
        })
    }

    fn preview(&mut self) -> Result<(), String> {
        let parse = |value: &str| {
            value
                .trim()
                .parse::<SaveId>()
                .map_err(|error| error.to_string())
        };
        let part_id = (!self.part.trim().is_empty())
            .then(|| parse(&self.part))
            .transpose()?;
        let color = if self.color.trim().is_empty() {
            None
        } else {
            let value = parse(&self.color)?;
            Some(match self.channel {
                None => ColorEdit::Packed { value },
                Some(channel) => ColorEdit::Channel {
                    channel,
                    bits: u16::try_from(value.0)
                        .map_err(|_| "A native color channel needs 16 bits.")?,
                },
            })
        };
        if part_id.is_none() && color.is_none() {
            return Err("Enter a replacement part ID or a native color value.".into());
        }
        let mut edits = Vec::new();
        for &(outfit, row) in &self.picks {
            let target = self
                .outfits
                .get(outfit)
                .and_then(|outfit| outfit.rows.get(row))
                .ok_or("A selected outfit occurrence is no longer available.")?
                .clone();
            edits.push(RowEdit {
                target,
                part_id,
                color,
            });
        }
        if part_id.is_some()
            && edits.first().is_some_and(|first| {
                edits
                    .iter()
                    .any(|row| first.target.expected.body_type != row.target.expected.body_type)
            })
        {
            return Err(
                "Select one body type when replacing parts. Color edits can cover several types."
                    .into(),
            );
        }
        let plan = self
            .draft
            .preview_outfit_edits(self.draft.revision(), &edits)
            .map_err(|error| error.to_string())?;
        if plan.affected().is_empty() {
            return Err("The selection already matches these values.".into());
        }
        self.plan = Some(plan);
        Ok(())
    }

    fn publish(&mut self, archive: &mut Archive, action: EditAction) -> Result<(), String> {
        let mut candidate = self.draft.clone();
        let previous = self.draft.revision();
        let message = match action {
            EditAction::Apply => {
                let plan = self
                    .plan
                    .clone()
                    .ok_or("Preview the current selection first.")?;
                let count = plan.affected().len();
                candidate
                    .apply_outfit_plan(plan)
                    .map_err(|error| error.to_string())?;
                format!(
                    "{count} outfit {} saved to this branch.",
                    if count == 1 { "row" } else { "rows" }
                )
            }
            EditAction::Undo => {
                candidate
                    .undo(previous)
                    .map_err(|error| error.to_string())?;
                "Restored the previous outfit revision.".into()
            }
            EditAction::Redo => {
                candidate
                    .redo(previous)
                    .map_err(|error| error.to_string())?;
                "Restored the next outfit revision.".into()
            }
        };
        let outfits = candidate.outfits().map_err(|error| error.to_string())?;
        archive.put_appearance_branch(&candidate, Some(previous))?;
        self.draft = candidate;
        self.outfits = outfits;
        self.plan = None;
        self.notice = message;
        Ok(())
    }

    pub(super) fn draw(
        &mut self,
        ui: &mut egui::Ui,
        mut archive: Option<&mut Archive>,
        seal: &VerifiedForms,
        library: Option<&Arc<Library>>,
        thumbs: &mut super::super::thumbs::Thumbs,
    ) {
        if let (Some(panel), Some(store)) = (&mut self.rebase, archive.as_deref_mut()) {
            match panel.draw(ui, store, seal, &self.draft, library, thumbs) {
                Some(rebase::Action::Back) => self.rebase = None,
                Some(rebase::Action::Apply) => match panel.apply(store, seal, &self.draft) {
                    Ok((draft, outfits, count)) => {
                        self.draft = draft;
                        self.outfits = outfits;
                        self.plan = None;
                        self.problem.clear();
                        self.notice =
                            format!("Rebased {count} outfit rows into one local revision.");
                        self.rebase = None;
                    }
                    Err(error) => panel.issue = error,
                },
                None => {}
            }
            return;
        }
        let (cursor, steps) = self.draft.history_position();
        let writable = archive.is_some();
        let mut command = None;
        ui.horizontal_wrapped(|ui| {
            text(ui, format!("Revision {cursor} of {steps}"), 13., SOFT);
            if button(ui, "Undo", writable && self.draft.can_undo(), false) {
                command = Some(EditAction::Undo);
            }
            if button(ui, "Redo", writable && self.draft.can_redo(), false) {
                command = Some(EditAction::Redo);
            }
            if button(ui, "Compare archived branch", writable, false)
                && let Some(store) = archive.as_deref()
            {
                match rebase::Panel::new(store, seal, &self.draft) {
                    Ok(panel) => {
                        self.rebase = Some(panel);
                        self.problem.clear();
                    }
                    Err(error) => self.problem = error,
                }
            }
        });
        self.choose_rows(ui);
        self.edit_fields(ui);
        if let Some(plan) = &self.plan {
            ui.separator();
            text(
                ui,
                format!("{} affected outfit rows", plan.affected().len()),
                14.,
                INK,
            );
            egui::ScrollArea::vertical()
                .id_salt("branch-preview")
                .max_height(150.)
                .show(ui, |ui| {
                    for row in plan.affected() {
                        let before = row.target.expected;
                        let after = row.result;
                        ui.label(format!(
                            "{} · {} · Row {}",
                            outfit_name(&self.outfits[row.target.outfit_index]),
                            super::slots::label(before.body_type),
                            row.target.part_index + 1
                        ));
                        if before.part_id != after.part_id {
                            ui.monospace(format!(
                                "Part 0x{:016X} → 0x{:016X}",
                                before.part_id, after.part_id
                            ));
                        }
                        if before.color_shift != after.color_shift {
                            let display = |color: Option<u64>| {
                                color.map_or_else(|| "Absent".into(), |v| format!("0x{v:016X}"))
                            };
                            ui.monospace(format!(
                                "Color {} → {}",
                                display(before.color_shift),
                                display(after.color_shift)
                            ));
                        }
                        ui.separator();
                    }
                });
            if button(ui, "Apply to local branch", writable, true) {
                command = Some(EditAction::Apply);
            }
        }
        if let (Some(command), Some(archive)) = (command, archive) {
            self.problem.clear();
            if let Err(error) = self.publish(archive, command) {
                self.problem = error;
            }
        }
        if !self.problem.is_empty() {
            text(ui, &self.problem, 13., ROSE);
        } else if !self.notice.is_empty() {
            text(ui, &self.notice, 13., GREEN);
        }
    }

    fn choose_rows(&mut self, ui: &mut egui::Ui) {
        if self.outfits.is_empty() {
            text(ui, "This appearance has no native outfits.", 14., SOFT);
            return;
        }
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt("branch-outfit")
                .selected_text(outfit_name(&self.outfits[self.active_outfit]))
                .show_ui(ui, |ui| {
                    for (i, outfit) in self.outfits.iter().enumerate() {
                        ui.selectable_value(&mut self.active_outfit, i, outfit_name(outfit));
                    }
                });
            text(ui, format!("{} selected", self.picks.len()), 13., SOFT);
            if button(ui, "Clear selection", !self.picks.is_empty(), false) {
                self.picks.clear();
                self.plan = None;
            }
        });
        let item = &self.outfits[self.active_outfit];
        if let Some(reason) = &item.blocked {
            text(ui, reason, 13., AMBER);
        }
        let matching = if self.picks.len() == 1 {
            self.picks
                .first()
                .and_then(|&(outfit, part)| self.outfits.get(outfit)?.rows.get(part))
                .map(|target| target.expected)
        } else {
            None
        };
        ui.horizontal_wrapped(|ui| {
            if button(ui, "Select all in outfit", !item.rows.is_empty(), false) {
                self.picks.extend(
                    item.rows
                        .iter()
                        .map(|row| (self.active_outfit, row.part_index)),
                );
                self.plan = None;
            }
            if button(
                ui,
                "Select matching part across outfits",
                matching.is_some(),
                false,
            ) && let Some(matching) = matching
            {
                for row in self.outfits.iter().flat_map(|outfit| &outfit.rows) {
                    if row.expected.body_type == matching.body_type
                        && row.expected.part_id == matching.part_id
                    {
                        self.picks.insert((row.outfit_index, row.part_index));
                    }
                }
                self.plan = None;
            }
            if button(
                ui,
                "Select all colored rows",
                self.outfits.iter().any(|outfit| {
                    outfit
                        .rows
                        .iter()
                        .any(|row| row.expected.color_shift.is_some())
                }),
                false,
            ) {
                self.picks = self
                    .outfits
                    .iter()
                    .flat_map(|outfit| &outfit.rows)
                    .filter(|row| row.expected.color_shift.is_some())
                    .map(|row| (row.outfit_index, row.part_index))
                    .collect();
                self.plan = None;
            }
        });
        egui::ScrollArea::vertical()
            .id_salt(("branch-parts", self.active_outfit))
            .max_height(190.)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                egui::Grid::new("branch-rows").striped(true).show(ui, |ui| {
                    for label in ["Select", "Slot", "Part", "Color"] {
                        ui.strong(label);
                    }
                    ui.end_row();
                    for row in &item.rows {
                        let key = (self.active_outfit, row.part_index);
                        let mut selected = self.picks.contains(&key);
                        if ui.checkbox(&mut selected, "").changed() {
                            if selected {
                                self.picks.insert(key);
                            } else {
                                self.picks.remove(&key);
                            }
                            self.plan = None;
                        }
                        ui.label(super::slots::label(row.expected.body_type))
                            .on_hover_text(format!(
                                "Native row {} · layer {:?}",
                                row.part_index + 1,
                                row.expected.layer_id
                            ));
                        super::compact_part(ui, row.expected.part_id);
                        super::color_label(ui, row.expected.color_shift);
                        ui.end_row();
                    }
                });
            });
    }

    fn edit_fields(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.part)
                        .desired_width(180.)
                        .hint_text("Replacement part ID"),
                )
                .changed()
            {
                self.plan = None;
            }
            let previous = self.channel;
            egui::ComboBox::from_id_salt("branch-color-kind")
                .selected_text(channel_name(self.channel))
                .show_ui(ui, |ui| {
                    for channel in [
                        None,
                        Some(PackedColorChannel::Brightness),
                        Some(PackedColorChannel::Saturation),
                        Some(PackedColorChannel::Hue),
                        Some(PackedColorChannel::Opacity),
                    ] {
                        ui.selectable_value(&mut self.channel, channel, channel_name(channel));
                    }
                });
            let hint = if self.channel.is_some() {
                "16-bit channel value"
            } else {
                "Packed color value"
            };
            let edited = ui
                .add(
                    egui::TextEdit::singleline(&mut self.color)
                        .desired_width(175.)
                        .hint_text(hint),
                )
                .changed();
            if previous != self.channel || edited {
                self.plan = None;
            }
            if button(ui, "Preview selected edits", !self.picks.is_empty(), false) {
                self.plan = None;
                self.problem = self.preview().err().unwrap_or_default();
            }
        });
    }
}

#[derive(Clone, Copy)]
enum EditAction {
    Apply,
    Undo,
    Redo,
}

fn channel_name(channel: Option<PackedColorChannel>) -> &'static str {
    match channel {
        None => "Packed color",
        Some(PackedColorChannel::Brightness) => "Brightness",
        Some(PackedColorChannel::Saturation) => "Saturation",
        Some(PackedColorChannel::Hue) => "Hue",
        Some(PackedColorChannel::Opacity) => "Opacity",
    }
}

fn outfit_name(outfit: &OutfitView) -> String {
    format!(
        "{} {}",
        super::category_name(outfit.category),
        outfit.category_index + 1
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_tray::{saves::SaveDocument, sha256, verified_forms::PinnedFormsExport};
    use std::{env, fs, path::PathBuf};

    #[test]
    #[ignore = "requires the pinned copied QA28 save and offline verified export"]
    fn archived_seal_only_branch_reopens_with_undo_redo_and_refuses_a_stale_editor() {
        let seal_path = PathBuf::from(env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_EXPORT").unwrap());
        let saved = PathBuf::from(env::var_os("EXTERNAL_CAS_VERIFIED_FORMS_SAVE").unwrap());
        let digest = env::var("EXTERNAL_CAS_VERIFIED_FORMS_SHA256").unwrap();
        let save = SaveDocument::open(&saved).unwrap();
        let export = PinnedFormsExport::open(&seal_path, &digest).unwrap();
        let sim_id = export.identity().sim_id;
        let sealed = export.bind(&save, sim_id).unwrap();
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap()
            .join(".local/evidence/sealed-form-draft")
            .join(super::super::super::model::new_id());
        let mut archive = Archive::open(&root).unwrap();
        let id = "8".repeat(32);
        let draft = sealed.branch_appearance(16, &id).unwrap();
        let unchanged = draft.clone();
        let original = draft.raw_outfits().to_vec();
        archive.put_appearance_branch(&draft, None).unwrap();
        let human = sealed.branch_appearance(1, &"9".repeat(32)).unwrap();
        archive.put_appearance_branch(&human, None).unwrap();
        let mut editor = Editor::new(draft).unwrap();
        editor.picks = editor
            .outfits
            .iter()
            .flat_map(|outfit| &outfit.rows)
            .filter(|row| {
                row.expected
                    .color_shift
                    .is_some_and(|shift| (shift >> 32) as u16 != 993)
            })
            .take(3)
            .map(|row| (row.outfit_index, row.part_index))
            .collect();
        editor.channel = Some(PackedColorChannel::Hue);
        editor.color = "993".into();
        editor.preview().unwrap();
        assert_eq!(editor.plan.as_ref().unwrap().affected().len(), 3);
        let mut competing = unchanged.clone();
        competing
            .apply_outfit_plan(editor.plan.as_ref().unwrap().clone())
            .unwrap();
        editor.publish(&mut archive, EditAction::Apply).unwrap();
        let modified = editor.draft.raw_outfits().to_vec();
        assert_ne!(modified, original);
        assert!(
            archive
                .put_appearance_branch(&competing, Some(unchanged.revision()))
                .is_err()
        );
        assert!(
            archive
                .put_appearance_branch(&unchanged, Some(editor.draft.revision()))
                .is_err()
        );
        editor.publish(&mut archive, EditAction::Undo).unwrap();
        assert_eq!(editor.draft.raw_outfits(), original);
        let cursor = editor.draft.revision().to_owned();
        drop(archive);
        let mut reopened = Archive::open(&root).unwrap();
        let heads = reopened.appearance_heads(&sealed).unwrap();
        assert_eq!(heads.len(), 2);
        let head = heads.iter().find(|head| head.id == id).unwrap();
        assert_eq!(head.revision, cursor);
        let mut restored =
            Editor::new(reopened.restore_appearance_branch(&sealed, head).unwrap()).unwrap();
        assert!(restored.draft.can_redo());
        restored.publish(&mut reopened, EditAction::Redo).unwrap();
        assert_eq!(restored.draft.raw_outfits(), modified);
        assert!(reopened.restore_appearance_branch(&sealed, head).is_err());
        let unchanged_human = reopened
            .restore_appearance_branch(&sealed, &heads[0])
            .unwrap();
        assert_eq!(unchanged_human.raw_outfits(), human.raw_outfits());
        assert_eq!(sha256(&fs::read(seal_path).unwrap()), digest);
        assert_eq!(
            sha256(&fs::read(saved).unwrap()),
            sealed.identity().save_sha256
        );
    }
}
