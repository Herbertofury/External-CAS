//! Revision-pinned field editing for the selected draft.
#[path = "field_copy.rs"]
mod field_copy;
#[path = "hair_edit.rs"]
mod hair_edit;

use super::view::*;
use super::*;
use crate::draft_archive::StageVersion;
use external_cas_material::color::{Axis, PackedColorShift};
use external_cas_tray::{
    saves::SaveId,
    sculpt_edit::{
        ModifierGroup, SculptChange, SculptField, SculptPatch, SculptPath, SculptScope,
        SculptTarget, SculptValue, change_physique_axis, inspect_sculpt_fields,
        preview_sculpt_patch,
    },
};
use std::collections::BTreeMap;

const EDIT_ACCENT: egui::Color32 = egui::Color32::from_rgb(76, 52, 169);
const SURFACE: egui::Color32 = egui::Color32::from_rgb(237, 242, 255);
const AXES: [(Axis, &str); 4] = [
    (Axis::Hue, "Hue"),
    (Axis::Saturation, "Saturation"),
    (Axis::Brightness, "Brightness"),
    (Axis::Opacity, "Opacity"),
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    Shape,
    Skin,
    Hair,
    Outfit,
    Genetics,
}

impl Section {
    const ALL: [(Self, &'static str); 5] = [
        (Self::Shape, "Face & body"),
        (Self::Skin, "Skin & physique"),
        (Self::Hair, "Hair color"),
        (Self::Outfit, "Outfit parts"),
        (Self::Genetics, "Inherited appearance"),
    ];

    fn contains(self, path: &SculptPath) -> bool {
        match path {
            SculptPath::Sculpt { scope, .. } | SculptPath::Modifier { scope, .. } => {
                self == if *scope == SculptScope::Genetic {
                    Self::Genetics
                } else {
                    Self::Shape
                }
            }
            SculptPath::Physique { scope } => {
                self == if *scope == SculptScope::Genetic {
                    Self::Genetics
                } else {
                    Self::Skin
                }
            }
            SculptPath::SkinTone | SculptPath::SkinToneValueShift | SculptPath::CustomTexture => {
                self == Self::Skin
            }
            SculptPath::GeneticPart { .. } => self == Self::Genetics,
            SculptPath::OutfitColor { .. } => {
                self == Self::Outfit || (self == Self::Hair && hair_edit::region(path).is_some())
            }
            SculptPath::OutfitPart { .. } | SculptPath::OutfitLayer { .. } => self == Self::Outfit,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Stamp {
    tab: String,
    generation: u64,
    head: u64,
    draft_revision: u64,
    form: usize,
    sim_index: usize,
    sim_id: u64,
    source_revision: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    version: u32,
    owner: Stamp,
    outfit: Option<usize>,
    target: SculptTarget,
    changes: Vec<SculptChange>,
}

struct Field {
    native: SculptField,
    title: String,
    context: String,
    search: String,
}

#[derive(Default)]
struct Addition {
    modifier: bool,
    group: usize,
    id: String,
    amount: String,
}

#[derive(Default)]
pub(super) struct FieldView {
    copy: Option<field_copy::Dialog>,
    stamp: Option<Stamp>,
    target: Option<SculptTarget>,
    outfit_scope: Option<usize>,
    fields: Vec<Field>,
    outfit_ids: BTreeMap<u64, usize>,
    section: Section,
    query: String,
    selected: Option<SculptPath>,
    input: [String; 4],
    axis: usize,
    packed_color: bool,
    addition: Addition,
    staged: BTreeMap<SculptPath, SculptChange>,
    stage_version: StageVersion,
    stage_mutation: u64,
    saved_mutation: u64,
    problem: Option<String>,
}

impl FieldView {
    pub(super) fn has_staged_changes(&self) -> bool {
        !self.staged.is_empty() || self.stage_mutation != self.saved_mutation
    }

    fn stamp(doc: &Document) -> Stamp {
        Self::form_stamp(doc, doc.kind)
    }

    fn form_stamp(doc: &Document, form: usize) -> Stamp {
        Stamp {
            tab: doc.key.clone(),
            generation: doc.generation,
            head: doc.head,
            draft_revision: doc.draft.revision(),
            form,
            sim_index: doc.member.index,
            sim_id: doc.member.id,
            source_revision: doc.member.revision.clone(),
        }
    }

    fn load(&mut self, doc: &Document) {
        self.load_form(doc, doc.kind, doc.outfit);
    }

    fn load_form(&mut self, doc: &Document, form: usize, outfit: Option<usize>) {
        let stamp = Self::form_stamp(doc, form);
        if self.stamp.as_ref() == Some(&stamp) {
            if !self.has_staged_changes() {
                self.outfit_scope = outfit;
            }
            return;
        }
        self.stamp = Some(stamp);
        self.target = None;
        self.outfit_scope = outfit;
        self.fields.clear();
        self.outfit_ids.clear();
        self.selected = None;
        self.staged.clear();
        self.problem = None;
        self.addition = Addition::default();

        let result = (|| -> Result<(), String> {
            let selected = doc
                .forms
                .get(form)
                .ok_or("Choose an available appearance form.")?;
            let sims = doc.draft.native_sims().map_err(|e| e.to_string())?;
            let raw = sims
                .get(doc.member.index)
                .ok_or("The selected Sim is no longer in this draft.")?;
            let snapshot =
                inspect_sculpt_fields(raw, selected.selector.clone()).map_err(|e| e.to_string())?;
            if snapshot.target.sim_id.0 != doc.member.id {
                return Err("The native Sim identity differs from the selected tab.".into());
            }
            let form_index = match &selected.selector {
                SaveFormSelector::Base => None,
                SaveFormSelector::Occult { index, .. } => Some(*index),
            };
            self.outfit_ids = doc
                .draft
                .slot_view()
                .filter(|slot| {
                    slot.sim_index == doc.member.index
                        && slot.sim_id == doc.member.id
                        && slot.occult_form_index == form_index
                })
                .map(|slot| (slot.outfit_id, slot.outfit_index))
                .collect();
            let mut numbering = BTreeMap::new();
            self.fields = snapshot
                .fields
                .into_iter()
                .map(|native| {
                    let (title, context) = match &native.path {
                        SculptPath::Sculpt {scope,id} => {
                            let n=numbering.entry((*scope,None)).or_insert(0_usize);
                            *n+=1;
                            (format!("Sculpt preset {:02}",*n),format!("Sculpt resource {id}"))
                        }
                        SculptPath::Modifier {scope,group,key} => {
                            let n=numbering.entry((*scope,Some(*group))).or_insert(0);
                            *n+=1;
                            (format!("{} modifier {:02}",group_name(*group),*n),format!("Modifier resource {key}"))
                        }
                        _ => field_label(&native.path, &self.outfit_ids, selected),
                    };
                    let search = format!("{title} {context} {}", display_value(&native.value))
                        .to_lowercase();
                    Field {
                        native,
                        title,
                        context,
                        search,
                    }
                })
                .collect();
            self.target = Some(snapshot.target);
            Ok(())
        })();
        if let Err(error) = result {
            self.problem = Some(error);
        }
    }

    /// Serialize the review state. The enclosing workspace owns all file writes.
    pub(super) fn checkpoint(&self, doc: &Document) -> Result<Option<Vec<u8>>, String> {
        if self.staged.is_empty() {
            return Ok(None);
        }
        let owner = self
            .stamp
            .as_ref()
            .ok_or("The staged fields have no document owner.")?;
        let target = self
            .target
            .as_ref()
            .ok_or("The staged form lacks its native revision.")?;
        if *owner != Self::form_stamp(doc, owner.form)
            || doc
                .forms
                .get(owner.form)
                .is_none_or(|form| form.selector != target.form)
            || target.sim_id.0 != doc.member.id
            || target.sim_revision != doc.pin()?
        {
            return Err("The staged fields belong to a different draft revision.".into());
        }
        let raw = serde_json::to_vec(&Checkpoint {
            version: 1,
            owner: owner.clone(),
            outfit: self.outfit_scope,
            target: target.clone(),
            changes: self.staged.values().cloned().collect(),
        })
        .map_err(|error| error.to_string())?;
        if raw.len() as u64 > external_cas_tray::MAX_FILE_BYTES {
            return Err("The staged checkpoint exceeds the native document size bound.".into());
        }
        Ok(Some(raw))
    }

    /// Restore only a complete review bound to the same saved draft and native fields.
    pub(super) fn from_checkpoint(doc: &Document, raw: &[u8]) -> Result<Self, String> {
        if raw.is_empty() || raw.len() as u64 > external_cas_tray::MAX_FILE_BYTES {
            return Err("Invalid staged checkpoint size.".into());
        }
        let saved: Checkpoint = serde_json::from_slice(raw).map_err(|error| error.to_string())?;
        if saved.version != 1
            || saved.changes.is_empty()
            || saved.owner != Self::form_stamp(doc, saved.owner.form)
        {
            return Err("The staged checkpoint belongs to a different draft revision.".into());
        }
        let form = doc
            .forms
            .get(saved.owner.form)
            .ok_or("The checkpoint form is unavailable.")?;
        if form.selector != saved.target.form
            || saved
                .outfit
                .is_some_and(|index| !form.outfits.iter().any(|(i, _)| *i == index))
        {
            return Err("The staged checkpoint form or outfit changed.".into());
        }
        let mut view = Self::default();
        view.load_form(doc, saved.owner.form, saved.outfit);
        if view.target.as_ref() != Some(&saved.target) {
            return Err("The staged checkpoint native Sim or form revision changed.".into());
        }
        if saved.changes.iter().any(|change| {
            change.kind().is_none()
                || saved.outfit.is_some_and(|index| {
                    outfit_id(&change.path)
                        .is_some_and(|id| view.outfit_ids.get(&id) != Some(&index))
                })
        }) {
            return Err("The staged checkpoint includes an unreviewed native field.".into());
        }
        let sims = doc.draft.native_sims().map_err(|error| error.to_string())?;
        let exact = sims
            .get(saved.owner.sim_index)
            .ok_or("The checkpoint Sim is unavailable.")?;
        let patch = SculptPatch {
            target: saved.target,
            changes: saved.changes,
        };
        preview_sculpt_patch(exact, &patch).map_err(|error| error.to_string())?;
        for change in patch.changes {
            view.staged.insert(change.path.clone(), change);
        }
        if let Some(path) = view.staged.keys().next().cloned() {
            view.section = Section::ALL
                .into_iter()
                .find(|(section, _)| section.contains(&path))
                .map_or(Section::Shape, |(section, _)| section);
            if view.fields.iter().any(|field| field.native.path == path) {
                view.select_field(&path);
            }
        }
        Ok(view)
    }

    fn select_field(&mut self, path: &SculptPath) {
        if self.selected.as_ref() == Some(path) {
            return;
        }
        self.selected = Some(path.clone());
        self.axis = 0;
        self.packed_color = false;
        self.problem = None;
        self.reload_input();
    }

    fn effective_value(&self, path: &SculptPath) -> Option<&SculptValue> {
        self.staged
            .get(path)
            .and_then(|change| change.after.as_ref())
            .or_else(|| {
                self.fields
                    .iter()
                    .find(|field| &field.native.path == path)
                    .map(|field| &field.native.value)
            })
    }

    fn reload_input(&mut self) {
        let Some(path) = self.selected.as_ref() else {
            return;
        };
        self.input = self
            .effective_value(path)
            .map(|value| edit_strings(path, value, self.axis, self.packed_color))
            .unwrap_or_default();
    }

    fn stage(&mut self, path: SculptPath, after: Option<SculptValue>) {
        let before = self
            .fields
            .iter()
            .find(|field| field.native.path == path)
            .map(|field| field.native.value.clone());
        if before == after {
            self.discard_field(&path);
        } else {
            let proposed = SculptChange {
                path: path.clone(),
                before,
                after,
            };
            if self.staged.get(&path) != Some(&proposed) {
                self.staged.insert(path, proposed);
                self.stage_mutation = self.stage_mutation.wrapping_add(1);
            }
        }
        self.problem = None;
    }

    fn discard_field(&mut self, path: &SculptPath) {
        if self.staged.remove(path).is_some() {
            self.stage_mutation = self.stage_mutation.wrapping_add(1);
        }
    }

    fn discard_all(&mut self) {
        if !self.staged.is_empty() {
            self.staged.clear();
            self.stage_mutation = self.stage_mutation.wrapping_add(1);
        }
    }
}

enum Action {
    Apply,
    Undo,
    Redo,
    Room,
    Branch,
    Transfer,
    CopyFields,
    History,
    Export,
    SaveStaged,
    ReloadStaged,
}

pub(super) fn draw(h: &mut Workspace, studio: &mut Studio, ui: &mut egui::Ui) {
    super::verified_forms::draw_in_editor(h, studio.library.as_ref().filter(|_|!studio.scanning), ui);
    let mut fields = std::mem::take(&mut h.fields);
    let mut action = None;
    let mut switch_to = h.active;
    let writable = h.archive.is_some();
    let can_export = h.io.is_none();
    let can_transfer = h.tabs.len() > 1;
    if !h.tabs.is_empty() {
        header(&h.tabs, &mut switch_to, &fields, ui);
    }
    if switch_to != h.active && !fields.has_staged_changes() {
        h.fields = fields;
        h.select(switch_to);
        fields = std::mem::take(&mut h.fields);
    }
    let before = fields.stage_mutation;
    if let Some(doc) = h.tabs.get_mut(h.active) {
        action = body(&mut fields, doc, writable, can_export, can_transfer, ui);
    } else {
        ui.label("Open a Sim from the library to edit their draft.");
    }
    h.fields = fields;
    if h.fields.stage_mutation != before
        && !matches!(action, Some(Action::ReloadStaged))
        && let Err(error) = save_active_staged(h)
    {
        h.fields.problem = Some(error);
    }
    if matches!(action, Some(Action::CopyFields)) {
        h.fields.copy = field_copy::Dialog::open(h);
        action = None;
    }
    if h.fields.copy.is_some() {
        field_copy::show(h, ui.ctx());
        return;
    }
    let Some(action) = action else { return };
    let result = match action {
        Action::Apply => apply(h),
        Action::Undo => change_history(h, false),
        Action::Redo => change_history(h, true),
        Action::Room => h.activate_room(studio),
        Action::Branch => h.duplicate(),
        Action::Transfer => {
            h.page = Page::Transfer;
            Ok(())
        }
        Action::CopyFields => unreachable!("field copy opens before the action dispatcher"),
        Action::History => {
            h.page = Page::History;
            Ok(())
        }
        Action::Export => {
            if let Some(path) = export_path(&h.tabs[h.active]) {
                h.export(ui.ctx(), path)
            } else {
                Ok(())
            }
        }
        Action::SaveStaged => save_active_staged(h),
        Action::ReloadStaged => reload_staged(h),
    };
    if let Err(error) = result {
        h.fields.problem = Some(error);
    }
}

fn save_tab(
    archive: &mut Archive,
    doc: &mut Document,
    fields: &mut FieldView,
) -> Result<(), String> {
    if fields.stage_mutation == fields.saved_mutation {
        return Ok(());
    }
    let mut checkpoint = fields.checkpoint(doc)?;
    if doc.generation == 0 {
        if checkpoint.is_none() {
            fields.saved_mutation = fields.stage_mutation;
            return Ok(());
        }
        let original = fields
            .stamp
            .clone()
            .ok_or("The staged fields have no native owner.")?;
        doc.ensure_original(archive)?;
        let mut bound = original.clone();
        bound.generation = doc.generation;
        bound.head = doc.head;
        if bound != FieldView::form_stamp(doc, original.form) {
            return Err("The initial archive head differs from the staged draft.".into());
        }
        fields.stamp = Some(bound);
        checkpoint = fields.checkpoint(doc)?;
    }
    fields.stage_version = archive.exchange_staged(
        &doc.key,
        doc.generation,
        &fields.stage_version,
        checkpoint.as_deref(),
    )?;
    fields.saved_mutation = fields.stage_mutation;
    Ok(())
}

fn save_active_staged(h: &mut Workspace) -> Result<(), String> {
    if h.fields.stage_mutation == h.fields.saved_mutation {
        return Ok(());
    }
    let archive = h
        .archive
        .as_mut()
        .ok_or("The staged fields could not be saved. The recovery archive is unavailable.")?;
    let doc = h
        .tabs
        .get_mut(h.active)
        .ok_or("The staged fields have no open draft.")?;
    save_tab(archive, doc, &mut h.fields)
}

/// Flush only changed staged reviews. The workspace can call this before exit.
pub(super) fn save_staged(h: &mut Workspace) -> Result<(), String> {
    let mut problem = save_active_staged(h).err();
    if let Some(archive) = h.archive.as_mut() {
        for (index, doc) in h.tabs.iter_mut().enumerate() {
            if index != h.active
                && let Some(fields) = h.staged_tabs.get_mut(&doc.key)
                && let Err(error) = save_tab(archive, doc, fields)
            {
                problem.get_or_insert(error);
            }
        }
    } else if h
        .staged_tabs
        .values()
        .any(|fields| fields.stage_mutation != fields.saved_mutation)
    {
        problem
            .get_or_insert("The recovery archive is unavailable for an open staged draft.".into());
    }
    problem.map_or(Ok(()), Err)
}

/// Restore the current retained head's review without replaying any fields.
pub(super) fn restore_staged(h: &mut Workspace) -> Result<(), String> {
    if h.fields.has_staged_changes() {
        return Ok(());
    }
    if h.tabs
        .get(h.active)
        .is_none_or(|doc| doc.generation == 0 || doc.head != doc.generation)
    {
        return Ok(());
    }
    reload_staged(h)
}

fn reload_staged(h: &mut Workspace) -> Result<(), String> {
    let Some(doc) = h.tabs.get_mut(h.active) else {
        return Ok(());
    };
    if doc.generation == 0 || doc.head != doc.generation {
        return Err("Open the current archived version to reload its staged fields.".into());
    }
    let archive = h
        .archive
        .as_ref()
        .ok_or("The staged review archive is unavailable.")?;
    let stored = archive.staged(&doc.key, doc.generation)?;
    if let Some(raw) = stored.checkpoint {
        let mut restored = FieldView::from_checkpoint(doc, &raw)?;
        let owner = restored
            .stamp
            .as_ref()
            .ok_or("The retained checkpoint has no form owner.")?;
        doc.kind = owner.form;
        doc.outfit = restored.outfit_scope;
        restored.stage_version = stored.version;
        h.fields = restored;
    } else {
        h.fields = FieldView {
            stage_version: stored.version,
            ..FieldView::default()
        };
    }
    Ok(())
}

fn header(tabs: &[Document], active: &mut usize, fields: &FieldView, ui: &mut egui::Ui) {
    let Some(doc) = tabs.get(*active) else { return };
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(egui::Stroke::new(1., LINE))
        .corner_radius(10)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(64., 64.), egui::Sense::hover());
                avatar(ui, &doc.member, rect);
                ui.vertical(|ui| {
                    if tabs.len() == 1 {
                        title(ui, &doc.member.name);
                    } else {
                        ui.add_enabled_ui(!fields.has_staged_changes(), |ui| {
                            egui::ComboBox::from_id_salt("draft-edit-sim")
                                .selected_text(
                                    egui::RichText::new(&doc.member.name)
                                        .size(20.)
                                        .strong()
                                        .color(INK),
                                )
                                .show_ui(ui, |ui| {
                                    for (index, candidate) in tabs.iter().enumerate() {
                                        ui.selectable_value(active, index, &candidate.member.name)
                                            .on_hover_text(&candidate.member.family);
                                    }
                                });
                        });
                    }
                    let family = &doc.member.family;
                    let source = match doc.member.origin {
                        Origin::Save => "Save",
                        Origin::Tray => "Tray",
                        Origin::Live => "Live draft",
                        Origin::Snapshot => "Read-only snapshot",
                    };
                    let version = if doc.head > 0 {
                        format!("Version {}", doc.head)
                    } else {
                        "Original".into()
                    };
                    let summary = if family.trim().is_empty() {
                        format!("{source}  ·  {version}")
                    } else {
                        format!("{family}  ·  {source}  ·  {version}")
                    };
                    text(ui, summary, 13., SOFT);
                });
            });
        });
}

