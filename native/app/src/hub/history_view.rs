//! Retained appearance revisions and explicit history actions.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const BRANCH: C = C::from_rgb(91, 66, 151);
const BRANCH_FILL: C = C::from_rgb(234, 227, 249);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shelf {
    Timeline,
    Saved,
}

enum Action {
    Refresh,
    Compare(StoredHead),
    Copy(StoredHead),
    Restore(StoredHead),
    Reopen(StoredHead),
    Undo,
    Redo,
}

struct Topology {
    children: BTreeMap<u64, usize>,
    ancestors: BTreeSet<u64>,
    previous: Option<u64>,
}

#[derive(Clone)]
struct CachedTopology {
    tab: String,
    generation: u64,
    current: u64,
    rows: usize,
    shape: Arc<Topology>,
}

fn cached_topology(doc: &Document, ui: &Ui) -> Arc<Topology> {
    let slot = ui.id().with("history-topology");
    ui.ctx().data_mut(|data| {
        if let Some(cached) = data.get_temp::<CachedTopology>(slot)
            && cached.tab == doc.key
            && cached.generation == doc.generation
            && cached.current == doc.head
            && cached.rows == doc.history.len()
        {
            return cached.shape;
        }
        let shape = Arc::new(Topology::new(&doc.history, doc.head));
        data.insert_temp(
            slot,
            CachedTopology {
                tab: doc.key.clone(),
                generation: doc.generation,
                current: doc.head,
                rows: doc.history.len(),
                shape: shape.clone(),
            },
        );
        shape
    })
}

impl Topology {
    fn new(revisions: &[StoredHead], current: u64) -> Self {
        let parents: BTreeMap<_, _> = revisions
            .iter()
            .map(|row| (row.generation, row.parent))
            .collect();
        let mut children = BTreeMap::new();
        for parent in parents.values().flatten() {
            *children.entry(*parent).or_default() += 1;
        }
        let previous = parents.get(&current).copied().flatten();
        let mut cursor = previous;
        let mut ancestors = BTreeSet::new();
        while let Some(parent) = cursor.filter(|parent| parents.contains_key(parent)) {
            if !ancestors.insert(parent) {
                break;
            }
            cursor = parents.get(&parent).copied().flatten();
        }
        Self {
            children,
            ancestors,
            previous,
        }
    }

    fn lineage(&self, head: &StoredHead) -> String {
        match head.parent {
            None => "Branch start".into(),
            Some(parent)
                if self.children.get(&parent).copied().unwrap_or(0) > 1
                    || parent.checked_add(1) != Some(head.generation) =>
            {
                format!("Branches from v{parent}")
            }
            Some(parent) => format!("From v{parent}"),
        }
    }

    fn role(&self, version: u64, current: u64, latest: u64) -> (&'static str, C, C) {
        if version == current {
            if version == latest {
                ("Current · latest", GREEN, MINT)
            } else {
                ("Current", GREEN, MINT)
            }
        } else if version == latest {
            ("Latest saved", ACCENT, SKY)
        } else if Some(version) == self.previous {
            ("Previous", ACCENT, SKY)
        } else if self.ancestors.contains(&version) {
            ("Current branch", SOFT, CANVAS)
        } else if !self.children.contains_key(&version) {
            ("Branch tip", BRANCH, BRANCH_FILL)
        } else {
            ("Other branch", SOFT, CANVAS)
        }
    }
}

// Older rows retain only the title written at Apply. Do not substitute the
// currently selected donor for a source that was not recorded.
fn transfer_title(title: &str) -> Option<(usize, &str)> {
    let (count, rest) = title.split_once(' ')?;
    let count: usize = count.parse().ok()?;
    let source = if count == 1 {
        rest.strip_prefix("change from ")
    } else if count > 1 {
        rest.strip_prefix("changes from ")
    } else {
        None
    }?;
    (!source.trim().is_empty()).then_some((count, source))
}

fn operation_title(head: &StoredHead) -> String {
    if let Some((count, _)) = transfer_title(&head.title) {
        if count == 1 {
            "Transferred 1 field".into()
        } else {
            format!("Transferred {count} changes")
        }
    } else if head.title == "Original" {
        match head.origin {
            Origin::Live => "Live capture",
            Origin::Snapshot => "Read-only native snapshot",
            Origin::Tray => "Original Tray Sim",
            Origin::Save => "Original saved Sim",
        }
        .into()
    } else {
        head.title.clone()
    }
}

