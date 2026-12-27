//! Review explicit field pairs as one staged edit on the recipient tab.

use super::*;
use external_cas_tray::sculpt_edit::{
    PackedColorChannel, SculptCopyMember, SculptFieldCopy, SculptSnapshot, plan_sculpt_field_copies,
};

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    tab: String,
    form: usize,
    outfit: Option<usize>,
}

impl Scope {
    fn of(doc: &Document) -> Self {
        Self {
            tab: doc.key.clone(),
            form: doc.kind,
            outfit: doc.outfit,
        }
    }

    fn document<'a>(&self, tabs: &'a [Document]) -> Result<&'a Document, String> {
        tabs.iter()
            .find(|d| d.key == self.tab)
            .ok_or_else(|| "The selected draft tab is no longer open.".into())
    }

    fn matches(&self, path: &SculptPath, view: &EndpointView) -> bool {
        self.outfit.is_none_or(|index| {
            outfit_id(path).is_none_or(|id| view.outfit_ids.get(&id) == Some(&index))
        })
    }
}

struct EndpointView {
    stamp: Stamp,
    target: SculptTarget,
    shape: [Option<u32>; 3],
    rows: Vec<Field>,
    outfit_ids: BTreeMap<u64, usize>,
}

impl EndpointView {
    fn read(scope: &Scope, tabs: &[Document]) -> Result<Self, String> {
        let doc = scope.document(tabs)?;
        let form = doc
            .forms
            .get(scope.form)
            .ok_or("The selected appearance form is absent.")?;
        if scope
            .outfit
            .is_some_and(|index| !form.outfits.iter().any(|(i, _)| *i == index))
        {
            return Err("The selected outfit is absent.".into());
        }
        let mut view = FieldView::default();
        view.load_form(doc, scope.form, scope.outfit);
        if let Some(error) = view.problem {
            return Err(error);
        }
        let member = doc
            .draft
            .appearance()
            .map_err(|e| e.to_string())?
            .into_iter()
            .nth(doc.member.index)
            .ok_or("The draft cannot identify the selected Sim.")?;
        Ok(Self {
            stamp: view.stamp.ok_or("The draft has no native editor stamp.")?,
            target: view
                .target
                .ok_or("The selected form has no native identity.")?,
            shape: [member.extended_species, member.age, member.gender],
            rows: view.fields,
            outfit_ids: view.outfit_ids,
        })
    }

    fn snapshot(&self) -> SculptSnapshot {
        SculptSnapshot {
            target: self.target.clone(),
            fields: self.rows.iter().map(|field| field.native.clone()).collect(),
        }
    }

    fn value(&self, path: &SculptPath) -> Option<&SculptValue> {
        self.rows
            .iter()
            .find(|row| &row.native.path == path)
            .map(|row| &row.native.value)
    }

    fn verify(&self, scope: &Scope, tabs: &[Document]) -> Result<(), String> {
        let doc = scope.document(tabs)?;
        if self.stamp != FieldView::form_stamp(doc, scope.form)
            || doc
                .forms
                .get(scope.form)
                .is_none_or(|form| form.selector != self.target.form)
            || doc.pin()? != self.target.sim_revision
        {
            return Err("A reviewed draft changed. Refresh its fields and review again.".into());
        }
        Ok(())
    }
}

struct Endpoint {
    scope: Scope,
    loaded: std::result::Result<EndpointView, String>,
    query: String,
    selected: Option<SculptPath>,
}

impl Endpoint {
    fn new(scope: Scope, tabs: &[Document]) -> Self {
        let loaded = EndpointView::read(&scope, tabs);
        Self {
            scope,
            loaded,
            query: String::new(),
            selected: None,
        }
    }

    fn view(&self) -> Result<&EndpointView, String> {
        self.loaded.as_ref().map_err(Clone::clone)
    }
}

struct Preview {
    patch: SculptPatch,
    captions: BTreeMap<SculptPath, String>,
}

pub(super) struct Dialog {
    source: Endpoint,
    recipient: Endpoint,
    category: Option<Section>,
    tattoos: bool,
    member: SculptCopyMember,
    pairs: Vec<SculptFieldCopy>,
    preview: Option<Preview>,
    problem: Option<String>,
}