fn body(
    fields: &mut FieldView,
    doc: &mut Document,
    writable: bool,
    can_export: bool,
    can_transfer: bool,
    ui: &mut egui::Ui,
) -> Option<Action> {
    if fields.has_staged_changes() && fields.stamp.as_ref() != Some(&FieldView::stamp(doc)) {
        if let Some(owner) = &fields.stamp
            && *owner == FieldView::form_stamp(doc, owner.form)
            && let Some(original) = doc.forms.get(owner.form)
        {
            text(
                ui,
                format!("Staged fields belong to {}.", original.name),
                14.,
                SOFT,
            );
            if button(ui, "Return to staged form", true, true) {
                doc.kind = owner.form;
                doc.outfit = fields.outfit_scope;
            }
            return None;
        }
        text(
            ui,
            "The draft changed after these fields were staged. Review the new revision before applying an edit.",
            14.,
            ROSE,
        );
        if button(ui, "Discard stale staged fields", true, false) {
            return Some(Action::ReloadStaged);
        }
        return None;
    }
    fields.load(doc);
    let staged = fields.has_staged_changes();
    if !fields.staged.is_empty() {
        doc.outfit = fields.outfit_scope;
    }
    let free = !staged;
    let mut action = None;
    ui.add_space(6.);
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(free && writable && doc.slot().is_some(), primary("Open 3D"))
            .clicked()
        {
            action = Some(Action::Room);
        }
        for (label, enabled, command) in [
            ("Branch draft", writable, Action::Branch),
            ("Quick Sync", can_transfer, Action::Transfer),
            ("Export copy", can_export, Action::Export),
            ("History", true, Action::History),
            ("Undo", writable && doc.draft.can_undo(), Action::Undo),
            ("Redo", writable && doc.draft.can_redo(), Action::Redo),
        ] {
            if button(ui, label, free && enabled, false) {
                action = Some(command);
            }
        }
        if button(ui, "Copy fields", writable && can_transfer, false) {
            action = Some(Action::CopyFields);
        }
    });

    let previous = (doc.kind, doc.outfit);
    ui.add_enabled_ui(free, |ui| {
        ui.horizontal_wrapped(|ui| {
            if doc.forms.len()>1 && doc.forms.len()<=9 && ui.available_width()>650. {
                for (i,form) in doc.forms.iter().enumerate() {
                    let selected=doc.kind==i;
                    let name=if i==0 {"Base"}else{form.name.as_str()};
                    let tab=egui::Button::selectable(selected,egui::RichText::new(name)
                        .size(14.).strong().color(if selected{WHITE}else{INK}))
                        .fill(if selected{BRAND}else{CANVAS})
                        .min_size(egui::vec2(0.,31.)).corner_radius(8);
                    if ui.add(tab).on_hover_text(format!("{}\n{} outfits · {} presets · {} modifiers",
                        form.name,form.outfits.len(),form.sculpts,form.sliders)).clicked() {
                        doc.kind=i;
                    }
                }
            }else{
                ui.label("Form");
                egui::ComboBox::from_id_salt("draft-edit-form")
                .selected_text(
                    doc.forms
                        .get(doc.kind)
                        .map_or("Choose form", |form| form.name.as_str()),
                )
                .show_ui(ui, |ui| {
                    for (i, form) in doc.forms.iter().enumerate() {
                        ui.selectable_value(&mut doc.kind, i, &form.name);
                    }
                });
            }
            if previous.0 != doc.kind {
                doc.outfit = None;
            }
            if let Some(form) = doc.forms.get(doc.kind) {
                ui.label("Outfit");
                let selected = form
                    .outfits
                    .iter()
                    .find(|(index, _)| Some(*index) == doc.outfit)
                    .map_or("All outfits", |(_, label)| label.as_str());
                egui::ComboBox::from_id_salt("draft-edit-outfit")
                    .selected_text(selected)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut doc.outfit, None, "All outfits");
                        for (index, label) in &form.outfits {
                            ui.selectable_value(&mut doc.outfit, Some(*index), label);
                        }
                    });
            }
        });
    });
    if previous != (doc.kind, doc.outfit) {
        fields.load(doc);
        fields.selected = None;
        if previous.1 != doc.outfit && doc.outfit.is_some() && fields.section != Section::Hair {
            fields.section = Section::Outfit;
        }
    }

    ui.horizontal_wrapped(|ui| {
        for (section, label) in Section::ALL {
            if ui
                .selectable_label(fields.section == section, label)
                .clicked()
            {
                fields.section = section;
                fields.selected = None;
            }
        }
    });
    if let Some(message) = &fields.problem {
        ui.colored_label(egui::Color32::from_rgb(156, 34, 70), message);
    }
    if staged {
        ui.horizontal(|ui| {
            let count = fields.staged.len();
            if ui
                .add_enabled(
                    writable,
                    primary(format!(
                        "Apply {count} {}",
                        if count == 1 { "field" } else { "fields" }
                    )),
                )
                .clicked()
            {
                action = Some(Action::Apply);
            }
            if ui.button("Clear staged fields").clicked() {
                fields.discard_all();
                fields.problem = None;
                fields.reload_input();
            }
        });
    }
    if fields.stage_mutation != fields.saved_mutation
        && button(ui, "Retry saving staged fields", writable, false)
    {
        action = Some(Action::SaveStaged);
    }
    if fields.stage_mutation != fields.saved_mutation
        && fields.problem.is_some()
        && doc.head == doc.generation
        && doc.generation > 0
        && button(ui, "Discard local staging and reload", writable, false)
    {
        action = Some(Action::ReloadStaged);
    }

    let available = ui
        .available_height()
        .min(ui.clip_rect().bottom() - ui.cursor().top())
        .max(0.);
    if available > 10. {
        ui.columns(2, |columns| {
            browser(fields, doc.outfit, available, &mut columns[0]);
            egui::ScrollArea::vertical()
                .id_salt("draft-field-details")
                .max_height(available)
                .auto_shrink([false, false])
                .show(&mut columns[1], |ui| {
                    editor(fields, doc, writable, ui);
                    if fields.has_staged_changes() {
                        ui.separator();
                        staged_review(fields, doc, ui);
                    }
                });
        });
    }
    action
}