pub(super) fn draw(h: &mut Workspace, ui: &mut Ui) {
    let saved = h
        .restore
        .iter()
        .filter(|head| !h.tabs.iter().any(|doc| doc.key == head.tab))
        .count();
    let id = ui.id().with("history-shelf");
    let mut shelf = ui
        .ctx()
        .data(|data| data.get_temp::<Shelf>(id))
        .unwrap_or(Shelf::Timeline);
    if h.tabs.is_empty() {
        shelf = Shelf::Saved;
    }
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        title(ui, "Appearance history");
        if let Some(doc) = h.tabs.get(h.active) {
            pill(ui, &doc.member.name, SKY, ACCENT);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if button(ui, "Refresh history", h.archive.is_some(), false) {
                action = Some(Action::Refresh);
            }
        });
    });
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(
                !h.tabs.is_empty(),
                Button::selectable(shelf == Shelf::Timeline, "Current draft"),
            )
            .clicked()
        {
            shelf = Shelf::Timeline;
        }
        let label = if saved == 0 {
            "Saved drafts".to_owned()
        } else {
            format!("Saved drafts ({saved})")
        };
        if ui
            .add(Button::selectable(shelf == Shelf::Saved, label))
            .clicked()
        {
            shelf = Shelf::Saved;
        }
    });
    ui.ctx().data_mut(|data| data.insert_temp(id, shelf));
    let choice = match shelf {
        Shelf::Timeline => timeline(h, ui),
        Shelf::Saved => retained(h, ui),
    };
    if let Some(action) = action.or(choice)
        && let Err(error) = perform(h, action)
    {
        h.issues.push(error);
    }
}

fn timeline(h: &Workspace, ui: &mut Ui) -> Option<Action> {
    let doc = h.tabs.get(h.active)?;
    let staged = h.staged(h.active);
    let writable = h.archive.is_some() && !staged;
    let stale = h
        .restore
        .iter()
        .find(|head| head.tab == doc.key)
        .filter(|head| head.generation > doc.generation);
    let mut action = None;
    ui.horizontal_wrapped(|ui| {
        if button(
            ui,
            "Undo",
            writable && stale.is_none() && doc.draft.can_undo(),
            false,
        ) {
            action = Some(Action::Undo);
        }
        if button(
            ui,
            "Redo",
            writable && stale.is_none() && doc.draft.can_redo(),
            false,
        ) {
            action = Some(Action::Redo);
        }
    });
    if staged {
        text(
            ui,
            "Apply or clear staged fields on Edit before switching versions.",
            14.,
            AMBER,
        );
    }
    if let Some(newer) = stale {
        text(
            ui,
            format!("Version {} was saved in another editor.", newer.generation),
            14.,
            AMBER,
        );
        if button(ui, "Open latest as independent draft", writable, false) {
            return Some(Action::Copy(newer.clone()));
        }
    }
    if doc.history.is_empty() {
        text(
            ui,
            "The first edit saves an original and an edited version.",
            15.,
            SOFT,
        );
        return action;
    }

    let topo = cached_topology(doc, ui);
    let latest = stale.map_or(doc.generation, |head| head.generation);
    let id = ui.id().with(("history-row", &doc.key));
    let mut selected = ui
        .ctx()
        .data(|data| data.get_temp::<u64>(id))
        .filter(|value| doc.history.iter().any(|head| head.generation == *value))
        .or(topo.previous)
        .unwrap_or(doc.head);
    if let Some(head) = doc.history.iter().find(|head| head.generation == selected) {
        ui.horizontal_wrapped(|ui| {
            let historical = head.generation != doc.head;
            pill(ui, &format!("Version {selected}"), BRANCH_FILL, BRANCH);
            if button(
                ui,
                "Compare with current",
                writable && historical && stale.is_none(),
                false,
            ) {
                action = Some(Action::Compare(head.clone()));
            }
            if button(ui, "Open as independent draft", writable, false) {
                action = Some(Action::Copy(head.clone()));
            }
            if button(
                ui,
                "Restore as new version",
                writable && historical && stale.is_none(),
                true,
            ) {
                action = Some(Action::Restore(head.clone()));
            }
        });
    }
    let height = ui
        .available_height()
        .min(ui.clip_rect().bottom() - ui.cursor().top())
        .max(0.);
    let row_height = 59.;
    egui::ScrollArea::vertical()
        .id_salt("retained-timeline")
        .max_height(height)
        .auto_shrink([false, false])
        .show_rows(ui, row_height, doc.history.len(), |ui, rows| {
            for ordinal in rows {
                let head = &doc.history[doc.history.len() - ordinal - 1];
                let role = topo.role(head.generation, doc.head, latest);
                let caption = topo.lineage(head);
                if timeline_row(
                    ui,
                    head,
                    selected == head.generation,
                    &caption,
                    role,
                    row_height,
                ) {
                    selected = head.generation;
                }
            }
        });
    ui.ctx().data_mut(|data| data.insert_temp(id, selected));
    action
}