impl Dialog {
    pub(super) fn open(workspace: &Workspace) -> Option<Self> {
        let recipient = workspace.tabs.get(workspace.active)?;
        let source = workspace
            .source
            .filter(|&i| i != workspace.active)
            .and_then(|i| workspace.tabs.get(i))
            .or_else(|| {
                workspace
                    .tabs
                    .iter()
                    .find(|document| document.key != recipient.key)
            })?;
        Some(Self {
            source: Endpoint::new(Scope::of(source), &workspace.tabs),
            recipient: Endpoint::new(Scope::of(recipient), &workspace.tabs),
            category: None,
            tattoos: false,
            member: SculptCopyMember::Whole,
            pairs: Vec::new(),
            preview: None,
            problem: None,
        })
    }

    fn clear_preview(&mut self) {
        self.preview = None;
        self.problem = None;
    }

    fn verify(&self, tabs: &[Document]) -> Result<(), String> {
        if self.source.scope.tab == self.recipient.scope.tab {
            return Err("Choose two distinct open draft tabs.".into());
        }
        let source = self.source.view()?;
        let target = self.recipient.view()?;
        source.verify(&self.source.scope, tabs)?;
        target.verify(&self.recipient.scope, tabs)?;
        if source
            .shape
            .iter()
            .zip(target.shape)
            .any(|(a, b)| matches!((a, b), (Some(a), Some(b)) if *a != b))
        {
            return Err(
                "The selected Sims have different native species, age, or gender settings.".into(),
            );
        }
        Ok(())
    }

    fn candidate(&self, pairs: &[SculptFieldCopy]) -> Result<SculptPatch, String> {
        let source = self.source.view()?;
        let recipient = self.recipient.view()?;
        if pairs.iter().any(|pair| {
            !self.source.scope.matches(&pair.source, source)
                || !self.recipient.scope.matches(&pair.target, recipient)
        }) {
            return Err("A selected field belongs to a different outfit.".into());
        }
        plan_sculpt_field_copies(&source.snapshot(), &recipient.snapshot(), pairs)
            .map_err(|error| error.to_string())
    }

    fn add_pair(&mut self, tabs: &[Document], pair: SculptFieldCopy) -> Result<(), String> {
        self.verify(tabs)?;
        if self
            .candidate(std::slice::from_ref(&pair))?
            .changes
            .is_empty()
        {
            return Err("The selected fields already have the same value.".into());
        }
        let mut pairs = self.pairs.clone();
        pairs.push(pair);
        self.candidate(&pairs)?;
        self.pairs = pairs;
        self.clear_preview();
        Ok(())
    }

    fn review(&mut self, tabs: &[Document]) -> Result<(), String> {
        self.preview = None;
        self.verify(tabs)?;
        let patch = self.candidate(&self.pairs)?;
        if patch.changes.is_empty() {
            return Err("Choose a field pair that changes the recipient.".into());
        }
        let recipient = self.recipient.scope.document(tabs)?;
        let native = recipient.draft.native_sims().map_err(|e| e.to_string())?;
        preview_sculpt_patch(native[recipient.member.index], &patch).map_err(|e| e.to_string())?;
        let view = self.recipient.view()?;
        let form = &recipient.forms[self.recipient.scope.form];
        let captions = patch
            .changes
            .iter()
            .map(|change| {
                let (label, context) = field_label(&change.path, &view.outfit_ids, form);
                (change.path.clone(), format!("{label} · {context}"))
            })
            .collect();
        self.preview = Some(Preview { patch, captions });
        self.problem = None;
        Ok(())
    }