fn browser(fields: &mut FieldView, outfit: Option<usize>, height: f32, ui: &mut egui::Ui) {
    ui.add(
        egui::TextEdit::singleline(&mut fields.query)
            .hint_text("Find a field or native ID")
            .desired_width(f32::INFINITY),
    );
    let query = fields.query.trim().to_lowercase();
    let shown: Vec<_> = fields
        .fields
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            fields.section.contains(&row.native.path)
                && row.search.contains(&query)
                && (!matches!(fields.section, Section::Outfit | Section::Hair)
                    || outfit.is_none_or(|selected| {
                        outfit_id(&row.native.path)
                            .and_then(|id| fields.outfit_ids.get(&id).copied())
                            == Some(selected)
                    }))
        })
        .map(|(i, _)| i)
        .collect();
    if shown.is_empty() {
        fields.selected = None;
        ui.label(
            egui::RichText::new(if query.is_empty() {
                "No stored fields in this selection."
            } else {
                "No matching fields."
            })
            .color(SOFT),
        );
        return;
    }
    if !shown
        .iter()
        .any(|&i| fields.selected.as_ref() == Some(&fields.fields[i].native.path))
    {
        let path = fields.fields[shown[0]].native.path.clone();
        fields.select_field(&path);
    }
    let mut selected = None;
    egui::ScrollArea::vertical()
        .id_salt("draft-field-list")
        .max_height((height - 30.).max(0.))
        .auto_shrink([false, false])
        .show_rows(ui, 40., shown.len(), |ui, rows| {
            for index in rows {
                let row = &fields.fields[shown[index]];
                let is_selected = fields.selected.as_ref() == Some(&row.native.path);
                let changed = fields.staged.contains_key(&row.native.path);
                let full = display_value(&row.native.value);
                let (r,response)=ui.allocate_exact_size(egui::vec2(ui.available_width(),39.),egui::Sense::click());
                let p=ui.painter();
                let fill=if is_selected {SKY} else if response.hovered(){CANVAS}else{WHITE};
                p.rect_filled(r,7,fill);
                if is_selected||changed{
                    p.rect_filled(egui::Rect::from_min_size(r.min+egui::vec2(2.,5.),egui::vec2(3.,29.)),2,
                        if changed{EDIT_ACCENT}else{ACCENT});
                }
                let summary=if changed {"Staged".to_string()}else{
                    match &row.native.value {
                        SculptValue::Present => "Included".to_owned(),
                        SculptValue::Modifier{amount_bits:Some(bits)} if f32::from_bits(*bits).is_finite() =>
                            format!("{:.4}",f32::from_bits(*bits)),
                        SculptValue::Modifier{amount_bits:None}=>"Unset".to_owned(),
                        SculptValue::Text{..}=>"Components".to_owned(),
                        SculptValue::GeneticPart{..}=>"Inherited".to_owned(),
                        _=>full.clone(),
                    }
                };
                let split=(r.right()-(r.width()*0.30).clamp(74.,150.)).max(r.left()+4.);
                clipped(ui,egui::Rect::from_min_max(r.min+egui::vec2(12.,0.),egui::pos2(split-4.,r.bottom())),
                        &row.title,14.,if is_selected{BRAND}else{INK});
                if split+12. < r.right(){
                    clipped(ui,egui::Rect::from_min_max(egui::pos2(split,r.top()),r.max-egui::vec2(6.,0.)),
                            &summary,13.,if changed{EDIT_ACCENT}else{SOFT});
                }
                if let SculptValue::Modifier{amount_bits:Some(bits)}=&row.native.value{
                    let amount=f32::from_bits(*bits);
                    if (-1.0..=1.0).contains(&amount) && split-r.left()>50. {
                        let left=r.left()+12.;
                        let right=split-16.;
                        let center=(left+right)*0.5;
                        let y=r.bottom()-3.;
                        p.hline(left..=right,y,(2.,LINE));
                        let x=center+amount*(right-center);
                        p.hline(center.min(x)..=center.max(x),y,(2.,ACCENT));
                    }
                }
                response.widget_info(||egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel,true,
                    is_selected,format!("{} · {} · {full}",row.title,row.context)));
                if response.on_hover_text(format!("{}\n{full}",row.context)).clicked() {
                    selected = Some(row.native.path.clone());
                }
            }
        });
    if let Some(path) = selected {
        fields.select_field(&path);
    }
}