fn timeline_row(
    ui: &mut Ui,
    head: &StoredHead,
    selected: bool,
    lineage: &str,
    (role, ink, fill): (&str, C, C),
    height: f32,
) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let id = ui
        .id()
        .with(("retained-version", &head.tab, head.generation));
    let response = ui.interact(rect, id, Sense::click());
    let operation = operation_title(head);
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            selected,
            format!("Version {} · {} · {}", head.generation, operation, role),
        )
    });
    ui.painter().rect_filled(
        rect,
        10,
        if selected || response.hovered() || response.has_focus() {
            SKY
        } else {
            CANVAS
        },
    );
    let vertical = rect.left() + 14.;
    ui.painter().line_segment(
        [
            pos2(vertical, rect.top() + 4.),
            pos2(vertical, rect.bottom() - 4.),
        ],
        Stroke::new(
            1.,
            if lineage.starts_with("Branches") {
                BRANCH
            } else {
                LINE
            },
        ),
    );
    ui.painter().circle_filled(
        pos2(vertical, rect.center().y),
        3.,
        if selected { BRANCH } else { ink },
    );
    let left = rect.left() + 26.;
    let role_width = if rect.width() < 520. { 105. } else { 122. };
    let right = (rect.right() - role_width - 14.).max(left + 1.);
    clipped(
        ui,
        Rect::from_min_max(pos2(left, rect.top() + 8.), pos2(right, rect.top() + 30.)),
        &format!("v{}   {operation}", head.generation),
        15.,
        INK,
    );
    let detail = match transfer_title(&head.title) {
        Some((_, source)) => format!("{lineage}  ·  {source} → {}", head.label),
        None => lineage.into(),
    };
    clipped(
        ui,
        Rect::from_min_max(
            pos2(left, rect.top() + 32.),
            pos2(right, rect.bottom() - 8.),
        ),
        &detail,
        12.,
        SOFT,
    );
    if rect.width() >= 250. {
        let badge = Rect::from_min_size(
            pos2(rect.right() - role_width - 7., rect.center().y - 13.),
            vec2(role_width, 26.),
        );
        ui.painter().rect_filled(badge, 10, fill);
        clipped(ui, badge.shrink(7.), role, 12., ink);
    }
    response
        .on_hover_text(format!("{operation}\n{detail}\n{role}"))
        .clicked()
}

fn retained(h: &Workspace, ui: &mut Ui) -> Option<Action> {
    let mut action = None;
    let mut any = false;
    egui::ScrollArea::vertical()
        .id_salt("saved-history")
        .show(ui, |ui| {
            for head in h
                .restore
                .iter()
                .filter(|head| !h.tabs.iter().any(|doc| doc.key == head.tab))
            {
                any = true;
                ui.push_id((&head.tab, head.generation), |ui| {
                    egui::Frame::new()
                        .fill(CANVAS)
                        .corner_radius(10)
                        .inner_margin(8)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                if button(ui, "Reopen latest", true, false) {
                                    action = Some(Action::Reopen(head.clone()));
                                }
                                text(
                                    ui,
                                    format!(
                                        "{}  ·  v{}  ·  {}",
                                        head.label,
                                        head.generation,
                                        operation_title(head)
                                    ),
                                    14.,
                                    INK,
                                );
                            });
                        });
                });
            }
            if !any {
                text(ui, "No closed drafts are saved here.", 15., SOFT);
            }
        });
    action
}