    fn stage(&self, workspace: &mut Workspace) -> Result<(), String> {
        self.verify(&workspace.tabs)?;
        let preview = self
            .preview
            .as_ref()
            .ok_or("Review the selected fields before staging.")?;
        if workspace.archive.is_none() {
            return Err("The recovery archive is unavailable.".into());
        }
        let source = self.source.scope.document(&workspace.tabs)?;
        let recipient = self.recipient.scope.document(&workspace.tabs)?;
        model::verify_target(source)?;
        model::verify_target(recipient)?;
        let index = workspace
            .tabs
            .iter()
            .position(|d| d.key == self.recipient.scope.tab)
            .unwrap();
        let existing = if workspace.active == index {
            Some(&workspace.fields)
        } else {
            workspace.staged_tabs.get(&recipient.key)
        };
        let existing = existing.filter(|fields| fields.has_staged_changes());
        let target_view = self.recipient.view()?;
        if let Some(existing) = existing {
            if existing.stamp.as_ref() != Some(&target_view.stamp)
                || existing.target.as_ref() != Some(&preview.patch.target)
            {
                return Err(
                    "The recipient has staged fields in a different form or revision.".into(),
                );
            }
            if preview.patch.changes.iter().any(|change| {
                existing.staged.contains_key(&change.path)
                    || existing.outfit_scope.is_some_and(|index| {
                        outfit_id(&change.path)
                            .is_some_and(|id| target_view.outfit_ids.get(&id) != Some(&index))
                    })
            }) {
                return Err(
                    "A copied field overlaps the recipient’s staged edits or outfit selection."
                        .into(),
                );
            }
        }
        let combined = SculptPatch {
            target: preview.patch.target.clone(),
            changes: existing
                .into_iter()
                .flat_map(|fields| fields.staged.values())
                .chain(&preview.patch.changes)
                .cloned()
                .collect(),
        };
        let bytes = recipient.draft.native_sims().map_err(|e| e.to_string())?;
        preview_sculpt_patch(bytes[recipient.member.index], &combined)
            .map_err(|e| e.to_string())?;

        workspace.select(index);
        if !workspace.fields.has_staged_changes() {
            let doc = &mut workspace.tabs[index];
            doc.kind = self.recipient.scope.form;
            doc.outfit = self.recipient.scope.outfit;
            workspace.fields.load(doc);
        }
        for change in &preview.patch.changes {
            workspace
                .fields
                .staged
                .insert(change.path.clone(), change.clone());
        }
        workspace.fields.stage_mutation = workspace.fields.stage_mutation.wrapping_add(1);
        workspace.fields.problem = None;
        workspace.fields.reload_input();
        workspace.page = Page::Draft;
        let count = preview.patch.changes.len();
        workspace.status = format!(
            "{count} copied {} staged for review",
            if count == 1 { "field" } else { "fields" },
        );
        if let Err(error) = save_active_staged(workspace) {
            workspace.fields.problem = Some(error);
        }
        Ok(())
    }
}

fn tab_name(index: usize, doc: &Document) -> String {
    format!("{} · {} · {}", index + 1, doc.member.name, doc.edited)
}

fn scope_picker(
    ui: &mut egui::Ui,
    label: &str,
    endpoint: &mut Endpoint,
    tabs: &[Document],
    other: &str,
) {
    ui.strong(label);
    let mut next = endpoint.scope.clone();
    let selected = tabs
        .iter()
        .enumerate()
        .find(|(_, doc)| doc.key == next.tab)
        .map(|(i, doc)| tab_name(i, doc))
        .unwrap_or_else(|| "Choose an open draft".into());
    egui::ComboBox::from_id_salt((label, "tab"))
        .selected_text(selected)
        .show_ui(ui, |ui| {
            for (index, doc) in tabs.iter().enumerate().filter(|(_, doc)| doc.key != other) {
                if ui
                    .selectable_label(next.tab == doc.key, tab_name(index, doc))
                    .clicked()
                {
                    next = Scope::of(doc);
                }
            }
        });
    if let Ok(doc) = next.document(tabs) {
        let old_form = next.form;
        egui::ComboBox::from_id_salt((label, "form"))
            .selected_text(
                doc.forms
                    .get(next.form)
                    .map_or("Choose a form", |form| form.name.as_str()),
            )
            .show_ui(ui, |ui| {
                for (index, form) in doc.forms.iter().enumerate() {
                    ui.selectable_value(&mut next.form, index, &form.name);
                }
            });
        if next.form != old_form {
            next.outfit = None;
        }
        if let Some(form) = doc.forms.get(next.form) {
            let current = form
                .outfits
                .iter()
                .find(|(index, _)| next.outfit == Some(*index))
                .map_or("All outfits", |(_, name)| name.as_str());
            egui::ComboBox::from_id_salt((label, "outfit"))
                .selected_text(current)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut next.outfit, None, "All outfits");
                    for (index, label) in &form.outfits {
                        ui.selectable_value(&mut next.outfit, Some(*index), label);
                    }
                });
        }
    }
    if next != endpoint.scope {
        *endpoint = Endpoint::new(next, tabs);
    }
}