fn editor(fields: &mut FieldView, doc: &Document, writable: bool, ui: &mut egui::Ui) {
    let chosen = fields
        .selected
        .as_ref()
        .and_then(|path| fields.fields.iter().find(|row| &row.native.path == path))
        .map(|row| (row.title.clone(), row.context.clone(), row.native.clone()));
    if let Some((title, context, field)) = chosen {
        ui.label(egui::RichText::new(title).size(17.).strong().color(INK));
        text(ui, context, 12., SOFT);
        ui.label(format!("Stored · {}", display_value(&field.value)));
        let change = fields.staged.get(&field.path).cloned();
        if let Some(change) = &change {
            ui.label(
                egui::RichText::new(format!(
                    "Staged · {}",
                    change
                        .after
                        .as_ref()
                        .map(display_value)
                        .unwrap_or_else(|| "Remove field".into())
                ))
                .color(EDIT_ACCENT),
            );
        }
        let effective = fields
            .effective_value(&field.path)
            .cloned()
            .unwrap_or(field.value.clone());
        let mut action = None;
        ui.add_enabled_ui(writable, |ui| {
            if editable_value(ui, fields, &field.path, &effective) {
                action = Some(parse_value(&field.path, &effective, fields).map(Some));
            }
            ui.horizontal_wrapped(|ui| {
                if can_remove(&field.path) && ui.button("Stage removal").clicked() {
                    action = Some(Ok(None));
                }
                if change.is_some() && ui.button("Discard this change").clicked() {
                    fields.discard_field(&field.path);
                    fields.reload_input();
                    fields.problem = None;
                }
            });
        });
        if let Some(result) = action {
            match result {
                Ok(value) => {
                    if hair_edit::region(&field.path).is_some() {
                        if let Err(error) = hair_edit::stage(fields, doc, &field, value.as_ref()) {
                            fields.problem = Some(error);
                        }
                    } else {
                        fields.stage(field.path, value);
                        fields.reload_input();
                    }
                }
                Err(error) => fields.problem = Some(error),
            }
        }
    }
    if fields.target.is_some() && matches!(fields.section, Section::Shape | Section::Genetics) {
        ui.add_enabled_ui(writable, |ui| {
            ui.collapsing("Add native sculpt or modifier", |ui| add_field(fields, ui));
        });
    }
}