fn fresh_head(h: &Workspace, expected: &StoredHead) -> Result<(), String> {
    let archive = h
        .archive
        .as_ref()
        .ok_or("The history store is unavailable.")?;
    if !archive.heads()?.iter().any(|head| head == expected) {
        return Err(
            "The saved draft changed. Refresh History to reopen its latest version.".into(),
        );
    }
    Ok(())
}

fn require_current(h: &Workspace) -> Result<(), String> {
    let doc = h.tabs.get(h.active).ok_or("Open a draft first.")?;
    if h.staged(h.active) {
        return Err("Apply or clear staged fields first.".into());
    }
    if doc.generation != 0 {
        let known = doc
            .history
            .iter()
            .find(|row| row.generation == doc.generation)
            .ok_or("The latest retained version is missing.")?;
        fresh_head(h, known)?;
    }
    Ok(())
}

fn perform(h: &mut Workspace, action: Action) -> Result<(), String> {
    match action {
        Action::Refresh => {
            h.restore = h
                .archive
                .as_ref()
                .ok_or("The history store is unavailable.")?
                .heads()?;
            h.status = "Saved drafts checked.".into();
            Ok(())
        }
        Action::Reopen(head) => {
            fresh_head(h, &head)?;
            h.restore_version(head)
        }
        Action::Restore(head) => {
            require_current(h)?;
            if h.tabs[h.active].key != head.tab {
                return Err("This version belongs to a different draft.".into());
            }
            let archived = h
                .archive
                .as_ref()
                .ok_or("The history store is unavailable.")?
                .restore(&head)?;
            verify_sibling_sims(&h.tabs[h.active], &archived)?;
            h.restore_version(head)
        }
        Action::Compare(head) => compare(h, &head),
        Action::Copy(head) => copy(h, &head),
        Action::Undo | Action::Redo => {
            require_current(h)?;
            let doc = &h.tabs[h.active];
            let mut draft = doc.draft.as_ref().clone();
            let revision = draft.revision();
            let undo = matches!(action, Action::Undo);
            if undo {
                draft.undo(revision)
            } else {
                draft.redo(revision)
            }
            .map_err(|error| error.to_string())?;
            verify_sibling_sims(doc, &draft)?;
            h.record(h.active, draft, if undo { "Undo" } else { "Redo" })
        }
    }
}

fn verify_sibling_sims(doc: &Document, candidate: &ProjectDraft) -> Result<(), String> {
    let index = doc.member.index;
    let before = doc.draft.native_sims().map_err(|error| error.to_string())?;
    let after = candidate.native_sims().map_err(|error| error.to_string())?;
    if before.len() != after.len()
        || index >= before.len()
        || before
            .iter()
            .zip(&after)
            .enumerate()
            .any(|(position, (old, new))| position != index && old != new)
    {
        return Err("This history step would change another Sim. The draft was retained.".into());
    }
    Ok(())
}

fn historical_document(
    archive: &Archive,
    head: &StoredHead,
    portrait: Option<&Card>,
    comparison: bool,
) -> Result<Document, String> {
    let draft = Arc::new(archive.restore(head)?);
    let appearance = draft.appearance().map_err(|error| error.to_string())?;
    let mut matches = appearance
        .iter()
        .enumerate()
        .filter(|(_, sim)| sim.sim_id == head.sim_id);
    let (index, _) = matches
        .next()
        .ok_or("The retained revision does not identify this Sim.")?;
    if matches.next().is_some() {
        return Err("The retained revision has an ambiguous Sim identity.".into());
    }
    let (source, revision) = if let Some(project) = draft.tray_archive_source() {
        (
            Source::Tray(Arc::new(project.clone()), draft.clone()),
            project.manifest_sha256().to_owned(),
        )
    } else if let Some(save) = draft.save_source() {
        (Source::Recovered(draft.clone()), save.revision.clone())
    } else if let Some(live) = draft.live_source() {
        (Source::Recovered(draft.clone()), live.native_sha256.clone())
    } else {
        return Err("Unknown retained native source.".into());
    };
    let name = if comparison {
        format!("{} · v{}", head.label, head.generation)
    } else {
        head.label.clone()
    };
    let portrait = portrait.filter(|card| {
        card.path == head.path && card.id == head.sim_id && card.origin == head.origin
    });
    let mut doc = Document::open(Card {
        source,
        revision,
        origin: head.origin,
        path: head.path.clone(),
        name,
        id: head.sim_id,
        index,
        label: "History".into(),
        family: portrait.map_or_else(String::new, |card| card.family.clone()),
        family_id: head.tab.clone(),
        search: head.label.to_lowercase(),
        avatar: portrait.and_then(|card| card.avatar.clone()),
        pixels: None,
        editor_preview: false,
    })?;
    doc.edited = format!("Version {}", head.generation);
    Ok(doc)
}