fn is_tattoo(path: &SculptPath) -> bool {
    let body = match path {
        SculptPath::OutfitPart { body_type, .. }
        | SculptPath::OutfitColor { body_type, .. }
        | SculptPath::OutfitLayer { body_type, .. }
        | SculptPath::GeneticPart { body_type, .. } => *body_type,
        _ => return false,
    };
    (0x2d..=0x36).contains(&body)
        || crate::library::body_label(body)
            .to_ascii_lowercase()
            .contains("tattoo")
}

fn browse_endpoint(
    ui: &mut egui::Ui,
    label: &str,
    endpoint: &mut Endpoint,
    category: Option<Section>,
    tattoos: bool,
) {
    ui.add(
        egui::TextEdit::singleline(&mut endpoint.query)
            .hint_text(format!("Find {label} fields"))
            .desired_width(f32::INFINITY),
    );
    let query = endpoint.query.trim().to_lowercase();
    let view = match &endpoint.loaded {
        Ok(view) => view,
        Err(error) => {
            text(ui, error, 14., ROSE);
            return;
        }
    };
    let rows = view
        .rows
        .iter()
        .filter(|row| {
            endpoint.scope.matches(&row.native.path, view)
                && category.is_none_or(|section| section.contains(&row.native.path))
                && (!tattoos || is_tattoo(&row.native.path))
                && row.search.contains(&query)
        })
        .collect::<Vec<_>>();
    if rows.is_empty() {
        text(ui, "No matching native fields.", 14., SOFT);
    }
    egui::ScrollArea::vertical()
        .id_salt((label, "fields"))
        .max_height(230.)
        .show_rows(ui, 35., rows.len(), |ui, visible| {
            for row in &rows[visible] {
                let selected = endpoint.selected.as_ref() == Some(&row.native.path);
                let caption = format!("{} · {}", row.title, row.context);
                let button = egui::Button::selectable(selected, &caption).truncate();
                if ui
                    .add_sized([ui.available_width(), 35.], button)
                    .on_hover_text(format!("{caption}\n{}", display_value(&row.native.value)))
                    .clicked()
                {
                    endpoint.selected = Some(row.native.path.clone());
                }
            }
        });
}

fn channel_name(channel: PackedColorChannel) -> &'static str {
    match channel {
        PackedColorChannel::Hue => "Hue",
        PackedColorChannel::Saturation => "Saturation",
        PackedColorChannel::Brightness => "Brightness",
        PackedColorChannel::Opacity => "Opacity",
    }
}

fn channel_axis(channel: PackedColorChannel) -> Axis {
    match channel {
        PackedColorChannel::Hue => Axis::Hue,
        PackedColorChannel::Saturation => Axis::Saturation,
        PackedColorChannel::Brightness => Axis::Brightness,
        PackedColorChannel::Opacity => Axis::Opacity,
    }
}

fn member_name(member: SculptCopyMember) -> String {
    match member {
        SculptCopyMember::Whole => "Entire field".into(),
        SculptCopyMember::ColorChannel { channel } => channel_name(channel).into(),
        SculptCopyMember::PhysiqueAxis { index } => format!("Physique axis {}", index + 1),
        SculptCopyMember::GeneticColor => "Inherited color".into(),
        SculptCopyMember::GeneticLayer => "Inherited layer".into(),
    }
}

fn offered_members(path: &SculptPath, value: &SculptValue) -> Vec<SculptCopyMember> {
    let mut members = vec![SculptCopyMember::Whole];
    if matches!(path, SculptPath::GeneticPart { .. }) {
        members.extend([
            SculptCopyMember::GeneticColor,
            SculptCopyMember::GeneticLayer,
        ]);
    }
    if matches!(path, SculptPath::OutfitColor { .. })
        || matches!(
            value,
            SculptValue::GeneticPart {
                color_shift: Some(_),
                ..
            }
        )
    {
        members.extend(
            [
                PackedColorChannel::Hue,
                PackedColorChannel::Saturation,
                PackedColorChannel::Brightness,
                PackedColorChannel::Opacity,
            ]
            .into_iter()
            .map(|channel| SculptCopyMember::ColorChannel { channel }),
        );
    }
    if let (SculptPath::Physique { .. }, SculptValue::Text { value }) = (path, value) {
        members.extend(value.split(',').enumerate().filter_map(|(index, term)| {
            term.trim()
                .parse::<f32>()
                .ok()
                .filter(|value| value.is_finite())
                .map(|_| SculptCopyMember::PhysiqueAxis { index })
        }));
    }
    members
}