fn editable_value(
    ui: &mut egui::Ui,
    fields: &mut FieldView,
    path: &SculptPath,
    value: &SculptValue,
) -> bool {
    match value {
        SculptValue::Present => return false,
        SculptValue::Text { value } => {
            let old_axis = fields.axis;
            egui::ComboBox::from_id_salt("draft-physique-axis")
                .selected_text(format!("Stored component {}", old_axis + 1))
                .show_ui(ui, |ui| {
                    for (index, term) in value.split(',').enumerate() {
                        if !term.trim().is_empty() {
                            ui.selectable_value(
                                &mut fields.axis,
                                index,
                                format!("Component {}", index + 1),
                            );
                        }
                    }
                });
            if old_axis != fields.axis {
                fields.reload_input();
            }
            input(ui, "New component value", &mut fields.input[0]);
        }
        SculptValue::Float { .. } => input(ui, "New value", &mut fields.input[0]),
        SculptValue::Modifier { .. } => {
            input(ui, "Amount (leave blank to clear)", &mut fields.input[0])
        }
        SculptValue::Unsigned { .. } => input(ui, "New unsigned value", &mut fields.input[0]),
        SculptValue::Id { .. } if matches!(path, SculptPath::OutfitColor { .. }) => {
            if ui
                .checkbox(&mut fields.packed_color, "Edit packed color value")
                .changed()
            {
                fields.reload_input();
            }
            if fields.packed_color {
                input(ui, "New packed color", &mut fields.input[0]);
            } else {
                for (index, (_, label)) in AXES.iter().enumerate() {
                    input(ui, label, &mut fields.input[index]);
                }
            }
        }
        SculptValue::Id { .. } => input(ui, "New native ID (decimal or hex)", &mut fields.input[0]),
        SculptValue::GeneticPart { .. } => {
            input(ui, "Packed color (optional)", &mut fields.input[0]);
            input(ui, "Object ID (optional)", &mut fields.input[1]);
            input(ui, "Layer index (optional)", &mut fields.input[2]);
        }
    }
    ui.button(if hair_edit::region(path).is_some() {
        "Stage hair color"
    } else {
        "Stage change"
    })
    .clicked()
}