fn copy(h: &mut Workspace, head: &StoredHead) -> Result<(), String> {
    if h.staged(h.active) {
        return Err("Apply or clear staged fields before opening a new draft.".into());
    }
    let portrait = h
        .tabs
        .iter()
        .find(|doc| doc.key == head.tab)
        .map(|doc| &doc.member);
    let archive = h
        .archive
        .as_mut()
        .ok_or("The history store is unavailable.")?;
    let mut doc = historical_document(archive, head, portrait, false)?;
    let copy = doc.draft.as_ref().clone();
    doc.commit(
        archive,
        copy,
        &format!(
            "Branched from version {} of {}",
            head.generation, head.label
        ),
    )?;
    h.tabs.push(doc);
    h.select(h.tabs.len() - 1);
    h.page = Page::Draft;
    h.status = format!(
        "Version {} opened as an independent draft.",
        head.generation
    );
    Ok(())
}

fn compare(h: &mut Workspace, head: &StoredHead) -> Result<(), String> {
    require_current(h)?;
    let recipient = &h.tabs[h.active];
    if recipient.key != head.tab || recipient.head == head.generation {
        return Err("Choose a different version of the current draft.".into());
    }
    let archive = h
        .archive
        .as_ref()
        .ok_or("The history store is unavailable.")?;
    let mut from = historical_document(archive, head, Some(&recipient.member), true)?;
    align_selection(&mut from, recipient)?;
    let comparison = Comparison::between(&from, recipient, false)?;
    h.park_review();
    h.tabs.push(from);
    h.source = Some(h.tabs.len() - 1);
    h.review = Some(comparison);
    h.page = Page::Transfer;
    h.status = format!(
        "Comparing saved version {} with the current draft.",
        head.generation
    );
    Ok(())
}

fn align_selection(source: &mut Document, recipient: &Document) -> Result<(), String> {
    let current = recipient
        .forms
        .get(recipient.kind)
        .ok_or("The current form is unavailable.")?;
    source.kind = source
        .forms
        .iter()
        .position(|form| form.selector == current.selector)
        .ok_or("This version has no matching stored form.")?;
    if let Some(index) = recipient.outfit {
        let current_id = outfit_id(recipient, index)?;
        let form = native_form(source)?;
        let mut matched = form
            .outfits
            .iter()
            .filter(|row| row.outfit_id == current_id);
        let found = matched
            .next()
            .ok_or("This version has no matching outfit. Select the entire form to compare.")?;
        if matched.next().is_some() {
            return Err("This version has an ambiguous outfit identity.".into());
        }
        source.outfit = Some(found.outfit_index);
    }
    Ok(())
}

fn native_form(doc: &Document) -> Result<external_cas_tray::AppearanceForm, String> {
    let native = doc.draft.appearance().map_err(|error| error.to_string())?;
    let sim = native
        .get(doc.member.index)
        .filter(|sim| sim.sim_id == doc.member.id)
        .ok_or("The selected native Sim is unavailable.")?;
    match doc.forms[doc.kind].selector {
        SaveFormSelector::Base => Ok(sim.base.clone()),
        SaveFormSelector::Occult { index, occult_type } => sim
            .occult_forms
            .iter()
            .find(|form| form.occult_form_index == Some(index) && form.occult_type == occult_type)
            .cloned()
            .ok_or_else(|| "The selected native form is unavailable.".into()),
    }
}