fn member_value(value: Option<&SculptValue>, member: SculptCopyMember) -> String {
    let Some(value) = value else {
        return "Absent".into();
    };
    match (value, member) {
        (SculptValue::Id { value }, SculptCopyMember::ColorChannel { channel })
        | (
            SculptValue::GeneticPart {
                color_shift: Some(value),
                ..
            },
            SculptCopyMember::ColorChannel { channel },
        ) => PackedColorShift(value.0)
            .value(channel_axis(channel))
            .to_string(),
        (SculptValue::Text { value }, SculptCopyMember::PhysiqueAxis { index }) => value
            .split(',')
            .nth(index)
            .unwrap_or_default()
            .trim()
            .to_owned(),
        (SculptValue::GeneticPart { color_shift, .. }, SculptCopyMember::GeneticColor) => {
            color_shift.map_or_else(|| "Absent".into(), |value| value.to_string())
        }
        (SculptValue::GeneticPart { layer_id, .. }, SculptCopyMember::GeneticLayer) => {
            layer_id.map_or_else(|| "Absent".into(), |value| value.to_string())
        }
        _ => display_value(value),
    }
}

fn field_title(endpoint: &Endpoint, path: &SculptPath, tabs: &[Document]) -> String {
    let Ok(view) = endpoint.view() else {
        return "Unavailable field".into();
    };
    if let Some(row) = view.rows.iter().find(|row| &row.native.path == path) {
        return format!("{} · {}", row.title, row.context);
    }
    let form = endpoint
        .scope
        .document(tabs)
        .ok()
        .and_then(|doc| doc.forms.get(endpoint.scope.form));
    form.map_or_else(
        || "Unavailable field".into(),
        |form| {
            let (title, context) = field_label(path, &view.outfit_ids, form);
            format!("{title} · {context} · Absent")
        },
    )
}

#[derive(Clone, Copy)]
enum DialogAction {
    Close,
    Stage,
}