fn add_field(fields: &mut FieldView, ui: &mut egui::Ui) {
    let scope = if fields.section == Section::Genetics {
        SculptScope::Genetic
    } else {
        SculptScope::Visible
    };
    ui.horizontal(|ui| {
        ui.selectable_value(&mut fields.addition.modifier, false, "Sculpt / preset ID");
        ui.selectable_value(&mut fields.addition.modifier, true, "Modifier");
    });
    let groups = [
        ModifierGroup::Face,
        ModifierGroup::Body,
        ModifierGroup::AgedFace,
        ModifierGroup::AgedBody,
    ];
    if fields.addition.modifier {
        egui::ComboBox::from_id_salt("draft-add-modifier-group")
            .selected_text(group_name(groups[fields.addition.group]))
            .show_ui(ui, |ui| {
                for (i, group) in groups.iter().enumerate() {
                    ui.selectable_value(&mut fields.addition.group, i, group_name(*group));
                }
            });
    }
    input(ui, "Native ID (decimal or hex)", &mut fields.addition.id);
    if fields.addition.modifier {
        input(ui, "Amount (optional)", &mut fields.addition.amount);
    }
    if ui.button("Stage addition").clicked() {
        let result = (|| {
            let id = parse_id(&fields.addition.id)?;
            if id.0 == 0 {
                return Err("Choose a nonzero native ID.".to_string());
            }
            let (path, value) = if fields.addition.modifier {
                (
                    SculptPath::Modifier {
                        scope,
                        group: groups[fields.addition.group],
                        key: id,
                    },
                    SculptValue::Modifier {
                        amount_bits: optional(&fields.addition.amount, float_bits)?,
                    },
                )
            } else {
                (SculptPath::Sculpt { scope, id }, SculptValue::Present)
            };
            if fields.fields.iter().any(|row| row.native.path == path)
                || fields.staged.contains_key(&path)
            {
                return Err("The selected native field already exists; edit its row.".into());
            }
            Ok((path, value))
        })();
        match result {
            Ok((path, value)) => {
                fields.stage(path, Some(value));
                fields.addition = Addition::default();
            }
            Err(error) => fields.problem = Some(error),
        }
    }
}

fn staged_review(fields: &mut FieldView, doc: &Document, ui: &mut egui::Ui) {
    ui.label(
        egui::RichText::new("Staged in this form")
            .strong()
            .color(INK),
    );
    let Some(form) = doc.forms.get(doc.kind) else {
        return;
    };
    let mut discard = None;
    for (path, change) in &fields.staged {
        let (title, context) = field_label(path, &fields.outfit_ids, form);
        let response = ui.horizontal_wrapped(|ui| {
            let summary = match hair_edit::review_lanes(change) {
                Some(lanes) => format!("{title} · {lanes}"),
                None => {
                    let after = change
                        .after
                        .as_ref()
                        .map(display_value)
                        .unwrap_or_else(|| "Remove".into());
                    format!("{title} → {after}")
                }
            };
            ui.label(summary).on_hover_text(context);
            if ui.small_button("Discard").clicked() {
                discard = Some(path.clone());
            }
        });
        response
            .response
            .on_hover_text("This change is saved only when you apply staged fields.");
    }
    if let Some(path) = discard {
        fields.discard_field(&path);
        fields.reload_input();
        fields.problem = None;
    }
}

fn apply(h: &mut Workspace) -> Result<(), String> {
    save_active_staged(h)?;
    let doc = h.tabs.get(h.active).ok_or("Choose a draft.")?;
    if h.fields.stamp.as_ref() != Some(&FieldView::stamp(doc)) {
        return Err("The selected form or draft changed. Review the new fields.".into());
    }
    let target = h
        .fields
        .target
        .clone()
        .ok_or("The native form could not be verified.")?;
    let changes: Vec<_> = h.fields.staged.values().cloned().collect();
    let count = changes.len();
    if count == 0 {
        return Ok(());
    }
    let mut draft = doc.draft.as_ref().clone();
    let revision = draft.revision();
    draft
        .apply_sculpt_patches(revision, &[SculptPatch { target, changes }])
        .map_err(|e| e.to_string())?;
    if draft.revision() == revision {
        return Err("The staged values already match this draft.".into());
    }
    verify_member_only(doc, &draft)?;
    h.archive
        .as_mut()
        .ok_or("The recovery archive is unavailable.")?
        .permit_stage_advance(&doc.key, doc.generation, &h.fields.stage_version)?;
    let result = h.record(
        h.active,
        draft,
        &format!(
            "Edited {count} {}",
            if count == 1 { "field" } else { "fields" }
        ),
    );
    if let Some(archive) = h.archive.as_mut() {
        archive.cancel_stage_advance();
    }
    result
}

fn change_history(h: &mut Workspace, redo: bool) -> Result<(), String> {
    let doc = h.tabs.get(h.active).ok_or("Choose a draft.")?;
    let mut draft = doc.draft.as_ref().clone();
    let revision = draft.revision();
    if redo {
        draft.redo(revision)
    } else {
        draft.undo(revision)
    }
    .map_err(|e| e.to_string())?;
    verify_member_only(doc, &draft)?;
    h.record(
        h.active,
        draft,
        if redo {
            "Redid field edit"
        } else {
            "Undid field edit"
        },
    )
}

fn verify_member_only(doc: &Document, candidate: &ProjectDraft) -> Result<(), String> {
    let before = doc.draft.native_sims().map_err(|e| e.to_string())?;
    let after = candidate.native_sims().map_err(|e| e.to_string())?;
    if doc.member.index >= before.len()
        || before.len() != after.len()
        || before
            .iter()
            .zip(&after)
            .enumerate()
            .any(|(i, (a, b))| i != doc.member.index && a != b)
    {
        return Err("The edit affected another Sim or changed the household membership.".into());
    }
    Ok(())
}

fn export_path(doc: &Document) -> Option<PathBuf> {
    match doc.member.origin {
        Origin::Snapshot => None,
        Origin::Live => rfd::FileDialog::new()
            .set_title("Save an independent Live draft")
            .set_file_name("Sim.casdraft")
            .add_filter("External CAS draft", &["casdraft"])
            .save_file(),
        Origin::Save => rfd::FileDialog::new()
            .set_title("Choose a new save copy")
            .set_file_name("Edited household.save")
            .add_filter("Sims 4 save", &["save"])
            .save_file(),
        Origin::Tray => rfd::FileDialog::new()
            .set_title("Name a new project folder outside the game")
            .set_file_name("Edited household")
            .save_file(),
    }
}

fn primary(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text.into()).strong().color(WHITE))
        .min_size(egui::vec2(0., 35.))
        .fill(EDIT_ACCENT)
        .corner_radius(9)
}

fn input(ui: &mut egui::Ui, label: &str, value: &mut String) {
    ui.label(label);
    ui.add(egui::TextEdit::singleline(value).desired_width(f32::INFINITY));
}

fn group_name(group: ModifierGroup) -> &'static str {
    match group {
        ModifierGroup::Face => "Face",
        ModifierGroup::Body => "Body",
        ModifierGroup::AgedFace => "Aged face",
        ModifierGroup::AgedBody => "Aged body",
    }
}

fn outfit_id(path: &SculptPath) -> Option<u64> {
    match path {
        SculptPath::OutfitPart { outfit_id, .. }
        | SculptPath::OutfitColor { outfit_id, .. }
        | SculptPath::OutfitLayer { outfit_id, .. } => Some(outfit_id.0),
        _ => None,
    }
}

fn can_remove(path: &SculptPath) -> bool {
    outfit_id(path).is_none()
}