fn outfit_id(doc: &Document, index: usize) -> Result<u64, String> {
    let form = native_form(doc)?;
    let outfit = form
        .outfits
        .iter()
        .find(|row| row.outfit_index == index)
        .ok_or("The selected native outfit is unavailable.")?;
    if form
        .outfits
        .iter()
        .filter(|row| row.outfit_id == outfit.outfit_id)
        .count()
        != 1
        || outfit.outfit_id == 0
    {
        return Err("The current native outfit identity is ambiguous.".into());
    }
    Ok(outfit.outfit_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(generation: u64, parent: Option<u64>, title: &str) -> StoredHead {
        StoredHead {
            tab: "fixture".into(),
            generation,
            path: PathBuf::new(),
            origin: Origin::Live,
            sim_id: 1,
            label: "Recipient".into(),
            title: title.into(),
            revision: "a".repeat(64),
            parent,
        }
    }

    #[test]
    fn history_roles_follow_parent_edges_even_when_content_digests_repeat() {
        let versions = [
            head(1, None, "Original"),
            head(2, Some(1), "First"),
            head(3, Some(2), "Second"),
            head(4, Some(1), "Restore"),
            head(5, Some(4), "Alternative"),
        ];
        let graph = Topology::new(&versions, 3);
        assert_eq!(graph.previous, Some(2));
        assert_eq!(graph.role(2, 3, 5).0, "Previous");
        assert_eq!(graph.role(1, 3, 5).0, "Current branch");
        assert_eq!(graph.role(3, 3, 5).0, "Current");
        assert_eq!(graph.role(5, 3, 5).0, "Latest saved");
        assert_eq!(graph.role(4, 3, 5).0, "Other branch");
        assert_eq!(graph.lineage(&versions[3]), "Branches from v1");
    }

    #[test]
    fn transfer_labels_only_use_source_provenance_present_in_recorded_titles() {
        assert_eq!(
            transfer_title("3 changes from Alex from home"),
            Some((3, "Alex from home"))
        );
        assert_eq!(
            operation_title(&head(2, Some(1), "1 change from Alex")),
            "Transferred 1 field"
        );
        assert!(transfer_title("Imported from Alex").is_none());
        assert!(transfer_title("2 change from Alex").is_none());
        assert_eq!(
            operation_title(&head(3, Some(2), "Edited 2 fields")),
            "Edited 2 fields"
        );
    }

    #[test]
    #[ignore = "requires an authorized retained External CAS archive"]
    fn retained_history_can_compare_native_revisions_without_rewriting_the_archive() {
        let fixture = PathBuf::from(
            std::env::var_os("EXTERNAL_CAS_HISTORY_ARCHIVE")
                .expect("Provide the authorized retained archive file"),
        );
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let owned = std::fs::canonicalize(root.join(".local")).unwrap();
        let fixture = std::fs::canonicalize(fixture).unwrap();
        assert!(
            fixture.starts_with(&owned)
                && fixture
                    .file_name()
                    .is_some_and(|name| name == "draft-history-v1.sqlite3")
        );
        for sidecar in ["-wal", "-shm", "-journal"] {
            assert!(
                !fixture
                    .with_file_name(format!("draft-history-v1.sqlite3{sidecar}"))
                    .exists()
            );
        }
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                for suffix in ["", "-wal", "-shm", "-journal"] {
                    let _ = std::fs::remove_file(
                        self.0.join(format!("draft-history-v1.sqlite3{suffix}")),
                    );
                }
                let _ = std::fs::remove_dir(&self.0);
            }
        }
        let parent = owned.join("draft-history/fixtures");
        std::fs::create_dir_all(&parent).unwrap();
        let candidate = parent.join(format!("history-view-{}", model::new_id()));
        std::fs::create_dir(&candidate).unwrap();
        let scratch = Scratch(candidate);
        let original = std::fs::read(&fixture).unwrap();
        std::fs::write(scratch.0.join("draft-history-v1.sqlite3"), &original).unwrap();
        let archive = Archive::open(&scratch.0).unwrap();
        let latest = archive
            .heads()
            .unwrap()
            .into_iter()
            .find(|head| head.parent.is_some())
            .expect("Expected an edited retained draft");
        let rows = archive.history(&latest.tab).unwrap();
        let parent = rows
            .iter()
            .find(|row| Some(row.generation) == latest.parent)
            .unwrap();
        let current = historical_document(&archive, &latest, None, false).unwrap();
        let mut previous = historical_document(&archive, parent, None, true).unwrap();
        align_selection(&mut previous, &current).unwrap();
        verify_sibling_sims(&current, &previous.draft).unwrap();
        let reviewed = Comparison::between(&previous, &current, false).unwrap();
        assert!(reviewed.selected().is_empty());
        assert_eq!(archive.history(&latest.tab).unwrap().len(), rows.len());
        assert!(std::fs::read(&fixture).unwrap() == original);
    }
}