impl Dialog {
    fn draw(&mut self, ui: &mut egui::Ui, tabs: &[Document]) -> Option<DialogAction> {
        style(ui);
        ui.set_width((ui.ctx().content_rect().width() - 45.).clamp(320., 850.));
        title(ui, "Copy selected fields");
        ui.horizontal_wrapped(|ui| {
            if ui
                .selectable_label(self.category.is_none() && !self.tattoos, "All fields")
                .clicked()
            {
                self.tattoos = false;
                self.category = None;
            }
            for (section, label) in Section::ALL {
                if ui
                    .selectable_label(self.category == Some(section) && !self.tattoos, label)
                    .clicked()
                {
                    self.category = Some(section);
                    self.tattoos = false;
                }
            }
            if ui.selectable_label(self.tattoos, "Tattoos").clicked() {
                self.tattoos = true;
                self.category = None;
            }
        });
        let old_source = self.source.scope.clone();
        let old_recipient = self.recipient.scope.clone();
        let old_field = self.source.selected.clone();
        ui.columns(2, |columns| {
            columns[0].add_enabled_ui(self.pairs.is_empty(), |ui| {
                scope_picker(
                    ui,
                    "Source",
                    &mut self.source,
                    tabs,
                    &self.recipient.scope.tab,
                );
            });
            columns[1].add_enabled_ui(self.pairs.is_empty(), |ui| {
                scope_picker(
                    ui,
                    "Recipient",
                    &mut self.recipient,
                    tabs,
                    &self.source.scope.tab,
                );
            });
            browse_endpoint(
                &mut columns[0],
                "source",
                &mut self.source,
                self.category,
                self.tattoos,
            );
            browse_endpoint(
                &mut columns[1],
                "recipient",
                &mut self.recipient,
                self.category,
                self.tattoos,
            );
        });
        if self.source.scope != old_source || self.recipient.scope != old_recipient {
            self.clear_preview();
        }
        if self.source.selected != old_field {
            self.member = SculptCopyMember::Whole;
            self.recipient.selected = None;
        }

        if let Some(source) = self.source.selected.clone() {
            let members = self
                .source
                .view()
                .ok()
                .and_then(|view| view.value(&source))
                .map(|value| offered_members(&source, value))
                .unwrap_or_default();
            if !members.contains(&self.member) {
                self.member = SculptCopyMember::Whole;
            }
            ui.horizontal_wrapped(|ui| {
                egui::ComboBox::from_id_salt("copy-field-member")
                    .selected_text(member_name(self.member))
                    .show_ui(ui, |ui| {
                        for member in members {
                            ui.selectable_value(&mut self.member, member, member_name(member));
                        }
                    });
                let can_match = outfit_id(&source).is_none()
                    || self.recipient.view().is_ok_and(|view| {
                        view.value(&source).is_some() && self.recipient.scope.matches(&source, view)
                    });
                if button(ui, "Match recipient field", can_match, false) {
                    self.recipient.selected = Some(source.clone());
                }
                if button(ui, "Add field", self.recipient.selected.is_some(), false)
                    && let Some(target) = self.recipient.selected.clone()
                    && let Err(error) = self.add_pair(
                        tabs,
                        SculptFieldCopy {
                            source,
                            target,
                            member: self.member,
                        },
                    )
                {
                    self.problem = Some(error);
                }
            });
        }
        self.draw_review(ui, tabs);
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            if button(ui, "Cancel", true, false) {
                action = Some(DialogAction::Close);
            }
            if button(ui, "Refresh fields", true, false) {
                self.source = Endpoint::new(self.source.scope.clone(), tabs);
                self.recipient = Endpoint::new(self.recipient.scope.clone(), tabs);
                self.pairs.clear();
                self.clear_preview();
            }
            if button(ui, "Review", !self.pairs.is_empty(), false)
                && let Err(error) = self.review(tabs)
            {
                self.problem = Some(error);
            }
            if button(ui, "Stage reviewed fields", self.preview.is_some(), true) {
                action = Some(DialogAction::Stage);
            }
        });
        if let Some(problem) = &self.problem {
            text(ui, problem, 14., ROSE);
        }
        action
    }

    fn draw_review(&mut self, ui: &mut egui::Ui, tabs: &[Document]) {
        let mut remove = None;
        if !self.pairs.is_empty() {
            ui.separator();
            egui::ScrollArea::vertical()
                .id_salt("copy-field-review")
                .max_height(150.)
                .show(ui, |ui| {
                    if let Some(preview) = &self.preview {
                        for change in &preview.patch.changes {
                            let label = preview
                                .captions
                                .get(&change.path)
                                .cloned()
                                .unwrap_or_default();
                            ui.strong(label);
                            for pair in self.pairs.iter().filter(|pair| pair.target == change.path)
                            {
                                let before = member_value(change.before.as_ref(), pair.member);
                                let after = member_value(change.after.as_ref(), pair.member);
                                if before != after {
                                    ui.label(format!(
                                        "{} · {before} → {after}",
                                        member_name(pair.member)
                                    ));
                                }
                            }
                        }
                    }
                    for (index, pair) in self.pairs.iter().enumerate() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(format!(
                                "{} → {} · {}",
                                field_title(&self.source, &pair.source, tabs),
                                field_title(&self.recipient, &pair.target, tabs),
                                member_name(pair.member),
                            ));
                            if ui.small_button("Remove").clicked() {
                                remove = Some(index);
                            }
                        });
                    }
                });
        }
        if let Some(index) = remove {
            self.pairs.remove(index);
            self.clear_preview();
        }
    }
}