fn field_label(
    path: &SculptPath,
    outfits: &BTreeMap<u64, usize>,
    form: &model::Form,
) -> (String, String) {
    let outfit_label = |id: u64| {
        outfits
            .get(&id)
            .and_then(|i| form.outfits.iter().find(|(index, _)| index == i))
            .map(|(_, name)| name.split("  ·  ").next().unwrap_or(name).to_owned())
            .unwrap_or_else(|| format!("Outfit {id:#x}"))
    };
    match path {
        SculptPath::Sculpt { id, .. } => (
            format!("Sculpt {id}"),
            "Native sculpt / preset record".into(),
        ),
        SculptPath::Modifier { group, key, .. } => (
            format!("{} · {key}", group_name(*group)),
            "Native modifier amount".into(),
        ),
        SculptPath::Physique { .. } => (
            "Physique components".into(),
            "Each edit preserves all other stored components".into(),
        ),
        SculptPath::SkinTone => ("Skin tone".into(), "Skin tone resource ID".into()),
        SculptPath::SkinToneValueShift => (
            "Skin tone value shift".into(),
            "Native skin tone adjustment".into(),
        ),
        SculptPath::CustomTexture => (
            "Custom texture".into(),
            "Base appearance texture resource ID".into(),
        ),
        SculptPath::GeneticPart {
            list,
            body_type,
            part_id,
        } => (
            crate::library::body_label(*body_type),
            format!("{list:?} · Native part {part_id}"),
        ),
        SculptPath::OutfitPart {
            outfit_id,
            part_index,
            body_type,
        } => (
            format!("{} · Part", crate::library::body_label(*body_type)),
            format!("{} · Slot {}", outfit_label(outfit_id.0), part_index + 1),
        ),
        SculptPath::OutfitColor {
            outfit_id,
            part_index,
            body_type,
        } => (
            format!(
                "{} · Color",
                hair_edit::label(path)
                    .map(str::to_owned)
                    .unwrap_or_else(|| crate::library::body_label(*body_type))
            ),
            format!("{} · Slot {}", outfit_label(outfit_id.0), part_index + 1),
        ),
        SculptPath::OutfitLayer {
            outfit_id,
            part_index,
            body_type,
        } => (
            format!("{} · Layer", crate::library::body_label(*body_type)),
            format!("{} · Slot {}", outfit_label(outfit_id.0), part_index + 1),
        ),
    }
}

fn display_value(value: &SculptValue) -> String {
    match value {
        SculptValue::Present => "Included".into(),
        SculptValue::Id { value } => value.to_string(),
        SculptValue::Unsigned { value } => value.to_string(),
        SculptValue::Float { bits } => f32::from_bits(*bits).to_string(),
        SculptValue::Text { value } => value.clone(),
        SculptValue::Modifier { amount_bits } => amount_bits
            .map_or("No stored amount".into(), |bits| {
                f32::from_bits(bits).to_string()
            }),
        SculptValue::GeneticPart {
            color_shift,
            object_id,
            layer_id,
        } => {
            let mut properties = Vec::new();
            if let Some(value) = color_shift {
                properties.push(format!("Color {value}"));
            }
            if let Some(value) = object_id {
                properties.push(format!("Object {value}"));
            }
            if let Some(value) = layer_id {
                properties.push(format!("Layer {value}"));
            }
            if properties.is_empty() {
                "No optional values".into()
            } else {
                properties.join(" · ")
            }
        }
    }
}

fn edit_strings(path: &SculptPath, value: &SculptValue, axis: usize, packed: bool) -> [String; 4] {
    let mut result: [String; 4] = Default::default();
    match value {
        SculptValue::Present => {}
        SculptValue::Id { value } if matches!(path, SculptPath::OutfitColor { .. }) && !packed => {
            for (index, (axis, _)) in AXES.iter().enumerate() {
                result[index] = PackedColorShift(value.0).value(*axis).to_string();
            }
        }
        SculptValue::Text { value } => {
            result[0] = value.split(',').nth(axis).unwrap_or_default().trim().into()
        }
        SculptValue::Modifier { amount_bits } => {
            result[0] = amount_bits.map_or(String::new(), |bits| f32::from_bits(bits).to_string())
        }
        SculptValue::GeneticPart {
            color_shift,
            object_id,
            layer_id,
        } => {
            result[0] = color_shift.map_or(String::new(), |v| v.to_string());
            result[1] = object_id.map_or(String::new(), |v| v.to_string());
            result[2] = layer_id.map_or(String::new(), |v| v.to_string());
        }
        value => result[0] = display_value(value),
    }
    result
}

fn parse_value(
    path: &SculptPath,
    value: &SculptValue,
    fields: &FieldView,
) -> Result<SculptValue, String> {
    let input = &fields.input;
    Ok(match value {
        SculptValue::Present => SculptValue::Present,
        SculptValue::Id { value }
            if matches!(path, SculptPath::OutfitColor { .. }) && !fields.packed_color =>
        {
            let mut color = PackedColorShift(value.0);
            for (index, (axis, _)) in AXES.iter().enumerate() {
                let next = f32::from_bits(float_bits(&input[index])?);
                if next.to_bits() != color.value(*axis).to_bits() {
                    color = color
                        .replace_value(*axis, next)
                        .map_err(|e| e.to_string())?;
                }
            }
            SculptValue::Id {
                value: SaveId(color.0),
            }
        }
        SculptValue::Id { .. } => SculptValue::Id {
            value: parse_id(&input[0])?,
        },
        SculptValue::Unsigned { .. } => SculptValue::Unsigned {
            value: unsigned(&input[0])?,
        },
        SculptValue::Float { .. } => SculptValue::Float {
            bits: float_bits(&input[0])?,
        },
        SculptValue::Text { value } => SculptValue::Text {
            value: change_physique_axis(value, fields.axis, float_bits(&input[0])?)
                .map_err(|e| e.to_string())?,
        },
        SculptValue::Modifier { .. } => SculptValue::Modifier {
            amount_bits: optional(&input[0], float_bits)?,
        },
        SculptValue::GeneticPart { .. } => SculptValue::GeneticPart {
            color_shift: optional(&input[0], parse_id)?,
            object_id: optional(&input[1], parse_id)?,
            layer_id: optional(&input[2], unsigned)?,
        },
    })
}

fn parse_id(input: &str) -> Result<SaveId, String> {
    input.trim().parse::<SaveId>().map_err(|e| e.to_string())
}

fn unsigned(input: &str) -> Result<u32, String> {
    let value = parse_id(input)?.0;
    u32::try_from(value).map_err(|_| "The value does not fit the stored unsigned field.".into())
}

fn float_bits(input: &str) -> Result<u32, String> {
    let number = input
        .trim()
        .parse::<f32>()
        .map_err(|_| "Enter a native decimal value.".to_string())?;
    if !number.is_finite() {
        return Err("Enter a finite native decimal value.".into());
    }
    Ok(number.to_bits())
}