pub(super) fn show(workspace: &mut Workspace, ctx: &egui::Context) {
    let Some(mut dialog) = workspace.fields.copy.take() else {
        return;
    };
    let result = egui::Modal::new(egui::Id::new("workspace-copy-fields"))
        .show(ctx, |ui| dialog.draw(ui, &workspace.tabs));
    match result.inner {
        Some(DialogAction::Close) => {}
        Some(DialogAction::Stage) => {
            if let Err(error) = dialog.stage(workspace) {
                dialog.problem = Some(error);
                workspace.fields.copy = Some(dialog);
            }
        }
        None if result.should_close() => {}
        None => workspace.fields.copy = Some(dialog),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use external_cas_tray::{saves::SaveDocument, sha256};
    use std::fs;

    fn native(document: &Document) -> Vec<u8> {
        document.draft.native_sims().unwrap()[document.member.index].to_vec()
    }

    fn edit_color(workspace: &mut Workspace, i: usize, path: &SculptPath, mask: u64) -> u64 {
        workspace.select(i);
        let mut draft = workspace.tabs[i].draft.as_ref().clone();
        let snapshot =
            inspect_sculpt_fields(&native(&workspace.tabs[i]), SaveFormSelector::Base).unwrap();
        let before = snapshot
            .fields
            .into_iter()
            .find(|field| &field.path == path)
            .unwrap()
            .value;
        let SculptValue::Id { value } = before else {
            panic!("Expected an aligned native tattoo color")
        };
        let color = value.0 ^ mask;
        draft
            .apply_sculpt_patches(
                draft.revision(),
                &[SculptPatch {
                    target: snapshot.target,
                    changes: vec![SculptChange {
                        path: path.clone(),
                        before: Some(before),
                        after: Some(SculptValue::Id {
                            value: SaveId(color),
                        }),
                    }],
                }],
            )
            .unwrap();
        workspace
            .record(i, draft, "Qualified independent edit")
            .unwrap();
        color
    }

    #[test]
    #[ignore = "requires the approved native save copy pinned inside the project"]
    fn stages_one_real_tattoo_channel_and_preserves_stale_or_unrelated_drafts() {
        let saved = PathBuf::from(std::env::var_os("EXTERNAL_CAS_MEMBER_COPY_SAVE").unwrap());
        let expected = std::env::var("EXTERNAL_CAS_MEMBER_COPY_SHA256").unwrap();
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .unwrap();
        assert!(saved.starts_with(workspace_root.join(".local")));
        assert_eq!(sha256(&fs::read(&saved).unwrap()), expected);
        let folder = workspace_root
            .join(".local/hub-qualification")
            .join(model::new_id());
        let mut workspace = Workspace {
            archive_root: Some(folder.clone()),
            archive: Some(Archive::open(&folder).unwrap()),
            cards: source::read_source(saved.clone(), None).unwrap().cards,
            ..Workspace::default()
        };
        let live = SaveDocument::open(&saved).unwrap();
        let (index, path) = workspace
            .cards
            .iter()
            .enumerate()
            .find_map(|(i, card)| {
                let appearance = live.appearance(SaveId(card.id)).ok()?;
                inspect_sculpt_fields(&appearance.base.native.bytes, SaveFormSelector::Base)
                    .ok()?;
                appearance.base.skin_tone?;
                appearance.base.outfits.iter().find_map(|outfit| {
                    outfit.parts.iter().find_map(|part| {
                        if !(0x2d..=0x36).contains(&part.body_type) || part.color_shift.is_none() {
                            return None;
                        }
                        Some((
                            i,
                            SculptPath::OutfitColor {
                                outfit_id: SaveId(outfit.outfit_id),
                                part_index: part.part_index,
                                body_type: part.body_type,
                            },
                        ))
                    })
                })
            })
            .expect("Expected a real tattoo in the approved fixture");
        let peer_card = workspace
            .cards
            .iter()
            .enumerate()
            .find(|(i, card)| {
                *i != index
                    && card
                        .draft()
                        .and_then(|draft| draft.appearance().map_err(|e| e.to_string()))
                        .is_ok()
            })
            .unwrap()
            .0;
        workspace.open_batch(vec![index, peer_card]);
        let recipient = workspace.active;
        let peer = workspace
            .tabs
            .iter()
            .position(|doc| doc.member.id == workspace.cards[peer_card].id)
            .unwrap();
        let peer_bytes = native(&workspace.tabs[peer]);
        let original = native(&workspace.tabs[recipient]);
        workspace.duplicate().unwrap();
        let donor = workspace.active;
        edit_color(&mut workspace, donor, &path, (1 << 32) | (4 << 48));
        workspace.select(recipient);
        workspace.source = Some(donor);
        let pair = SculptFieldCopy {
            source: path.clone(),
            target: path.clone(),
            member: SculptCopyMember::ColorChannel {
                channel: PackedColorChannel::Hue,
            },
        };
        let reviewed = |workspace: &Workspace| {
            let mut dialog = Dialog::open(workspace).unwrap();
            dialog.add_pair(&workspace.tabs, pair.clone()).unwrap();
            dialog.review(&workspace.tabs).unwrap();
            dialog
        };
        let stale_source = reviewed(&workspace);
        let donor_color = edit_color(&mut workspace, donor, &path, 2 << 32);
        workspace.select(recipient);
        workspace.source = Some(donor);
        assert!(
            stale_source
                .stage(&mut workspace)
                .unwrap_err()
                .contains("changed")
        );
        assert_eq!(native(&workspace.tabs[recipient]), original);

        let stale_recipient = reviewed(&workspace);
        let recipient_color = edit_color(&mut workspace, recipient, &path, 1 << 16);
        assert!(
            stale_recipient
                .stage(&mut workspace)
                .unwrap_err()
                .contains("changed")
        );
        let recipient_before = native(&workspace.tabs[recipient]);
        let reviewed_copy = reviewed(&workspace);
        workspace.fields.load(&workspace.tabs[recipient]);
        let occupied = SculptValue::Id {
            value: SaveId(recipient_color ^ (2 << 48)),
        };
        workspace.fields.stage(path.clone(), Some(occupied.clone()));
        save_active_staged(&mut workspace).unwrap();
        assert!(
            reviewed_copy
                .stage(&mut workspace)
                .unwrap_err()
                .contains("overlaps")
        );
        assert_eq!(workspace.fields.staged[&path].after, Some(occupied));
        assert_eq!(native(&workspace.tabs[recipient]), recipient_before);
        workspace.fields.discard_all();
        save_active_staged(&mut workspace).unwrap();
        let sensor = workspace.tabs[recipient]
            .draft
            .appearance()
            .unwrap()
            .remove(0)
            .base
            .skin_tone
            .unwrap();
        let other_tone = live
            .summary()
            .sims
            .iter()
            .filter_map(|sim| live.appearance(sim.id).ok()?.base.skin_tone)
            .find(|tone| *tone != 0 && *tone != sensor)
            .unwrap();
        let manual = SculptValue::Id {
            value: SaveId(other_tone),
        };
        workspace
            .fields
            .stage(SculptPath::SkinTone, Some(manual.clone()));
        save_active_staged(&mut workspace).unwrap();
        workspace.select(peer);
        assert_eq!(workspace.active, peer);
        reviewed_copy.stage(&mut workspace).unwrap();
        assert_eq!(workspace.active, recipient);
        assert_eq!(workspace.fields.staged.len(), 2);
        assert_eq!(
            workspace.fields.staged[&SculptPath::SkinTone].after,
            Some(manual)
        );
        assert_eq!(native(&workspace.tabs[recipient]), recipient_before);
        let expected_color = (recipient_color & !(0xffff << 32)) | (donor_color & (0xffff << 32));
        assert_eq!(
            workspace.fields.staged[&path].after,
            Some(SculptValue::Id {
                value: SaveId(expected_color)
            })
        );
        let checkpoint = workspace
            .fields
            .checkpoint(&workspace.tabs[recipient])
            .unwrap()
            .unwrap();
        let reloaded = FieldView::from_checkpoint(&workspace.tabs[recipient], &checkpoint).unwrap();
        assert_eq!(reloaded.staged, workspace.fields.staged);
        let donor_before_apply = native(&workspace.tabs[donor]);
        apply(&mut workspace).unwrap();
        let committed = native(&workspace.tabs[recipient]);
        let native_view = inspect_sculpt_fields(&committed, SaveFormSelector::Base).unwrap();
        assert_eq!(
            native_view
                .fields
                .iter()
                .find(|field| field.path == path)
                .unwrap()
                .value,
            SculptValue::Id {
                value: SaveId(expected_color)
            }
        );
        assert_eq!(native(&workspace.tabs[donor]), donor_before_apply);
        assert_eq!(native(&workspace.tabs[peer]), peer_bytes);
        change_history(&mut workspace, false).unwrap();
        assert_eq!(native(&workspace.tabs[recipient]), recipient_before);
        change_history(&mut workspace, true).unwrap();
        assert_eq!(native(&workspace.tabs[recipient]), committed);
        assert_eq!(sha256(&fs::read(saved).unwrap()), expected);
    }
}