fn optional<T>(input: &str, parse: fn(&str) -> Result<T, String>) -> Result<Option<T>, String> {
    if input.trim().is_empty() {
        Ok(None)
    } else {
        parse(input).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_tray::saves::SaveDraftSource;

    fn staged_document() -> (Document, FieldView) {
        let id = 47u64;
        let mut native = vec![9];
        native.extend(id.to_le_bytes());
        native.extend([0x50, 11]);
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(".local/draft-history/native-staged-edit-fixture.save");
        let source = SaveDraftSource {
            path: path.clone(),
            revision: "ab".repeat(32),
            household_id: None,
            sim_ids: vec![SaveId(id)],
        };
        let draft = ProjectDraft::recover_save_revision(
            source.clone(),
            vec![native.clone()],
            vec![native],
            4,
        )
        .unwrap();
        let card = Card {
            source: Source::Recovered(Arc::new(draft)),
            origin: Origin::Save,
            path,
            family: "Fixture".into(),
            family_id: "fixture".into(),
            name: "Fixture Sim".into(),
            label: "Save".into(),
            search: String::new(),
            id,
            index: 0,
            avatar: None,
            pixels: None,
            editor_preview: false,
            revision: source.revision,
        };
        let mut doc = Document::open(card).unwrap();
        doc.key = "fixture-tab".into();
        doc.generation = 3;
        doc.head = 2;
        let mut fields = FieldView::default();
        fields.load(&doc);
        fields.stage(
            SculptPath::SkinTone,
            Some(SculptValue::Id { value: SaveId(42) }),
        );
        (doc, fields)
    }

    #[test]
    fn checkpoint_restores_the_review_without_touching_the_native_revision() {
        let (doc, fields) = staged_document();
        assert_eq!(FieldView::default().checkpoint(&doc).unwrap(), None);
        let before = doc.draft.native_sims().unwrap()[0].to_vec();
        let checkpoint = fields.checkpoint(&doc).unwrap().unwrap();
        let recovered = FieldView::from_checkpoint(&doc, &checkpoint).unwrap();
        assert_eq!(recovered.staged, fields.staged);
        assert_eq!(recovered.checkpoint(&doc).unwrap(), Some(checkpoint));
        assert_eq!(doc.draft.native_sims().unwrap()[0], before);
        assert_eq!(doc.draft.revision(), 4);
    }

    #[test]
    fn checkpoint_refuses_foreign_owners_revisions_and_conflicting_rows() {
        let (mut doc, fields) = staged_document();
        let wire = fields.checkpoint(&doc).unwrap().unwrap();
        doc.generation += 1;
        assert!(fields.checkpoint(&doc).is_err());
        assert!(FieldView::from_checkpoint(&doc, &wire).is_err());
        doc.generation -= 1;
        let expected: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        for (key, value) in [
            ("tab", serde_json::json!("another-tab")),
            ("head", serde_json::json!(1)),
            ("form", serde_json::json!(1)),
            ("sim_index", serde_json::json!(1)),
            ("source_revision", serde_json::json!("f".repeat(64))),
        ] {
            let mut changed = expected.clone();
            changed["owner"][key] = value;
            assert!(
                FieldView::from_checkpoint(&doc, &serde_json::to_vec(&changed).unwrap()).is_err(),
                "{key}"
            );
        }
        for key in ["sim_revision", "form_revision"] {
            let mut changed = expected.clone();
            changed["target"][key] = serde_json::json!("0".repeat(64));
            assert!(
                FieldView::from_checkpoint(&doc, &serde_json::to_vec(&changed).unwrap()).is_err(),
                "{key}"
            );
        }
        let mut changed = expected.clone();
        changed["outfit"] = serde_json::json!(5);
        assert!(FieldView::from_checkpoint(&doc, &serde_json::to_vec(&changed).unwrap()).is_err());
        let mut changed = expected;
        let first = changed["changes"][0].clone();
        changed["changes"].as_array_mut().unwrap().push(first);
        assert!(FieldView::from_checkpoint(&doc, &serde_json::to_vec(&changed).unwrap()).is_err());
        assert!(FieldView::from_checkpoint(&doc, &wire).is_ok());
    }

    #[test]
    fn first_stage_creates_and_binds_the_original_without_advancing_native_history() {
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let (mut doc, _) = staged_document();
        doc.generation = 0;
        doc.head = 0;
        let before = doc.draft.native_sims().unwrap()[0].to_vec();
        let mut fields = FieldView::default();
        fields.load(&doc);
        fields.stage(
            SculptPath::SkinTone,
            Some(SculptValue::Id { value: SaveId(42) }),
        );
        let fixture = Fixture(
            doc.member
                .path
                .parent()
                .unwrap()
                .join("fixtures")
                .join(model::new_id()),
        );
        let mut archive = Archive::open(&fixture.0).unwrap();
        save_tab(&mut archive, &mut doc, &mut fields).unwrap();
        assert_eq!((doc.generation, doc.head), (1, 1));
        assert_eq!(archive.history(&doc.key).unwrap().len(), 1);
        drop(archive);
        let mut archive = Archive::open(&fixture.0).unwrap();
        let staged = archive.staged(&doc.key, 1).unwrap();
        let checkpoint = staged.checkpoint.as_deref().unwrap();
        assert_eq!(
            FieldView::from_checkpoint(&doc, checkpoint).unwrap().staged,
            fields.staged
        );
        assert_eq!(doc.draft.native_sims().unwrap()[0], before);
        fields.discard_all();
        save_tab(&mut archive, &mut doc, &mut fields).unwrap();
        assert!(archive.staged(&doc.key, 1).unwrap().checkpoint.is_none());
        assert_eq!(archive.history(&doc.key).unwrap().len(), 1);
    }

    #[test]
    fn physique_edit_preserves_other_terms_and_field_spacing() {
        let path = SculptPath::Physique {
            scope: SculptScope::Visible,
        };
        let value = SculptValue::Text {
            value: "0.00, +.7 ,   -0.0 ,".into(),
        };
        let mut fields = FieldView {
            axis: 1,
            input: edit_strings(&path, &value, 1, false),
            ..Default::default()
        };
        fields.input[0] = "0.375".into();
        assert_eq!(
            parse_value(&path, &value, &fields).unwrap(),
            SculptValue::Text {
                value: "0.00, 0.375 ,   -0.0 ,".into()
            }
        );
        fields.input[0] = "inf".into();
        assert!(parse_value(&path, &value, &fields).is_err());
    }

    #[test]
    fn editing_one_color_lane_keeps_every_other_native_bit() {
        let path = SculptPath::OutfitColor {
            outfit_id: SaveId(2),
            part_index: 0,
            body_type: 9,
        };
        let original = PackedColorShift(0x5ABC_B987_8765_7ABC);
        let value = SculptValue::Id {
            value: SaveId(original.0),
        };
        let mut fields = FieldView {
            input: edit_strings(&path, &value, 0, false),
            ..Default::default()
        };
        fields.input[1] = "0.125".into();
        let replacement = original.replace_value(Axis::Saturation, 0.125).unwrap();
        assert_eq!(
            parse_value(&path, &value, &fields).unwrap(),
            SculptValue::Id {
                value: SaveId(replacement.0)
            }
        );
        assert_eq!(
            replacement.0 & 0xFFFF_FFFF_0000_FFFF,
            original.0 & 0xFFFF_FFFF_0000_FFFF
        );
    }

    #[test]
    fn staging_keeps_the_first_known_value_across_successive_edits() {
        let path = SculptPath::SkinTone;
        let original = SculptValue::Id {
            value: SaveId(0xFFFF_FFFF_FFFF_FFF0),
        };
        let mut fields = FieldView {
            fields: vec![Field {
                native: SculptField {
                    path: path.clone(),
                    value: original.clone(),
                },
                title: String::new(),
                context: String::new(),
                search: String::new(),
            }],
            ..Default::default()
        };
        let edit = SculptValue::Id {
            value: parse_id("0xfffffffffffffff8").unwrap(),
        };
        fields.stage(path.clone(), Some(edit.clone()));
        fields.stage(path.clone(), None);
        fields.stage(path.clone(), Some(edit.clone()));
        assert_eq!(fields.staged[&path].before, Some(original.clone()));
        assert_eq!(fields.staged[&path].after, Some(edit));
        fields.stage(path, Some(original));
        assert!(fields.staged.is_empty());
        assert_ne!(fields.stage_mutation, fields.saved_mutation);
    }
}
